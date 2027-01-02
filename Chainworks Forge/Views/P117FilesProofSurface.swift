#if DEBUG
import Combine
import SwiftUI

/// The focused remote gate serves Files from the Rust test router. Standalone
/// UI runs keep the same read contract without depending on an installed daemon.
struct P117FilesProofSurface: View {
    @StateObject private var fixture = P117FilesProofTransport()
    @StateObject private var workbench = RunsWorkbenchPresentationModel()

    var body: some View {
        VStack {
            RunsHomeView(model: fixture.dashboard, workbench: workbench, initialTab: .overview, humanMaterialsModel: fixture.materials)
                .frame(minWidth: 1050, minHeight: 620)
            Text("Lists \(fixture.lists) · Reads \(fixture.reads) · Unexpected \(fixture.unexpected)")
                .accessibilityIdentifier("p117-counts-\(fixture.lists)-\(fixture.reads)-\(fixture.unexpected)")
        }
    }
}

@MainActor
private final class P117FilesProofTransport: ObservableObject, P031GraphQLReadTransport, P031GraphQLSubscriptionTransport {
    @Published private(set) var lists = 0
    @Published private(set) var reads = 0
    @Published private(set) var unexpected = 0

    var dashboard: P031ThinReadDashboardModel {
        let store = P031GraphQLWorkflowReadStore(readTransport: self, subscriptionTransport: self)
        return P031ThinReadDashboardModel(coordinator: P031ThinWorkflowScreenCoordinator(store: store))
    }

    var materials: P116HumanMaterialsModel {
        let decisions = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        return P116HumanMaterialsModel(endpoint: endpoint, decisions: P116DecisionStore(directory: decisions), graphQLTransport: self)
    }

    private let runID: String
    private let endpoint: DaemonClientEndpoint
    private let transport: P031URLSessionGraphQLReadTransport?

    init() {
        let session = ProcessInfo.processInfo.environment["CHAINWORKS_P117_UI_SESSION"]?.split(separator: " ")
        if let session, session.count == 2, let port = UInt16(session[0]), port > 0,
           UUID(uuidString: String(session[1])) != nil,
           let url = URL(string: "http://127.0.0.1:\(port)") {
            runID = String(session[1])
            endpoint = DaemonClientEndpoint(baseURL: url, bearerToken: "test-token-xxxxxxxxxxxxxxxxxxxxx")
            transport = P031URLSessionGraphQLReadTransport(endpoint: endpoint, urlSession: URLSession(configuration: .ephemeral))
        } else {
            runID = "run-ui"
            endpoint = DaemonClientEndpoint(baseURL: URL(string: "http://127.0.0.1:1")!, bearerToken: "fixture")
            transport = nil
        }
    }

    private var run: String {
        #"{"id":"\#(runID)","workflowTitle":"P117","status":"running","freshnessState":"live"}"#
    }
    private let publication = """
    "versionId":"approval-07","title":"Presented proposal","publishedAt":"2026-12-10T12:00:00Z",
    "approvalId":"approval-07","mimeType":"text/plain","byteLength":19,
    "sha256":"e4f415165c29093d3cd4a43365ac7f528f58bed303961bb629f455681b52e80c"
    """

    func send(_ request: P031GraphQLReadRequest) async throws -> Data {
        let response: String
        switch request.operationName {
        case "P031DaemonStatus":
            response = #"{"data":{"daemonStatus":{"json":"{\"state\":\"ready\"}"}}}"#
        case "P031RunsHome":
            response = #"{"data":{"runs":[\#(run)]}}"#
        case "P031ApprovalInbox":
            response = #"{"data":{"approvalInbox":[]}}"#
        case "P031RunDetail" where request.variables["runId"] == .string(runID):
            if ["humanFile", "contentText", "artifacts("].contains(where: { request.document.contains($0) }) {
                unexpected += 1
            }
            response = #"{"data":{"run":\#(run),"stages":[],"approvalInbox":[],"runStageTopology":[]}}"#
        case "P116ApprovalHistory":
            // Not part of this proof, so the paired server never sees it.
            response = #"{"data":{"approvalHistory":[]}}"#
        case "P116HumanFiles" where request.variables["runId"] == .string(runID):
            lists += 1
            if ["components", "contentText", "artifacts("].contains(where: { request.document.contains($0) }) {
                unexpected += 1
            }
            if let transport { return try await transport.send(request) }
            response = """
            {"data":{"humanFiles":[{\(publication)},{"versionId":"withdrawn-08","title":"Later decision",
             "publishedAt":"2026-12-09T12:00:00Z","mimeType":"text/plain","byteLength":3,
             "sha256":"ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"}]}}
            """
        case "P116HumanFile" where transport != nil:
            guard let transport else { throw URLError(.badURL) }
            reads += 1
            return try await transport.send(request)
        case "P116HumanFile" where request.variables["versionId"] == .string("approval-07"):
            reads += 1
            response = #"{"data":{"humanFile":{\#(publication),"contentText":"Accepted revision 7","components":[]}}}"#
        case "P116HumanFile" where request.variables["versionId"] == .string("withdrawn-08"):
            reads += 1
            response = #"{"data":{"humanFile":null}}"#
        default:
            if ["P116", "P117", "P031Artifact"].contains(where: { request.operationName.hasPrefix($0) }) {
                unexpected += 1
            }
            response = #"{"errors":[{"message":"Unavailable in UI fixture"}]}"#
        }
        return Data(response.utf8)
    }

    nonisolated func subscribe(_ request: P031GraphQLReadRequest) -> AsyncThrowingStream<Data, Error> {
        AsyncThrowingStream { $0.finish(throwing: CancellationError()) }
    }
}
#endif
