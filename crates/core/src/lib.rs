//! Backup state and shared domain types: transfer IDs, content hashes and
//! streaming hashing, validated remote paths, local source descriptors, error
//! classes, and configuration. I/O is limited to reading streams for hashing.

#![forbid(unsafe_code)]

pub mod config;
pub mod error;
pub mod hash;
pub mod pairing;
pub mod path;
pub mod retry;
pub mod secret;
pub mod state;
pub mod time;

pub use config::{ConfigError, ServerConfig, TrustConfig};
pub use error::ErrorKind;
#[cfg(feature = "tokio")]
pub use hash::hash_async_reader;
pub use hash::{ContentHash, ContentHashError, StreamingHasher, hash_reader};
pub use pairing::{
    ClaimRequest, ClaimResponse, CompanionInfo, Compatibility, DeviceSecret, MIN_COMPANION_VERSION,
    PAIRING_PROTOCOL_VERSION, PairingError, PairingLink, PairingToken, Platform, Version,
    compatibility, device_label, display_text,
};
pub use path::{PathError, PathSegment, RemotePath};
pub use retry::{JitterRng, RandomJitter, RetryPolicy, ZeroJitter};
pub use secret::{Credentials, Secret};
#[cfg(feature = "test-util")]
pub use time::ManualClock;
pub use time::{Clock, SystemClock};
