//! Carries waiting files over to a new link to the same companion.
//!
//! Every link gets its own account and database, so relinking used to strand the
//! files that were still waiting. The new account copies them into its own queue.
//! It never writes to the old one, and each copied item keeps its ID, content
//! hash and remote path. Running this again, or after a crash halfway, finds the
//! items that already moved and skips them. A file that did reach the NAS before
//! the old link ended is found at its path and only verified.

use std::{
    collections::HashMap,
    io,
    path::{Path, PathBuf},
};

use opennas_core::{
    Clock, ContentHash, JitterRng,
    state::BackupState::{Cancelled, Failed, Verified},
};
use opennas_protocol::Transport;
use opennas_storage::{
    Companion, ItemRecord, NewItem, Store, StoreError, TransitionPatch, split_file_source,
};
use time::OffsetDateTime;

use crate::{
    BackupError, Engine, ItemId,
    engine::{has_twin, retry_names, same_file},
    local::LocalSource,
};

/// How sure we are that two accounts were linked to one companion.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SameCompanion {
    /// Both accounts are pinned to one certificate, and the NAS proved it holds
    /// that certificate's private key.
    Proven,
    /// The companion ID matches but the certificate differs. Anyone on the network
    /// can read a companion's ID and repeat it, so only the user can confirm this.
    Claimed,
    No,
}

pub fn same_companion(new: Companion, old: Companion) -> SameCompanion {
    let ids = new.id.zip(old.id).map(|(new, old)| new == old);
    match (new.pin == old.pin, ids) {
        (_, Some(false)) | (false, None) => SameCompanion::No,
        (true, _) => SameCompanion::Proven,
        (false, Some(true)) => SameCompanion::Claimed,
    }
}

/// The databases of earlier accounts.
#[derive(Debug, Clone, Default)]
pub struct EarlierAccounts {
    /// Accounts on this same companion, by proof or by the user's answer. Files
    /// move only from these, and only these can show that a private copy is
    /// no longer needed.
    pub from: Vec<PathBuf>,
    /// Every account that names this companion, whether or not the user has said
    /// it is the same. What was settled there stays settled. This can only stop a
    /// move. Accounts from `from` may be repeated here.
    pub evidence: Vec<PathBuf>,
}

/// What [`Engine::carry_over`] did.
#[derive(Debug, Default)]
pub struct CarriedOver {
    /// Files that are now queued here.
    pub queued: usize,
    /// Waiting private copies of a file that another copy has since backed up.
    /// The app can remove them.
    pub covered: Vec<ItemRecord>,
    /// Databases that can't be read, in full or in part. Files may still be waiting there.
    pub unreadable: Vec<PathBuf>,
}

/// What [`Engine::count_carry_over`] found.
#[derive(Debug, Default)]
pub struct Waiting {
    /// Files that [`Engine::carry_over`] would queue.
    pub files: usize,
    pub unreadable: Vec<PathBuf>,
}

impl<T: Transport, C: Clock, J: JitterRng> Engine<T, C, J> {
    /// Looks at what [`Self::carry_over`] would do, without doing it.
    pub async fn count_carry_over(
        &self,
        earlier: EarlierAccounts,
        copies: Option<&Path>,
    ) -> Result<Waiting, BackupError> {
        self.ensure_lease().await?;
        let copies = copies.map(Path::to_owned);
        self.db(move |store| {
            let selection = select(store, earlier, copies.as_deref())?;
            Ok(Waiting {
                files: selection.waiting.len(),
                unreadable: selection.unreadable,
            })
        })
        .await
    }

    /// Queues the files that `earlier.from` still had waiting. The caller must
    /// have established that those accounts are on this same companion. `copies`
    /// is where the app keeps its private copies, as in [`Self::retry_failed`].
    pub async fn carry_over(
        &self,
        earlier: EarlierAccounts,
        copies: Option<&Path>,
    ) -> Result<CarriedOver, BackupError> {
        self.ensure_lease().await?;
        let copies = copies.map(Path::to_owned);
        let now = self.clock.now();
        self.db(move |store| {
            let selection = select(store, earlier, copies.as_deref())?;
            let mut queued = 0;
            for item in selection.waiting {
                // Each item moves in its own transaction, under its own ID.
                queued += usize::from(queue(store, item, now)?);
            }
            Ok(CarriedOver {
                queued,
                covered: selection.covered,
                unreadable: selection.unreadable,
            })
        })
        .await
    }
}

#[derive(Default)]
struct Selection {
    waiting: Vec<ItemRecord>,
    covered: Vec<ItemRecord>,
    unreadable: Vec<PathBuf>,
    /// How often an earlier account was asked about a request.
    #[cfg(test)]
    lookups: usize,
}

/// An earlier account's open database.
struct Account {
    path: PathBuf,
    store: Store,
    /// Whether it is known to be on this companion, and not just named like it.
    same: bool,
    readable: bool,
}

