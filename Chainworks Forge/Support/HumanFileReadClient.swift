import Foundation

nonisolated struct P116HumanFileRow: Decodable, Identifiable, Sendable {
    let versionId: String; let title: String; let publishedAt: String; let approvalId: String?
    let mimeType: String; let sha256: String; let byteLength: Int
    let requestVersion: Int?; let bundleSha256: String?
    var id: String { versionId }
}
nonisolated struct P116HumanFileDetail: Decodable, Sendable {
    struct Component: Decodable, Sendable {
        let componentId: String
        // Only the components of a sealed presentation have a part id and a required flag.
        let partId: String?; let required: Bool?
        let title: String; let mimeType: String; let sha256: String; let byteLength: Int; let streamUrl: String
    }
    let versionId: String; let manifestUtf8: String?; let bundleSha256: String?
    let requestVersion: Int?; let approvalId: String?; let contentText: String?
    let components: [Component]
}

nonisolated struct P116DecisionHistoryRow: Decodable, Identifiable, Sendable {
    let id: String; let runId: String; let stageId: String; let decision: String
    let comment: String?; let decidedAt: String?; let presentationContract: String
    let requestVersion: Int?; let bundleSha256: String?; let humanFileVersionId: String?; let presentationState: String
    var context: P116ApprovalContext? {
        guard presentationContract == "immutable_v1", presentationState == "ready", let version = requestVersion, version > 0,
              let hash = bundleSha256, P116VerifiedMaterial.validHash(hash), let material = humanFileVersionId else { return nil }
        return P116ApprovalContext(approvalID: id, runID: runId, requestVersion: version, bundleSHA256: hash, materialVersionID: material)
    }
    var title: String { decision == "granted" ? "Approved" : "Rejected" }
    var materialLabel: String { context.map { "Version \($0.requestVersion)" } ?? "Presented version was not saved." }
}

nonisolated struct P116RunDiagnostic: Decodable, Equatable, Sendable {
    let formedAt: String
    let status: String
    let pendingApprovals: Int
    let failedStages: Int
}

/// Who answers at an endpoint: the caller's principal and the execution store behind it.
nonisolated struct P116OperatorIdentity: Decodable, Equatable, Sendable {
    let operatorPrincipalId: String
    let executionStoreId: String
    var storeBinding: String { "postgresql-v1/" + P116VerifiedMaterial.digest(Data(executionStoreId.utf8)) }
}

nonisolated enum P116HumanDocuments {
    static let diagnostic = """
    query P116RunDiagnostic($runId: ID!) {
      runDiagnosticSummary(runId: $runId) { formedAt status pendingApprovals failedStages }
    }
    """
    static let files = """
    query P116HumanFiles($runId: ID!) {
      humanFiles(runId: $runId) { versionId title publishedAt approvalId mimeType sha256 byteLength requestVersion bundleSha256 }
    }
    """
    static let file = """
    query P116HumanFile($versionId: ID!) {
      humanFile(versionId: $versionId) {
        versionId manifestUtf8 bundleSha256 requestVersion approvalId contentText
        components { componentId partId required title mimeType sha256 byteLength streamUrl }
      }
    }
    """
    static let identity = "query P116ApprovalIdentity { operatorPrincipalId executionStoreId }"
    static let history = """
    query P116ApprovalHistory($runId: ID!) {
      approvalHistory(runId: $runId) {
        id runId stageId decision comment decidedAt presentationContract requestVersion bundleSha256 humanFileVersionId presentationState
      }
    }
    """
}

