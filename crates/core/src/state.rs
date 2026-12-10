/// Durable state of one backup item.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BackupState {
    Discovered,
    Queued,
    Transferring,
    Interrupted,
    Uploaded,
    Verifying,
    Verified,
    Failed,
    Cancelled,
}

impl BackupState {
    pub const ALL: [BackupState; 9] = [
        Self::Discovered,
        Self::Queued,
        Self::Transferring,
        Self::Interrupted,
        Self::Uploaded,
        Self::Verifying,
        Self::Verified,
        Self::Failed,
        Self::Cancelled,
    ];

    /// Checks the state pair. Callers enforce the conditions for each edge.
    #[allow(clippy::match_like_matches_macro)]
    pub fn can_transition_to(self, to: BackupState) -> bool {
        match (self, to) {
            (Self::Discovered, Self::Queued)
            | (Self::Discovered, Self::Failed)
            | (Self::Discovered, Self::Cancelled)
            | (Self::Queued, Self::Transferring)
            | (Self::Queued, Self::Verifying)
            | (Self::Queued, Self::Cancelled)
            | (Self::Transferring, Self::Uploaded)
            | (Self::Transferring, Self::Interrupted)
            | (Self::Transferring, Self::Failed)
            | (Self::Transferring, Self::Cancelled)
            | (Self::Interrupted, Self::Queued)
            | (Self::Interrupted, Self::Failed)
            | (Self::Interrupted, Self::Cancelled)
            | (Self::Uploaded, Self::Verifying)
            | (Self::Verifying, Self::Verified)
            | (Self::Verifying, Self::Uploaded)
            | (Self::Verifying, Self::Queued)
            | (Self::Verifying, Self::Failed)
            | (Self::Failed, Self::Queued)
            | (Self::Cancelled, Self::Queued) => true,
            _ => false,
        }
    }

    pub fn transition(self, to: BackupState) -> Result<BackupState, StateError> {
        if self.can_transition_to(to) {
            Ok(to)
        } else {
            Err(StateError::InvalidTransition { from: self, to })
        }
    }

    pub fn is_backed_up(self) -> bool {
        self == Self::Verified
    }

    /// Stable name used in the database.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Discovered => "discovered",
            Self::Queued => "queued",
            Self::Transferring => "transferring",
            Self::Interrupted => "interrupted",
            Self::Uploaded => "uploaded",
            Self::Verifying => "verifying",
            Self::Verified => "verified",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }

    pub fn from_db_str(s: &str) -> Result<BackupState, StateError> {
        Self::ALL
            .into_iter()
            .find(|state| state.as_str() == s)
            .ok_or_else(|| StateError::Unknown(s.to_owned()))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum StateError {
    #[error("invalid backup state transition from {from:?} to {to:?}")]
    InvalidTransition { from: BackupState, to: BackupState },
    #[error("unknown backup state {0:?}")]
    Unknown(String),
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::{BackupState, BackupState::*, StateError};

    #[test]
    fn checks_all_transition_pairs() {
        let valid: [(BackupState, BackupState); 20] = [
            (Discovered, Queued),
            (Discovered, Failed),
            (Discovered, Cancelled),
            (Queued, Transferring),
            (Queued, Verifying),
            (Queued, Cancelled),
            (Transferring, Uploaded),
            (Transferring, Interrupted),
            (Transferring, Failed),
            (Transferring, Cancelled),
            (Interrupted, Queued),
            (Interrupted, Failed),
            (Interrupted, Cancelled),
            (Uploaded, Verifying),
            (Verifying, Verified),
            (Verifying, Uploaded),
            (Verifying, Queued),
            (Verifying, Failed),
            (Failed, Queued),
            (Cancelled, Queued),
        ];

        let mut valid_count = 0;
        for from in BackupState::ALL {
            for to in BackupState::ALL {
                let allowed = valid.contains(&(from, to));
                valid_count += usize::from(allowed);
                assert_eq!(from.can_transition_to(to), allowed, "{from:?} -> {to:?}");
                let expected = if allowed {
                    Ok(to)
                } else {
                    Err(StateError::InvalidTransition { from, to })
                };
                assert_eq!(from.transition(to), expected);
            }
        }
        assert_eq!(valid_count, valid.len());
    }

    #[test]
    fn database_names_round_trip() {
        for state in BackupState::ALL {
            assert_eq!(BackupState::from_db_str(state.as_str()), Ok(state));
        }
    }

    #[test]
    fn rejects_unknown_database_name() {
        assert_eq!(
            BackupState::from_db_str("unknown"),
            Err(StateError::Unknown("unknown".to_owned()))
        );
    }

    #[test]
    fn only_verified_counts_as_backed_up() {
        for state in BackupState::ALL {
            assert_eq!(state.is_backed_up(), state == Verified);
        }
    }

    #[test]
    fn verified_is_terminal() {
        for to in BackupState::ALL {
            assert!(!Verified.can_transition_to(to));
        }
    }

    #[test]
    fn json_uses_database_names() {
        for state in BackupState::ALL {
            let json = serde_json::to_string(&state).unwrap();
            assert_eq!(json, format!("\"{}\"", state.as_str()));
            assert_eq!(serde_json::from_str::<BackupState>(&json).unwrap(), state);
        }
    }
}
