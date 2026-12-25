import Foundation

enum AppIssue: Error {
    case invalidServer, keychain, sharedContainer, invalidRequest, sourceUnavailable, restoreUnavailable, submissionRefused
    /// A Security framework failure, with its OSStatus for diagnostics (never contains secrets).
    case keychainStatus(OSStatus)
}

enum SharedConfiguration {
    static func value(_ key: String) -> String? {
        guard let value = Bundle.main.object(forInfoDictionaryKey: key) as? String,
              !value.isEmpty, !value.hasPrefix("$(") else { return nil }
        return value
    }
}

struct NASDestination: Codable, Equatable, Sendable {
    let endpoint: URL
    /// SHA-256 of the companion certificate from its pairing link. Nil means iOS checks the certificate.
    let pinnedSHA256: String?
    private static let deviceLabel = "iOS"

    init(_ address: String) throws {
        guard var parts = URLComponents(string: address.trimmingCharacters(in: .whitespacesAndNewlines)),
              parts.scheme?.lowercased() == "https", let host = parts.host, !host.isEmpty,
              parts.user == nil, parts.password == nil, parts.query == nil, parts.fragment == nil
        else { throw AppIssue.invalidServer }
        parts.scheme = "https"
        parts.host = host.lowercased()
        if parts.port == 443 { parts.port = nil }
        if !parts.percentEncodedPath.hasSuffix("/") { parts.percentEncodedPath += "/" }
        guard let url = parts.url else { throw AppIssue.invalidServer }
        endpoint = url
        pinnedSHA256 = nil
    }

    init(validatedAddress: String, pinnedSHA256: String? = nil) throws {
        guard let url = URL(string: validatedAddress) else { throw AppIssue.invalidServer }
        endpoint = url
        self.pinnedSHA256 = pinnedSHA256
    }

    var config: FfiServerConfig {
        Self.config(endpoint.absoluteString, pinnedSHA256: pinnedSHA256)
    }

    /// iOS runs background uploads itself and can't check a pin, so a linked NAS gets none (ADR-0013).
    var allowsBackgroundUploads: Bool { pinnedSHA256 == nil }

    static func config(_ address: String, pinnedSHA256: String? = nil) -> FfiServerConfig {
        // Rust rejects a damaged pin. Never fall back to system trust.
        let trust: FfiTrustConfig = pinnedSHA256.map { .pinnedLeafSha256(sha256Hex: $0) } ?? .systemRoots
        return FfiServerConfig(baseUrl: address, trust: trust, deviceLabel: deviceLabel)
    }
}

struct NASAccount: Codable, Equatable, Sendable {
    let id: String
    let destination: NASDestination

    init(address: String, username: String, pinnedSHA256: String? = nil) throws {
        let config = NASDestination.config(
            address.trimmingCharacters(in: .whitespacesAndNewlines), pinnedSHA256: pinnedSHA256
        )
        let profile = try identifyNasAccount(config: config, username: username)
        id = profile.id
        destination = try NASDestination(validatedAddress: profile.baseUrl, pinnedSHA256: pinnedSHA256)
    }

    static func isValidID(_ id: String) -> Bool {
        id.utf8.count == 64 && id.utf8.allSatisfy { (48...57).contains($0) || (97...102).contains($0) }
    }
}

struct SharedStorage: Sendable {
    let root: URL
    var database: URL { root.appendingPathComponent("backup-\(root.lastPathComponent).sqlite3") }
    private var selection: URL { root.appendingPathComponent("selected-account.json") }
    private var profile: URL { root.appendingPathComponent("account.json") }
    var photos: URL { root.appendingPathComponent("photo-plans", isDirectory: true) }
    var completions: URL { root.appendingPathComponent("account-upload-completions", isDirectory: true) }
    private var submissions: URL { root.appendingPathComponent("urlsession-submissions", isDirectory: true) }
    var exports: URL { root.appendingPathComponent("upload-exports", isDirectory: true) }
    var assets: URL { root.appendingPathComponent("asset-metadata", isDirectory: true) }

    init() throws {
        let files = FileManager.default
        let container: URL
        #if OPENNAS_APP_GROUP && !targetEnvironment(simulator)
        guard let group = SharedConfiguration.value("OpenNASAppGroup"),
              let shared = files.containerURL(forSecurityApplicationGroupIdentifier: group)
        else { throw AppIssue.sharedContainer }
        container = shared
        #else
        container = try files.url(for: .applicationSupportDirectory, in: .userDomainMask,
                                  appropriateFor: nil, create: true)
        #endif
        try self.init(container: container)
    }

