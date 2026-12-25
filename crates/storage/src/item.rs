use opennas_core::{ContentHash, ErrorKind, RemotePath, state::BackupState};
use rusqlite::{Row, types::Type};
use time::{OffsetDateTime, UtcOffset, macros::format_description};
use uuid::Uuid;

use crate::StoreError;

pub(crate) const ITEM_COLUMNS: &str = "id, source_kind, source_id, source_locator, source_size, source_mtime,
    local_sha256, remote_path, state, executor, attempt, temp_path, external_job_id, external_submitted,
    owned_remote, etag, last_error_kind, last_error_message, next_attempt_at, claimed_at,
    uploaded_at, verified_at, verified_sha256, created_at, updated_at,
    original_remote_path, conflict_index, final_etag, orphaned_corrupt_path,
    claim_generation, final_write_pending, needs_rescan, quarantine_intent_path,
    quarantine_path, quarantine_sha256, cleanup_failures,
    temp_etag, rescan_due_at, rescan_failures";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Executor {
    Engine,
    External,
}

impl Executor {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Engine => "engine",
            Self::External => "external",
        }
    }

    fn parse(value: &str) -> Option<Self> {
        match value {
            "engine" => Some(Self::Engine),
            "external" => Some(Self::External),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub enum ClaimExecutor<'a> {
    Engine,
    /// One already-created OS job can be associated with one item.
    External {
        item_id: Uuid,
        job_id: &'a str,
    },
}

/// A job-scoped outcome reported by the OS executor.
#[derive(Debug)]
pub enum ExternalOutcome {
    Uploaded(TransitionPatch),
    Duplicate {
        at: OffsetDateTime,
        etag: Option<String>,
    },
    Error {
        patch: TransitionPatch,
        conflict_paths: Option<Vec<(u32, RemotePath)>>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewItem {
    pub id: Uuid,
    pub source_kind: String,
    pub source_id: String,
    pub source_locator: Option<String>,
    pub source_size: u64,
    pub source_mtime: OffsetDateTime,
    pub created_at: OffsetDateTime,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ItemRecord {
    pub id: Uuid,
    pub source_kind: String,
    pub source_id: String,
    pub source_locator: Option<String>,
    pub source_size: u64,
    pub source_mtime: OffsetDateTime,
    pub local_sha256: Option<ContentHash>,
    pub remote_path: Option<RemotePath>,
    pub original_remote_path: Option<RemotePath>,
    pub conflict_index: u32,
    pub state: BackupState,
    pub executor: Option<Executor>,
    pub attempt: u32,
    pub temp_path: Option<RemotePath>,
    pub temp_etag: Option<String>,
    pub external_job_id: Option<String>,
    pub external_submitted: bool,
    pub owned_remote: bool,
    pub etag: Option<String>,
    pub final_etag: Option<String>,
    pub orphaned_corrupt_path: Option<RemotePath>,
    pub claim_generation: i64,
    pub final_write_pending: bool,
    pub needs_rescan: bool,
    pub rescan_due_at: Option<OffsetDateTime>,
    pub rescan_failures: u32,
    pub quarantine_intent_path: Option<RemotePath>,
    pub quarantine_path: Option<RemotePath>,
    pub quarantine_sha256: Option<ContentHash>,
    pub cleanup_failures: u32,
    pub last_error_kind: Option<ErrorKind>,
    pub last_error_message: Option<SanitizedErrorMessage>,
    pub next_attempt_at: Option<OffsetDateTime>,
    pub claimed_at: Option<OffsetDateTime>,
    pub uploaded_at: Option<OffsetDateTime>,
    pub verified_at: Option<OffsetDateTime>,
    pub verified_sha256: Option<ContentHash>,
    pub created_at: OffsetDateTime,
    pub updated_at: OffsetDateTime,
}

/// A local file's source ID is its root and its relative path, separated by a
/// NUL, which no path contains. A verified record is final, so when a file is
/// deleted from the NAS and the user adds it again, the new record gets a further
/// NUL and a number. Each version of a source keeps its own unique ID that way.
pub fn split_file_source(source_id: &str) -> Option<(&str, &str)> {
    let (root, rest) = source_id.split_once('\0')?;
    Some((root, rest.split_once('\0').map_or(rest, |(path, _)| path)))
}

/// How often this source version was added after an earlier backup went missing.
fn repeats(source_id: &str) -> u32 {
    source_id
        .splitn(3, '\0')
        .nth(2)
        .and_then(|count| count.parse().ok())
        .unwrap_or(0)
}

impl ItemRecord {
    /// The source ID without its repeat number. Every record of one local file has
    /// this in common, in any account.
    pub fn first_source_id(&self) -> String {
        match split_file_source(&self.source_id) {
            Some((root, path)) if self.source_kind == "file" => format!("{root}\0{path}"),
            _ => self.source_id.clone(),
        }
    }

    /// The source ID for backing this same file version up once more.
    pub fn next_source_id(&self) -> Option<String> {
        let (root, path) = split_file_source(&self.source_id)?;
        let next = repeats(&self.source_id).checked_add(1)?;
        Some(format!("{root}\0{path}\0{next}"))
    }

    /// Its repeat number. Within one account, a higher one was added later.
    pub fn repeats(&self) -> u32 {
        repeats(&self.source_id)
    }

    /// Whether this item covers another copy of the same content: it is still on
    /// its way, or it was verified on the NAS after the other one was added. An
    /// older backup may have been deleted from the NAS since.
    pub fn stands_in_for(&self, other: &Self) -> bool {
        match self.state {
            BackupState::Failed | BackupState::Cancelled => false,
            BackupState::Verified => self.verified_at >= Some(other.created_at),
            _ => true,
        }
    }

    /// Whether the file changed on the device after this version was recorded, and
    /// the rescan has since handed it over to a newer version. This one can never
    /// upload again, because its bytes are gone.
    pub fn is_replaced_version(&self) -> bool {
        self.state == BackupState::Failed
            && self.last_error_kind == Some(ErrorKind::SourceChanged)
            && !self.needs_rescan
            && self.source_kind == "file"
    }

    pub(crate) fn from_row(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            id: required(row, "id", |s| s.parse().ok())?,
            source_kind: row.get("source_kind")?,
            source_id: row.get("source_id")?,
            source_locator: row.get("source_locator")?,
            source_size: read_size(row)?,
            source_mtime: required(row, "source_mtime", parse_time)?,
            local_sha256: optional(row, "local_sha256", |s| s.parse().ok())?,
            remote_path: optional(row, "remote_path", parse_path)?,
            original_remote_path: optional(row, "original_remote_path", parse_path)?,
            conflict_index: row.get("conflict_index")?,
            state: required(row, "state", |s| BackupState::from_db_str(s).ok())?,
            executor: optional(row, "executor", Executor::parse)?,
            attempt: row.get("attempt")?,
            temp_path: optional(row, "temp_path", |s| parse_path(s).filter(is_temp_path))?,
            temp_etag: row.get("temp_etag")?,
            external_job_id: row.get("external_job_id")?,
            external_submitted: row.get("external_submitted")?,
            owned_remote: row.get("owned_remote")?,
            etag: row.get("etag")?,
            final_etag: row.get("final_etag")?,
            orphaned_corrupt_path: optional(row, "orphaned_corrupt_path", parse_path)?,
            claim_generation: row.get("claim_generation")?,
            final_write_pending: row.get("final_write_pending")?,
            needs_rescan: row.get("needs_rescan")?,
            rescan_due_at: optional(row, "rescan_due_at", parse_time)?,
            rescan_failures: row.get("rescan_failures")?,
            quarantine_intent_path: optional(row, "quarantine_intent_path", parse_path)?,
            quarantine_path: optional(row, "quarantine_path", parse_path)?,
            quarantine_sha256: optional(row, "quarantine_sha256", |s| s.parse().ok())?,
            cleanup_failures: row.get("cleanup_failures")?,
            last_error_kind: optional(row, "last_error_kind", parse_error_kind)?,
            last_error_message: row.get("last_error_message").map(|s: Option<String>| {
                s.map(|message| SanitizedErrorMessage::from_safe_text(&message))
            })?,
            next_attempt_at: optional(row, "next_attempt_at", parse_time)?,
            claimed_at: optional(row, "claimed_at", parse_time)?,
            uploaded_at: optional(row, "uploaded_at", parse_time)?,
            verified_at: optional(row, "verified_at", parse_time)?,
            verified_sha256: optional(row, "verified_sha256", |s| s.parse().ok())?,
            created_at: required(row, "created_at", parse_time)?,
            updated_at: required(row, "updated_at", parse_time)?,
        })
    }
}

/// Durable facts supplied with a state transition. The transition time also
/// timestamps claims, successful uploads and completed verification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransitionPatch {
    pub at: OffsetDateTime,
    /// The initial content hash, set when first queued.
    pub local_sha256: Option<ContentHash>,
    /// Final path to reserve when entering Queued.
    pub remote_path: Option<RemotePath>,
    /// The unsuffixed path and suffix index, saved with the reservation.
    pub original_remote_path: Option<RemotePath>,
    pub conflict_index: Option<u32>,
    pub executor: Option<Executor>,
    pub temp_path: Option<RemotePath>,
    pub external_job_id: Option<String>,
    pub etag: Option<String>,
    pub final_etag: Option<String>,
    pub orphaned_corrupt_path: Option<RemotePath>,
    pub refreshed_source: Option<(u64, OffsetDateTime)>,
    pub charge_integrity_attempt: bool,
    pub rescan_due_at: Option<OffsetDateTime>,
    pub rescan_failures: Option<u32>,
    pub last_error_kind: Option<ErrorKind>,
    pub last_error_message: Option<SanitizedErrorMessage>,
    pub next_attempt_at: Option<OffsetDateTime>,
    pub verified_sha256: Option<ContentHash>,
}

impl TransitionPatch {
    pub fn new(at: OffsetDateTime) -> Self {
        Self {
            at,
            local_sha256: None,
            remote_path: None,
            original_remote_path: None,
            conflict_index: None,
            executor: None,
            temp_path: None,
            external_job_id: None,
            etag: None,
            final_etag: None,
            orphaned_corrupt_path: None,
            refreshed_source: None,
            charge_integrity_attempt: false,
            rescan_due_at: None,
            rescan_failures: None,
            last_error_kind: None,
            last_error_message: None,
            next_attempt_at: None,
            verified_sha256: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SanitizedErrorMessage(String);

impl SanitizedErrorMessage {
    /// Use application-authored text that has already had secrets and raw
    /// external diagnostics removed. Control characters are dropped and the
    /// result is bounded to 512 Unicode scalar values.
    pub fn from_safe_text(message: &str) -> Self {
        Self(
            message
                .chars()
                .filter(|c| !c.is_control())
                .take(512)
                .collect(),
        )
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Page {
    pub limit: u32,
    pub offset: u32,
}

#[derive(Debug)]
pub struct TempCleanup {
    pub path: RemotePath,
    pub etag: Option<String>,
    pub failures: u32,
}

impl TempCleanup {
    pub(crate) fn from_row(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            path: required(row, "path", |s| parse_path(s).filter(is_temp_path))?,
            etag: row.get("etag")?,
            failures: row.get("failures")?,
        })
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct RecoveryReport {
    pub temp_paths: Vec<RemotePath>,
    pub external_interrupted: usize,
    pub verification_reset: usize,
}

// Fixed-width UTC preserves chronological order (including subsecond precision)
// when SQLite orders or compares the TEXT columns.
const TIMESTAMP: &[time::format_description::BorrowedFormatItem<'_>] = format_description!(
    "[year]-[month]-[day]T[hour]:[minute]:[second].[subsecond digits:9][offset_hour sign:mandatory]:[offset_minute]"
);

pub(crate) fn timestamp(value: OffsetDateTime) -> Result<String, StoreError> {
    let utc = value.to_offset(UtcOffset::UTC);
    if !(0..=9999).contains(&utc.year()) {
        return Err(StoreError::InvalidInput(
            "timestamp is outside years 0000–9999",
        ));
    }
    utc.format(TIMESTAMP)
        .map_err(|_| StoreError::InvalidInput("invalid timestamp"))
}

fn parse_time(value: &str) -> Option<OffsetDateTime> {
    let parsed = OffsetDateTime::parse(value, TIMESTAMP).ok()?;
    (timestamp(parsed).ok()?.as_str() == value).then_some(parsed)
}

fn parse_path(value: &str) -> Option<RemotePath> {
    let path = RemotePath::parse(value).ok()?;
    (path.to_string() == value).then_some(path)
}

pub(crate) fn is_temp_path(path: &RemotePath) -> bool {
    let parts = path.segments();
    match parts {
        [root, tmp, tail] if root.as_str() == ".opennas" && tmp.as_str() == "tmp" => {
            // Read v2 claims, which did not have a device namespace.
            is_temp_name(tail.as_str())
        }
        [root, tmp, device, tail] if root.as_str() == ".opennas" && tmp.as_str() == "tmp" => {
            is_canonical_uuid(device.as_str()) && is_temp_name(tail.as_str())
        }
        _ => false,
    }
}

fn is_temp_name(value: &str) -> bool {
    value.strip_suffix(".part").is_some_and(is_canonical_uuid)
}

fn is_canonical_uuid(value: &str) -> bool {
    value
        .parse::<Uuid>()
        .is_ok_and(|id| id.to_string() == value)
}

const ERROR_KINDS: [(ErrorKind, &str); 12] = [
    (ErrorKind::Transient, "transient"),
    (ErrorKind::AuthRequired, "auth_required"),
    (ErrorKind::Forbidden, "forbidden"),
    (ErrorKind::StorageFull, "storage_full"),
    (ErrorKind::Conflict, "conflict"),
    (ErrorKind::Integrity, "integrity"),
    (ErrorKind::SourceChanged, "source_changed"),
    (ErrorKind::NotFound, "not_found"),
    (ErrorKind::InvalidInput, "invalid_input"),
    (ErrorKind::Permanent, "permanent"),
    (ErrorKind::Cancelled, "cancelled"),
    (ErrorKind::CrashRecovery, "crash_recovery"),
];

pub(crate) fn error_kind_name(kind: ErrorKind) -> Result<&'static str, StoreError> {
    ERROR_KINDS
        .iter()
        .find_map(|&(stored, name)| (stored == kind).then_some(name))
        .ok_or(StoreError::InvalidInput("unrecognized error kind"))
}

pub(crate) fn parse_error_kind(value: &str) -> Option<ErrorKind> {
    ERROR_KINDS
        .iter()
        .find_map(|&(kind, name)| (name == value).then_some(kind))
}

fn optional<T>(
    row: &Row<'_>,
    name: &str,
    parse: impl FnOnce(&str) -> Option<T>,
) -> rusqlite::Result<Option<T>> {
    let index = row.as_ref().column_index(name)?;
    let raw: Option<String> = row.get(index)?;
    raw.as_deref()
        .map(|value| parse(value).ok_or_else(|| bad_value(index)))
        .transpose()
}

fn required<T>(
    row: &Row<'_>,
    name: &str,
    parse: impl FnOnce(&str) -> Option<T>,
) -> rusqlite::Result<T> {
    let index = row.as_ref().column_index(name)?;
    let raw: String = row.get(index)?;
    parse(&raw).ok_or_else(|| bad_value(index))
}

fn read_size(row: &Row<'_>) -> rusqlite::Result<u64> {
    let index = row.as_ref().column_index("source_size")?;
    let size: i64 = row.get(index)?;
    u64::try_from(size).map_err(|_| rusqlite::Error::IntegralValueOutOfRange(index, size))
}

fn bad_value(index: usize) -> rusqlite::Error {
    rusqlite::Error::FromSqlConversionFailure(
        index,
        Type::Text,
        std::io::Error::new(std::io::ErrorKind::InvalidData, "invalid stored value").into(),
    )
}
