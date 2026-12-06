use rusqlite::{Connection, OptionalExtension, params};
use time::{Duration, OffsetDateTime};
use uuid::Uuid;

use crate::{Store, StoreError, item::timestamp};

const LEASE_TIMEOUT: Duration = Duration::minutes(2);

#[derive(Debug, Clone, Copy)]
pub(crate) struct Lease {
    owner: Uuid,
    generation: i64,
}

impl Store {
    pub fn acquire_engine_lease(
        &mut self,
        owner: Uuid,
        now: OffsetDateTime,
    ) -> Result<(), StoreError> {
        let generation = self
            .conn
            .query_row(
                "UPDATE engine_lease
             SET owner_id = ?1, generation = generation + 1, heartbeat_at = ?2
             WHERE id = 1 AND (owner_id IS NULL OR heartbeat_at < ?3)
             RETURNING generation",
                params![
                    owner.to_string(),
                    timestamp(now)?,
                    timestamp(now - LEASE_TIMEOUT)?
                ],
                |row| row.get(0),
            )
            .optional()?
            .ok_or(StoreError::LeaseBusy)?;
        self.lease = Some(Lease { owner, generation });
        Ok(())
    }

    pub fn renew_engine_lease(&self, now: OffsetDateTime) -> Result<(), StoreError> {
        let lease = self.lease.ok_or(StoreError::LeaseLost)?;
        let changed = self.conn.execute(
            "UPDATE engine_lease SET heartbeat_at = max(heartbeat_at, ?3)
             WHERE id = 1 AND owner_id = ?1 AND generation = ?2",
            params![lease.owner.to_string(), lease.generation, timestamp(now)?],
        )?;
        if changed != 1 {
            return Err(StoreError::LeaseLost);
        }
        Ok(())
    }

    pub fn ensure_engine_lease(&self) -> Result<(), StoreError> {
        check_lease(&self.conn, Some(self.lease.ok_or(StoreError::LeaseLost)?))
    }

    pub fn release_engine_lease(&mut self) -> Result<(), StoreError> {
        if let Some(lease) = self.lease.take() {
            self.conn.execute(
                "UPDATE engine_lease SET owner_id = NULL, heartbeat_at = NULL
                 WHERE id = 1 AND owner_id = ?1 AND generation = ?2",
                params![lease.owner.to_string(), lease.generation],
            )?;
        }
        Ok(())
    }
}

pub(crate) fn check_lease(conn: &Connection, lease: Option<Lease>) -> Result<(), StoreError> {
    if let Some(lease) = lease {
        let current: bool = conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM engine_lease WHERE id = 1 AND owner_id = ?1 AND generation = ?2)",
            params![lease.owner.to_string(), lease.generation], |row| row.get(0),
        )?;
        if !current {
            return Err(StoreError::LeaseLost);
        }
    }
    Ok(())
}
