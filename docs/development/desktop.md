# OpenNAS File Workspace

The desktop client uses Tauri 2 and Svelte 5. The interface stays local and calls the Rust host for WebDAV browsing, capped JPEG and PNG previews, backups, and verified restores. The backup engine owns transfer decisions and verification. Search covers the open folder and workspace destinations. The Photos and Music views also filter the open folder by file type.

## Build and run

Use the repository Rust toolchain and Node.js 22.12 or newer. On Ubuntu install `libwebkit2gtk-4.1-dev`, `libxdo-dev`, and `libdbus-1-dev` alongside the usual C/C++ build tools. Linux uses a desktop Secret Service, a file chooser portal, and `zenity` for native certificate confirmation. Windows requires the MSVC toolchain and WebView2.

```sh
cd apps/desktop
npm ci
npm run check
npm run tauri -- build --no-bundle
```

The binary is at `target/release/opennas-desktop` from the repo root, with an `.exe` extension on Windows. Use `npm run tauri -- build --debug --no-bundle` for an embedded debug build at `target/debug/opennas-desktop`.

## Android debug build

The same workspace builds as `org.opennas.client` with minSdk 30, target SDK 36, and compile SDK 37. Set `ANDROID_HOME`, `NDK_HOME`, and `JAVA_HOME` to the Android SDK, NDK, and JDK 21. Install SDK Platform 37 for the app and 36 for Tauri's Android libraries. The x86_64 emulator build needs Rust's `x86_64-linux-android` target.

```sh
cd apps/desktop
npm ci
npm run tauri android build -- --debug --apk --target x86_64
```

The Gradle project is checked in under `src-tauri/gen/android`. Its APK output and local SDK and signing files are ignored. Use the installed SDK's `adb` to install the debug APK and launch `org.opennas.client/.MainActivity`.

The Android GitHub Actions workflow uses Temurin 21 and NDK `30.0.16248370` on Ubuntu 24.04 to lint the Rust host and plugin for arm64 and build an x86_64 debug APK.

To test the native document reader, start an Android emulator and run `./gradlew :tauri-plugin-opennas-android:connectedDebugAndroidTest` from `src-tauri/gen/android`. Set `ANDROID_SERIAL` if multiple devices are connected. The tests exercise descriptor offsets, bounded pipes, and readback errors on Android.

Android uses the system picker for imports and exports. The Rust host asks the native plugin to stream the selected document into app-private storage before queuing it. It removes copies once the engine marks them verified. When a session opens, the host queues files that an earlier link to the same companion left waiting (ADR-0014). It then removes stale restore staging and discards unused import directories after checking the records for every NAS account.

Restore verifies and stages a file in app-private storage before opening Android's save dialog. The native plugin truncates, writes, and closes the selected destination, then reads it back and compares its bytes with the verified source before reporting success. If export fails, the app reports the error and leaves the selected document in place because the picker returns the same result for creation and replacement. The Android capability has an empty permission list. The webview and IPC use the existing HTTPS scheme and CSP.

**Open** on Android downloads one file to `cache/opened/` and shares it read-only through `OpenedFileProvider`. The host clears that directory at every start and before each open.

Android uses its Keystore for credentials and reads plain clipboard text for pairing. The desktop credential-saving command is unavailable on Android. The pairing request uses the name `Android device` and the existing `linux` platform value for compatibility with the v1 companion contract.

The shell declares only `INTERNET`. Implement the Android 17 local-network permission flow before raising the target SDK to 37. [Android local network permissions](https://developer.android.com/privacy-and-security/local-network-permission)

## Link a NAS running the OpenNAS companion

1. Copy a pairing link from the companion admin page. In **Add NAS**, choose **Paste link** or press Ctrl+V in the pairing field. From the workspace, find **Add NAS** under **Settings → Connection**.
2. Review the NAS name, address and certificate prefix. Choose **Link** and confirm the same details in the native dialog. Links expire after five minutes and can be used once.
3. OpenNAS saves the device credentials and pin in the system credential store and connects to the WebDAV collection. Choose **Open** to browse files. OpenNAS reconnects to the same companion account on launch. If the device was revoked or the companion certificate changed, copy a new pairing link from the NAS. If OpenNAS asks for an update, update the named app and copy a fresh link.

The Rust host reads the link from the system clipboard during inspection and claim. Leave the same link on the clipboard until you choose **Link**. The webview receives the certificate prefix and NAS details. Revoke a linked device from the companion admin page. The next authenticated WebDAV request will fail once the device is revoked.

## Connect to other WebDAV collections

1. Run `opennas-desktop --save-credentials <HTTPS WebDAV collection URL>`. Add `--pin <SHA-256 fingerprint>` after the URL to pin an independently verified, 64-character leaf fingerprint. Without `--pin`, the native profile uses the system certificate store. Enter the credentials at the terminal prompts. The host saves the profile directly to Secret Service or Windows Credential Manager.
2. In OpenNAS, choose **Other WebDAV**, enter the same collection URL and choose **Connect**. Once a manual connection opens, the app starts on **Add NAS** the next time you launch it.

If a pinned certificate changes for a manual connection, the native dialog displays the new leaf fingerprint, subject and validity. Verify the fingerprint independently. OpenNAS saves it after you confirm in the dialog and the connection succeeds with that exact pin.

## Back up and restore files

1. Select a folder in **Files** to browse it. Select a JPEG or PNG up to 4 MiB and 40 megapixels to preview it. **Save a copy** downloads any file, checks that it arrived whole and never replaces an existing one. On Windows, the destination must support hard links, so saving to an exFAT or FAT32 drive fails with a message. On Android, **Open** shows it in another app. Changing the selection cancels the previous transfer. Use **Back up files** to open the native file chooser and queue files.
2. In **Task Manager**, choose **Run backup queue**. Item counts come from the engine. In **Backup & Restore**, pick a verified file and choose **Restore a copy** to restore it into a folder you select. Windows substitutes underscores for reserved characters and appends an underscore to reserved device names before the extension. If a name collides with a different file, the restore uses a numbered suffix. The result shows the original and restored names when they differ.

OpenNAS uses one active collection and account per process. You can open a different collection or account from **Settings → Connection** after current NAS operations finish. The native credential profile and SQLite filename use `sha256(normalized_url + "\n" + username)`, where the URL is the validated, serialized HTTPS collection URL with a trailing slash. A manual connection selects the last profile saved for that collection. For a password change, save the same URL and username again, then restart OpenNAS. Earlier desktop builds used collection-only keys. Save your credentials again to use the account-scoped database. Old verified records stay in the original local database because their account cannot be determined safely.

NAS-wide health and capacity, playback, NAS app controls, and the NAS recycle bin require capabilities beyond the desktop client's current WebDAV workflows.
