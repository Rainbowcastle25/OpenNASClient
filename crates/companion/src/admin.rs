use std::fmt::Write;

use axum::{
    http::header,
    response::{Html, IntoResponse, Response},
};
use opennas_core::{
    ContentHash, Secret,
    pairing::{PairingLink, Platform},
};
use time::Duration;
use uuid::Uuid;

use crate::{
    security::digest,
    server::VERSION,
    store::{Device, StoredDevice},
};

const ICONS: &str = include_str!("../assets/icons.svg");

pub(crate) async fn stylesheet() -> ([(header::HeaderName, &'static str); 1], &'static str) {
    (
        [(header::CONTENT_TYPE, "text/css; charset=utf-8")],
        include_str!("../assets/app.css"),
    )
}

pub(crate) async fn javascript() -> ([(header::HeaderName, &'static str); 1], &'static str) {
    (
        [(header::CONTENT_TYPE, "text/javascript; charset=utf-8")],
        include_str!("../assets/app.js"),
    )
}

fn escape(value: &str) -> String {
    let mut output = String::with_capacity(value.len());
    for ch in value.chars() {
        match ch {
            '&' => output.push_str("&amp;"),
            '<' => output.push_str("&lt;"),
            '>' => output.push_str("&gt;"),
            '"' => output.push_str("&quot;"),
            '\'' => output.push_str("&#39;"),
            _ => output.push(ch),
        }
    }
    output
}

fn icon(name: &str, class: &str) -> String {
    format!(r##"<svg class="ic {class}" aria-hidden="true"><use href="#i-{name}"/></svg>"##)
}

fn icon_button(name: &str, label: &str, class: &str, attributes: &str) -> String {
    format!(
        r#"<button class="ib {class}" aria-label="{label}" title="{label}" data-tip="{label}" {attributes}>{}</button>"#,
        icon(name, "")
    )
}

fn icon_link(name: &str, label: &str, href: &str) -> String {
    format!(
        r#"<a class="ib" href="{href}" aria-label="{label}" title="{label}" data-tip="{label}">{}</a>"#,
        icon(name, "")
    )
}

fn hidden(name: &str, value: &str) -> String {
    format!(
        r#"<input type="hidden" name="{name}" value="{}">"#,
        escape(value)
    )
}

fn post_form(action: &str, csrf: &Secret<String>, contents: &str) -> String {
    format!(
        r#"<form method="post" action="{action}">{}{contents}</form>"#,
        hidden("csrf", csrf.expose())
    )
}

fn page(name: &str, csrf: Option<&Secret<String>>, content: &str) -> Response {
    let name = escape(name);
    let logout = csrf.map_or_else(String::new, |csrf| {
        post_form(
            "/admin/logout",
            csrf,
            &icon_button("logout", "Sign out", "ib--ghost", "type=submit"),
        )
    });
    Html(format!(
        r#"<!doctype html>
<html lang="en" data-theme="dark">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>{name}</title>
<link rel="stylesheet" href="/admin/app.css">
<script src="/admin/app.js" defer></script>
</head>
<body>
{ICONS}
<main class="nas">
<header class="brand">{}<h1 class="grow">{name}</h1><span class="muted small num">v{VERSION}</span>{logout}</header>
{content}
</main>
</body>
</html>"#,
        icon("server", "ic--lg")
    ))
    .into_response()
}

#[derive(Debug)]
pub(crate) enum PasswordMode {
    Setup(Duration),
    Login,
}

pub(crate) fn password(
    name: &str,
    mode: PasswordMode,
    csrf: &Secret<String>,
    error: Option<&str>,
) -> Response {
    let (action, label, button, autocomplete, extra) = match mode {
        PasswordMode::Setup(remaining) => (
            "setup",
            "Admin password",
            "Set password",
            "new-password",
            format!(
                r#"<label>Confirm<input type="password" name="confirmation" autocomplete="new-password" required></label>
<div class="row setup-clock">{}{}</div>"#,
                icon("clock", ""),
                countdown(remaining, "num", "data-setup-clock")
            ),
        ),
        PasswordMode::Login => (
            "login",
            "Password",
            "Sign in",
            "current-password",
            String::new(),
        ),
    };
    let notice = error.map_or_else(String::new, |error| notice("alert", error));
    let minimum = if action == "setup" {
        "minlength=12"
    } else {
        ""
    };
    page(
        name,
        None,
        &format!(
            r#"{notice}
<form class="fields" method="post" action="/admin/{action}">
{}
<label>{label}<input type="password" name="password" autocomplete="{autocomplete}" required {minimum}></label>
{extra}
<div><button class="action" type="submit">{} {button}</button></div>
</form>"#,
            hidden("csrf", csrf.expose()),
            icon("lock", "")
        ),
    )
}

fn countdown(duration: Duration, class: &str, attributes: &str) -> String {
    let seconds = duration.whole_seconds() + i64::from(duration.subsec_nanoseconds() > 0);
    let (minutes, remainder) = (seconds / 60, seconds % 60);
    format!(
        r#"<span class="{class}" data-seconds="{seconds}" {attributes}>{minutes:02}:{remainder:02}</span>"#
    )
}

fn notice(symbol: &str, text: &str) -> String {
    format!(
        r#"<div class="notice" role="alert">{}<span class="grow">{}</span></div>"#,
        icon(symbol, "status-bad"),
        escape(text)
    )
}

pub(crate) fn closed(name: &str) -> Response {
    page(
        name,
        None,
        &notice("lock", "Setup closed. Recreate the state volume."),
    )
}

pub(crate) fn invalid_host(name: &str, csrf: &Secret<String>) -> Response {
    page(
        name,
        Some(csrf),
        &format!(
            r#"{}<div class="return">{}</div>"#,
            notice(
                "alert",
                "Invalid Host. Set OPENNAS_PUBLIC_URL to the companion’s HTTPS origin."
            ),
            icon_link("x", "Back", "/admin/")
        ),
    )
}

pub(crate) fn dashboard(
    name: &str,
    fingerprint: ContentHash,
    csrf: &Secret<String>,
    devices: &[StoredDevice],
    is_recent: impl Fn(&Device) -> bool,
    confirm: Option<Uuid>,
) -> Response {
    let fingerprint = fingerprint.to_string();
    let grouped = (0..fingerprint.len())
        .step_by(4)
        .map(|i| &fingerprint[i..i + 4])
        .collect::<Vec<_>>()
        .join(" ");
    let copy_fp = icon_button(
        "copy",
        "Copy fingerprint",
        "",
        r##"type="button" data-copy="#fingerprint""##,
    );
    let mut content = format!(
        r#"<div class="row">{}<span id="fingerprint" class="grow fp" data-fingerprint="{fingerprint}">{grouped}</span>{copy_fp}</div>"#,
        icon("shield", ""),
    );
    let issue = post_form(
        "/admin/links",
        csrf,
        &format!(
            r#"<button class="action" type="submit">{} Link device</button>"#,
            icon("link", "")
        ),
    );
    if devices.is_empty() {
        let _ = write!(
            content,
            r#"<div class="empty">{}{issue}</div>"#,
            icon("laptop", "empty-icon")
        );
    } else {
        let _ = write!(
            content,
            r#"<div class="top"><h2 class="num" aria-label="Paired devices"># {}</h2>{issue}</div>"#,
            devices.len()
        );
        for record in devices.iter().rev() {
            let device = &record.device;
            if confirm == Some(device.id) {
                content.push_str(&revoke_confirmation(device, csrf));
            } else {
                content.push_str(&device_row(device, is_recent(device)));
            }
        }
    }
    page(name, Some(csrf), &content)
}

fn device_row(device: &Device, recent: bool) -> String {
    let path = format!("/admin/devices/{}/revoke", device.id);
    let device_icon = match device.platform {
        Platform::Linux | Platform::Windows => "laptop",
        Platform::Ios => "phone",
    };
    let class = if recent { "new" } else { "" };
    let indicator = if recent {
        icon("check", "status-ok")
    } else {
        String::new()
    };
    let date = if recent {
        "now".into()
    } else {
        device.created_at.date().to_string()
    };
    format!(
        r#"<div class="row {class}">{}<span class="grow">{}</span>{indicator}<span class="muted small num">{date}</span>{}</div>"#,
        icon(device_icon, ""),
        escape(&device.name),
        icon_link("x", "Revoke", &path)
    )
}

fn revoke_confirmation(device: &Device, csrf: &Secret<String>) -> String {
    let form = post_form(
        &format!("/admin/devices/{}/revoke", device.id),
        csrf,
        &format!(
            r#"<button class="action danger" type="submit">{} Revoke</button>"#,
            icon("x", "")
        ),
    );
    format!(
        r#"<div class="notice">{}<span class="grow">{}</span>{}{form}</div>"#,
        icon("alert", "status-bad"),
        escape(&device.name),
        icon_link("x", "Keep", "/admin/")
    )
}

pub(crate) fn link(
    name: &str,
    link: &PairingLink,
    ttl: Duration,
    devices: &[StoredDevice],
    csrf: &Secret<String>,
) -> Response {
    let encoded = Secret::new(link.encode());
    // The wire format has no HTML-significant characters. Escape it at the rendering boundary too.
    let value = Secret::new(escape(encoded.expose()));
    let cancel = post_form(
        "/admin/links/cancel",
        csrf,
        &format!(
            "{}{}",
            hidden(
                "token_hash",
                &digest(link.token.expose().as_bytes()).to_string()
            ),
            icon_button("x", "Cancel link", "ib--ghost", "type=submit"),
        ),
    );
    let known_devices = devices
        .iter()
        .map(|record| record.device.id.to_string())
        .collect::<Vec<_>>()
        .join(" ");
    page(
        name,
        Some(csrf),
        &format!(
            r##"<div class="linkbox">{}<code id="pair-link" data-link="{value}" data-devices="{known_devices}">{value}</code>{}</div>
<div class="row link-time">{}{}{cancel}</div>
<div class="row" id="link-waiting" role="status">{}<span class="grow muted">Waiting</span></div>
<div id="link-expired" hidden>{}<div class="return">{}</div></div>"##,
            icon("link", ""),
            icon_button(
                "copy",
                "Copy link",
                "ib--primary",
                r##"type="button" data-copy="#pair-link""##
            ),
            icon("clock", ""),
            countdown(ttl, "grow count", "data-link-clock"),
            icon("refresh", "spin"),
            notice("clock", "Link expired"),
            icon_link("x", "Back", "/admin/"),
            value = value.expose(),
        ),
    )
}
