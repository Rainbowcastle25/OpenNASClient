import Foundation

#if compiler(>=6.3) && OPENNAS_PHOTOKIT_SDK
import ExtensionFoundation
import Photos
import Synchronization

@available(iOS 27, *)
final class BackgroundUploadExtension: PHBackgroundResourceUploadJobExtension {
    private static let processing = Atomic(false)
    private let terminating = Atomic(false)

    required init() {}

    func willTerminate() async {
        terminating.store(true, ordering: .releasing)
    }

    func processJobs() async -> PHBackgroundResourceUploadProcessingResult {
        guard !Self.processing.exchange(true, ordering: .acquiringAndReleasing) else { return .processing }
        defer { Self.processing.store(false, ordering: .releasing) }
        do {
            let shared = try SharedStorage()
            let store = PhotoKitJobStore()
            let jobs = store.currentJobs()
            var batch = PhotoJobBatch(store: store, activeCount: jobs.count)
            var activeKeys: Set<String> = []

            for job in jobs {
                try checkTermination()
                guard let identity = TransferIdentity(job.destination),
                      let accountID = TransferPlanRequestBuilder.accountID(in: job.destination),
                      let account = try shared.account(accountID) else { continue }
                let storage = try shared.forAccount(account.id)
                let file = storage.file(identity.jobID, in: storage.photos)
                activeKeys.insert(identity.jobKey)
                // Adopt a job that PhotoKit created before its submission was journaled.
                if var pending = try storage.read(PhotoUploadPlan.self, from: file), !pending.submitted {
                    pending.submitted = true
                    try storage.write(pending, to: file)
                }
                guard job.state == .succeeded || job.state == .failed else { continue }

                // PhotoKit exposes terminal state, headers and a sanitized error.
                let succeeded = job.state == .succeeded
                let authFailed = (job.error as? URLError)?.code == .userAuthenticationRequired
                let reporter = try ExternalReporter.open(dbPath: storage.database.path, config: account.destination.config)
                if try await batch.acknowledge(job, after: {
                    try await reporter.reportExternalOutcome(
                        jobId: identity.jobKey, generation: identity.generation,
                        status: succeeded ? 200 : (authFailed ? 401 : 503),
                        etag: succeeded ? job.responseHeaderFields?["etag"] : nil
                    )
                }) {
                    try storage.delete(file)
                }
            }

            guard let account = try shared.selectedAccount(),
                  PhotoUploadAvailability.contains(account.destination.endpoint) else {
                return batch.activeCount > 0 ? .processing : .completed
            }
            let storage = try shared.forAccount(account.id)
            for (jobID, file) in try storage.files(in: storage.photos) {
                try checkTermination()
                guard let pending = try storage.read(PhotoUploadPlan.self, from: file), pending.jobID == jobID else {
                    continue
                }
                if pending.submitted {
                    if !activeKeys.contains(jobID.uuidString.lowercased()) { try storage.delete(file) }
                    continue
                }
                guard batch.hasCapacity, try storage.queueEnabled(),
                      try shared.selectedAccount()?.id == account.id,
                      let credentials = try KeychainStore(account: account).load() else { break }

                let request = try TransferPlanRequestBuilder().request(
                    for: pending.plan, jobID: jobID, accountID: account.id, credentials: credentials
                )
                guard let url = request.url, PhotoUploadAvailability.contains(url),
                      let identity = TransferIdentity(request) else { throw AppIssue.invalidRequest }
                do {
                    guard try await batch.create(request, resource: pending.asset) else { break }
                } catch AppIssue.sourceUnavailable {
                    let reporter = try ExternalReporter.open(dbPath: storage.database.path, config: account.destination.config)
                    try await reporter.reportExternalOutcome(
                        jobId: identity.jobKey, generation: identity.generation, status: 503, etag: nil
                    )
                    try storage.delete(file)
                    continue
                }
                var submitted = pending
                submitted.submitted = true
                try storage.write(submitted, to: file)
            }
            return batch.activeCount > 0 ? .processing : .completed
        } catch PHPhotosError.limitExceeded {
            return .processing
        } catch is CancellationError {
            return .processing
        } catch {
            return .failure
        }
    }

    private func checkTermination() throws {
        try Task.checkCancellation()
        if terminating.load(ordering: .acquiring) { throw CancellationError() }
    }
}

@available(iOS 27, *)
private struct PhotoKitJobStore: PhotoJobStore {
    private let library = PHPhotoLibrary.shared()

    var jobLimit: Int { PHAssetResourceUploadJob.jobLimit }

    func currentJobs() -> [PHAssetResourceUploadJob] {
        var jobs: [String: PHAssetResourceUploadJob] = [:]
        for action: PHAssetResourceUploadJob.Action in [.process, .retry, .acknowledge] {
            let result = PHAssetResourceUploadJob.fetchJobs(action: action, options: nil)
            for index in 0..<result.count {
                let job = result.object(at: index)
                jobs[job.localIdentifier] = job
            }
        }
        return Array(jobs.values)
    }

    func acknowledge(_ job: PHAssetResourceUploadJob) async throws -> Bool {
        try await library.performChanges {
            guard let change = PHAssetResourceUploadJobChangeRequest(for: job) else { return }
            change.acknowledge()
        }
        return !currentJobs().contains { $0.localIdentifier == job.localIdentifier }
    }

    func create(_ request: URLRequest, resource: PhotoResource) async throws {
        let assetResource = try resource.resolve()
        try await library.performChanges {
            _ = PHAssetResourceUploadJobChangeRequest.creationRequestForJob(
                destination: request, resource: assetResource
            )
        }
    }
}
#endif

@main
enum BackgroundUploadEntryPoint {
    @MainActor
    static func main() throws {
        #if compiler(>=6.3) && OPENNAS_PHOTOKIT_SDK
        // Apple's Generic Extension template supplies this protocol entry point.
        // The explicit availability wrapper still needs an Xcode 27 device build.
        if #available(iOS 27, *) { try BackgroundUploadExtension.main() }
        #endif
    }
}
