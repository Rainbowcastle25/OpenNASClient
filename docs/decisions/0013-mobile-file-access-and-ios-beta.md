# ADR-0013: Open and save NAS files, iOS pairing and TestFlight betas

Status: Proposed (2026-12-24)

## Context
The owner's goal for the mobile release is that the household can reach the files already on their NAS from their phones. A check on 2026-12-24 found three gaps:

- Both apps can list folders, but neither can open or save a file that this install didn't back up. Restore needs a local record with a verified hash. Android previews JPEG and PNG up to 4 MiB.
- The iOS app has no pairing and only trusts system roots, so it can't connect to the companion, which serves a self-signed leaf (ADR-0011).
- The iOS app has never been signed. The owner's other app already ships to TestFlight through a cloud-signed workflow.

## Decision
1. **Download.** `opennas-backup::download_entry` streams one listed file to a new local file (`create_new`) and removes the partial file on error or cancellation. It rejects directories and the `.opennas` collection, and takes a server href validated by `RemoteEntry::from_href`. It never touches backup records, and a downloaded file never counts as backed up. No hash is known for these files, so integrity rests on TLS and HTTP framing. The UI says "Saved a copy", never "verified".
2. **Android and desktop.** The file inspector gains **Save a copy** and, on Android, **Open**.
   - Save stages the download in the existing private restore directory, then exports through the system save picker with the existing read-back check. Desktop writes to a new file in a folder the user picks.
   - Open stages the file in `cache/opened/<uuid>/` and sends `ACTION_VIEW` with a one-file read grant from a non-exported `FileProvider` limited to `cache/opened/`. The previous opened file is removed when another is opened and at startup.
   - The webview passes only an href. Rust picks every local path.
3. **iOS.** The inspector gains **Open** (Quick Look) and **Save a copy** (the Files picker). Both download into a private temporary directory that is excluded from backup and cleared at launch.
4. **iOS pairing (implements the later phase named in ADR-0011).** Paste-link only, no QR code yet.
   - Rust parses the link, checks the companion against the pin and returns the name, host, fingerprint prefix and compatibility. The user confirms in a native alert before the claim.
   - Swift generates the 256-bit device secret with `SecRandomCopyBytes`, passes it into Rust for the claim, and stores it in the Keychain. Rust returns only the collection URL, username and pin, so credentials still flow only into Rust (ADR-0010).
   - The pin is stored with the account and used for every Rust connection (ADR-0003 pinned mode). A manual connection still uses system roots.
   - **Photo backup is off for pinned accounts.** URLSession and PhotoKit background transfers can't honour the pin (ADR-0005). The Photos screen says so, and the app never submits an OS upload for a pinned account.
5. **TestFlight.** `ios-release.yml` follows the owner's shared pipeline: the `ios-beta` environment, the secrets `ASC_KEY_ID`, `ASC_ISSUER_ID`, `ASC_PRIVATE_KEY` and `APPLE_TEAM_ID`, an unsigned archive, and a cloud-signed export that uploads. It runs by hand or on a `v*` tag, and only from `main` or such a tag. The bundle ID is `org.opennas.client`, matching Android.
   - The beta leaves out the PhotoKit background-upload extension. It needs an iOS 27 SDK and one NAS address fixed at build time, so it can't run in a general build. Without it the app needs no App Group, shared Keychain group or second App ID. `OPENNAS_BACKGROUND_EXTENSION=1` still generates the extension for development builds.
6. **Android secrets** use the same names as the owner's other apps: the `android-beta` environment with `ANDROID_KEYSTORE_BASE64`, `ANDROID_KEYSTORE_PASSWORD` and `PLAY_SERVICE_ACCOUNT_JSON`.
7. **Away from home** uses a VPN the owner runs (WireGuard, or Tailscale with a subnet route) that reaches the NAS at the address used for pairing. The companion stays LAN-only, and pairing still needs a private source address. Built-in remote access would need its own ADR.

## Consequences
- The companion serves only its data directory. To reach existing folders, the owner mounts them under `/data`, read-only unless the phones should write to them. A paired device can read everything mounted there. There are no per-person permissions.
- Opened files leave the app's control once another app reads them.
- Large files download fully before they open. There is no streaming playback.
