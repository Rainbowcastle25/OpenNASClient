use std::{
    fs::{self, File, OpenOptions},
    io,
    path::{Path, PathBuf},
};

use tauri::{AppHandle, Manager};
use tauri_plugin_dialog::DialogExt;
use tauri_plugin_fs::{FilePath, FsExt};
use tokio::sync::oneshot;
use url::Url;
use uuid::Uuid;

use crate::{imports, session::Session};

const IMPORT_ERROR: &str = "OpenNAS could not copy the selected document into app storage.";
const RESTORE_ERROR: &str = "OpenNAS could not prepare the verified file for export.";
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
    let mut input = app
        .fs()
        .open(uri, tauri_plugin_fs::OpenOptions::new())
        .map_err(|_| IMPORT_ERROR)?;
    fs::create_dir_all(root).map_err(|_| IMPORT_ERROR)?;
    let directory = root.join(Uuid::new_v4().to_string());
    fs::create_dir(&directory).map_err(|_| IMPORT_ERROR)?;
    let copy = directory.join(name.as_str());
    let result = (|| {
        let mut output = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&copy)?;
        io::copy(&mut input, &mut output)?;
        output.sync_all()
    })();
    if result.is_err() {
        discard_import(&copy);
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

pub async fn choose_backup_files(app: &AppHandle, session: &Session) -> Result<usize, String> {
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
        return Ok(0);
    };
    let mut queued = 0;
    for file in files {
        let app = app.clone();
        let root = session.app_dir.join(imports::DIRECTORY);
        let copy = tokio::task::spawn_blocking(move || import_copy(&app, &root, file))
            .await
            .unwrap_or(Err(IMPORT_ERROR))
            .map_err(|error| format!("{queued} file(s) queued before an error. {error}"))?;
        if let Err(error) = session.enqueue(&copy).await {
            let _ = tokio::task::spawn_blocking(move || discard_import(&copy)).await;
            return Err(format!("{queued} file(s) queued before an error. {error}"));
        }
        queued += 1;
    }
    Ok(queued)
}

pub async fn restore_file(
    app: &AppHandle,
    session: &Session,
    id: Uuid,
) -> Result<Option<String>, String> {
    let root = session.app_dir.join("restored");
    let stage = tokio::task::spawn_blocking(move || {
        fs::create_dir_all(&root)?;
        tempfile::tempdir_in(root)
    })
    .await
    .map_err(|_| RESTORE_ERROR)?
    .map_err(|_| RESTORE_ERROR)?;
    let copy = session.restore(id, stage.path().to_owned()).await?;
    let name = copy
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or(RESTORE_ERROR)?;
    let (send, receive) = oneshot::channel();
    app.dialog()
        .file()
        .set_title("Save verified copy")
        .set_file_name(name)
        .save_file(move |file| {
            let _ = send.send(file);
        });
    let Some(picked) = receive
        .await
        .map_err(|_| "The Android save dialog is unavailable.")?
    else {
        return Ok(None);
    };
    let uri = document_uri(picked)?;
    let app = app.clone();
    tokio::task::spawn_blocking(move || {
        let _stage = stage;
        let mut input = File::open(copy).map_err(|_| EXPORT_ERROR)?;
        // ACTION_CREATE_DOCUMENT allocates a new document in the selected provider.
        let mut options = tauri_plugin_fs::OpenOptions::new();
        options.read(false).write(true);
        let mut output = app.fs().open(uri, options).map_err(|_| EXPORT_ERROR)?;
        io::copy(&mut input, &mut output).map_err(|_| EXPORT_ERROR)?;
        Ok::<_, &'static str>(())
    })
    .await
    .map_err(|_| EXPORT_ERROR)??;
    Ok(Some("Saved a verified copy.".into()))
}
