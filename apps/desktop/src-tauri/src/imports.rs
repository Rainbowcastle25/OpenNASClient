use std::{
    collections::HashSet,
    fs,
    io::{self, ErrorKind},
    path::{Path, PathBuf},
};

use opennas_core::{ContentHash, PathSegment, state::BackupState};
use opennas_storage::{ItemRecord, Page, Store, StoreError};
use uuid::{Uuid, Version};

pub const DIRECTORY: &str = "imports";
pub const RESTORE_DIRECTORY: &str = "restored";
const PAGE_SIZE: u32 = 100;

pub fn sanitize_name(name: &str) -> Result<PathSegment, &'static str> {
    PathSegment::parse(name).map_err(|_| "The selected file has an invalid name.")
}

pub fn sweep(root: &Path, records: &Store) -> Result<(), &'static str> {
    const CLEANUP_ERROR: &str = "OpenNAS could not clean up verified import copies.";
    let Some(mut entries) = managed_entries(root).map_err(|_| CLEANUP_ERROR)? else {
        return Ok(());
    };
    if entries
        .next()
        .transpose()
        .map_err(|_| CLEANUP_ERROR)?
        .is_none()
    {
        return Ok(());
    }

    let mut offset = 0;
    loop {
        let page = records
            .list_by_state(
                BackupState::Verified,
                Page {
                    limit: PAGE_SIZE,
                    offset,
                },
            )
            .map_err(|_| CLEANUP_ERROR)?;
        for record in &page {
            delete_verified_copy(root, record).map_err(|_| CLEANUP_ERROR)?;
        }
        if page.len() < PAGE_SIZE as usize {
            break;
        }
        offset += PAGE_SIZE;
    }
    sweep_superseded(root, records).map_err(|_| CLEANUP_ERROR)
}

/// Removes the private copy of a failed pick once another pick of the same file
/// is verified on the NAS after it. The engine no longer retries the failed one.
fn sweep_superseded(root: &Path, records: &Store) -> Result<(), StoreError> {
    let mut offset = 0;
    loop {
        let page = records.list_by_state(
            BackupState::Failed,
            Page {
                limit: PAGE_SIZE,
                offset,
            },
        )?;
        for record in &page {
            let (Some((_, name)), Some(hash)) = (import_source(root, record), record.local_sha256)
            else {
                continue;
            };
            let verified = records.live_files_with_hash(hash)?.iter().any(|other| {
                other.state == BackupState::Verified
                    && other.stands_in_for(record)
                    && import_source(root, other).is_some_and(|(_, twin)| twin == name)
            });
            // A copy that can't be removed now is tried again on the next sweep.
            if verified && delete_verified_copy(root, record).is_err() {
                return Ok(());
            }
        }
        if page.len() < PAGE_SIZE as usize {
            return Ok(());
        }
        offset += PAGE_SIZE;
    }
}

/// Removes private copies an earlier link left behind, once another copy of the
/// same file is verified on that NAS. One that can't be removed now is found
/// again at the next connection.
pub fn remove_covered(root: &Path, covered: &[ItemRecord]) {
    for record in covered {
        let _ = delete_verified_copy(root, record);
    }
}

pub fn cleanup_after_open(
    app_dir: &Path,
    database_id: ContentHash,
    records: &Store,
) -> Result<(), &'static str> {
    const RESTORE_CLEANUP_ERROR: &str = "OpenNAS could not clean up restore staging files.";
    remove_directory(&app_dir.join(RESTORE_DIRECTORY)).map_err(|_| RESTORE_CLEANUP_ERROR)?;
    sweep_orphan_imports(app_dir, database_id, records)
}

fn sweep_orphan_imports(
    app_dir: &Path,
    database_id: ContentHash,
    records: &Store,
) -> Result<(), &'static str> {
    const CLEANUP_ERROR: &str = "OpenNAS could not clean up unused import copies.";
    let root = app_dir.join(DIRECTORY);
    let Some(entries) = managed_entries(&root).map_err(|_| CLEANUP_ERROR)? else {
        return Ok(());
    };
    let mut candidates = HashSet::new();
    for entry in entries {
        let entry = entry.map_err(|_| CLEANUP_ERROR)?;
        let path = entry.path();
        if is_import_directory(&root, &path)
            && entry.file_type().map_err(|_| CLEANUP_ERROR)?.is_dir()
        {
            candidates.insert(path);
        }
    }

    retain_referenced(&root, records, &mut candidates).map_err(|_| CLEANUP_ERROR)?;
    // Import directories are shared across NAS accounts. Check all their databases
    // before deleting copies, and leave the candidates intact if any store fails.
    for entry in fs::read_dir(app_dir).map_err(|_| CLEANUP_ERROR)? {
        if candidates.is_empty() {
            break;
        }
        let entry = entry.map_err(|_| CLEANUP_ERROR)?;
        let path = entry.path();
        let Some(id) = path
            .file_name()
            .and_then(|name| name.to_str()?.strip_suffix(".sqlite3"))
            .and_then(|id| id.parse::<ContentHash>().ok())
        else {
            continue;
        };
        if id == database_id || !entry.file_type().map_err(|_| CLEANUP_ERROR)?.is_file() {
            continue;
        }
        if Store::open(path)
            .and_then(|other| retain_referenced(&root, &other, &mut candidates))
            .is_err()
        {
            return Ok(());
        }
    }
    for directory in candidates {
        remove_directory(&directory).map_err(|_| CLEANUP_ERROR)?;
    }
    Ok(())
}

