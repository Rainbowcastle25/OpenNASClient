//! Synchronous SQLite storage for the backup queue and audit trail.
//! Call it from a blocking thread. Each store owns one connection.

#![forbid(unsafe_code)]

mod error;
mod item;
mod schema;

use std::{collections::HashMap, path::Path};

use opennas_core::{
    ContentHash, ErrorKind, RemotePath,
    state::BackupState::{self, *},
};
use rusqlite::{
    Connection, OpenFlags, OptionalExtension, Params, Transaction, TransactionBehavior,
    named_params, params,
};
use time::{Duration, OffsetDateTime};
use uuid::Uuid;

pub use error::StoreError;
pub use item::{
    ClaimExecutor, Executor, ItemRecord, NewItem, Page, RecoveryReport, SanitizedErrorMessage,
    TransitionPatch,
};
use item::{ITEM_COLUMNS, error_kind_name, is_temp_path, parse_error_kind, timestamp};

const EXTERNAL_TIMEOUT: Duration = Duration::days(7);

#[derive(Debug)]
pub struct Store {
    conn: Connection,
    new_transfer_id: fn() -> Uuid,
}

impl Store {
    pub fn open(path: impl AsRef<Path>) -> Result<Self, StoreError> {
        let flags = OpenFlags::SQLITE_OPEN_READ_WRITE
            | OpenFlags::SQLITE_OPEN_CREATE
            | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        Self::initialize(Connection::open_with_flags(path, flags)?, false)
    }

    pub fn open_in_memory() -> Result<Self, StoreError> {
        Self::initialize(Connection::open_in_memory()?, true)
    }

    fn initialize(mut conn: Connection, in_memory: bool) -> Result<Self, StoreError> {
        schema::initialize(&mut conn, in_memory)?;
        Ok(Self {
            conn,
            new_transfer_id: Uuid::new_v4,
        })
    }

    pub fn insert_discovered(&self, item: NewItem) -> Result<ItemRecord, StoreError> {
        insert_discovered(&self.conn, &item)
    }

