use std::{collections::VecDeque, fmt, net::IpAddr, sync::Arc};

use axum::{
    Form, Json, Router,
    extract::{
        DefaultBodyLimit, Path, Request, State,
        rejection::{FormRejection, JsonRejection},
    },
    http::{
        HeaderMap, HeaderValue, StatusCode,
        header::{self, HeaderName},
    },
    middleware::{self, Next},
    response::{IntoResponse, Redirect, Response},
    routing::{get, post},
};
use opennas_core::{
    Clock, ContentHash, Secret,
    pairing::{ClaimRequest, ClaimResponse, CompanionInfo, PAIRING_PROTOCOL_VERSION, PairingLink},
};
use rand::{SeedableRng, rngs::StdRng};
use serde::{Deserialize, Deserializer, Serialize};
use time::{Duration, OffsetDateTime};
use tokio::sync::{Mutex, Notify, Semaphore};
use uuid::Uuid;

use crate::{
    admin,
    config::Identity,
    security::{
        Attempt, ClaimLimit, KnownBrowsers, LoginLimit, PairingTokens, PasswordHash, Sessions,
        cookie_token, lan_address, link_ttl, same_secret,
    },
    store::{Device, MAX_DEVICES, PersistentState, Store, StoreError, StoredDevice, random_uuid},
};

pub(crate) const VERSION: &str = env!("CARGO_PKG_VERSION");
const MIN_CLIENT_VERSION: &str = "0.1.0";
const POLICY: &str =
    "default-src 'self'; frame-ancestors 'none'; form-action 'self'; base-uri 'none'";
const SESSION: &str = "opennas_session";
const BROWSER: &str = "opennas_browser";
const FORM_COOKIE: &str = "__Host-opennas_csrf";
const CLIENT_IP: &str = "x-opennas-client-ip";
const LINK_HASH: &str = "x-opennas-link-hash";
const RECENT_WINDOW: Duration = Duration::minutes(1);
const ADMIN_HOME: &str = "/admin/";

pub(crate) struct App {
    identity: Identity,
    fingerprint: ContentHash,
    clock: Arc<dyn Clock>,
    store: Store,
    inner: Mutex<Inner>,
    password_job: Arc<Semaphore>,
    pub(crate) storage_lost: Notify,
}

impl fmt::Debug for App {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("App").finish_non_exhaustive()
    }
}

#[derive(Debug)]
struct Inner {
    persistent: PersistentState,
    rng: StdRng,
    tokens: PairingTokens,
    completed_links: VecDeque<(ContentHash, OffsetDateTime)>,
    claims: ClaimLimit,
    logins: LoginLimit,
    browsers: KnownBrowsers,
    sessions: Sessions,
    unavailable: bool,
}

impl App {
    pub(crate) fn new(
        identity: Identity,
        fingerprint: ContentHash,
        clock: Arc<dyn Clock>,
        mut rng: StdRng,
        store: Store,
    ) -> Result<Self, StoreError> {
        let persistent = store.load(clock.now(), &mut rng)?;
        let browsers = store.load_browsers();
        Ok(Self {
            identity,
            fingerprint,
            clock,
            store,
            inner: Mutex::new(Inner {
                persistent,
                rng,
                tokens: PairingTokens::default(),
                completed_links: VecDeque::new(),
                claims: ClaimLimit::default(),
                logins: LoginLimit::default(),
                browsers,
                sessions: Sessions::default(),
                unavailable: false,
            }),
            password_job: Arc::new(Semaphore::new(1)),
            storage_lost: Notify::new(),
        })
    }

