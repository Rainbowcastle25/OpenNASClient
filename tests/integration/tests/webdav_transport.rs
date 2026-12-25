#![allow(clippy::unwrap_used)]

use std::{env, fs, panic, path::PathBuf, process, time::Duration};

use bytes::Bytes;
use futures_util::{FutureExt, TryStreamExt, stream};
use opennas_core::{
    ContentHash, Credentials, ErrorKind, RemotePath, Secret, ServerConfig, StreamingHasher,
    TrustConfig,
};
use opennas_protocol::{
    ByteStream, MoveOutcome, OwnedRemoteObject, PutCondition, Transport, TransportError,
    WebDavTransport,
};
use reqwest::{Certificate, Client, Method, RequestBuilder, StatusCode, Url, header, redirect};
use rustls::pki_types::{CertificateDer, pem::PemObject};
use uuid::Uuid;

const MIB: usize = 1024 * 1024;
const CHUNK_BYTES: usize = 64 * 1024;
const SMALL_BODY: &[u8] = b"Synthetic WebDAV bytes\n";
static FIXTURE_WRITES: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

struct Fixture {
    url: Url,
    credentials: Credentials,
    ca_path: PathBuf,
    leaf_path: PathBuf,
    certificate_subject: &'static str,
}

impl Fixture {
    async fn test_root() -> Self {
        Self::load("", "test").await
    }

    async fn other_root() -> Self {
        Self::load("OTHER_", "other").await
    }

    async fn load(env_prefix: &str, root: &str) -> Self {
        #[cfg(feature = "companion-tests")]
        if env::var_os("OPENNAS_TEST_COMPANION_URL").is_some() {
            return Self::companion().await;
        }
        // Keep the original two isolated, CA-signed roots for Gate B.
        let url = required_env(&format!("OPENNAS_TEST_WEBDAV_{env_prefix}URL"));
        assert_eq!(url, format!("https://127.0.0.1:8443/dav/{root}/"));
        let credentials = Credentials {
            username: required_env(&format!("OPENNAS_TEST_WEBDAV_{env_prefix}USER")),
            password: Secret::new(required_env(&format!(
                "OPENNAS_TEST_WEBDAV_{env_prefix}PASSWORD"
            ))),
        };
        let ca_path = PathBuf::from(required_env("OPENNAS_TEST_CA"));
        Self {
            url: Url::parse(&url).unwrap(),
            credentials,
            leaf_path: ca_path.with_file_name("server.pem"),
            ca_path,
            certificate_subject: "CN=localhost",
        }
    }

    #[cfg(feature = "companion-tests")]
    async fn companion() -> Self {
        use opennas_integration_tests::companion::{Admin, certificate_path, pair_device};
        use tokio::sync::OnceCell;

        static PAIRED: OnceCell<(Url, Credentials)> = OnceCell::const_new();
        let (url, credentials) = PAIRED
            .get_or_init(|| async {
                let admin = Admin::connected().await;
                let (link, _) = admin.issue_link().await;
                let (account, credentials) = pair_device(&link, "Gate P WebDAV transport", 9).await;
                (account.config.base_url, credentials)
            })
            .await;
        let leaf_path = certificate_path();
        Self {
            url: url.clone(),
            credentials: credentials.clone(),
            ca_path: leaf_path.clone(),
            leaf_path,
            certificate_subject: "CN=OpenNAS Companion",
        }
    }

    fn custom_ca(&self) -> TrustConfig {
        TrustConfig::CustomCaPem(fs::read_to_string(&self.ca_path).unwrap())
    }

    fn transport(&self, trust: TrustConfig) -> WebDavTransport {
        Self::transport_for(self.url.clone(), trust, self.credentials.clone())
    }

    fn transport_for(url: Url, trust: TrustConfig, credentials: Credentials) -> WebDavTransport {
        WebDavTransport::new(
            ServerConfig {
                base_url: url,
                trust,
                device_label: "integration".into(),
            },
            credentials,
        )
        .unwrap()
    }

    fn raw_client(&self) -> Client {
        Client::builder()
            .https_only(true)
            .no_proxy()
            .redirect(redirect::Policy::none())
            .timeout(Duration::from_secs(10))
            .tls_built_in_root_certs(false)
            .add_root_certificate(Certificate::from_pem(&fs::read(&self.ca_path).unwrap()).unwrap())
            .build()
            .unwrap()
    }