    init(container: URL) throws {
        var directory = container.appendingPathComponent("OpenNAS", isDirectory: true)
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true,
                                  attributes: [.protectionKey: FileProtectionType.completeUntilFirstUserAuthentication])
        var values = URLResourceValues()
        values.isExcludedFromBackup = true
        try directory.setResourceValues(values)
        root = directory
        for subdirectory in [completions, submissions] {
            try FileManager.default.createDirectory(at: subdirectory, withIntermediateDirectories: true)
        }
    }

    private init(root: URL) { self.root = root }

    func forAccount(_ id: String) throws -> SharedStorage {
        guard NASAccount.isValidID(id) else { throw AppIssue.invalidServer }
        let directory = root.appendingPathComponent("accounts", isDirectory: true)
            .appendingPathComponent(id, isDirectory: true)
        let storage = SharedStorage(root: directory)
        for subdirectory in [storage.photos, storage.exports, storage.assets] {
            try FileManager.default.createDirectory(at: subdirectory, withIntermediateDirectories: true)
        }
        return storage
    }

    func selectedAccount() throws -> NASAccount? {
        guard let id = try read(String.self, from: selection) else { return nil }
        guard let account = try account(id) else { throw AppIssue.keychain }
        return account
    }

    func account(_ id: String) throws -> NASAccount? {
        let storage = try forAccount(id)
        guard let account = try read(NASAccount.self, from: storage.profile),
              account.id == id else { return nil }
        return account
    }

    func select(_ account: NASAccount) throws {
        let storage = try forAccount(account.id)
        try write(account, to: storage.profile)
        try write(account.id, to: selection)
    }

    func queueEnabled() throws -> Bool {
        try read(Bool.self, from: root.appendingPathComponent("queue.json")) ?? false
    }

    func setQueueEnabled(_ enabled: Bool) throws {
        try write(enabled, to: root.appendingPathComponent("queue.json"))
    }

    func file(_ id: UUID, in directory: URL) -> URL {
        directory.appendingPathComponent(id.uuidString.lowercased()).appendingPathExtension("json")
    }

    func files(in directory: URL) throws -> [(UUID, URL)] {
        try FileManager.default.contentsOfDirectory(at: directory, includingPropertiesForKeys: nil, options: [.skipsHiddenFiles])
            .compactMap { url in
                guard url.pathExtension == "json",
                      let id = UUID(uuidString: url.deletingPathExtension().lastPathComponent),
                      url.lastPathComponent == file(id, in: directory).lastPathComponent
                else { return nil }
                return (id, url)
            }
    }

    func read<T: Decodable>(_ type: T.Type, from url: URL) throws -> T? {
        do {
            return try JSONDecoder().decode(type, from: Data(contentsOf: url))
        } catch let error as CocoaError where error.code == .fileReadNoSuchFile {
            return nil
        }
    }

    func write<T: Encodable>(_ value: T, to url: URL) throws {
        try JSONEncoder().encode(value).write(to: url, options: [.atomic, .completeFileProtectionUntilFirstUserAuthentication])
    }

    func delete(_ url: URL) throws {
        do {
            try FileManager.default.removeItem(at: url)
        } catch let error as CocoaError where error.code == .fileNoSuchFile {
            return
        }
    }

    func export(_ id: UUID) -> URL {
        exports.appendingPathComponent(id.uuidString.lowercased())
    }

    private func submissionFile(_ taskID: Int) -> URL {
        submissions.appendingPathComponent(String(taskID)).appendingPathExtension("json")
    }

    func writeSubmission(_ submission: UploadSubmission, taskID: Int) throws {
        try write(submission, to: submissionFile(taskID))
    }

    func submission(_ taskID: Int) throws -> UploadSubmission? {
        guard let value = try read(UploadSubmission.self, from: submissionFile(taskID)),
              value.exportName == value.identity.jobKey, NASAccount.isValidID(value.accountID) else { return nil }
        return value
    }

    func deleteSubmission(_ taskID: Int, matching identity: TransferIdentity) throws {
        if try submission(taskID)?.identity == identity {
            try delete(submissionFile(taskID))
        }
    }
}