    fn commit(&self, inner: &mut Inner, next: PersistentState) -> Result<(), StatusCode> {
        if inner.unavailable {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
        if let Err(error) = self.store.commit(&inner.persistent, &next) {
            #[cfg(unix)]
            tracing::error!(%error, "could not persist companion state");
            if matches!(error, StoreError::Uncertain) {
                inner.unavailable = true;
                self.storage_lost.notify_one();
            }
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
        inner.persistent = next;
        Ok(())
    }
}

pub(crate) fn router(app: Arc<App>) -> Router {
    Router::new()
        .route("/pair/v1/info", get(info))
        .route("/pair/v1/claim", post(claim))
        .route(ADMIN_HOME, get(home))
        .route("/admin/app.css", get(admin::stylesheet))
        .route("/admin/app.js", get(admin::javascript))
        .route("/admin/setup", post(setup))
        .route("/admin/login", post(login))
        .route("/admin/logout", post(logout))
        .route("/admin/links", post(link))
        .route("/admin/links/cancel", post(cancel_link))
        .route("/admin/status", get(status))
        .route(
            "/admin/devices/{id}/revoke",
            get(confirm_revoke).post(revoke),
        )
        .layer(DefaultBodyLimit::max(4096))
        .layer(middleware::from_fn(lan_only))
        .with_state(app)
}

async fn lan_only(mut request: Request, next: Next) -> Response {
    let source = single_header(request.headers(), &HeaderName::from_static(CLIENT_IP))
        .and_then(|value| value.parse().ok())
        .and_then(lan_address);
    let mut response = match source {
        Some(ip) => {
            request.extensions_mut().insert(ip);
            next.run(request).await
        }
        None => StatusCode::FORBIDDEN.into_response(),
    };
    response.headers_mut().extend([
        (header::CACHE_CONTROL, HeaderValue::from_static("no-store")),
        (
            header::X_CONTENT_TYPE_OPTIONS,
            HeaderValue::from_static("nosniff"),
        ),
        (
            header::REFERRER_POLICY,
            HeaderValue::from_static("no-referrer"),
        ),
        (
            header::CONTENT_SECURITY_POLICY,
            HeaderValue::from_static(POLICY),
        ),
    ]);
    response
}

fn single_header<'a>(headers: &'a HeaderMap, name: &HeaderName) -> Option<&'a str> {
    let mut values = headers.get_all(name).iter();
    let value = values.next()?.to_str().ok()?;
    values.next().is_none().then_some(value)
}

async fn info(State(app): State<Arc<App>>) -> Json<CompanionInfo> {
    let cid = app.inner.lock().await.persistent.cid;
    Json(CompanionInfo {
        v: PAIRING_PROTOCOL_VERSION,
        cid,
        name: app.identity.name.clone(),
        version: VERSION.to_owned(),
        min_client_version: MIN_CLIENT_VERSION.to_owned(),
    })
}

async fn claim(
    State(app): State<Arc<App>>,
    request: Result<Json<ClaimRequest>, JsonRejection>,
) -> Result<(StatusCode, Json<ClaimResponse>), StatusCode> {
    let (completed_link, mut rng) = {
        let mut inner = app.inner.lock().await;
        let now = app.clock.now();
        let request = match &request {
            Ok(Json(request)) if request.validate().is_ok() => request,
            _ => {
                return Err(claim_failure(
                    &mut inner.claims,
                    now,
                    StatusCode::BAD_REQUEST,
                ));
            }
        };
        let Some(link) = inner.tokens.consume(&request.tok, now) else {
            return Err(claim_failure(
                &mut inner.claims,
                now,
                StatusCode::UNAUTHORIZED,
            ));
        };
        if inner.persistent.devices.len() >= MAX_DEVICES {
            return Err(StatusCode::CONFLICT);
        }
        (link, StdRng::from_rng(&mut inner.rng))
    };
    let Json(request) = request.map_err(|_| StatusCode::BAD_REQUEST)?;

    let response = tokio::task::spawn_blocking(move || {
        let password_hash = PasswordHash::device(request.secret.expose(), &mut rng)
            .ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
        let mut inner = app.inner.blocking_lock();
        let mut next = inner.persistent.clone();
        let device = Device {
            id: random_uuid(&mut inner.rng),
            name: request.device_name,
            platform: request.platform,
            created_at: app.clock.now(),
        };
        let username = device.username();
        if !next.add_device(StoredDevice {
            device,
            password_hash,
        }) {
            return Err(StatusCode::CONFLICT);
        }
        app.commit(&mut inner, next)?;
        let now = app.clock.now();
        if now < completed_link.1 {
            inner.completed_links.retain(|(_, expires)| now < *expires);
            if inner.completed_links.len() == MAX_DEVICES {
                inner.completed_links.pop_front();
            }
            inner.completed_links.push_back(completed_link);
        }
        Ok(ClaimResponse {
            username,
            dav_path: "/dav/".to_owned(),
            companion_version: VERSION.to_owned(),
            min_client_version: MIN_CLIENT_VERSION.to_owned(),
        })
    })
    .await
    .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)??;
    Ok((StatusCode::CREATED, Json(response)))
}

