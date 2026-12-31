import Foundation
import Observation
import Photos

struct BackupStatus {
    enum State: String, CaseIterable, Identifiable {
        case discovered, queued, transferring, interrupted, uploaded, verifying, verified, failed, cancelled

        var id: Self { self }
        var label: String {
            switch self {
            case .uploaded: return "Awaiting verification"
            case .verified: return "Backed up"
            default: return rawValue.capitalized
            }
        }
    }

    let snapshot: FfiStatus

    var backedUp: UInt64 { count(.verified) }
    func count(_ state: State) -> UInt64 { snapshot.countsByState[state.rawValue, default: 0] }

    /// Set when an error stopped some items, so a failed backup never looks finished.
    var failureMessage: String? {
        switch snapshot.notBackedUp {
        case 0: return nil
        case 1: return "1 item was not backed up."
        default: return "\(snapshot.notBackedUp.formatted()) items were not backed up."
        }
    }

    var pauseMessage: String? {
        switch snapshot.pausedReason {
        case .authRequired: return "Update NAS credentials to resume."
        case .storageFull: return "Free NAS storage to resume."
        case .some: return "The backup queue is paused."
        case nil: return nil
        }
    }
}

@MainActor
@Observable
final class WorkspaceModel {
    static let shared = WorkspaceModel()

    private(set) var account: NASAccount?
    var destination: NASDestination? { account?.destination }
    private(set) var status: BackupStatus?
    private(set) var working = false
    private(set) var queueEnabled = false
    private(set) var permission = PHPhotoLibrary.authorizationStatus(for: .readWrite)
    private(set) var unreadable = 0
    private(set) var engine: MobileEngine?
    var message: String?

    @ObservationIgnored private let uploads = BackgroundUploadCoordinator()
    @ObservationIgnored private var scanTask: Task<Void, Never>?
    @ObservationIgnored private var needsReconciliation = false
    @ObservationIgnored var isActive = false

    var canReadPhotos: Bool { permission == .authorized || permission == .limited }
    var canBackUpPhotos: Bool { destination?.allowsBackgroundUploads ?? true }

    func launchUploadSession() {
        uploads.reconnect(onCompletion: {
            Task { @MainActor in
                await WorkspaceModel.shared.uploadDidComplete()
            }
        }, onEventsFinished: {
            Task { @MainActor in await AppDelegate.finishURLSessionEvents() }
        })
    }

    func restoreUploadSession() { uploads.restoreSession() }

    func connect(address: String, username: String, password: String) async -> Bool {
        guard !working else { return false }
        working = true
        defer { finishWork() }
        message = nil
        do {
            let shared = try SharedStorage()
            let credentials = NASCredentials(username: username, password: password)
            guard !username.isEmpty, !username.contains(":"), !password.isEmpty,
                  !username.unicodeScalars.contains(where: CharacterSet.controlCharacters.contains)
            else { throw AppIssue.keychain }
            let next = try NASAccount(address: address, username: username)
            let storage = try shared.forAccount(next.id)
            // Rotating the password needs to release the existing lease on this store.
            if account?.id == next.id {
                engine = nil
                status = nil
            }
            let candidate = try openEngine(storage: storage, account: next)
            try await candidate.connectSession(username: credentials.username, password: credentials.password)
            let nextStatus = BackupStatus(snapshot: try await candidate.status())
            let nextQueueEnabled = try storage.queueEnabled()
            try KeychainStore(account: next).save(credentials)
            try shared.select(next)
            engine = candidate
            account = next
            queueEnabled = nextQueueEnabled
            status = nextStatus
            unreadable = 0
            needsReconciliation = true
            return true
        } catch {
            message = Self.safeMessage(error)
            if engine == nil { needsReconciliation = true }
            return false
        }
    }

    /// Links a companion the user just confirmed.
    func link(_ inspection: PairingInspection, deviceName: String) async -> Bool {
        // Returning from the companion's page in Safari starts maintenance. Let it finish first.
        for _ in 0..<100 where working { try? await Task.sleep(for: .milliseconds(100)) }
        guard !working else {
            message = "OpenNAS is still busy with the current NAS. Paste the link again in a moment."
            return false
        }
        working = true
        defer { finishWork() }
        message = nil
        do {
            let shared = try SharedStorage()
            let secret = try DeviceSecret.generate()
            let paired = try await inspection.claim(deviceName: deviceName, secret: secret)
            let next: NASAccount
            do {
                next = try NASAccount(address: paired.baseUrl, username: paired.username,
                                      pinnedSHA256: paired.pinnedSha256)
                // The NAS already lists this device. Keep its login before anything else can fail.
                try KeychainStore(account: next).save(
                    NASCredentials(username: paired.username, password: secret)
                )
                try shared.select(next)
            } catch {
                message = "This device's login could not be saved. Revoke it on the NAS, then link again."
                return false
            }
            let engine = try await loadEngine(try shared.forAccount(next.id), account: next)
            status = BackupStatus(snapshot: try await engine.status())
            unreadable = 0
            return true
        } catch FfiError.Operation(kind: _, message: let reason) {
            message = reason
            return false
        } catch {
            message = Self.safeMessage(error)
            return false
        }
    }

