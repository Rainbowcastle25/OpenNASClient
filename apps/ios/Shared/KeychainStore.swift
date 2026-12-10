import Foundation
import Security

struct NASCredentials: Codable, Equatable, CustomStringConvertible, CustomDebugStringConvertible, Sendable {
    let username: String
    let password: String

    var description: String { "<NAS credentials>" }
    var debugDescription: String { description }
}

struct KeychainStore {
    let account: NASAccount
    var service = "OpenNAS.WebDAV"
    var accessGroup: String? = SharedConfiguration.value("OpenNASKeychainGroup")

    func save(_ credentials: NASCredentials) throws {
        try checkAccount(credentials)
        let data = try JSONEncoder().encode(credentials)
        let attributes: [String: Any] = [
            kSecValueData as String: data,
            kSecAttrAccessible as String: kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly
        ]
        var item = query
        item.merge(attributes) { _, new in new }
        let status = SecItemAdd(item as CFDictionary, nil)
        if status == errSecDuplicateItem {
            try check(SecItemUpdate(query as CFDictionary, attributes as CFDictionary))
        } else {
            try check(status)
        }
    }

    func load() throws -> NASCredentials? {
        var item = query
        item[kSecReturnData as String] = true
        item[kSecMatchLimit as String] = kSecMatchLimitOne
        var result: CFTypeRef?
        let status = SecItemCopyMatching(item as CFDictionary, &result)
        if status == errSecItemNotFound { return nil }
        try check(status)
        guard let data = result as? Data else { throw AppIssue.keychain }
        let credentials = try JSONDecoder().decode(NASCredentials.self, from: data)
        try checkAccount(credentials)
        return credentials
    }

    func delete() throws {
        let status = SecItemDelete(query as CFDictionary)
        if status != errSecItemNotFound { try check(status) }
    }

    private var query: [String: Any] {
        var result: [String: Any] = [
            kSecClass as String: kSecClassGenericPassword,
            kSecAttrService as String: service,
            kSecAttrAccount as String: account.id
        ]
        if let accessGroup { result[kSecAttrAccessGroup as String] = accessGroup }
        return result
    }

    private func checkAccount(_ credentials: NASCredentials) throws {
        let identity = try NASAccount(address: account.destination.endpoint.absoluteString, username: credentials.username)
        guard identity.id == account.id else { throw AppIssue.keychain }
    }

    private func check(_ status: OSStatus) throws {
        guard status == errSecSuccess else { throw AppIssue.keychainStatus(status) }
    }
}
