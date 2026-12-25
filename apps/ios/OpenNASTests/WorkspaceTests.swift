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
    let account = try NASAccount(address: "https://127.0.0.1/webdav/", username: credentials.username)
    let request = try TransferPlanRequestBuilder().request(
        for: plan, jobID: job, accountID: account.id, credentials: credentials
    )
    #expect(request.httpMethod == "PUT")
    #expect(request.url?.absoluteString == plan.url)
    for (header, value) in plan.headers { #expect(request.value(forHTTPHeaderField: header) == value) }
    #expect(TransferIdentity(request) == TransferIdentity(itemID: item, jobID: job, generation: 9))
    #expect(TransferPlanRequestBuilder.accountID(in: request) == account.id)
    let authorization = "Basic " + Data("synthetic-user:synthetic-password".utf8).base64EncodedString()
    #expect(request.value(forHTTPHeaderField: "Authorization") == authorization)
    let diagnostics = String(reflecting: credentials) + String(reflecting: plan)
    #expect(!diagnostics.contains("synthetic-user"))
    #expect(!diagnostics.contains("synthetic-password"))
    #expect(!diagnostics.contains(authorization))
}

@Test func keychainRoundTripsUpdatesAndDeletesGenericPassword() throws {
    let address = "https://127.0.0.1/dav"
    let account = try NASAccount(address: address, username: "fixture")
    let other = try NASAccount(address: address, username: "another")
    let service = "OpenNAS.test." + UUID().uuidString
    let keychain = KeychainStore(account: account, service: service, accessGroup: nil)
    let otherKeychain = KeychainStore(account: other, service: service, accessGroup: nil)
    defer {
        try? keychain.delete()
        try? otherKeychain.delete()
    }
    #expect(try keychain.load() == nil)
    let initial = NASCredentials(username: "fixture", password: "first")
    try keychain.save(initial)
    #expect(try keychain.load() == initial)
    #expect(try otherKeychain.load() == nil)
    let otherCredentials = NASCredentials(username: "another", password: "independent")
    try otherKeychain.save(otherCredentials)
    let updated = NASCredentials(username: "fixture", password: "second")
    try keychain.save(updated)
    #expect(try keychain.load() == updated)
    #expect(try otherKeychain.load() == otherCredentials)
    try keychain.delete()
    #expect(try keychain.load() == nil)
    #expect(try otherKeychain.load() == otherCredentials)
}

@Test func accountIdentityMatchesDesktopAndIsolatesStorage() throws {
    let (container, shared) = try testStorage()
    defer { try? FileManager.default.removeItem(at: container) }
    let account = try NASAccount(address: "HTTPS://127.0.0.1:443/dav", username: "fixture")
    let normalized = try NASAccount(address: "https://127.0.0.1/dav/", username: "fixture")
    let other = try NASAccount(address: "https://127.0.0.1/dav/", username: "Fixture")
    let differentCollection = try NASAccount(address: "https://127.0.0.1/other/", username: "fixture")

    #expect(account == normalized)
    #expect(account.id == "90daeab5e94bd9c952c08064fca48c84e97650373048498815d678fdcfda742b")
    #expect(account.id != other.id)
    #expect(account.id != differentCollection.id)
    let storage = try shared.forAccount(account.id)
    let otherStorage = try shared.forAccount(other.id)
    #expect(storage.database.lastPathComponent == "backup-\(account.id).sqlite3")
    #expect(storage.database != otherStorage.database)
    try storage.setQueueEnabled(true)
    #expect(try storage.queueEnabled())
    #expect(try otherStorage.queueEnabled() == false)
    try shared.select(account)
    try shared.select(other)
    #expect(try shared.selectedAccount() == other)
    #expect(try shared.account(account.id) == account)
}

@Test func backedUpCountUsesOnlyVerifiedState() {
    let status = BackupStatus(snapshot: FfiStatus(
        countsByState: ["queued": 3, "transferring": 4, "uploaded": 7, "verifying": 11, "verified": 2],
        backedUp: 23, pausedReason: nil, notBackedUp: 0
    ))
    #expect(status.failureMessage == nil)
    #expect(status.backedUp == 2)
    #expect(status.count(.uploaded) == 7)
    #expect(status.count(.verifying) == 11)
    #expect(status.count(.failed) == 0)
}