    func activate() async {
        permission = PHPhotoLibrary.authorizationStatus(for: .readWrite)
        _ = await maintain(verify: true, fill: true)
    }

    func requestPhotosAccess() async {
        permission = await PHPhotoLibrary.requestAuthorization(for: .readWrite)
        _ = await maintain(verify: false, fill: false)
    }

    func run() {
        guard scanTask == nil, !working, canReadPhotos, canBackUpPhotos, engine != nil else { return }
        scanTask = Task {
            defer { scanTask = nil }
            await scanAndQueue()
        }
    }

    func pause() {
        guard let account else { return }
        do {
            try SharedStorage().forAccount(account.id).setQueueEnabled(false)
            queueEnabled = false
            scanTask?.cancel()
            try engine?.cancelRun()
        } catch {
            message = Self.safeMessage(error)
        }
    }

    private func uploadDidComplete() async {
        needsReconciliation = true
        if !working {
            _ = await maintain(verify: isActive, fill: isActive)
        }
        AppDelegate.scheduleVerification()
    }

    private func finishWork() {
        working = false
        if needsReconciliation {
            Task { @MainActor in _ = await maintain(verify: isActive, fill: isActive) }
        }
    }

    var backgroundOutcomesPersisted: Bool { uploads.eventsPersisted }

    func finishReceivingBackgroundEvents() async throws {
        try await uploads.finishedReceivingEvents()
    }

    func enterBackgroundEvents() async {
        // Reconcile promptly on a background URLSession wake. The processing task
        // owns network verification and filling the next batch.
        needsReconciliation = true
        _ = await maintain(verify: false, fill: false)
        AppDelegate.scheduleVerification()
    }

    @discardableResult
    func maintain(verify: Bool, fill: Bool) async -> Bool {
        guard !working else { return false }
        working = true
        needsReconciliation = false
        defer {
            if backgroundOutcomesPersisted { AppDelegate.acknowledgeBackgroundEvents() }
            finishWork()
        }
        do {
            let shared = try SharedStorage()
            guard let account = try shared.selectedAccount() else {
                _ = try await uploads.reconcileCompletions(shared: shared, redirected: showRedirectAlert)
                return true
            }
            let storage = try shared.forAccount(account.id)
            let engine = try await loadEngine(storage, account: account)
            try await service(engine: engine, account: account, storage: storage, shared: shared,
                              verify: verify, fill: fill)
            return !Task.isCancelled
        } catch is CancellationError {
            return false
        } catch {
            message = Self.safeMessage(error)
            return false
        }
    }

    private func scanAndQueue() async {
        guard let engine, let account, account.destination.allowsBackgroundUploads, !working else { return }
        working = true
        unreadable = 0
        message = nil
        defer { finishWork() }
        do {
            let shared = try SharedStorage()
            let storage = try shared.forAccount(account.id)
            try storage.setQueueEnabled(true)
            queueEnabled = true
            try await engine.resume()
            _ = try await engine.retryFailed()
            let scanner = PhotoLibraryScanner(library: PhotoKitLibrary(), makeHasher: engine.beginAssetHash)
            var scanned = 0
            unreadable = try await scanner.scan { resource, digest in
                _ = try await engine.enqueueAsset(
                    sourceKind: "photokit", sourceId: resource.sourceID, sourceLocator: resource.encodeLocator(),
                    size: digest.size, mtimeUnix: resource.mtime, sha256Hex: digest.sha256Hex,
                    remoteNameHint: resource.filename
                )
                scanned += 1
                if scanned == 1 || scanned.isMultiple(of: 20) {
                    try await service(engine: engine, account: account, storage: storage, shared: shared,
                                      verify: needsReconciliation, fill: true)
                }
            }
            try await service(engine: engine, account: account, storage: storage, shared: shared,
                              verify: true, fill: true)
        } catch is CancellationError {
            status = try? BackupStatus(snapshot: await engine.status())
        } catch {
            message = Self.safeMessage(error)
            status = try? BackupStatus(snapshot: await engine.status())
        }
        AppDelegate.scheduleVerification()
    }

