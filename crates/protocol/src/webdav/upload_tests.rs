//! Upload time limits over real loopback TLS. The bodies are slow on purpose:
//! the delays are the behaviour under test, not synchronization.

use std::time::Instant;

use bytes::Bytes;
use futures_util::stream;
use http_body_util::BodyExt;
use tokio::{sync::mpsc, time::sleep};

use super::{
    test_server::{Server, respond},
    *,
};

const LIMITS: Limits = Limits {
    idle: Duration::from_millis(1000),
    response: Duration::from_millis(1500),
    listing: multistatus::LISTING,
};

struct Nas {
    server: Server,
    received: mpsc::UnboundedReceiver<usize>,
}

/// A server that reads a whole PUT, waits, then answers 201.
async fn nas(answer_after: Duration) -> Nas {
    let (report, received) = mpsc::unbounded_channel();
    let server = Server::start(LIMITS, move |request| {
        let report = report.clone();
        async move {
            let body = request.into_body().collect().await?.to_bytes();
            let _ = report.send(body.len());
            sleep(answer_after).await;
            Ok(respond(201, Bytes::new()))
        }
    })
    .await;
    Nas { server, received }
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
    nas.server
        .transport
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