@Test func stoppedItemsAreReportedAsNotBackedUp() {
    func message(_ count: UInt64) -> String? {
        BackupStatus(snapshot: FfiStatus(
            countsByState: [:], backedUp: 0, pausedReason: nil, notBackedUp: count
        )).failureMessage
    }
    #expect(message(0) == nil)
    #expect(message(1) == "1 item was not backed up.")
    #expect(message(12) == "12 items were not backed up.")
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

func resource(type: Int, filename: String) -> PhotoResource {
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


@Test func rustLocatorSuppliesPhotoResourceWithoutASidecar() throws {
    let (container, storage) = try testStorage()
    defer { try? FileManager.default.removeItem(at: container) }
    let photo = resource(type: 1, filename: "image.jpg")
    let item = FfiWorkspaceItem(
        id: UUID().uuidString, sourceId: photo.sourceID, sourceLocator: try photo.encodeLocator(),
        path: "Photos/image.jpg", bytes: 4, verifiedAt: nil
    )
    #expect(try PhotoResource.decodeLocator(item, legacyStorage: storage) == photo)
}

@Test func linkedAccountKeepsItsPinAndNeverAllowsBackgroundUploads() throws {
    let (container, shared) = try testStorage()
    defer { try? FileManager.default.removeItem(at: container) }
    let pin = String(repeating: "3f", count: 32)
    let linked = try NASAccount(address: "https://127.0.0.1:8443/dav/", username: "device-1", pinnedSHA256: pin)
    try shared.select(linked)
    let restored = try #require(try shared.selectedAccount())
    #expect(restored == linked)
    #expect(restored.destination.config.trust == .pinnedLeafSha256(sha256Hex: pin))
    #expect(!restored.destination.allowsBackgroundUploads)
    #expect(!PhotoUploadAvailability.isEnabled(for: restored.destination))
    #expect(!PhotoUploadAvailability.enable(for: restored.destination))

    let manual = try NASAccount(address: "https://127.0.0.1:8443/dav/", username: "fixture")
    #expect(manual.destination.config.trust == .systemRoots)
    #expect(manual.destination.allowsBackgroundUploads)
    #expect(throws: (any Error).self) {
        try NASAccount(address: "https://127.0.0.1:8443/dav/", username: "device-1", pinnedSHA256: "damaged")
    }
}

@Test func accountSavedBeforePinsStillDecodesWithSystemTrust() throws {
    let id = String(repeating: "a", count: 64)
    let saved = #"{"id":"\#(id)","destination":{"endpoint":"https://127.0.0.1/dav/"}}"#
    let account = try JSONDecoder().decode(NASAccount.self, from: Data(saved.utf8))
    #expect(account.id == id)
    #expect(account.destination.pinnedSHA256 == nil)
}

@Test func deviceSecretsAreFreshUnpaddedBase64URL() throws {
    let first = try DeviceSecret.generate()
    #expect(first.utf8.count == 43)
    #expect(first.allSatisfy { $0.isASCII && ($0.isLetter || $0.isNumber || $0 == "-" || $0 == "_") })
    #expect(try DeviceSecret.generate() != first)
}

@Test func invalidPairingLinkIsRefusedBeforeAnyConnection() async {
    await #expect(throws: FfiError.self) { _ = try await inspectPairingLink(link: "https://127.0.0.1/") }
}

@Test func openedFilesAreClearedTogether() throws {
    let folder = try OpenedFiles.newFolder()
    try Data([1]).write(to: folder.appendingPathComponent("note.txt"))
    OpenedFiles.clear()
    #expect(!FileManager.default.fileExists(atPath: folder.path))
}

@Test func scanContinuesPastResourcesThatCannotBeQueued() async throws {
    let names = ["first.jpg", "taken.plist", "invalid.jpg", "last.jpg"]
    let scanner = PhotoLibraryScanner(
        library: FakeLibrary(resources: names.map { resource(type: 1, filename: $0) }),
        makeHasher: { FakeHasher() }
    )
    var queued: [String] = []
    let skipped = try await scanner.scan { resource, _ in
        switch resource.filename {
        case "taken.plist": throw FfiError.Operation(kind: .conflict, message: "")
        case "invalid.jpg": throw FfiError.Operation(kind: .invalidInput, message: "")
        default: queued.append(resource.filename)
        }
    }
    #expect(queued == ["first.jpg", "last.jpg"])
    #expect(skipped == 2)
}
