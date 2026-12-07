import Foundation

struct UploadSubmission: Codable, Equatable, Sendable {
    let accountID: String
    let identity: TransferIdentity
    let plannedURL: URL
    let exportName: String

    func agrees(with identity: TransferIdentity?, description: String?) -> Bool {
        (identity == nil || self.identity == identity)
            && (description == nil || description == self.identity.jobKey)
    }
}

struct UploadCompletion: Codable, Sendable {
    let accountID: String
    let identity: TransferIdentity
    let status: UInt16?
    let etag: String?
    var redirected: Bool? = nil
    var taskID: Int? = nil

    static func terminal(
        accountID: String, identity: TransferIdentity, plannedURL: URL, responseURL: URL?,
        status: UInt16?, etag: String?, taskID: Int? = nil
    ) -> Self {
        let redirected = responseURL.map { !sameDestination(plannedURL, $0) } ?? false
        let redirectStatus = [301, 302, 303, 307, 308].contains(status.map(Int.init) ?? 0)
        let moved = redirected || redirectStatus
        return Self(
            accountID: accountID, identity: identity, status: moved || responseURL == nil ? nil : status,
            etag: !moved && responseURL != nil && status.map({ (200..<300).contains($0) }) == true ? etag : nil,
            redirected: moved, taskID: taskID
        )
    }

    private static func sameDestination(_ planned: URL, _ response: URL) -> Bool {
        guard let lhs = URLComponents(url: planned, resolvingAgainstBaseURL: false),
              let rhs = URLComponents(url: response, resolvingAgainstBaseURL: false) else { return false }
        return lhs.scheme?.lowercased() == rhs.scheme?.lowercased()
            && lhs.host?.lowercased() == rhs.host?.lowercased()
            && (lhs.port ?? 443) == (rhs.port ?? 443)
            && lhs.user == rhs.user && lhs.password == rhs.password
            && lhs.percentEncodedPath == rhs.percentEncodedPath
            && lhs.percentEncodedQuery == rhs.percentEncodedQuery
    }

    var engineOutcome: FfiExternalOutcome? {
        if redirected == true { return .redirected }
        if let status { return .http(status: status, etag: etag) }
        return nil
    }

    func reconcile(
        in storage: SharedStorage, shared: SharedStorage, journal: URL, report: () async throws -> Void
    ) async throws {
        try await report()
        // A durable terminal callback releases the private export. Keep the
        // journal until cleanup succeeds so a relaunch can retry it.
        try storage.delete(storage.export(identity.jobID))
        if let taskID { try shared.deleteSubmission(taskID, matching: identity) }
        try shared.delete(journal)
    }
}

protocol UploadOutcomeWriting {
    func writeOutcome(_ outcome: UploadCompletion) throws
}

extension UploadOutcomeWriting {
    func recordOutcome(_ outcome: UploadCompletion) throws {
        do {
            try writeOutcome(outcome)
        } catch {
            try writeOutcome(outcome)
        }
    }
}

extension SharedStorage: UploadOutcomeWriting {
    func writeOutcome(_ outcome: UploadCompletion) throws {
        let path = file(outcome.identity.jobID, in: completions)
        try write(outcome, to: path)
    }
}

func handOffUpload(
    journal: () throws -> Void, fence: () async throws -> Bool, resume: () -> Void
) async throws -> Bool {
    try journal()
    guard try await fence() else { return false }
    resume()
    return true
}

// A missing task can be waiting for its delegate callbacks on relaunch.
struct BackgroundEventDrain {
    private(set) var generation: UInt = 0
    private var finished = false

    mutating func begin() {
        generation &+= 1
        finished = false
    }

    mutating func finish(_ generation: UInt) {
        if self.generation == generation { finished = true }
    }

    func plausibleJobs(live: Set<String>, awaitingEvents: Set<String>) -> Set<String> {
        finished ? live : live.union(awaitingEvents)
    }
}