impl Account {
    /// Returns what `read` finds. A damaged database counts as finding nothing, so
    /// it can't hold up the other accounts. A busy one is an error, to try again.
    fn read<R: Default>(
        &mut self,
        read: impl FnOnce(&Store) -> Result<R, StoreError>,
    ) -> Result<R, StoreError> {
        match unless_damaged(read(&self.store))? {
            Some(found) => Ok(found),
            None => {
                self.readable = false;
                Ok(R::default())
            }
        }
    }

    /// Whether this request was dealt with there, itself or by a later one for the
    /// same version: backed up, cancelled, or replaced because the file changed. An
    /// older record doesn't count: the user may have added the file again since,
    /// because its backup was deleted from the NAS.
    fn settled(&mut self, item: &ItemRecord, hash: ContentHash) -> Result<bool, StoreError> {
        let found = self
            .read(|store| store.find_repeats(&item.source_kind, &item.first_source_id(), hash))?;
        // An account that has this request itself knows the order without a clock.
        let ordered = found.iter().any(|other| other.id == item.id);
        Ok(found
            .iter()
            .filter(|other| !ordered || other.repeats() >= item.repeats())
            .any(|other| {
                // Moving a version whose file has changed would upload the new one again.
                let replaced = other.is_replaced_version()
                    && (other.id == item.id || other.updated_at >= item.created_at);
                replaced || settles(other, item)
            }))
    }

    /// Whether another private copy of the file was backed up there.
    fn has_verified_twin(
        &mut self,
        item: &ItemRecord,
        hash: ContentHash,
        copies: &Path,
    ) -> Result<bool, StoreError> {
        let mut twins = self.read(|store| store.live_files_with_hash(hash))?;
        twins.retain(|twin| twin.state == Verified);
        Ok(has_twin(item, &twins, copies))
    }
}

/// Whether `other`, a record of the same file version, was settled as this same
/// request or after it was made.
fn settles(other: &ItemRecord, item: &ItemRecord) -> bool {
    let settled_at = match other.state {
        Verified => other.verified_at,
        Cancelled => Some(other.updated_at),
        _ => return false,
    };
    other.id == item.id || settled_at >= Some(item.created_at)
}

/// Whether this account already has the file, so the request isn't needed here.
fn is_here(store: &Store, item: &ItemRecord, hash: ContentHash) -> Result<bool, StoreError> {
    let found = store.find_repeats(&item.source_kind, &item.first_source_id(), hash)?;
    Ok(found.iter().any(|other| {
        let live = !matches!(other.state, Verified | Cancelled) && !other.is_replaced_version();
        // A source ID is unique, so this one has no room for another record.
        live || settles(other, item) || other.source_id == item.source_id
    }))
}

fn unless_damaged<R>(result: Result<R, StoreError>) -> Result<Option<R>, StoreError> {
    match result {
        Ok(found) => Ok(Some(found)),
        Err(error) if error.is_temporary() => Err(error),
        Err(_) => Ok(None),
    }
}

/// Finds the files that are waiting in `earlier.from` and nowhere settled.
fn select(
    store: &Store,
    earlier: EarlierAccounts,
    copies: Option<&Path>,
) -> Result<Selection, StoreError> {
    let mut selection = Selection::default();
    let mut accounts = Vec::new();
    let mut requests = Vec::new();
    let EarlierAccounts { from, mut evidence } = earlier;
    evidence.retain(|path| !from.contains(path));
    let paths = from.into_iter().map(|path| (path, true));
    for (path, same) in paths.chain(evidence.into_iter().map(|path| (path, false))) {
        let Some(old) = unless_damaged(Store::open(&path))? else {
            selection.unreadable.push(path);
            continue;
        };
        let mut account = Account {
            path,
            store: old,
            same,
            readable: true,
        };
        // Read them for every account, because that also finds damaged records.
        let waiting = account.read(Store::waiting_files)?;
        requests.extend(waiting.into_iter().filter(|_| same));
        accounts.push(account);
    }

    // A chain of links can leave one file waiting in several accounts. It moves once.
    // Settled requests go first, so that none of them hides a newer one. Copies of one
    // request share its ID, and old accounts keep them forever, so look each up once.
    let mut open: HashMap<ItemId, bool> = HashMap::new();
    let mut newest: HashMap<(String, ContentHash), ItemRecord> = HashMap::new();
    for item in requests {
        let Some(hash) = item.local_sha256 else {
            continue;
        };
        let is_open = match open.get(&item.id) {
            Some(known) => *known,
            None => {
                let mut is_open = !is_here(store, &item, hash)?;
                for account in &mut accounts {
                    if !is_open {
                        break;
                    }
                    #[cfg(test)]
                    {
                        selection.lookups += 1;
                    }
                    is_open = !account.settled(&item, hash)?;
                }
                open.insert(item.id, is_open);
                is_open
            }
        };
        if !is_open {
            continue;
        }
        let key = (item.first_source_id(), hash);
        match newest.get(&key) {
            Some(other) if other.updated_at >= item.updated_at => {}
            _ => drop(newest.insert(key, item)),
        }
    }

    // Failed items come last, because a copy that still moves makes them unnecessary.
    let mut items: Vec<_> = (newest.into_iter())
        .map(|((_, hash), item)| (hash, item))
        .collect();
    items.sort_by_key(|(_, item)| (item.state == Failed, item.created_at, item.id));
    for (hash, item) in items {
        if let Some(copies) = copies {
            let here = store.live_files_with_hash(hash)?;
            let verified: Vec<_> = (here.iter())
                .filter(|twin| twin.state == Verified)
                .cloned()
                .collect();
            let mut covered = has_twin(&item, &verified, copies);
            let mut settled = covered;
            for account in &mut accounts {
                if account.has_verified_twin(&item, hash, copies)? {
                    settled = true;
                    // Covered copies are deleted, so a name alone is not enough.
                    covered |= account.same;
                }
            }
            if covered {
                selection.covered.push(item);
                continue;
            }
            // As in a retry, one copy of a failed file is enough.
            let moving = has_twin(&item, &here, copies)
                || (selection.waiting.iter()).any(|other| same_file(&item, other, copies));
            if settled || item.state == Failed && moving || private_copy_is_gone(&item, copies) {
                continue;
            }
        }
        selection.waiting.push(item);
    }
    selection
        .waiting
        .sort_by_key(|item| (item.created_at, item.id));
    let damaged = accounts.into_iter().filter(|account| !account.readable);
    (selection.unreadable).extend(damaged.map(|account| account.path));
    Ok(selection)
}

