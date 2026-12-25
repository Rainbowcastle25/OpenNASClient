//! Synchronous SQLite storage for the backup queue and audit trail.
//! Call it from a blocking thread. Each store owns one connection.

#![forbid(unsafe_code)]

mod companion;
mod error;
mod item;
mod lease;
mod schema;

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
};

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

pub use companion::Companion;
pub use error::StoreError;
pub use item::{
    ClaimExecutor, Executor, ExternalOutcome, ItemRecord, NewItem, Page, RecoveryReport,
    SanitizedErrorMessage, TempCleanup, TransitionPatch, split_file_source,
};
use item::{ITEM_COLUMNS, error_kind_name, is_temp_path, parse_error_kind, timestamp};
use lease::{Lease, check_lease};

const EXTERNAL_TIMEOUT: Duration = Duration::days(7);

#[derive(Debug)]
pub struct Store {
    conn: Connection,
    device_id: Uuid,
    database_path: Option<PathBuf>,
    lease: Option<Lease>,
    new_transfer_id: fn() -> Uuid,
}

impl Store {
    pub fn open(path: impl AsRef<Path>) -> Result<Self, StoreError> {
        let flags = OpenFlags::SQLITE_OPEN_READ_WRITE
            | OpenFlags::SQLITE_OPEN_CREATE
            | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let path = path.as_ref();
        let conn = Connection::open_with_flags(path, flags)?;
        let path = path
            .canonicalize()
            .map_err(|error| StoreError::LeaseFile(error.kind()))?;
        Self::initialize(conn, Some(path))
    }

    pub fn open_in_memory() -> Result<Self, StoreError> {
        Self::initialize(Connection::open_in_memory()?, None)
    }

    fn initialize(
        mut conn: Connection,
        database_path: Option<PathBuf>,
    ) -> Result<Self, StoreError> {
        schema::initialize(&mut conn, database_path.is_none())?;
        let device_id: String = conn.query_row(
            "SELECT device_id FROM store_identity WHERE id = 1",
            [],
            |row| row.get(0),
        )?;
        let device_id = device_id.parse().map_err(|_| StoreError::Corrupt)?;
        Ok(Self {
            conn,
            device_id,
            database_path,
            lease: None,
            new_transfer_id: Uuid::new_v4,
        })
    }

    pub fn device_id(&self) -> Uuid {
        self.device_id
    }

    pub fn insert_discovered(&self, item: NewItem) -> Result<ItemRecord, StoreError> {
        insert_discovered(&self.conn, &item)
    }

    /// Persists a discovery and its initial plan as one unit.
    pub fn insert_planned(
        &mut self,
        item: &NewItem,
        patch: &TransitionPatch,
        rescan: Option<&ItemRecord>,
    ) -> Result<ItemRecord, StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        check_lease(&tx, Some(self.lease.as_ref().ok_or(StoreError::LeaseLost)?))?;
        insert_discovered(&tx, item)?;
        let queued = update_item(&tx, item.id, Discovered, Queued, patch)?;
        if let Some(obligation) = rescan {
            clear_rescan(&tx, obligation, patch.at)?;
        }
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

    #[cfg(test)]
    fn transition(
        &mut self,
        id: Uuid,
        expected_from: BackupState,
        to: BackupState,
        patch: TransitionPatch,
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
        let record = update_item(&tx, id, expected_from, to, &patch)?;
        tx.commit()?;
        Ok(record)
    }

