use std::{
    path::PathBuf,
    sync::{Arc, Mutex, OnceLock},
};

use opennas_backup::{
    BackupError, CancellationToken, Engine, EngineConfig, ItemId, PrehashedAsset, RestoreRequest,
    RestoreSelection,
};
use opennas_core::{Credentials, PathSegment, RandomJitter, Secret, ServerConfig, SystemClock};
use opennas_protocol::{Transport, WebDavTransport};
use opennas_storage::Store;
use time::OffsetDateTime;

use crate::{
    AssetHasher, FfiError, FfiExternalCandidate, FfiRestoreSummary, FfiRunSummary, FfiServerConfig,
    FfiStatus, FfiTransferPlan, MobileRuntime, local_path, require_os_trust,
};

#[derive(Debug, uniffi::Object)]
pub struct MobileEngine {
    db_path: PathBuf,
    config: ServerConfig,
    runtime: Arc<MobileRuntime>,
    starting: tokio::sync::Mutex<()>,
    session: OnceLock<Arc<Session<WebDavTransport>>>,
    records: Arc<Mutex<Option<Store>>>,
}

#[uniffi::export]
impl MobileEngine {
    #[uniffi::constructor]
    pub fn open(
        db_path: String,
        config: FfiServerConfig,
        device_label: String,
    ) -> Result<Arc<Self>, FfiError> {
        let mut config = config.into_server_config()?;
        PathSegment::parse(&format!("{device_label}-00000000")).map_err(BackupError::from)?;
        config.device_label = device_label;
        Ok(Arc::new(Self {
            db_path: local_path(db_path)?,
            config,
            runtime: MobileRuntime::new()?,
            starting: tokio::sync::Mutex::new(()),
            session: OnceLock::new(),
            records: Arc::default(),
        }))
    }

    pub async fn start_session(
        self: Arc<Self>,
        username: String,
        password: String,
    ) -> Result<(), FfiError> {
        self.start_session_inner(username, password, false).await
    }

    pub async fn connect_session(
        self: Arc<Self>,
        username: String,
        password: String,
    ) -> Result<(), FfiError> {
        self.start_session_inner(username, password, true).await
    }
}

impl MobileEngine {
    async fn start_session_inner(
        self: Arc<Self>,
        username: String,
        password: String,
        check_destination: bool,
    ) -> Result<(), FfiError> {
        let credentials = Credentials {
            username,
            password: Secret::new(password),
        };
        let runtime = Arc::clone(&self.runtime);
        runtime
            .dispatch(async move {
                let _starting = self.starting.lock().await;
                if self.session.get().is_some() {
                    return Err(FfiError::SessionAlreadyStarted);
                }
                let transport = WebDavTransport::new(self.config.clone(), credentials)
                    .map_err(BackupError::from)?;
                if check_destination {
                    transport.list_base(1).await.map_err(BackupError::from)?;
                }
                let db_path = self.db_path.clone();
                let store = tokio::task::spawn_blocking(move || Store::open(db_path))
                    .await
                    .map_err(|_| FfiError::runtime())?
                    .map_err(BackupError::from)?;
                let config = EngineConfig {
                    device_id: store.device_id(),
                    device_label: self.config.device_label.clone(),
                    ..EngineConfig::default()
                };
                let engine =
                    Engine::new(store, transport.clone(), SystemClock, RandomJitter, config);
                engine.start().await?;
                self.session
                    .set(Arc::new(Session::new(engine, transport)))
                    .map_err(|_| FfiError::SessionAlreadyStarted)
            })
            .await
    }
}

#[uniffi::export]
impl MobileEngine {
    pub async fn status(&self) -> Result<FfiStatus, FfiError> {
        let session = self.session()?;
        self.runtime
            .dispatch(async move { session.status().await })
            .await
    }

    pub async fn resume(&self) -> Result<(), FfiError> {
        let session = self.session()?;
        self.runtime
            .dispatch(async move { Ok(session.engine.resume().await?) })
            .await
    }

    /// Queues failed items again. Call it when the user starts a run.
    pub async fn retry_failed(&self) -> Result<u64, FfiError> {
        let session = self.session()?;
        self.runtime
            .dispatch(async move { Ok(session.engine.retry_failed(None).await? as u64) })
            .await
    }

