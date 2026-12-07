import Foundation
import Testing
@testable import OpenNAS

@Test(arguments: [7, 20, 35])
func photoBatchEnforcesBothJobLimits(osLimit: Int) async throws {
    let store = FakeJobStore(jobLimit: osLimit)
    let limit = min(osLimit, 20)
    var batch = PhotoJobBatch(store: store, activeCount: limit - 1)
    let request = URLRequest(url: try #require(URL(string: "https://127.0.0.1/dav/photo.jpg")))
    let photo = resource(type: 1, filename: "photo.jpg")

    let submitted = try await batch.create(request, resource: photo) { true }
    #expect(submitted)
    let overLimit = try await batch.create(request, resource: photo) { true }
    #expect(!overLimit)
    #expect(batch.activeCount == limit)
    #expect(store.events == ["create"])
}

@Test func photoBatchAcknowledgesOnlyAfterOutcomeIsRecorded() async throws {
    let store = FakeJobStore(jobLimit: 20)
    var batch = PhotoJobBatch(store: store, activeCount: 20)

    do {
        _ = try await batch.acknowledge("terminal-job") {
            store.events.append("failed report")
            throw UploadTestError.failedReport
        }
        Issue.record("Reporting failure must propagate")
    } catch UploadTestError.failedReport {}
    #expect(store.events == ["failed report"])
    #expect(!batch.hasCapacity)

    store.removesJob = false
    let unconfirmed = try await batch.acknowledge("terminal-job") { store.events.append("report") }
    #expect(!unconfirmed)
    #expect(!batch.hasCapacity)

    store.removesJob = true
    let acknowledged = try await batch.acknowledge("terminal-job") { store.events.append("report") }
    #expect(acknowledged)
    #expect(batch.hasCapacity)
    #expect(store.events == ["failed report", "report", "acknowledge terminal-job", "report", "acknowledge terminal-job"])
}

@Test func terminalCompletionCleansExportOnlyAfterSuccessfulReconciliation() async throws {
    let (container, shared) = try testStorage()
    defer { try? FileManager.default.removeItem(at: container) }
    let account = try NASAccount(address: "https://127.0.0.1/dav", username: "fixture")
    let storage = try shared.forAccount(account.id)
    let id = UUID()
    let exported = storage.export(id)
    let journal = shared.file(id, in: shared.completions)
    let completion = UploadCompletion(
        accountID: account.id, identity: TransferIdentity(itemID: UUID(), jobID: id, generation: 3),
        status: 204, etag: nil
    )
    let files = FileManager.default
    try Data([1, 2, 3]).write(to: exported)
    try shared.write(completion, to: journal)

    do {
        try await completion.reconcile(in: storage, shared: shared, journal: journal) {
            throw UploadTestError.failedReport
        }
        Issue.record("Reporting failure must propagate")
    } catch UploadTestError.failedReport {}
    #expect(files.fileExists(atPath: exported.path))
    #expect(files.fileExists(atPath: journal.path))

    try await completion.reconcile(in: storage, shared: shared, journal: journal) {
        #expect(files.fileExists(atPath: exported.path))
        #expect(files.fileExists(atPath: journal.path))
    }
    #expect(!files.fileExists(atPath: exported.path))
    #expect(!files.fileExists(atPath: journal.path))
}

@Test func completionCleanupPreservesUnresolvedExports() async throws {
    let (container, shared) = try testStorage()
    defer { try? FileManager.default.removeItem(at: container) }
    let account = try NASAccount(address: "https://127.0.0.1/dav", username: "fixture")
    let storage = try shared.forAccount(account.id)
    let jobID = UUID()
    let completed = storage.export(jobID)
    let unresolved = storage.export(UUID())
    let unrelated = storage.exports.appendingPathComponent("unrelated")
    for file in [completed, unresolved, unrelated] { try Data().write(to: file) }
    let identity = TransferIdentity(itemID: UUID(), jobID: jobID, generation: 9)
    let submission = UploadSubmission(
        accountID: account.id, identity: identity, plannedURL: account.destination.endpoint,
        exportName: completed.lastPathComponent
    )
    try shared.writeSubmission(submission, taskID: 3)
    let reopened = try SharedStorage(container: container)
    #expect(try reopened.submission(3)?.identity == identity)

    let completion = UploadCompletion(accountID: account.id, identity: identity, status: 201, etag: nil, taskID: 3)
    try reopened.recordOutcome(completion)
    try await completion.reconcile(
        in: storage, shared: reopened, journal: reopened.file(jobID, in: reopened.completions)
    ) {}
    #expect(!FileManager.default.fileExists(atPath: completed.path))
    #expect(FileManager.default.fileExists(atPath: unresolved.path))
    #expect(FileManager.default.fileExists(atPath: unrelated.path))
    #expect(try reopened.submission(3) == nil)
}

@Test(arguments: [
    "http://127.0.0.1/dav/photo.jpg", "https://localhost/dav/photo.jpg",
    "https://127.0.0.1:8443/dav/photo.jpg", "https://127.0.0.1/other/photo.jpg"
])
func redirectedCompletionFailsEvenWithSuccessStatus(response: String) throws {
    let completion = UploadCompletion.terminal(
        accountID: String(repeating: "a", count: 64),
        identity: TransferIdentity(itemID: UUID(), jobID: UUID(), generation: 1),
        plannedURL: try #require(URL(string: "https://127.0.0.1/dav/photo.jpg")),
        responseURL: try #require(URL(string: response)), status: 201, etag: #""foreign""#
    )
    #expect(completion.redirected == true)
    #expect(completion.status == nil)
    #expect(completion.etag == nil)
    if case .some(.redirected) = completion.engineOutcome {} else {
        Issue.record("Expected a redirect failure")
    }
}

@Test func completionWithoutAnAuthoritativeResponseUsesRustReadback() throws {
    let url = try #require(URL(string: "https://127.0.0.1/dav/photo.jpg"))
    let completion = UploadCompletion.terminal(
        accountID: String(repeating: "a", count: 64),
        identity: TransferIdentity(itemID: UUID(), jobID: UUID(), generation: 1),
        plannedURL: url, responseURL: nil, status: 201, etag: nil
    )
    #expect(completion.redirected == false)
    #expect(completion.engineOutcome == nil)
}

@Test func outcomeJournalRetriesItsFirstWriteFailure() throws {
    let disk = FakeOutcomeDisk()
    let identity = TransferIdentity(itemID: UUID(), jobID: UUID(), generation: 1)
    try disk.recordOutcome(UploadCompletion(accountID: "fixture", identity: identity, status: nil, etag: nil))
    #expect(disk.attempts == 2)
    #expect(disk.recorded?.identity == identity)
}

@Test func urlSessionHandoffJournalsBeforeFencingAndResuming() async throws {
    var events: [String] = []
    let submitted = try await handOffUpload {
        events.append("journal")
    } fence: {
        events.append("fence")
        return true
    } resume: {
        events.append("resume")
    }
    #expect(submitted)
    #expect(events == ["journal", "fence", "resume"])
    events = []
    let refused = try await handOffUpload {
        events.append("journal")
    } fence: {
        events.append("fence")
        return false
    } resume: {
        events.append("resume")
    }
    #expect(!refused)
    #expect(events == ["journal", "fence"])
}

@Test func photoBatchSkipsClaimsRefusedByRust() async throws {
    let store = FakeJobStore(jobLimit: 20)
    var batch = PhotoJobBatch(store: store, activeCount: 0)
    let request = URLRequest(url: try #require(URL(string: "https://127.0.0.1/dav/photo.jpg")))
    let photo = resource(type: 1, filename: "photo.jpg")
    let refused = try await batch.create(request, resource: photo) {
        store.events.append("refused")
        return false
    }
    #expect(!refused)
    #expect(batch.activeCount == 0)
    let accepted = try await batch.create(request, resource: photo) {
        store.events.append("fenced")
        return true
    }
    #expect(accepted)
    #expect(batch.activeCount == 1)
    #expect(store.events == ["refused", "fenced", "create"])
}

@Test func reporterCacheReusesOneReporterPerAccountDuringADrain() async throws {
    let (container, shared) = try testStorage()
    defer { try? FileManager.default.removeItem(at: container) }
    let first = try NASAccount(address: "https://127.0.0.1/dav", username: "first")
    let second = try NASAccount(address: "https://127.0.0.1/dav", username: "second")
    var opened: [String] = []
    var cache = UploadReporterCache<UUID> { account, _ in
        opened.append(account.id)
        return UUID()
    }
    let reporter = try await cache.reporter(for: first, storage: shared)
    let other = try await cache.reporter(for: second, storage: shared)
    let reused = try await cache.reporter(for: first, storage: shared)
    #expect(reporter == reused)
    #expect(reporter != other)
    #expect(opened == [first.id, second.id])
}

@Test func missingURLSessionTasksStayPlausibleUntilEventsDrain() {
    var drain = BackgroundEventDrain()
    let visible: Set<String> = ["live", "durable-outcome"]
    let candidates: Set<String> = ["live", "missing-until-drained", "durable-outcome"]
    #expect(drain.plausibleJobs(live: visible, awaitingEvents: candidates) == candidates)
    let finishing = drain.generation
    drain.finish(finishing)
    #expect(drain.plausibleJobs(live: visible, awaitingEvents: candidates) == visible)
    drain.begin()
    drain.finish(finishing)
    #expect(drain.plausibleJobs(live: visible, awaitingEvents: candidates) == candidates)
}

@Test func photoPlanFallsBackAfterItsGracePeriod() {
    let now = Date(timeIntervalSince1970: 1_000)
    let photo = resource(type: 1, filename: "photo.jpg")
    let plan = PhotoUploadPlan(
        jobID: UUID(), plan: FfiTransferPlan(url: "https://127.0.0.1/dav/photo.jpg",
                                            method: "PUT", headers: [:], claimGeneration: 1),
        asset: photo, plannedAt: now
    )
    #expect(!plan.needsFallback(at: now.addingTimeInterval(119)))
    #expect(plan.needsFallback(at: now.addingTimeInterval(120)))
}

func testStorage() throws -> (URL, SharedStorage) {
    let container = FileManager.default.temporaryDirectory
        .appendingPathComponent("OpenNAS-tests-\(UUID().uuidString)", isDirectory: true)
    return (container, try SharedStorage(container: container))
}

private enum UploadTestError: Error {
    case failedReport
}

private final class FakeOutcomeDisk: UploadOutcomeWriting {
    private(set) var attempts = 0
    private(set) var recorded: UploadCompletion?

    func writeOutcome(_ outcome: UploadCompletion) throws {
        attempts += 1
        guard attempts > 1 else { throw UploadTestError.failedReport }
        recorded = outcome
    }
}

private final class FakeJobStore: PhotoJobStore {
    let jobLimit: Int
    var removesJob = true
    var events: [String] = []

    init(jobLimit: Int) { self.jobLimit = jobLimit }

    func acknowledge(_ job: String) async throws -> Bool {
        events.append("acknowledge \(job)")
        return removesJob
    }

    func resolve(_ resource: PhotoResource) throws -> PhotoResource { resource }

    func create(_ request: URLRequest, resource: PhotoResource) async throws {
        events.append("create")
    }
}