    pub fn transition_guarded(
        &mut self,
        item: &ItemRecord,
        to: BackupState,
        patch: TransitionPatch,
    ) -> Result<ItemRecord, StoreError> {
        if !item.state.can_transition_to(to) {
            return Err(StoreError::InvalidTransition {
                from: item.state,
                to,
            });
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        check_lease(&tx, Some(self.lease.as_ref().ok_or(StoreError::LeaseLost)?))?;
        let record = update_item_guarded(&tx, item.id, item.state, to, &patch, Some(item))?;
        if let Some(kind) = patch.last_error_kind.filter(|kind| kind.pauses_queue()) {
            set_paused(&tx, Some(kind))?;
        }
        tx.commit()?;
        Ok(record)
    }

    /// Resolve an active or interrupted claim as an observation of a pre-existing
    /// file. Commit the legal edges together so no worker can claim the Queued item.
    pub fn accept_duplicate(
        &mut self,
        item: &ItemRecord,
        now: OffsetDateTime,
        etag: Option<String>,
    ) -> Result<ItemRecord, StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        check_lease(&tx, Some(self.lease.as_ref().ok_or(StoreError::LeaseLost)?))?;
        let verifying = accept_duplicate(&tx, item, now, etag)?;
        tx.commit()?;
        Ok(verifying)
    }

    /// Fence the OS handoff with one conditional SQLite write. Only the first
    /// caller can submit this job and a pause or expired claim refuses it.
    pub fn mark_submitted(
        &self,
        job_id: &str,
        generation: i64,
        now: OffsetDateTime,
    ) -> Result<bool, StoreError> {
        let cutoff = timestamp(now - EXTERNAL_TIMEOUT)?;
        Ok(self.conn.execute(
            "UPDATE items SET external_submitted = 1, claimed_at = ?4, updated_at = ?4
             WHERE id = (SELECT item_id FROM external_jobs WHERE job_id = ?1)
               AND external_job_id = ?1 AND claim_generation = ?2 AND state = 'transferring'
               AND executor = 'external' AND external_submitted = 0 AND claimed_at >= ?3
               AND EXISTS (SELECT 1 FROM queue_state WHERE id = 1 AND paused_reason IS NULL)",
            params![job_id, generation, cutoff, timestamp(now)?],
        )? == 1)
    }

