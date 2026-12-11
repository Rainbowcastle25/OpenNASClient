use std::{
    collections::HashMap,
    io::{self, ErrorKind},
    path::{Path, PathBuf},
    sync::Arc,
};

use cap_fs_ext::{DirExt, FollowSymlinks, MetadataExt, OpenOptionsFollowExt};
use cap_std::fs::{Dir, DirBuilder, File, Metadata, OpenOptions};
use futures_util::StreamExt;
use opennas_core::{
    Clock, ContentHash, JitterRng, RemotePath, StreamingHasher, hash_reader,
    state::BackupState::Verified,
};
use opennas_protocol::{RemoteEntry, Transport};
use tokio::io::AsyncWriteExt;
use uuid::Uuid;

use crate::{
    BackupError, CancellationToken, Engine, ItemId, blocking,
    engine::{LIST_LIMIT, MAX_CONFLICTS, conflict_path, required_path},
    local::{CHUNK_SIZE, open_regular, open_root, parent_and_name},
};

#[derive(Debug)]
pub struct RestoreRequest {
    pub selection: RestoreSelection,
    pub dest_root: PathBuf,
}

#[derive(Debug)]
pub enum RestoreSelection {
    Items(Vec<ItemId>),
    /// The caller supplies trusted manifest hashes keyed by exact server href.
    /// A file without a manifest hash may use this store's verified hash.
    RemoteDirectory {
        directory: RemoteEntry,
        hashes_by_href: HashMap<String, ContentHash>,
    },
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct RestoreSummary {
    pub restored: usize,
    pub already_present: usize,
    pub item_outcomes: Vec<(ItemId, RestoreOutcome)>,
    pub renamed: Vec<RestoreRename>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct RestoreRename {
    /// Original remote path, relative to the configured collection.
    pub original: String,
    /// Actual local path, relative to the destination, with slash separators.
    pub restored: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RestoreOutcome {
    Restored,
    RestoredFromQuarantine,
    AlreadyPresent,
}

impl<T: Transport, C: Clock, J: JitterRng> Engine<T, C, J> {
    pub async fn restore(
        &self,
        request: RestoreRequest,
        cancel: CancellationToken,
    ) -> Result<RestoreSummary, BackupError> {
        self.ensure_lease().await?;
        let root = blocking(move || {
            Ok(Arc::new(open_root(&std::path::absolute(
                request.dest_root,
            )?)?))
        })
        .await?;
        let mut summary = RestoreSummary::default();
        match request.selection {
            RestoreSelection::Items(ids) => {
                for id in ids {
                    let item = self.item(id).await?;
                    let (quarantine, hash) = if item.state == Verified {
                        (
                            None,
                            item.verified_sha256.ok_or(BackupError::InvalidRecord)?,
                        )
                    } else {
                        let quarantine = item
                            .quarantine_path
                            .as_ref()
                            .ok_or(BackupError::ItemUnavailable)?;
                        let hash = item.local_sha256.ok_or(BackupError::InvalidRecord)?;
                        if item.quarantine_sha256 != Some(hash) {
                            return Err(BackupError::InvalidRecord);
                        }
                        (Some(quarantine), hash)
                    };
                    let path = required_path(&item)?;
                    let remote = quarantine.unwrap_or(path);
                    let entry = tokio::select! {
                        biased;
                        () = cancel.cancelled() => return Err(BackupError::Cancelled),
                        entry = self.transport.stat(remote) => entry?.ok_or(BackupError::ItemUnavailable)?,
                    };
                    let restored = self
                        .restore_entry(&root, &entry, path, hash, &cancel, &mut summary)
                        .await?;
                    let outcome = match (restored, item.state) {
                        (true, Verified) => RestoreOutcome::Restored,
                        (true, _) => RestoreOutcome::RestoredFromQuarantine,
                        (false, _) => RestoreOutcome::AlreadyPresent,
                    };
                    summary.item_outcomes.push((id, outcome));
                }
            }
            RestoreSelection::RemoteDirectory {
                directory,
                hashes_by_href,
            } => {
                if !directory.is_dir {
                    return Err(BackupError::InvalidRecord);
                }
                let mut pending = vec![directory];
                while let Some(directory) = pending.pop() {
                    let listing = tokio::select! {
                        biased;
                        () = cancel.cancelled() => return Err(BackupError::Cancelled),
                        result = self.transport.list_entry(&directory, LIST_LIMIT) => result?,
                    };
                    if listing.truncated {
                        return Err(BackupError::ListingTruncated);
                    }
                    for entry in listing.entries {
                        if entry.path.parent().as_ref() != Some(&directory.path) {
                            return Err(BackupError::InvalidRecord);
                        }
                        if entry.is_dir {
                            pending.push(entry);
                        } else {
                            let hash = match hashes_by_href.get(entry.raw_href()) {
                                Some(hash) => *hash,
                                None => {
                                    let path = entry.path.clone();
                                    self.db(move |store| store.verified_hash_at(&path))
                                        .await?
                                        .ok_or(BackupError::Integrity)?
                                }
                            };
                            self.restore_entry(
                                &root,
                                &entry,
                                &entry.path,
                                hash,
                                &cancel,
                                &mut summary,
                            )
                            .await?;
                        }
                    }
                }
            }
        }
        Ok(summary)
    }

    async fn restore_entry(
        &self,
        root: &Arc<Dir>,
        entry: &RemoteEntry,
        path: &RemotePath,
        expected: ContentHash,
        cancel: &CancellationToken,
        summary: &mut RestoreSummary,
    ) -> Result<bool, BackupError> {
        if entry.is_dir {
            return Err(BackupError::InvalidRecord);
        }
        let local = restore_path(path);
        let relative = local.clone();
        let root = Arc::clone(root);
        let (temp, file) = blocking(move || {
            let (destination, _) = parent_and_name(root.try_clone()?, &relative, true)?;
            RestoreTemp::new(destination)
        })
        .await?;

        let mut file = tokio::fs::File::from_std(file);
        let mut hasher = StreamingHasher::new();
        tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(BackupError::Cancelled),
            result = async {
                let (_, mut body) = self.transport.get_entry_stream(entry).await?;
                while let Some(chunk) = body.next().await {
                    let chunk = chunk?;
                    file.write_all(&chunk).await?;
                    hasher.update(&chunk);
                }
                Ok::<(), BackupError>(())
            } => result?,
        }
        if hasher.finalize().0 != expected {
            return Err(BackupError::Integrity);
        }
        file.sync_all().await?;
        drop(file);
        let name = local
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or(BackupError::InvalidRecord)?;
        let target = RemotePath::parse(name)?;
        let cancel = cancel.clone();
        let (restored, final_name) =
            blocking(move || temp.persist_noclobber(&target, expected, &cancel)).await?;
        summary.record(restored, path, &local.with_file_name(final_name));
        Ok(restored)
    }
}

fn restore_path(path: &RemotePath) -> PathBuf {
    #[cfg(windows)]
    {
        path.segments()
            .iter()
            .map(opennas_core::PathSegment::portable_restore_name)
            .collect()
    }
    #[cfg(not(windows))]
    {
        path.segments()
            .iter()
            .map(opennas_core::PathSegment::as_str)
            .collect()
    }
}

impl RestoreSummary {
    fn record(&mut self, restored: bool, original: &RemotePath, local: &Path) {
        if restored {
            self.restored += 1;
        } else {
            self.already_present += 1;
        }
        let original = original.to_string();
        let local = local
            .to_string_lossy()
            .replace(std::path::MAIN_SEPARATOR, "/");
        if local != original {
            self.renamed.push(RestoreRename {
                original,
                restored: local,
            });
        }
    }
}

struct RestoreTemp {
    destination: Dir,
    staging: Option<Dir>,
    staging_name: PathBuf,
    verified_file: Option<File>,
}

const STAGED_FILE: &str = "content";

impl RestoreTemp {
    fn new(destination: Dir) -> Result<(Self, std::fs::File), BackupError> {
        let staging_name = PathBuf::from(format!(".opennas-restore-{}", Uuid::new_v4()));
        let builder = DirBuilder::new();
        #[cfg(unix)]
        let builder = {
            let mut builder = builder;
            cap_std::fs::DirBuilderExt::mode(&mut builder, 0o700);
            builder
        };
        destination.create_dir_with(&staging_name, &builder)?;
        let staging = destination.open_dir_nofollow(&staging_name)?;
        let mut stage = Self {
            destination,
            staging: Some(staging),
            staging_name,
            verified_file: None,
        };
        let mut options = OpenOptions::new();
        options
            .write(true)
            .create_new(true)
            .follow(FollowSymlinks::No);
        #[cfg(unix)]
        cap_std::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let file = stage.staging()?.open_with(STAGED_FILE, &options)?;
        stage.verified_file = Some(file.try_clone()?);
        Ok((stage, file.into_std()))
    }

    fn staging(&self) -> Result<&Dir, BackupError> {
        self.staging.as_ref().ok_or(BackupError::InvalidRecord)
    }

    fn check_identity(&self) -> Result<(), BackupError> {
        let staging = self.staging()?;
        let named_dir = self.destination.open_dir_nofollow(&self.staging_name)?;
        let named_file = open_regular(staging, Path::new(STAGED_FILE))?;
        let verified = self
            .verified_file
            .as_ref()
            .ok_or(BackupError::InvalidRecord)?;
        if !same_file(&named_dir.dir_metadata()?, &staging.dir_metadata()?)
            || !same_file(&named_file.metadata()?, &verified.metadata()?)
        {
            return Err(BackupError::Integrity);
        }
        Ok(())
    }

    fn persist_noclobber(
        self,
        path: &RemotePath,
        expected: ContentHash,
        cancel: &CancellationToken,
    ) -> Result<(bool, String), BackupError> {
        self.persist_with(path, expected, cancel, publish_noclobber)
    }

    fn persist_with(
        self,
        path: &RemotePath,
        expected: ContentHash,
        cancel: &CancellationToken,
        publish: impl Fn(&Dir, &Dir, &Path) -> io::Result<()>,
    ) -> Result<(bool, String), BackupError> {
        for index in 0..=MAX_CONFLICTS {
            if cancel.is_cancelled() {
                return Err(BackupError::Cancelled);
            }
            let Some(candidate) = conflict_path(path, index) else {
                break;
            };
            let name = candidate.file_name().as_str();
            // Link the verified file in the open directory. The operation fails
            // atomically if the destination exists, including if it is a symlink.
            self.check_identity()?;
            match publish(self.staging()?, &self.destination, Path::new(name)) {
                Ok(()) => return Ok((true, name.to_owned())),
                Err(error) if error.kind() == ErrorKind::AlreadyExists => {
                    match self.existing_hash(Path::new(name)) {
                        Ok(hash) if hash == expected => return Ok((false, name.to_owned())),
                        Ok(_) => {}
                        Err(error) if error.kind() == ErrorKind::NotFound => continue,
                        Err(error) => return Err(error.into()),
                    }
                }
                Err(error) => return Err(error.into()),
            }
        }
        Err(BackupError::ConflictLimit)
    }

    fn existing_hash(&self, name: &Path) -> io::Result<ContentHash> {
        let file = open_regular(&self.destination, name)?;
        Ok(hash_reader(file, CHUNK_SIZE)?.0)
    }
}

/// Publishes the staged file under `name` without replacing anything there.
///
/// Android's SELinux policy denies hard links to app processes, so Android
/// renames with `RENAME_NOREPLACE` instead. Both fail atomically with
/// `AlreadyExists` when the name is taken, including by a symlink.
#[cfg(not(target_os = "android"))]
fn publish_noclobber(staging: &Dir, destination: &Dir, name: &Path) -> io::Result<()> {
    staging.hard_link(STAGED_FILE, destination, name)
}

#[cfg(target_os = "android")]
fn publish_noclobber(staging: &Dir, destination: &Dir, name: &Path) -> io::Result<()> {
    rename_noreplace(staging, destination, name)
}

#[cfg(any(target_os = "android", all(test, target_os = "linux")))]
fn rename_noreplace(staging: &Dir, destination: &Dir, name: &Path) -> io::Result<()> {
    use rustix::fs::{RenameFlags, renameat_with};
    renameat_with(
        staging,
        STAGED_FILE,
        destination,
        name,
        RenameFlags::NOREPLACE,
    )
    .map_err(io::Error::from)
}

fn same_file(a: &Metadata, b: &Metadata) -> bool {
    (a.dev(), a.ino()) == (b.dev(), b.ino())
}

impl Drop for RestoreTemp {
    fn drop(&mut self) {
        self.verified_file.take();
        if let Some(dir) = self.staging.take()
            && let Err(error) = dir.remove_open_dir_all()
        {
            tracing::warn!(kind = ?error.kind(), "Could not remove the restore staging directory");
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::io::Write;

    use super::*;

    #[test]
    fn f4_staging_entry_must_still_name_the_verified_file() {
        let root = tempfile::tempdir().unwrap();
        let destination = open_root(root.path()).unwrap();
        let (stage, mut file) = RestoreTemp::new(destination).unwrap();
        let staging = stage.staging().unwrap();
        #[cfg(unix)]
        assert_eq!(
            cap_std::fs::PermissionsExt::mode(&staging.dir_metadata().unwrap().permissions())
                & 0o777,
            0o700
        );
        file.write_all(b"verified").unwrap();
        let expected = hash_reader(b"verified".as_slice(), CHUNK_SIZE).unwrap().0;
        staging.rename(STAGED_FILE, staging, "previous").unwrap();
        staging.write(STAGED_FILE, b"other").unwrap();
        drop(file);
        let path = RemotePath::parse("photo.jpg").unwrap();
        assert!(
            stage
                .persist_noclobber(&path, expected, &CancellationToken::new())
                .is_err()
        );
        assert!(root.path().read_dir().unwrap().next().is_none());
    }

    #[test]
    fn r2_8_stages_beside_the_target_to_avoid_cross_device_publish() {
        let root = tempfile::tempdir().unwrap();
        let mount = root.path().join("mounted");
        std::fs::create_dir(&mount).unwrap();
        let destination = open_root(&mount).unwrap();
        let (stage, mut file) = RestoreTemp::new(destination).unwrap();
        file.write_all(b"verified").unwrap();
        drop(file);
        let expected = hash_reader(b"verified".as_slice(), CHUNK_SIZE).unwrap().0;
        let path = RemotePath::parse("mounted/photo.jpg").unwrap();
        let stage_name = stage.staging_name.clone();
        let restored = stage.persist_with(
            &path,
            expected,
            &CancellationToken::new(),
            |staging, destination, name| {
                // Model the nested directory as a mount boundary at publish time.
                let Ok(inside_mount) = destination.open_dir_nofollow(&stage_name) else {
                    return Err(io::Error::from(ErrorKind::CrossesDevices));
                };
                if !same_file(&inside_mount.dir_metadata()?, &staging.dir_metadata()?) {
                    return Err(io::Error::from(ErrorKind::CrossesDevices));
                }
                staging.hard_link(STAGED_FILE, destination, name)
            },
        );
        assert_eq!(restored.unwrap(), (true, "photo.jpg".into()));
        assert_eq!(std::fs::read(mount.join("photo.jpg")).unwrap(), b"verified");
        assert_eq!(mount.read_dir().unwrap().count(), 1);
        assert_eq!(root.path().read_dir().unwrap().count(), 1);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn android_rename_publish_never_replaces_an_existing_name() {
        let root = tempfile::tempdir().unwrap();
        let destination = Dir::open_ambient_dir(root.path(), cap_std::ambient_authority()).unwrap();
        std::fs::write(root.path().join("photo.jpg"), b"existing").unwrap();
        std::os::unix::fs::symlink("elsewhere", root.path().join("link.jpg")).unwrap();
        let (stage, mut file) = RestoreTemp::new(destination).unwrap();
        file.write_all(b"verified").unwrap();
        drop(file);
        let staging = stage.staging().unwrap();
        for taken in ["photo.jpg", "link.jpg"] {
            let error =
                rename_noreplace(staging, &stage.destination, Path::new(taken)).unwrap_err();
            assert_eq!(error.kind(), ErrorKind::AlreadyExists);
        }
        assert_eq!(
            std::fs::read(root.path().join("photo.jpg")).unwrap(),
            b"existing"
        );
        let expected = hash_reader(b"verified".as_slice(), CHUNK_SIZE).unwrap().0;
        let path = RemotePath::parse("photo.jpg").unwrap();
        let restored = stage.persist_with(&path, expected, &CancellationToken::new(), |s, d, n| {
            rename_noreplace(s, d, n)
        });
        assert_eq!(restored.unwrap(), (true, "photo (2).jpg".into()));
        assert_eq!(
            std::fs::read(root.path().join("photo.jpg")).unwrap(),
            b"existing"
        );
        assert_eq!(
            std::fs::read(root.path().join("photo (2).jpg")).unwrap(),
            b"verified"
        );
        // The staging directory is removed, leaving only the two originals and the restore.
        assert_eq!(root.path().read_dir().unwrap().count(), 3);
    }

    #[test]
    fn portable_restore_names_map_reserved_characters_and_windows_devices() {
        use opennas_core::PathSegment;

        for (remote, expected) in [
            ("notes:today.txt", "notes_today.txt"),
            ("a<:>?*\"|b.txt", "a_______b.txt"),
            ("AUX.txt", "AUX_.txt"),
            ("con .txt", "con _.txt"),
            ("LPT¹.tar.gz", "LPT¹_.tar.gz"),
            ("PRN", "PRN_"),
            ("COM0.txt", "COM0.txt"),
        ] {
            assert_eq!(
                PathSegment::parse(remote).unwrap().portable_restore_name(),
                expected
            );
        }
        let long_name = PathSegment::parse(&format!("nul.{}é", "a".repeat(249))).unwrap();
        let mapped = long_name.portable_restore_name();
        assert!(mapped.len() <= 255);
        assert!(mapped.starts_with("nul_."));
        RemotePath::parse(&mapped)
            .unwrap()
            .to_local_relative()
            .unwrap();
    }

    #[test]
    fn portable_restore_applies_conflict_suffix_after_mapping_and_reports_the_name() {
        let root = tempfile::tempdir().unwrap();
        let original = RemotePath::parse("notes:today.txt").unwrap();
        let mapped = RemotePath::parse(&original.file_name().portable_restore_name()).unwrap();
        let collision = root.path().join("notes_today.txt");
        std::fs::write(&collision, b"existing").unwrap();
        let destination = open_root(root.path()).unwrap();
        let (stage, mut file) = RestoreTemp::new(destination).unwrap();
        file.write_all(b"verified").unwrap();
        drop(file);
        let expected = hash_reader(b"verified".as_slice(), CHUNK_SIZE).unwrap().0;

        let (restored, name) = stage
            .persist_noclobber(&mapped, expected, &CancellationToken::new())
            .unwrap();
        let mut summary = RestoreSummary::default();
        summary.record(restored, &original, Path::new(&name));
        assert_eq!(summary.restored, 1);
        assert_eq!(
            summary.renamed,
            [RestoreRename {
                original: "notes:today.txt".into(),
                restored: "notes_today (2).txt".into(),
            }]
        );
        assert_eq!(std::fs::read(root.path().join(name)).unwrap(), b"verified");
        assert_eq!(std::fs::read(collision).unwrap(), b"existing");
    }
}
