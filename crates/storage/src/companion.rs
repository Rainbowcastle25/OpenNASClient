use opennas_core::ContentHash;
use rusqlite::{OptionalExtension, params};
use uuid::Uuid;

use crate::{Store, StoreError};

/// What an account knows about the companion it was linked to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Companion {
    /// Unknown for accounts linked before this was recorded.
    pub id: Option<Uuid>,
    /// SHA-256 of the TLS certificate the account is pinned to.
    pub pin: ContentHash,
}

impl Store {
    pub fn companion(&self) -> Result<Option<Companion>, StoreError> {
        let (id, pin): (Option<String>, Option<String>) = self.conn.query_row(
            "SELECT companion_id, companion_pin FROM store_identity WHERE id = 1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        let Some(pin) = pin else { return Ok(None) };
        Ok(Some(Companion {
            id: id
                .map(|id| id.parse().map_err(|_| StoreError::Corrupt))
                .transpose()?,
            pin: pin.parse().map_err(|_| StoreError::Corrupt)?,
        }))
    }

    /// Remembers the companion behind this account. An unknown ID never replaces a known one.
    pub fn record_companion(&self, companion: Companion) -> Result<(), StoreError> {
        self.conn.execute(
            "UPDATE store_identity SET companion_id = coalesce(?1, companion_id), companion_pin = ?2
             WHERE id = 1",
            params![
                companion.id.map(|id| id.to_string()),
                companion.pin.to_string()
            ],
        )?;
        Ok(())
    }

    /// The user's answer about an earlier account, if they gave one.
    pub fn earlier_link(&self, account: ContentHash) -> Result<Option<bool>, StoreError> {
        Ok(self
            .conn
            .query_row(
                "SELECT same_companion FROM earlier_links WHERE account = ?1",
                [account.to_string()],
                |row| row.get(0),
            )
            .optional()?)
    }

    pub fn record_earlier_link(
        &self,
        account: ContentHash,
        same_companion: bool,
    ) -> Result<(), StoreError> {
        self.conn.execute(
            "INSERT INTO earlier_links (account, same_companion) VALUES (?1, ?2)
             ON CONFLICT (account) DO UPDATE SET same_companion = excluded.same_companion",
            params![account.to_string(), same_companion],
        )?;
        Ok(())
    }

    /// Remembers that the user was told about a damaged earlier account. Returns
    /// whether this is the first time.
    pub fn report_damage(&self, account: ContentHash) -> Result<bool, StoreError> {
        Ok(self.conn.execute(
            "INSERT OR IGNORE INTO reported_damage (account) VALUES (?1)",
            [account.to_string()],
        )? == 1)
    }
}
