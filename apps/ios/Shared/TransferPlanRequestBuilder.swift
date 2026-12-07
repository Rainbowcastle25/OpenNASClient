import Foundation

struct TransferIdentity: Codable, Equatable, Sendable {
    static let transferHeader = "X-OpenNAS-Transfer-Id"
    static let jobHeader = "X-OpenNAS-Job-Id"
    static let generationHeader = "X-OpenNAS-Claim-Generation"

    let itemID: UUID
    let jobID: UUID
    let generation: Int64

    var jobKey: String { jobID.uuidString.lowercased() }

    init(itemID: UUID, jobID: UUID, generation: Int64) {
        self.itemID = itemID
        self.jobID = jobID
        self.generation = generation
    }

    init?(_ request: URLRequest) {
        guard let item = request.value(forHTTPHeaderField: Self.transferHeader),
              let itemID = UUID(uuidString: item),
              let job = request.value(forHTTPHeaderField: Self.jobHeader),
              let jobID = UUID(uuidString: job),
              let claim = request.value(forHTTPHeaderField: Self.generationHeader),
              let generation = Int64(claim), generation > 0 else { return nil }
        self.init(itemID: itemID, jobID: jobID, generation: generation)
    }
}

struct TransferPlanRequestBuilder {
    static let accountHeader = "X-OpenNAS-Account-Id"

    static func accountID(in request: URLRequest) -> String? {
        guard let id = request.value(forHTTPHeaderField: accountHeader), NASAccount.isValidID(id) else { return nil }
        return id
    }

    func request(
        for plan: FfiTransferPlan, jobID: UUID, accountID: String, credentials: NASCredentials
    ) throws -> URLRequest {
        guard let url = URL(string: plan.url), url.scheme == "https", url.host != nil,
              url.user == nil, url.password == nil, url.query == nil, url.fragment == nil,
              plan.method == "PUT", plan.claimGeneration > 0, NASAccount.isValidID(accountID),
              plan.headers["If-None-Match"] == "*",
              let transferID = plan.headers[TransferIdentity.transferHeader], UUID(uuidString: transferID) != nil,
              !credentials.username.contains(":"),
              !credentials.username.unicodeScalars.contains(where: CharacterSet.controlCharacters.contains),
              !plan.headers.keys.contains(where: { $0.caseInsensitiveCompare("Authorization") == .orderedSame })
        else { throw AppIssue.invalidRequest }

        var request = URLRequest(url: url)
        request.httpMethod = plan.method
        for (header, value) in plan.headers { request.setValue(value, forHTTPHeaderField: header) }
        request.setValue(jobID.uuidString.lowercased(), forHTTPHeaderField: TransferIdentity.jobHeader)
        request.setValue(String(plan.claimGeneration), forHTTPHeaderField: TransferIdentity.generationHeader)
        request.setValue(accountID, forHTTPHeaderField: Self.accountHeader)
        let basic = Data("\(credentials.username):\(credentials.password)".utf8).base64EncodedString()
        request.setValue("Basic \(basic)", forHTTPHeaderField: "Authorization")
        return request
    }
}

// The app hands off the Rust plan and resource locator. Only the OS retains authenticated requests.
struct PhotoUploadPlan: Codable, Sendable {
    let jobID: UUID
    let url: String
    let method: String
    let headers: [String: String]
    let generation: Int64
    let asset: PhotoResource
    let plannedAt: Date?

    init(jobID: UUID, plan: FfiTransferPlan, asset: PhotoResource, plannedAt: Date = Date()) {
        self.jobID = jobID
        url = plan.url
        method = plan.method
        headers = plan.headers
        generation = plan.claimGeneration
        self.asset = asset
        self.plannedAt = plannedAt
    }

    func needsFallback(at now: Date) -> Bool {
        // Let the Photos daemon pick up newly staged work. If it completed
        // with an empty queue and never wakes again, use URLSession instead.
        guard let plannedAt else { return true }
        return now.timeIntervalSince(plannedAt) >= 120
    }

    var plan: FfiTransferPlan {
        FfiTransferPlan(url: url, method: method, headers: headers, claimGeneration: generation)
    }
}
