//! A loopback HTTPS server with a scripted answer, for limits the fake transport can't show.

use std::sync::Arc;

use bytes::Bytes;
use http_body_util::Full;
use hyper::{Request, Response, body::Incoming, server::conn::http1, service::service_fn};
use hyper_util::rt::TokioIo;
use opennas_core::{ContentHash, Secret, StreamingHasher, TrustConfig};
use rustls::pki_types::PrivatePkcs8KeyDer;
use tokio::{net::TcpListener, task::JoinHandle};
use tokio_rustls::TlsAcceptor;

use super::*;

pub(super) struct Server {
    pub(super) transport: WebDavTransport,
    task: JoinHandle<()>,
}

impl Drop for Server {
    fn drop(&mut self) {
        self.task.abort();
    }
}

pub(super) fn respond(status: u16, body: impl Into<Bytes>) -> Response<Full<Bytes>> {
    Response::builder()
        .status(status)
        .body(Full::new(body.into()))
        .unwrap()
}

impl Server {
    pub(super) async fn start<F, A>(limits: Limits, answer: F) -> Self
    where
        F: Fn(Request<Incoming>) -> A + Clone + Send + 'static,
        A: Future<Output = Result<Response<Full<Bytes>>, hyper::Error>> + Send + 'static,
    {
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
        let acceptor = TlsAcceptor::from(Arc::new(tls));
        let task = tokio::spawn(async move {
            loop {
                let socket = listener.accept().await.unwrap().0;
                let Ok(socket) = acceptor.accept(socket).await else {
                    continue;
                };
                tokio::spawn(
                    http1::Builder::new()
                        .serve_connection(TokioIo::new(socket), service_fn(answer.clone())),
                );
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
        Self {
            transport: WebDavTransport::with_limits(config, credentials, limits).unwrap(),
            task,
        }
    }
}
