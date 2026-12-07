import Foundation

protocol PhotoJobStore {
    associatedtype Job
    associatedtype Resource

    var jobLimit: Int { get }
    func acknowledge(_ job: Job) async throws -> Bool
    func resolve(_ resource: PhotoResource) throws -> Resource
    func create(_ request: URLRequest, resource: Resource) async throws
}

struct PhotoJobBatch<Store: PhotoJobStore> {
    let store: Store
    private(set) var activeCount: Int

    init(store: Store, activeCount: Int) {
        self.store = store
        self.activeCount = activeCount
    }

    var hasCapacity: Bool { activeCount < min(20, store.jobLimit) }

    mutating func acknowledge(_ job: Store.Job, after report: () async throws -> Void) async throws -> Bool {
        try await report()
        guard try await store.acknowledge(job) else { return false }
        activeCount -= 1
        return true
    }

    mutating func create(
        _ request: URLRequest, resource: PhotoResource, beforeSubmit fence: () async throws -> Bool
    ) async throws -> Bool {
        guard hasCapacity else { return false }
        let prepared = try store.resolve(resource)
        guard try await fence() else { return false }
        try await store.create(request, resource: prepared)
        activeCount += 1
        return true
    }
}
