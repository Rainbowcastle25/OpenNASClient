import Foundation
import Security

/// Private copies of NAS files shown in Quick Look or handed to the Files picker.
/// iOS never backs up the temporary directory.
enum OpenedFiles {
    private static var root: URL {
        FileManager.default.temporaryDirectory.appendingPathComponent("OpenNAS-opened", isDirectory: true)
    }

    static func newFolder() throws -> URL {
        let folder = root.appendingPathComponent(UUID().uuidString, isDirectory: true)
        try FileManager.default.createDirectory(
            at: folder, withIntermediateDirectories: true,
            attributes: [.protectionKey: FileProtectionType.completeUntilFirstUserAuthentication]
        )
        return folder
    }

    static func clear() { try? FileManager.default.removeItem(at: root) }

    static func message(_ error: Error) -> String {
        switch error {
        case FfiError.Operation(kind: .notFound, message: _): return "That file is no longer on the NAS."
        case FfiError.Operation(kind: .storageFull, message: _): return "This device is out of space."
        case FfiError.Operation(kind: .integrity, message: _): return "The download was incomplete. Try again."
        case FfiError.Operation(kind: .authRequired, message: _): return "The NAS no longer accepts this device. Link it again."
        default: return "The file could not be downloaded. Check the NAS connection and try again."
        }
    }
}

enum DeviceSecret {
    /// 256 random bits in unpadded base64url, the format the companion accepts.
    static func generate() throws -> String {
        var bytes = [UInt8](repeating: 0, count: 32)
        guard SecRandomCopyBytes(kSecRandomDefault, bytes.count, &bytes) == errSecSuccess else {
            throw AppIssue.keychain
        }
        return Data(bytes).base64EncodedString()
            .replacingOccurrences(of: "+", with: "-")
            .replacingOccurrences(of: "/", with: "_")
            .replacingOccurrences(of: "=", with: "")
    }
}
