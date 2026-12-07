import Foundation

private struct UploadCompletion: Codable {
    let identity: TransferIdentity
    let status: UInt16
    let etag: String?
}

final class BackgroundSessionDelegate: NSObject, URLSessionTaskDelegate, @unchecked Sendable {
    var didComplete: (@Sendable () -> Void)?
    var didFinishEvents: (@Sendable () -> Void)?

    func urlSession(_ session: URLSession, task: URLSessionTask, didCompleteWithError error: Error?) {
        guard let request = task.originalRequest, let identity = TransferIdentity(request) else { return }
        let response = task.response as? HTTPURLResponse
        let status: UInt16
        if error == nil, let response, response.url == request.url, let code = UInt16(exactly: response.statusCode) {
            status = code
        } else {
            // A transfer with no authoritative HTTP response is retryable in Rust.
            status = 503
        }
        let completion = UploadCompletion(
            identity: identity, status: status,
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

    func reconcile(engine: MobileEngine, storage: SharedStorage) async throws -> Int {
        let candidates = try await engine.externalCandidates()
        let tasks = await session.allTasks
        let taskIDs = Set(tasks.compactMap(\.taskDescription))
        let photoIDs = try storage.files(in: storage.photos).map { $0.0.uuidString.lowercased() }

        for (id, path) in try storage.files(in: storage.completions) {
            guard let completion = try storage.read(UploadCompletion.self, from: path),
                  completion.identity.jobID == id else { continue }
            try await engine.reportExternalOutcome(
                jobId: completion.identity.jobKey, generation: completion.identity.generation,
                status: completion.status, etag: completion.etag
            )
            try storage.delete(path)
        }

        let activeIDs = taskIDs.union(photoIDs)
        _ = try await engine.reconcileExternal(candidates: candidates, activeJobIds: Array(activeIDs))
        let stillClaimed = Set(try await engine.externalCandidates().map(\.jobId))
        for path in try FileManager.default.contentsOfDirectory(at: storage.exports, includingPropertiesForKeys: nil) {
            let name = path.lastPathComponent
            if UUID(uuidString: name) != nil, !activeIDs.contains(name), !stillClaimed.contains(name) {
                try storage.delete(path)
            }
        }
        return activeIDs.count
    }

    func submit(
        _ item: FfiWorkspaceItem, resource: PhotoResource, engine: MobileEngine,
        storage: SharedStorage, usePhotoKit: Bool, credentials: NASCredentials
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
                let request = try TransferPlanRequestBuilder().request(for: plan, jobID: jobID, credentials: credentials)
                let file = storage.export(jobID)
                try await PhotoKitLibrary().export(resource, to: file)
                try Task.checkCancellation()
                guard try storage.queueEnabled() else { throw CancellationError() }
                let upload = session.uploadTask(with: request, fromFile: file)
                upload.taskDescription = jobID.uuidString.lowercased()
                upload.resume()
            }
            return true
        } catch is CancellationError {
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
