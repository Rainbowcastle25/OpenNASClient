# Apple setup

P3-3 targets iOS and iPadOS 26.0 or later. The ad hoc–signed simulator build uses the app container and its own Keychain.

PR #2 built the baseline app and extension entry point and passed four Swift tests on Xcode 26.3. The P3-3F changes have generated Swift bindings on Linux and await simulator CI. The PhotoKit job implementation needs the iOS 27 SDK to compile and a signed device build for validation.

| Feature | Implemented | Compiled on Apple SDK | Simulator-tested | Unverified on device |
| --- | --- | --- | --- | --- |
| File Workspace on iPhone and iPad, HTTPS browsing and inspector | Yes | Baseline app | Live browsing and navigation pending | Layout, Dynamic Type and VoiceOver |
| Account-scoped Keychain and SQLite, authenticated transfer requests | Yes | Baseline Keychain and request builder | Baseline Keychain and request tests passed. Account isolation and P3-3F pending | Shared Keychain access group and account switching |
| Streaming Photos scan, locator persistence and Verified-only counts | Yes | Baseline scan and status | Baseline fake-library scan and Verified-only tests passed. Locator test pending | Real library resources and iCloud downloads |
| Background URLSession handoff and reconciliation | Yes | Baseline URLSession path | Redirect, journal retry, handoff, export cleanup and drain tests added. CI pending | Suspension, relaunch, task identity and large exports |
| iOS 27 PhotoKit upload extension | Yes | Entry point on Xcode 26.3. Job APIs pending Xcode 27 | Fake job cap, submission and acknowledgement tests await CI | Registration, job creation, wake timing and acknowledgement |
| Background verification and authenticated readback | Yes | Baseline BGProcessingTask integration | Rust readback passed on Linux. Apple execution pending | BGProcessingTask launch, readback and expiration |
| Restore verified media with creation date and location | Yes | Baseline restore path | Photos import pending | Photos import and metadata fidelity |
| App Group database and upload plan handoff | Yes | Signed build pending | Account storage and journal tests await CI | Cross-process storage and locking |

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

TestFlight builds need none of this. See [TestFlight release](docs/release/testflight.md). The steps below are for development builds with the background-upload extension. Generate the project with `OPENNAS_BACKGROUND_EXTENSION=YES`.

1. In Certificates, Identifiers & Profiles, register `org.opennas.client` for the app and `org.opennas.client.background-upload` for the extension. Use your own prefix and keep the extension ID under the app ID. Update their bundle identifiers in `apps/ios/project.yml`.
2. Create the App Group `group.org.opennas.client` and enable it on both IDs. Update `OPENNAS_APP_GROUP_ID` in the `Device` build configuration. That configuration sets `OPENNAS_APP_GROUP` and gives both targets the same group entitlements.
3. Enable Keychain Sharing for both targets. Set `OPENNAS_KEYCHAIN_GROUP` to your shared group, with the `$(AppIdentifierPrefix)` prefix. The default suffix is `org.opennas.client`. Neither the group ID nor the Keychain access group contains a credential.
4. Enable Background processing on the app. The generated Info.plist permits `$(PRODUCT_BUNDLE_IDENTIFIER).verify`.
5. Select the `OpenNAS-Device` scheme and set your Apple development team on both targets. Use automatic development signing on the device.
6. For PhotoKit uploads, use Xcode 27 or later and set `OPENNAS_PHOTOKIT_BASE` to the HTTPS NAS collection or a parent collection when generating the project. Apple's Generic Extension template uses `EXAppExtensionAttributes.EXExtensionPointIdentifier` and a top-level `BackgroundUploadURLBase` for network access validation. The app uses the URLSession fallback on iOS 26, with a limited Photos library, or when the configured destination is outside that base. [Apple PhotoKit documentation](https://developer.apple.com/documentation/photokit/uploading-asset-resources-in-the-background)

```bash
OPENNAS_BACKGROUND_EXTENSION=YES OPENNAS_PHOTOKIT_BASE='https://nas.example.invalid/webdav/backup/' \
  apps/ios/generate-project.sh target/ios-bindings.YOUR_OUTPUT
```

Keep development certificates and profiles in Xcode. Pull request CI never signs. The [release workflow](docs/release/testflight.md) signs with a cloud-managed certificate.

## Gate D checklist

- [ ] Enable the PhotoKit extension with full library access and inspect the job lifecycle in Resource Upload Test Mode.
- [ ] Confirm Apple accepts the configured base and that the NAS honors WebDAV conditional PUT. Use a direct collection URL. Exercise a redirect and confirm that an observed URLSession redirect fails the claim and displays the alert.
- [ ] Check acknowledgement, lost callbacks, 412 conflicts and authentication failures. Compare PhotoKit's terminal state, headers and sanitized error with the server log. Check whether the iOS 27 SDK exposes the final response URL. Where PhotoKit provides only the requested destination, verify that Rust compares bytes at the planned path without claiming ownership.
- [ ] Switch Photos access from Full to Limited with a staged PhotoKit plan. Confirm Rust releases the unsubmitted claim and the next pass can queue it in URLSession. Leave submitted jobs active for reconciliation.
- [ ] Let the PhotoKit extension return `.completed` with an empty queue, then stage a resource. Confirm the next eligible maintenance pass after the two-minute grace period releases the unsubmitted plan and stages it in URLSession if Photos has not picked it up.
- [ ] Switch NAS usernames with uploads active and check that callbacks update the submitting account. Reopen that account and verify the uploaded items.
- [ ] Back up a large video (> 4 GiB) with URLSession while the app is suspended. Confirm the task identifier maps to the original claim after relaunch, a missing task stays plausible until delegate events drain, and the export is removed after a durable outcome. Check recovery when delivery or journal writing is interrupted.
- [ ] Verify OS trust for the NAS. Use a publicly trusted certificate or install and trust your NAS CA on the device. Both background executors use system trust.
- [ ] Check App Group database locking, shared Keychain access after first unlock and BGProcessingTask verification when the app is suspended.
- [ ] Restore a photo, video, and RAW image. Check creation date and location in Photos. Live Photo resources are backed up individually. A paired video is restored as a video. Adjustment sidecars have no standalone Photos import.

The Photos screen scans available resources when you start a run. The OS can finish submitted uploads after you pause the queue. Pausing stops submissions and cancels the current scan. Verification still has to complete before an upload appears as backed up.

Use a direct WebDAV collection. The OS can send upload bytes to a redirected destination before the app sees the final URL. OpenNAS fails the affected claim when it observes a change to the destination. PhotoKit documents the requested destination and sanitized errors, with no final response URL. The app sends ambiguous PhotoKit results through Rust readback of the planned path. [Background upload strategy](docs/decisions/0005-ios-background-upload-feasibility.md#amendment-1-2026-12-07-after-the-p3-3-review)
