# ADR-0010: UniFFI Swift bindings and the FFI credential boundary

Status: Accepted (2026-12-06)

## Decision
- `crates/mobile-bindings` (`opennas-mobile`) uses UniFFI proc-macros (no UDL). It builds as `staticlib` + `lib` for `aarch64-apple-ios` and `aarch64-apple-ios-sim`, packaged as an XCFramework by `scripts/build-ios-bindings.sh` (on macOS only). Swift sources are generated with `uniffi-bindgen` (a workspace bin target, version pinned to the `uniffi` crate version).
- **The unsafe exception:** this is the only crate that doesn't `forbid(unsafe_code)`. It sets `deny(unsafe_code)`, and the only `unsafe` comes from UniFFI's generated scaffolding (`uniffi::setup_scaffolding!`). First-party code in the crate may not contain `unsafe`. CI checks this with a grep that excludes macro-expanded code.
- **The FFI surface is a thin facade** over `opennas-backup::Engine`. It holds a Tokio runtime owned by the facade object. Async exports use UniFFI's async support. Errors become a flat `FfiError` enum (kind + sanitized message). It contains no backup logic.
- **Credentials:** Swift reads the Keychain and passes the password **into** Rust once per session (`open_session(config, username, password)`). Rust wraps it in `Secret<String>` immediately (zeroized on drop), and **never returns credentials or auth headers to Swift**. The external-executor `TransferPlan` carries no credentials, so Swift attaches the `Authorization` header itself from the Keychain. No file descriptors or OS handles cross the boundary. Local bytes for hashing cross as `Vec<u8>` chunks (`hasher_update`).
- The iOS extension uses a restricted facade (`ExternalReporter`) that can only `report_external_outcome`. It never takes the engine lock (ADR-0009 Amendment 1).

## Consequences
- Swift compilation and the XCFramework can only be verified on macOS (a hosted CI runner). Locally on Linux we can only verify Rust compilation for the host and Swift source generation.
