/// Backup engine classification for deciding whether to retry or pause.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorKind {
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

impl ErrorKind {
    /// Whether an interrupted item goes through ordinary retry backoff.
    pub const fn is_retryable(self) -> bool {
        matches!(self, Self::Transient | Self::CrashRecovery)
    }

    pub const fn pauses_queue(self) -> bool {
        matches!(self, Self::AuthRequired | Self::StorageFull)
    }

    /// Classifies an HTTP failure. Callers handle successful statuses before using this function.
    pub const fn from_http_status(status: u16) -> Self {
        match status {
            401 => Self::AuthRequired,
            403 => Self::Forbidden,
            409 | 412 => Self::Conflict,
            507 => Self::StorageFull,
            408 | 429 | 500..=599 => Self::Transient,
            _ => Self::Permanent,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::ErrorKind::{self, *};

    #[test]
    fn classifies_http_statuses() {
        for (status, expected) in [
            (301, Permanent),
            (400, Permanent),
            (401, AuthRequired),
            (403, Forbidden),
            (404, Permanent),
            (408, Transient),
            (409, Conflict),
            (412, Conflict),
            (422, Permanent),
            (429, Transient),
            (499, Permanent),
            (600, Permanent),
        ] {
            assert_eq!(ErrorKind::from_http_status(status), expected, "{status}");
        }
        for status in 500..=599 {
            let expected = if status == 507 {
                StorageFull
            } else {
                Transient
            };
            assert_eq!(ErrorKind::from_http_status(status), expected, "{status}");
        }
    }

    #[test]
    fn distinguishes_backoff_from_pausing_and_other_recovery() {
        for (kind, retries, pauses) in [
            (Transient, true, false),
            (AuthRequired, false, true),
            (Forbidden, false, false),
            (StorageFull, false, true),
            (Conflict, false, false),
            (Integrity, false, false),
            (SourceChanged, false, false),
            (NotFound, false, false),
            (InvalidInput, false, false),
            (Permanent, false, false),
            (Cancelled, false, false),
            (CrashRecovery, true, false),
        ] {
            assert_eq!(
                (kind.is_retryable(), kind.pauses_queue()),
                (retries, pauses),
                "{kind:?}"
            );
        }
    }
}
