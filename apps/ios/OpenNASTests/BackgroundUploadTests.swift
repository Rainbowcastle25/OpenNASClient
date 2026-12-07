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

    let submitted = try await batch.create(request, resource: photo)
    #expect(submitted)
    let overLimit = try await batch.create(request, resource: photo)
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
        try await completion.reconcile(in: storage, journal: journal) {
            throw UploadTestError.failedReport
        }
        Issue.record("Reporting failure must propagate")
    } catch UploadTestError.failedReport {}
    #expect(files.fileExists(atPath: exported.path))
    #expect(files.fileExists(atPath: journal.path))

    try await completion.reconcile(in: storage, journal: journal) {
        #expect(files.fileExists(atPath: exported.path))
        #expect(files.fileExists(atPath: journal.path))
    }
    #expect(!files.fileExists(atPath: exported.path))
    #expect(!files.fileExists(atPath: journal.path))
}

@Test func exportSweepKeepsLiveJobsAndUnrelatedFiles() throws {
    let (container, shared) = try testStorage()
    defer { try? FileManager.default.removeItem(at: container) }
    let account = try NASAccount(address: "https://127.0.0.1/dav", username: "fixture")
    let storage = try shared.forAccount(account.id)
    let live = storage.export(UUID())
    let claimed = storage.export(UUID())
    let orphan = storage.export(UUID())
    let unrelated = storage.exports.appendingPathComponent("unrelated")
    for file in [live, claimed, orphan, unrelated] { try Data().write(to: file) }

    try storage.cleanExports(activeJobIDs: [live.lastPathComponent], claimedJobIDs: [claimed.lastPathComponent])
    let files = FileManager.default
    #expect(files.fileExists(atPath: live.path))
    #expect(files.fileExists(atPath: claimed.path))
    #expect(!files.fileExists(atPath: orphan.path))
    #expect(files.fileExists(atPath: unrelated.path))
}

func testStorage() throws -> (URL, SharedStorage) {
    let container = FileManager.default.temporaryDirectory
        .appendingPathComponent("OpenNAS-tests-\(UUID().uuidString)", isDirectory: true)
    return (container, try SharedStorage(container: container))
}

private enum UploadTestError: Error {
    case failedReport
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

    func create(_ request: URLRequest, resource: PhotoResource) async throws {
        events.append("create")
    }
}
