//! Scripted HTTP/1.1 faults between rustls and the loopback Apache fixture.

use std::{
    fs, io,
    path::Path,
    process::Command,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
};

use bytes::Bytes;
use futures_util::{Stream, TryStreamExt, stream};
use http_body_util::{BodyExt, Full, StreamBody, combinators::UnsyncBoxBody};
use hyper::{
    Request, Response, StatusCode,
    body::{Body as _, Frame, Incoming},
    header::{self, HeaderMap, HeaderValue},
    server::conn::http1,
    service::service_fn,
};
use hyper_util::rt::TokioIo;
use opennas_integration_tests::{DEADLINE, Environment};
use reqwest::{Client, Url};
use rustls::{
    ServerConfig,
    pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject},
};
use tokio::{net::TcpListener, sync::Notify, task::JoinSet};
use tokio_rustls::TlsAcceptor;
use uuid::Uuid;

#[derive(Debug, Clone)]
pub enum Action {
    ResetAfterRequestBodyBytes(usize),
    DropResponseAfterUpstreamCompletes,
    CorruptResponseBody {
        offset: usize,
    },
    CorruptRequestBody {
        offset: usize,
    },
    Status(u16),
    AppendPropfindResponses(Vec<String>),
    PauseBeforeUpstream(Arc<Pause>),
    #[allow(
        dead_code,
        reason = "Only the isolated capacity binary uses this pause"
    )]
    PauseAfterUpstreamCompletes(Arc<Pause>),
}

#[derive(Debug, Default)]
pub struct Pause {
    reached: Notify,
    release: Notify,
}

impl Pause {
    pub async fn reached(&self) {
        tokio::time::timeout(DEADLINE, self.reached.notified())
            .await
            .unwrap();
    }

    pub fn release(&self) {
        self.release.notify_one();
    }

    async fn wait(&self) {
        self.reached.notify_one();
        self.release.notified().await;
    }
}

#[derive(Debug)]
pub struct Rule {
    method: &'static str,
    glob: String,
    nth: usize,
    seen: AtomicUsize,
    action: Action,
}

impl Rule {
    pub fn new(method: &'static str, glob: impl Into<String>, nth: usize, action: Action) -> Self {
        assert!(nth > 0);
        Self {
            method,
            glob: glob.into(),
            nth,
            seen: AtomicUsize::new(0),
            action,
        }
    }

    fn matches(&self, method: &str, path: &str) -> bool {
        self.method == method
            && glob_matches(&self.glob, path)
            && self.seen.fetch_add(1, Ordering::Relaxed) + 1 == self.nth
    }
}

fn glob_matches(pattern: &str, path: &str) -> bool {
    let mut pieces = pattern.split('*');
    let Some(rest) = path.strip_prefix(pieces.next().unwrap()) else {
        return false;
    };
    let Some(last) = pieces.next_back() else {
        return rest.is_empty();
    };
    let Some(mut rest) = rest.strip_suffix(last) else {
        return false;
    };
    for piece in pieces {
        let Some((_, tail)) = rest.split_once(piece) else {
            return false;
        };
        rest = tail;
    }
    true
}

#[derive(Debug, Clone)]
pub struct Hit {
    pub method: String,
    pub path: String,
    pub destination: Option<String>,
    pub if_match: Option<String>,
    pub upstream_status: Option<u16>,
    pub request_bytes: Option<usize>,
}

#[derive(Debug)]
struct State {
    upstream: Url,
    proxy: Url,
    client: Client,
    rules: Vec<Rule>,
    hits: Mutex<Vec<Hit>>,
}

#[derive(Debug)]
pub struct FaultProxy {
    state: Arc<State>,
    task: tokio::task::JoinHandle<()>,
}

impl FaultProxy {
    pub async fn start(env: &Environment, rules: Vec<Rule>) -> Self {
        let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let mut proxy = env.base.clone();
        proxy
            .set_port(Some(listener.local_addr().unwrap().port()))
            .unwrap();
        let tls = TlsAcceptor::from(Arc::new(certificate(&env.ca_path)));
        let state = Arc::new(State {
            upstream: env.base.clone(),
            proxy,
            client: env.raw_client(),
            rules,
            hits: Mutex::default(),
        });
        let shared = Arc::clone(&state);
        let task = tokio::spawn(async move {
            let mut connections = JoinSet::new();
            loop {
                tokio::select! {
                    result = listener.accept() => {
                        let (socket, _) = result.unwrap();
                        let tls = tls.clone();
                        let state = Arc::clone(&shared);
                        connections.spawn(async move {
                            if let Ok(socket) = tls.accept(socket).await {
                                let service = service_fn(|req| proxy_request(req, Arc::clone(&state)));
                                // Scripted disconnects terminate a connection by returning a service error.
                                let _ = http1::Builder::new().serve_connection(TokioIo::new(socket), service).await;
                            }
                        });
                    }
                    result = connections.join_next(), if !connections.is_empty() => {
                        result.unwrap().unwrap();
                    }
                }
            }
        });
        Self { state, task }
    }