/// The app removes its own copy only after a verified backup or a cancelled one.
fn private_copy_is_gone(item: &ItemRecord, copies: &Path) -> bool {
    let Some((root, _)) = split_file_source(&item.source_id) else {
        return false;
    };
    Path::new(root).parent() == Some(copies)
        && LocalSource::from_id(&item.source_id)
            .and_then(|source| source.open())
            .is_err_and(|error| matches!(error, BackupError::Local(io::ErrorKind::NotFound)))
}

/// Adds one item from an earlier account to this queue with a fresh set of attempts.
fn queue(store: &mut Store, item: ItemRecord, now: OffsetDateTime) -> Result<bool, StoreError> {
    let new = NewItem {
        id: item.id,
        source_kind: item.source_kind.clone(),
        source_id: item.source_id.clone(),
        source_locator: item.source_locator.clone(),
        source_size: item.source_size,
        source_mtime: item.source_mtime,
        created_at: item.created_at,
    };
    let mut patch = TransitionPatch::new(now);
    patch.local_sha256 = item.local_sha256;
    // Its own remote path comes first, so an upload that already arrived is found there.
    for name in retry_names(&item) {
        name.apply(&mut patch);
        if patch.original_remote_path.is_none() {
            patch
                .original_remote_path
                .clone_from(&item.original_remote_path);
        }
        match store.insert_planned(&new, &patch, None) {
            Ok(_) => return Ok(true),
            Err(StoreError::RemotePathConflict) => {}
            Err(error) => return Err(error),
        }
    }
    Ok(false)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use opennas_core::RemotePath;
    use uuid::Uuid;

    use super::*;

    #[test]
    fn copies_of_a_request_along_a_chain_are_looked_up_once() {
        let dir = tempfile::tempdir().unwrap();
        let now = OffsetDateTime::UNIX_EPOCH;
        let id = Uuid::from_u128(1);
        let open = |name: &str| {
            let mut store = Store::open(dir.path().join(name)).unwrap();
            store.acquire_engine_lease(Uuid::new_v4()).unwrap();
            store
        };
        let mut first = open("0");
        let new = NewItem {
            id,
            source_kind: "file".into(),
            source_id: "/files\0x.txt".into(),
            source_locator: None,
            source_size: 1,
            source_mtime: now,
            created_at: now,
        };
        let mut patch = TransitionPatch::new(now);
        patch.local_sha256 = Some(ContentHash::from_bytes([1; 32]));
        patch.remote_path = Some(RemotePath::parse("Files/x.txt").unwrap());
        first.insert_planned(&new, &patch, None).unwrap();
        let item = first.get(id).unwrap().unwrap();
        for name in ["1", "2", "3"] {
            assert!(queue(&mut open(name), item.clone(), now).unwrap());
        }
        let from = || EarlierAccounts {
            from: ["0", "1", "2", "3"]
                .map(|name| dir.path().join(name))
                .into(),
            evidence: Vec::new(),
        };

        let mut new_link = open("new");
        let found = select(&new_link, from(), None).unwrap();
        assert_eq!((found.waiting.len(), found.lookups), (1, 4));
        // Once it has moved, no earlier account is asked about it again.
        assert!(queue(&mut new_link, item, now).unwrap());
        let found = select(&new_link, from(), None).unwrap();
        assert_eq!((found.waiting.len(), found.lookups), (0, 0));
    }
}
