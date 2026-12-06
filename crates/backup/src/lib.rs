//! Backup coordination, deterministic retry and backoff, cancellation, crash
//! recovery, conflict resolution, read-after-write verification, restore, and
//! reconciliation for external executors. UI and OS integrations live in the
//! app layers.

#![forbid(unsafe_code)]

// Keep the Gate A dependency in the build graph until backup types use it.
use opennas_core as _;
