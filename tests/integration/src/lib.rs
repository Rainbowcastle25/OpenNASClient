//! Fixtures shared by the Gate B tests and the test-only crash process.

#![allow(clippy::unwrap_used)]

#[cfg(feature = "companion-tests")]
pub mod companion;

use std::{
    collections::BTreeMap,
    env, fmt, fs,
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Output},
    sync::Arc,
    time::Duration,
};

use opennas_backup::{CancellationToken, Engine, EngineConfig, ItemId, RunSummary};
use opennas_core::{
    Clock, ContentHash, Credentials, Secret, ServerConfig, StreamingHasher, TrustConfig,
    ZeroJitter, hash_reader, state::BackupState, time::ManualClock,
};
use opennas_protocol::{Transport, WebDavTransport};
use opennas_storage::{ItemRecord, Store};
use percent_encoding::percent_decode_str;
use reqwest::{
    Certificate, Client, Method, RequestBuilder, Response, StatusCode, Url, redirect, retry,
};
use serde::Deserialize;
use tempfile::TempDir;
use time::OffsetDateTime;
use uuid::Uuid;

pub const SIZES: [usize; 6] = [
    0,
    1,
    255 * 1024,
    256 * 1024 + 1,
    5 * 1024 * 1024,
    20 * 1024 * 1024,
];
pub const DEADLINE: Duration = Duration::from_secs(30);
pub type Snapshot = BTreeMap<String, ContentHash>;
pub type BackupEngine = Engine<WebDavTransport, TestClock, ZeroJitter>;

#[derive(Clone)]
pub struct Environment {
    pub base: Url,
    other_base: Url,
    pub ca_path: PathBuf,
    ca: String,
    credentials: Credentials,
    other_credentials: Credentials,
}

impl fmt::Debug for Environment {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Environment")
            .field("base", &self.base)
            .finish_non_exhaustive()
    }
}

impl Environment {
    pub fn load() -> Self {
        fn required(name: &str) -> String {
            env::var(name)
                .unwrap_or_else(|_| panic!("{name} must be set by scripts/webdav-test-env.sh test"))
        }
        let base = required("OPENNAS_TEST_WEBDAV_URL");
        let other_base = required("OPENNAS_TEST_WEBDAV_OTHER_URL");
        assert_eq!(base, "https://127.0.0.1:8443/dav/test/");
        assert_eq!(other_base, "https://127.0.0.1:8443/dav/other/");
        let ca_path = PathBuf::from(required("OPENNAS_TEST_CA"));
        let ca = fs::read_to_string(&ca_path).unwrap();
        Self {
            base: base.parse().unwrap(),
            other_base: other_base.parse().unwrap(),
            ca_path,
            ca,
            credentials: Credentials {
                username: required("OPENNAS_TEST_WEBDAV_USER"),
                password: Secret::new(required("OPENNAS_TEST_WEBDAV_PASSWORD")),
            },
            other_credentials: Credentials {
                username: required("OPENNAS_TEST_WEBDAV_OTHER_USER"),
                password: Secret::new(required("OPENNAS_TEST_WEBDAV_OTHER_PASSWORD")),
            },
        }
    }

    pub fn raw_client(&self) -> Client {
        Client::builder()
            .https_only(true)
            .no_proxy()
            .http1_only()
            .redirect(redirect::Policy::none())
            .retry(retry::never())
            .tls_built_in_root_certs(false)
            .add_root_certificate(Certificate::from_pem(self.ca.as_bytes()).unwrap())
            .timeout(DEADLINE)
            .build()
            .unwrap()
    }

    pub fn raw(&self) -> RawDav {
        RawDav {
            client: self.raw_client(),
            base: self.base.clone(),
            credentials: self.credentials.clone(),
        }
    }

    pub fn other(&self) -> RawDav {
        RawDav {
            client: self.raw_client(),
            base: self.other_base.clone(),
            credentials: self.other_credentials.clone(),
        }
    }

    pub fn transport(&self, base: Url, label: &str, wrong_password: bool) -> WebDavTransport {
        assert_eq!(base.scheme(), "https");
        assert_eq!(base.host_str(), Some("127.0.0.1"));
        let mut credentials = if base.path() == self.other_base.path() {
            self.other_credentials.clone()
        } else {
            assert_eq!(base.path(), self.base.path());
            self.credentials.clone()
        };
        if wrong_password {
            credentials.password = Secret::new("synthetic-incorrect-password".into());
        }
        WebDavTransport::new(
            ServerConfig {
                base_url: base,
                trust: TrustConfig::CustomCaPem(self.ca.clone()),
                device_label: label.into(),
            },
            credentials,
        )
        .unwrap()
    }
}

#[derive(Debug, Clone)]
pub struct TestClock(Arc<ManualClock>);

impl Default for TestClock {
    fn default() -> Self {
        Self(Arc::new(ManualClock::new(OffsetDateTime::UNIX_EPOCH)))
    }
}

impl Clock for TestClock {
    fn now(&self) -> OffsetDateTime {
        self.0.now()
    }
}

