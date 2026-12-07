# iOS bindings

The `opennas-mobile` crate exports `MobileEngine`, `AssetHasher` and `ExternalReporter` through UniFFI. The app and extension use the same SQLite path in their shared container. Use an absolute database path and the same WebDAV collection and device label in both processes. The generated interfaces follow [ADR-0010](../decisions/0010-uniffi-bindings.md) and the [iOS upload strategy](../decisions/0005-ios-background-upload-feasibility.md).

The iOS app and extension must derive both the Keychain profile key and the SQLite filename from `sha256(normalized_url + "\n" + username)`, matching the desktop client. Use the validated, serialized HTTPS collection URL with a trailing slash and the username exactly as entered. Hash the UTF-8 bytes and use the hexadecimal digest. The iOS app calls `identifyNasAccount` so URL validation and serialization use the same Rust types as the desktop. Password rotation keeps the existing database. Two usernames for the same collection use separate databases.

## Build and generate

On macOS with Xcode and its iOS SDK, install the targets and run the build script from the workspace root.

```bash
rustup target add aarch64-apple-ios aarch64-apple-ios-sim
scripts/build-ios-bindings.sh
```

The script prints its output directory under `target/ios-bindings.*`. Add `OpenNASMobile.xcframework` and `swift/opennas_mobile.swift` to the consuming Xcode targets. The framework contains the ARM64 iOS device and simulator slices and the C module imported by the Swift source. The build runs unsigned.

Linux can compile the Rust facade and generate the Swift source, header and module map from the host archive. Run these commands from the workspace root.

```bash
cargo build --locked -p opennas-mobile --lib
cargo run --locked -p opennas-mobile --features bindgen-cli --bin uniffi-bindgen -- \
    generate --language swift --no-format --metadata-no-deps \
    --out-dir target/mobile-swift target/debug/libopennas_mobile.a
```

Prefix the Cargo commands with `mise x rust@1.100.0 --` when using an unconfigured mise shim. Swift compilation and Apple SDK packaging need macOS. The checked-in [iOS workflow](../../.github/workflows/ios.yml) builds the framework, generates bindings and scans first-party Rust sources for hand-written unsafe code. The crate denies unsafe code outside UniFFI’s generated scaffolding.

## App and extension lifecycle

1. Open `MobileEngine` with the database path, server configuration and effective device label, then call `startSession` with Keychain credentials. The session acquires the engine lock and completes recovery. Handle `EngineBusy` and `DestinationMismatch` separately. Release the session before opening a new one with updated credentials for the same destination.
2. Call `beginAssetHash`, feed ordered chunks, then use `finish` to get the SHA-256 and byte count. Pass those values and the asset metadata to `enqueueAsset`. Use a stable source ID per resource, a Unix modification time in seconds, and a single filename as the hint. Rust allocates the remote name under `Photos/YYYY/MM` in UTC and returns the item ID.
3. Request `planExternal` with the item ID and a unique job ID. Save the plan’s `claimGeneration` alongside the job ID and use the plan’s URL, method and conditional headers for the OS transfer. Swift reads the credentials from the Keychain and supplies the authorization header. OS-managed TLS validation uses the system trust store.
4. Report the returned HTTP status and the ETag from the PUT response with the saved job ID and generation. The extension uses `ExternalReporter.open` with the effective device label in the server configuration, then calls `reportExternalOutcome`. Acknowledge an OS job after the reporting call succeeds. A 412 reported by the extension leaves a durable conflict for the app’s next `planExternal` call to compare against the expected hash and either verify or allocate a suffix. If the existing bytes match, there is no new plan. Call `verifyPending` or `runUntilIdle` to finish verification.
5. Capture `externalCandidates` before querying the OS. Pass that snapshot and the active job IDs to `reconcileExternal`. The snapshot fences reconciliation against newer claims.
6. Use `status` to display counts. `backedUp` counts only verified items. `cancelRun` requests cancellation of the current scheduler run. `restoreItems` takes an absolute destination directory and restores through the engine. Importing any restored file into Photos belongs to Swift.

## File Workspace

The iOS File Workspace reads folders with `browse`. It uses the protocol crate to validate server hrefs and filter OpenNAS internal directories before returning entries to Swift. The app uses `connectSession` for the initial connection and credential edits so it can probe the collection before binding a new store. Later launches use `startSession` and can read local status while offline.

The app pages through `verifiedItems` for restores, and `externalQueue` when filling an upload batch. The engine still owns claims, conflict handling, retry eligibility and byte verification. The engine's foreground uploader reads filesystem sources. PhotoKit resources use the OS transfer paths while the app is open. `cancelRun` also cancels `verifyPending` so a BGProcessingTask can stop the verification pass on expiration.

The App Group stores each account’s database, Photos resource metadata, upload exports and pending PhotoKit plans in a directory named for the account digest. The selected account is an opaque ID. The profile file contains the collection URL and account ID. Passwords and authenticated requests stay in the Keychain or the OS transfer service. The pre-release singleton store is outside these account directories. Connect again to initialize an account-scoped store.

Both OS upload paths carry the account ID, job ID, transfer ID and claim generation in the request headers. The extension can report an older account’s terminal jobs through `ExternalReporter` before acknowledgement. It creates jobs only for the selected account. The app journals terminal URLSession callbacks, reports their outcomes to the submitting account, and removes the completed export before deleting its journal entry. Verification resumes when that account is selected. The app snapshots claims before querying URLSession and reconciles with those tasks and the account’s PhotoKit handoff records. See [Apple setup](../../APPLE_SETUP.md) for the Xcode project and device verification.
