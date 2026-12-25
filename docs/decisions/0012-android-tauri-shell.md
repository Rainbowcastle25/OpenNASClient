# ADR-0012: Android via the Tauri shell (lifts the Android deferral)

Status: Accepted (2026-12-10, owner-approved: "Tauri Android today")

## Context
ADR-0001 and the ROADMAP deferred Android. On 2026-12-10 the owner asked for a Google Play build the same day. A native Kotlin app (UniFFI, MediaStore, WorkManager) would take days to weeks. The Tauri 2 desktop File Workspace already links the engine in-process, and Tauri 2 builds Android.

New personal Play developer accounts need a closed test (12 testers, 14 days) before production, so the first target is the **Internal testing** track.

## Decision
1. **Android ships as the Tauri app** (`apps/desktop`, identifier `org.opennas.client`). The Rust host links `opennas-backup` in-process, as on desktop. There's no new business logic in Kotlin or TypeScript.
2. **Native platform layer for Android lives in a Tauri plugin** (`apps/desktop/plugins/opennas-android`, Kotlin). It's Rust-callable only. It registers **no webview commands** and **no capabilities**, so the webview can't reach secrets or the clipboard.
   - **Secrets:** an AES-256-GCM key generated in the Android Keystore (non-exportable, StrongBox when available, no user-auth requirement). Ciphertext and nonce are stored in app-private, no-backup storage. Values cross the Rust/Kotlin boundary only as strings inside `Secret<String>` on the Rust side. This is the platform credential store, the Android counterpart of Keychain and Secret Service. It is not custom crypto: the primitives come from the platform.
   - **Clipboard:** a native read of the primary clip as text, for pairing-link paste (ADR-0011). The token never reaches the webview.
3. **Pairing** uses ADR-0011's paste-link flow. Android has no terminal `--save-credentials` path.
4. **File access (interim):** the system file picker (`tauri-plugin-dialog`) returns content URIs. The host streams each picked file into an app-private import directory (`app_local_data_dir/imports/<uuid>/<sanitized name>`), then calls `enqueue_file` on that regular file. Restore goes to an app-private restore directory (the engine publishes the verified file there with `renameat2(RENAME_NOREPLACE)`, because Android SELinux denies hard links to apps; see Amendment 1). The user then exports the verified file with the system "Save to…" picker, which streams it to the chosen content URI. Import copies are removed by the host only after the item is verified on the NAS. The engine never deletes local originals; these copies are host-owned temporaries.
5. **Backups:** `android:allowBackup="false"` and data-extraction rules exclude everything, so credentials, SQLite stores and imports never go to cloud backup or device transfer.
6. **Network:** cleartext traffic is disabled in the manifest. TLS validation stays in rustls (ADR-0003). No `INTERNET`-adjacent permissions beyond `INTERNET`. No storage or media permissions: the picker grants per-file access.

## Consequences
- No automatic or background photo backup on Android yet. That needs a native MediaStore/WorkManager executor (future ADR, likely UniFFI Kotlin per ADR-0001).
- Import copies temporarily double storage for files waiting to be backed up.
- The Android build adds `tauri-plugin-dialog` and `tauri-plugin-fs` (Android-only) and the local `opennas-android` plugin crate.
- Device behaviour on real hardware and against a real NAS is unverified until tested on a phone (Gate D-equivalent for Android).

## Amendment 1 (2026-12-10, after the emulator end-to-end run)
- **Restore publish on Android.** The first emulator restore failed with an SELinux `link` denial: Android forbids hard links for app processes. On Android only, the engine publishes the staged, identity-checked file with `renameat2(RENAME_NOREPLACE)` from the private staging directory (`rustix`, Android-only dependency). It fails atomically with `AlreadyExists` like the hard link, so conflict naming and "equal file already present" behave the same. Desktop keeps the hard link.
- **minSdk 30.** `renameat2` is in the Android app seccomp allowlist from Android 11 (API 30). Older releases could kill the process with `SIGSYS`, so the app requires Android 11+.
- **targetSdk 36.** It meets Play's current target requirement. Target 37 (Android 17) needs the runtime `ACCESS_LOCAL_NETWORK` permission for LAN NAS access (TD-6).
- **Pairing platform value.** The v1 claim reports `linux` for Android, because the pairing wire enum has no Android value yet (TD-7).
