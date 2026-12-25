//! HTTPS admin and pairing setup shared by the loopback companion tests.

use std::{env, fmt, fs, path::PathBuf};

use opennas_core::{
    ClaimRequest, ContentHash, Credentials, DeviceSecret, PAIRING_PROTOCOL_VERSION, PairingLink,
    Platform, Secret, TrustConfig,
};
use opennas_protocol::{pair, test_util::tls_config};
use rand::{SeedableRng, rngs::StdRng};
use reqwest::{Client, RequestBuilder, Response, StatusCode, Url, header, redirect, retry, tls};
use rustls::pki_types::{CertificateDer, pem::PemObject};
use tokio::sync::OnceCell;
use uuid::Uuid;

use crate::{DEADLINE, hash};

const HOME: &str = "/admin/";
const ORIGIN: &str = "https://127.0.0.1:18443/";

pub struct Admin {
    origin: Url,
    pin: ContentHash,
    client: Client,
}

impl fmt::Debug for Admin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Admin")
            .field("origin", &self.origin)
            .finish_non_exhaustive()
    }
}

impl Admin {
    pub async fn connected() -> &'static Self {
        static ADMIN: OnceCell<Admin> = OnceCell::const_new();
        ADMIN.get_or_init(Self::connect).await
    }

    async fn connect() -> Self {
        let origin = required_env("OPENNAS_TEST_COMPANION_URL");
        assert_eq!(origin, ORIGIN);
        let pem = fs::read(certificate_path()).unwrap();
        let leaf = CertificateDer::from_pem_slice(&pem).unwrap();
        let pin = hash(leaf.as_ref());
        let admin = Self {
            origin: origin.parse().unwrap(),
            pin,
            client: client(pin, true),
        };

        let password = Secret::new(required_env("OPENNAS_TEST_COMPANION_ADMIN_PASSWORD"));
        let page = html(admin.get(HOME).send().await.unwrap()).await;
        let mut form = vec![
            ("csrf", attribute(page.expose(), r#"name="csrf" value=""#)),
            ("password", password.expose()),
        ];
        let action = if page.expose().contains(r#"action="/admin/setup""#) {
            form.push(("confirmation", password.expose()));
            "/admin/setup"
        } else {
            assert!(page.expose().contains(r#"action="/admin/login""#));
            "/admin/login"
        };
        assert_admin_redirect(admin.post(action).form(&form).send().await.unwrap());

        let response = admin.get(HOME).send().await.unwrap();
        let peer = response.extensions().get::<tls::TlsInfo>().unwrap();
        let negotiated_pin = hash(peer.peer_certificate().unwrap());
        let page = html(response).await;
        let displayed: ContentHash = attribute(page.expose(), r#"data-fingerprint=""#)
            .parse()
            .unwrap();
        assert_eq!(displayed, negotiated_pin);
        assert_eq!(displayed, admin.pin);
        admin
    }

    pub fn url(&self, path: &str) -> Url {
        assert!(path.starts_with('/') && !path.starts_with("//"));
        self.origin.join(path).unwrap()
    }

    pub fn get(&self, path: &str) -> RequestBuilder {
        self.client.get(self.url(path))
    }

    pub fn post(&self, path: &str) -> RequestBuilder {
        self.client.post(self.url(path))
    }

    pub fn without_session(&self) -> Client {
        client(self.pin, false)
    }

    pub async fn issue_link(&self) -> (PairingLink, u32) {
        let dashboard = html(self.get(HOME).send().await.unwrap()).await;
        let csrf = form_csrf(&dashboard, "/admin/links");
        let page = html(
            self.post("/admin/links")
                .form(&[("csrf", csrf)])
                .send()
                .await
                .unwrap(),
        )
        .await;
        let link = PairingLink::parse(attribute(page.expose(), r#"data-link=""#)).unwrap();
        assert_eq!(link.origin, self.origin);
        assert_eq!(link.leaf_sha256, self.pin);
        let seconds = attribute(page.expose(), r#"data-seconds=""#)
            .parse()
            .unwrap();
        (link, seconds)
    }

    pub async fn revoke(&self, username: &str) {
        let id: Uuid = username.strip_prefix("device-").unwrap().parse().unwrap();
        let path = format!("/admin/devices/{id}/revoke");
        let confirmation = html(self.get(&path).send().await.unwrap()).await;
        let csrf = form_csrf(&confirmation, &path);
        assert_admin_redirect(
            self.post(&path)
                .form(&[("csrf", csrf)])
                .send()
                .await
                .unwrap(),
        );
    }
}

pub fn certificate_path() -> PathBuf {
    required_env("OPENNAS_TEST_COMPANION_CERT").into()
}

fn required_env(name: &str) -> String {
    env::var(name)
        .unwrap_or_else(|_| panic!("{name} must be set by scripts/companion-test-env.sh test"))
}

fn client(pin: ContentHash, cookies: bool) -> Client {
    Client::builder()
        .use_preconfigured_tls(tls_config(TrustConfig::PinnedLeafSha256(pin)).unwrap())
        .https_only(true)
        .http1_only()
        .no_proxy()
        .redirect(redirect::Policy::none())
        .retry(retry::never())
        .timeout(DEADLINE)
        .pool_max_idle_per_host(0)
        .cookie_store(cookies)
        .tls_info(true)
        .build()
        .unwrap()
}

fn assert_admin_redirect(response: Response) {
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert_eq!(response.headers()[header::LOCATION], HOME);
}

fn form_csrf<'a>(page: &'a Secret<String>, action: &str) -> &'a str {
    let form = page
        .expose()
        .split_once(&format!(r#"<form method="post" action="{action}">"#))
        .unwrap_or_else(|| panic!("missing form for {action}"))
        .1
        .split_once("</form>")
        .unwrap()
        .0;
    attribute(form, r#"name="csrf" value=""#)
}

fn attribute<'a>(html: &'a str, prefix: &str) -> &'a str {
    html.split_once(prefix)
        .and_then(|(_, value)| value.split_once('"'))
        .unwrap_or_else(|| panic!("missing fixture HTML attribute {prefix}"))
        .0
}

async fn html(mut response: Response) -> Secret<String> {
    assert_eq!(response.status(), StatusCode::OK);
    const MAX_HTML: usize = 128 * 1024;
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.unwrap() {
        assert!(chunk.len() <= MAX_HTML - body.len());
        body.extend_from_slice(&chunk);
    }
    Secret::new(String::from_utf8(body).unwrap())
}

pub fn claim_request(link: &PairingLink, name: &str, seed: u64) -> ClaimRequest {
    ClaimRequest {
        v: PAIRING_PROTOCOL_VERSION,
        tok: link.token.clone(),
        device_name: name.into(),
        platform: Platform::Linux,
        client_version: env!("CARGO_PKG_VERSION").into(),
        secret: DeviceSecret::generate(&mut StdRng::seed_from_u64(seed)),
    }
}

pub async fn pair_device(
    link: &PairingLink,
    name: &str,
    seed: u64,
) -> (pair::PairedAccount, Credentials) {
    let info = pair::fetch_info(link).await.unwrap();
    assert_eq!(info.name, link.name);
    let request = claim_request(link, name, seed);
    let account = pair::claim(link, &request).await.unwrap();
    assert_eq!(account.config.base_url, link.origin.join("/dav/").unwrap());
    assert_eq!(
        account.config.trust,
        TrustConfig::PinnedLeafSha256(link.leaf_sha256)
    );
    let credentials = Credentials {
        username: account.username.clone(),
        password: request.secret.into_secret(),
    };
    (account, credentials)
}
