# ADR-0005: iOS background upload feasibility and strategy

Status: Accepted (desk research). **Physical-device validation pending (Gate D).**
Research date: 2026-12-06. Sources: Apple Photos framework documentation, iOS 27 SDK diffs, and open-source adopters (Nextcloud iOS PR #4279, YAIIU PR #80, Shoebox), plus Apple Developer Forums thread 806834.

## Questions and findings

### 1. PhotoKit background resource upload (`com.apple.photos.background-upload`)
- **Availability:** `PHAssetResourceUploadJob` and `PHAssetResourceUploadJobChangeRequest` were introduced in iOS 26.1. In the iOS 27 SDK, `PHBackgroundResourceUploadExtension` is deprecated in favour of `PHBackgroundResourceUploadJobExtension`. The host app enables the feature with `PHPhotoLibrary.setUploadJobExtensionEnabled(_:)`, which requires **full** photo library access and an extension registered at the `com.apple.photos.background-upload` extension point.
- **Model:** inside the extension, the app creates jobs with `createJob(destination: URLRequest, resource: PHAssetResource)`. The OS performs the upload of the **original resource bytes** to that request at times it chooses. Jobs are fetched by action (`.process`, `.retry`, `.acknowledge`). Finished jobs must be **acknowledged**, otherwise they keep occupying slots up to `PHAssetResourceUploadJob.jobLimit`, and creating more fails with `PHPhotosError.limitExceeded`.
- **Dynamic NAS address:** the destination is a full `URLRequest` built at runtime. Nextcloud builds authenticated WebDAV `PUT` URLs to arbitrary user-configured servers, which confirms a user-supplied host works. The prompt mentioned a `BackgroundUploadURLBase` Info.plist requirement. **It could not be confirmed:** no Apple documentation, SDK diff or adopter code we found references it. **Action (Gate D / first Xcode session):** check the Info.plist keys required by the extension template in Xcode 27. If a fixed URL base is required, the PhotoKit path is limited to a user-configured base URL captured at extension-enable time. That remains workable because the NAS address is configured once.
- **Authentication and request customization:** the app controls URL, method and headers (including `Authorization`) but **not the body**. Bytes can't be transformed, so client-side encryption is incompatible with this path (open radar FB23870865). The request, including the auth header, is persisted by the Photos subsystem. See threat T5.
- **Resumability:** no resumable or chunked upload semantics. Each job is a single request. That is acceptable for WebDAV `PUT` + `If-None-Match: *`.
- **Known pitfalls from adopters:** unacknowledged jobs exhaust `jobLimit` and silently stall uploads (YAIIU). Faulting `job.resource` for stale jobs created before an OS upgrade can raise an uncatchable Objective-C exception, so the asset/transfer identity must be encoded in the request itself (we use an `X-OpenNAS-Transfer-Id` header and a deterministic URL). Live Photo pairs need per-resource tracking. The extension's `process()` may never be called during development without a correct extension-point registration (Apple forum 806834).

### 2. Background `URLSession`
- `URLSessionConfiguration.background(withIdentifier:)` upload tasks must upload **from a file**, not a stream. The asset resource is first exported with `PHAssetResourceManager.writeData(for:toFile:)` into the app's container. That costs temporary disk space equal to the asset, and the app deletes the temp export after reconciliation.
- Auth works with an `Authorization` header set on the request, which is also persisted by `nsurlsessiond`. Background sessions don't reliably support delegate-based auth challenges, so header-based auth is used.
- Large videos benefit because the OS continues transfers while the app is suspended. The app is relaunched (`handleEventsForBackgroundURLSession`) to process completions.
- Available on every supported iOS version and on the simulator (with limitations). This is the **universal fallback**.

### 3. App Groups and shared state
- The extension and app share an App Group container holding the SQLite DB (ADR-0004) and a small job-index table. The extension writes outcomes with short transactions. The app runs reconciliation and verification.
- App Groups require a provisioning profile, so they can't be validated in unsigned simulator CI. The simulator build uses the app container, behind a compile-time flag (`APPLE_SETUP.md`).

### 4. Lifecycle
- The PhotoKit extension runs at OS discretion (power, network, thermal). The app can't force execution. `BGProcessingTask` is used for verification passes (download + hash), with requirements of network connectivity and preferably external power.
- Verification of externally uploaded items happens only when the app or a BG task runs. Items show "Verifying" until then, which is the honest state.

## Decision
1. **Minimum deployment target: iOS/iPadOS 26.0.**
2. **Primary background path on iOS 27+:** the PhotoKit background-upload extension (`PHBackgroundResourceUploadJobExtension`), with `PUT` + `If-None-Match: *` to a planned final path. At most 20 active jobs. Acknowledge only after the outcome is durably recorded. Transfer id in header and URL.
3. **Fallback on iOS 26.x, when full library access is denied, or when the extension is disabled:** a background `URLSession` upload-from-file of exported resources, plus foreground engine uploads while the app is open.
4. The Rust engine exposes the external-executor API: `plan_external_transfer`, `report_external_outcome`, `list_external_in_flight` and `verify_pending`. It does not need different behaviour per path.
5. Large-asset local hashing on iOS streams `PHAssetResourceManager.requestData` chunks into a Rust `StreamingHasher` over FFI. Byte chunks are passed, never file handles.

## Unresolved physical-device risks (must stay "unverified")
- Whether the `BackgroundUploadURLBase` (or similar) key exists, and whether it constrains destinations.
- The actual cadence of extension execution, and the behaviour with self-signed or pinned TLS. **Major risk:** OS-managed transfers use the system trust store, so a certificate pinned only inside our Rust verifier won't be honoured by `nsurlsessiond` or Photos. Users with self-signed NAS certs may need to install a configuration profile with their NAS CA, or use a publicly trusted certificate (for example via the NAS's Let's Encrypt support). Documented in `APPLE_SETUP.md`.
- UGREEN server handling of `If-None-Match: *` and large single PUTs (> 4 GiB videos).
- Cross-process SQLite locking between the app and the extension under memory pressure.
- Jetsam limits on the extension's memory.

## Amendment 1 (2026-12-07, after the P3-3 review)
- **Handoff fencing belongs to Rust.** An external claim has two sub-phases: *planned* (Rust has issued a plan and nothing has been submitted to the OS) and *submitted* (Swift has handed it to PhotoKit or URLSession). Swift calls `mark_submitted(job_id, generation)` immediately **before** handing the job to the OS. Rust refuses it if the claim has expired, been superseded, or the queue is paused, and Swift then must not submit. Unsubmitted claims can be released at any time (`release_unsubmitted(job_id, generation)`), for example when Photos access drops from Full to Limited, so they never block the fallback path. Only *submitted* claims count against OS capacity.
- **Outcome classification belongs to Rust.** When the OS reports an ambiguous failure (no HTTP status, or a generic PhotoKit error), Swift calls `report_external_indeterminate(job_id, generation)`. Rust then classifies the outcome itself: it does a stat and hash readback of the final path, and either verifies the item (412 / already present), pauses the queue, or retries. Swift never makes up an HTTP status.
- **Redirects (accepted residual risk).** Background `URLSession` and PhotoKit transfers are OS-managed. The app can't refuse a redirect before the body is sent. Mitigation: after completion, a `response.url` that differs from the planned URL in scheme, host, port or path is reported as a failure (the item isn't verified). The app shows a "server redirected uploads" alert and recommends fixing the NAS or reverse-proxy configuration. This is the same trust level as the NAS itself (threat T2). The foreground engine path disables redirects entirely.
- **Durable before OS.** The submission identity (job id, generation, export path) is journaled to disk **before** `resume()` or job creation. Outcome journaling is retried and never uses `try?`. An export whose claim has no recorded outcome is never swept.