    /// Persists a discovery and its initial plan as one unit.
    pub fn insert_planned(
        &mut self,
        item: &NewItem,
        patch: &TransitionPatch,
    ) -> Result<ItemRecord, StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        insert_discovered(&tx, item)?;
        let queued = update_item(&tx, item.id, Discovered, Queued, patch)?;
        tx.commit()?;
        Ok(queued)
    }

    pub fn get(&self, id: Uuid) -> Result<Option<ItemRecord>, StoreError> {
        let sql = format!("SELECT {ITEM_COLUMNS} FROM items WHERE id = ?1");
        Ok(self
            .conn
            .query_row(&sql, [id.to_string()], ItemRecord::from_row)
            .optional()?)
    }

    pub fn transition(
        &mut self,
        id: Uuid,
        expected_from: BackupState,
        to: BackupState,
        patch: TransitionPatch,
    ) -> Result<ItemRecord, StoreError> {
        self.transition_inner(id, expected_from, to, patch, None, false)
    }

    pub fn transition_guarded(
        &mut self,
        id: Uuid,
        expected_from: BackupState,
        to: BackupState,
        patch: TransitionPatch,
        expected_job: Option<&str>,
    ) -> Result<ItemRecord, StoreError> {
        self.transition_inner(id, expected_from, to, patch, expected_job, true)
    }

    fn transition_inner(
        &mut self,
        id: Uuid,
        expected_from: BackupState,
        to: BackupState,
        patch: TransitionPatch,
        expected_job: Option<&str>,
        pause_on_error: bool,
    ) -> Result<ItemRecord, StoreError> {
        if !expected_from.can_transition_to(to) {
            return Err(StoreError::InvalidTransition {
                from: expected_from,
                to,
            });
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let item = update_item_guarded(&tx, id, expected_from, to, &patch, expected_job)?;
        if let Some(kind) = patch
            .last_error_kind
            .filter(|kind| pause_on_error && kind.pauses_queue())
        {
            set_paused(&tx, Some(kind))?;
        }
        tx.commit()?;
        Ok(item)
    }

    /// Resolve an active or interrupted claim as an observation of a pre-existing
    /// file. Commit the legal edges together so no worker can claim the Queued item.
    /// The caller must have cleaned up any upload temp before calling this.
    pub fn accept_duplicate(
        &mut self,
        item: &ItemRecord,
        now: OffsetDateTime,
        etag: Option<String>,
    ) -> Result<ItemRecord, StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if item.state == Transferring {
            let mut patch = TransitionPatch::new(now);
            patch.last_error_kind = Some(ErrorKind::Conflict);
            patch.next_attempt_at = Some(now);
            update_item_guarded(
                &tx,
                item.id,
                Transferring,
                Interrupted,
                &patch,
                item.external_job_id.as_deref(),
            )?;
        } else if item.state != Interrupted {
            return Err(StoreError::InvalidInput(
                "a duplicate requires an active or interrupted claim",
            ));
        }
        let mut patch = TransitionPatch::new(now);
        update_item_guarded(
            &tx,
            item.id,
            Interrupted,
            Queued,
            &patch,
            item.external_job_id.as_deref(),
        )?;
        patch.etag = etag;
        let verifying = update_item(&tx, item.id, Queued, Verifying, &patch)?;
        tx.commit()?;
        Ok(verifying)
    }

    /// Claims up to `limit` ready items while the queue is running. An
    /// external job already has a destination, so its claim names that item.
    pub fn claim_next(
        &mut self,
        executor: ClaimExecutor<'_>,
        now: OffsetDateTime,
        limit: u32,
    ) -> Result<Vec<ItemRecord>, StoreError> {
        self.claim(executor, now, limit, None)
    }

    pub fn claim_engine_files(
        &mut self,
        now: OffsetDateTime,
        limit: u32,
    ) -> Result<Vec<ItemRecord>, StoreError> {
        self.claim(ClaimExecutor::Engine, now, limit, Some("file"))
    }

    fn claim(
        &mut self,
        executor: ClaimExecutor<'_>,
        now: OffsetDateTime,
        limit: u32,
        source_kind: Option<&str>,
    ) -> Result<Vec<ItemRecord>, StoreError> {
        let external_item = match executor {
            ClaimExecutor::Engine => None,
            ClaimExecutor::External { item_id, job_id } => {
                if limit > 1 || job_id.is_empty() {
                    return Err(StoreError::InvalidInput(
                        "an external claim requires one item and its OS job ID",
                    ));
                }
                Some(item_id.to_string())
            }
        };
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let queued = select_items(
            &tx,
            "WHERE state = 'queued' AND (next_attempt_at IS NULL OR next_attempt_at <= ?1)
                AND (?2 IS NULL OR id = ?2) AND (?4 IS NULL OR source_kind = ?4)
                AND EXISTS (SELECT 1 FROM queue_state WHERE id = 1 AND paused_reason IS NULL)
             ORDER BY created_at, id LIMIT ?3",
            params![timestamp(now)?, external_item, limit, source_kind],
        )?;
        let claimed = queued
            .into_iter()
            .map(|item| {
                let mut patch = TransitionPatch::new(now);
                match executor {
                    ClaimExecutor::Engine => {
                        patch.executor = Some(Executor::Engine);
                        let id = (self.new_transfer_id)();
                        patch.temp_path = Some(
                            RemotePath::parse(&format!(".opennas/tmp/{id}.part"))
                                .map_err(|_| StoreError::InvalidInput("invalid temp path"))?,
                        );
                    }
                    ClaimExecutor::External { job_id, .. } => {
                        tx.execute(
                            "INSERT INTO external_jobs (job_id, item_id) VALUES (?1, ?2)",
                            params![job_id, item.id.to_string()],
                        )?;
                        patch.executor = Some(Executor::External);
                        patch.external_job_id = Some(job_id.to_owned());
                    }
                }
                update_item(&tx, item.id, Queued, Transferring, &patch)
            })
            .collect::<Result<Vec<_>, _>>()?;
        tx.commit()?;
        Ok(claimed)
    }

    pub fn recover_after_crash(
        &mut self,
        now: OffsetDateTime,
    ) -> Result<RecoveryReport, StoreError> {
        self.recover_after_crash_with_timeout(now, EXTERNAL_TIMEOUT)
    }

    pub fn recover_after_crash_with_timeout(
        &mut self,
        now: OffsetDateTime,
        external_timeout: Duration,
    ) -> Result<RecoveryReport, StoreError> {
        if external_timeout.is_negative() {
            return Err(StoreError::InvalidInput(
                "external timeout must be nonnegative",
            ));
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let cutoff = now
            .checked_sub(external_timeout)
            .map(timestamp)
            .transpose()?;
        let items = select_items(
            &tx,
            "WHERE state = 'verifying' OR (state = 'transferring' AND (
                executor = 'engine' OR (executor = 'external' AND claimed_at < ?1)
             )) ORDER BY created_at, id",
            [cutoff],
        )?;
        let mut report = RecoveryReport::default();
        let mut interrupted = TransitionPatch::new(now);
        interrupted.last_error_kind = Some(ErrorKind::CrashRecovery);
        interrupted.next_attempt_at = Some(now);
        let reset = TransitionPatch::new(now);
        for item in items {
            if item.state == Verifying {
                update_item(&tx, item.id, Verifying, Uploaded, &reset)?;
                report.verification_reset += 1;
            } else {
                update_item(&tx, item.id, Transferring, Interrupted, &interrupted)?;
                match item.executor {
                    Some(Executor::Engine) => {
                        report
                            .temp_paths
                            .push(item.temp_path.ok_or(StoreError::Corrupt)?);
                    }
                    Some(Executor::External) => report.external_interrupted += 1,
                    None => return Err(StoreError::Corrupt),
                }
            }
        }
        tx.commit()?;
        tracing::debug!(
            engine_interrupted = report.temp_paths.len(),
            external_interrupted = report.external_interrupted,
            verification_reset = report.verification_reset,
            "recovered backup queue"
        );
        Ok(report)
    }

    pub fn counts_by_state(&self) -> Result<HashMap<BackupState, u64>, StoreError> {
        let mut counts: HashMap<_, _> = BackupState::ALL
            .into_iter()
            .map(|state| (state, 0))
            .collect();
        let mut stmt = self
            .conn
            .prepare("SELECT state, count(*) FROM items GROUP BY state")?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            let name: String = row.get(0)?;
            let state = BackupState::from_db_str(&name).map_err(|_| StoreError::Corrupt)?;
            counts.insert(
                state,
                row.get::<_, i64>(1)?
                    .try_into()
                    .map_err(|_| StoreError::Corrupt)?,
            );
        }
        Ok(counts)
    }

    pub fn list_by_state(
        &self,
        state: BackupState,
        page: Page,
    ) -> Result<Vec<ItemRecord>, StoreError> {
        select_items(
            &self.conn,
            "WHERE state = ?1 ORDER BY created_at, id LIMIT ?2 OFFSET ?3",
            params![state.as_str(), page.limit, page.offset],
        )
    }

    pub fn ready_items(
        &self,
        state: BackupState,
        now: OffsetDateTime,
        limit: u32,
    ) -> Result<Vec<ItemRecord>, StoreError> {
        select_items(
            &self.conn,
            "WHERE state = ?1 AND (next_attempt_at IS NULL OR next_attempt_at <= ?2)
             ORDER BY created_at, id LIMIT ?3",
            params![state.as_str(), timestamp(now)?, limit],
        )
    }

    pub fn ready_engine_interruptions(
        &self,
        now: OffsetDateTime,
        limit: u32,
    ) -> Result<Vec<ItemRecord>, StoreError> {
        select_items(
            &self.conn,
            "WHERE state = 'interrupted' AND source_kind = 'file' AND executor IS 'engine'
             AND next_attempt_at <= ?1 ORDER BY created_at, id LIMIT ?2",
            params![timestamp(now)?, limit],
        )
    }

    pub fn temp_is_live(&self, path: &RemotePath) -> Result<bool, StoreError> {
        Ok(self.conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM items WHERE temp_path = ?1 AND state IN ('transferring', 'interrupted', 'uploaded', 'verifying'))",
            [path.to_string()], |row| row.get(0))?)
    }

    pub fn verified_hash_at(&self, path: &RemotePath) -> Result<Option<ContentHash>, StoreError> {
        let sql = format!(
            "SELECT {ITEM_COLUMNS} FROM items WHERE remote_path = ?1 AND state = 'verified'"
        );
        let item = self
            .conn
            .query_row(&sql, [path.to_string()], ItemRecord::from_row)
            .optional()?;
        Ok(item.and_then(|item| item.verified_sha256))
    }

    pub fn find_by_source(
        &self,
        source_kind: &str,
        source_id: &str,
        hash: ContentHash,
    ) -> Result<Option<ItemRecord>, StoreError> {
        let sql = format!(
            "SELECT {ITEM_COLUMNS} FROM items WHERE source_kind = ?1 AND source_id = ?2 AND local_sha256 = ?3"
        );
        Ok(self
            .conn
            .query_row(
                &sql,
                params![source_kind, source_id, hash.to_string()],
                ItemRecord::from_row,
            )
            .optional()?)
    }

    pub fn pending_external(&self) -> Result<Vec<ItemRecord>, StoreError> {
        select_items(
            &self.conn,
            "WHERE state = 'transferring' AND executor = 'external' ORDER BY created_at, id",
            [],
        )
    }

    pub fn pending_external_job(&self, job_id: &str) -> Result<Option<ItemRecord>, StoreError> {
        let sql = format!(
            "SELECT {ITEM_COLUMNS} FROM items WHERE id =
            (SELECT item_id FROM external_jobs WHERE job_id = ?1)
            AND state = 'transferring' AND executor = 'external' AND external_job_id = ?1"
        );
        Ok(self
            .conn
            .query_row(&sql, [job_id], ItemRecord::from_row)
            .optional()?)
    }

    pub fn paused_reason(&self) -> Result<Option<ErrorKind>, StoreError> {
        let reason: Option<String> = self.conn.query_row(
            "SELECT paused_reason FROM queue_state WHERE id = 1",
            [],
            |row| row.get(0),
        )?;
        reason
            .as_deref()
            .map(|name| {
                parse_error_kind(name)
                    .filter(|kind| kind.pauses_queue())
                    .ok_or(StoreError::Corrupt)
            })
            .transpose()
    }

    pub fn set_paused_reason(&self, reason: Option<ErrorKind>) -> Result<(), StoreError> {
        set_paused(&self.conn, reason)
    }
}

