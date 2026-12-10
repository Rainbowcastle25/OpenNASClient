use opennas_core::{
    Clock, ErrorKind, JitterRng, RandomJitter, ServerConfig, SystemClock, TrustConfig,
    state::BackupState::*,
};
use opennas_protocol::{Transport, parse_etag};
use opennas_storage::{
    ClaimExecutor, ExternalOutcome, ItemRecord, Store, StoreError, TransitionPatch,
};
use url::Url;

use crate::{
    BackupError, CancellationToken, Engine, EngineConfig, ItemId,
    engine::{MAX_CONFLICTS, conflict_path, error_patch, require_recovery, required_path},
    transfer::Destination,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransferPlan {
    pub transfer_id: ItemId,
    pub claim_generation: i64,
    pub url: Url,
    pub method: &'static str,
    pub headers: [(&'static str, String); 2],
}

enum ReportedOutcome {
    Http(u16, Option<String>),
    Indeterminate,
    Redirected,
}

/// Records OS completions without acquiring the engine lock or contacting the NAS.
#[derive(Debug)]
pub struct ExternalReporter {
    engine: Engine<(), SystemClock, RandomJitter>,
    base_url: Url,
}

impl ExternalReporter {
    pub fn new(store: Store, mut config: ServerConfig) -> Result<Self, BackupError> {
        config
            .validate()
            .map_err(|_| StoreError::InvalidInput("invalid WebDAV server URL"))?;
        let engine_config = EngineConfig {
            device_id: store.device_id(),
            device_label: config.device_label,
            concurrency: 1,
        };
        let engine = Engine::new(store, (), SystemClock, RandomJitter, engine_config);
        engine.fingerprint_for(&config.base_url)?;
        Ok(Self {
            engine,
            base_url: config.base_url,
        })
    }

    pub async fn report_external_outcome(
        &self,
        job_id: &str,
        claim_generation: i64,
        status: u16,
        etag: Option<String>,
    ) -> Result<(), BackupError> {
        self.engine
            .report_outcome(
                job_id,
                claim_generation,
                ReportedOutcome::Http(status, etag),
                &self.base_url,
                async |_| None,
            )
            .await
    }
    pub async fn report_external_redirect(
        &self,
        job_id: &str,
        generation: i64,
    ) -> Result<(), BackupError> {
        self.engine
            .report_outcome(
                job_id,
                generation,
                ReportedOutcome::Redirected,
                &self.base_url,
                async |_| None,
            )
            .await
    }

    pub async fn mark_submitted(&self, job_id: &str, generation: i64) -> Result<bool, BackupError> {
        self.engine
            .mark_external_submitted(job_id, generation, &self.base_url)
            .await
    }
}

impl<T: Transport, C: Clock, J: JitterRng> Engine<T, C, J> {
    pub async fn plan_external(
        &self,
        id: ItemId,
        job_id: &str,
    ) -> Result<TransferPlan, BackupError> {
        self.plan_external_inner(id, job_id, false).await
    }

    /// Plan a transfer after an offline reporter may have recorded an unresolved HTTP 412.
    pub async fn plan_external_with_conflict_readback(
        &self,
        id: ItemId,
        job_id: &str,
    ) -> Result<TransferPlan, BackupError> {
        self.plan_external_inner(id, job_id, true).await
    }

    async fn plan_external_inner(
        &self,
        id: ItemId,
        job_id: &str,
        check_reported_conflicts: bool,
    ) -> Result<TransferPlan, BackupError> {
        let recovered = self.lifecycle.lock().await;
        require_recovery(*recovered)?;
        self.ensure_lease().await?;
        self.expire_external().await?;
        let mut base = ServerConfig {
            base_url: self.transport.base_url().clone(),
            trust: TrustConfig::SystemRoots,
            device_label: String::new(),
        };
        base.validate().map_err(|_| BackupError::InvalidRecord)?;
        if job_id.is_empty() || job_id.chars().any(char::is_control) {
            return Err(BackupError::ItemUnavailable);
        }
        let item = self.item(id).await?;
        let now = self.clock.now();
        if item.state == Interrupted && item.next_attempt_at.is_some_and(|at| at <= now) {
            if self.db(|store| store.paused_reason()).await?.is_some() {
                return Err(BackupError::ItemUnavailable);
            }
            if self
                .prepare_interrupted(&item, &CancellationToken::new())
                .await?
                .is_some()
                || self.db(|store| store.paused_reason()).await?.is_some()
            {
                return Err(BackupError::ItemUnavailable);
            }
            // The OS may have completed the previous request after losing its callback.
            // Check the old final path before another external job is created.
            let reported_conflict = item.last_error_kind == Some(ErrorKind::Conflict);
            let destination = if reported_conflict && !check_reported_conflicts {
                Destination::Occupied
            } else {
                match self.destination(&item).await {
                    Ok(destination) => destination,
                    Err(error) => {
                        let kind = error.kind();
                        if kind.pauses_queue() {
                            self.db(move |store| store.set_paused_reason(Some(kind)))
                                .await?;
                        }
                        return Err(error);
                    }
                }
            };
            if let Destination::Equal(entry) = destination {
                self.accept_duplicate(&item, entry.etag).await?;
                return Err(BackupError::ItemUnavailable);
            }
            if self
                .requeue(
                    &item,
                    reported_conflict || matches!(destination, Destination::Occupied),
                )
                .await?
                != Queued
            {
                return Err(BackupError::ItemUnavailable);
            }
        }
        let job_id = job_id.to_owned();
        let claimed = self
            .db(move |store| {
                store.claim_next(
                    ClaimExecutor::External {
                        item_id: id,
                        job_id: &job_id,
                    },
                    now,
                    1,
                )
            })
            .await?;
        let item = claimed
            .into_iter()
            .next()
            .ok_or(BackupError::ItemUnavailable)?;
        let path = required_path(&item)?;
        if let Some(parent) = path.parent()
            && let Err(error) = self.transport.ensure_dir_all(&parent).await
        {
            self.transfer_error(&item, error.kind).await?;
            return Err(error.into());
        }
        Ok(TransferPlan {
            transfer_id: id,
            claim_generation: item.claim_generation,
            url: path.to_url(&base.base_url),
            method: "PUT",
            headers: [
                ("If-None-Match", "*".into()),
                ("X-OpenNAS-Transfer-Id", id.to_string()),
            ],
        })
    }

    pub async fn report_external_outcome(
        &self,
        job_id: &str,
        claim_generation: i64,
        status: u16,
        etag: Option<String>,
    ) -> Result<(), BackupError> {
        self.report_outcome(
            job_id,
            claim_generation,
            ReportedOutcome::Http(status, etag),
            self.transport.base_url(),
            async |item| Some(self.destination(item).await),
        )
        .await
    }

    pub async fn mark_submitted(&self, job_id: &str, generation: i64) -> Result<bool, BackupError> {
        self.mark_external_submitted(job_id, generation, self.transport.base_url())
            .await
    }

    pub async fn release_unsubmitted(
        &self,
        job_id: &str,
        generation: i64,
    ) -> Result<bool, BackupError> {
        self.ensure_lease().await?;
        let now = self.clock.now();
        let job_id = job_id.to_owned();
        self.db(move |store| store.release_unsubmitted(&job_id, generation, now))
            .await
    }

    pub async fn report_external_indeterminate(
        &self,
        job_id: &str,
        generation: i64,
    ) -> Result<(), BackupError> {
        self.report_outcome(
            job_id,
            generation,
            ReportedOutcome::Indeterminate,
            self.transport.base_url(),
            async |item| Some(self.destination(item).await),
        )
        .await
    }

    pub async fn external_eligible(
        &self,
        after: Option<ItemId>,
        limit: u32,
    ) -> Result<Vec<ItemRecord>, BackupError> {
        self.ensure_lease().await?;
        let now = self.clock.now();
        self.db(move |store| store.external_eligible(after, now, limit.min(1_000)))
            .await
    }

    pub(crate) async fn expire_external(&self) -> Result<usize, BackupError> {
        let now = self.clock.now();
        self.db(move |store| store.expire_external(now)).await
    }

    pub async fn external_candidates(&self) -> Result<Vec<(String, i64)>, BackupError> {
        self.ensure_lease().await?;
        self.db(|store| store.external_candidates()).await
    }

    pub async fn reconcile_external(
        &self,
        candidates: &[(String, i64)],
        active_job_ids: &[String],
    ) -> Result<usize, BackupError> {
        let recovered = self.lifecycle.lock().await;
        require_recovery(*recovered)?;
        self.ensure_lease().await?;
        let now = self.clock.now();
        let candidates = candidates.to_vec();
        let active_job_ids = active_job_ids.to_vec();
        self.db(move |store| store.reconcile_external(now, &candidates, &active_job_ids))
            .await
    }

    pub async fn list_external_in_flight(&self) -> Result<Vec<ItemRecord>, BackupError> {
        self.ensure_lease().await?;
        self.db(|store| store.pending_external()).await
    }
}

impl<T, C: Clock, J: JitterRng> Engine<T, C, J> {
    async fn mark_external_submitted(
        &self,
        job_id: &str,
        generation: i64,
        base_url: &Url,
    ) -> Result<bool, BackupError> {
        let destination = self.fingerprint_for(base_url)?;
        let now = self.clock.now();
        let job_id = job_id.to_owned();
        self.db(move |store| {
            if !store.destination_matches(destination)? {
                return Err(StoreError::DestinationMismatch);
            }
            store.mark_submitted(&job_id, generation, now)
        })
        .await
        .map_err(|error| match error {
            BackupError::Store(StoreError::DestinationMismatch) => BackupError::DestinationMismatch,
            other => other,
        })
    }

    async fn report_outcome(
        &self,
        job_id: &str,
        claim_generation: i64,
        reported: ReportedOutcome,
        base_url: &Url,
        readback: impl AsyncFnOnce(&ItemRecord) -> Option<Result<Destination, BackupError>>,
    ) -> Result<(), BackupError> {
        let job_id = job_id.to_owned();
        let Some(item) = self
            .db(move |store| store.pending_external_job(&job_id))
            .await?
            .filter(|item| item.claim_generation == claim_generation)
        else {
            tracing::debug!("Ignored a completion for an unknown or stale external job");
            return Ok(());
        };
        let destination = self.fingerprint_for(base_url)?;
        if !self
            .db(move |store| store.destination_matches(destination))
            .await?
        {
            return Err(BackupError::DestinationMismatch);
        }
        let now = self.clock.now();
        let outcome = match reported {
            ReportedOutcome::Http(200..=299, etag) => {
                let mut patch = TransitionPatch::new(now);
                patch.etag = etag
                    .as_deref()
                    .filter(|tag| tag.len() <= 1024)
                    .and_then(parse_etag);
                patch.final_etag = patch.etag.clone().filter(|tag| !tag.starts_with("W/"));
                ExternalOutcome::Uploaded(patch)
            }
            ReportedOutcome::Http(412, _) => match readback(&item).await {
                Some(Ok(Destination::Equal(entry))) => ExternalOutcome::Duplicate {
                    at: now,
                    etag: entry.etag,
                },
                Some(Ok(Destination::Occupied | Destination::Vacant)) => {
                    let original = item
                        .original_remote_path
                        .as_ref()
                        .unwrap_or(required_path(&item)?);
                    let conflict_paths = (item.conflict_index + 1..=MAX_CONFLICTS)
                        .map_while(|index| conflict_path(original, index).map(|path| (index, path)))
                        .collect();
                    ExternalOutcome::Error {
                        patch: self.transfer_error_patch(&item, ErrorKind::Conflict, false),
                        conflict_paths: Some(conflict_paths),
                    }
                }
                Some(Err(error)) => self.external_error(&item, error.kind()),
                None => {
                    // Defer the content comparison to the authenticated planner.
                    // Keep the conflict classification so it doesn't consume an attempt.
                    let mut patch = error_patch(now, ErrorKind::Conflict);
                    patch.next_attempt_at = Some(now);
                    ExternalOutcome::Error {
                        patch,
                        conflict_paths: None,
                    }
                }
            },
            ReportedOutcome::Http(status, _) => {
                self.external_error(&item, ErrorKind::from_http_status(status))
            }
            ReportedOutcome::Redirected => self.external_error(&item, ErrorKind::Permanent),
            ReportedOutcome::Indeterminate => match readback(&item).await {
                Some(Ok(Destination::Equal(entry))) => ExternalOutcome::Duplicate {
                    at: now,
                    etag: entry.etag,
                },
                Some(Err(error)) if error.kind().pauses_queue() => {
                    self.external_error(&item, error.kind())
                }
                _ => self.external_error(&item, ErrorKind::Transient),
            },
        };
        let result = self
            .db(move |store| store.report_external_outcome(&item, outcome))
            .await;
        if matches!(result, Err(BackupError::Store(StoreError::Conflict { .. }))) {
            tracing::debug!("Ignored a completion after the external claim changed");
            return Ok(());
        }
        result
    }

    fn external_error(&self, item: &ItemRecord, kind: ErrorKind) -> ExternalOutcome {
        ExternalOutcome::Error {
            patch: self.transfer_error_patch(item, kind, false),
            conflict_paths: None,
        }
    }
}
