use std::{convert::Infallible, sync::Arc};

use bytes::Bytes;
use futures_util::stream;
use http_body_util::{BodyExt, Full, StreamBody, combinators::BoxBody};
use hyper::{
    Method, Request, Response as HttpResponse, body::Frame, server::conn::http1,
    service::service_fn,
};
use hyper_util::rt::TokioIo;
use opennas_core::{ContentHash, DeviceSecret, PairingToken, Platform, StreamingHasher};
use rand::{SeedableRng, rngs::StdRng};
use rustls::{ServerConfig as TlsServerConfig, pki_types::PrivatePkcs8KeyDer};
use serde::Serialize;
use serde_json::json;
use tokio::{
    net::TcpListener,
    sync::mpsc,
    task::{JoinHandle, JoinSet},
    time::timeout,
};
use tokio_rustls::TlsAcceptor;
use uuid::Uuid;

use super::*;

const COMPANION_ID: Uuid = Uuid::from_u128(1);
const USERNAME: &str = "device-01234567-89ab-cdef-0123-456789abcdef";

type TestResponse = HttpResponse<BoxBody<Bytes, Infallible>>;

enum Observed {
    TlsRejected,
    Request(Box<Request<Bytes>>),
}

struct Fixture {
    link: PairingLink,
    events: mpsc::UnboundedReceiver<Observed>,
    task: JoinHandle<()>,
}

impl Fixture {
    async fn start(reply: impl Fn(&str) -> TestResponse + Send + Sync + 'static) -> Self {
        Self::start_with_tls(test_tls(-1), reply).await
    }

    async fn start_with_tls(
        (tls, leaf_sha256): (TlsAcceptor, ContentHash),
        reply: impl Fn(&str) -> TestResponse + Send + Sync + 'static,
    ) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let (observe, events) = mpsc::unbounded_channel();
        let reply = Arc::new(reply);
        let task = tokio::spawn(async move {
            let mut connections = JoinSet::new();
            loop {
                let socket = tokio::select! {
                    result = listener.accept() => result.unwrap().0,
                    Some(result) = connections.join_next() => {
                        result.unwrap();
                        continue;
                    }
                };
                let (tls, observe, reply) = (tls.clone(), observe.clone(), Arc::clone(&reply));
                connections.spawn(async move {
                    let Ok(socket) = tls.accept(socket).await else {
                        let _ = observe.send(Observed::TlsRejected);
                        return;
                    };
                    let service = service_fn(move |request: Request<hyper::body::Incoming>| {
                        let (observe, reply) = (observe.clone(), Arc::clone(&reply));
                        async move {
                            let (parts, body) = request.into_parts();
                            let response = reply(parts.uri.path());
                            let body = body.collect().await?.to_bytes();
                            let request = Request::from_parts(parts, body);
                            let _ = observe.send(Observed::Request(Box::new(request)));
                            Ok::<_, hyper::Error>(response)
                        }
                    });
                    let _ = http1::Builder::new()
                        .serve_connection(TokioIo::new(socket), service)
                        .await;
                });
            }
        });
        Self {
            link: PairingLink {
                origin: Url::parse(&format!("https://{address}/")).unwrap(),
                leaf_sha256,
                token: PairingToken::generate(&mut StdRng::seed_from_u64(0)),
                companion_id: COMPANION_ID,
                name: "Test NAS".into(),
            },
            events,
            task,
        }
    }

    async fn event(&mut self) -> Observed {
        timeout(Duration::from_secs(5), self.events.recv())
            .await
            .unwrap()
            .unwrap()
    }

    async fn request(&mut self) -> Request<Bytes> {
        match self.event().await {
            Observed::Request(request) => *request,
            Observed::TlsRejected => panic!("fixture rejected TLS before receiving a request"),
        }
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// A certificate that becomes valid this many days from now.
fn test_tls(valid_in_days: i64) -> (TlsAcceptor, ContentHash) {
    let mut params = rcgen::CertificateParams::new(vec!["localhost".into()]).unwrap();
    params.not_before = time::OffsetDateTime::now_utc() + time::Duration::days(valid_in_days);
    params.not_after = params.not_before + time::Duration::days(30);
    let key = rcgen::KeyPair::generate().unwrap();
    let der = params.self_signed(&key).unwrap().der().clone();
    let key = PrivatePkcs8KeyDer::from(key.serialize_der());
    let mut hash = StreamingHasher::new();
    hash.update(der.as_ref());
    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let config = TlsServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![der], key.into())
        .unwrap();
    (TlsAcceptor::from(Arc::new(config)), hash.finalize().0)
}