    pub fn release_unsubmitted(
        &mut self,
        job_id: &str,
        generation: i64,
        now: OffsetDateTime,
    ) -> Result<bool, StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        check_lease(&tx, Some(self.lease.as_ref().ok_or(StoreError::LeaseLost)?))?;
        let item = external_job(&tx, job_id, false)?;
        let Some(item) = item.filter(|item| item.claim_generation == generation) else {
            return Ok(false);
        };
        release_external_plan(&tx, &item, now)?;
        tx.commit()?;
        Ok(true)
    }

    /// The extension may only resolve a matching, still-active OS claim.
    pub fn report_external_outcome(
        &mut self,
        item: &ItemRecord,
        outcome: ExternalOutcome,
    ) -> Result<(), StoreError> {
        let job = item
            .external_job_id
            .as_deref()
            .ok_or(StoreError::InvalidInput("missing external job ID"))?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let active: bool = tx.query_row(
            "SELECT EXISTS (SELECT 1 FROM items JOIN external_jobs ON external_jobs.item_id = items.id
             WHERE items.id = ?1 AND items.state = 'transferring' AND executor = 'external'
             AND external_submitted = 1 AND claim_generation = ?2 AND external_jobs.job_id = ?3 AND external_job_id = ?3)",
            params![item.id.to_string(), item.claim_generation, job],
            |row| row.get(0),
        )?;
        if !active || item.state != Transferring {
            return Err(state_conflict(&tx, item.id)?);
        }
        match outcome {
            ExternalOutcome::Uploaded(patch) => {
                update_item_guarded(&tx, item.id, Transferring, Uploaded, &patch, Some(item))?;
            }
            ExternalOutcome::Duplicate { at, etag } => {
                accept_duplicate(&tx, item, at, etag)?;
            }
            ExternalOutcome::Error {
                patch,
                conflict_paths,
            } => {
                resolve_external_error(&tx, item, &patch, conflict_paths)?;
            }
        }
        tx.commit()?;
        Ok(())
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
        let lease = self.lease.as_ref();
        if (external_item.is_some() || source_kind.is_some()) && lease.is_none() {
            return Err(StoreError::LeaseLost);
        }
        check_lease(&tx, lease)?;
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
                            RemotePath::parse(&format!(
                                ".opennas/tmp/{}/{id}.part",
                                self.device_id
                            ))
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
        let lease = self.lease.as_ref().ok_or(StoreError::LeaseLost)?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        check_lease(&tx, Some(lease))?;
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
                if item.executor == Some(Executor::External) && !item.external_submitted {
                    release_external_plan(&tx, &item, now)?;
                } else {
                    update_item(&tx, item.id, Transferring, Interrupted, &interrupted)?;
                }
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

    pub fn expire_external(&mut self, now: OffsetDateTime) -> Result<usize, StoreError> {
        let cutoff = timestamp(now - EXTERNAL_TIMEOUT)?;
        self.expire_external_where(now, |item| {
            item.claimed_at
                .map(timestamp)
                .transpose()
                .map(|claimed_at| claimed_at.is_some_and(|at| at < cutoff))
        })
    }

    pub fn reconcile_external(
        &mut self,
        now: OffsetDateTime,
        candidates: &[(String, i64)],
        active_job_ids: &[String],
    ) -> Result<usize, StoreError> {
        let active: std::collections::HashSet<_> =
            active_job_ids.iter().map(String::as_str).collect();
        let missing: std::collections::HashSet<_> = candidates
            .iter()
            .filter(|(job, _)| !active.contains(job.as_str()))
            .map(|(job, generation)| (job.as_str(), *generation))
            .collect();
        self.expire_external_where(now, |item| {
            Ok(item.external_submitted
                && item
                    .external_job_id
                    .as_deref()
                    .is_some_and(|job| missing.contains(&(job, item.claim_generation))))
        })
    }

    pub fn external_candidates(&self) -> Result<Vec<(String, i64)>, StoreError> {
        let mut stmt = self.conn.prepare(
            "SELECT external_job_id, claim_generation FROM items
             WHERE state = 'transferring' AND executor = 'external' AND external_submitted = 1
             ORDER BY created_at, id",
        )?;
        Ok(stmt
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<Result<_, _>>()?)
    }

    fn expire_external_where(
        &mut self,
        now: OffsetDateTime,
        should_expire: impl Fn(&ItemRecord) -> Result<bool, StoreError>,
    ) -> Result<usize, StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        check_lease(&tx, Some(self.lease.as_ref().ok_or(StoreError::LeaseLost)?))?;
        let pending = select_items(
            &tx,
            "WHERE state = 'transferring' AND executor = 'external'",
            [],
        )?;
        let mut patch = TransitionPatch::new(now);
        patch.last_error_kind = Some(ErrorKind::CrashRecovery);
        patch.next_attempt_at = Some(now);
        let mut expired = 0;
        for item in pending {
            if should_expire(&item)? {
                if item.external_submitted {
                    update_item_guarded(
                        &tx,
                        item.id,
                        Transferring,
                        Interrupted,
                        &patch,
                        Some(&item),
                    )?;
                } else {
                    release_external_plan(&tx, &item, now)?;
                }
                expired += 1;
            }
        }
        tx.commit()?;
        Ok(expired)
    }

    pub fn record_temp_etag(
        &mut self,
        item: &ItemRecord,
        now: OffsetDateTime,
        etag: &str,
    ) -> Result<(), StoreError> {
        self.edit_snapshot(item, now, "temp_etag = ?6", etag)?;
        Ok(())
    }

    pub fn mark_final_write(
        &mut self,
        item: &ItemRecord,
        now: OffsetDateTime,
    ) -> Result<(), StoreError> {
        self.edit_snapshot(item, now, "final_write_pending = ?6", true)?;
        Ok(())
    }

    pub fn persist_quarantine_intent(
        &mut self,
        item: &ItemRecord,
        now: OffsetDateTime,
        path: &RemotePath,
    ) -> Result<ItemRecord, StoreError> {
        self.edit_snapshot(
            item,
            now,
            "quarantine_intent_path = coalesce(quarantine_intent_path, ?6),
             attempt = attempt + (quarantine_intent_path IS NULL)",
            path.to_string(),
        )
    }

    pub fn retain_quarantine(
        &mut self,
        item: &ItemRecord,
        now: OffsetDateTime,
        path: &RemotePath,
    ) -> Result<ItemRecord, StoreError> {
        if item.state != Verifying
            || item.quarantine_intent_path.as_ref() != Some(path)
            || item.local_sha256.is_none()
        {
            return Err(StoreError::InvalidInput("invalid quarantine completion"));
        }
        self.edit_snapshot(
            item,
            now,
            "quarantine_path = ?6, quarantine_sha256 = local_sha256",
            path.to_string(),
        )
    }

    pub fn defer_interruption(
        &mut self,
        item: &ItemRecord,
        now: OffsetDateTime,
        next: OffsetDateTime,
    ) -> Result<(), StoreError> {
        self.edit_snapshot(item, now, "next_attempt_at = ?6", timestamp(next)?)?;
        Ok(())
    }

    pub fn record_temp_cleanup(
        &mut self,
        item: &ItemRecord,
        now: OffsetDateTime,
        retry_at: Option<OffsetDateTime>,
    ) -> Result<(), StoreError> {
        self.edit_snapshot(item, now,
            "temp_path = CASE WHEN ?6 IS NULL THEN NULL ELSE temp_path END,
             temp_etag = CASE WHEN ?6 IS NULL THEN NULL ELSE temp_etag END,
             cleanup_failures = CASE WHEN ?6 IS NULL THEN 0 ELSE min(cleanup_failures + 1, 4294967295) END,
             next_attempt_at = coalesce(?6, next_attempt_at)",
            retry_at.map(timestamp).transpose()?)?;
        Ok(())
    }

    pub fn due_temp_cleanups(&self, now: OffsetDateTime) -> Result<Vec<TempCleanup>, StoreError> {
        self.ensure_engine_lease()?;
        let mut stmt = self.conn.prepare(
            "SELECT path, etag, failures FROM temp_cleanup WHERE due_at <= ?1 ORDER BY due_at, path",
        )?;
        Ok(stmt
            .query_map([timestamp(now)?], TempCleanup::from_row)?
            .collect::<Result<_, _>>()?)
    }

    pub fn settle_temp_cleanup(
        &mut self,
        path: &RemotePath,
        retry_at: Option<OffsetDateTime>,
    ) -> Result<(), StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        check_lease(&tx, Some(self.lease.as_ref().ok_or(StoreError::LeaseLost)?))?;
        if let Some(retry_at) = retry_at {
            tx.execute(
                "UPDATE temp_cleanup SET due_at = ?2, failures = min(failures + 1, 4294967295) WHERE path = ?1",
                params![path.to_string(), timestamp(retry_at)?],
            )?;
        } else {
            tx.execute(
                "DELETE FROM temp_cleanup WHERE path = ?1",
                [path.to_string()],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn interrupted_temp(&self, path: &RemotePath) -> Result<Option<ItemRecord>, StoreError> {
        Ok(select_items(
            &self.conn,
            "WHERE state = 'interrupted' AND temp_path = ?1",
            [path.to_string()],
        )?
        .into_iter()
        .next())
    }

    pub fn ready_temp_cleanup(&self, now: OffsetDateTime) -> Result<Vec<ItemRecord>, StoreError> {
        select_items(
            &self.conn,
            "WHERE temp_path IS NOT NULL AND next_attempt_at <= ?1 AND (
                state IN ('failed', 'cancelled') OR (
                    state = 'interrupted' AND EXISTS (
                        SELECT 1 FROM queue_state WHERE id = 1 AND paused_reason IS NOT NULL
                    )
                )
            ) ORDER BY next_attempt_at, id",
            [timestamp(now)?],
        )
    }

    pub fn resume_queue(&mut self, now: OffsetDateTime) -> Result<(), StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        check_lease(&tx, Some(self.lease.as_ref().ok_or(StoreError::LeaseLost)?))?;
        // The user has addressed the pause. Retry the blocked cleanup with
        // the current credentials/space instead of waiting out the old delay.
        tx.execute(
            "UPDATE items SET next_attempt_at = min(next_attempt_at, ?1)
             WHERE state = 'interrupted' AND cleanup_failures > 0
               AND last_error_kind IN ('auth_required', 'storage_full')
               AND EXISTS (SELECT 1 FROM queue_state WHERE id = 1 AND paused_reason IS NOT NULL)",
            [timestamp(now)?],
        )?;
        set_paused(&tx, None)?;
        tx.commit()?;
        Ok(())
    }

    pub fn pending_rescans(&self, now: OffsetDateTime) -> Result<Vec<ItemRecord>, StoreError> {
        select_items(
            &self.conn,
            "WHERE state = 'failed' AND needs_rescan = 1 AND rescan_due_at <= ?1
             AND temp_path IS NULL ORDER BY rescan_due_at, created_at, id",
            [timestamp(now)?],
        )
    }

    pub fn defer_rescan(
        &mut self,
        item: &ItemRecord,
        now: OffsetDateTime,
        due: OffsetDateTime,
    ) -> Result<(), StoreError> {
        self.edit_snapshot(
            item,
            now,
            "rescan_due_at = ?6, rescan_failures = min(rescan_failures + 1, 4294967295)",
            timestamp(due)?,
        )?;
        Ok(())
    }

    /// Resolve an obligation against an existing version. A failed version
    /// becomes eligible for work in the same transaction that settles the rescan.
    pub fn settle_rescan(
        &mut self,
        obligation: &ItemRecord,
        current: &ItemRecord,
        patch: &TransitionPatch,
    ) -> Result<bool, StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        check_lease(&tx, Some(self.lease.as_ref().ok_or(StoreError::LeaseLost)?))?;
        let sql = format!("SELECT {ITEM_COLUMNS} FROM items WHERE id = ?1");
        let current = tx.query_row(&sql, [current.id.to_string()], ItemRecord::from_row)?;
        match current.state {
            Failed if patch.remote_path.is_some() && current.temp_path.is_none() => {
                update_item_guarded(&tx, current.id, Failed, Queued, patch, Some(&current))?;
            }
            Queued | Transferring | Uploaded | Verifying => {
                tx.execute(
                    "UPDATE items SET rescan_failures = max(rescan_failures, ?2) WHERE id = ?1",
                    params![current.id.to_string(), obligation.rescan_failures],
                )?;
            }
            Verified => {}
            Discovered | Interrupted | Failed | Cancelled => return Ok(false),
        }
        if current.id != obligation.id {
            clear_rescan(&tx, obligation, patch.at)?;
        }
        tx.commit()?;
        Ok(true)
    }

    fn edit_snapshot(
        &mut self,
        item: &ItemRecord,
        now: OffsetDateTime,
        set: &str,
        value: impl rusqlite::ToSql,
    ) -> Result<ItemRecord, StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        check_lease(&tx, Some(self.lease.as_ref().ok_or(StoreError::LeaseLost)?))?;
        let sql = format!(
            "UPDATE items SET {set}, updated_at = ?5 WHERE id = ?1 AND state = ?2
            AND claim_generation = ?3 AND external_job_id IS ?4 RETURNING {ITEM_COLUMNS}"
        );
        let result = tx
            .query_row(
                &sql,
                params![
                    item.id.to_string(),
                    item.state.as_str(),
                    item.claim_generation,
                    item.external_job_id,
                    timestamp(now)?,
                    value
                ],
                ItemRecord::from_row,
            )
            .optional()?;
        let result = match result {
            Some(record) => record,
            None => return Err(state_conflict(&tx, item.id)?),
        };
        tx.commit()?;
        Ok(result)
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

    /// Items an error stopped that a later run tries again by itself.
    pub fn count_stopped(&self) -> Result<u64, StoreError> {
        let count: i64 = self.conn.query_row(
            "SELECT count(*) FROM items WHERE state = 'interrupted'
                OR (state IN ('uploaded', 'verifying') AND last_error_kind IS NOT NULL)",
            [],
            |row| row.get(0),
        )?;
        count.try_into().map_err(|_| StoreError::Corrupt)
    }

    /// Every failed item, oldest first.
    pub fn failed_items(&self) -> Result<Vec<ItemRecord>, StoreError> {
        select_items(
            &self.conn,
            "WHERE state = 'failed' ORDER BY created_at, id",
            [],
        )
    }

    /// Local files with the same content as a failed one that are queued, in
    /// progress or verified.
    pub fn live_twins_of_failed(&self) -> Result<Vec<ItemRecord>, StoreError> {
        select_items(
            &self.conn,
            "WHERE source_kind = 'file' AND state NOT IN ('failed', 'cancelled')
             AND local_sha256 IN (SELECT local_sha256 FROM items WHERE state = 'failed')",
            [],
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
            "SELECT EXISTS (
                SELECT 1 FROM items WHERE temp_path = ?1 AND state IN ('transferring', 'interrupted', 'uploaded', 'verifying', 'failed', 'cancelled')
                UNION ALL SELECT 1 FROM temp_cleanup WHERE path = ?1
            )",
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

    /// The newest record of a source version, counting the times it was added again.
    pub fn find_latest_by_source(
        &self,
        source_kind: &str,
        source_id: &str,
        hash: ContentHash,
    ) -> Result<Option<ItemRecord>, StoreError> {
        let found = self.find_repeats(source_kind, source_id, hash)?;
        Ok(found.into_iter().max_by_key(ItemRecord::repeats))
    }

    /// Every record of a source version. There is one for each time the user added it
    /// after its backup went missing. `source_id` has no repeat number.
    pub fn find_repeats(
        &self,
        source_kind: &str,
        source_id: &str,
        hash: ContentHash,
    ) -> Result<Vec<ItemRecord>, StoreError> {
        select_items(
            &self.conn,
            "WHERE source_kind = ?1 AND local_sha256 = ?4
             AND (source_id = ?2 OR (source_id > ?3 AND source_id < ?5))",
            params![
                source_kind,
                source_id,
                format!("{source_id}\0"),
                hash.to_string(),
                format!("{source_id}\u{1}"),
            ],
        )
    }

    /// Local files with this content that are queued, in progress or verified.
    pub fn live_files_with_hash(&self, hash: ContentHash) -> Result<Vec<ItemRecord>, StoreError> {
        select_items(
            &self.conn,
            "WHERE source_kind = 'file' AND local_sha256 = ?1
             AND state NOT IN ('failed', 'cancelled')",
            [hash.to_string()],
        )
    }

    /// Local files without a verified backup that the user hasn't cancelled.
    pub fn waiting_files(&self) -> Result<Vec<ItemRecord>, StoreError> {
        select_items(
            &self.conn,
            "WHERE source_kind = 'file' AND state NOT IN ('verified', 'cancelled')
             AND local_sha256 IS NOT NULL AND remote_path IS NOT NULL
             ORDER BY created_at, id",
            [],
        )
    }

    pub fn pending_external(&self) -> Result<Vec<ItemRecord>, StoreError> {
        select_items(
            &self.conn,
            "WHERE state = 'transferring' AND executor = 'external' ORDER BY created_at, id",
            [],
        )
    }

    pub fn pending_external_job(&self, job_id: &str) -> Result<Option<ItemRecord>, StoreError> {
        external_job(&self.conn, job_id, true)
    }

    pub fn external_eligible(
        &self,
        after: Option<Uuid>,
        now: OffsetDateTime,
        limit: u32,
    ) -> Result<Vec<ItemRecord>, StoreError> {
        select_items(
            &self.conn,
            "WHERE source_kind <> 'file' AND state IN ('queued', 'interrupted')
             AND (next_attempt_at IS NULL OR next_attempt_at <= ?2)
             AND id > ?1 ORDER BY id LIMIT ?3",
            params![
                after.map(|id| id.to_string()).unwrap_or_default(),
                timestamp(now)?,
                limit
            ],
        )
    }

    pub fn refresh_source_locator(&self, id: Uuid, locator: &str) -> Result<(), StoreError> {
        check_lease(
            &self.conn,
            Some(self.lease.as_ref().ok_or(StoreError::LeaseLost)?),
        )?;
        self.conn.execute(
            "UPDATE items SET source_locator = ?2 WHERE id = ?1",
            params![id.to_string(), locator],
        )?;
        Ok(())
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

    pub fn set_paused_reason(&mut self, reason: Option<ErrorKind>) -> Result<(), StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        check_lease(&tx, Some(self.lease.as_ref().ok_or(StoreError::LeaseLost)?))?;
        set_paused(&tx, reason)?;
        tx.commit()?;
        Ok(())
    }
}

