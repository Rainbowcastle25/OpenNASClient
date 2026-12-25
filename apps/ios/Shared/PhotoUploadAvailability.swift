import Foundation
import Photos

enum PhotoUploadAvailability {
    static func contains(_ url: URL) -> Bool {
        guard let address = SharedConfiguration.value("BackgroundUploadURLBase"),
              let base = try? NASDestination(address).endpoint,
              let candidate = URLComponents(url: url, resolvingAgainstBaseURL: false),
              let scope = URLComponents(url: base, resolvingAgainstBaseURL: false)
        else { return false }
        return candidate.scheme == scope.scheme
            && candidate.host?.lowercased() == scope.host
            && (candidate.port ?? 443) == (scope.port ?? 443)
            && candidate.percentEncodedPath.hasPrefix(scope.percentEncodedPath)
    }

    static func isEnabled(for destination: NASDestination) -> Bool {
        guard destination.allowsBackgroundUploads else { return false }
        #if compiler(>=6.3) && OPENNAS_PHOTOKIT_SDK && OPENNAS_APP_GROUP && !targetEnvironment(simulator)
        if #available(iOS 27, *),
           PHPhotoLibrary.authorizationStatus(for: .readWrite) == .authorized,
           contains(destination.endpoint) {
            return PHPhotoLibrary.shared().uploadJobExtensionEnabled
        }
        #endif
        return false
    }

    static func enable(for destination: NASDestination) -> Bool {
        guard destination.allowsBackgroundUploads else { return false }
        #if compiler(>=6.3) && OPENNAS_PHOTOKIT_SDK && OPENNAS_APP_GROUP && !targetEnvironment(simulator)
        if #available(iOS 27, *),
           PHPhotoLibrary.authorizationStatus(for: .readWrite) == .authorized,
           contains(destination.endpoint) {
            let library = PHPhotoLibrary.shared()
            if library.uploadJobExtensionEnabled { return true }
            do {
                try library.enableUploadJobExtension(with: nil)
                return library.uploadJobExtensionEnabled
            } catch {
                return false
            }
        }
        #endif
        return false
    }
}
