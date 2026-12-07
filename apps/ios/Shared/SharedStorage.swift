import Foundation

enum AppIssue: Error {
    case invalidServer, keychain, sharedContainer, invalidRequest, sourceUnavailable, restoreUnavailable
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
    }

    var config: FfiServerConfig {
        FfiServerConfig(baseUrl: endpoint.absoluteString, trust: .systemRoots, deviceLabel: Self.deviceLabel)
    }
}

struct SharedStorage: Sendable {
    let root: URL
    var database: URL { root.appendingPathComponent("backup.sqlite3") }
    var photos: URL { root.appendingPathComponent("photo-plans", isDirectory: true) }
    var completions: URL { root.appendingPathComponent("upload-completions", isDirectory: true) }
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
        var directory = container.appendingPathComponent("OpenNAS", isDirectory: true)
        try files.createDirectory(at: directory, withIntermediateDirectories: true,
                                  attributes: [.protectionKey: FileProtectionType.completeUntilFirstUserAuthentication])
        var values = URLResourceValues()
        values.isExcludedFromBackup = true
        try directory.setResourceValues(values)
        root = directory
        for subdirectory in [photos, completions, exports, assets] {
            try files.createDirectory(at: subdirectory, withIntermediateDirectories: true)
        }
    }

    func destination() throws -> NASDestination? {
        try read(NASDestination.self, from: root.appendingPathComponent("destination.json"))
    }

    func save(_ destination: NASDestination) throws {
        try write(destination, to: root.appendingPathComponent("destination.json"))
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
}