    fn authenticate(&self, request: RequestBuilder) -> RequestBuilder {
        request.basic_auth(
            &self.credentials.username,
            Some(self.credentials.password.expose()),
        )
    }

    async fn in_collection(&self, name: &str, test: impl AsyncFnOnce(Url)) {
        // Both roots share one tmpfs. The storage-full case must have it to itself.
        let _guard = FIXTURE_WRITES.lock().await;
        let url = self
            .url
            .join(&format!("transport-{}-{name}/", process::id()))
            .unwrap();
        let client = self.raw_client();
        let created = self
            .authenticate(client.request(Method::from_bytes(b"MKCOL").unwrap(), url.clone()))
            .send()
            .await
            .unwrap();
        assert_eq!(created.status(), StatusCode::CREATED);

        // Clean the isolated test collection even if an assertion fails.
        let result = panic::AssertUnwindSafe(test(url.clone()))
            .catch_unwind()
            .await;
        let cleanup = self.authenticate(client.delete(url)).send().await.unwrap();
        assert_eq!(cleanup.status(), StatusCode::NO_CONTENT);
        if let Err(panic) = result {
            panic::resume_unwind(panic);
        }
    }

    async fn seed_file(&self, target: Url, body: &'static [u8]) {
        let response = self
            .authenticate(self.raw_client().put(target))
            .header(header::IF_NONE_MATCH, "*")
            .body(body)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::CREATED);
    }
}

fn required_env(name: &str) -> String {
    env::var(name).unwrap_or_else(|_| {
        panic!("{name} is missing or invalid. Run scripts/webdav-test-env.sh test")
    })
}

fn fixture_path(path: &str) -> RemotePath {
    RemotePath::parse(path).unwrap()
}

fn tiny_body(bytes: &'static [u8]) -> ByteStream {
    Box::pin(stream::iter([Ok(Bytes::from_static(bytes))]))
}

fn chunk(index: usize) -> Bytes {
    // Vary both the bytes and the chunk number so dropped/reordered chunks change the digest.
    Bytes::from(
        (0..CHUNK_BYTES)
            .map(|offset| ((index + offset) % 251) as u8)
            .collect::<Vec<_>>(),
    )
}

fn large_body(count: usize) -> ByteStream {
    Box::pin(stream::iter((0..count).map(|index| Ok(chunk(index)))))
}

async fn stream_hash(mut body: ByteStream) -> (ContentHash, u64) {
    let mut hasher = StreamingHasher::new();
    while let Some(bytes) = body.try_next().await.unwrap() {
        hasher.update(&bytes);
    }
    hasher.finalize()
}

fn hash(bytes: &[u8]) -> (ContentHash, u64) {
    let mut hasher = StreamingHasher::new();
    hasher.update(bytes);
    hasher.finalize()
}

fn assert_status(error: TransportError, kind: ErrorKind, status: u16) {
    assert_eq!((error.kind, error.status), (kind, Some(status)), "{error}");
}

#[tokio::test]
async fn custom_ca_and_pinned_leaf_connect_but_wrong_pin_and_system_roots_fail() {
    let fixture = Fixture::test_root().await;
    let leaf = CertificateDer::from_pem_slice(&fs::read(&fixture.leaf_path).unwrap()).unwrap();
    let (pin, _) = hash(leaf.as_ref());
    let mut wrong_pin = *pin.as_bytes();
    wrong_pin[0] ^= 1;
    let wrong_pin = ContentHash::from_bytes(wrong_pin);

    for trust in [fixture.custom_ca(), TrustConfig::PinnedLeafSha256(pin)] {
        let outcome = fixture.transport(trust).list_base(10).await.unwrap();
        assert_eq!(outcome.skipped_invalid, 0);
    }

    let error = fixture
        .transport(TrustConfig::PinnedLeafSha256(wrong_pin))
        .list_base(10)
        .await
        .unwrap_err();
    assert_eq!(error.kind, ErrorKind::Permanent);
    assert_eq!(error.status, None);
    assert_eq!(error.message.as_str(), "WebDAV server certificate changed");
    let change = error.certificate_change.as_deref().unwrap();
    assert_eq!(change.fingerprint, pin);
    assert_eq!(change.subject, fixture.certificate_subject);
    assert!(change.not_before.ends_with('Z'));
    assert!(change.not_after > change.not_before);
    assert!(!error.to_string().contains(&pin.to_string()));

    let error = fixture
        .transport(TrustConfig::SystemRoots)
        .list_base(10)
        .await
        .unwrap_err();
    assert_eq!(error.kind, ErrorKind::Permanent);
    assert_eq!(error.status, None);
    assert_eq!(error.message.as_str(), "WebDAV TLS validation failed");
    assert!(error.certificate_change.is_none());
}

