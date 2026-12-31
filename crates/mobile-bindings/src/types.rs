use std::{collections::HashMap, fmt};

use opennas_backup::{
    BackupError, RestoreOutcome, RestoreSummary, RunSummary, StatusSnapshot, TransferPlan,
    Unfinished,
};
use opennas_core::{ErrorKind, ServerConfig, TrustConfig, state::BackupState};

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
pub enum FfiTrustConfig {
    SystemRoots,
    PinnedLeafSha256 { sha256_hex: String },
    CustomCaPem { pem: String },
}

#[derive(Clone, uniffi::Record)]
pub struct FfiServerConfig {
    pub base_url: String,
    pub trust: FfiTrustConfig,
    pub device_label: String,
}

impl fmt::Debug for FfiServerConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FfiServerConfig").finish_non_exhaustive()
    }
}

impl FfiServerConfig {
    pub(crate) fn into_server_config(self) -> Result<ServerConfig, FfiError> {
        let mut config = ServerConfig {
            base_url: self
                .base_url
                .parse()
                .map_err(|_| FfiError::invalid("Invalid WebDAV server URL"))?,
            trust: match self.trust {
                FfiTrustConfig::SystemRoots => TrustConfig::SystemRoots,
                FfiTrustConfig::PinnedLeafSha256 { sha256_hex } => TrustConfig::PinnedLeafSha256(
                    sha256_hex
                        .parse()
                        .map_err(|_| FfiError::invalid("Invalid certificate SHA-256 hash"))?,
                ),
                FfiTrustConfig::CustomCaPem { pem } => TrustConfig::CustomCaPem(pem),
            },
            device_label: self.device_label,
        };
        config
            .validate()
            .map_err(|error| FfiError::invalid(&error.to_string()))?;
        Ok(config)
    }
}

#[derive(uniffi::Record)]
pub struct FfiNasAccount {
    pub base_url: String,
    pub id: String,
}

impl fmt::Debug for FfiNasAccount {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FfiNasAccount").finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum FfiErrorKind {
    Transient,
    AuthRequired,
    Forbidden,
    StorageFull,
    Conflict,
    Integrity,
    SourceChanged,
    NotFound,
    InvalidInput,
    Permanent,
    Cancelled,
    CrashRecovery,
}

impl From<ErrorKind> for FfiErrorKind {
    fn from(kind: ErrorKind) -> Self {
        match kind {
            ErrorKind::Transient => Self::Transient,
            ErrorKind::AuthRequired => Self::AuthRequired,
            ErrorKind::Forbidden => Self::Forbidden,
            ErrorKind::StorageFull => Self::StorageFull,
            ErrorKind::Conflict => Self::Conflict,
            ErrorKind::Integrity => Self::Integrity,
            ErrorKind::SourceChanged => Self::SourceChanged,
            ErrorKind::NotFound => Self::NotFound,
            ErrorKind::InvalidInput => Self::InvalidInput,
            ErrorKind::Permanent => Self::Permanent,
            ErrorKind::Cancelled => Self::Cancelled,
            ErrorKind::CrashRecovery => Self::CrashRecovery,
        }
    }
}

#[derive(Debug, PartialEq, Eq, thiserror::Error, uniffi::Error)]
pub enum FfiError {
    #[error("Another backup engine holds the store lock")]
    EngineBusy,
    #[error("The backup store belongs to a different destination")]
    DestinationMismatch,
    #[error("Start the backup session first")]
    SessionRequired,
    #[error("The backup session has already started")]
    SessionAlreadyStarted,
    #[error("The backup scheduler is already running")]
    RunInProgress,
    #[error("This asset hash has already been finished")]
    HashFinished,
    #[error("{message}")]
    Operation { kind: FfiErrorKind, message: String },
}

impl FfiError {
    pub(crate) fn invalid(message: &str) -> Self {
        Self::Operation {
            kind: FfiErrorKind::InvalidInput,
            message: message.into(),
        }
    }

    pub(crate) fn runtime() -> Self {
        Self::Operation {
            kind: FfiErrorKind::Permanent,
            message: "The backup operation could not run".into(),
        }
    }
}

impl From<BackupError> for FfiError {
    fn from(error: BackupError) -> Self {
        match error {
            BackupError::EngineBusy => Self::EngineBusy,
            BackupError::DestinationMismatch => Self::DestinationMismatch,
            BackupError::RecoveryRequired => Self::SessionRequired,
            // BackupError formats only sanitized transport, store and filesystem diagnostics.
            error => Self::Operation {
                kind: error.kind().into(),
                message: error.to_string(),
            },
        }
    }
}

