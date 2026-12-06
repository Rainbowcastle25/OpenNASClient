//! Backup state and shared domain types: transfer IDs, content hashes and
//! streaming hashing, validated remote paths, local source descriptors, error
//! classes, and configuration. I/O is limited to reading streams for hashing.

#![forbid(unsafe_code)]

pub mod state;