#[tokio::test]
async fn authentication_failure_is_sanitized_and_pauses_the_queue() {
    let fixture = Fixture::test_root().await;
    let password = "wrong-fixture-password";
    let mut credentials = fixture.credentials.clone();
    credentials.password = Secret::new(password.into());
    let transport = Fixture::transport_for(fixture.url.clone(), fixture.custom_ca(), credentials);

    let error = transport.list_base(10).await.unwrap_err();
    for rendered in [
        error.to_string(),
        format!("{error:?}"),
        format!("{transport:?}"),
    ] {
        assert!(!rendered.contains(password));
        assert!(!rendered.contains(&fixture.credentials.username));
        assert!(!rendered.contains(fixture.url.as_str()));
    }
    assert!(error.kind.pauses_queue());
    assert_status(error, ErrorKind::AuthRequired, 401);
}

#[tokio::test]
async fn lists_foreign_nfd_names_and_uses_their_original_hrefs_for_stat_and_get() {
    let fixture = Fixture::test_root().await;
    fixture
        .in_collection("foreign", async |base| {
            let nfd = base.join("Cafe%CC%81.txt").unwrap();
            fixture.seed_file(nfd, SMALL_BODY).await;
            fixture
                .seed_file(base.join("foreign.").unwrap(), b"invalid restore name")
                .await;
            let transport = Fixture::transport_for(
                base.clone(),
                fixture.custom_ca(),
                fixture.credentials.clone(),
            );

            let outcome = transport.list_base(10).await.unwrap();
            assert_eq!(outcome.skipped_invalid, 1);
            assert_eq!(outcome.entries.len(), 1);
            let entry = &outcome.entries[0];
            assert_eq!(entry.path.to_string(), "Café.txt");
            // Apache emits lowercase percent escapes even when PUT used uppercase escapes.
            assert_eq!(
                entry.raw_href(),
                base.join("Cafe%cc%81.txt").unwrap().path(),
            );
            assert!(transport.stat(&entry.path).await.unwrap().is_none());
            let stat = transport.stat_entry(entry).await.unwrap().unwrap();
            assert_eq!(&stat, entry);
            let (metadata, body) = transport.get_entry_stream(entry).await.unwrap();
            assert_eq!(metadata.raw_href(), entry.raw_href());
            assert_eq!(stream_hash(body).await, hash(SMALL_BODY));
        })
        .await;
}