fn claim_failure(limit: &mut ClaimLimit, now: OffsetDateTime, status: StatusCode) -> StatusCode {
    if limit.blocked(now) || limit.failed(now) {
        StatusCode::TOO_MANY_REQUESTS
    } else {
        status
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CsrfForm {
    #[serde(deserialize_with = "read_secret")]
    csrf: Secret<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct PasswordForm {
    #[serde(deserialize_with = "read_secret")]
    csrf: Secret<String>,
    #[serde(deserialize_with = "read_secret")]
    password: Secret<String>,
    #[serde(default, deserialize_with = "read_optional_secret")]
    confirmation: Option<Secret<String>>,
}

fn read_secret<'de, D: Deserializer<'de>>(d: D) -> Result<Secret<String>, D::Error> {
    String::deserialize(d).map(Secret::new)
}

fn read_optional_secret<'de, D: Deserializer<'de>>(
    d: D,
) -> Result<Option<Secret<String>>, D::Error> {
    read_secret(d).map(Some)
}

fn read_cookie(headers: &HeaderMap, name: &str) -> Option<Secret<String>> {
    let mut value = None;
    for header in headers.get_all(header::COOKIE) {
        for entry in header.to_str().ok()?.split(';') {
            if let Some((key, token)) = entry.trim().split_once('=')
                && key == name
            {
                if value.is_some()
                    || token.len() != 64
                    || !token
                        .bytes()
                        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
                {
                    return None;
                }
                value = Some(Secret::new(token.to_owned()));
            }
        }
    }
    value
}

fn add_cookie(response: &mut Response, cookie: Secret<String>) {
    if let Ok(mut value) = HeaderValue::from_str(cookie.expose()) {
        value.set_sensitive(true);
        response.headers_mut().append(header::SET_COOKIE, value);
    }
}

fn session_cookie(response: &mut Response, key: Option<&Secret<String>>) {
    let (value, extra) = key.map_or(("", "; Max-Age=0"), |key| (key.expose().as_str(), ""));
    add_cookie(
        response,
        Secret::new(format!(
            "{SESSION}={value}; Secure; HttpOnly; SameSite=Strict; Path=/admin/{extra}"
        )),
    );
}

fn authenticate(
    inner: &mut Inner,
    headers: &HeaderMap,
    now: OffsetDateTime,
) -> Option<Secret<String>> {
    inner.sessions.csrf(&read_cookie(headers, SESSION)?, now)
}

fn require_csrf(
    inner: &mut Inner,
    headers: &HeaderMap,
    form: Result<Form<CsrfForm>, FormRejection>,
    now: OffsetDateTime,
) -> Result<Secret<String>, StatusCode> {
    let csrf = authenticate(inner, headers, now).ok_or(StatusCode::UNAUTHORIZED)?;
    let Form(form) = form.map_err(|_| StatusCode::FORBIDDEN)?;
    if !same_secret(&csrf, &form.csrf) {
        return Err(StatusCode::FORBIDDEN);
    }
    Ok(csrf)
}

fn require_form_cookie(
    headers: &HeaderMap,
    form: Result<Form<PasswordForm>, FormRejection>,
) -> Result<PasswordForm, StatusCode> {
    let Form(form) = form.map_err(|_| StatusCode::FORBIDDEN)?;
    let cookie = read_cookie(headers, FORM_COOKIE).ok_or(StatusCode::FORBIDDEN)?;
    if !same_secret(&cookie, &form.csrf) {
        return Err(StatusCode::FORBIDDEN);
    }
    Ok(form)
}

async fn home(State(app): State<Arc<App>>, headers: HeaderMap) -> Response {
    let mut inner = app.inner.lock().await;
    let now = app.clock.now();
    if let Some(csrf) = authenticate(&mut inner, &headers, now) {
        return dashboard(&app, &inner, now, &csrf, None);
    }
    password_page(&app, &mut inner, now, StatusCode::OK, None)
}

fn password_page(
    app: &App,
    inner: &mut Inner,
    now: OffsetDateTime,
    status: StatusCode,
    error: Option<&str>,
) -> Response {
    let name = &app.identity.name;
    let mode = if inner.persistent.admin_hash.is_some() {
        admin::PasswordMode::Login
    } else if inner.persistent.setup_open(now) {
        admin::PasswordMode::Setup(inner.persistent.setup_deadline - now)
    } else {
        return (status, admin::closed(name)).into_response();
    };
    let csrf = cookie_token(&mut inner.rng);
    let mut response = (status, admin::password(name, mode, &csrf, error)).into_response();
    add_cookie(
        &mut response,
        Secret::new(format!(
            "{FORM_COOKIE}={}; Secure; HttpOnly; SameSite=Strict; Path=/; Max-Age=900",
            csrf.expose()
        )),
    );
    response
}

async fn setup(
    State(app): State<Arc<App>>,
    headers: HeaderMap,
    form: Result<Form<PasswordForm>, FormRejection>,
) -> Result<Response, StatusCode> {
    let form = require_form_cookie(&headers, form)?;
    let permit = Arc::clone(&app.password_job)
        .try_acquire_owned()
        .map_err(|_| StatusCode::TOO_MANY_REQUESTS)?;
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let mut rng = {
            let mut inner = app.inner.blocking_lock();
            let now = app.clock.now();
            if !inner.persistent.setup_open(now) {
                return Ok(password_page(
                    &app,
                    &mut inner,
                    now,
                    StatusCode::FORBIDDEN,
                    None,
                ));
            }
            if form.password.expose().chars().count() < 12
                || !form
                    .confirmation
                    .as_ref()
                    .is_some_and(|value| same_secret(value, &form.password))
            {
                return Ok(password_page(
                    &app,
                    &mut inner,
                    now,
                    StatusCode::BAD_REQUEST,
                    Some("Use 12 characters or more and match both passwords."),
                ));
            }
            StdRng::from_rng(&mut inner.rng)
        };
        let password_hash =
            PasswordHash::admin(&form.password, &mut rng).ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
        let mut inner = app.inner.blocking_lock();
        let now = app.clock.now();
        if !inner.persistent.setup_open(now) {
            return Ok(password_page(
                &app,
                &mut inner,
                now,
                StatusCode::FORBIDDEN,
                None,
            ));
        }
        let mut next = inner.persistent.clone();
        next.admin_hash = Some(password_hash);
        app.commit(&mut inner, next)?;
        Ok(start_session(&app, &mut inner, &headers, now))
    })
    .await
    .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?
}

async fn login(
    State(app): State<Arc<App>>,
    axum::Extension(ip): axum::Extension<IpAddr>,
    headers: HeaderMap,
    form: Result<Form<PasswordForm>, FormRejection>,
) -> Result<Response, StatusCode> {
    let form = require_form_cookie(&headers, form)?;
    let (attempt, stored) = {
        let mut inner = app.inner.lock().await;
        let now = app.clock.now();
        let stored = inner
            .persistent
            .admin_hash
            .clone()
            .ok_or(StatusCode::FORBIDDEN)?;
        let cookie = read_cookie(&headers, BROWSER);
        let attempt = match inner.browsers.recognize(cookie.as_ref(), now) {
            Some(token) => Attempt::Browser(token),
            None => Attempt::Stranger(ip),
        };
        if !inner.logins.begin(attempt, now) {
            return Ok(password_page(
                &app,
                &mut inner,
                now,
                StatusCode::TOO_MANY_REQUESTS,
                Some(match attempt {
                    Attempt::Browser(_) => "Try again in 15 minutes.",
                    Attempt::Stranger(_) => {
                        "Too many wrong passwords. Try again in 15 minutes, or use a browser that has signed in here before."
                    }
                }),
            ));
        }
        (attempt, stored)
    };
    // Every waiting attempt is already charged, so this queue stays short.
    let permit = Arc::clone(&app.password_job)
        .acquire_owned()
        .await
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let verified = stored.verify_admin(&form.password);
        let mut inner = app.inner.blocking_lock();
        let now = app.clock.now();
        if !verified {
            return Ok(password_page(
                &app,
                &mut inner,
                now,
                StatusCode::UNAUTHORIZED,
                Some("Incorrect password."),
            ));
        }
        inner.logins.succeeded(attempt);
        if let Some(key) = read_cookie(&headers, SESSION) {
            inner.sessions.remove(&key);
        }
        Ok(start_session(&app, &mut inner, &headers, now))
    })
    .await
    .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?
}

