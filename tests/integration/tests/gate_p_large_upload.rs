#![allow(clippy::unwrap_used)]

//! Separate binary: each Gate P binary keeps at most five links outstanding,
//! the companion's active-link cap.

use std::sync::Arc;

use base64::{Engine, engine::general_purpose::STANDARD};
use opennas_core::TrustConfig;
use opennas_integration_tests::{
    DEADLINE,
    companion::{Admin, pair_device},
};
use opennas_protocol::test_util::tls_config;
use rustls::pki_types::ServerName;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    time::timeout,
};
use tokio_rustls::TlsConnector;

#[tokio::test]
async fn dav_accepts_uploads_larger_than_apaches_default_body_limit() {
    let admin = Admin::connected().await;
    let (link, _) = admin.issue_link().await;
    let (account, credentials) = pair_device(&link, "Gate P large upload", 10).await;
    let path = account
        .config
        .base_url
        .join("gate-p-over-1-gib.bin")
        .unwrap();
    let base = &account.config.base_url;
    let authority = format!("{}:{}", base.host_str().unwrap(), base.port().unwrap());
    let tls = tls_config(TrustConfig::PinnedLeafSha256(link.leaf_sha256)).unwrap();
    let tcp = TcpStream::connect(&authority).await.unwrap();
    let mut stream = TlsConnector::from(Arc::new(tls))
        .connect(ServerName::try_from("127.0.0.1").unwrap(), tcp)
        .await
        .unwrap();
    // Apache 2.4.54+ defaults LimitRequestBody to 1 GiB and answers 413 before
    // reading the body. Without that limit, mod_dav asks for the body instead.
    let auth = STANDARD.encode(format!(
        "{}:{}",
        credentials.username,
        credentials.password.expose()
    ));
    let request = format!(
        "PUT {} HTTP/1.1\r\nHost: {authority}\r\nAuthorization: Basic {auth}\r\n\
         Content-Length: {}\r\nExpect: 100-continue\r\n\r\n",
        path.path(),
        (1u64 << 30) + 1,
    );
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut head = [0; 12];
    timeout(DEADLINE, stream.read_exact(&mut head))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(&head, b"HTTP/1.1 100", "{}", String::from_utf8_lossy(&head));
}
