import Foundation
import OSLog

private struct SessionCompletion: Sendable {
    let taskID: Int
    let taskDescription: String?
    let requestIdentity: TransferIdentity?
    let requestAccountID: String?
    let requestURL: URL?
    let responseURL: URL?
    let status: UInt16?
    let etag: String?

    func journal(in storage: SharedStorage) throws {
        let submission = try storage.submission(taskID)
        let account: String
        let identity: TransferIdentity
        let plannedURL: URL
        if let submission, submission.agrees(with: requestIdentity, description: taskDescription),
           requestAccountID == nil || requestAccountID == submission.accountID {
            account = submission.accountID
            identity = submission.identity
            plannedURL = submission.plannedURL
        } else {
            // Tasks created by the previous app version have request headers
            // but no local submission record.
            guard let requestAccountID, let requestIdentity, let requestURL else { return }
            account = requestAccountID
            identity = requestIdentity
            plannedURL = requestURL
        }
        try storage.recordOutcome(.terminal(
            accountID: account, identity: identity, plannedURL: plannedURL, responseURL: responseURL,
            status: status, etag: etag, taskID: taskID
        ))
    }
}

final class BackgroundSessionDelegate: NSObject, URLSessionTaskDelegate, @unchecked Sendable {
    var didComplete: (@Sendable () -> Void)?
    var didFinishEvents: (@Sendable () -> Void)?
    private let lock = NSLock()
    private var pending: [Int: SessionCompletion] = [:]
    private let logger = Logger(subsystem: "org.opennas.client", category: "UploadJournal")

    func urlSession(_ session: URLSession, task: URLSessionTask, didCompleteWithError error: Error?) {
        let request = task.originalRequest
        let response = task.response as? HTTPURLResponse
        let status = error == nil ? response.flatMap { UInt16(exactly: $0.statusCode) } : nil
        let completion = SessionCompletion(
            taskID: task.taskIdentifier, taskDescription: task.taskDescription,
            requestIdentity: request.flatMap { TransferIdentity($0) },
            requestAccountID: request.flatMap { TransferPlanRequestBuilder.accountID(in: $0) },
            requestURL: request?.url,
            responseURL: task.response?.url, status: status, etag: response?.value(forHTTPHeaderField: "ETag")
        )
        lock.lock()
        pending[completion.taskID] = completion
        lock.unlock()
        do {
            try flush()
        } catch {
            // Keep the callback in memory for a subsequent drain. The export
            // and claim remain protected by the on-disk submission.
            logger.error("Could not persist a background upload outcome")
        }
        didComplete?()
    }

    func flush() throws {
        lock.lock()
        defer { lock.unlock() }
        guard !pending.isEmpty else { return }
        let storage = try SharedStorage()
        for id in Array(pending.keys) {
            try pending[id]?.journal(in: storage)
            pending[id] = nil
        }
    }

    func urlSessionDidFinishEvents(forBackgroundURLSession session: URLSession) {
        didFinishEvents?()
    }
}

struct UploadReporterCache<Reporter> {
    let open: (NASAccount, SharedStorage) async throws -> Reporter
    private var reporters: [String: Reporter] = [:]

    init(open: @escaping (NASAccount, SharedStorage) async throws -> Reporter) {
        self.open = open
    }

    mutating func reporter(for account: NASAccount, storage: SharedStorage) async throws -> Reporter {
        if let reporter = reporters[account.id] { return reporter }
        let reporter = try await open(account, storage)
        reporters[account.id] = reporter
        return reporter
    }
}

@MainActor
final class BackgroundUploadCoordinator {
    static var sessionID: String { (Bundle.main.bundleIdentifier ?? "org.opennas.client") + ".webdav" }
    private let delegate = BackgroundSessionDelegate()
    private var drain = BackgroundEventDrain()
    private var finishingEvents: UInt?
    private(set) var eventsPersisted = false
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

    func restoreSession() {
        drain.begin()
        finishingEvents = nil
        eventsPersisted = false
        _ = session
    }

