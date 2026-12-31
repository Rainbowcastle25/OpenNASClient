use std::{
    fs,
    path::{Path, PathBuf},
};

use tauri::{AppHandle, Manager};
use tauri_plugin_dialog::{DialogExt, FilePath};
use tauri_plugin_opennas_android::OpennasAndroidExt;
use tokio::sync::oneshot;
use url::Url;
use uuid::Uuid;

use crate::{
    imports,
    session::{Added, Session},
};

const IMPORT_ERROR: &str = "OpenNAS could not copy the selected document into app storage.";
const RESTORE_ERROR: &str = "OpenNAS could not prepare the verified file for export.";
const OPEN_ERROR: &str = "OpenNAS could not open this file.";
const EXPORT_ERROR: &str = "OpenNAS could not finish writing the file to the chosen location.";

fn document_uri(picked: FilePath) -> Result<Url, &'static str> {
    match picked {
        FilePath::Url(uri) if uri.scheme() == "content" => Ok(uri),
        _ => Err("Choose a document from Android’s file picker."),
    }
}

fn import_copy(app: &AppHandle, root: &Path, picked: FilePath) -> Result<PathBuf, &'static str> {
    let uri = document_uri(picked)?;
    let name = app.path().file_name(uri.as_str()).ok_or(IMPORT_ERROR)?;
    let name = imports::sanitize_name(&name)?;
    fs::create_dir_all(root).map_err(|_| IMPORT_ERROR)?;
    let directory = root.join(Uuid::new_v4().to_string());
    fs::create_dir(&directory).map_err(|_| IMPORT_ERROR)?;
    let copy = directory.join(name.as_str());
    if app
        .opennas_android()
        .import_document(uri.as_str(), &copy)
        .is_err()
    {
        let _ = fs::remove_dir(&directory);
        return Err(IMPORT_ERROR);
    }
    Ok(copy)
}

fn discard_import(copy: &Path) {
    let _ = fs::remove_file(copy);
    if let Some(directory) = copy.parent() {
        let _ = fs::remove_dir(directory);
    }
}

pub async fn choose_backup_files(app: &AppHandle, session: &Session) -> Result<Added, String> {
    let (send, receive) = oneshot::channel();
    app.dialog()
        .file()
        .set_title("Choose files to back up")
        .pick_files(move |files| {
            let _ = send.send(files);
        });
    let Some(files) = receive
        .await
        .map_err(|_| "The Android file picker is unavailable.")?
    else {
        return Ok(Added::default());
    };
    let mut added = Added::default();
    for file in files {
        let app = app.clone();
        let root = session.app_dir.join(imports::DIRECTORY);
        let copy = tokio::task::spawn_blocking(move || import_copy(&app, &root, file))
            .await
            .unwrap_or(Err(IMPORT_ERROR))
            .map_err(|error| format!("{} file(s) added before an error. {error}", added.total()))?;
        match session.enqueue(&copy).await {
            Ok(file) => added.count(file),
            Err(error) => {
                let _ = tokio::task::spawn_blocking(move || discard_import(&copy)).await;
                return Err(format!(
                    "{} file(s) added before an error. {error}",
                    added.total()
                ));
            }
        }
    }
    Ok(added)
}

async fn private_stage(session: &Session) -> Result<tempfile::TempDir, &'static str> {
    let root = session.app_dir.join(imports::RESTORE_DIRECTORY);
    tokio::task::spawn_blocking(move || {
        fs::create_dir_all(&root)?;
        tempfile::tempdir_in(root)
    })
    .await
    .map_err(|_| RESTORE_ERROR)?
    .map_err(|_| RESTORE_ERROR)
}

/// Asks where to save a staged file and writes it there. Returns false if the user cancels.
async fn export(
    app: &AppHandle,
    title: &str,
    stage: tempfile::TempDir,
    copy: PathBuf,
) -> Result<bool, String> {
    let name = copy
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or(RESTORE_ERROR)?;
    let (send, receive) = oneshot::channel();
    app.dialog()
        .file()
        .set_title(title)
        .set_file_name(name)
        .save_file(move |file| {
            let _ = send.send(file);
        });
    let Some(picked) = receive
        .await
        .map_err(|_| "The Android save dialog is unavailable.")?
    else {
        return Ok(false);
    };
    let uri = document_uri(picked)?;
    let app = app.clone();
    tokio::task::spawn_blocking(move || {
        let _stage = stage;
        app.opennas_android()
            .export_document(&copy, uri.as_str())
            .map_err(|_| EXPORT_ERROR)
    })
    .await
    .map_err(|_| EXPORT_ERROR)??;
    Ok(true)
}

pub async fn restore_file(
    app: &AppHandle,
    session: &Session,
    id: Uuid,
) -> Result<Option<String>, String> {
    let stage = private_stage(session).await?;
    let copy = session.restore(id, stage.path().to_owned()).await?;
    let saved = export(app, "Save verified copy", stage, copy).await?;
    Ok(saved.then(|| "Saved a verified copy.".into()))
}

pub async fn save_remote_file(
    app: &AppHandle,
    session: &Session,
    href: String,
) -> Result<Option<String>, String> {
    let stage = private_stage(session).await?;
    let copy = session.download(href, stage.path().to_owned()).await?;
    let saved = export(app, "Save a copy", stage, copy).await?;
    Ok(saved.then(|| "Saved a copy.".into()))
}

/// The only directory the app's FileProvider can share (`opened_files.xml`).
fn opened_root(app: &AppHandle) -> Result<PathBuf, &'static str> {
    let cache = app.path().app_cache_dir().map_err(|_| OPEN_ERROR)?;
    fs::create_dir_all(&cache).map_err(|_| OPEN_ERROR)?;
    // Android may reach user data through /data/user/0. The engine requires a symlink-free root.
    Ok(cache.canonicalize().map_err(|_| OPEN_ERROR)?.join("opened"))
}

/// Removes private copies a previous run left behind, before any NAS connection.
pub fn clear_stale(app: &AppHandle) {
    clear_opened(app);
    if let Ok(data) = app.path().app_local_data_dir() {
        let _ = fs::remove_dir_all(data.join(imports::RESTORE_DIRECTORY));
    }
}

/// Removes files left from earlier opens.
fn clear_opened(app: &AppHandle) {
    if let Ok(root) = opened_root(app) {
        let _ = fs::remove_dir_all(root);
    }
}

pub async fn open_remote_file(
    app: &AppHandle,
    session: &Session,
    href: String,
) -> Result<(), String> {
    let handle = app.clone();
    let folder = tokio::task::spawn_blocking(move || {
        clear_opened(&handle);
        let folder = opened_root(&handle)?.join(Uuid::new_v4().to_string());
        fs::create_dir_all(&folder).map_err(|_| OPEN_ERROR)?;
        Ok::<_, &'static str>(folder)
    })
    .await
    .map_err(|_| OPEN_ERROR)??;
    let copy = session.download(href, folder).await?;
    let app = app.clone();
    let opened = tokio::task::spawn_blocking(move || app.opennas_android().open_document(&copy))
        .await
        .map_err(|_| OPEN_ERROR)?
        .map_err(|_| OPEN_ERROR)?;
    if opened {
        Ok(())
    } else {
        Err("No app on this device can open this file. Save a copy instead.".into())
    }
}