fn insert_discovered(conn: &Connection, item: &NewItem) -> Result<ItemRecord, StoreError> {
    if item.source_kind.is_empty() || item.source_id.is_empty() {
        return Err(StoreError::InvalidInput(
            "source kind and source ID are required",
        ));
    }
    let size = i64::try_from(item.source_size)
        .map_err(|_| StoreError::InvalidInput("source size exceeds SQLite's integer range"))?;
    let created = timestamp(item.created_at)?;
    let sql = format!(
        "INSERT INTO items (id, source_kind, source_id, source_size, source_mtime, state, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, 'discovered', ?6, ?6) RETURNING {ITEM_COLUMNS}"
    );
    Ok(conn.query_row(
        &sql,
        params![
            item.id.to_string(),
            item.source_kind,
            item.source_id,
            size,
            timestamp(item.source_mtime)?,
            created
        ],
        ItemRecord::from_row,
    )?)
}

fn set_paused(conn: &Connection, reason: Option<ErrorKind>) -> Result<(), StoreError> {
    if reason.is_some_and(|kind| !kind.pauses_queue()) {
        return Err(StoreError::InvalidInput(
            "error kind cannot pause the queue",
        ));
    }
    let changed = conn.execute(
        "UPDATE queue_state SET paused_reason = ?1 WHERE id = 1",
        [reason.map(error_kind_name).transpose()?],
    )?;
    if changed != 1 {
        return Err(StoreError::Corrupt);
    }
    Ok(())
}

