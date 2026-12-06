#![forbid(unsafe_code)]

mod session;

use std::{ffi::OsStr, sync::Arc};

use session::{Listing, Session, Status, VerifiedFile};
use tauri::{AppHandle, Manager, State};
use tokio::sync::Mutex;
use uuid::Uuid;

#[derive(Default)]
struct Workspace(Mutex<Option<Arc<Session>>>);

impl Workspace {
    async fn session(&self) -> Result<Arc<Session>, String> {
        self.0
            .lock()
            .await
            .clone()
            .ok_or_else(|| "Connect a NAS first.".into())
    }
}

#[tauri::command]
async fn connect(
    app: AppHandle,
    state: State<'_, Workspace>,
    endpoint: String,
    pin: Option<String>,
) -> Result<String, String> {
    let mut workspace = state.0.lock().await;
    if workspace.is_some() {
        return Err("Restart OpenNAS to connect to a different collection.".into());
    }
    let directory = app
        .path()
        .app_local_data_dir()
        .map_err(|_| "The app data directory is unavailable.")?;
    let session = Session::open(directory, endpoint, pin).await?;
    let host = session.host.clone();
    *workspace = Some(Arc::new(session));
    Ok(host)
}

#[tauri::command]
async fn browse(state: State<'_, Workspace>, href: Option<String>) -> Result<Listing, String> {
    state.session().await?.list(href).await
}

#[tauri::command]
async fn preview_file(state: State<'_, Workspace>, href: String) -> Result<String, String> {
    state.session().await?.preview(href).await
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

fn main() {
    let result = if std::env::args_os().nth(1).as_deref() == Some(OsStr::new("--save-credentials"))
    {
        match std::env::args().nth(2) {
            Some(endpoint) => session::save_credentials(&endpoint),
            None => Err("Pass the HTTPS WebDAV collection URL after --save-credentials.".into()),
        }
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