    pub fn url(&self) -> Url {
        self.state.proxy.clone()
    }

    pub fn hits(&self) -> Vec<Hit> {
        self.state.hits.lock().unwrap().clone()
    }
}

impl Drop for FaultProxy {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn certificate(ca: &Path) -> ServerConfig {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::write(
        root.join("extensions"),
        "\
basicConstraints=critical,CA:FALSE\n\
keyUsage=critical,digitalSignature\n\
extendedKeyUsage=serverAuth\n\
subjectAltName=IP:127.0.0.1\n",
    )
    .unwrap();
    let run = |command: &mut Command| {
        let out = command.current_dir(root).output().unwrap();
        assert!(
            out.status.success(),
            "openssl: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    };
    run(Command::new("openssl").args([
        "req",
        "-new",
        "-newkey",
        "ec",
        "-pkeyopt",
        "ec_paramgen_curve:P-256",
        "-noenc",
        "-subj",
        "/CN=OpenNAS Gate B proxy",
        "-keyout",
        "proxy.key",
        "-out",
        "proxy.csr",
    ]));
    run(Command::new("openssl")
        .args(["x509", "-req", "-in", "proxy.csr", "-CA"])
        .arg(ca)
        .arg("-CAkey")
        .arg(ca.with_file_name("ca.key"))
        .args([
            "-set_serial",
            &format!("0x{}", Uuid::new_v4().simple()),
            "-days",
            "1",
            "-sha256",
            "-extfile",
            "extensions",
            "-out",
            "proxy.pem",
        ]));
    let cert = CertificateDer::from_pem_file(root.join("proxy.pem")).unwrap();
    let key = PrivateKeyDer::from_pem_file(root.join("proxy.key")).unwrap();
    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![cert], key)
        .unwrap()
}

type Body = UnsyncBoxBody<Bytes, io::Error>;

fn full(bytes: impl Into<Bytes>) -> Body {
    Full::new(bytes.into())
        .map_err(|never| match never {})
        .boxed_unsync()
}

fn stream_body(body: impl Stream<Item = Result<Bytes, io::Error>> + Send + 'static) -> Body {
    StreamBody::new(body.map_ok(Frame::data)).boxed_unsync()
}

fn copied_headers(mut headers: HeaderMap) -> HeaderMap {
    for name in [
        header::CONNECTION,
        header::HOST,
        header::TRANSFER_ENCODING,
        header::UPGRADE,
        header::TE,
        header::TRAILER,
        header::PROXY_AUTHORIZATION,
    ] {
        headers.remove(name);
    }
    headers.remove("keep-alive");
    headers
}

async fn proxy_request(
    request: Request<Incoming>,
    state: Arc<State>,
) -> Result<Response<Body>, io::Error> {
    let (parts, body) = request.into_parts();
    let path_and_query = parts
        .uri
        .path_and_query()
        .ok_or_else(|| io::Error::other("missing path"))?;
    let path = path_and_query.path();
    if !path.starts_with(state.upstream.path()) {
        return Err(io::Error::other(
            "proxy only forwards inside the test DAV root",
        ));
    }
    let upstream_url = state
        .upstream
        .join(path_and_query.as_str())
        .map_err(io::Error::other)?;
    if upstream_url.origin() != state.upstream.origin() {
        return Err(io::Error::other("unexpected upstream origin"));
    }
    let mut headers = copied_headers(parts.headers);
    if let Some(destination) = headers.get("Destination") {
        let destination = Url::parse(destination.to_str().map_err(io::Error::other)?)
            .map_err(io::Error::other)?;
        if destination.origin() != state.proxy.origin()
            || !destination.path().starts_with(state.upstream.path())
        {
            return Err(io::Error::other("unexpected proxy MOVE destination"));
        }
        let mut translated = destination;
        translated.set_port(state.upstream.port()).unwrap();
        headers.insert(
            "Destination",
            HeaderValue::from_str(translated.as_str()).unwrap(),
        );
    }
    let mut matching = state
        .rules
        .iter()
        .filter(|rule| rule.matches(parts.method.as_str(), path));
    let action = matching.next().map(|rule| rule.action.clone());
    assert!(
        matching.next().is_none(),
        "overlapping fault rules for {} {path}",
        parts.method
    );
    let destination = headers
        .get("Destination")
        .map(|value| value.to_str().unwrap().to_owned());
    let mut hit = Hit {
        method: parts.method.to_string(),
        path: path.into(),
        destination,
        if_match: headers
            .get(header::IF_MATCH)
            .map(|value| value.to_str().unwrap().to_owned()),
        upstream_status: None,
        request_bytes: None,
    };
    if let Some(Action::Status(code)) = action {
        state.hits.lock().unwrap().push(hit);
        let mut response = Response::new(full(Bytes::new()));
        *response.status_mut() = StatusCode::from_u16(code).unwrap();
        return Ok(response);
    }
    if let Some(Action::PauseBeforeUpstream(pause)) = &action {
        pause.wait().await;
    }
    let has_body = !body.is_end_stream();
    let incoming = body.into_data_stream().map_err(io::Error::other);
    let mut forward = state
        .client
        .request(parts.method, upstream_url)
        .headers(headers);
    let cut_bytes = Arc::new(AtomicUsize::new(0));
    if has_body {
        let outgoing = match action {
            Some(Action::ResetAfterRequestBodyBytes(limit)) => {
                reqwest::Body::wrap_stream(cut_request(incoming, limit, Arc::clone(&cut_bytes)))
            }
            Some(Action::CorruptRequestBody { offset }) => {
                reqwest::Body::wrap_stream(flip_at(incoming, offset))
            }
            _ => reqwest::Body::wrap_stream(incoming),
        };
        forward = forward.body(outgoing);
    }
    let result = forward.send().await;
    if matches!(action, Some(Action::ResetAfterRequestBodyBytes(_))) {
        hit.request_bytes = Some(cut_bytes.load(Ordering::Relaxed));
        hit.upstream_status = result
            .as_ref()
            .ok()
            .map(|response| response.status().as_u16());
        state.hits.lock().unwrap().push(hit);
        return Err(io::Error::new(
            io::ErrorKind::ConnectionReset,
            "scripted request reset",
        ));
    }
    let upstream = result.map_err(io::Error::other)?;
    let status = upstream.status();
    if action.is_some() {
        hit.upstream_status = Some(status.as_u16());
        state.hits.lock().unwrap().push(hit);
    }
    let mut headers = copied_headers(upstream.headers().clone());
    let body = match action {
        Some(Action::PauseAfterUpstreamCompletes(pause)) => {
            let bytes = upstream.bytes().await.map_err(io::Error::other)?;
            pause.wait().await;
            full(bytes)
        }
        Some(Action::DropResponseAfterUpstreamCompletes) => {
            upstream.bytes().await.map_err(io::Error::other)?;
            return Err(io::Error::new(
                io::ErrorKind::ConnectionReset,
                "scripted response drop",
            ));
        }
        Some(Action::CorruptResponseBody { offset }) => stream_body(flip_at(
            upstream.bytes_stream().map_err(io::Error::other),
            offset,
        )),
        Some(Action::AppendPropfindResponses(hrefs)) => {
            let mut xml = upstream.text().await.map_err(io::Error::other)?;
            let end = xml.find("</D:multistatus>").unwrap();
            let responses: String = hrefs
                .iter()
                .map(|href| {
                    format!(
                        "<D:response><D:href>{href}</D:href><D:propstat><D:prop>\
                 <D:resourcetype/><D:getcontentlength>9</D:getcontentlength>\
                 </D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response>"
                    )
                })
                .collect();
            xml.insert_str(end, &responses);
            headers.remove(header::CONTENT_LENGTH);
            full(xml)
        }
        _ => stream_body(upstream.bytes_stream().map_err(io::Error::other)),
    };
    let mut response = Response::new(body);
    *response.status_mut() = status;
    *response.headers_mut() = headers;
    Ok(response)
}

fn cut_request(
    input: impl Stream<Item = Result<Bytes, io::Error>> + Unpin,
    limit: usize,
    counter: Arc<AtomicUsize>,
) -> impl Stream<Item = Result<Bytes, io::Error>> {
    stream::try_unfold(
        (input, limit, counter),
        |(mut input, remaining, counter)| async move {
            if remaining == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::ConnectionReset,
                    "scripted upstream body reset",
                ));
            }
            let Some(bytes) = input.try_next().await? else {
                return Ok(None);
            };
            let take = remaining.min(bytes.len());
            counter.fetch_add(take, Ordering::Relaxed);
            Ok(Some((
                bytes.slice(..take),
                (input, remaining - take, counter),
            )))
        },
    )
}

fn flip_at(
    input: impl Stream<Item = Result<Bytes, io::Error>>,
    offset: usize,
) -> impl Stream<Item = Result<Bytes, io::Error>> {
    let mut offset = Some(offset);
    input.map_ok(move |bytes| match offset {
        Some(index) if index < bytes.len() => {
            offset = None;
            let mut changed = bytes.to_vec();
            changed[index] ^= 1;
            changed.into()
        }
        Some(index) => {
            offset = Some(index - bytes.len());
            bytes
        }
        None => bytes,
    })
}
