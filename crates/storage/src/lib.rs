//! SQLite schema and forward-only migrations, transactional state transitions,
//! queue, recovery and reporting queries, and backup manifests. This crate
//! performs no network I/O.

#![forbid(unsafe_code)]

// Keep the Gate A dependency in the build graph until storage types use it.
use opennas_core as _;
