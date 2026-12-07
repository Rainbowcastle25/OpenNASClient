import Foundation

struct UploadCompletion: Codable {
    let accountID: String
    let identity: TransferIdentity
    let status: UInt16
    let etag: String?

    func reconcile(in storage: SharedStorage, journal: URL, report: () async throws -> Void) async throws {
        try await report()
        // A terminal callback releases the export once Rust has accepted its outcome.
        // Keep the journal until deletion succeeds so relaunch can retry cleanup.
        try storage.delete(storage.export(identity.jobID))
        try storage.delete(journal)
    }
}

final class BackgroundSessionDelegate: NSObject, URLSessionTaskDelegate, @unchecked Sendable {
    var didComplete: (@Sendable () -> Void)?
    var didFinishEvents: (@Sendable () -> Void)?

    func urlSession(_ session: URLSession, task: URLSessionTask, didCompleteWithError error: Error?) {
        guard let request = task.originalRequest, let identity = TransferIdentity(request),
              let accountID = TransferPlanRequestBuilder.accountID(in: request) else { return }
        let response = task.response as? HTTPURLResponse
        let status: UInt16
        if error == nil, let response, response.url == request.url, let code = UInt16(exactly: response.statusCode) {
            status = code
        } else {
            // A transfer with no authoritative HTTP response is retryable in Rust.
            status = 503
        }
        let completion = UploadCompletion(
            accountID: accountID, identity: identity, status: status,
            etag: (200..<300).contains(status) ? response?.value(forHTTPHeaderField: "ETag") : nil
        )
        if let storage = try? SharedStorage() {
            try? storage.write(completion, to: storage.file(identity.jobID, in: storage.completions))
        }
        didComplete?()
    }

    func urlSession(
        _ session: URLSession, task: URLSessionTask, willPerformHTTPRedirection response: HTTPURLResponse,
        newRequest request: URLRequest, completionHandler: @escaping (URLRequest?) -> Void
    ) {
        completionHandler(nil)
    }

    func urlSessionDidFinishEvents(forBackgroundURLSession session: URLSession) {
        didFinishEvents?()
    }
}

@MainActor
final class BackgroundUploadCoordinator {
    static var sessionID: String { (Bundle.main.bundleIdentifier ?? "com.example.opennas") + ".webdav" }
    private let delegate = BackgroundSessionDelegate()
    private lazy var session: URLSession = {
        let config = URLSessionConfiguration.background(withIdentifier: Self.sessionID)
        config.sessionSendsLaunchEvents = true
        config.httpShouldSetCookies = false
        config.httpCookieStorage = nil
        config.urlCredentialStorage = nil
        return URLSession(configuration: config, delegate: delegate, delegateQueue: nil)
    }()

    func reconnect(onCompletion: @escaping @Sendable () -> Void,
                   onEventsFinished: @escaping @Sendable () -> Void) {
        delegate.didComplete = onCompletion
        delegate.didFinishEvents = onEventsFinished
    }

    func restoreSession() { _ = session }

    func reconcile(
        engine: MobileEngine, account: NASAccount, storage: SharedStorage, shared: SharedStorage
    ) async throws -> Int {
        // Fence missing-job recovery against claims made after the OS snapshot.
        let candidates = try await engine.externalCandidates()
        let tasks = await session.allTasks
        let liveTasks = tasks.compactMap { task -> (accountID: String, jobID: String)? in
            guard let request = task.originalRequest,
                  let accountID = TransferPlanRequestBuilder.accountID(in: request),
                  let identity = TransferIdentity(request) else { return nil }
            return (accountID, identity.jobKey)
        }
        let taskIDs = liveTasks.filter { $0.accountID == account.id }.map { $0.jobID }
        let photoPlans = try storage.files(in: storage.photos)
        let photoIDs = Set(photoPlans.map { $0.0.uuidString.lowercased() })

        try await reconcileCompletions(shared: shared)
        let activeIDs = Set(taskIDs).union(photoIDs)
        _ = try await engine.reconcileExternal(candidates: candidates, activeJobIds: Array(activeIDs))
        let stillClaimed = Set(try await engine.externalCandidates().map(\.jobId))
        try storage.cleanExports(activeJobIDs: activeIDs, claimedJobIDs: stillClaimed)
        // Expired handoffs stop occupying app queue capacity even if PhotoKit
        // was disabled and never came back to process them.
        for (id, path) in photoPlans where !stillClaimed.contains(id.uuidString.lowercased()) {
            try storage.delete(path)
        }
        return Set(liveTasks.map { $0.jobID }).union(photoIDs.intersection(stillClaimed)).count
    }

    func reconcileCompletions(shared: SharedStorage) async throws {
        for (id, path) in try shared.files(in: shared.completions) {
            guard let completion = try shared.read(UploadCompletion.self, from: path),
                  completion.identity.jobID == id,
                  let account = try shared.account(completion.accountID) else { continue }
            let storage = try shared.forAccount(account.id)
            let reporter = try ExternalReporter.open(dbPath: storage.database.path, config: account.destination.config)
            try await completion.reconcile(in: storage, journal: path) {
                try await reporter.reportExternalOutcome(
                    jobId: completion.identity.jobKey, generation: completion.identity.generation,
                    status: completion.status, etag: completion.etag
                )
            }
        }
    }

    func submit(
        _ item: FfiWorkspaceItem, resource: PhotoResource, engine: MobileEngine,
        storage: SharedStorage, usePhotoKit: Bool, account: NASAccount, credentials: NASCredentials
    ) async throws -> Bool {
        try Task.checkCancellation()
        let jobID = UUID()
        let plan: FfiTransferPlan
        do {
            plan = try await engine.planExternal(itemId: item.id, jobId: jobID.uuidString.lowercased())
        } catch FfiError.Operation(kind: .notFound, message: _) {
            // Rust may have verified a duplicate or excluded an item that's not yet due.
            return false
        }
        do {
            try Task.checkCancellation()
            guard try storage.queueEnabled() else { throw CancellationError() }
            if usePhotoKit, let url = URL(string: plan.url), PhotoUploadAvailability.contains(url) {
                try storage.write(
                    PhotoUploadPlan(jobID: jobID, plan: plan, asset: resource),
                    to: storage.file(jobID, in: storage.photos)
                )
            } else {
                let request = try TransferPlanRequestBuilder().request(
                    for: plan, jobID: jobID, accountID: account.id, credentials: credentials
                )
                let file = storage.export(jobID)
                try await PhotoKitLibrary().export(resource, to: file)
                try Task.checkCancellation()
                guard try storage.queueEnabled() else { throw CancellationError() }
                let upload = session.uploadTask(with: request, fromFile: file)
                upload.resume()
            }
            return true
        } catch is CancellationError {
            let candidate = FfiExternalCandidate(jobId: jobID.uuidString.lowercased(), generation: plan.claimGeneration)
            _ = try await engine.reconcileExternal(candidates: [candidate], activeJobIds: [])
            try storage.delete(storage.export(jobID))
            throw CancellationError()
        } catch {
            // Allocation succeeded in Rust but we never submitted the request to the OS.
            // Route the failure through the engine's retry budget and remove the private export.
            try await engine.reportExternalOutcome(jobId: jobID.uuidString.lowercased(),
                                                   generation: plan.claimGeneration, status: 503, etag: nil)
            try storage.delete(storage.export(jobID))
            return false
        }
    }
}
