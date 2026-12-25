use std::{fs, path::Path};

use axum::{
    body::{Body, to_bytes},
    http::{Method, Request},
};
use opennas_core::{
    ManualClock,
    pairing::{DeviceSecret, PairingToken, Platform},
};
use tempfile::TempDir;
use tower::ServiceExt;

use super::*;
use crate::security::digest;

const PASSWORD: &str = "synthetic-admin-password";

struct Fixture {
    directory: TempDir,
    clock: Arc<ManualClock>,
    app: Arc<App>,
    router: Router,
}

impl Fixture {
    fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let clock = Arc::new(ManualClock::new(OffsetDateTime::UNIX_EPOCH));
        let app = Arc::new(
            App::new(
                Identity::new("<OpenNAS>".into(), None).unwrap(),
                digest(b"synthetic leaf"),
                clock.clone(),
                StdRng::seed_from_u64(8),
                Store::new(directory.path().into()),
            )
            .unwrap(),
        );
        let router = router(app.clone());
        Self {
            directory,
            clock,
            app,
            router,
        }
    }

    async fn send(&self, request: Request<Body>) -> Response {
        self.router.clone().oneshot(request).await.unwrap()
    }

    async fn page(&self, cookie: Option<&str>) -> Response {
        let mut request = request(Method::GET, ADMIN_HOME);
        if let Some(cookie) = cookie {
            request = request.header(header::COOKIE, cookie);
        }
        self.send(request.body(Body::empty()).unwrap()).await
    }

    async fn form(&self, path: &str, cookie: Option<&str>, body: String) -> Response {
        let mut request = request(Method::POST, path)
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded");
        if let Some(cookie) = cookie {
            request = request.header(header::COOKIE, cookie);
        }
        self.send(request.body(Body::from(body)).unwrap()).await
    }

    async fn establish_admin(&self) -> (String, String) {
        let (preauth, csrf) = password_challenge(self.page(None).await).await;
        let response = self
            .form(
                "/admin/setup",
                Some(&preauth),
                format!("csrf={csrf}&password={PASSWORD}&confirmation={PASSWORD}",),
            )
            .await;
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        let session = set_cookie(&response, SESSION);
        assert!(session.ends_with("; Secure; HttpOnly; SameSite=Strict; Path=/admin/"));
        let session = cookie_pair(session);
        let dashboard = read_body(self.page(Some(&session)).await).await;
        assert!(dashboard.contains("data-fingerprint="));
        assert!(dashboard.contains("&lt;OpenNAS&gt;"));
        assert!(!dashboard.contains(PASSWORD));
        assert!(!dashboard.contains(session.split_once('=').unwrap().1));
        (session, form_csrf(&dashboard).to_owned())
    }

    async fn issue_link(&self, session: &str, csrf: &str) -> PairingLink {
        let response = self
            .form("/admin/links", Some(session), format!("csrf={csrf}"))
            .await;
        assert_eq!(response.status(), StatusCode::OK);
        let page = read_body(response).await;
        let (_, rest) = page.split_once(r#"id="pair-link" data-link=""#).unwrap();
        let link = PairingLink::parse(rest.split('"').next().unwrap()).unwrap();
        assert!(!page.contains(link.token.expose()));
        let hash = digest(link.token.expose().as_bytes());
        assert!(page.contains(&format!(r#"data-link-hash="{hash}""#)));
        link
    }

    async fn claim(&self, request_body: &ClaimRequest) -> Response {
        self.send(
            request(Method::POST, "/pair/v1/claim")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(serde_json::to_vec(request_body).unwrap()))
                .unwrap(),
        )
        .await
    }
}

#[tokio::test]
async fn link_status_reports_only_the_requested_successful_claim() {
    let fixture = Fixture::new();
    let (session, csrf) = fixture.establish_admin().await;
    let first = fixture.issue_link(&session, &csrf).await;
    let second = fixture.issue_link(&session, &csrf).await;
    let status = |cookie: &str, token: &PairingToken| {
        request(Method::GET, "/admin/status")
            .header(header::COOKIE, cookie)
            .header(LINK_HASH, digest(token.expose().as_bytes()).to_string())
            .body(Body::empty())
            .unwrap()
    };

    assert_eq!(
        fixture
            .claim(&claim_with(first.token.clone()))
            .await
            .status(),
        StatusCode::CREATED
    );
    assert_eq!(
        fixture.send(status("", &first.token)).await.status(),
        StatusCode::UNAUTHORIZED
    );
    for (link, expected) in [(&first, true), (&second, false)] {
        let response = fixture.send(status(&session, &link.token)).await;
        assert_eq!(response.status(), StatusCode::OK);
        let body: serde_json::Value = serde_json::from_str(&read_body(response).await).unwrap();
        assert_eq!(body["link_claimed"], expected);
    }
    assert_eq!(
        fixture.claim(&claim_with(second.token)).await.status(),
        StatusCode::CREATED
    );
}

fn request(method: Method, path: &str) -> axum::http::request::Builder {
    Request::builder()
        .method(method)
        .uri(path)
        .header(CLIENT_IP, "127.0.0.1")
        .header(header::HOST, "example.local:8443")
}

fn set_cookie<'a>(response: &'a Response, name: &str) -> &'a str {
    response
        .headers()
        .get_all(header::SET_COOKIE)
        .iter()
        .map(|cookie| {
            assert!(cookie.is_sensitive());
            cookie.to_str().unwrap()
        })
        .find(|cookie| cookie.split_once('=').unwrap().0 == name)
        .unwrap()
}

