#![forbid(unsafe_code)]

mod preview;
mod profile;
mod session;

use std::{ffi::OsString, sync::Arc};

use serde::Deserialize;
use session::{Connection, Listing, Session, Status, VerifiedFile};
use tauri::{
    AppHandle, Manager, State,
    ipc::{InvokeBody, Request, Response},
};
use tokio::sync::Mutex;
use uuid::Uuid;

#[derive(Default)]
struct Workspace {
    session: Mutex<Option<Arc<Session>>>,
    previews: preview::PreviewRequests,
}

impl Workspace {
    async fn session(&self) -> Result<Arc<Session>, String> {
        self.session
            .lock()
            .await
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
        .session
        .try_lock()
        .map_err(|_| "A connection is already being opened.")?;
    if workspace.is_some() {
        return Err("Restart OpenNAS to connect to a different collection.".into());
    }
    let directory = app
        .path()
        .app_local_data_dir()
        .map_err(|_| "The app data directory is unavailable.")?;
    let session = Session::open(directory, endpoint).await?;
    let connection = session.connection.clone();
    *workspace = Some(Arc::new(session));
    Ok(connection)
}

#[tauri::command]
async fn browse(state: State<'_, Workspace>, href: Option<String>) -> Result<Listing, String> {
    state.session().await?.list(href).await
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
                Some(href) => state.session().await?.preview(href).await,
                None => Ok(Vec::new()),
            }
        })
        .await
        .map(Response::new)
}

#[tauri::command]
async fn backup_status(state: State<'_, Workspace>) -> Result<Status, String> {
    state.session().await?.status().await
}

#[tauri::command]
async fn verified_files(
    state: State<'_, Workspace>,
    offset: u32,
) -> Result<Vec<VerifiedFile>, String> {
    state.session().await?.verified(offset).await
}

#[tauri::command]
async fn choose_backup_files(state: State<'_, Workspace>) -> Result<usize, String> {
    let session = state.session().await?;
    let Some(files) = rfd::AsyncFileDialog::new()
        .set_title("Choose files to back up")
        .pick_files()
        .await
    else {
        return Ok(0);
    };
    let mut queued = 0;
    for file in files {
        session
            .enqueue(file.path())
            .await
            .map_err(|error| format!("{queued} file(s) queued before an error. {error}"))?;
        queued += 1;
    }
    Ok(queued)
}

#[tauri::command]
async fn run_backup(state: State<'_, Workspace>, resume: bool) -> Result<bool, String> {
    state.session().await?.run(resume).await
}

#[tauri::command]
async fn pause_backup(state: State<'_, Workspace>) -> Result<(), String> {
    state.session().await?.pause()
}

#[tauri::command]
async fn restore_file(state: State<'_, Workspace>, id: Uuid) -> Result<Option<String>, String> {
    let session = state.session().await?;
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

fn main() {
    let mut args = std::env::args_os().skip(1);
    let result = if args.next().is_some_and(|arg| arg == "--save-credentials") {
        save_credentials_from_args(args)
    } else {
        tauri::Builder::default()
            .manage(Workspace::default())
            .invoke_handler(tauri::generate_handler![
                connect,
                browse,
                preview_file,
                backup_status,
                verified_files,
                choose_backup_files,
                run_backup,
                pause_backup,
                restore_file
            ])
            .run(tauri::generate_context!())
            .map_err(|_| "OpenNAS could not start. A graphical desktop session is required.".into())
    };
    if let Err(message) = result {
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
