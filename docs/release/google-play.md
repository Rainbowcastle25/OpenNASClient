# Google Play release (Android, ADR-0012)

## Track plan
1. **Internal testing** (available immediately): up to 100 testers by email list. Upload the signed AAB here first.
2. **Closed testing:** new personal developer accounts need at least 12 testers opted in for 14 continuous days before Google allows production access.
3. **Production:** apply for production access in Play Console after the closed test.

## App setup (Play Console → Create app)
- App name: **OpenNAS**
- Default language: English (United States)
- App or game: App. Free.
- Package name: `org.opennas.client` (fixed forever after the first upload).

## Store listing
- **Short description (≤80):** Back up files to your own NAS over WebDAV/HTTPS. No cloud, no tracking.
- **Full description:**

  OpenNAS backs up your files to a NAS you own, over standard WebDAV and HTTPS. There's no cloud service in between and no account with us.

  • Link your NAS in seconds: open the OpenNAS companion on your NAS, tap Link device, copy the link and paste it in the app.
  • Every backup is verified: OpenNAS downloads each uploaded copy and checks its SHA-256 hash before calling it backed up.
  • Nothing is ever overwritten on your NAS, and your local files are never deleted.
  • Browse your NAS folders and preview photos.
  • Restore verified files back to your phone.
  • Open source (Apache-2.0). No ads, no analytics, no data collection.

  Early version: you choose files to back up by hand. Automatic photo backup is coming later.

- **Category:** Tools. Tags: Backup, File management.
- **Contact email:** required by Play; use the developer account's contact email.
- **Privacy policy URL:** <https://github.com/Rainbowcastle25/OpenNASClient/blob/main/PRIVACY.md> (valid once PRIVACY.md is on `main`).
- **Graphics:** The 512×512 icon and four 1080×1920 phone screenshots are ready. The 1024×500 feature graphic is still pending. [App icon](play/app-icon.png) · [Add NAS](play/01-add-nas.png) · [Paired workspace](play/02-paired-workspace.png) · [File inspector](play/03-file-inspector.png) · [Restore and export](play/04-restore-export.png)

## App content answers
- **Privacy policy:** URL above.
- **Ads:** No ads.
- **App access:** All functionality needs a linked NAS. Provide reviewer instructions: "The app needs a self-hosted NAS running the OpenNAS companion; without one, the Add NAS screen is the whole app." (Optionally provide a reachable test companion later.)
- **Content rating:** questionnaire, category Utility/Productivity; answer No to all content questions → Everyone/PEGI 3.
- **Target audience:** 18+ (avoids Families policy). Not appealing to children.
- **News app:** No. **COVID-19 tracing:** No. **Government app:** No. **Financial features:** None. **Health:** No.
- **Data safety:**
  - Does the app collect or share user data? **No.** Data sent only to a server the user controls and configures isn't "collection" by the developer.
  - Encrypted in transit: Yes (HTTPS only).
  - Users can request deletion: data stays on device/user's NAS; uninstall removes local data.
- **Permissions:** `INTERNET` only. No storage, media, location or contacts permissions.

## Signing
- Use **Play App Signing** (Google holds the app signing key). We sign uploads with an **upload key**.
- The upload keystore lives outside the repo at `~/.local/share/opennas/android/upload-keystore.jks`; its password is in the local Secret Service (`secret-tool lookup service opennas-android-upload`). Never commit either. If the upload key is lost, request an upload key reset in Play Console.
- Build in `apps/desktop` (the password goes through the environment only, never a file in the repo):
  ```bash
  export OPENNAS_UPLOAD_KEYSTORE=$HOME/.local/share/opennas/android/upload-keystore.jks
  export OPENNAS_UPLOAD_KEYSTORE_PASSWORD="$(secret-tool lookup service opennas-android-upload)"
  npm run tauri android build -- --aab
  ```
  Output: `src-tauri/gen/android/app/build/outputs/bundle/universalRelease/app-universal-release.aab`.
- `versionCode` must increase on every upload. It comes from `version` in `tauri.conf.json` (or `bundle.android.versionCode`).
- R8 stays enabled for release builds. The `tauri-android` library's consumer rules preserve the `@TauriPlugin` class, its constructor, and the `@Command` methods used by the Rust-only Android bridge. The bridge reads JSON by key and defines no `@InvokeArg` classes. After updating Tauri, check `app/build/outputs/mapping/universalRelease/mapping.txt` for the plugin and rerun the emulator smoke.
- The app and OpenNAS plugin compile to JVM 17. Gradle still reports deprecation warnings from Tauri's legacy Android Gradle Plugin integration and dependencies that target Java 8.