    private func service(
        engine: MobileEngine, account: NASAccount, storage: SharedStorage, shared: SharedStorage,
        verify: Bool, fill: Bool
    ) async throws {
        needsReconciliation = false
        permission = PHPhotoLibrary.authorizationStatus(for: .readWrite)
        let active = try await uploads.reconcile(
            engine: engine, account: account, storage: storage, shared: shared,
            allowReadback: verify, redirected: showRedirectAlert
        )
        let canFill = fill && queueEnabled && canReadPhotos && account.destination.allowsBackgroundUploads
        let photoKit = canFill ? PhotoUploadAvailability.enable(for: account.destination)
                              : PhotoUploadAvailability.isEnabled(for: account.destination)
        let backlog = try await uploads.photoBacklog(
            engine: engine, storage: storage, usePhotoKit: photoKit, allowTimedFallback: canFill
        )
        if verify {
            try await withTaskCancellationHandler {
                try Task.checkCancellation()
                _ = try await engine.verifyPending()
            } onCancel: {
                try? engine.cancelRun()
            }
        }
        status = BackupStatus(snapshot: try await engine.status())
        if canFill, queueEnabled, status?.pauseMessage == nil {
            let capacity = max(0, 20 - active)
            // Bound provisioned PhotoKit plans separately from submitted jobs.
            let stagingRoom = backlog.usePhotoKit ? max(0, 20 - backlog.planned) : capacity
            try await submitReady(
                engine: engine, account: account, storage: storage, shared: shared,
                usePhotoKit: backlog.usePhotoKit, capacity: min(capacity, stagingRoom)
            )
            status = BackupStatus(snapshot: try await engine.status())
        }
        if needsReconciliation { AppDelegate.scheduleVerification() }
    }

    private func showRedirectAlert() {
        message = "The server redirected uploads. Use a direct WebDAV URL or fix the NAS or reverse proxy configuration."
    }

    private func submitReady(
        engine: MobileEngine, account: NASAccount, storage: SharedStorage, shared: SharedStorage,
        usePhotoKit: Bool, capacity: Int
    ) async throws {
        guard capacity > 0, let credentials = try KeychainStore(account: account).load() else { return }
        var remaining = capacity
        defer { if remaining < capacity { AppDelegate.scheduleVerification() } }
        let pageSize: UInt32 = 100
        var after: String?
        while remaining > 0 && queueEnabled {
            try Task.checkCancellation()
            let page = try await engine.externalEligible(after: after, limit: pageSize)
            for item in page {
                try Task.checkCancellation()
                guard queueEnabled, remaining > 0 else { return }
                guard let resource = try PhotoResource.decodeLocator(item, legacyStorage: storage) else { continue }
                do {
                    // Check before claiming to leave a removed or changed original alone.
                    _ = try resource.resolve()
                } catch AppIssue.sourceUnavailable {
                    continue
                }
                if try await uploads.submit(
                    item, resource: resource, engine: engine, shared: shared, storage: storage,
                    usePhotoKit: usePhotoKit, account: account, credentials: credentials
                ) { remaining -= 1 }
            }
            guard page.count == Int(pageSize) else { break }
            after = page.last?.id
        }
    }

    private func loadEngine(_ storage: SharedStorage, account: NASAccount) async throws -> MobileEngine {
        if let engine, self.account?.id == account.id { return engine }
        engine = nil
        status = nil
        self.account = account
        queueEnabled = try storage.queueEnabled()
        guard let credentials = try KeychainStore(account: account).load() else { throw AppIssue.keychain }
        let candidate = try openEngine(storage: storage, account: account)
        try await candidate.startSession(username: credentials.username, password: credentials.password)
        engine = candidate
        return candidate
    }

    private func openEngine(storage: SharedStorage, account: NASAccount) throws -> MobileEngine {
        let config = account.destination.config
        return try MobileEngine.open(dbPath: storage.database.path, config: config, deviceLabel: config.deviceLabel)
    }

    static func safeMessage(_ error: Error) -> String {
        switch error {
        case FfiError.EngineBusy: return "The backup store is already open."
        case FfiError.DestinationMismatch: return "The backup store belongs to another NAS collection."
        case FfiError.Operation(kind: .authRequired, message: _): return "Check your NAS username and password."
        case FfiError.Operation(kind: .storageFull, message: _): return "The NAS is out of space."
        case FfiError.Operation(kind: .forbidden, message: _): return "Access to this NAS collection was denied."
        case FfiError.Operation(kind: .invalidInput, message: _), AppIssue.invalidServer:
            return "Enter a valid HTTPS WebDAV collection."
        case AppIssue.keychain, AppIssue.keychainStatus: return "NAS credentials are unavailable. Check Settings and try again."
        case AppIssue.restoreUnavailable: return "This resource could not be imported into Photos."
        case AppIssue.sourceUnavailable: return "This Photos resource is no longer available."
        default: return "The operation could not finish. Check the NAS connection and try again."
        }
    }
}