nonisolated struct P116HumanReadClient: Sendable {
    let transport: any P031GraphQLReadTransport

    func list(runID: String) async throws -> [P116HumanFileRow] {
        let data = try await send("P116HumanFiles", P116HumanDocuments.files, ["runId": .string(runID)])
        return try P031GraphQLResponseDecoder.decodeField([P116HumanFileRow].self, field: "humanFiles", from: data, operationName: "P116HumanFiles")
    }
    func open(versionID: String) async throws -> P116HumanFileDetail {
        let data = try await send("P116HumanFile", P116HumanDocuments.file, ["versionId": .string(versionID)])
        let detail = try P031GraphQLResponseDecoder.decodeOptionalField(P116HumanFileDetail.self, field: "humanFile", from: data, operationName: "P116HumanFile")
        guard let detail, detail.versionId == versionID else { throw P116PresentationError.unavailable }
        return detail
    }
    func identity() async throws -> P116OperatorIdentity {
        let data = try await send("P116ApprovalIdentity", P116HumanDocuments.identity)
        let identity = try P031GraphQLResponseDecoder.decode(P116OperatorIdentity.self, from: data, operationName: "P116ApprovalIdentity")
        guard !identity.operatorPrincipalId.isEmpty, !identity.executionStoreId.isEmpty else { throw P116PresentationError.unverifiedServer }
        return identity
    }
    func diagnostic(runID: String) async throws -> P116RunDiagnostic {
        let data = try await send("P116RunDiagnostic", P116HumanDocuments.diagnostic, ["runId": .string(runID)])
        return try P031GraphQLResponseDecoder.decodeField(P116RunDiagnostic.self, field: "runDiagnosticSummary", from: data, operationName: "P116RunDiagnostic")
    }
    func history(runID: String) async throws -> [P116DecisionHistoryRow] {
        let data = try await send("P116ApprovalHistory", P116HumanDocuments.history, ["runId": .string(runID)])
        return try P031GraphQLResponseDecoder.decodeField([P116DecisionHistoryRow].self, field: "approvalHistory", from: data, operationName: "P116ApprovalHistory")
    }
    private func send(_ operation: String, _ document: String, _ variables: [String: P031GraphQLVariableValue] = [:]) async throws -> Data {
        try await transport.send(P031GraphQLReadRequest(operationName: operation, document: document, variables: variables))
    }
}

nonisolated enum P116ComponentDownload {
    static func url(path: String, endpoint: DaemonClientEndpoint) throws -> URL {
        guard path.hasPrefix("/human-files/"), !path.hasPrefix("//"),
              let url = URL(string: path, relativeTo: endpoint.baseURL)?.absoluteURL,
              url.scheme == endpoint.baseURL.scheme, url.host == endpoint.baseURL.host, url.port == endpoint.baseURL.port,
              url.user == nil, url.password == nil, url.query == nil, url.fragment == nil,
              !url.pathComponents.contains("..") else { throw P116PresentationError.unavailable }
        return url
    }
    static func read(_ part: P116HumanFileDetail.Component, endpoint: DaemonClientEndpoint) async throws -> Data {
        guard part.byteLength >= 0, part.byteLength <= 64 * 1024 * 1024 else { throw P116PresentationError.unavailable }
        var request = URLRequest(url: try url(path: part.streamUrl, endpoint: endpoint))
        request.setValue("Bearer \(endpoint.bearerToken)", forHTTPHeaderField: "Authorization")
        // No redirects: a temporary media URL cannot forward the operator's token.
        let session = URLSession(configuration: .ephemeral, delegate: NoRedirect(), delegateQueue: nil)
        defer { session.invalidateAndCancel() }
        let (stream, response) = try await session.bytes(for: request)
        guard (response as? HTTPURLResponse)?.statusCode == 200 else { throw P116PresentationError.unavailable }
        var body = Data(); body.reserveCapacity(part.byteLength)
        for try await byte in stream {
            guard body.count < part.byteLength else { throw P116PresentationError.unavailable }
            body.append(byte)
        }
        guard body.count == part.byteLength, P116VerifiedMaterial.digest(body) == part.sha256 else { throw P116PresentationError.unavailable }
        return body
    }
    private final class NoRedirect: NSObject, URLSessionTaskDelegate, @unchecked Sendable {
        func urlSession(_ session: URLSession, task: URLSessionTask, willPerformHTTPRedirection response: HTTPURLResponse, newRequest request: URLRequest, completionHandler: @escaping (URLRequest?) -> Void) { completionHandler(nil) }
    }
}
