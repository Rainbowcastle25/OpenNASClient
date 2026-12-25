#![forbid(unsafe_code)]

#[cfg(target_os = "android")]
mod android_files;
mod dialogs;
#[cfg(any(target_os = "android", test))]
mod imports;
mod pairing;
mod preview;
mod profile;
mod relink;
mod secrets;
mod session;

#[cfg(not(target_os = "android"))]
use std::ffi::OsString;
use std::sync::Arc;

use opennas_core::ContentHash;
use pairing::{LinkSummary, PairedSummary, PairingIssue};
use profile::RememberedCompanion;
use secrets::KEYRING_ERROR;
use serde::Deserialize;
use session::{Added, Connection, Listing, RunResult, Session, Status, VerifiedFile};
use tauri::{
    AppHandle, Manager, State,
    ipc::{InvokeBody, Request, Response},
};
use tokio::sync::Mutex;
use uuid::Uuid;

#[derive(Default)]
struct Workspace {
    connection: Mutex<ConnectionSlot>,
    clipboard_inspection: Mutex<Option<ContentHash>>,
    previews: preview::PreviewRequests,
    #[cfg(target_os = "android")]
    file_picker: Mutex<()>,
}

#[derive(Default)]
struct ConnectionSlot {
    session: Option<Arc<Session>>,
    paired: Option<(String, ContentHash)>,
}

impl ConnectionSlot {
    fn ensure_idle(&self) -> Result<(), &'static str> {
        if self
            .session
            .as_ref()
            .is_some_and(|session| Arc::strong_count(session) > 1)
        {
            return Err("Wait for the current NAS operation to finish.");
        }
        Ok(())
    }

    fn account_for_connect(&self, endpoint: &str) -> Option<ContentHash> {
        self.paired
            .as_ref()
            .filter(|(paired_endpoint, _)| paired_endpoint == endpoint)
            .map(|(_, id)| *id)
    }
}