fn clear_rescan(
    tx: &Transaction<'_>,
    item: &ItemRecord,
    now: OffsetDateTime,
) -> Result<(), StoreError> {
    let updated = tx.execute(
        "UPDATE items SET needs_rescan = 0, rescan_due_at = NULL, updated_at = ?3
         WHERE id = ?1 AND state = 'failed' AND claim_generation = ?2 AND needs_rescan = 1",
        params![item.id.to_string(), item.claim_generation, timestamp(now)?],
    )?;
    if updated != 1 {
        return Err(state_conflict(tx, item.id)?);
    }
    Ok(())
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
        "INSERT INTO items (id, source_kind, source_id, source_size, source_mtime, state, created_at, updated_at, source_locator)
         VALUES (?1, ?2, ?3, ?4, ?5, 'discovered', ?6, ?6, ?7) RETURNING {ITEM_COLUMNS}"
    );
    Ok(conn.query_row(
        &sql,
        params![
            item.id.to_string(),
            item.source_kind,
            item.source_id,
            size,
            timestamp(item.source_mtime)?,
            created,
            item.source_locator
        ],
        ItemRecord::from_row,
    )?)
}

fn external_job(
    conn: &Connection,
    job_id: &str,
    submitted: bool,
) -> Result<Option<ItemRecord>, StoreError> {
    let sql = format!(
        "SELECT {ITEM_COLUMNS} FROM items WHERE id =
        (SELECT item_id FROM external_jobs WHERE job_id = ?1)
        AND state = 'transferring' AND executor = 'external' AND external_job_id = ?1
        AND external_submitted = ?2"
    );
    Ok(conn
        .query_row(&sql, params![job_id, submitted], ItemRecord::from_row)
        .optional()?)
}