fn info() -> CompanionInfo {
    CompanionInfo {
        v: PAIRING_PROTOCOL_VERSION,
        cid: COMPANION_ID,
        name: "Test NAS".into(),
        version: "0.2.0".into(),
        min_client_version: "0.1.0".into(),
    }
}

fn claim_request(link: &PairingLink) -> ClaimRequest {
    ClaimRequest {
        v: PAIRING_PROTOCOL_VERSION,
        tok: link.token.clone(),
        device_name: "Test desktop".into(),
        platform: Platform::Linux,
        client_version: "0.1.0".into(),
        secret: DeviceSecret::generate(&mut StdRng::seed_from_u64(1)),
    }
}

fn claim_response() -> ClaimResponse {
    ClaimResponse {
        username: USERNAME.into(),
        dav_path: "/dav/Test%20Share/".into(),
        companion_version: "0.2.0".into(),
        min_client_version: "0.1.0".into(),
    }
}

fn json_response(status: StatusCode, value: impl Serialize) -> TestResponse {
    HttpResponse::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "application/json; charset=utf-8")
        .body(Full::new(Bytes::from(serde_json::to_vec(&value).unwrap())).boxed())
        .unwrap()
}

#[tokio::test]
async fn fetches_info_and_claims_an_account_over_pinned_https() {
    let mut server = Fixture::start(|path| match path {
        "/pair/v1/info" => json_response(StatusCode::OK, info()),
        "/pair/v1/claim" => json_response(StatusCode::CREATED, claim_response()),
        _ => json_response(StatusCode::NOT_FOUND, ()),
    })
    .await;
    assert_eq!(fetch_info(&server.link).await, Ok(info()));
    let get = server.request().await;
    assert_eq!(get.method(), Method::GET);
    assert_eq!(get.uri(), "/pair/v1/info");
    assert!(get.body().is_empty());

    let request = claim_request(&server.link);
    let account = claim(&server.link, &request).await.unwrap();
    assert_eq!(account.username, USERNAME);
    assert_eq!(account.companion_version, "0.2.0");
    assert_eq!(account.min_client_version, "0.1.0");
    assert_eq!(
        account.config.base_url.origin(),
        server.link.origin.origin()
    );
    assert_eq!(account.config.base_url.path(), "/dav/Test%20Share/");
    assert_eq!(
        account.config.trust,
        TrustConfig::PinnedLeafSha256(server.link.leaf_sha256)
    );
    assert_eq!(account.config.device_label, "OpenNAS");

    let post = server.request().await;
    assert_eq!(post.method(), Method::POST);
    assert_eq!(post.uri(), "/pair/v1/claim");
    assert_eq!(post.headers()[header::CONTENT_TYPE], "application/json");
    let wire: ClaimRequest = serde_json::from_slice(post.body()).unwrap();
    assert_eq!(wire.v, PAIRING_PROTOCOL_VERSION);
    assert_eq!(wire.tok, request.tok);
    assert_eq!(wire.platform, request.platform);
    assert_eq!(wire.device_name, request.device_name);
    assert_eq!(wire.client_version, request.client_version);
    assert!(wire.secret.expose() == request.secret.expose());
}

#[tokio::test]
async fn a_linked_collection_reports_its_companion_id_only_over_its_pin() {
    let mut server = Fixture::start(|path| match path {
        "/pair/v1/info" => json_response(StatusCode::OK, info()),
        _ => json_response(StatusCode::NOT_FOUND, ()),
    })
    .await;
    let collection = server.link.origin.join("/dav/Test%20Share/").unwrap();
    assert_eq!(
        fetch_companion_id(&collection, server.link.leaf_sha256).await,
        Ok(COMPANION_ID)
    );
    let request = server.request().await;
    assert_eq!(request.uri(), "/pair/v1/info");
    assert!(request.headers().get(header::AUTHORIZATION).is_none());
    assert_eq!(
        fetch_companion_id(&collection, ContentHash::from_bytes([0; 32])).await,
        Err(PairError::CertificateMismatch)
    );
}

