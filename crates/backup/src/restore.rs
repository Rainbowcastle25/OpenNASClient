use std::{
    collections::HashMap,
    io::{self, ErrorKind},
    path::{Path, PathBuf},
    sync::Arc,
};

use cap_std::fs::{Dir, OpenOptions};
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
        directory: RemotePath,
        hashes_by_href: HashMap<String, ContentHash>,
    },
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct RestoreSummary {
    pub restored: usize,
    pub already_present: usize,
}

impl<T: Transport, C: Clock, J: JitterRng> Engine<T, C, J> {
    pub async fn restore(
        &self,
        request: RestoreRequest,
        cancel: CancellationToken,
    ) -> Result<RestoreSummary, BackupError> {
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
                    if item.state != Verified {
                        return Err(BackupError::ItemUnavailable);
                    }
                    let path = required_path(&item)?;
                    let hash = item.verified_sha256.ok_or(BackupError::InvalidRecord)?;
                    let entry = tokio::select! {
                        biased;
                        () = cancel.cancelled() => return Err(BackupError::Cancelled),
                        entry = self.transport.stat(path) => entry?.ok_or(BackupError::ItemUnavailable)?,
                    };
                    self.restore_entry(&root, &entry, path, hash, &cancel, &mut summary)
                        .await?;
                }
            }
            RestoreSelection::RemoteDirectory {
                directory,
                hashes_by_href,
            } => {
                let mut pending = vec![(None, directory)];
                while let Some((entry, path)) = pending.pop() {
                    let listing = tokio::select! {
                        biased;
                        () = cancel.cancelled() => return Err(BackupError::Cancelled),
                        result = async {
                            match entry {
                                Some(entry) => self.transport.list_entry(&entry, LIST_LIMIT).await,
                                None => self.transport.list(&path, LIST_LIMIT).await,
                            }
                        } => result?,
                    };
                    for entry in listing.entries {
                        if entry.path.parent().as_ref() != Some(&path) {
                            return Err(BackupError::InvalidRecord);
                        }
                        entry.path.to_local_relative()?;
                        if entry.is_dir {
                            pending.push((Some(entry.clone()), entry.path));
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
    ) -> Result<(), BackupError> {
        if entry.is_dir {
            return Err(BackupError::InvalidRecord);
        }
        let relative = path.to_local_relative()?;
        let root = Arc::clone(root);
        let (temp, file) = blocking(move || {
            let (dir, _) = parent_and_name(root.try_clone()?, &relative, true)?;
            RestoreTemp::new(dir)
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
        let path = path.clone();
        let cancel = cancel.clone();
        if blocking(move || temp.persist_noclobber(&path, expected, &cancel)).await? {
            summary.restored += 1;
        } else {
            summary.already_present += 1;
        }
        Ok(())
    }
}

struct RestoreTemp {
    dir: Dir,
    name: PathBuf,
}

impl RestoreTemp {
    fn new(dir: Dir) -> Result<(Self, std::fs::File), BackupError> {
        let name = PathBuf::from(format!(".opennas-restore-{}.part", Uuid::new_v4()));
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        cap_std::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let file = dir.open_with(&name, &options)?.into_std();
        Ok((Self { dir, name }, file))
    }

    fn persist_noclobber(
        self,
        path: &RemotePath,
        expected: ContentHash,
        cancel: &CancellationToken,
    ) -> Result<bool, BackupError> {
        for index in 0..=MAX_CONFLICTS {
            if cancel.is_cancelled() {
                return Err(BackupError::Cancelled);
            }
            let Some(candidate) = conflict_path(path, index) else {
                break;
            };
            let local = candidate.to_local_relative()?;
            let name = local.file_name().ok_or(BackupError::InvalidRecord)?;
            // Link the verified file in the open directory. The operation fails
            // atomically if the destination exists, including if it is a symlink.
            match self.dir.hard_link(&self.name, &self.dir, name) {
                Ok(()) => return Ok(true),
                Err(error) if error.kind() == ErrorKind::AlreadyExists => {
                    match self.existing_hash(Path::new(name)) {
                        Ok(hash) if hash == expected => return Ok(false),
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
        let file = open_regular(&self.dir, name)?;
        Ok(hash_reader(file, CHUNK_SIZE)?.0)
    }
}

impl Drop for RestoreTemp {
    fn drop(&mut self) {
        if let Err(error) = self.dir.remove_file(&self.name) {
            tracing::warn!(kind = ?error.kind(), "Could not remove the restore temp file");
        }
    }
}