fn select_items(
    conn: &Connection,
    query_tail: &str,
    params: impl Params,
) -> Result<Vec<ItemRecord>, StoreError> {
    let sql = format!("SELECT {ITEM_COLUMNS} FROM items {query_tail}");
    let mut stmt = conn.prepare_cached(&sql)?;
    let items = stmt.query_map(params, ItemRecord::from_row)?;
    Ok(items.collect::<rusqlite::Result<Vec<_>>>()?)
}

// All callers use one IMMEDIATE transaction for the update and event.
// Internal callers select the source state under the same writer lock.
fn update_item(
    conn: &Transaction<'_>,
    id: Uuid,
    from: BackupState,
    to: BackupState,
    patch: &TransitionPatch,
) -> Result<ItemRecord, StoreError> {
    update_item_guarded(conn, id, from, to, patch, None)
}

fn update_item_guarded(
    conn: &Transaction<'_>,
    id: Uuid,
    from: BackupState,
    to: BackupState,
    patch: &TransitionPatch,
    expected_job: Option<&str>,
) -> Result<ItemRecord, StoreError> {
    if patch
        .temp_path
        .as_ref()
        .is_some_and(|path| !is_temp_path(path))
    {
        return Err(StoreError::InvalidInput(
            "temp path must be .opennas/tmp/<uuid>.part",
        ));
    }
    if to == Transferring
        && (patch.executor == Some(Executor::Engine) && patch.external_job_id.is_some()
            || patch.executor == Some(Executor::External) && patch.temp_path.is_some())
    {
        return Err(StoreError::InvalidInput(
            "transfer facts belong to a different executor",
        ));
    }

    // A discovered remote candidate timestamps the observation; it never
    // confers ownership. This also supplies the timestamp if verification is
    // later reset to Uploaded after a crash.
    let at = timestamp(patch.at)?;
    let hash = patch.local_sha256.filter(|_| to == Queued);
    let error_kind = patch.last_error_kind.map(error_kind_name).transpose()?;
    let sql = format!(
        "{} RETURNING {ITEM_COLUMNS}",
        include_str!("transition.sql")
    );
    let mut stmt = conn.prepare_cached(&sql)?;
    let item = stmt.query_row(
        named_params! {
            ":id": id.to_string(),
            ":from": from.as_str(),
            ":to": to.as_str(),
            ":at": at,
            ":local_sha256": hash.map(|hash| hash.to_string()),
            ":remote_path": patch.remote_path.as_ref().map(ToString::to_string),
            ":original_remote_path": patch.original_remote_path.as_ref().map(ToString::to_string),
            ":conflict_index": patch.conflict_index,
            ":expected_job": expected_job,
            ":executor": patch.executor.map(Executor::as_str),
            ":temp_path": patch.temp_path.as_ref().map(ToString::to_string),
            ":external_job_id": patch.external_job_id,
            ":etag": patch.etag,
            ":last_error_kind": error_kind,
            ":last_error_message": patch.last_error_message.as_ref().map(SanitizedErrorMessage::as_str),
            ":next_attempt_at": patch.next_attempt_at.map(timestamp).transpose()?,
            ":verified_sha256": patch.verified_sha256.filter(|_| to == Verified).map(|hash| hash.to_string()),
        },
        ItemRecord::from_row,
    ).optional()?;
    let Some(item) = item else {
        let actual: Option<String> = conn
            .query_row(
                "SELECT state FROM items WHERE id = ?1",
                [id.to_string()],
                |row| row.get(0),
            )
            .optional()?;
        let actual = actual
            .as_deref()
            .map(BackupState::from_db_str)
            .transpose()
            .map_err(|_| StoreError::Corrupt)?;
        return Err(StoreError::Conflict { actual });
    };
    if hash.is_some() && hash != item.local_sha256 {
        return Err(StoreError::InvalidInput(
            "an existing item cannot change its local content hash",
        ));
    }

    conn.execute(
        "INSERT INTO item_events (item_id, from_state, to_state, at, error_kind)
         VALUES (?1, ?2, ?3, ?4, ?5)",
        params![id.to_string(), from.as_str(), to.as_str(), at, error_kind],
    )?;
    Ok(item)
}

#[cfg(test)]
mod tests;