#[tokio::test]
async fn a_certificate_from_the_future_is_refused_and_blamed_on_the_clock() {
    let mut server = Fixture::start_with_tls(test_tls(2), |_| {
        json_response(StatusCode::CREATED, claim_response())
    })
    .await;
    let error = claim(&server.link, &claim_request(&server.link))
        .await
        .unwrap_err();
    assert!(error.user_message().contains("clock"), "{error:?}");
    assert!(matches!(server.event().await, Observed::TlsRejected));
    assert!(server.events.try_recv().is_err());
}

#[tokio::test]
async fn wrong_pin_prevents_sending_the_claim_body() {
    let mut server = Fixture::start(|_| json_response(StatusCode::CREATED, claim_response())).await;
    server.link.leaf_sha256 = ContentHash::from_bytes([0; 32]);
    assert_eq!(
        claim(&server.link, &claim_request(&server.link)).await,
        Err(PairError::CertificateMismatch)
    );
    assert!(matches!(server.event().await, Observed::TlsRejected));
    assert!(server.events.try_recv().is_err());
}

#[tokio::test]
async fn does_not_follow_a_redirect_or_forward_the_claim_body() {
    let mut server = Fixture::start(|path| {
        if path == "/pair/v1/claim" {
            HttpResponse::builder()
                .status(StatusCode::TEMPORARY_REDIRECT)
                .header(header::LOCATION, "/redirected")
                .body(Full::default().boxed())
                .unwrap()
        } else {
            json_response(StatusCode::CREATED, claim_response())
        }
    })
    .await;
    assert_eq!(
        claim(&server.link, &claim_request(&server.link)).await,
        Err(PairError::Protocol)
    );
    assert_eq!(server.request().await.uri(), "/pair/v1/claim");
    assert!(server.events.try_recv().is_err());
}

#[tokio::test]
async fn counts_chunked_bytes_at_and_beyond_the_limit_without_content_length() {
    for (size, expected) in [
        (MAX_RESPONSE_BYTES, Ok(info())),
        (MAX_RESPONSE_BYTES + 1, Err(PairError::Protocol)),
    ] {
        let server = Fixture::start(move |_| {
            let json = serde_json::to_vec(&info()).unwrap();
            let padding = size - json.len();
            let chunks = [json, vec![b' '; padding - 1], vec![b' ']];
            let stream = stream::iter(
                chunks
                    .into_iter()
                    .map(|chunk| Ok(Frame::data(Bytes::from(chunk)))),
            );
            HttpResponse::builder()
                .header(header::CONTENT_TYPE, "application/json")
                .body(BodyExt::boxed(StreamBody::new(stream)))
                .unwrap()
        })
        .await;

        let response = pinned_client(server.link.leaf_sha256)
            .unwrap()
            .get(server.link.origin.clone())
            .send()
            .await
            .unwrap();
        assert!(!response.headers().contains_key(header::CONTENT_LENGTH));
        assert_eq!(read_json(response).await, expected);
        assert_eq!(fetch_info(&server.link).await, expected);
    }
}

#[tokio::test]
async fn rejects_the_wrong_companion_id_or_protocol_version() {
    for (cid, v) in [(Uuid::from_u128(2), 1), (COMPANION_ID, 2)] {
        let server = Fixture::start(move |_| {
            json_response(StatusCode::OK, CompanionInfo { cid, v, ..info() })
        })
        .await;
        assert_eq!(
            fetch_info(&server.link).await,
            Err(PairError::WrongCompanion)
        );
    }
}

