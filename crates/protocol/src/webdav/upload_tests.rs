//! Upload time limits over real loopback TLS. The bodies are slow on purpose:
//! the delays are the behaviour under test, not synchronization.

use std::{sync::Arc, time::Instant};

use bytes::Bytes;
use futures_util::stream;
use http_body_util::{BodyExt, Empty};
use hyper::{Request, Response, body::Incoming, server::conn::http1, service::service_fn};
use hyper_util::rt::TokioIo;
use opennas_core::{ContentHash, Secret, StreamingHasher, TrustConfig};
use rustls::pki_types::PrivatePkcs8KeyDer;
use tokio::{net::TcpListener, sync::mpsc, task::JoinHandle, time::sleep};
use tokio_rustls::TlsAcceptor;

use super::*;

const LIMITS: Limits = Limits {
    idle: Duration::from_millis(1000),
    response: Duration::from_millis(1500),
};

struct Nas {
    transport: WebDavTransport,
    received: mpsc::UnboundedReceiver<usize>,
    task: JoinHandle<()>,
}

impl Drop for Nas {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// A server that reads a whole PUT, waits, then answers 201.
async fn nas(answer_after: Duration) -> Nas {
    let key = rcgen::generate_simple_self_signed(["127.0.0.1".to_owned()]).unwrap();
    let certificate = key.cert.der().clone();
    let mut hasher = StreamingHasher::new();
    hasher.update(&certificate);
    let pin: ContentHash = hasher.finalize().0;
    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let tls = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(
            vec![certificate],
            PrivatePkcs8KeyDer::from(key.signing_key.serialize_der()).into(),
        )
        .unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base_url = format!("https://{}/dav/", listener.local_addr().unwrap());
    let (report, received) = mpsc::unbounded_channel();
    let acceptor = TlsAcceptor::from(Arc::new(tls));
    let task = tokio::spawn(async move {
        loop {
            let socket = listener.accept().await.unwrap().0;
            let Ok(socket) = acceptor.accept(socket).await else {
                continue;
            };
            let report = report.clone();
            tokio::spawn(http1::Builder::new().serve_connection(
                TokioIo::new(socket),
                service_fn(move |request: Request<Incoming>| {
                    let report = report.clone();
                    async move {
                        let body = request.into_body().collect().await?.to_bytes();
                        let _ = report.send(body.len());
                        sleep(answer_after).await;
                        Ok::<_, hyper::Error>(
                            Response::builder()
                                .status(201)
                                .body(Empty::<Bytes>::new())
                                .unwrap(),
                        )
                    }
                }),
            ));
        }
    });
    let config = ServerConfig {
        base_url: base_url.parse().unwrap(),
        trust: TrustConfig::PinnedLeafSha256(pin),
        device_label: "test".into(),
    };
    let credentials = Credentials {
        username: "fixture".into(),
        password: Secret::new("synthetic".into()),
    };
    Nas {
        transport: WebDavTransport::with_limits(config, credentials, LIMITS).unwrap(),
        received,
        task,
    }
}

const CHUNK: usize = 1024;

async fn upload(nas: &Nas, gaps: Vec<Duration>) -> Result<PutOutcome, TransportError> {
    let len = (gaps.len() * CHUNK) as u64;
    let body = stream::unfold(gaps.into_iter(), |mut gaps| async {
        let gap = gaps.next()?;
        sleep(gap).await;
        Some((Ok(Bytes::from(vec![7; CHUNK])), gaps))
    });
    let path = RemotePath::parse("video.mp4").unwrap();
    nas.transport
        .put_stream(&path, Box::pin(body), len, PutCondition::IfNoneMatch)
        .await
}

#[tokio::test]
async fn a_steady_upload_may_take_longer_than_the_idle_limit() {
    let mut nas = nas(Duration::ZERO).await;
    let started = Instant::now();
    upload(&nas, vec![Duration::from_millis(200); 10])
        .await
        .unwrap();
    assert!(started.elapsed() > LIMITS.idle);
    assert_eq!(nas.received.recv().await, Some(10 * CHUNK));
}

#[tokio::test]
async fn the_nas_may_finish_writing_after_the_idle_limit() {
    let nas = nas(Duration::from_millis(1200)).await;
    upload(&nas, vec![Duration::ZERO; 2]).await.unwrap();
}

#[tokio::test]
async fn a_stalled_upload_ends_as_a_retryable_error() {
    let nas = nas(Duration::ZERO).await;
    let error = upload(&nas, vec![Duration::ZERO, Duration::from_secs(30)])
        .await
        .unwrap_err();
    assert_eq!(error.kind, ErrorKind::Transient);
}

#[tokio::test]
async fn a_nas_that_never_answers_ends_as_a_retryable_error() {
    let nas = nas(Duration::from_secs(30)).await;
    let error = upload(&nas, vec![Duration::ZERO; 2]).await.unwrap_err();
    assert_eq!(error.kind, ErrorKind::Transient);
}
