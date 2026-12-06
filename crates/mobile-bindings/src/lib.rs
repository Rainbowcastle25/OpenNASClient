//! UniFFI boundary for the native OpenNAS app and its upload extension.

mod asset;
mod engine;
mod types;

use std::{future::Future, path::PathBuf, sync::Arc};

use opennas_backup::{BackupError, ExternalReporter as BackupReporter};
use opennas_storage::Store;
use tokio::runtime::{Builder, Runtime};

pub use asset::AssetHasher;
pub use engine::MobileEngine;
pub use types::*;

uniffi::setup_scaffolding!();

#[derive(Debug, uniffi::Object)]
pub struct ExternalReporter {
    reporter: Arc<BackupReporter>,
    runtime: Arc<MobileRuntime>,
}

#[uniffi::export]
impl ExternalReporter {
    #[uniffi::constructor]
    pub fn open(db_path: String, config: FfiServerConfig) -> Result<Arc<Self>, FfiError> {
        let config = config.into_server_config()?;
        let store = Store::open(local_path(db_path)?).map_err(BackupError::from)?;
        Ok(Arc::new(Self {
            reporter: Arc::new(BackupReporter::new(store, config)?),
            runtime: MobileRuntime::new()?,
        }))
    }

    pub async fn report_external_outcome(
        &self,
        job_id: String,
        generation: i64,
        status: u16,
        etag: Option<String>,
    ) -> Result<(), FfiError> {
        let reporter = Arc::clone(&self.reporter);
        self.runtime
            .dispatch(async move {
                reporter
                    .report_external_outcome(&job_id, generation, status, etag)
                    .await?;
                Ok(())
            })
            .await
    }
}

fn local_path(value: String) -> Result<PathBuf, FfiError> {
    let path = PathBuf::from(value);
    if !path.is_absolute() || path.as_os_str().as_encoded_bytes().contains(&0) {
        return Err(FfiError::invalid(
            "Expected an absolute local filesystem path",
        ));
    }
    Ok(path)
}

#[derive(Debug)]
struct MobileRuntime(Option<Runtime>);

impl MobileRuntime {
    fn new() -> Result<Arc<Self>, FfiError> {
        let runtime = Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .map_err(|_| FfiError::runtime())?;
        Ok(Arc::new(Self(Some(runtime))))
    }

    async fn dispatch<T: Send + 'static>(
        self: &Arc<Self>,
        work: impl Future<Output = Result<T, FfiError>> + Send + 'static,
    ) -> Result<T, FfiError> {
        // Keep the runtime alive if Swift stops awaiting a dispatched operation.
        let runtime = Arc::clone(self);
        self.0
            .as_ref()
            .ok_or_else(FfiError::runtime)?
            .spawn(async move {
                let _runtime = runtime;
                work.await
            })
            .await
            .map_err(|_| FfiError::runtime())?
    }
}

impl Drop for MobileRuntime {
    fn drop(&mut self) {
        if let Some(runtime) = self.0.take() {
            // UniFFI can release the final reference on an async executor.
            runtime.shutdown_background();
        }
    }
}