fn start_session(
    app: &App,
    inner: &mut Inner,
    headers: &HeaderMap,
    now: OffsetDateTime,
) -> Response {
    let Inner {
        sessions,
        browsers,
        rng,
        ..
    } = inner;
    let key = sessions.create(now, rng);
    let browser = browsers.remember(read_cookie(headers, BROWSER), now, rng);
    // The browser stays known until a restart even if this can't be saved.
    if let Err(error) = app.store.save_browsers(browsers) {
        #[cfg(unix)]
        tracing::warn!(%error, "could not save the list of known browsers");
        #[cfg(not(unix))]
        let _ = error;
    }
    let mut response = Redirect::to(ADMIN_HOME).into_response();
    session_cookie(&mut response, Some(&key));
    add_cookie(
        &mut response,
        Secret::new(format!(
            "{BROWSER}={}; Secure; HttpOnly; SameSite=Strict; Path=/admin/; Max-Age={}",
            browser.expose(),
            KnownBrowsers::MAX_AGE.whole_seconds()
        )),
    );
    add_cookie(
        &mut response,
        Secret::new(format!(
            "{FORM_COOKIE}=; Secure; HttpOnly; SameSite=Strict; Path=/; Max-Age=0"
        )),
    );
    response
}

async fn logout(
    State(app): State<Arc<App>>,
    headers: HeaderMap,
    form: Result<Form<CsrfForm>, FormRejection>,
) -> Result<Response, StatusCode> {
    let mut inner = app.inner.lock().await;
    require_csrf(&mut inner, &headers, form, app.clock.now())?;
    let key = read_cookie(&headers, SESSION).ok_or(StatusCode::UNAUTHORIZED)?;
    inner.sessions.remove(&key);
    let mut response = Redirect::to(ADMIN_HOME).into_response();
    session_cookie(&mut response, None);
    Ok(response)
}