#[tokio::test]
async fn streams_20_mib_and_never_clobbers_existing_files() {
    let fixture = Fixture::test_root().await;
    fixture
        .in_collection("stream", async |base| {
            let transport =
                Fixture::transport_for(base, fixture.custom_ca(), fixture.credentials.clone());
            let dir = fixture_path("Device/Photos");
            transport.ensure_dir_all(&dir).await.unwrap();
            transport.ensure_dir_all(&dir).await.unwrap();
            assert!(transport.stat(&dir).await.unwrap().unwrap().is_dir);

            let destination = fixture_path("Device/Photos/Cafe\u{301}.bin");
            assert!(transport.stat(&destination).await.unwrap().is_none());
            let transfer_id = Uuid::from_u128(1);
            let temp = OwnedRemoteObject::temp(Uuid::nil(), transfer_id);
            transport
                .ensure_dir_all(&temp.path().parent().unwrap())
                .await
                .unwrap();

            let len = 20 * MIB;
            transport
                .put_stream(
                    temp.path(),
                    large_body(len / CHUNK_BYTES),
                    len as u64,
                    PutCondition::IfNoneMatch,
                )
                .await
                .unwrap();
            assert_eq!(
                transport
                    .move_no_overwrite(temp.path(), &destination)
                    .await
                    .unwrap(),
                MoveOutcome::Moved,
            );
            assert!(transport.stat(temp.path()).await.unwrap().is_none());

            transport
                .put_stream(
                    temp.path(),
                    tiny_body(SMALL_BODY),
                    SMALL_BODY.len() as u64,
                    PutCondition::IfNoneMatch,
                )
                .await
                .unwrap();
            assert_eq!(
                transport
                    .move_no_overwrite(temp.path(), &destination)
                    .await
                    .unwrap(),
                MoveOutcome::DestinationExists,
            );
            assert_status(
                transport
                    .put_stream(
                        &destination,
                        tiny_body(SMALL_BODY),
                        SMALL_BODY.len() as u64,
                        PutCondition::IfNoneMatch,
                    )
                    .await
                    .unwrap_err(),
                ErrorKind::Conflict,
                412,
            );
            let error = transport.ensure_dir_all(&destination).await.unwrap_err();
            assert_eq!(error.kind, ErrorKind::Permanent);

            let listing = transport.list(&dir, 10).await.unwrap();
            assert_eq!(listing.skipped_invalid, 0);
            assert_eq!(listing.entries.len(), 1);
            let stat = transport.stat(&destination).await.unwrap().unwrap();
            assert_eq!(stat, listing.entries[0]);
            assert_eq!(stat.path.to_string(), "Device/Photos/Café.bin");
            assert_eq!(stat.len, Some(len as u64));
            assert!(!stat.is_dir);
            assert!(stat.etag.is_some());
            assert!(stat.modified.is_some());
            let (metadata, response) = transport.get_stream(&destination).await.unwrap();
            assert_eq!(metadata.len, Some(len as u64));
            assert_eq!(
                stream_hash(response).await,
                stream_hash(large_body(len / CHUNK_BYTES)).await
            );

            let (_, source) = transport.get_stream(temp.path()).await.unwrap();
            assert_eq!(stream_hash(source).await, hash(SMALL_BODY));
            assert!(
                OwnedRemoteObject::from_owned_record(destination.clone(), transfer_id, false)
                    .is_none()
            );
            let foreign =
                OwnedRemoteObject::from_owned_record(destination.clone(), transfer_id, true)
                    .unwrap();
            assert_eq!(
                transport.delete_owned(foreign).await.unwrap_err().kind,
                ErrorKind::InvalidInput
            );
            assert!(transport.stat(&destination).await.unwrap().is_some());

            let folder = OwnedRemoteObject::temp(Uuid::nil(), Uuid::from_u128(2));
            let folder_path = folder.path().clone();
            transport.ensure_dir_all(&folder_path).await.unwrap();
            assert_eq!(
                transport.delete_owned(folder).await.unwrap_err().kind,
                ErrorKind::InvalidInput
            );
            assert!(transport.stat(&folder_path).await.unwrap().unwrap().is_dir);

            let stale = OwnedRemoteObject::temp(Uuid::nil(), transfer_id)
                .with_temp_etag(Some("\"stale-temp-validator\""));
            assert_status(
                transport.delete_owned(stale).await.unwrap_err(),
                ErrorKind::Conflict,
                412,
            );
            let (_, body) = transport.get_stream(temp.path()).await.unwrap();
            assert_eq!(stream_hash(body).await, hash(SMALL_BODY));

            transport.delete_owned(temp).await.unwrap();
            let temp = OwnedRemoteObject::temp(Uuid::nil(), transfer_id);
            assert!(transport.stat(temp.path()).await.unwrap().is_none());
            transport.delete_owned(temp).await.unwrap();
        })
        .await;
}

#[tokio::test]
async fn tmpfs_exhaustion_maps_to_storage_full() {
    let fixture = Fixture::other_root().await;
    fixture
        .in_collection("full", async |base| {
            let transport =
                Fixture::transport_for(base, fixture.custom_ca(), fixture.credentials.clone());
            let len = 65 * MIB;
            let error = transport
                .put_stream(
                    &fixture_path("fills-tmpfs.bin"),
                    large_body(len / CHUNK_BYTES),
                    len as u64,
                    PutCondition::IfNoneMatch,
                )
                .await
                .unwrap_err();
            assert!(error.kind.pauses_queue(), "{error:?}");
            assert_status(error, ErrorKind::StorageFull, 507);
        })
        .await;
}
