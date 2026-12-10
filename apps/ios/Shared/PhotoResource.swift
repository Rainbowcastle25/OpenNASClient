import CoreLocation
import Foundation
import Photos

struct PhotoResource: Codable, Equatable, Sendable {
    struct Location: Codable, Equatable, Sendable {
        let latitude: Double
        let longitude: Double
        let altitude: Double
        let horizontalAccuracy: Double
        let verticalAccuracy: Double
        let timestamp: Date

        init(_ location: CLLocation) {
            latitude = location.coordinate.latitude
            longitude = location.coordinate.longitude
            altitude = location.altitude
            horizontalAccuracy = location.horizontalAccuracy
            verticalAccuracy = location.verticalAccuracy
            timestamp = location.timestamp
        }

        var value: CLLocation {
            CLLocation(coordinate: CLLocationCoordinate2D(latitude: latitude, longitude: longitude),
                       altitude: altitude, horizontalAccuracy: horizontalAccuracy,
                       verticalAccuracy: verticalAccuracy, timestamp: timestamp)
        }
    }

    let assetID: String
    let type: Int
    let ordinal: Int
    let filename: String
    let contentType: String
    let modifiedAt: Date?
    let createdAt: Date?
    let location: Location?

    var sourceID: String { "\(assetID)|\(type)|\(ordinal)" }
    var mtime: Int64 { Int64((modifiedAt ?? createdAt ?? .distantPast).timeIntervalSince1970.rounded(.down)) }

    func encodeLocator() throws -> String {
        String(decoding: try JSONEncoder().encode(self), as: UTF8.self)
    }

    static func decodeLocator(_ item: FfiWorkspaceItem, legacyStorage: SharedStorage) throws -> Self? {
        let resource: Self?
        if let locator = item.sourceLocator {
            resource = try JSONDecoder().decode(Self.self, from: Data(locator.utf8))
        } else if let id = UUID(uuidString: item.id) {
            // Rows migrated from schema 6 can still have a legacy sidecar.
            resource = try legacyStorage.read(Self.self, from: legacyStorage.file(id, in: legacyStorage.assets))
        } else {
            resource = nil
        }
        guard let resource, resource.sourceID == item.sourceId else { return nil }
        return resource
    }

    func resolve() throws -> PHAssetResource {
        let assets = PHAsset.fetchAssets(withLocalIdentifiers: [assetID], options: nil)
        guard let asset = assets.firstObject, asset.modificationDate == modifiedAt else {
            throw AppIssue.sourceUnavailable
        }
        let resources = PHAssetResource.assetResources(for: asset).filter { $0.type.rawValue == type }
        guard resources.indices.contains(ordinal),
              resources[ordinal].originalFilename == filename,
              resources[ordinal].uniformTypeIdentifier == contentType
        else { throw AppIssue.sourceUnavailable }
        return resources[ordinal]
    }
}