async fn link(
    State(app): State<Arc<App>>,
    headers: HeaderMap,
    form: Result<Form<CsrfForm>, FormRejection>,
) -> Result<Response, StatusCode> {
    let mut inner = app.inner.lock().await;
    let now = app.clock.now();
    let csrf = require_csrf(&mut inner, &headers, form, now)?;
    let Some(origin) = app.identity.origin(single_header(&headers, &header::HOST)) else {
        return Ok((
            StatusCode::BAD_REQUEST,
            admin::invalid_host(&app.identity.name, &csrf),
        )
            .into_response());
    };
    let Inner { tokens, rng, .. } = &mut *inner;
    let ttl = link_ttl();
    let token = tokens.issue(now, ttl, rng);
    let link = PairingLink {
        origin,
        leaf_sha256: app.fingerprint,
        token,
        companion_id: inner.persistent.cid,
        name: app.identity.name.clone(),
    };
    Ok(admin::link(&app.identity.name, &link, ttl, &csrf))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CancelLinkForm {
    #[serde(deserialize_with = "read_secret")]
    csrf: Secret<String>,
    token_hash: ContentHash,
}

async fn cancel_link(
    State(app): State<Arc<App>>,
    headers: HeaderMap,
    form: Result<Form<CancelLinkForm>, FormRejection>,
) -> Result<Redirect, StatusCode> {
    let mut inner = app.inner.lock().await;
    let now = app.clock.now();
    let csrf = authenticate(&mut inner, &headers, now).ok_or(StatusCode::UNAUTHORIZED)?;
    let Form(form) = form.map_err(|_| StatusCode::FORBIDDEN)?;
    if !same_secret(&csrf, &form.csrf) {
        return Err(StatusCode::FORBIDDEN);
    }
    inner.tokens.discard(form.token_hash, now);
    Ok(Redirect::to(ADMIN_HOME))
}

#[derive(Debug, Serialize)]
struct AdminStatus<'a> {
    device_count: usize,
    recent_pairings: Vec<&'a Device>,
    link_claimed: bool,
}

