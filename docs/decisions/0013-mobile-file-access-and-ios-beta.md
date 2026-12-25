# ADR-0013: Open and save NAS files, iOS pairing and TestFlight betas

Status: Accepted (2026-12-24). Amends ADR-0011: iOS pairing is paste-link first, and system trust for background uploads is deferred, so photo backup stays off for pinned accounts.

Design review: a separate Claude Opus 5.6 thread, chosen by the owner because the usual reviewer model was unavailable. This text includes its required changes.

## Context
The owner's goal for the mobile release is that the household can reach the files already on their NAS from their phones. A check on 2026-12-24 found three gaps:

- Both apps can list folders, but neither can open or save a file that this install didn't back up. Restore needs a local record with a verified hash. Android previews JPEG and PNG up to 4 MiB.
- The iOS app has no pairing and only trusts system roots, so it can't connect to the companion, which serves a self-signed leaf (ADR-0011).
- The iOS app has never been signed. The owner's other app already ships to TestFlight through a cloud-signed workflow.

## Decision
1. **Download.** `opennas-backup::download_entry` fetches one listed file into a folder.
   - It takes a server href validated by `RemoteEntry::from_href`. It refuses `.opennas` itself, in any letter case, and calls `stat_entry` first to reject missing entries and collections.
   - It downloads into the same private staging as restore, checks the byte count against `Content-Length` when present, syncs, then publishes without overwriting. Names use restore's portable mapping and conflict suffixes. Where Linux or iOS refuses hard links, publishing falls back to a no-replace rename. On iOS the destination is opened from its parent inside the app's container, because the sandbox denies walking down from `/`. An interrupted download never leaves a partial file under the real name.
   - It never touches backup records, and a downloaded file never counts as backed up. No earlier hash exists for these files, so integrity rests on TLS and HTTP framing. The UI says "Saved a copy", never "verified".
2. **Android and desktop.** The file inspector gains **Save a copy** and, on Android, **Open**.
   - Save stages the download in the existing private restore directory, then exports through the system save picker with the existing read-back check. Desktop writes to a new file in a folder the user picks.
   - Open stages the file in `cache/opened/<uuid>/` and sends `ACTION_VIEW` with a one-file read grant from a non-exported `FileProvider` limited to `cache/opened/`. The previous opened file is removed when another is opened. App setup clears the directory at every start, before any NAS connection.
   - The webview passes only an href. Rust picks every local path.
3. **iOS.** The inspector gains **Open** (Quick Look) and **Save a copy** (the Files picker). Both download into a private temporary directory that is excluded from backup and cleared at launch. The FFI exposes an explicit cancel handle, which Swift calls when the user cancels or leaves, because dropping a Swift task doesn't stop the Rust one.
4. **iOS pairing (implements the later phase named in ADR-0011).** Paste-link only, no QR code yet.
   - Rust parses the link, checks the companion against the pin and returns an opaque, single-use object that holds the parsed link and the name, host, fingerprint prefix and compatibility. The user confirms in a native alert. Only that object can claim, so the claim always uses the link the user confirmed.
   - Before claiming, Rust rechecks compatibility and validates the secret as 32 bytes of unpadded base64url.
   - Swift generates the 256-bit device secret with `SecRandomCopyBytes`, passes it into Rust for the claim, and stores it in the Keychain. Rust returns only the collection URL, username and pin, so credentials still flow only into Rust (ADR-0010). If the Keychain save fails, the account isn't selected and the user is told to revoke the device on the NAS.
   - The pin is stored with the account and used in every `FfiServerConfig` (ADR-0003 pinned mode). An invalid stored pin fails closed. A manual connection still uses system roots.
   - **Photo backup is off for pinned accounts.** URLSession and PhotoKit background transfers can't honour the pin (ADR-0005). Rust refuses `plan_external` and `mark_submitted`, in both `MobileEngine` and `ExternalReporter`, unless trust is `SystemRoots` (or a custom CA, which only tests use on mobile). Swift also blocks scanning, enqueueing and PhotoKit enablement, and the Photos screen says why. Tests cover each entry point.
5. **TestFlight.** `ios-release.yml` follows the owner's shared pipeline: the `ios-beta` environment, the secrets `ASC_KEY_ID`, `ASC_ISSUER_ID`, `ASC_PRIVATE_KEY` and `APPLE_TEAM_ID`, an unsigned archive, and a cloud-signed export that uploads. It runs by hand or on a `v*` tag, and only from `main` or such a tag. The bundle ID is `org.opennas.client`, matching Android.
   - The beta leaves out the PhotoKit background-upload extension. It needs an iOS 27 SDK and one NAS address fixed at build time, so it can't run in a general build. Without it the app needs no App Group, shared Keychain group or second App ID. `OPENNAS_BACKGROUND_EXTENSION=YES` still generates the extension for development builds.
6. **Android secrets** use the same names as the owner's other apps: the `android-beta` environment with `ANDROID_KEYSTORE_BASE64`, `ANDROID_KEYSTORE_PASSWORD` and `PLAY_SERVICE_ACCOUNT_JSON`.
7. **Away from home** uses a VPN the owner runs (WireGuard, or Tailscale with a subnet route) that reaches the NAS at the address used for pairing. The companion stays LAN-only, and pairing still needs a private source address. Built-in remote access would need its own ADR.

## Consequences
- The companion serves only its data directory. To reach existing folders, the owner mounts them under `/data`, read-only unless the phones should write to them. A paired device can read everything mounted there. There are no per-person permissions.
- Opened files leave the app's control once another app reads them.
- Large files download fully before they open. There is no streaming playback.