    func finishedReceivingEvents() async throws {
        finishingEvents = drain.generation
        try await flushOutcomes()
    }

    private func flushOutcomes() async throws {
        let finishing = finishingEvents
        try await Task.detached { [delegate] in try delegate.flush() }.value
        if let finishing, finishing == finishingEvents {
            drain.finish(finishing)
            eventsPersisted = true
            finishingEvents = nil
        }
    }

    func reconcile(
        engine: MobileEngine, account: NASAccount, storage: SharedStorage, shared: SharedStorage,
        allowReadback: Bool, redirected: () -> Void
    ) async throws -> Int {
        // Fence missing-job recovery against claims made after the OS snapshot.
        let candidates = try await engine.externalCandidates()
        let tasks = await session.allTasks
        let liveTasks = try tasks.compactMap { task -> (accountID: String, jobID: String)? in
            let requestIdentity = task.originalRequest.flatMap { TransferIdentity($0) }
            if let submission = try shared.submission(task.taskIdentifier),
               submission.agrees(with: requestIdentity, description: task.taskDescription) {
                return (submission.accountID, submission.identity.jobKey)
            }
            guard let request = task.originalRequest,
                  let accountID = TransferPlanRequestBuilder.accountID(in: request),
                  let requestIdentity else { return nil }
            return (accountID, requestIdentity.jobKey)
        }
        let taskIDs = Set(liveTasks.filter { $0.accountID == account.id }.map { $0.jobID })
        let photoIDs = Set(try storage.files(in: storage.photos).map { $0.0.uuidString.lowercased() })

        let deferred = try await reconcileCompletions(
            shared: shared, selected: (account.id, engine), allowReadback: allowReadback, redirected: redirected
        )
        let knownJobs = taskIDs.union(photoIDs).union(deferred)
        let plausible = drain.plausibleJobs(live: knownJobs, awaitingEvents: Set(candidates.map(\.jobId)))
        _ = try await engine.reconcileExternal(candidates: candidates, activeJobIds: Array(plausible))

        let stillClaimed = Set(try await engine.externalCandidates().map(\.jobId))
        let otherAccounts = Set(liveTasks.filter { $0.accountID != account.id }.map { $0.jobID })
        return stillClaimed.union(otherAccounts).count
    }

    func reconcileCompletions(
        shared: SharedStorage, selected: (id: String, engine: MobileEngine)? = nil,
        allowReadback: Bool = false, redirected: () -> Void
    ) async throws -> Set<String> {
        try await flushOutcomes()
        var deferred: Set<String> = []
        var cache = UploadReporterCache<ExternalReporter> { account, storage in
            try await Task.detached {
                try ExternalReporter.open(dbPath: storage.database.path, config: account.destination.config)
            }.value
        }
        for (id, path) in try shared.files(in: shared.completions) {
            guard let completion = try shared.read(UploadCompletion.self, from: path),
                  completion.identity.jobID == id,
                  let account = try shared.account(completion.accountID) else { continue }
            let storage = try shared.forAccount(account.id)
            let jobID = completion.identity.jobKey
            let generation = completion.identity.generation
            if let outcome = completion.engineOutcome {
                let reporter = try await cache.reporter(for: account, storage: storage)
                try await completion.reconcile(in: storage, shared: shared, journal: path) {
                    try await reporter.reportExternalOutcome(jobId: jobID, generation: generation, outcome: outcome)
                }
                if completion.redirected == true { redirected() }
            } else if let selected, selected.id == account.id {
                if allowReadback {
                    try await completion.reconcile(in: storage, shared: shared, journal: path) {
                        try await selected.engine.reportExternalIndeterminate(jobId: jobID, generation: generation)
                    }
                } else {
                    deferred.insert(jobID)
                }
            }
        }
        return deferred
    }

