//! UniFFI boundary for the native OpenNAS app and its upload extension.

mod asset;
mod engine;
mod pairing;
mod types;

use std::{future::Future, path::PathBuf, sync::Arc};

use opennas_backup::{BackupError, ExternalReporter as BackupReporter};
use opennas_core::{StreamingHasher, TrustConfig};
use opennas_storage::Store;
use tokio::runtime::{Builder, Runtime};

pub use asset::AssetHasher;
pub use engine::{DownloadCancellation, MobileEngine};
pub use pairing::*;
pub use types::*;

uniffi::setup_scaffolding!();

/// Use the same validated URL serialization and digest as the desktop profile.
#[uniffi::export]
pub fn identify_nas_account(
    config: FfiServerConfig,
    username: String,
) -> Result<FfiNasAccount, FfiError> {
    let config = config.into_server_config()?;
    let base_url = config.base_url.to_string();
    let mut hasher = StreamingHasher::new();
    hasher.update(base_url.as_bytes());
    hasher.update(b"\n");
    hasher.update(username.as_bytes());
    Ok(FfiNasAccount {
        base_url,
        id: hasher.finalize().0.to_string(),
    })
}

#[derive(Debug, uniffi::Object)]
pub struct ExternalReporter {
    reporter: Arc<BackupReporter>,
    trust: TrustConfig,
    runtime: Arc<MobileRuntime>,
}

#[uniffi::export]
impl ExternalReporter {
    #[uniffi::constructor]
    pub fn open(db_path: String, config: FfiServerConfig) -> Result<Arc<Self>, FfiError> {
        let config = config.into_server_config()?;
        let trust = config.trust.clone();
        let store = Store::open(local_path(db_path)?).map_err(BackupError::from)?;
        Ok(Arc::new(Self {
            reporter: Arc::new(BackupReporter::new(store, config)?),
            trust,
            runtime: MobileRuntime::new()?,
        }))
    }

    pub async fn report_external_outcome(
        &self,
        job_id: String,
        generation: i64,
        outcome: FfiExternalOutcome,
    ) -> Result<(), FfiError> {
        let reporter = Arc::clone(&self.reporter);
        self.runtime
            .dispatch(async move {
                match outcome {
                    FfiExternalOutcome::Http { status, etag } => {
                        reporter
                            .report_external_outcome(&job_id, generation, status, etag)
                            .await?;
                    }
                    FfiExternalOutcome::Redirected => {
                        reporter
                            .report_external_redirect(&job_id, generation)
                            .await?;
                    }
                }
                Ok(())
            })
            .await
    }

    pub async fn mark_submitted(&self, job_id: String, generation: i64) -> Result<bool, FfiError> {
        require_os_trust(&self.trust)?;
        let reporter = Arc::clone(&self.reporter);
        self.runtime
            .dispatch(async move { Ok(reporter.mark_submitted(&job_id, generation).await?) })
            .await
    }
}

/// The OS runs background uploads with its own certificate checks, which can't
/// apply a pin (ADR-0013), so a pinned account never gets one.
fn require_os_trust(trust: &TrustConfig) -> Result<(), FfiError> {
    match trust {
        TrustConfig::PinnedLeafSha256(_) => Err(FfiError::invalid(
            "Background uploads are unavailable with a pinned certificate",
        )),
        TrustConfig::SystemRoots | TrustConfig::CustomCaPem(_) => Ok(()),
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nas_account_identity_uses_the_normalized_url_and_exact_username() -> Result<(), FfiError> {
        let config = FfiServerConfig {
            base_url: "https://127.0.0.1:443/dav".into(),
            trust: FfiTrustConfig::SystemRoots,
            device_label: "iOS".into(),
        };
        let account = identify_nas_account(config.clone(), "fixture".into())?;
        assert_eq!(account.base_url, "https://127.0.0.1/dav/");
        assert_eq!(
            account.id,
            "90daeab5e94bd9c952c08064fca48c84e97650373048498815d678fdcfda742b"
        );
        let other = identify_nas_account(config, "Fixture".into())?;
        assert_ne!(account.id, other.id);
        Ok(())
    }
}