impl TestClock {
    pub fn advance(&self, duration: time::Duration) {
        self.0.advance(duration);
    }
}

pub fn make_engine<T: Transport>(
    store: Store,
    transport: T,
    clock: TestClock,
    label: &str,
) -> Engine<T, TestClock, ZeroJitter> {
    Engine::new(
        store,
        transport,
        clock,
        ZeroJitter,
        EngineConfig {
            // The folder includes this prefix. The store supplies its own independent
            // identity for temporary objects, including when two folders coincide.
            device_id: Uuid::nil(),
            device_label: label.into(),
            concurrency: 1,
        },
    )
}

#[derive(Debug)]
pub struct Fixture {
    pub env: Environment,
    pub clock: TestClock,
    pub label: String,
    pub db: PathBuf,
    pub source: PathBuf,
    _dir: TempDir,
}

impl Fixture {
    pub fn new(name: &str) -> Self {
        Self::with_label(format!("gate-b-{name}-{}", Uuid::new_v4().simple()))
    }

    pub fn with_label(label: String) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("source");
        fs::create_dir(&source).unwrap();
        Self {
            env: Environment::load(),
            clock: TestClock::default(),
            label,
            db: dir.path().join("backup.db"),
            source,
            _dir: dir,
        }
    }

    pub fn engine_to(&self, base: Url, wrong_password: bool) -> BackupEngine {
        make_engine(
            self.store(),
            self.env.transport(base, &self.label, wrong_password),
            self.clock.clone(),
            &self.label,
        )
    }

    pub fn engine(&self) -> BackupEngine {
        self.engine_to(self.env.base.clone(), false)
    }

    pub fn store(&self) -> Store {
        Store::open(&self.db).unwrap()
    }

    pub fn item(&self, id: ItemId) -> ItemRecord {
        self.store().get(id).unwrap().unwrap()
    }

    pub fn folder(&self) -> String {
        format!("{}-00000000", self.label)
    }

    pub fn temp_folder(&self) -> String {
        format!(".opennas/tmp/{}", self.store().device_id())
    }

    pub fn seed(&self, name: &str, bytes: &[u8]) {
        seed(&self.source, name, bytes);
    }

    pub async fn enqueue(&self, engine: &BackupEngine, name: &str) -> ItemId {
        engine
            .enqueue_file(&self.source, Path::new(name))
            .await
            .unwrap()
    }

    pub async fn assert_verified(
        &self,
        id: ItemId,
        source: &Path,
        raw: &RawDav,
    ) -> (String, ContentHash) {
        let item = self.item(id);
        assert_eq!(item.state, BackupState::Verified, "{item:?}");
        assert!(item.verified_at.is_some());
        let relative = item.remote_path.unwrap().to_string();
        let source_bytes = fs::read(source).unwrap();
        let expected_hash = hash_file(source);
        assert_eq!(item.local_sha256, Some(expected_hash));
        assert_eq!(item.verified_sha256, Some(expected_hash));
        assert_eq!(item.source_size, source_bytes.len() as u64);
        let actual = raw.get(&relative).await;
        assert_eq!(hash(&actual), expected_hash, "{relative}");
        assert!(actual == source_bytes, "byte mismatch for {relative}");
        (relative, expected_hash)
    }

    pub async fn assert_backups(&self, ids_and_names: &[(ItemId, &str)]) -> Snapshot {
        let raw = self.env.raw();
        let mut expected = Snapshot::new();
        for &(id, name) in ids_and_names {
            let (path, hash) = self
                .assert_verified(id, &self.source.join(name), &raw)
                .await;
            assert_eq!(expected.insert(path, hash), None);
        }
        assert_eq!(raw.snapshot(&self.folder()).await, expected);
        expected
    }

    pub async fn assert_no_temps(&self) {
        assert_eq!(
            self.env.raw().snapshot(&self.temp_folder()).await,
            Snapshot::new()
        );
    }
}

pub async fn run(engine: &BackupEngine) -> RunSummary {
    tokio::time::timeout(DEADLINE, engine.run_until_idle(CancellationToken::new()))
        .await
        .unwrap_or_else(|_| panic!("backup did not become idle within {DEADLINE:?}"))
        .unwrap()
}

pub fn docker_webdav(args: &[&str]) -> std::io::Result<Output> {
    Command::new("docker")
        .current_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/../.."))
        .args(["compose", "exec", "-T", "webdav"])
        .args(args)
        .output()
}

pub fn seed(root: &Path, name: &str, bytes: &[u8]) {
    let path = root.join(name);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, bytes).unwrap();
}

pub fn generate(path: &Path, size: usize) {
    let mut file = fs::File::create(path).unwrap();
    let mut state = 0xD12A_593B_u32;
    let mut buffer = [0u8; 8192];
    let mut remaining = size;
    while remaining != 0 {
        let amount = remaining.min(buffer.len());
        for byte in &mut buffer[..amount] {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            *byte = state as u8;
        }
        file.write_all(&buffer[..amount]).unwrap();
        remaining -= amount;
    }
}

