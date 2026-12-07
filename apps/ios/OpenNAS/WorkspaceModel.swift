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

    private(set) var destination: NASDestination?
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
            let storage = try SharedStorage()
            let next = try NASDestination(address)
            guard destination == nil || destination == next else { throw FfiError.DestinationMismatch }
            let credentials = NASCredentials(username: username, password: password)
            guard !username.isEmpty, !username.contains(":"), !password.isEmpty,
                  !username.unicodeScalars.contains(where: CharacterSet.controlCharacters.contains)
            else { throw AppIssue.keychain }
            engine = nil
            let candidate = try openEngine(storage: storage, destination: next)
            try await candidate.connectSession(username: credentials.username, password: credentials.password)
            try KeychainStore().save(credentials)
            try storage.save(next)
            engine = candidate
            destination = next
            queueEnabled = try storage.queueEnabled()
            status = BackupStatus(snapshot: try await candidate.status())
            return true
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
    }

    func run() {
        guard scanTask == nil, !working, canReadPhotos, engine != nil else { return }
        scanTask = Task {
            defer { scanTask = nil }
            await scanAndQueue()
        }
    }

    func pause() {
        do {
            try SharedStorage().setQueueEnabled(false)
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

    func enterBackgroundEvents() async {
        // Reconcile promptly on a background URLSession wake. The processing task
        // owns network verification and filling the next batch.
        _ = await maintain(verify: false, fill: false)
        AppDelegate.scheduleVerification()
    }

    @discardableResult
    func maintain(verify: Bool, fill: Bool) async -> Bool {
        guard !working else { return false }
        working = true
        needsReconciliation = false
        defer { finishWork() }
        do {
            let storage = try SharedStorage()
            guard let engine = try await loadEngine(storage) else { return true }
            try await service(engine: engine, storage: storage, verify: verify, fill: fill)
            return !Task.isCancelled
        } catch is CancellationError {
            return false
        } catch {
            message = Self.safeMessage(error)
            return false
        }
    }

    private func scanAndQueue() async {
        guard let engine, !working else { return }
        working = true
        unreadable = 0
        message = nil
        defer { finishWork() }
        do {
            let storage = try SharedStorage()
            try storage.setQueueEnabled(true)
            queueEnabled = true
            try await engine.resume()
            let scanner = PhotoLibraryScanner(library: PhotoKitLibrary(), makeHasher: engine.beginAssetHash)
            var scanned = 0
            unreadable = try await scanner.scan { resource, digest in
                let id = try await engine.enqueueAsset(
                    sourceKind: "photokit", sourceId: resource.sourceID, size: digest.size,
                    mtimeUnix: resource.mtime, sha256Hex: digest.sha256Hex, remoteNameHint: resource.filename
                )
                guard let itemID = UUID(uuidString: id) else { throw AppIssue.sourceUnavailable }
                try storage.write(resource, to: storage.file(itemID, in: storage.assets))
                scanned += 1
                if scanned == 1 || scanned.isMultiple(of: 20) {
                    try await service(engine: engine, storage: storage, verify: needsReconciliation, fill: true)
                }
            }
            try await service(engine: engine, storage: storage, verify: true, fill: true)
        } catch is CancellationError {
            status = try? BackupStatus(snapshot: await engine.status())
        } catch {
            message = Self.safeMessage(error)
            status = try? BackupStatus(snapshot: await engine.status())
        }
        AppDelegate.scheduleVerification()
    }

    private func service(engine: MobileEngine, storage: SharedStorage, verify: Bool, fill: Bool) async throws {
        needsReconciliation = false
        let active = try await uploads.reconcile(engine: engine, storage: storage)
        if verify {
            try await withTaskCancellationHandler {
                try Task.checkCancellation()
                _ = try await engine.verifyPending()
            } onCancel: {
                try? engine.cancelRun()
            }
        }
        status = BackupStatus(snapshot: try await engine.status())
        if fill, queueEnabled, canReadPhotos, status?.pauseMessage == nil {
            try await submitReady(engine: engine, storage: storage, capacity: max(0, 20 - active))
            status = BackupStatus(snapshot: try await engine.status())
        }
        if needsReconciliation { AppDelegate.scheduleVerification() }
    }

    private func submitReady(engine: MobileEngine, storage: SharedStorage, capacity: Int) async throws {
        guard capacity > 0, let destination,
              let credentials = try KeychainStore().load() else { return }
        let usePhotoKit = PhotoUploadAvailability.enable(for: destination)
        var remaining = capacity
        for interrupted in [true, false] {
            var offset: UInt32 = 0
            while remaining > 0 && queueEnabled {
                try Task.checkCancellation()
                let page = try await engine.externalQueue(interrupted: interrupted, offset: offset)
                var submitted = 0
                for item in page {
                    try Task.checkCancellation()
                    guard queueEnabled, remaining > 0 else { return }
                    guard let id = UUID(uuidString: item.id),
                          let resource = try storage.read(PhotoResource.self, from: storage.file(id, in: storage.assets)),
                          resource.sourceID == item.sourceId else { continue }
                    do {
                        // Check before claiming to leave a removed or changed original alone.
                        _ = try resource.resolve()
                    } catch AppIssue.sourceUnavailable {
                        continue
                    }
                    if try await uploads.submit(
                        item, resource: resource, engine: engine, storage: storage,
                        usePhotoKit: usePhotoKit, credentials: credentials
                    ) {
                        remaining -= 1
                        submitted += 1
                    }
                }
                if page.count < 100 { break }
                offset += UInt32(page.count - submitted)
            }
        }
    }

    private func loadEngine(_ storage: SharedStorage) async throws -> MobileEngine? {
        if let engine { return engine }
        destination = try storage.destination()
        queueEnabled = try storage.queueEnabled()
        guard let destination else { return nil }
        guard let credentials = try KeychainStore().load() else { throw AppIssue.keychain }
        let candidate = try openEngine(storage: storage, destination: destination)
        try await candidate.startSession(username: credentials.username, password: credentials.password)
        engine = candidate
        return candidate
    }

    private func openEngine(storage: SharedStorage, destination: NASDestination) throws -> MobileEngine {
        let config = destination.config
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
