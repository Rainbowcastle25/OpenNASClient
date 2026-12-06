//! The transport interface and WebDAV over HTTPS, including conditional
//! requests, streaming transfers, owned-object deletion, bounded multistatus
//! parsing, and TLS trust configuration. State and backup policy live above
//! this crate.

#![forbid(unsafe_code)]

// Keep the Gate A dependency in the build graph until protocol types use it.
use opennas_core as _;
