import Foundation

#if compiler(>=6.3) && OPENNAS_PHOTOKIT_SDK
import ExtensionFoundation
import Photos
import Synchronization

@available(iOS 27, *)
final class BackgroundUploadExtension: PHBackgroundResourceUploadJobExtension {
    private let terminating = Atomic(false)

    required init() {}

    func willTerminate() async {
        terminating.store(true, ordering: .releasing)
    }

    func processJobs() async -> PHBackgroundResourceUploadProcessingResult {
        guard #available(iOS 27, *) else { return .completed }
        do {
            let storage = try SharedStorage()
            guard let destination = try storage.destination(), PhotoUploadAvailability.contains(destination.endpoint)
            else { return .completed }
            let reporter = try ExternalReporter.open(dbPath: storage.database.path, config: destination.config)
            let library = PHPhotoLibrary.shared()
            let jobs = currentJobs()

            // A create can commit before the extension records submission. Adopt it by
            // the job identity in the request before attempting to create anything.
            for job in jobs.values {
                try checkTermination()
                guard let identity = TransferIdentity(job.destination) else { continue }
                let file = storage.file(identity.jobID, in: storage.photos)
                if var pending = try storage.read(PhotoUploadPlan.self, from: file), !pending.submitted {
                    pending.submitted = true
                    try storage.write(pending, to: file)
                }
            }

            var outstanding = jobs.count
            for job in jobs.values where job.state == .succeeded || job.state == .failed {
                try checkTermination()
                guard let identity = TransferIdentity(job.destination) else { continue }
                // PhotoKit exposes a terminal state, headers and a sanitized error.
                // It does not expose the HTTP status. Preserve the ETag only on success.
                let authenticatedFailure = (job.error as? URLError)?.code == .userAuthenticationRequired
                let status: UInt16 = job.state == .succeeded ? 200 : (authenticatedFailure ? 401 : 503)
                try await reporter.reportExternalOutcome(
                    jobId: identity.jobKey, generation: identity.generation, status: status,
                    etag: job.state == .succeeded ? job.responseHeaderFields?["etag"] : nil
                )

                // Acknowledge only after Rust records the generation-fenced outcome.
                try await library.performChanges {
                    guard let change = PHAssetResourceUploadJobChangeRequest(for: job) else { return }
                    change.acknowledge()
                }
                if currentJobs()[job.localIdentifier] == nil {
                    try storage.delete(storage.file(identity.jobID, in: storage.photos))
                    outstanding -= 1
                }
            }

            for (jobID, file) in try storage.files(in: storage.photos) {
                try checkTermination()
                guard let pending = try storage.read(PhotoUploadPlan.self, from: file) else { continue }
                if pending.submitted {
                    if !jobs.values.contains(where: { TransferIdentity($0.destination)?.jobID == jobID }) {
                        try storage.delete(file)
                    }
                    continue
                }
                guard outstanding < min(20, PHAssetResourceUploadJob.jobLimit),
                      try storage.queueEnabled(),
                      let credentials = try KeychainStore().load()
                else { break }

                let request = try TransferPlanRequestBuilder().request(
                    for: pending.plan, jobID: jobID, credentials: credentials
                )
                guard let url = request.url, PhotoUploadAvailability.contains(url),
                      let identity = TransferIdentity(request) else { throw AppIssue.invalidRequest }
                let resource: PHAssetResource
                do {
                    resource = try pending.asset.resolve()
                } catch AppIssue.sourceUnavailable {
                    try await reporter.reportExternalOutcome(
                        jobId: identity.jobKey, generation: identity.generation, status: 503, etag: nil
                    )
                    try storage.delete(file)
                    continue
                }
                try await library.performChanges {
                    _ = PHAssetResourceUploadJobChangeRequest.creationRequestForJob(
                        destination: request, resource: resource
                    )
                }
                var submitted = pending
                submitted.submitted = true
                try storage.write(submitted, to: file)
                outstanding += 1
            }
            return outstanding > 0 ? .processing : .completed
        } catch PHPhotosError.limitExceeded {
            return .processing
        } catch is CancellationError {
            return .processing
        } catch {
            return .failure
        }
    }

    private func checkTermination() throws {
        if terminating.load(ordering: .acquiring) { throw CancellationError() }
    }

    private func currentJobs() -> [String: PHAssetResourceUploadJob] {
        var jobs: [String: PHAssetResourceUploadJob] = [:]
        for action: PHAssetResourceUploadJob.Action in [.process, .retry, .acknowledge] {
            let result = PHAssetResourceUploadJob.fetchJobs(action: action, options: nil)
            for index in 0..<result.count {
                let job = result.object(at: index)
                jobs[job.localIdentifier] = job
            }
        }
        return jobs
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