    func photoBacklog(
        engine: MobileEngine, storage: SharedStorage, usePhotoKit: Bool, allowTimedFallback: Bool
    ) async throws -> (usePhotoKit: Bool, planned: Int) {
        let submitted = Set(try await engine.externalCandidates().map(\.jobId))
        let now = Date()
        let plans = try storage.files(in: storage.photos).compactMap { id, file -> (PhotoUploadPlan, URL)? in
            guard let plan = try storage.read(PhotoUploadPlan.self, from: file), plan.jobID == id,
                  !submitted.contains(id.uuidString.lowercased()) else { return nil }
            return (plan, file)
        }
        let usePhotoKit = usePhotoKit && !(allowTimedFallback && plans.contains { $0.0.needsFallback(at: now) })
        guard !usePhotoKit else { return (true, plans.count) }

        for (plan, file) in plans {
            let jobID = plan.jobID.uuidString.lowercased()
            if try await engine.releaseUnsubmitted(jobId: jobID, generation: plan.generation) {
                try storage.delete(file)
            } else if !(try await engine.externalCandidates().contains { $0.jobId == jobID }) {
                // A stale plan may already have expired or completed. Recheck
                // for a submission that raced the release before discarding it.
                try storage.delete(file)
            }
        }
        return (false, 0)
    }

    func submit(
        _ item: FfiWorkspaceItem, resource: PhotoResource, engine: MobileEngine, shared: SharedStorage,
        storage: SharedStorage, usePhotoKit: Bool, account: NASAccount, credentials: NASCredentials
    ) async throws -> Bool {
        try Task.checkCancellation()
        guard account.destination.allowsBackgroundUploads else { return false }
        let jobID = UUID()
        let jobKey = jobID.uuidString.lowercased()
        let plan: FfiTransferPlan
        do {
            plan = try await engine.planExternal(itemId: item.id, jobId: jobKey)
        } catch FfiError.Operation(kind: .notFound, message: _) {
            // Rust may have verified a duplicate or excluded an item that's not yet due.
            return false
        }
        let file = storage.export(jobID)
        var task: URLSessionUploadTask?
        var identity: TransferIdentity?
        do {
            try Task.checkCancellation()
            guard try storage.queueEnabled() else { throw CancellationError() }
            if usePhotoKit, let url = URL(string: plan.url), PhotoUploadAvailability.contains(url) {
                try storage.write(
                    PhotoUploadPlan(jobID: jobID, plan: plan, asset: resource),
                    to: storage.file(jobID, in: storage.photos)
                )
                return true
            }
            let request = try TransferPlanRequestBuilder().request(
                for: plan, jobID: jobID, accountID: account.id, credentials: credentials
            )
            guard let claim = TransferIdentity(request), let url = request.url else { throw AppIssue.invalidRequest }
            identity = claim
            do {
                try await PhotoKitLibrary().export(resource, to: file)
            } catch {
                try Task.checkCancellation()
                throw AppIssue.sourceUnavailable
            }
            try Task.checkCancellation()
            guard try storage.queueEnabled() else { throw CancellationError() }
            let upload = session.uploadTask(with: request, fromFile: file)
            upload.taskDescription = jobKey
            task = upload
            let submitted = try await handOffUpload {
                try shared.writeSubmission(
                    UploadSubmission(accountID: account.id, identity: claim, plannedURL: url,
                                     exportName: file.lastPathComponent),
                    taskID: upload.taskIdentifier
                )
            } fence: {
                try await engine.markSubmitted(jobId: jobKey, generation: plan.claimGeneration)
            } resume: {
                drain.begin()
                upload.resume()
            }
            guard submitted else { throw AppIssue.submissionRefused }
            return true
        } catch {
            // This task was never resumed. A cancellation callback can only
            // race with release of the unsubmitted claim, which Rust ignores.
            task?.cancel()
            _ = try await engine.releaseUnsubmitted(jobId: jobKey, generation: plan.claimGeneration)
            if let task, let identity { try shared.deleteSubmission(task.taskIdentifier, matching: identity) }
            try storage.delete(file)
            if error is CancellationError { throw error }
            if case AppIssue.submissionRefused = error { return false }
            if case AppIssue.sourceUnavailable = error { return false }
            throw error
        }
    }
}
