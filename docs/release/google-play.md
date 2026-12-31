# Google Play release (Android, ADR-0012)

## First internal release

1. Confirm the owner's permanent package choice, `org.opennas.client`. Merge #9, then #13 (#7 and #8 are merged), checking that each next PR targets `main` and passes checks before merging. #8 includes the root policy used by the app. Open the public policy link below without signing in.
2. Create the app with the settings below. Complete any account verification and mandatory Play Console declarations. Set the contact email and privacy URL. Use the listing and graphics below when prompted.
3. Choose **Testing → Internal testing**, set the tester list and create the first release. Enroll in Play App Signing. Upload the verified 0.2.0 AAB (versionCode 2000, digest in `PROGRESS.md`) manually. Don't use the earlier 0.1.0 bundle, which can't open or save NAS files. Confirm the package, upload certificate and version before rolling it out. If rebuilding in Actions, configure only the two upload secrets first and use that run's version code and digest instead.
4. Share the opt-in link and run the phone smoke test below. For subsequent automated uploads, finish the environment setup below and add the service account only after the first rollout.

## Track plan
1. **Internal testing** supports up to 100 testers. Start with the steps above.
2. Personal developer accounts created after November 13, 2023 need a **Closed testing** track with at least 12 testers opted in continuously for 14 days before applying for production access. [Google Play testing requirements](https://support.google.com/googleplay/android-developer/answer/14151465)
3. Before submitting to **Production**, complete the listing, check the public privacy-policy URL, confirm reviewer access, and run the phone smoke test below. Promote the tested bundle from an existing track when possible.

## Release notes (`en-US`)

First Android release. Link your OpenNAS companion, open and save the files on your NAS, back up files you choose, and restore verified copies to your phone. OpenNAS checks every backup against the original with SHA-256.

## App setup (Play Console → Create app)
- App name: **OpenNAS**
- Default language: English (United States)
- App or game: App. Free.
- Package name: `org.opennas.client` (fixed forever after the first upload).

## Store listing
- **Short description (≤80):** Back up files to your own NAS over WebDAV/HTTPS. No cloud, no tracking.
- **Full description:**

  OpenNAS backs up your files to a NAS you own over WebDAV and HTTPS. Android requires the OpenNAS companion running on your NAS. There's no cloud service in between and no account with us.

  • Link your NAS in seconds: open the OpenNAS companion on your NAS, tap Link device, copy the link and paste it in the app.
  • Every backup is verified: OpenNAS downloads each uploaded copy and checks its SHA-256 hash before calling it backed up.
  • Nothing is ever overwritten on your NAS, and your local files are never deleted.
  • Browse your NAS folders, open files in your other apps, and save copies to your phone.
  • Restore verified files back to your phone.
  • Open source (Apache-2.0). The developer receives no files or analytics. There are no ads.

  Choose the photos, videos, and other files you want to back up using the Android file picker.

- **Category:** Tools. Tags: Backup, File management.
- **Contact email:** required by Play; use the developer account's contact email.
- **Privacy policy URL:** <https://github.com/Rainbowcastle25/OpenNASClient/blob/main/PRIVACY.md> (valid once PRIVACY.md is on `main`).
- **Graphics:** Use the 512×512 icon, 1024×500 feature graphic, and four 1080×1920 phone screenshots. [App icon](play/app-icon.png) · [Feature graphic](play/feature-graphic.png) · [Add NAS](play/01-add-nas.png) · [Paired workspace](play/02-paired-workspace.png) · [File inspector](play/03-file-inspector.png) · [Restore and export](play/04-restore-export.png)

## App content answers
- **Privacy policy:** Use the URL above. The Android app also shows the same policy under **Settings → Privacy policy**, available before pairing and offline. [Google Play User Data policy](https://support.google.com/googleplay/android-developer/answer/10144311)
- **Ads:** No ads.
- **App access:** Mark the NAS-backed features as restricted. Before review, provide a verified, reusable way for Google to exercise pairing, backups, and restore using synthetic data. The normal companion stays LAN-only. Its pairing links expire after five minutes and can be used once, so a single link won't work as reviewer access. The local smoke test below is for internal validation. [Google Play app-access requirements](https://support.google.com/googleplay/android-developer/answer/15748846)
- **Content rating:** questionnaire, category Utility/Productivity; answer No to all content questions → Everyone/PEGI 3.
- **Target audience:** 18+ (avoids Families policy). Not appealing to children.
- **News app:** No. **COVID-19 tracing:** No. **Government app:** No. **Financial features:** None. **Health:** No.
- **Data safety:** The developer receives no data. Users send selected files and any metadata they contain to their own NAS, plus a device label and device login during pairing. Backups use HTTPS and remain on the NAS until the owner deletes them. App records stay local and uninstall removes them. Review Google's distinction between off-device collection and user-initiated sharing before submitting the declarations. [Data safety definitions](https://support.google.com/googleplay/android-developer/answer/10787469)
- **Permissions:** `INTERNET` only. No storage, media, location or contacts permissions.

## Phone smoke test

Use a physical ARM64 Android phone with the Internal testing install and a synthetic companion. An Android 11 device checks the minimum supported version, and a newer 16 KB device checks current devices. Use an isolated test share with sample files. Keep the companion's admin and pairing routes on a trusted local network.

1. On first launch, tap **Settings → Privacy policy** before linking. Check that the text opens with the phone offline.
2. With the phone connected to the test companion's LAN, choose **Link device** in its admin page. Copy the new link to the phone and choose **Add NAS → Paste link → Link**. Verify the displayed NAS name and certificate fingerprint before confirming.
3. From **Files → Back up files**, choose a small test file. Run the backup queue if it is idle and wait for the file to show as verified. Compare the SHA-256 of the original and the stored copy.
4. Open **Backup & Restore**, choose **Restore a copy** for the verified file, and save it under a fresh name. Compare the exported file's SHA-256 with the original.
5. In **Files**, open a folder that was already on the NAS. Choose a PDF or photo and tap **Open**, then go back and tap **Save a copy**. Check that both show the right file.
6. Force-stop and relaunch OpenNAS. Check that it reconnects. Revoke the test device in the companion and confirm that a new request is denied.

For development without a physical device, `scripts/companion-test-env.sh up` starts a disposable fixture on `127.0.0.1:18443`. Forward that port with `adb -s <emulator> reverse tcp:18443 tcp:18443` and use the generated fixture certificate from `target/companion-test/cert.pem` to reach `/admin/` over verified HTTPS on the host. Stop the fixture and remove the reverse mapping after the test.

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
- Before uploading, run `bundletool validate --bundle=<aab>` and `jarsigner -verify <aab>`. Check the signer fingerprint against the Play Console upload certificate and confirm `bundletool dump config --bundle=<aab>` reports `PAGE_ALIGNMENT_16K`. Check the native ARM64 and x86-64 libraries for 16 KB load segment alignment. [Android 16 KB validation](https://developer.android.com/guide/practices/page-sizes)
- R8 stays enabled for release builds. The `tauri-android` library's consumer rules preserve the `@TauriPlugin` class, its constructor, and the `@Command` methods used by the Rust-only Android bridge. The bridge reads JSON by key and defines no `@InvokeArg` classes. After updating Tauri, check `app/build/outputs/mapping/universalRelease/mapping.txt` for the plugin and rerun the emulator smoke.
- The app and OpenNAS plugin compile to JVM 17. Gradle still reports deprecation warnings from Tauri's legacy Android Gradle Plugin integration and dependencies that target Java 8.

## Automatic uploads from GitHub Actions

`.github/workflows/android-release.yml` builds the signed bundle on a `v*` tag or a manual run from `main` or a `v*` tag, and releases it to **Internal testing** only. `scripts/play-upload.sh` calls the Play Developer API and can't target any other track; promote tested builds in Play Console.

- It reads three secrets from the `android-beta` environment, named as in the owner's other apps: `ANDROID_KEYSTORE_BASE64` (`base64 -w0 upload-keystore.jks`), `ANDROID_KEYSTORE_PASSWORD`, and `PLAY_SERVICE_ACCOUNT_JSON` (the service-account key). Without the keystore the job skips the build. Without the Play key it builds and keeps the bundle as a one-day artifact.
- Give the environment a required reviewer and limit it to `main` and `v*` tags, so nothing signs or uploads without the owner's approval.
- The package name comes from `identifier` in `tauri.conf.json`, and the job stops if the Android project's `applicationId` disagrees.
- CI sets `versionCode` to 2000 plus the workflow run number, so each run is higher than the first manual bundle, 0.2.0 (2000). Once CI uploads, stop uploading local builds or their versionCodes will collide.
- The workflow compares the public policy on `main` against the checkout before signing. It verifies the upload signer, validates the AAB with SHA-256-pinned bundletool 1.18.3, checks the built manifest against the intended package, version and SDKs, and checks all four ABIs and 16 KB alignment. A failure blocks both artifact publication and upload. The job summary includes the bundle digest.
- An older tag with different policy text will fail this check. Immediately after a policy merge, GitHub may still serve the previous text. Wait a few minutes and verify the public text before retrying.
- For subsequent uploads, enable the Google Play Android Developer API in the service account's Cloud project. Invite its email in Play Console with app-scoped testing release access only. Add its JSON key to the protected environment. Approve only runs from trusted commits. Start a fresh run for each new upload because rerunning an old job reuses its version code.
- PRs run separate checks without signing or Play access. Run them locally with `python3 -B scripts/test_play_verify.py`. To repeat the bundle checks from the repository root on Linux with Python 3.11+, Java 21 and binutils, run `python3 scripts/play_verify.py path/to/app.aab --bundletool path/to/bundletool-all-1.18.3.jar --version-code 2000` with the intended version code. Signature verification remains a separate step.