#[derive(Debug, PartialEq, Eq, uniffi::Record)]
pub struct FfiStatus {
    pub counts_by_state: HashMap<String, u64>,
    pub backed_up: u64,
    pub paused_reason: Option<FfiErrorKind>,
    /// Items an error stopped, which the user should know about.
    pub not_backed_up: u64,
}

impl FfiStatus {
    pub(crate) fn new(status: StatusSnapshot, unfinished: Unfinished) -> Self {
        Self {
            counts_by_state: BackupState::ALL
                .into_iter()
                .map(|state| {
                    (
                        state.as_str().into(),
                        status.counts_by_state.get(&state).copied().unwrap_or(0),
                    )
                })
                .collect(),
            backed_up: status.backed_up(),
            paused_reason: status.paused_reason.map(Into::into),
            not_backed_up: unfinished.alerts,
        }
    }
}

#[derive(Debug, PartialEq, Eq, uniffi::Record)]
pub struct FfiRunSummary {
    pub uploaded: u64,
    pub verified: u64,
    pub interrupted: u64,
    pub failed: u64,
    pub cancelled: u64,
}

impl From<RunSummary> for FfiRunSummary {
    fn from(summary: RunSummary) -> Self {
        Self {
            uploaded: summary.uploaded as u64,
            verified: summary.verified as u64,
            interrupted: summary.interrupted as u64,
            failed: summary.failed as u64,
            cancelled: summary.cancelled as u64,
        }
    }
}

#[derive(Debug, PartialEq, Eq, uniffi::Record)]
pub struct FfiHashResult {
    pub sha256_hex: String,
    pub size: u64,
}

#[derive(Debug, PartialEq, Eq, uniffi::Record)]
pub struct FfiExternalCandidate {
    pub job_id: String,
    pub generation: i64,
}

#[derive(Debug, PartialEq, Eq, uniffi::Record)]
pub struct FfiTransferPlan {
    pub url: String,
    pub method: String,
    pub headers: HashMap<String, String>,
    pub claim_generation: i64,
}

#[derive(Debug, PartialEq, Eq, uniffi::Record)]
pub struct FfiDirectoryEntry {
    pub href: String,
    pub path: String,
    pub name: String,
    pub directory: bool,
    pub bytes: Option<u64>,
    pub modified_at: Option<i64>,
}

#[derive(Debug, PartialEq, Eq, uniffi::Record)]
pub struct FfiDirectoryListing {
    pub entries: Vec<FfiDirectoryEntry>,
    pub skipped_invalid: u64,
    pub truncated: bool,
}

#[derive(Debug, PartialEq, Eq, uniffi::Record)]
pub struct FfiWorkspaceItem {
    pub id: String,
    pub source_id: String,
    pub source_locator: Option<String>,
    pub path: String,
    pub bytes: u64,
    pub verified_at: Option<i64>,
}

impl From<TransferPlan> for FfiTransferPlan {
    fn from(plan: TransferPlan) -> Self {
        Self {
            url: plan.url.into(),
            method: plan.method.into(),
            headers: plan
                .headers
                .into_iter()
                .map(|(name, value)| (name.into(), value))
                .collect(),
            claim_generation: plan.claim_generation,
        }
    }
}

#[derive(Debug, uniffi::Enum)]
pub enum FfiExternalOutcome {
    Http { status: u16, etag: Option<String> },
    Redirected,
}

#[derive(Debug, PartialEq, Eq, uniffi::Enum)]
pub enum FfiRestoreOutcome {
    Restored,
    RestoredFromQuarantine,
    AlreadyPresent,
}

#[derive(Debug, PartialEq, Eq, uniffi::Record)]
pub struct FfiRestoredItem {
    pub item_id: String,
    pub outcome: FfiRestoreOutcome,
}

#[derive(Debug, PartialEq, Eq, uniffi::Record)]
pub struct FfiRestoreSummary {
    pub restored: u64,
    pub already_present: u64,
    pub item_outcomes: Vec<FfiRestoredItem>,
}

impl From<RestoreSummary> for FfiRestoreSummary {
    fn from(summary: RestoreSummary) -> Self {
        Self {
            restored: summary.restored as u64,
            already_present: summary.already_present as u64,
            item_outcomes: summary
                .item_outcomes
                .into_iter()
                .map(|(id, outcome)| FfiRestoredItem {
                    item_id: id.to_string(),
                    outcome: match outcome {
                        RestoreOutcome::Restored => FfiRestoreOutcome::Restored,
                        RestoreOutcome::RestoredFromQuarantine => {
                            FfiRestoreOutcome::RestoredFromQuarantine
                        }
                        RestoreOutcome::AlreadyPresent => FfiRestoreOutcome::AlreadyPresent,
                    },
                })
                .collect(),
        }
    }
}
