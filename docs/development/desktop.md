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

## Link a NAS running the OpenNAS companion

1. Copy a pairing link from the companion admin page. In **Add NAS**, choose **Paste link** or press Ctrl+V in the pairing field. From the workspace, find **Add NAS** under **Settings → Connection**.
2. Review the NAS name, address and certificate prefix. Choose **Link** and confirm the same details in the native dialog. Links expire after five minutes and can be used once.
3. OpenNAS saves the device credentials and pin in the system credential store and connects to the WebDAV collection. Choose **Open** to browse files. If OpenNAS asks for an update, update the named app and copy a fresh link.

The Rust host reads the link from the system clipboard during inspection and claim. Leave the same link on the clipboard until you choose **Link**. The webview receives the certificate prefix and NAS details. Revoke a linked device from the companion admin page. The next authenticated WebDAV request will fail once the device is revoked.

## Connect to other WebDAV collections

1. Run `opennas-desktop --save-credentials <HTTPS WebDAV collection URL>`. Add `--pin <SHA-256 fingerprint>` after the URL to pin an independently verified, 64-character leaf fingerprint. Without `--pin`, the native profile uses the system certificate store. Enter the credentials at the terminal prompts. The host saves the profile directly to Secret Service or Windows Credential Manager.
2. Launch OpenNAS, choose **Other WebDAV**, enter the same collection URL and choose **Connect**. You can also use this screen to reopen a saved companion collection after relaunching OpenNAS. Enter the companion's HTTPS address with the `/dav/` path.

If a pinned certificate changes, the native dialog displays the new leaf fingerprint, subject and validity. Verify the fingerprint independently. OpenNAS saves it after you confirm in the dialog and the connection succeeds with that exact pin. If the certificate changes during an open session, restart OpenNAS and connect again.

## Back up and restore files

1. Select a folder in **Files** to browse it. Select a JPEG or PNG up to 4 MiB and 40 megapixels to preview it. Changing the selection cancels the previous transfer. Use **Back up files** to open the native file chooser and queue files.
2. In **Task Manager**, choose **Run backup queue**. Item counts come from the engine. In **Backup & Restore**, pick a verified file and choose **Restore a copy** to restore it into a folder you select. Windows substitutes underscores for reserved characters and appends an underscore to reserved device names before the extension. If a name collides with a different file, the restore uses a numbered suffix. The result shows the original and restored names when they differ.

OpenNAS uses one active collection and account per process. You can link and open another companion in **Settings → Connection** after current NAS operations finish. The native credential profile and SQLite filename use `sha256(normalized_url + "\n" + username)`, where the URL is the validated, serialized HTTPS collection URL with a trailing slash. The last profile saved for a collection is selected when you connect. For a password change, save the same URL and username again. To switch manual accounts, save the other account and restart OpenNAS. Earlier desktop builds used collection-only keys. Save your credentials again to use the account-scoped database. Old verified records stay in the original local database because their account cannot be determined safely.

NAS-wide health and capacity, playback, NAS app controls, and the NAS recycle bin require capabilities beyond the desktop client's current WebDAV workflows.
