import Foundation
import Photos
import UniformTypeIdentifiers

enum PhotoRestore {
    static func canImport(_ resource: PhotoResource) -> Bool { importType(resource) != nil }

    static func restore(
        _ item: FfiWorkspaceItem, resource: PhotoResource, engine: MobileEngine
    ) async throws {
        guard let type = importType(resource) else { throw AppIssue.restoreUnavailable }
        var folder = FileManager.default.temporaryDirectory
            .appendingPathComponent("OpenNAS-restore-\(UUID().uuidString)", isDirectory: true)
        try FileManager.default.createDirectory(
            at: folder, withIntermediateDirectories: false,
            attributes: [.protectionKey: FileProtectionType.completeUntilFirstUserAuthentication]
        )
        defer { try? FileManager.default.removeItem(at: folder) }
        var values = URLResourceValues()
        values.isExcludedFromBackup = true
        try folder.setResourceValues(values)
        let result = try await engine.restoreItems(ids: [item.id], destDir: folder.path)
        guard result.itemOutcomes.count == 1, result.itemOutcomes.first?.itemId == item.id
        else { throw AppIssue.restoreUnavailable }

        let file = item.path.split(separator: "/").reduce(folder) { url, component in
            url.appendingPathComponent(String(component))
        }
        let permission = await PHPhotoLibrary.requestAuthorization(for: .addOnly)
        guard permission == .authorized || permission == .limited else { throw AppIssue.restoreUnavailable }

        try await PHPhotoLibrary.shared().performChanges {
            let request = PHAssetCreationRequest.forAsset()
            request.creationDate = resource.createdAt
            request.location = resource.location?.value
            let options = PHAssetResourceCreationOptions()
            options.originalFilename = resource.filename
            options.shouldMoveFile = false
            request.addResource(with: type, fileURL: file, options: options)
        }
    }

    private static func importType(_ resource: PhotoResource) -> PHAssetResourceType? {
        guard let format = UTType(resource.contentType) else { return nil }
        if format.conforms(to: .image) { return .photo }
        if format.conforms(to: .movie) { return .video }
        if format.conforms(to: .video) { return .video }
        return nil
    }
}