fn retain_referenced(
    root: &Path,
    records: &Store,
    candidates: &mut HashSet<PathBuf>,
) -> Result<(), StoreError> {
    for state in BackupState::ALL {
        if state == BackupState::Cancelled {
            continue;
        }
        let mut offset = 0;
        while !candidates.is_empty() {
            let page = records.list_by_state(
                state,
                Page {
                    limit: PAGE_SIZE,
                    offset,
                },
            )?;
            for record in &page {
                if let Some((directory, _)) = import_source(root, record) {
                    candidates.remove(directory);
                }
            }
            if page.len() < PAGE_SIZE as usize {
                break;
            }
            offset += PAGE_SIZE;
        }
    }
    Ok(())
}

fn managed_entries(root: &Path) -> io::Result<Option<fs::ReadDir>> {
    match fs::symlink_metadata(root) {
        Ok(metadata) if metadata.is_dir() => fs::read_dir(root).map(Some),
        Ok(_) => Ok(None),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn remove_directory(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_dir() => fs::remove_dir_all(path),
        Ok(_) => Ok(()),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

fn is_import_directory(root: &Path, directory: &Path) -> bool {
    directory.parent() == Some(root)
        && directory
            .file_name()
            .and_then(|name| name.to_str()?.parse::<Uuid>().ok())
            .is_some_and(|id| id.get_version() == Some(Version::Random))
}

fn import_source<'a>(root: &Path, record: &'a ItemRecord) -> Option<(&'a Path, &'a str)> {
    if record.source_kind != "file" {
        return None;
    }
    // A local engine source ID is the absolute source root and relative path, separated by NUL.
    let (directory, name) = record.source_id.split_once('\0')?;
    let directory = Path::new(directory);
    (is_import_directory(root, directory)
        && sanitize_name(name).is_ok_and(|segment| segment.as_str() == name))
    .then_some((directory, name))
}

fn delete_verified_copy(root: &Path, record: &ItemRecord) -> io::Result<()> {
    let Some((directory, name)) = import_source(root, record) else {
        return Ok(());
    };
    match fs::symlink_metadata(directory) {
        Ok(metadata) if metadata.is_dir() => {}
        Ok(_) => return Ok(()),
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    }
    match fs::remove_file(directory.join(name)) {
        Ok(()) => {}
        Err(error) if error.kind() == ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    match fs::remove_dir(directory) {
        Ok(()) => Ok(()),
        Err(error)
            if matches!(
                error.kind(),
                ErrorKind::NotFound | ErrorKind::DirectoryNotEmpty
            ) =>
        {
            Ok(())
        }
        Err(error) => Err(error),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use opennas_core::RemotePath;
    use opennas_storage::{ClaimExecutor, NewItem, SanitizedErrorMessage, TransitionPatch};
    use time::OffsetDateTime;

    use super::*;

    const NOW: OffsetDateTime = OffsetDateTime::UNIX_EPOCH;
    const HASH: ContentHash = ContentHash::from_bytes([5; 32]);

    fn private_copy(directory: &Path, name: &str) -> PathBuf {
        fs::create_dir_all(directory).unwrap();
        let file = directory.join(name);
        fs::write(&file, b"test copy").unwrap();
        file
    }

    fn source_item(directory: &Path, name: &str) -> NewItem {
        NewItem {
            id: Uuid::new_v4(),
            source_kind: "file".into(),
            source_id: format!("{}\0{name}", directory.display()),
            source_locator: None,
            source_size: 9,
            source_mtime: NOW,
            created_at: NOW,
        }
    }

    fn plan(store: &mut Store, directory: &Path, name: &str) -> ItemRecord {
        let mut patch = TransitionPatch::new(NOW);
        patch.local_sha256 = Some(HASH);
        patch.remote_path = Some(RemotePath::parse(name).unwrap());
        store
            .insert_planned(&source_item(directory, name), &patch, None)
            .unwrap()
    }

    #[test]
    fn validates_and_normalizes_picker_names() {
        for invalid in ["", ".", "..", "a/b", "a\\b", "a\0b", "x.", &"é".repeat(128)] {
            assert!(sanitize_name(invalid).is_err(), "{invalid:?}");
        }
        assert_eq!(
            sanitize_name("cafe\u{301}.txt").unwrap().as_str(),
            "café.txt"
        );
        assert!(sanitize_name(&"a".repeat(255)).is_ok());
    }

    #[test]
    fn sweep_removes_only_verified_files_in_managed_import_directories() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join(DIRECTORY);
        let mut store = Store::open(temp.path().join("items.sqlite3")).unwrap();
        store.acquire_engine_lease(Uuid::new_v4()).unwrap();

        let mut add = |directory: &Path, name: &str, verified: bool| {
            let file = private_copy(directory, name);
            let item = plan(&mut store, directory, name);
            if verified {
                let claim = store.claim_next(ClaimExecutor::Engine, NOW, 1).unwrap();
                assert_eq!(claim[0].id, item.id);
                let verifying = store.accept_duplicate(&claim[0], NOW, None).unwrap();
                let mut patch = TransitionPatch::new(NOW);
                patch.verified_sha256 = Some(HASH);
                store
                    .transition_guarded(&verifying, BackupState::Verified, patch)
                    .unwrap();
            }
            file
        };

        let imported = root.join(Uuid::new_v4().to_string());
        let finished = add(&imported, "verified.txt", true);
        let original = add(
            &temp.path().join(Uuid::new_v4().to_string()),
            "original.txt",
            true,
        );
        let unmanaged = add(&root.join("unmanaged"), "unmanaged.txt", true);
        let waiting = add(&root.join(Uuid::new_v4().to_string()), "waiting.txt", false);

        sweep(&root, &store).unwrap();
        sweep(&root, &store).unwrap();
        assert!(!finished.exists());
        assert!(!imported.exists());
        assert!(original.exists());
        assert!(unmanaged.exists());
        assert!(waiting.exists());
    }

    #[test]
    fn sweep_removes_a_failed_copy_only_when_the_same_file_is_verified() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join(DIRECTORY);
        let mut store = Store::open(temp.path().join("items.sqlite3")).unwrap();
        store.acquire_engine_lease(Uuid::new_v4()).unwrap();
        let mut add = |name: &str, state: BackupState, seconds: i64| {
            let directory = root.join(Uuid::new_v4().to_string());
            let copy = private_copy(&directory, name);
            let mut source = source_item(&directory, name);
            source.created_at = NOW + time::Duration::seconds(seconds);
            let mut planned = TransitionPatch::new(source.created_at);
            planned.local_sha256 = Some(HASH);
            planned.remote_path = Some(RemotePath::parse(&format!("{seconds}-{name}")).unwrap());
            let item = store.insert_planned(&source, &planned, None).unwrap();
            let claim = store.claim_next(ClaimExecutor::Engine, NOW, 1).unwrap();
            assert_eq!(claim[0].id, item.id);
            let mut patch = TransitionPatch::new(NOW);
            if state == BackupState::Verified {
                let verifying = store.accept_duplicate(&claim[0], NOW, None).unwrap();
                patch.verified_sha256 = Some(HASH);
                store.transition_guarded(&verifying, state, patch).unwrap();
            } else {
                patch.last_error_kind = Some(opennas_core::ErrorKind::Permanent);
                patch.last_error_message = Some(SanitizedErrorMessage::from_safe_text("Failed"));
                store.transition_guarded(&claim[0], state, patch).unwrap();
            }
            copy
        };
        let superseded = add("video.mp4", BackupState::Failed, 0);
        add("video.mp4", BackupState::Verified, 0);
        let needed = add("other.mp4", BackupState::Failed, 0);
        // Picked after the backup, so that backup may be gone from the NAS by now.
        let picked_later = add("video.mp4", BackupState::Failed, 60);

        sweep(&root, &store).unwrap();
        assert!(!superseded.exists());
        assert!(needed.exists());
        assert!(picked_later.exists());
    }

    #[test]
    fn covered_copies_are_removed_but_files_outside_the_import_folder_never_are() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join(DIRECTORY);
        let mut store = Store::open(temp.path().join("earlier.sqlite3")).unwrap();
        store.acquire_engine_lease(Uuid::new_v4()).unwrap();
        let imported = root.join(Uuid::new_v4().to_string());
        let picked = temp.path().join(Uuid::new_v4().to_string());
        let copy = private_copy(&imported, "video.mp4");
        let original = private_copy(&picked, "original.mp4");
        let covered = [
            plan(&mut store, &imported, "video.mp4"),
            plan(&mut store, &picked, "original.mp4"),
        ];
        remove_covered(&root, &covered);
        assert!(!copy.exists());
        assert!(!imported.exists());
        assert!(original.exists());
    }

    #[test]
    fn startup_removes_unreferenced_and_cancelled_imports_across_accounts() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join(DIRECTORY);
        let current_id = ContentHash::from_bytes([1; 32]);
        let other_id = ContentHash::from_bytes([2; 32]);
        let mut current = Store::open(temp.path().join(format!("{current_id}.sqlite3"))).unwrap();
        let mut other = Store::open(temp.path().join(format!("{other_id}.sqlite3"))).unwrap();
        current.acquire_engine_lease(Uuid::new_v4()).unwrap();
        other.acquire_engine_lease(Uuid::new_v4()).unwrap();
        let unreferenced = root.join(Uuid::new_v4().to_string());
        private_copy(&unreferenced, "orphan.txt");
        let unmanaged = private_copy(&root.join("unmanaged"), "unmanaged.txt");
        let note = private_copy(&root, &Uuid::new_v4().to_string());

        let mut retained = Vec::new();
        let mut cancelled = None;
        for state in BackupState::ALL {
            let directory = root.join(Uuid::new_v4().to_string());
            let name = format!("{}.txt", state.as_str());
            let copy = private_copy(&directory, &name);
            // The second account has a queued reference the current store cannot see.
            let store = if state == BackupState::Queued {
                &mut other
            } else {
                &mut current
            };
            add_reference(store, &directory, &name, state);
            if state == BackupState::Cancelled {
                cancelled = Some(directory);
            } else {
                retained.push(copy);
            }
        }

        cleanup_after_open(temp.path(), current_id, &current).unwrap();
        cleanup_after_open(temp.path(), current_id, &current).unwrap();
        assert!(!unreferenced.exists());
        assert!(!cancelled.unwrap().exists());
        assert!(unmanaged.exists());
        assert!(note.exists());
        assert!(retained.iter().all(|file| file.exists()));
    }

    fn add_reference(store: &mut Store, directory: &Path, name: &str, state: BackupState) {
        use BackupState::*;
        let mut patch = TransitionPatch::new(NOW);
        let mut item = if matches!(state, Discovered | Failed | Cancelled) {
            store
                .insert_discovered(source_item(directory, name))
                .unwrap()
        } else {
            plan(store, directory, name)
        };
        if matches!(
            state,
            Transferring | Interrupted | Uploaded | Verifying | Verified
        ) {
            let claim = store.claim_next(ClaimExecutor::Engine, NOW, 1).unwrap();
            assert_eq!(item.id, claim[0].id);
            item = claim[0].clone();
        }
        if matches!(state, Verifying | Verified) {
            item = store.accept_duplicate(&item, NOW, None).unwrap();
            patch.verified_sha256 = Some(HASH);
        }
        if state == Interrupted {
            patch.last_error_kind = Some(opennas_core::ErrorKind::Transient);
            patch.next_attempt_at = Some(NOW);
        }
        if state == Failed {
            patch.last_error_kind = Some(opennas_core::ErrorKind::Permanent);
            patch.last_error_message =
                Some(SanitizedErrorMessage::from_safe_text("Source unavailable"));
        }
        if item.state != state {
            store.transition_guarded(&item, state, patch).unwrap();
        }
    }

    #[test]
    fn startup_clears_restore_staging_and_keeps_other_files() {
        let temp = tempfile::tempdir().unwrap();
        let id = ContentHash::from_bytes([1; 32]);
        let store = Store::open(temp.path().join(format!("{id}.sqlite3"))).unwrap();
        let staging = temp.path().join(RESTORE_DIRECTORY);
        private_copy(&staging.join("old-stage").join("nested"), "partial.txt");
        let original = private_copy(&temp.path().join("user-files"), "original.txt");
        #[cfg(unix)]
        std::os::unix::fs::symlink(original.parent().unwrap(), staging.join("link")).unwrap();

        cleanup_after_open(temp.path(), id, &store).unwrap();
        cleanup_after_open(temp.path(), id, &store).unwrap();
        assert!(!staging.exists());
        assert!(original.exists());
    }

    #[test]
    fn startup_keeps_imports_when_another_store_cannot_be_read() {
        let temp = tempfile::tempdir().unwrap();
        let id = ContentHash::from_bytes([1; 32]);
        let other = ContentHash::from_bytes([2; 32]);
        let store = Store::open(temp.path().join(format!("{id}.sqlite3"))).unwrap();
        fs::write(
            temp.path().join(format!("{other}.sqlite3")),
            b"invalid database",
        )
        .unwrap();
        let copy = private_copy(
            &temp.path().join(DIRECTORY).join(Uuid::new_v4().to_string()),
            "unresolved.txt",
        );

        cleanup_after_open(temp.path(), id, &store).unwrap();
        assert!(copy.exists());
    }
}
