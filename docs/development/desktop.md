# OpenNAS File Workspace

The desktop client uses Tauri 2 and Svelte 5. The interface stays local and calls the Rust host for WebDAV browsing, capped JPEG and PNG previews, backups, and verified restores. The backup engine owns transfer decisions and verification. Search covers the open folder and workspace destinations. The Photos and Music views also filter the open folder by file type.

## Build and run

Use the repository Rust toolchain and Node.js 22.12 or newer. On Ubuntu install `libwebkit2gtk-4.1-dev`, `libxdo-dev`, and `libdbus-1-dev` alongside the usual C/C++ build tools. Linux requires a desktop Secret Service and a file chooser portal. Windows requires the MSVC toolchain and WebView2.

```sh
cd apps/desktop
npm ci
npm run check
npm run tauri -- build --no-bundle
```

The binary is at `target/release/opennas-desktop` from the repo root, with an `.exe` extension on Windows. Use `npm run tauri -- build --debug --no-bundle` for an embedded debug build at `target/debug/opennas-desktop`.

## Connect and use the workspace

1. Run the desktop binary with `--save-credentials` followed by your HTTPS WebDAV collection URL. Enter the credentials at the terminal prompts. The host saves them directly to Secret Service or Windows Credential Manager. The webview only receives connection status.
2. Launch the same binary normally. Enter the same collection URL and choose **Connect**. Leave the fingerprint blank for a publicly trusted certificate. For a pinned certificate, enter its independently verified, 64-character SHA-256 leaf fingerprint.
3. Select a folder in **Files** to browse it. Select a JPEG or PNG up to 4 MiB to see a preview. Use **Back up files** to open the native file chooser and queue files.
4. In **Task Manager**, choose **Run backup queue**. Item counts come from the engine. In **Backup & Restore**, pick a verified file and choose **Restore a copy** to restore it into a folder you select.

The client uses one connected collection per process and a separate local database for each collection. Restart OpenNAS to switch collections or reload credentials. NAS-wide health and capacity, playback, NAS app controls, and the NAS recycle bin require capabilities beyond the desktop client's current WebDAV workflows.
