use opennas_core::{ErrorKind, state::BackupState};
use rusqlite::{Error as SqlError, ErrorCode, ffi};

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("invalid backup state transition from {from:?} to {to:?}")]
    InvalidTransition { from: BackupState, to: BackupState },
    #[error("item state changed (current state: {actual:?})")]
    Conflict { actual: Option<BackupState> },
    #[error("another backup engine holds the store lease")]
    LeaseBusy,
    #[error("the backup engine lock file could not be opened or locked ({0:?})")]
    LeaseFile(std::io::ErrorKind),
    #[error("the backup engine does not hold the store lock")]
    LeaseLost,
    #[error("the backup store belongs to a different destination")]
    DestinationMismatch,
    #[error("a live item already targets that remote path")]
    RemotePathConflict,
    #[error("this item ID or source version already exists")]
    DuplicateItem,
    #[error("transition requires {0}")]
    MissingFact(&'static str),
    #[error("verification hash differs from the local hash")]
    HashMismatch,
    #[error("invalid storage input: {0}")]
    InvalidInput(&'static str),
    #[error("database schema version {found} exceeds supported version {supported}")]
    NewerSchema { found: i64, supported: i64 },
    #[error("unrecognized or incomplete database schema")]
    InvalidSchema,
    #[error("database integrity check failed or a stored value is invalid")]
    Corrupt,
    #[error("database could not enable WAL journaling")]
    WalUnavailable,
    #[error("SQLite operation failed ({0:?})")]
    Database(ErrorCode),
}

impl StoreError {
    /// Whether the database may be fine and only can't be used right now.
    pub fn is_temporary(&self) -> bool {
        matches!(self.kind(), ErrorKind::Transient | ErrorKind::StorageFull)
    }

    pub fn kind(&self) -> ErrorKind {
        match self {
            Self::Conflict { .. }
            | Self::RemotePathConflict
            | Self::DuplicateItem
            | Self::LeaseBusy
            | Self::LeaseLost => ErrorKind::Conflict,
            Self::InvalidTransition { .. } | Self::MissingFact(_) | Self::InvalidInput(_) => {
                ErrorKind::InvalidInput
            }
            Self::HashMismatch => ErrorKind::Integrity,
            Self::Database(ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked) => {
                ErrorKind::Transient
            }
            Self::Database(ErrorCode::DiskFull) => ErrorKind::StorageFull,
            _ => ErrorKind::Permanent,
        }
    }
}

impl From<SqlError> for StoreError {
    fn from(error: SqlError) -> Self {
        // SQLite diagnostics can contain local paths and other stored values.
        match error {
            SqlError::SqliteFailure(err, message) => match err.extended_code {
                ffi::SQLITE_CONSTRAINT_CHECK => check_error(message.as_deref()),
                ffi::SQLITE_CONSTRAINT_UNIQUE
                    if message.as_deref()
                        == Some("UNIQUE constraint failed: items.remote_path") =>
                {
                    Self::RemotePathConflict
                }
                ffi::SQLITE_CONSTRAINT_UNIQUE | ffi::SQLITE_CONSTRAINT_PRIMARYKEY => {
                    Self::DuplicateItem
                }
                _ if matches!(
                    err.code,
                    ErrorCode::DatabaseCorrupt | ErrorCode::NotADatabase
                ) =>
                {
                    Self::Corrupt
                }
                _ => Self::Database(err.code),
            },
            SqlError::FromSqlConversionFailure(..)
            | SqlError::InvalidColumnType(..)
            | SqlError::IntegralValueOutOfRange(..)
            | SqlError::QueryReturnedNoRows => Self::Corrupt,
            _ => Self::Database(ErrorCode::Unknown),
        }
    }
}

fn check_error(message: Option<&str>) -> StoreError {
    let fact = match message.and_then(|message| message.strip_prefix("CHECK constraint failed: ")) {
        Some("local_sha256_required") => "local_sha256",
        Some("remote_path_required") => "remote_path",
        Some("executor_required") => "executor",
        Some("claimed_at_required") => "claimed_at",
        Some("temp_path_required") => "temp_path",
        Some("external_job_id_required") => "external_job_id",
        Some("last_error_kind_required") => "last_error_kind",
        Some("next_attempt_at_required") => "next_attempt_at",
        Some("uploaded_at_required") => "uploaded_at",
        Some("verified_at_required") => "verified_at",
        Some("verified_sha256_required") => "verified_sha256",
        Some("last_error_message_required") => "last_error_message",
        Some("verified_hash_matches") => return StoreError::HashMismatch,
        _ => return StoreError::Database(ErrorCode::ConstraintViolation),
    };
    StoreError::MissingFact(fact)
}
