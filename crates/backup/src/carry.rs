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
    BackupError, Engine,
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

/// What [`Engine::carry_over`] did.
#[derive(Debug, Default)]
pub struct CarriedOver {
    /// Files that are now queued here.
    pub queued: usize,
    /// Waiting private copies of a file that another copy has since backed up.
    /// The app can remove them.
    pub covered: Vec<ItemRecord>,
}

impl<T: Transport, C: Clock, J: JitterRng> Engine<T, C, J> {
    /// How many files [`Self::carry_over`] would queue.
    pub async fn count_carry_over(
        &self,
        earlier: Vec<PathBuf>,
        copies: Option<&Path>,
    ) -> Result<usize, BackupError> {
        self.ensure_lease().await?;
        let copies = copies.map(Path::to_owned);
        self.db(move |store| Ok(select(store, &earlier, copies.as_deref())?.waiting.len()))
            .await
    }

    /// Queues the files that earlier accounts still had waiting. The caller must
    /// have established that `earlier` lists only databases of accounts on this
    /// same companion. One that can't be read is skipped. `copies` is where the
    /// app keeps its private copies, as in [`Self::retry_failed`].
    pub async fn carry_over(
        &self,
        earlier: Vec<PathBuf>,
        copies: Option<&Path>,
    ) -> Result<CarriedOver, BackupError> {
        self.ensure_lease().await?;
        let copies = copies.map(Path::to_owned);
        let now = self.clock.now();
        self.db(move |store| {
            let Selection { waiting, covered } = select(store, &earlier, copies.as_deref())?;
            let mut queued = 0;
            for item in waiting {
                // Each item moves in its own transaction, under its own ID.
                queued += usize::from(queue(store, item, now)?);
            }
            Ok(CarriedOver { queued, covered })
        })
        .await
    }
}

#[derive(Default)]
struct Selection {
    waiting: Vec<ItemRecord>,
    covered: Vec<ItemRecord>,
}

/// Finds the files that are waiting in an earlier account and nowhere settled.
fn select(
    store: &Store,
    earlier: &[PathBuf],
    copies: Option<&Path>,
) -> Result<Selection, StoreError> {
    let mut accounts = Vec::new();
    let mut newest: HashMap<(String, Option<ContentHash>), ItemRecord> = HashMap::new();
    for path in earlier {
        let opened = Store::open(path).and_then(|old| Ok((old.waiting_files()?, old)));
        let Ok((items, old)) = opened else {
            tracing::warn!("Skipped an earlier account whose backup database can't be read");
            continue;
        };
        for item in items {
            // A chain of links can leave the same item behind more than once.
            let key = (item.source_id.clone(), item.local_sha256);
            match newest.get(&key) {
                Some(other) if other.updated_at >= item.updated_at => {}
                _ => drop(newest.insert(key, item)),
            }
        }
        accounts.push(old);
    }

    // Failed items come last, because a copy that still moves makes them unnecessary.
    let mut items: Vec<_> = newest.into_values().collect();
    items.sort_by_key(|item| (item.state == Failed, item.created_at, item.id));
    let mut selection = Selection::default();
    'items: for item in items {
        let Some(hash) = item.local_sha256 else {
            continue;
        };
        if item.is_replaced_version()
            || store
                .find_by_source(&item.source_kind, &item.source_id, hash)?
                .is_some()
        {
            continue;
        }
        for old in &accounts {
            // It moved to that account and was backed up or cancelled there.
            if old
                .find_by_source(&item.source_kind, &item.source_id, hash)?
                .is_some_and(|other| matches!(other.state, Verified | Cancelled))
            {
                continue 'items;
            }
        }
        if let Some(copies) = copies {
            let mut verified = store.live_files_with_hash(hash)?;
            // As in a retry, one copy of a failed file is enough.
            let moving = has_twin(&item, &verified, copies)
                || (selection.waiting.iter()).any(|other| same_file(&item, other, copies));
            for old in &accounts {
                verified.extend(old.live_files_with_hash(hash)?);
            }
            verified.retain(|twin| twin.state == Verified && twin.source_id != item.source_id);
            if has_twin(&item, &verified, copies) {
                selection.covered.push(item);
                continue;
            }
            if item.state == Failed && moving || private_copy_is_gone(&item, copies) {
                continue;
            }
        }
        selection.waiting.push(item);
    }
    selection
        .waiting
        .sort_by_key(|item| (item.created_at, item.id));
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
