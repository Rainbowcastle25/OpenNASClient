# ADR-0004: SQLite (rusqlite) for durable state

Status: Accepted (2026-12-06)

## Decision
- `rusqlite` with the `bundled` feature, so the SQLite version is the same on every platform, including iOS. It is synchronous and is called from a dedicated thread (`spawn_blocking` or an actor) instead of an async ORM. This avoids sqlx's compile-time DB requirement and keeps dependencies small.
- WAL mode with `synchronous = FULL` (durability over speed for state changes). `foreign_keys = ON`. A `busy_timeout` is set.
- Forward-only migrations embedded as SQL strings with a `schema_version` table. Each migration runs in one transaction.
- State transitions are compare-and-set (`UPDATE items SET state=?2 ... WHERE id=?1 AND state=?3`). Zero rows changed means `StateError::Conflict`.
- On iOS, the DB lives in the App Group container so the background-upload extension can read and append job outcomes. Cross-process access relies on SQLite file locking, and only short transactions are allowed (validated in Phase 3, Gate D risk).

## Consequences
- No async in the storage crate. The backup crate wraps it.
