use std::time::Duration;

use rusqlite::{Connection, Transaction, TransactionBehavior};

use crate::StoreError;

pub(crate) const SCHEMA_VERSION: i64 = 9;
const MIGRATIONS: &[&str] = &[
    include_str!("schema_v1.sql"),
    include_str!("schema_v2.sql"),
    include_str!("schema_v3.sql"),
    include_str!("schema_v4.sql"),
    include_str!("schema_v5.sql"),
    include_str!("schema_v6.sql"),
    include_str!("schema_v7.sql"),
    include_str!("schema_v8.sql"),
    include_str!("schema_v9.sql"),
];

pub(crate) fn initialize(conn: &mut Connection, in_memory: bool) -> Result<(), StoreError> {
    conn.busy_timeout(Duration::from_secs(5))?;
    conn.execute_batch(
        "PRAGMA synchronous = FULL;
         PRAGMA foreign_keys = ON;
         PRAGMA recursive_triggers = ON;",
    )?;

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let version = schema_version(&tx)?;
    if version > SCHEMA_VERSION {
        return Err(StoreError::NewerSchema {
            found: version,
            supported: SCHEMA_VERSION,
        });
    }

    {
        let mut check = tx.prepare("PRAGMA quick_check")?;
        let mut rows = check.query([])?;
        let first = rows.next()?.ok_or(StoreError::Corrupt)?;
        if first.get::<_, String>(0)? != "ok" || rows.next()?.is_some() {
            return Err(StoreError::Corrupt);
        }
    }

    // Each version has its own transaction. Reading the version under the
    // writer lock also serializes concurrent opens of a new database.
    if version == SCHEMA_VERSION {
        validate_schema(&tx)?;
        tx.commit()?;
    } else {
        migrate(tx, version)?;
        for version in version + 1..SCHEMA_VERSION {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let current = schema_version(&tx)?;
            if current == version {
                migrate(tx, current)?;
            } else if current > SCHEMA_VERSION {
                return Err(StoreError::NewerSchema {
                    found: current,
                    supported: SCHEMA_VERSION,
                });
            } else if current < version {
                return Err(StoreError::InvalidSchema);
            }
        }
    }

    // In-memory databases support only MEMORY journaling.
    if !in_memory {
        let mode: String = conn.query_row("PRAGMA journal_mode = WAL", [], |row| row.get(0))?;
        if !mode.eq_ignore_ascii_case("wal") {
            return Err(StoreError::WalUnavailable);
        }
    }
    Ok(())
}

fn schema_version(tx: &Transaction<'_>) -> Result<i64, StoreError> {
    let has_version: bool = tx.query_row(
        "SELECT EXISTS (
            SELECT 1 FROM sqlite_schema WHERE type = 'table' AND name = 'schema_version'
        )",
        [],
        |row| row.get(0),
    )?;
    if !has_version {
        let has_objects: bool = tx.query_row(
            "SELECT EXISTS (
                SELECT 1 FROM sqlite_schema WHERE name NOT GLOB 'sqlite_*'
            )",
            [],
            |row| row.get(0),
        )?;
        return if has_objects {
            Err(StoreError::InvalidSchema)
        } else {
            Ok(0)
        };
    }

    let mut stmt = tx.prepare("SELECT version FROM schema_version")?;
    let mut rows = stmt.query([])?;
    let version: i64 = rows.next()?.ok_or(StoreError::InvalidSchema)?.get(0)?;
    if version < 1 || rows.next()?.is_some() {
        return Err(StoreError::InvalidSchema);
    }
    Ok(version)
}

fn migrate(tx: Transaction<'_>, version: i64) -> Result<(), StoreError> {
    let migration = usize::try_from(version)
        .ok()
        .and_then(|index| MIGRATIONS.get(index))
        .ok_or(StoreError::InvalidSchema)?;
    tx.execute_batch(migration)?;
    tx.execute("DELETE FROM schema_version", [])?;
    tx.execute(
        "INSERT INTO schema_version (version) VALUES (?1)",
        [version + 1],
    )?;
    if version == 2 {
        tx.execute(
            "INSERT INTO store_identity (id, device_id) VALUES (1, ?1)",
            [uuid::Uuid::new_v4().to_string()],
        )?;
    }
    if version + 1 == SCHEMA_VERSION {
        validate_schema(&tx)?;
    }
    tx.commit()?;
    Ok(())
}

fn validate_schema(tx: &Transaction<'_>) -> Result<(), StoreError> {
    let objects: u32 = tx.query_row(
        "SELECT count(*) FROM sqlite_schema WHERE
            (type = 'table' AND name IN ('items', 'item_events', 'queue_state', 'external_jobs', 'store_identity', 'engine_lease', 'temp_cleanup', 'earlier_links', 'reported_damage'))
            OR (type = 'index' AND name IN ('items_live_remote_path', 'items_state_created', 'items_live_temp_path'))
            OR (type = 'trigger' AND name IN ('item_events_no_update', 'item_events_no_delete'))",
        [],
        |row| row.get(0),
    )?;
    let queue_row: bool = tx.query_row(
        "SELECT EXISTS (SELECT 1 FROM queue_state WHERE id = 1)
             AND EXISTS (SELECT 1 FROM store_identity WHERE id = 1)
             AND EXISTS (SELECT 1 FROM engine_lease WHERE id = 1)",
        [],
        |row| row.get(0),
    )?;
    if objects != 14 || !queue_row {
        return Err(StoreError::InvalidSchema);
    }
    Ok(())
}