pub fn hash(bytes: &[u8]) -> ContentHash {
    let mut hasher = StreamingHasher::new();
    hasher.update(bytes);
    hasher.finalize().0
}

pub fn hash_file(path: &Path) -> ContentHash {
    hash_reader(fs::File::open(path).unwrap(), 256 * 1024)
        .unwrap()
        .0
}

pub struct RawDav {
    client: Client,
    base: Url,
    credentials: Credentials,
}

impl fmt::Debug for RawDav {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RawDav")
            .field("base", &self.base)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Deserialize)]
struct MultiStatus {
    #[serde(rename = "response", default)]
    responses: Vec<DavResponse>,
}

#[derive(Debug, Deserialize)]
struct DavResponse {
    href: String,
}

impl RawDav {
    fn url(&self, path: &str) -> Url {
        let mut url = self.base.clone();
        if !path.is_empty() {
            url.path_segments_mut()
                .unwrap()
                .pop_if_empty()
                .extend(path.split('/'));
        }
        url
    }

    fn request(&self, method: Method, url: Url) -> RequestBuilder {
        assert_eq!(url.origin(), self.base.origin());
        assert!(url.path().starts_with(self.base.path()));
        self.client.request(method, url).basic_auth(
            &self.credentials.username,
            Some(self.credentials.password.expose()),
        )
    }

    pub fn put_request(&self, path: &str) -> RequestBuilder {
        self.request(Method::PUT, self.url(path))
            .header("If-None-Match", "*")
    }

    pub async fn seed(&self, path: &str, bytes: &[u8]) {
        if let Some((parent, _)) = path.rsplit_once('/') {
            let mut dir = String::new();
            for segment in parent.split('/') {
                dir.push_str(segment);
                dir.push('/');
                let status = self
                    .request(Method::from_bytes(b"MKCOL").unwrap(), self.url(&dir))
                    .send()
                    .await
                    .unwrap()
                    .status();
                assert!(
                    matches!(status, StatusCode::CREATED | StatusCode::METHOD_NOT_ALLOWED),
                    "MKCOL {dir}: {status}"
                );
            }
        }
        let status = self
            .put_request(path)
            .body(bytes.to_vec())
            .send()
            .await
            .unwrap()
            .status();
        assert_eq!(status, StatusCode::CREATED, "raw PUT {path}");
    }

    pub async fn propfind(&self, path: &str, depth: &str) -> Response {
        self.propfind_at(self.url(path), depth).await
    }

    async fn propfind_at(&self, url: Url, depth: &str) -> Response {
        self.request(Method::from_bytes(b"PROPFIND").unwrap(), url)
            .header("Depth", depth)
            .header("Content-Type", "application/xml")
            .body(r#"<propfind xmlns="DAV:"><prop><resourcetype/></prop></propfind>"#)
            .send()
            .await
            .unwrap()
    }

    pub async fn get(&self, path: &str) -> bytes::Bytes {
        self.request(Method::GET, self.url(path))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .bytes()
            .await
            .unwrap()
    }

    pub async fn snapshot(&self, path: &str) -> Snapshot {
        let mut result = Snapshot::new();
        let start = if path.is_empty() {
            self.base.clone()
        } else {
            self.url(&format!("{}/", path.trim_end_matches('/')))
        };
        let mut pending = vec![start];
        let mut seen = std::collections::BTreeSet::new();
        while let Some(dir) = pending.pop() {
            assert!(seen.insert(dir.clone()), "duplicate directory {dir}");
            let response = self.propfind_at(dir.clone(), "1").await;
            if seen.len() == 1 && response.status() == StatusCode::NOT_FOUND {
                return result;
            }
            assert_eq!(response.status(), StatusCode::MULTI_STATUS, "{dir}");
            let listing: MultiStatus =
                quick_xml::de::from_str(&response.text().await.unwrap()).unwrap();
            let mut has_collection = false;
            for entry in listing.responses {
                let url = self.base.join(&entry.href).unwrap();
                if url == dir {
                    assert!(!has_collection, "duplicate collection response for {dir}");
                    has_collection = true;
                    continue;
                }
                let child = url.path().strip_prefix(dir.path()).unwrap();
                assert!(
                    !child.is_empty() && !child.trim_end_matches('/').contains('/'),
                    "unexpected child {url} of {dir}"
                );
                if child.ends_with('/') {
                    pending.push(url);
                    continue;
                }
                let path = percent_decode_str(url.path().strip_prefix(self.base.path()).unwrap())
                    .decode_utf8()
                    .unwrap()
                    .into_owned();
                let mut body = self
                    .request(Method::GET, url)
                    .send()
                    .await
                    .unwrap()
                    .error_for_status()
                    .unwrap();
                let mut hasher = StreamingHasher::new();
                while let Some(bytes) = body.chunk().await.unwrap() {
                    hasher.update(&bytes);
                }
                assert_eq!(result.insert(path, hasher.finalize().0), None);
            }
            assert!(has_collection, "missing collection response for {dir}");
        }
        result
    }
}
