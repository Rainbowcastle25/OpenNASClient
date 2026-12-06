# Apple setup (do this after getting a paid Apple Developer account)

Nothing here blocks development. CI builds an **unsigned simulator** app. Features are labelled as one of: **implemented** (code exists), **compiled** (builds in CI), **simulator-tested** (tests pass on the simulator), or **unverified (requires physical device)**.

## 1. Account and identifiers
1. Enroll in the Apple Developer Program.
2. In Certificates, Identifiers & Profiles, create these App IDs (replace `com.example` with your own reverse-DNS prefix):
   - `com.example.opennas`: main app
   - `com.example.opennas.background-upload`: PhotoKit background-upload extension
3. Create the App Group `group.com.example.opennas` and enable it on both IDs. The shared SQLite DB lives there (ADR-0004).
4. Enable the **Background Modes** capability (background fetch/processing) on the app, and add `BGTaskSchedulerPermittedIdentifiers` to Info.plist (exact values are listed in Phase 3 docs).
5. Enable **Keychain Sharing** with a shared access group if the extension needs credentials to build `Authorization` headers.

## 2. Signing
- Use automatic signing in Xcode with your team for local device builds.
- Signing in CI stays disabled. A manual `workflow_dispatch` release workflow will be added later, gated on repository secrets you create yourself. Never commit certificates or profiles.

## 3. Things to verify on a device (Gate D checklist)
- [ ] The Xcode 27 "Photos Background Upload" extension template: are there required Info.plist keys (for example a URL base)? Record them in ADR-0005.
- [ ] `PHPhotoLibrary.setUploadJobExtensionEnabled(true)` succeeds with full library access.
- [ ] Jobs upload to the NAS WebDAV URL, `If-None-Match: *` is honoured by UGREEN, and acknowledgement frees slots.
- [ ] Background `URLSession` fallback uploads large videos (> 4 GiB) while the app is suspended.
- [ ] TLS: OS-managed transfers trust your NAS certificate. If the NAS uses a self-signed certificate, either enable the NAS's Let's Encrypt certificate or install your NAS CA as a configuration profile (Settings → General → About → Certificate Trust Settings). In-app certificate pinning does **not** apply to OS background transfers.
- [ ] App and extension share the App Group DB without lock errors.
- [ ] Restore to the Photos library preserves creation date and location.

## 4. Simulator-only CI (works today without an account)
`xcodebuild -scheme OpenNAS -destination 'platform=iOS Simulator,name=iPhone 17' CODE_SIGNING_ALLOWED=NO build test` (added in Phase 3).
