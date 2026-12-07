import Foundation
import Testing
@testable import OpenNAS

@Test func requestPreservesPlanHeadersAndKeepsCredentialsOutOfDiagnostics() throws {
    let item = UUID()
    let job = UUID()
    let plan = FfiTransferPlan(
        url: "https://127.0.0.1/webdav/photo.jpg", method: "PUT",
        headers: ["If-None-Match": "*", "X-OpenNAS-Transfer-Id": item.uuidString, "X-Test": "preserved"],
        claimGeneration: 9
    )
    let credentials = NASCredentials(username: "synthetic-user", password: "synthetic-password")
    let request = try TransferPlanRequestBuilder().request(for: plan, jobID: job, credentials: credentials)
    #expect(request.httpMethod == "PUT")
    #expect(request.url?.absoluteString == plan.url)
    for (header, value) in plan.headers { #expect(request.value(forHTTPHeaderField: header) == value) }
    #expect(TransferIdentity(request) == TransferIdentity(itemID: item, jobID: job, generation: 9))
    let authorization = "Basic " + Data("synthetic-user:synthetic-password".utf8).base64EncodedString()
    #expect(request.value(forHTTPHeaderField: "Authorization") == authorization)
    let diagnostics = String(reflecting: credentials) + String(reflecting: plan)
    #expect(!diagnostics.contains("synthetic-user"))
    #expect(!diagnostics.contains("synthetic-password"))
    #expect(!diagnostics.contains(authorization))
}

@Test func keychainRoundTripsUpdatesAndDeletesGenericPassword() throws {
    let keychain = KeychainStore(service: "OpenNAS.test." + UUID().uuidString, accessGroup: nil)
    defer { try? keychain.delete() }
    #expect(try keychain.load() == nil)
    let initial = NASCredentials(username: "fixture", password: "first")
    try keychain.save(initial)
    #expect(try keychain.load() == initial)
    let updated = NASCredentials(username: "fixture", password: "second")
    try keychain.save(updated)
    #expect(try keychain.load() == updated)
    try keychain.delete()
    #expect(try keychain.load() == nil)
}

@Test func backedUpCountUsesOnlyVerifiedState() {
    let status = BackupStatus(snapshot: FfiStatus(
        countsByState: ["queued": 3, "transferring": 4, "uploaded": 7, "verifying": 11, "verified": 2],
        backedUp: 23, pausedReason: nil
    ))
    #expect(status.backedUp == 2)
    #expect(status.count(.uploaded) == 7)
    #expect(status.count(.verifying) == 11)
    #expect(status.count(.failed) == 0)
}

@Test func scannerFeedsEachResourcesChunksInOrder() async throws {
    let photo = resource(type: 1, filename: "live.heic")
    let pairedVideo = resource(type: 9, filename: "live.mov")
    let raw = resource(type: 4, filename: "live.dng")
    let scanner = PhotoLibraryScanner(
        library: FakeLibrary(resources: [photo, pairedVideo, raw]),
        makeHasher: { FakeHasher() }
    )
    var queued: [PhotoResource] = []
    let unreadable = try await scanner.scan { resource, digest in
        queued.append(resource)
        #expect(digest.sha256Hex == resource.filename + " tail")
        #expect(digest.size == UInt64(resource.filename.utf8.count + 5))
    }
    #expect(unreadable == 0)
    #expect(queued == [photo, pairedVideo, raw])
    #expect(Set(queued.map(\.sourceID)).count == 3)
}

private func resource(type: Int, filename: String) -> PhotoResource {
    PhotoResource(assetID: "asset", type: type, ordinal: 0, filename: filename,
                  contentType: "public.data", modifiedAt: nil, createdAt: nil, location: nil)
}

private struct FakeLibrary: PhotoLibraryReading {
    let resources: [PhotoResource]

    func forEachResource(_ visit: (PhotoResource) async throws -> Void) async throws {
        for resource in resources { try await visit(resource) }
    }

    func read(_ resource: PhotoResource, receive: @escaping @Sendable (Data) throws -> Void) async throws {
        try receive(Data(resource.filename.utf8))
        try receive(Data(" tail".utf8))
    }
}

private final class FakeHasher: PhotoHashing, @unchecked Sendable {
    private let lock = NSLock()
    private var bytes = Data()

    func update(chunk: Data) {
        lock.lock()
        defer { lock.unlock() }
        bytes.append(chunk)
    }

    func finish() -> FfiHashResult {
        lock.lock()
        defer { lock.unlock() }
        return FfiHashResult(sha256Hex: String(decoding: bytes, as: UTF8.self), size: UInt64(bytes.count))
    }
}
