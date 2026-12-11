use std::{
    fs,
    io::{self, ErrorKind},
    path::Path,
};

use opennas_core::{PathSegment, state::BackupState};
use opennas_storage::{ItemRecord, Page, Store};
use uuid::{Uuid, Version};

pub const DIRECTORY: &str = "imports";

pub fn sanitize_name(name: &str) -> Result<PathSegment, &'static str> {
    PathSegment::parse(name).map_err(|_| "The selected file has an invalid name.")
}

pub fn sweep(root: &Path, records: &Store) -> Result<(), &'static str> {
    const CLEANUP_ERROR: &str = "OpenNAS could not clean up verified import copies.";
    let mut entries = match fs::read_dir(root) {
        Ok(entries) => entries,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
        Err(_) => return Err(CLEANUP_ERROR),
    };
    if entries.next().is_none() {
        return Ok(());
    }

    const LIMIT: u32 = 100;
    let mut offset = 0;
    loop {
        let page = records
            .list_by_state(
                BackupState::Verified,
                Page {
                    limit: LIMIT,
                    offset,
                },
            )
            .map_err(|_| CLEANUP_ERROR)?;
        for record in &page {
            delete_verified_copy(root, record).map_err(|_| CLEANUP_ERROR)?;
        }
        if page.len() < LIMIT as usize {
            return Ok(());
        }
        offset += LIMIT;
    }
}

fn delete_verified_copy(root: &Path, record: &ItemRecord) -> io::Result<()> {
    if record.state != BackupState::Verified || record.source_kind != "file" {
        return Ok(());
    }
    // A local engine source ID is the absolute source root and relative path, separated by NUL.
    let Some((directory, name)) = record.source_id.split_once('\0') else {
        return Ok(());
    };
    let directory = Path::new(directory);
    let Some(id) = directory.file_name().and_then(|id| id.to_str()) else {
        return Ok(());
    };
    if directory.parent() != Some(root)
        || !Uuid::parse_str(id).is_ok_and(|id| id.get_version() == Some(Version::Random))
        || !sanitize_name(name).is_ok_and(|segment| segment.as_str() == name)
    {
        return Ok(());
    }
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
    use opennas_core::{ContentHash, RemotePath};
    use opennas_storage::{ClaimExecutor, NewItem, TransitionPatch};
    use time::OffsetDateTime;

    use super::*;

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
        let now = OffsetDateTime::UNIX_EPOCH;
        let hash = ContentHash::from_bytes([5; 32]);

        let mut add = |directory: &Path, name: &str, verified: bool| {
            fs::create_dir_all(directory).unwrap();
            let file = directory.join(name);
            fs::write(&file, b"test copy").unwrap();
            let item = NewItem {
                id: Uuid::new_v4(),
                source_kind: "file".into(),
                source_id: format!("{}\0{name}", directory.display()),
                source_locator: None,
                source_size: 9,
                source_mtime: now,
                created_at: now,
            };
            let mut plan = TransitionPatch::new(now);
            plan.local_sha256 = Some(hash);
            plan.remote_path = Some(RemotePath::parse(name).unwrap());
            store.insert_planned(&item, &plan, None).unwrap();
            if verified {
                let claim = store.claim_next(ClaimExecutor::Engine, now, 1).unwrap();
                assert_eq!(claim[0].id, item.id);
                let verifying = store.accept_duplicate(&claim[0], now, None).unwrap();
                let mut patch = TransitionPatch::new(now);
                patch.verified_sha256 = Some(hash);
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
}