impl Workspace {
    fn session(&self) -> Result<Arc<Session>, String> {
        self.connection
            .try_lock()
            .map_err(|_| "A NAS connection is being set up.")?
            .session
            .clone()
            .ok_or_else(|| "Connect a NAS first.".into())
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ConnectRequest {
    endpoint: String,
}

impl ConnectRequest {
    fn parse(body: &InvokeBody) -> Result<Self, String> {
        let InvokeBody::Json(value) = body else {
            return Err("Invalid connection request.".into());
        };
        Self::deserialize(value).map_err(|_| "Invalid connection request.".into())
    }
}

#[tauri::command]
async fn connect(
    app: AppHandle,
    state: State<'_, Workspace>,
    request: Request<'_>,
) -> Result<Connection, String> {
    let ConnectRequest { endpoint } = ConnectRequest::parse(request.body())?;
    let mut workspace = state
        .connection
        .try_lock()
        .map_err(|_| "A connection is already being opened.")?;
    workspace.ensure_idle()?;
    let paired_account = workspace.account_for_connect(&endpoint);
    let session = open_session(&app, endpoint.clone(), paired_account).await?;
    let companion_account = session.companion_account;
    tokio::task::spawn_blocking(move || match companion_account {
        Some(id) => RememberedCompanion::save(&endpoint, id),
        None => RememberedCompanion::clear(),
    })
    .await
    .map_err(|_| KEYRING_ERROR)??;
    let connection = session.connection.clone();
    workspace.session = Some(Arc::new(session));
    workspace.paired = None;
    Ok(connection)
}

#[tauri::command]
async fn reconnect(
    app: AppHandle,
    state: State<'_, Workspace>,
) -> Result<Option<Connection>, String> {
    let mut workspace = state
        .connection
        .try_lock()
        .map_err(|_| "A connection is already being opened.")?;
    if workspace.session.is_some() || workspace.paired.is_some() {
        return Ok(None);
    }
    let Some(saved) = tokio::task::spawn_blocking(RememberedCompanion::load)
        .await
        .map_err(|_| KEYRING_ERROR)??
    else {
        return Ok(None);
    };
    let session = open_session(&app, saved.endpoint, Some(saved.account)).await?;
    let connection = session.connection.clone();
    workspace.session = Some(Arc::new(session));
    Ok(Some(connection))
}

async fn open_session(
    app: &AppHandle,
    endpoint: String,
    paired_account: Option<ContentHash>,
) -> Result<Session, String> {
    let directory = app
        .path()
        .app_local_data_dir()
        .map_err(|_| "The app data directory is unavailable.")?;
    Session::open(app, directory, endpoint, paired_account).await
}

#[tauri::command]
async fn inspect_pairing_link(
    app: AppHandle,
    state: State<'_, Workspace>,
    request: Request<'_>,
) -> Result<LinkSummary, PairingIssue> {
    pairing::check_request(request.body())?;
    let mut inspected = state
        .clipboard_inspection
        .try_lock()
        .map_err(|_| "Pairing is already in progress.")?;
    *inspected = None;
    let (link, clipboard_digest) = pairing::read_clipboard(&app).await?;
    let summary = pairing::inspect(&link).await?;
    *inspected = Some(clipboard_digest);
    Ok(summary)
}

#[tauri::command]
async fn pair_with_link(
    app: AppHandle,
    state: State<'_, Workspace>,
    request: Request<'_>,
) -> Result<PairedSummary, PairingIssue> {
    pairing::check_request(request.body())?;
    let mut inspected = state
        .clipboard_inspection
        .try_lock()
        .map_err(|_| "Pairing is already in progress.")?;
    let (link, clipboard_digest) = pairing::read_clipboard(&app).await?;
    pairing::require_inspection(*inspected, clipboard_digest)?;
    // Keep the existing connection until the confirmed account can be opened.
    // No workspace operations may start while the native confirmation is open.
    let mut workspace = state
        .connection
        .try_lock()
        .map_err(|_| "A connection is already being opened.")?;
    workspace.ensure_idle()?;
    let (summary, id) = pairing::confirm_and_claim(&app, &link).await?;
    drop(link);
    *inspected = None;
    workspace.paired = Some((summary.endpoint.clone(), id));
    Ok(summary)
}

#[tauri::command]
async fn browse(state: State<'_, Workspace>, href: Option<String>) -> Result<Listing, String> {
    state.session()?.list(href).await
}

#[tauri::command]
async fn preview_file(
    state: State<'_, Workspace>,
    href: Option<String>,
    request_id: u64,
) -> Result<Response, String> {
    state
        .previews
        .run(request_id, async {
            match href {
                Some(href) => state.session()?.preview(href).await,
                None => Ok(Vec::new()),
            }
        })
        .await
        .map(Response::new)
}

#[tauri::command]
async fn backup_status(state: State<'_, Workspace>) -> Result<Status, String> {
    state.session()?.status().await
}

#[tauri::command]
async fn verified_files(
    state: State<'_, Workspace>,
    offset: u32,
) -> Result<Vec<VerifiedFile>, String> {
    state.session()?.verified(offset).await
}

#[cfg(not(target_os = "android"))]
#[tauri::command]
async fn choose_backup_files(state: State<'_, Workspace>) -> Result<Added, String> {
    let session = state.session()?;
    let Some(files) = rfd::AsyncFileDialog::new()
        .set_title("Choose files to back up")
        .pick_files()
        .await
    else {
        return Ok(Added::default());
    };
    let mut added = Added::default();
    for file in files {
        let file = session
            .enqueue(file.path())
            .await
            .map_err(|error| format!("{} file(s) added before an error. {error}", added.total()))?;
        added.count(file);
    }
    Ok(added)
}

#[cfg(target_os = "android")]
#[tauri::command]
async fn choose_backup_files(app: AppHandle, state: State<'_, Workspace>) -> Result<Added, String> {
    let session = state.session()?;
    let _picker = state
        .file_picker
        .try_lock()
        .map_err(|_| "A file picker is already open.")?;
    android_files::choose_backup_files(&app, &session).await
}

#[tauri::command]
async fn run_backup(state: State<'_, Workspace>, resume: bool) -> Result<RunResult, String> {
    state.session()?.run(resume).await
}

#[tauri::command]
async fn pause_backup(state: State<'_, Workspace>) -> Result<(), String> {
    state.session()?.pause()
}

#[cfg(not(target_os = "android"))]
#[tauri::command]
async fn restore_file(state: State<'_, Workspace>, id: Uuid) -> Result<Option<String>, String> {
    let session = state.session()?;
    let Some(folder) = rfd::AsyncFileDialog::new()
        .set_title("Choose a restore folder")
        .pick_folder()
        .await
    else {
        return Ok(None);
    };
    session
        .restore(id, folder.path().to_owned())
        .await
        .map(Some)
}

#[cfg(target_os = "android")]
#[tauri::command]
async fn restore_file(
    app: AppHandle,
    state: State<'_, Workspace>,
    id: Uuid,
) -> Result<Option<String>, String> {
    let session = state.session()?;
    let _picker = state
        .file_picker
        .try_lock()
        .map_err(|_| "A file picker is already open.")?;
    android_files::restore_file(&app, &session, id).await
}

#[cfg(not(target_os = "android"))]
#[tauri::command]
async fn save_remote_file(
    state: State<'_, Workspace>,
    href: String,
) -> Result<Option<String>, String> {
    let session = state.session()?;
    let Some(folder) = rfd::AsyncFileDialog::new()
        .set_title("Choose where to save the copy")
        .pick_folder()
        .await
    else {
        return Ok(None);
    };
    // The picked folder may be reached through a symlink, such as a moved Downloads.
    let folder = std::fs::canonicalize(folder.path())
        .map_err(|_| "That folder is unavailable. Choose another one.")?;
    let saved = session.download(href, folder).await?;
    let name = saved.file_name().unwrap_or_default().to_string_lossy();
    Ok(Some(format!("Saved a copy as {name}.")))
}

#[cfg(target_os = "android")]
#[tauri::command]
async fn save_remote_file(
    app: AppHandle,
    state: State<'_, Workspace>,
    href: String,
) -> Result<Option<String>, String> {
    let session = state.session()?;
    let _picker = state
        .file_picker
        .try_lock()
        .map_err(|_| "A file picker is already open.")?;
    android_files::save_remote_file(&app, &session, href).await
}

/// Opens a NAS file in another Android app. Desktop saves a copy instead.
#[tauri::command]
async fn open_remote_file(
    app: AppHandle,
    state: State<'_, Workspace>,
    href: String,
) -> Result<(), String> {
    let session = state.session()?;
    #[cfg(target_os = "android")]
    return android_files::open_remote_file(&app, &session, href).await;
    #[cfg(not(target_os = "android"))]
    {
        let _ = (app, session, href);
        Err("Save a copy to open this file.".into())
    }
}

#[tauri::command]
async fn cancel_download(state: State<'_, Workspace>) -> Result<(), String> {
    state.session()?.cancel_download()
}

#[cfg(not(target_os = "android"))]
fn save_credentials_from_args(mut args: impl Iterator<Item = OsString>) -> Result<(), String> {
    const USAGE: &str =
        "Use --save-credentials <HTTPS WebDAV collection URL> [--pin <SHA-256 fingerprint>].";
    let endpoint = args
        .next()
        .and_then(|value| value.into_string().ok())
        .ok_or(USAGE)?;
    let pin = match (args.next(), args.next(), args.next()) {
        (None, None, None) => None,
        (Some(flag), Some(pin), None) if flag == "--pin" => {
            Some(pin.into_string().map_err(|_| profile::BAD_PIN)?)
        }
        _ => return Err(USAGE.into()),
    };
    profile::save_credentials(&endpoint, pin.as_deref()).map_err(str::to_owned)
}

#[cfg_attr(target_os = "android", tauri::mobile_entry_point)]
pub fn run() {
    #[cfg(not(target_os = "android"))]
    {
        let mut args = std::env::args_os().skip(1);
        if args.next().is_some_and(|arg| arg == "--save-credentials") {
            if let Err(message) = save_credentials_from_args(args) {
                eprintln!("{message}");
                std::process::exit(1);
            }
            return;
        }
    }

    let builder = tauri::Builder::default();
    #[cfg(target_os = "android")]
    let builder = builder
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opennas_android::init())
        .setup(|app| {
            secrets::install(app.handle().clone());
            android_files::clear_stale(app.handle());
            Ok(())
        });
    if builder
        .manage(Workspace::default())
        .invoke_handler(tauri::generate_handler![
            connect,
            reconnect,
            inspect_pairing_link,
            pair_with_link,
            browse,
            preview_file,
            backup_status,
            verified_files,
            choose_backup_files,
            run_backup,
            pause_backup,
            restore_file,
            save_remote_file,
            open_remote_file,
            cancel_download
        ])
        .run(tauri::generate_context!())
        .is_err()
    {
        #[cfg(not(target_os = "android"))]
        let message = "OpenNAS could not start. A graphical desktop session is required.";
        #[cfg(target_os = "android")]
        let message = "OpenNAS could not start.";
        eprintln!("{message}");
        std::process::exit(1);
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn connect_rejects_webview_supplied_pin() {
        let InvokeBody::Json(mut value) = InvokeBody::default() else {
            unreachable!()
        };
        value["endpoint"] = "https://127.0.0.1:8443/dav/".into();
        assert!(ConnectRequest::parse(&InvokeBody::Json(value.clone())).is_ok());
        value["pin"] = "0".repeat(64).into();
        assert!(ConnectRequest::parse(&InvokeBody::Json(value)).is_err());
    }

    #[test]
    fn windows_webview_uses_the_ipc_scheme_allowed_by_csp() {
        let context: tauri::Context<tauri::Wry> = tauri::generate_context!();
        let app = &context.config().app;
        let window = app
            .windows
            .iter()
            .find(|window| window.label == "main")
            .unwrap();
        assert!(window.use_https_scheme);
        assert!(
            app.security
                .csp
                .as_ref()
                .unwrap()
                .to_string()
                .contains("https://ipc.localhost")
        );
    }
}
