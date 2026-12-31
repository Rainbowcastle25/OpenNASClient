import Foundation
import Photos

protocol PhotoLibraryReading {
    func forEachResource(_ visit: (PhotoResource) async throws -> Void) async throws
    func read(_ resource: PhotoResource, receive: @escaping @Sendable (Data) throws -> Void) async throws
}

protocol PhotoHashing: Sendable {
    func update(chunk: Data) throws
    func finish() throws -> FfiHashResult
}

extension AssetHasher: PhotoHashing {}

struct PhotoLibraryScanner {
    let library: any PhotoLibraryReading
    let makeHasher: () -> any PhotoHashing

    func scan(
        enqueue: (PhotoResource, FfiHashResult) async throws -> Void
    ) async throws -> Int {
        var unreadable = 0
        try await library.forEachResource { resource in
            try Task.checkCancellation()
            let hasher = makeHasher()
            let digest: FfiHashResult
            do {
                try await library.read(resource) { data in
                    let chunkSize = 256 * 1024
                    for start in stride(from: data.startIndex, to: data.endIndex, by: chunkSize) {
                        let end = min(start + chunkSize, data.endIndex)
                        try hasher.update(chunk: data[start..<end])
                    }
                }
                digest = try hasher.finish()
            } catch is CancellationError {
                throw CancellationError()
            } catch {
                unreadable += 1
                return
            }
            try Task.checkCancellation()
            do {
                try await enqueue(resource, digest)
            } catch FfiError.Operation(kind: .invalidInput, message: _) {
                unreadable += 1
            } catch FfiError.Operation(kind: .conflict, message: _) {
                // One photo without a free name must not end the scan for the rest.
                unreadable += 1
            }
        }
        return unreadable
    }
}

struct PhotoKitLibrary: PhotoLibraryReading {
    func forEachResource(_ visit: (PhotoResource) async throws -> Void) async throws {
        let assets = PHAsset.fetchAssets(with: nil)
        for index in 0..<assets.count {
            try Task.checkCancellation()
            let asset = assets.object(at: index)
            var ordinals: [Int: Int] = [:]
            for resource in PHAssetResource.assetResources(for: asset) {
                let type = resource.type.rawValue
                let ordinal = ordinals[type, default: 0]
                ordinals[type] = ordinal + 1
                try await visit(PhotoResource(
                    assetID: asset.localIdentifier, type: type, ordinal: ordinal,
                    filename: resource.originalFilename, contentType: resource.uniformTypeIdentifier,
                    modifiedAt: asset.modificationDate, createdAt: asset.creationDate,
                    location: asset.location.map(PhotoResource.Location.init)
                ))
            }
        }
    }

    func read(_ resource: PhotoResource, receive: @escaping @Sendable (Data) throws -> Void) async throws {
        let photo = try resource.resolve()
        let manager = PHAssetResourceManager.default()
        let options = PHAssetResourceRequestOptions()
        options.isNetworkAccessAllowed = true
        let read = PhotoResourceRead(manager: manager, receive: receive)
        try await withTaskCancellationHandler {
            try await withCheckedThrowingContinuation { continuation in
                guard read.start(continuation) else { return }
                let id = manager.requestData(for: photo, options: options, dataReceivedHandler: { data in
                    read.update(data)
                }, completionHandler: { error in
                    read.finish(error)
                })
                read.setRequestID(id)
            }
        } onCancel: {
            read.cancel()
        }
    }

    func export(_ resource: PhotoResource, to url: URL) async throws {
        let photo = try resource.resolve()
        let options = PHAssetResourceRequestOptions()
        options.isNetworkAccessAllowed = true
        try await PHAssetResourceManager.default().writeData(for: photo, toFile: url, options: options)
    }
}

// PhotoKit delivers chunks on a serial queue. The lock also fences cancellation
// and completion, which can race with requestData returning its request ID.
private final class PhotoResourceRead: @unchecked Sendable {
    private let manager: PHAssetResourceManager
    private let receive: @Sendable (Data) throws -> Void
    private let lock = NSLock()
    private var continuation: CheckedContinuation<Void, Error>?
    private var requestID: PHAssetResourceDataRequestID?
    private var stopRequested = false

    init(manager: PHAssetResourceManager, receive: @escaping @Sendable (Data) throws -> Void) {
        self.manager = manager
        self.receive = receive
    }

    func start(_ continuation: CheckedContinuation<Void, Error>) -> Bool {
        lock.lock()
        defer { lock.unlock() }
        guard !stopRequested else {
            continuation.resume(throwing: CancellationError())
            return false
        }
        self.continuation = continuation
        return true
    }

    func setRequestID(_ id: PHAssetResourceDataRequestID) {
        lock.lock()
        requestID = id
        let cancel = stopRequested
        lock.unlock()
        if cancel { manager.cancelDataRequest(id) }
    }

    func update(_ data: Data) {
        lock.lock()
        guard continuation != nil else {
            lock.unlock()
            return
        }
        do {
            try receive(data)
            lock.unlock()
        } catch {
            lock.unlock()
            finish(error, stop: true)
        }
    }

    func cancel() { finish(CancellationError(), stop: true) }

    func finish(_ error: Error?, stop: Bool = false) {
        lock.lock()
        let waiting = continuation
        continuation = nil
        let cancelID = stop && !stopRequested ? requestID : nil
        stopRequested = stopRequested || stop
        lock.unlock()
        if let error { waiting?.resume(throwing: error) }
        else { waiting?.resume() }
        if let cancelID { manager.cancelDataRequest(cancelID) }
    }
}