#[tokio::test]
async fn rejects_unexpected_media_types_and_malformed_info() {
    for content_type in [None, Some("text/html"), Some("application/jsonp")] {
        let server = Fixture::start(move |_| {
            let mut response = json_response(StatusCode::OK, info());
            if let Some(value) = content_type {
                response
                    .headers_mut()
                    .insert(header::CONTENT_TYPE, value.parse().unwrap());
            } else {
                response.headers_mut().remove(header::CONTENT_TYPE);
            }
            response
        })
        .await;
        assert_eq!(fetch_info(&server.link).await, Err(PairError::Protocol));
    }

    for (key, value) in [("version", json!("v0.1.0")), ("unexpected", json!(true))] {
        let server = Fixture::start(move |_| {
            let mut body = serde_json::to_value(info()).unwrap();
            body[key] = value.clone();
            json_response(StatusCode::OK, body)
        })
        .await;
        assert_eq!(fetch_info(&server.link).await, Err(PairError::Protocol));
    }
}

#[tokio::test]
async fn maps_statuses_without_consuming_the_error_body_or_retrying() {
    for (status, expected, kind) in [
        (401, PairError::LinkRejected, ErrorKind::AuthRequired),
        (410, PairError::LinkRejected, ErrorKind::AuthRequired),
        (429, PairError::RateLimited, ErrorKind::Transient),
        (409, PairError::DeviceLimit, ErrorKind::Conflict),
        (500, PairError::Server, ErrorKind::Transient),
        (503, PairError::Server, ErrorKind::Transient),
        (599, PairError::Server, ErrorKind::Transient),
        (400, PairError::Protocol, ErrorKind::Permanent),
    ] {
        let mut server = Fixture::start(move |_| {
            HttpResponse::builder()
                .status(status)
                .header(header::RETRY_AFTER, "0")
                .body(Full::new(Bytes::from_static(b"synthetic server error")).boxed())
                .unwrap()
        })
        .await;
        let error = claim(&server.link, &claim_request(&server.link))
            .await
            .unwrap_err();
        assert_eq!(error, expected);
        assert_eq!(error.kind(), kind);
        assert!(!error.to_string().contains("synthetic server error"));
        assert_eq!(server.request().await.method(), Method::POST);
        assert!(server.events.try_recv().is_err());
    }
    assert_eq!(PairError::WrongCompanion.kind(), ErrorKind::Permanent);
    assert_eq!(PairError::CertificateMismatch.kind(), ErrorKind::Permanent);
}

#[tokio::test]
async fn maps_a_disconnected_peer_to_unreachable() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let disconnect = tokio::spawn(async move { drop(listener.accept().await.unwrap()) });
    let mut link = Fixture::start(|_| json_response(StatusCode::OK, info()))
        .await
        .link
        .clone();
    link.origin = Url::parse(&format!("https://{address}/")).unwrap();
    assert_eq!(fetch_info(&link).await, Err(PairError::Unreachable));
    assert_eq!(PairError::Unreachable.kind(), ErrorKind::Transient);
    disconnect.await.unwrap();
}

#[tokio::test]
async fn rejects_dav_paths_that_escape_or_change_origin() {
    for path in [
        "https://different.test/dav/",
        "//different.test/dav/",
        "dav/",
        "/dav",
        "/dav/../",
        "/dav/%2e%2e/",
        "/%2fdifferent.test/dav/",
        "/dav/?other/",
        "/dav/#other/",
    ] {
        let server = Fixture::start(move |_| {
            json_response(
                StatusCode::CREATED,
                ClaimResponse {
                    dav_path: path.into(),
                    ..claim_response()
                },
            )
        })
        .await;
        assert_eq!(
            claim(&server.link, &claim_request(&server.link)).await,
            Err(PairError::Protocol),
            "{path}"
        );
    }
}

#[tokio::test]
async fn rejects_usernames_outside_the_canonical_device_format() {
    for username in [
        "admin",
        "device-01234567-89AB-CDEF-0123-456789ABCDEF",
        "device-0123456789abcdef0123456789abcdef",
    ] {
        let server = Fixture::start(move |_| {
            json_response(
                StatusCode::CREATED,
                ClaimResponse {
                    username: username.into(),
                    ..claim_response()
                },
            )
        })
        .await;
        assert_eq!(
            claim(&server.link, &claim_request(&server.link)).await,
            Err(PairError::Protocol),
            "{username}"
        );
    }
}
