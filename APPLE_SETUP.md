# Apple setup

P3-3 targets iOS and iPadOS 26.0 or later. The ad hoc–signed simulator build uses the app container and its own Keychain.

PR #2 previously built the app and extension entry point and passed four Swift tests on Xcode 26.3. The account-scoped storage and background reconciliation changes still need a simulator CI run. The PhotoKit job code and signed App Group configuration require a device build.

| Feature | Implemented | Compiled | Simulator-tested | Unverified on device |
| --- | --- | --- | --- | --- |
| File Workspace on iPhone and iPad, HTTPS browsing and inspector | Yes | Baseline CI | Live browsing and navigation pending | Layout, Dynamic Type and VoiceOver |
| Account-scoped Keychain and SQLite, authenticated transfer requests | Yes | Baseline CI for Keychain and requests. Account changes pending | Baseline Keychain and request tests passed. Account isolation tests pending | Shared device access group and account switching |
| Streaming Photos scan and Verified-only counts | Yes | Baseline CI | Fake-library scan and Verified-only tests passed | Real library resources and iCloud downloads |
| Background URLSession and reconciliation | Yes | Baseline CI. Account routing pending | Export cleanup tests pending. OS transfer path pending | Suspension, relaunch and large file exports |
| iOS 27 PhotoKit upload extension | Yes | Entry point only on Xcode 26.3. PhotoKit APIs pending Xcode 27 | Job cap and acknowledgement tests pending. PhotoKit requires a device | Registration, scheduling, response handling and acknowledgement |
| Background verification | Yes | Baseline CI | Pending | BGProcessingTask launch and expiration |
| Restore verified media with creation date and location | Yes | Baseline CI | Pending | Photos import and metadata fidelity |
| App Group database and upload plan handoff | Yes | Device configuration pending | App-container storage tests pending | Cross-process storage and locking |

## Simulator build

On an Apple silicon Mac with Xcode 26 or later and an installed iOS 26 or later simulator runtime, run these commands from the repository root. Substitute the output directory printed by the bindings script and a simulator UDID from the list.

```bash
brew install xcodegen
rustup target add aarch64-apple-ios aarch64-apple-ios-sim
scripts/build-ios-bindings.sh
apps/ios/generate-project.sh target/ios-bindings.YOUR_OUTPUT
xcrun simctl list devices available
xcodebuild -project apps/ios/OpenNAS.xcodeproj -scheme OpenNAS \
  -destination 'platform=iOS Simulator,id=YOUR_SIMULATOR_UDID' \
  -parallel-testing-enabled NO \
  CODE_SIGN_IDENTITY=- CODE_SIGN_STYLE=Manual DEVELOPMENT_TEAM= test
```

The GitHub Actions job selects an installed iPhone simulator and runs the same test command. It uses Xcode 26.3 and ad hoc signing so the simulator test host can access its Keychain without a development team. The PhotoKit job implementation requires Xcode 27.

## Device signing and capabilities

1. In Certificates, Identifiers & Profiles, register `com.example.opennas` for the app and `com.example.opennas.background-upload` for the extension. Use your own prefix and keep the extension ID under the app ID. Update their bundle identifiers in `apps/ios/project.yml`.
2. Create the App Group `group.com.example.opennas` and enable it on both IDs. Update `OPENNAS_APP_GROUP_ID` in the `Device` build configuration. That configuration sets `OPENNAS_APP_GROUP` and gives both targets the same group entitlements.
3. Enable Keychain Sharing for both targets. Set `OPENNAS_KEYCHAIN_GROUP` to your shared group, with the `$(AppIdentifierPrefix)` prefix. The default suffix is `com.example.opennas`. Neither the group ID nor the Keychain access group contains a credential.
4. Enable Background processing on the app. The generated Info.plist permits `$(PRODUCT_BUNDLE_IDENTIFIER).verify`.
5. Select the `OpenNAS-Device` scheme and set your Apple development team on both targets. Use automatic development signing on the device.
6. For PhotoKit uploads, use Xcode 27 or later and set `OPENNAS_PHOTOKIT_BASE` to the HTTPS NAS collection or a parent collection when generating the project. Apple's Generic Extension template uses `EXAppExtensionAttributes.EXExtensionPointIdentifier` and a top-level `BackgroundUploadURLBase` for network access validation. The app uses the URLSession fallback on iOS 26, with a limited Photos library, or when the configured destination is outside that base. [Apple PhotoKit documentation](https://developer.apple.com/documentation/photokit/uploading-asset-resources-in-the-background)

```bash
OPENNAS_PHOTOKIT_BASE='https://nas.example.invalid/webdav/backup/' \
  apps/ios/generate-project.sh target/ios-bindings.YOUR_OUTPUT
```

Keep development certificates and profiles in Xcode. CI signing stays disabled. Release signing belongs to a separate manual workflow.

## Gate D checklist

- [ ] Enable the PhotoKit extension with full library access and inspect the job lifecycle in Resource Upload Test Mode.
- [ ] Confirm Apple accepts the configured base and that the NAS honors WebDAV conditional PUT. Use a direct collection URL and check redirects with both Apple-managed upload APIs.
- [ ] Check acknowledgement, lost callbacks, 412 conflicts and authentication failures. PhotoKit exposes terminal state, headers and sanitized errors. URLSession supplies the HTTP status.
- [ ] Switch NAS usernames with uploads active and check that callbacks update the submitting account. Reopen that account and verify the uploaded items.
- [ ] Back up a large video (> 4 GiB) with URLSession while the app is suspended. Confirm the relaunch hook records completion and removes the export.
- [ ] Verify OS trust for the NAS. Use a publicly trusted certificate or install and trust your NAS CA on the device. Both background executors use system trust.
- [ ] Check App Group database locking, shared Keychain access after first unlock and BGProcessingTask verification when the app is suspended.
- [ ] Restore a photo, video, and RAW image. Check creation date and location in Photos. Live Photo resources are backed up individually. A paired video is restored as a video. Adjustment sidecars have no standalone Photos import.

The Photos screen scans available resources when you start a run. The OS can finish submitted uploads after you pause the queue. Pausing stops submissions and cancels the current scan. Verification still has to complete before an upload appears as backed up.