fn release_external_plan(
    tx: &Transaction<'_>,
    item: &ItemRecord,
    now: OffsetDateTime,
) -> Result<(), StoreError> {
    // Keep the existing transition graph and the retry budget. The planned
    // request never reached the OS, so there is no attempt to charge.
    let mut interrupted = TransitionPatch::new(now);
    interrupted.last_error_kind = Some(ErrorKind::Cancelled);
    interrupted.next_attempt_at = Some(now);
    let item = update_item_guarded(
        tx,
        item.id,
        Transferring,
        Interrupted,
        &interrupted,
        Some(item),
    )?;
    update_item_guarded(
        tx,
        item.id,
        Interrupted,
        Queued,
        &TransitionPatch::new(now),
        Some(&item),
    )?;
    Ok(())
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
    expected: Option<&ItemRecord>,
) -> Result<ItemRecord, StoreError> {
    if patch
        .temp_path
        .as_ref()
        .is_some_and(|path| !is_temp_path(path))
    {
        return Err(StoreError::InvalidInput("invalid transfer temp path"));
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
            ":expected_job": expected.and_then(|item| item.external_job_id.as_deref()),
            ":expected_generation": expected.map(|item| item.claim_generation),
            ":executor": patch.executor.map(Executor::as_str),
            ":temp_path": patch.temp_path.as_ref().map(ToString::to_string),
            ":external_job_id": patch.external_job_id,
            ":etag": patch.etag,
            ":final_etag": patch.final_etag,
            ":orphaned_corrupt_path": patch.orphaned_corrupt_path.as_ref().map(ToString::to_string),
            ":source_size": patch.refreshed_source.map(|(size, _)| i64::try_from(size)).transpose()
                .map_err(|_| StoreError::InvalidInput("source size exceeds SQLite's integer range"))?,
            ":source_mtime": patch.refreshed_source.map(|(_, mtime)| timestamp(mtime)).transpose()?,
            ":charge_integrity_attempt": patch.charge_integrity_attempt,
            ":rescan_due_at": patch.rescan_due_at.map(timestamp).transpose()?,
            ":rescan_failures": patch.rescan_failures,
            ":last_error_kind": error_kind,
            ":last_error_message": patch.last_error_message.as_ref().map(SanitizedErrorMessage::as_str),
            ":next_attempt_at": patch.next_attempt_at.map(timestamp).transpose()?,
            ":verified_sha256": patch.verified_sha256.filter(|_| to == Verified).map(|hash| hash.to_string()),
        },
        ItemRecord::from_row,
    ).optional()?;
    let Some(item) = item else {
        return Err(state_conflict(conn, id)?);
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

fn accept_duplicate(
    tx: &Transaction<'_>,
    item: &ItemRecord,
    now: OffsetDateTime,
    etag: Option<String>,
) -> Result<ItemRecord, StoreError> {
    // Transfer the outstanding temp cleanup before moving ownership of the
    // final path to unowned verification. A preflight duplicate has no upload.
    if matches!(item.state, Transferring | Interrupted) {
        tx.execute(
            "INSERT INTO temp_cleanup (path, etag, due_at, failures)
             SELECT temp_path, temp_etag, ?2, cleanup_failures FROM items
             WHERE id = ?1 AND temp_path IS NOT NULL
               AND (state = 'interrupted' OR final_write_pending = 1)",
            params![item.id.to_string(), timestamp(now)?],
        )?;
    }
    if item.state == Transferring {
        let mut patch = TransitionPatch::new(now);
        patch.last_error_kind = Some(ErrorKind::Conflict);
        patch.next_attempt_at = Some(now);
        update_item_guarded(tx, item.id, Transferring, Interrupted, &patch, Some(item))?;
    } else if item.state != Interrupted {
        return Err(StoreError::InvalidInput(
            "a duplicate requires an active or interrupted claim",
        ));
    }
    let mut patch = TransitionPatch::new(now);
    update_item_guarded(tx, item.id, Interrupted, Queued, &patch, Some(item))?;
    patch.etag = etag;
    update_item(tx, item.id, Queued, Verifying, &patch)
}

fn resolve_external_error(
    tx: &Transaction<'_>,
    item: &ItemRecord,
    patch: &TransitionPatch,
    conflict_paths: Option<Vec<(u32, RemotePath)>>,
) -> Result<(), StoreError> {
    let to = if patch.next_attempt_at.is_some() {
        Interrupted
    } else {
        Failed
    };
    let interrupted = update_item_guarded(tx, item.id, Transferring, to, patch, Some(item))?;
    if let Some(kind) = patch.last_error_kind.filter(|kind| kind.pauses_queue()) {
        set_paused(tx, Some(kind))?;
    }
    if to == Interrupted
        && let Some(conflict_paths) = conflict_paths
    {
        let mut replan = TransitionPatch::new(patch.at);
        replan.last_error_kind = Some(ErrorKind::Conflict);
        for (index, path) in conflict_paths {
            replan.remote_path = Some(path);
            replan.conflict_index = Some(index);
            match update_item_guarded(
                tx,
                item.id,
                Interrupted,
                Queued,
                &replan,
                Some(&interrupted),
            ) {
                Ok(_) => return Ok(()),
                Err(StoreError::RemotePathConflict) => {}
                Err(error) => return Err(error),
            }
        }
        update_item_guarded(tx, item.id, Interrupted, Failed, patch, Some(&interrupted))?;
    }
    Ok(())
}

fn state_conflict(conn: &Connection, id: Uuid) -> Result<StoreError, StoreError> {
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
    Ok(StoreError::Conflict { actual })
}

#[cfg(test)]
mod tests;