fn cookie_pair(cookie: &str) -> String {
    cookie.split_once(';').unwrap().0.to_owned()
}

fn form_csrf(page: &str) -> &str {
    page.split_once(r#"name="csrf" value=""#)
        .unwrap()
        .1
        .split('"')
        .next()
        .unwrap()
}

async fn password_challenge(response: Response) -> (String, String) {
    let cookie = set_cookie(&response, FORM_COOKIE);
    assert!(cookie.ends_with("; Secure; HttpOnly; SameSite=Strict; Path=/; Max-Age=900"));
    let cookie = cookie_pair(cookie);
    let page = read_body(response).await;
    let csrf = form_csrf(&page).to_owned();
    assert_eq!(cookie.split_once('=').unwrap().1, csrf);
    (cookie, csrf)
}

async fn read_body(response: Response) -> String {
    String::from_utf8(
        to_bytes(response.into_body(), 128 * 1024)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap()
}

fn claim_with(token: PairingToken) -> ClaimRequest {
    ClaimRequest {
        v: PAIRING_PROTOCOL_VERSION,
        tok: token,
        device_name: "Test <device>".into(),
        platform: Platform::Linux,
        client_version: "0.1.0".into(),
        secret: DeviceSecret::generate(&mut StdRng::seed_from_u64(9)),
    }
}

fn read_passwd(directory: &Path) -> String {
    fs::read_to_string(directory.join("devices.htpasswd")).unwrap()
}

#[tokio::test]
async fn source_filter_rejects_missing_untrusted_and_duplicate_headers() {
    let fixture = Fixture::new();
    for header in [None, Some("8.8.8.8"), Some("127.0.0.1, 127.0.0.1")] {
        let mut request = Request::builder().uri("/pair/v1/info");
        if let Some(value) = header {
            request = request.header(CLIENT_IP, value);
        }
        let response = fixture.send(request.body(Body::empty()).unwrap()).await;
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
        assert_eq!(
            response.headers()[header::X_CONTENT_TYPE_OPTIONS],
            "nosniff"
        );
        assert_eq!(response.headers()[header::REFERRER_POLICY], "no-referrer");
        assert_eq!(response.headers()[header::CONTENT_SECURITY_POLICY], POLICY);
    }
    let response = fixture
        .send(
            request(Method::GET, "/pair/v1/info")
                .header(CLIENT_IP, "127.0.0.1")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);

    let response = fixture
        .send(
            request(Method::GET, "/pair/v1/info")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let info: CompanionInfo = serde_json::from_str(&read_body(response).await).unwrap();
    assert_eq!(info.v, PAIRING_PROTOCOL_VERSION);
    assert_eq!(info.name, "<OpenNAS>");
    assert_eq!(info.version, VERSION);
}

#[tokio::test]
async fn setup_requires_double_submit_and_closes_at_the_original_deadline() {
    let fixture = Fixture::new();
    let (cookie, csrf) = password_challenge(fixture.page(None).await).await;
    let form = format!("csrf={csrf}&password={PASSWORD}&confirmation={PASSWORD}");
    assert_eq!(
        fixture
            .form("/admin/setup", None, form.clone())
            .await
            .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        fixture
            .form(
                "/admin/setup",
                Some(&cookie),
                format!("csrf={csrf}&password={PASSWORD}&confirmation=wrong",)
            )
            .await
            .status(),
        StatusCode::BAD_REQUEST
    );
    fixture.clock.advance(crate::security::SETUP_TTL);
    let response = fixture.form("/admin/setup", Some(&cookie), form).await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    assert!(
        read_body(response)
            .await
            .contains("Recreate the state volume")
    );
    assert!(
        fixture
            .app
            .inner
            .lock()
            .await
            .persistent
            .admin_hash
            .is_none()
    );
}

#[tokio::test]
async fn login_lockout_expires_and_logout_requires_csrf() {
    let fixture = Fixture::new();
    fixture.establish_admin().await;
    let (cookie, csrf) = password_challenge(fixture.page(None).await).await;
    let correct = format!("csrf={csrf}&password={PASSWORD}");
    assert_eq!(
        fixture
            .form("/admin/login", None, correct.clone())
            .await
            .status(),
        StatusCode::FORBIDDEN
    );
    for _ in 0..5 {
        let response = fixture
            .form(
                "/admin/login",
                Some(&cookie),
                format!("csrf={csrf}&password=wrong-password"),
            )
            .await;
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        assert!(!read_body(response).await.contains("wrong-password"));
    }
    assert_eq!(
        fixture
            .form("/admin/login", Some(&cookie), correct.clone())
            .await
            .status(),
        StatusCode::TOO_MANY_REQUESTS
    );
    fixture.clock.advance(Duration::minutes(15));
    let response = fixture.form("/admin/login", Some(&cookie), correct).await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    let session = cookie_pair(set_cookie(&response, SESSION));
    assert_eq!(
        fixture
            .form("/admin/logout", Some(&session), "".into())
            .await
            .status(),
        StatusCode::FORBIDDEN
    );
    let dashboard = read_body(fixture.page(Some(&session)).await).await;
    let response = fixture
        .form(
            "/admin/logout",
            Some(&session),
            format!("csrf={}", form_csrf(&dashboard)),
        )
        .await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert!(set_cookie(&response, SESSION).ends_with("Max-Age=0"));
    assert!(
        !read_body(fixture.page(Some(&session)).await)
            .await
            .contains("data-fingerprint")
    );
}

/// Every cookie a browser would keep from a response.
fn kept_cookies(response: &Response) -> String {
    let cookies: Vec<_> = response
        .headers()
        .get_all(header::SET_COOKIE)
        .iter()
        .map(|cookie| cookie.to_str().unwrap())
        .filter(|cookie| !cookie.ends_with("; Max-Age=0"))
        .map(cookie_pair)
        .collect();
    cookies.join("; ")
}

/// Signs in from the one address that everybody seems to have behind Docker NAT.
async fn sign_in(router: &Router, browser: &str, password: &str) -> Response {
    let send = |request| router.clone().oneshot(request);
    let page = send(
        request(Method::GET, ADMIN_HOME)
            .body(Body::empty())
            .unwrap(),
    );
    let (form, csrf) = password_challenge(page.await.unwrap()).await;
    send(
        request(Method::POST, "/admin/login")
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .header(header::COOKIE, format!("{form}; {browser}"))
            .body(Body::from(format!("csrf={csrf}&password={password}")))
            .unwrap(),
    )
    .await
    .unwrap()
}

/// Sets the password and returns what that browser keeps, without its session.
async fn owners_browser(fixture: &Fixture) -> String {
    let (preauth, csrf) = password_challenge(fixture.page(None).await).await;
    let form = format!("csrf={csrf}&password={PASSWORD}&confirmation={PASSWORD}");
    let response = fixture.form("/admin/setup", Some(&preauth), form).await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    let kept = kept_cookies(&response);
    let kept: Vec<_> = kept
        .split("; ")
        .filter(|cookie| !cookie.starts_with(SESSION))
        .collect();
    kept.join("; ")
}

#[tokio::test]
async fn wrong_passwords_from_the_network_never_lock_out_the_owners_browser() {
    let fixture = Fixture::new();
    let owner = owners_browser(&fixture).await;
    let mut refused = 0;
    for _ in 0..30 {
        let response = sign_in(&fixture.router, "", "guess-from-the-network").await;
        refused += usize::from(response.status() == StatusCode::TOO_MANY_REQUESTS);
    }
    // The attacker still gets five guesses.
    assert_eq!(refused, 25);
    let response = sign_in(&fixture.router, &owner, PASSWORD).await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);

    // So does the owner's browser, on its own budget. Its cookie isn't a login.
    let mut statuses = Vec::new();
    for _ in 0..6 {
        let response = sign_in(&fixture.router, &owner, "typo").await;
        statuses.push(response.status());
    }
    assert_eq!(statuses[..5], [StatusCode::UNAUTHORIZED; 5]);
    assert_eq!(statuses[5], StatusCode::TOO_MANY_REQUESTS);
    assert!(
        !read_body(fixture.page(Some(&owner)).await)
            .await
            .contains("data-fingerprint")
    );
}

#[tokio::test]
async fn a_made_up_browser_cookie_gets_no_extra_guesses() {
    let fixture = Fixture::new();
    owners_browser(&fixture).await;
    let mut checked = 0;
    for guess in 0..20 {
        let forged = format!("opennas_browser={guess:064x}");
        let response = sign_in(&fixture.router, &forged, "guess").await;
        checked += usize::from(response.status() == StatusCode::UNAUTHORIZED);
    }
    assert_eq!(checked, 5);
}

#[tokio::test]
async fn the_owners_browser_is_still_known_after_a_restart() {
    let fixture = Fixture::new();
    let owner = owners_browser(&fixture).await;
    let restarted = router(Arc::new(
        App::new(
            Identity::new("OpenNAS".into(), None).unwrap(),
            digest(b"synthetic leaf"),
            fixture.clock.clone(),
            StdRng::seed_from_u64(9),
            Store::new(fixture.directory.path().into()),
        )
        .unwrap(),
    ));
    for _ in 0..6 {
        sign_in(&restarted, "", "guess").await;
    }
    let blocked = sign_in(&restarted, "", PASSWORD).await;
    assert_eq!(blocked.status(), StatusCode::TOO_MANY_REQUESTS);
    let response = sign_in(&restarted, &owner, PASSWORD).await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    for entry in fs::read_dir(fixture.directory.path()).unwrap() {
        let path = entry.unwrap().path();
        if path.is_file() {
            let secret = owner.split_once('=').unwrap().1;
            assert!(!fs::read_to_string(path).unwrap().contains(secret));
        }
    }
}

#[tokio::test]
async fn a_valid_link_pairs_while_someone_floods_the_claim_api() {
    let fixture = Fixture::new();
    let (session, csrf) = fixture.establish_admin().await;
    let link = fixture.issue_link(&session, &csrf).await;
    let mut rng = StdRng::seed_from_u64(30);
    let mut statuses = Vec::new();
    for _ in 0..30 {
        let guess = claim_with(PairingToken::generate(&mut rng));
        statuses.push(fixture.claim(&guess).await.status());
    }
    assert_eq!(statuses[..10], [StatusCode::UNAUTHORIZED; 10]);
    assert_eq!(statuses[10..], [StatusCode::TOO_MANY_REQUESTS; 20]);
    let claim = claim_with(link.token);
    assert_eq!(fixture.claim(&claim).await.status(), StatusCode::CREATED);
    // Used once, it is as worthless as a guess.
    assert_eq!(
        fixture.claim(&claim).await.status(),
        StatusCode::TOO_MANY_REQUESTS
    );
}

#[tokio::test]
async fn claim_is_single_use_and_revoke_removes_the_credential_without_leaking_it() {
    let fixture = Fixture::new();
    let (session, csrf) = fixture.establish_admin().await;
    assert_eq!(
        fixture
            .form("/admin/links", None, format!("csrf={csrf}"))
            .await
            .status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        fixture
            .form("/admin/links", Some(&session), "csrf=wrong".into())
            .await
            .status(),
        StatusCode::FORBIDDEN
    );
    let link = fixture.issue_link(&session, &csrf).await;
    assert_eq!(link.origin.as_str(), "https://example.local:8443/");
    let claim = claim_with(link.token.clone());
    assert!(!format!("{link:?} {claim:?}").contains(link.token.expose()));
    assert!(!format!("{claim:?}").contains(claim.secret.expose()));
    let (first, second) = tokio::join!(fixture.claim(&claim), fixture.claim(&claim));
    let (created, rejected) = if first.status() == StatusCode::CREATED {
        (first, second)
    } else {
        (second, first)
    };
    assert_eq!(created.status(), StatusCode::CREATED);
    assert_eq!(rejected.status(), StatusCode::UNAUTHORIZED);
    let account_body = read_body(created).await;
    assert!(!account_body.contains(claim.secret.expose()));
    assert!(!account_body.contains(link.token.expose()));
    let account: ClaimResponse = serde_json::from_str(&account_body).unwrap();
    assert_eq!(account.dav_path, "/dav/");
    assert!(
        read_passwd(fixture.directory.path()).starts_with(&format!("{}:$6$", account.username))
    );

    let status = fixture
        .send(
            request(Method::GET, "/admin/status")
                .header(header::COOKIE, &session)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    let status: serde_json::Value = serde_json::from_str(&read_body(status).await).unwrap();
    assert_eq!(status["device_count"], 1);
    assert_eq!(status["recent_pairings"][0]["name"], claim.device_name);
    assert!(status["recent_pairings"][0].get("password_hash").is_none());

    let dashboard = read_body(fixture.page(Some(&session)).await).await;
    assert!(dashboard.contains("Test &lt;device&gt;"));
    assert!(dashboard.contains(r#"class="row new""#));
    for secret in [PASSWORD, link.token.expose(), claim.secret.expose()] {
        assert!(!dashboard.contains(secret));
    }

    let id = account.username.strip_prefix("device-").unwrap();
    let path = format!("/admin/devices/{id}/revoke");
    let confirmation = fixture
        .send(
            request(Method::GET, &path)
                .header(header::COOKIE, &session)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert!(read_body(confirmation).await.contains(r#"method="post""#));
    let missing = fixture.form(&path, Some(&session), "".into()).await;
    assert_eq!(missing.status(), StatusCode::FORBIDDEN);
    let revoked = fixture
        .form(&path, Some(&session), format!("csrf={csrf}"))
        .await;
    assert_eq!(revoked.status(), StatusCode::SEE_OTHER);
    assert!(read_passwd(fixture.directory.path()).is_empty());
}

#[tokio::test]
async fn claim_at_device_limit_consumes_the_token() {
    let fixture = Fixture::new();
    let (session, csrf) = fixture.establish_admin().await;
    let link = fixture.issue_link(&session, &csrf).await;
    let claim = claim_with(link.token);
    {
        let mut inner = fixture.app.inner.lock().await;
        let password_hash = PasswordHash::device(claim.secret.expose(), &mut inner.rng).unwrap();
        let mut next = inner.persistent.clone();
        for _ in 0..MAX_DEVICES {
            assert!(next.add_device(StoredDevice {
                device: Device {
                    id: random_uuid(&mut inner.rng),
                    name: "Device".into(),
                    platform: Platform::Linux,
                    created_at: fixture.clock.now(),
                },
                password_hash: password_hash.clone(),
            }));
        }
        fixture.app.commit(&mut inner, next).unwrap();
    }
    assert_eq!(fixture.claim(&claim).await.status(), StatusCode::CONFLICT);
    assert_eq!(
        fixture.claim(&claim).await.status(),
        StatusCode::UNAUTHORIZED
    );
}

#[tokio::test]
async fn failed_writes_and_cancelled_links_do_not_leave_a_reusable_token() {
    let fixture = Fixture::new();
    let (session, csrf) = fixture.establish_admin().await;
    let cancelled = fixture.issue_link(&session, &csrf).await;
    let response = fixture
        .form(
            "/admin/links/cancel",
            Some(&session),
            format!(
                "csrf={csrf}&token_hash={}",
                digest(cancelled.token.expose().as_bytes())
            ),
        )
        .await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert_eq!(
        fixture.claim(&claim_with(cancelled.token)).await.status(),
        StatusCode::UNAUTHORIZED
    );

    let link = fixture.issue_link(&session, &csrf).await;
    let claim = claim_with(link.token);
    let path = fixture.directory.path().join("devices.htpasswd");
    fs::remove_file(&path).unwrap();
    fs::create_dir(&path).unwrap();
    assert_eq!(
        fixture.claim(&claim).await.status(),
        StatusCode::SERVICE_UNAVAILABLE
    );
    assert!(fixture.app.inner.lock().await.persistent.devices.is_empty());
    assert_eq!(
        fixture.claim(&claim).await.status(),
        StatusCode::UNAUTHORIZED
    );
}

#[tokio::test]
async fn oversized_and_unvalidated_claims_do_not_consume_a_valid_token() {
    let fixture = Fixture::new();
    let (session, csrf) = fixture.establish_admin().await;
    let link = fixture.issue_link(&session, &csrf).await;
    let mut claim = claim_with(link.token);
    claim.v = 0;
    assert_eq!(
        fixture.claim(&claim).await.status(),
        StatusCode::BAD_REQUEST
    );
    claim.v = PAIRING_PROTOCOL_VERSION;
    let mut oversized = serde_json::to_string(&claim).unwrap();
    oversized.push_str(&" ".repeat(4096));
    let response = fixture
        .send(
            request(Method::POST, "/pair/v1/claim")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(oversized))
                .unwrap(),
        )
        .await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    assert_eq!(fixture.claim(&claim).await.status(), StatusCode::CREATED);
}
