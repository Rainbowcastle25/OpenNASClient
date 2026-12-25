//! Durable backup planning, transfer, verification, and restore.

#![forbid(unsafe_code)]

mod carry;
mod download;
mod engine;
mod external;
mod local;
mod restore;
mod transfer;

#[cfg(any(test, feature = "test-util"))]
pub mod testing;
#[cfg(test)]
mod tests;

use std::{collections::HashMap, io};

use opennas_core::{ErrorKind, PathError, state::BackupState};
use opennas_protocol::TransportError;
pub use opennas_storage::RecoveryReport;
use opennas_storage::StoreError;
pub use tokio_util::sync::CancellationToken;
use uuid::Uuid;

pub use carry::{CarriedOver, EarlierAccounts, SameCompanion, Waiting, same_companion};
pub use download::{download_entry, is_internal};
pub use engine::{AddedFile, Engine, EngineConfig, PrehashedAsset};
pub use external::{ExternalReporter, TransferPlan};
pub use restore::{
    RestoreOutcome, RestoreRename, RestoreRequest, RestoreSelection, RestoreSummary,
};

pub type ItemId = Uuid;

#[derive(Debug, Default)]
pub struct RunSummary {
    pub uploaded: usize,
    pub verified: usize,
    pub interrupted: usize,
    pub failed: usize,
    pub cancelled: usize,
}

#[derive(Debug)]
pub struct StatusSnapshot {
    pub counts_by_state: HashMap<BackupState, u64>,
    pub paused_reason: Option<ErrorKind>,
}

impl StatusSnapshot {
    pub fn backed_up(&self) -> u64 {
        self.counts_by_state
            .get(&BackupState::Verified)
            .copied()
            .unwrap_or(0)
    }
}

/// Files that have no verified backup yet.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Unfinished {
    /// Every one of them, including files still waiting for their first try.
    pub total: u64,
    /// The ones an error stopped.
    pub alerts: u64,
}

#[derive(Debug, thiserror::Error)]
pub enum BackupError {
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error(transparent)]
    Transport(#[from] TransportError),
    #[error("invalid backup or restore path")]
    Path(#[from] PathError),
    #[error("local filesystem operation failed ({0:?})")]
    Local(io::ErrorKind),
    #[error("a blocking backup operation stopped unexpectedly")]
    BlockingTask,
    #[error("another backup engine holds the store lock")]
    EngineBusy,
    #[error("the backup store belongs to a different destination")]
    DestinationMismatch,
    #[error("backup recovery must run before starting work")]
    RecoveryRequired,
    #[error("the backup item is unavailable in the required state")]
    ItemUnavailable,
    #[error("stored backup facts are inconsistent")]
    InvalidRecord,
    #[error("the source changed during backup")]
    SourceChanged,
    #[error("the object does not match the expected content hash")]
    Integrity,
    #[error("the WebDAV directory listing is incomplete")]
    ListingTruncated,
    #[error("all 100 conflict suffixes are occupied")]
    ConflictLimit,
    #[error("the backup operation was cancelled")]
    Cancelled,
}

impl BackupError {
    pub fn kind(&self) -> ErrorKind {
        match self {
            Self::Store(error) => error.kind(),
            Self::Transport(error) => error.kind,
            Self::Path(_) | Self::Local(io::ErrorKind::InvalidInput) => ErrorKind::InvalidInput,
            Self::Local(io::ErrorKind::StorageFull) => ErrorKind::StorageFull,
            Self::Local(io::ErrorKind::NotFound) | Self::ItemUnavailable => ErrorKind::NotFound,
            Self::SourceChanged => ErrorKind::SourceChanged,
            Self::Integrity => ErrorKind::Integrity,
            Self::ConflictLimit | Self::EngineBusy => ErrorKind::Conflict,
            Self::Cancelled => ErrorKind::Cancelled,
            _ => ErrorKind::Permanent,
        }
    }
}

impl From<io::Error> for BackupError {
    fn from(error: io::Error) -> Self {
        Self::Local(error.kind())
    }
}

async fn blocking<R: Send + 'static>(
    operation: impl FnOnce() -> Result<R, BackupError> + Send + 'static,
) -> Result<R, BackupError> {
    tokio::task::spawn_blocking(operation)
        .await
        .map_err(|_| BackupError::BlockingTask)?
}
