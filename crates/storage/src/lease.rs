use std::fs::{File, OpenOptions, TryLockError};

use rusqlite::{Connection, params};
use uuid::Uuid;

use crate::{Store, StoreError};

#[derive(Debug)]
pub(crate) struct Lease {
    owner: Uuid,
    generation: i64,
    // In-memory databases have a single private connection.
    _lock: Option<File>,
}

impl Store {
    pub fn acquire_engine_lease(&mut self, owner: Uuid) -> Result<(), StoreError> {
        if let Some(lease) = &self.lease {
            if lease.owner == owner {
                return check_lease(&self.conn, Some(lease));
            }
            return Err(StoreError::LeaseBusy);
        }
        let lock = if let Some(path) = &self.database_path {
            let mut lock_path = path.as_os_str().to_owned();
            lock_path.push(".engine.lock");
            let file = OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .open(lock_path)
                .map_err(|error| StoreError::LeaseFile(error.kind()))?;
            match file.try_lock() {
                Ok(()) => Some(file),
                Err(TryLockError::WouldBlock) => return Err(StoreError::LeaseBusy),
                Err(TryLockError::Error(error)) => return Err(StoreError::LeaseFile(error.kind())),
            }
        } else {
            None
        };
        let generation = self.conn.query_row(
            "UPDATE engine_lease SET owner_id = ?1, generation = generation + 1
             WHERE id = 1 RETURNING generation",
            [owner.to_string()],
            |row| row.get(0),
        )?;
        self.lease = Some(Lease {
            owner,
            generation,
            _lock: lock,
        });
        Ok(())
    }

    pub fn ensure_engine_lease(&self) -> Result<(), StoreError> {
        check_lease(
            &self.conn,
            Some(self.lease.as_ref().ok_or(StoreError::LeaseLost)?),
        )
    }
}

pub(crate) fn check_lease(conn: &Connection, lease: Option<&Lease>) -> Result<(), StoreError> {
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