    pub async fn cancel_item(&self, id: String) -> Result<(), FfiError> {
        let session = self.session()?;
        let id = parse_id(&id)?;
        self.runtime
            .dispatch(async move { Ok(session.engine.cancel_item(id).await?) })
            .await
    }

    pub async fn run_until_idle(&self) -> Result<FfiRunSummary, FfiError> {
        self.session()?.run(&self.runtime, false).await
    }

    pub fn cancel_run(&self) -> Result<(), FfiError> {
        self.session()?.cancel_run()
    }

    pub async fn verify_pending(&self) -> Result<FfiRunSummary, FfiError> {
        self.session()?.run(&self.runtime, true).await
    }

    pub async fn sweep_temp(&self) -> Result<u64, FfiError> {
        let session = self.session()?;
        self.runtime
            .dispatch(async move { Ok(session.engine.sweep_temp().await? as u64) })
            .await
    }

    pub fn begin_asset_hash(&self) -> Arc<AssetHasher> {
        AssetHasher::new()
    }

    #[allow(clippy::too_many_arguments)] // Keep the existing flat FFI arguments.
    pub async fn enqueue_asset(
        &self,
        source_kind: String,
        source_id: String,
        source_locator: String,
        size: u64,
        mtime_unix: i64,
        sha256_hex: String,
        remote_name_hint: String,
    ) -> Result<String, FfiError> {
        let session = self.session()?;
        let mtime = OffsetDateTime::from_unix_timestamp(mtime_unix)
            .map_err(|_| FfiError::invalid("Invalid asset modification time"))?;
        let hash = sha256_hex
            .parse()
            .map_err(|_| FfiError::invalid("Invalid asset SHA-256 hash"))?;
        let asset = PrehashedAsset {
            source_kind,
            source_id,
            source_locator: Some(source_locator),
            size,
            mtime,
            hash,
        };
        self.runtime
            .dispatch(async move { session.enqueue_asset(asset, remote_name_hint).await })
            .await
    }

    pub async fn external_candidates(&self) -> Result<Vec<FfiExternalCandidate>, FfiError> {
        let session = self.session()?;
        self.runtime
            .dispatch(async move {
                Ok(session
                    .engine
                    .external_candidates()
                    .await?
                    .into_iter()
                    .map(|(job_id, generation)| FfiExternalCandidate { job_id, generation })
                    .collect())
            })
            .await
    }

    pub async fn plan_external(
        &self,
        item_id: String,
        job_id: String,
    ) -> Result<FfiTransferPlan, FfiError> {
        require_os_trust(&self.config.trust)?;
        let session = self.session()?;
        self.runtime
            .dispatch(async move { session.plan_external(item_id, job_id).await })
            .await
    }

    pub async fn mark_submitted(&self, job_id: String, generation: i64) -> Result<bool, FfiError> {
        require_os_trust(&self.config.trust)?;
        let session = self.session()?;
        self.runtime
            .dispatch(async move { Ok(session.engine.mark_submitted(&job_id, generation).await?) })
            .await
    }

    pub async fn release_unsubmitted(
        &self,
        job_id: String,
        generation: i64,
    ) -> Result<bool, FfiError> {
        let session = self.session()?;
        self.runtime
            .dispatch(async move {
                Ok(session
                    .engine
                    .release_unsubmitted(&job_id, generation)
                    .await?)
            })
            .await
    }

    pub async fn report_external_indeterminate(
        &self,
        job_id: String,
        generation: i64,
    ) -> Result<(), FfiError> {
        let session = self.session()?;
        self.runtime
            .dispatch(async move {
                Ok(session
                    .engine
                    .report_external_indeterminate(&job_id, generation)
                    .await?)
            })
            .await
    }

    pub async fn report_external_outcome(
        &self,
        job_id: String,
        generation: i64,
        status: u16,
        etag: Option<String>,
    ) -> Result<(), FfiError> {
        let session = self.session()?;
        self.runtime
            .dispatch(async move {
                Ok(session
                    .engine
                    .report_external_outcome(&job_id, generation, status, etag)
                    .await?)
            })
            .await
    }