async fn status(State(app): State<Arc<App>>, headers: HeaderMap) -> Result<Response, StatusCode> {
    let mut inner = app.inner.lock().await;
    let now = app.clock.now();
    authenticate(&mut inner, &headers, now).ok_or(StatusCode::UNAUTHORIZED)?;
    let link_claimed = single_header(&headers, &HeaderName::from_static(LINK_HASH))
        .and_then(|value| value.parse::<ContentHash>().ok())
        .is_some_and(|wanted| {
            inner
                .completed_links
                .iter()
                .any(|(hash, expires)| *hash == wanted && now < *expires)
        });
    let devices = &inner.persistent.devices;
    Ok(Json(AdminStatus {
        device_count: devices.len(),
        link_claimed,
        recent_pairings: devices
            .iter()
            .rev()
            .map(|record| &record.device)
            .filter(|device| is_recent(device, now))
            .collect(),
    })
    .into_response())
}

fn is_recent(device: &Device, now: OffsetDateTime) -> bool {
    device.created_at <= now && now < device.created_at + RECENT_WINDOW
}

fn dashboard(
    app: &App,
    inner: &Inner,
    now: OffsetDateTime,
    csrf: &Secret<String>,
    confirm: Option<Uuid>,
) -> Response {
    admin::dashboard(
        &app.identity.name,
        app.fingerprint,
        csrf,
        &inner.persistent.devices,
        |device| is_recent(device, now),
        confirm,
    )
}

async fn confirm_revoke(
    State(app): State<Arc<App>>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
) -> Result<Response, StatusCode> {
    let mut inner = app.inner.lock().await;
    let now = app.clock.now();
    let csrf = authenticate(&mut inner, &headers, now).ok_or(StatusCode::UNAUTHORIZED)?;
    if !inner
        .persistent
        .devices
        .iter()
        .any(|record| record.device.id == id)
    {
        return Err(StatusCode::NOT_FOUND);
    }
    Ok(dashboard(&app, &inner, now, &csrf, Some(id)))
}

async fn revoke(
    State(app): State<Arc<App>>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
    form: Result<Form<CsrfForm>, FormRejection>,
) -> Result<Redirect, StatusCode> {
    require_csrf(
        &mut *app.inner.lock().await,
        &headers,
        form,
        app.clock.now(),
    )?;
    tokio::task::spawn_blocking(move || {
        let mut inner = app.inner.blocking_lock();
        let mut next = inner.persistent.clone();
        if next.revoke(id) {
            app.commit(&mut inner, next)?;
        }
        Ok(Redirect::to(ADMIN_HOME))
    })
    .await
    .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests;