    pub async fn reconcile_external(
        &self,
        candidates: Vec<FfiExternalCandidate>,
        active_job_ids: Vec<String>,
    ) -> Result<u64, FfiError> {
        let session = self.session()?;
        let candidates: Vec<_> = candidates
            .into_iter()
            .map(|value| (value.job_id, value.generation))
            .collect();
        self.runtime
            .dispatch(async move {
                Ok(session
                    .engine
                    .reconcile_external(&candidates, &active_job_ids)
                    .await? as u64)
            })
            .await
    }

    pub async fn restore_items(
        &self,
        ids: Vec<String>,
        dest_dir: String,
    ) -> Result<FfiRestoreSummary, FfiError> {
        let session = self.session()?;
        let ids = ids
            .iter()
            .map(|id| parse_id(id))
            .collect::<Result<_, _>>()?;
        let request = RestoreRequest {
            selection: RestoreSelection::Items(ids),
            dest_root: local_path(dest_dir)?,
        };
        self.runtime
            .dispatch(async move {
                Ok(session
                    .engine
                    .restore(request, CancellationToken::new())
                    .await?
                    .into())
            })
            .await
    }
}

impl MobileEngine {
    fn session(&self) -> Result<Arc<Session<WebDavTransport>>, FfiError> {
        self.session.get().cloned().ok_or(FfiError::SessionRequired)
    }
}

fn parse_id(id: &str) -> Result<ItemId, FfiError> {
    id.parse()
        .map_err(|_| FfiError::invalid("Invalid backup item ID"))
}

#[derive(Debug)]
struct Session<T> {
    engine: Engine<T, SystemClock, RandomJitter>,
    transport: T,
    active_run: Mutex<Option<CancellationToken>>,
}

impl<T: Transport + 'static> Session<T> {
    fn new(engine: Engine<T, SystemClock, RandomJitter>, transport: T) -> Self {
        Self {
            engine,
            transport,
            active_run: Mutex::new(None),
        }
    }

    async fn status(&self) -> Result<FfiStatus, FfiError> {
        Ok(FfiStatus::new(
            self.engine.status().await?,
            self.engine.unfinished(None).await?,
        ))
    }

    async fn run(
        self: &Arc<Self>,
        runtime: &Arc<MobileRuntime>,
        verify_only: bool,
    ) -> Result<FfiRunSummary, FfiError> {
        let token = CancellationToken::new();
        {
            let mut active_run = self.active_run.lock().map_err(|_| FfiError::runtime())?;
            if active_run.is_some() {
                return Err(FfiError::RunInProgress);
            }
            *active_run = Some(token.clone());
        }
        let run = ActiveRun(Arc::clone(self));
        let _cancel_on_drop = token.clone().drop_guard();
        runtime
            .dispatch(async move {
                let engine = &run.session().engine;
                let summary = if verify_only {
                    engine.verify_pending(token).await?
                } else {
                    engine.run_until_idle(token).await?
                };
                Ok(summary.into())
            })
            .await
    }

    fn cancel_run(&self) -> Result<(), FfiError> {
        if let Some(token) = self
            .active_run
            .lock()
            .map_err(|_| FfiError::runtime())?
            .as_ref()
        {
            token.cancel();
        }
        Ok(())
    }

    async fn enqueue_asset(
        &self,
        asset: PrehashedAsset,
        remote_name_hint: String,
    ) -> Result<String, FfiError> {
        let id = self
            .engine
            .enqueue_prehashed(asset, &remote_name_hint)
            .await?;
        Ok(id.to_string())
    }

    async fn plan_external(
        &self,
        item_id: String,
        job_id: String,
    ) -> Result<FfiTransferPlan, FfiError> {
        Ok(self
            .engine
            .plan_external_with_conflict_readback(parse_id(&item_id)?, &job_id)
            .await?
            .into())
    }
}

struct ActiveRun<T>(Arc<Session<T>>);

impl<T> ActiveRun<T> {
    fn session(&self) -> &Session<T> {
        &self.0
    }
}

impl<T> Drop for ActiveRun<T> {
    fn drop(&mut self) {
        if let Ok(mut active_run) = self.0.active_run.lock() {
            *active_run = None;
        }
    }
}

#[cfg(test)]
mod tests;

mod workspace;

pub use workspace::DownloadCancellation;
