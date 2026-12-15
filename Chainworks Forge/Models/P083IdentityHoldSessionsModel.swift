import Combine
import Foundation

@MainActor
final class P083IdentityHoldSessionsModel: ObservableObject {
    @Published var sessions: [P083IdentityAmbiguousInboxView.IdentityAmbiguousSession] = []

    private let readClient: P031GraphQLReadClient<P031URLSessionGraphQLReadTransport>
    private var fetchTask: Task<Void, Never>?
    private var currentRunID: String?

    init(endpoint: DaemonClientEndpoint) {
        self.readClient = P031GraphQLReadClient(transport: P031URLSessionGraphQLReadTransport(endpoint: endpoint))
    }

    func updateSelectedRun(_ runID: String?) {
        fetchTask?.cancel()
        currentRunID = runID
        sessions = []
        guard let runID else { return }
        fetchTask = Task { await load(runID: runID) }
    }

    func refreshCurrentRun() {
        guard let runID = currentRunID else { return }
        fetchTask?.cancel()
        fetchTask = Task { await load(runID: runID) }
    }

    private func load(runID: String) async {
        guard !Task.isCancelled else { return }
        do {
            let result = try await readClient.execute(
                SessionsPayload.self,
                operationName: "P083IdentityHoldSessions",
                document: Self.document,
                variables: ["runId": .string(runID)]
            )
            guard !Task.isCancelled else { return }
            sessions = result.p083IdentityHoldSessions.map { gql in
                .init(
                    id: gql.providerSessionId,
                    providerName: gql.providerName,
                    cancellationEpoch: gql.cancellationEpoch,
                    lastSeenPid: gql.lastSeenPid.map { Int($0) },
                    processStartIdentityHash: gql.processStartIdentityHash,
                    latestReceiptId: gql.latestReceiptId,
                    reasonDetail: Self.reasonDetail(base: gql.reasonDetail, liveProbeStatus: gql.liveProbeStatus, liveProbeDetail: gql.liveProbeDetail)
                )
            }
        } catch {
            sessions = []
        }
    }

    static func noOp() -> P083IdentityHoldSessionsModel { .init(endpoint: .operatorDefault()) }

    private static let document = """
        query P083IdentityHoldSessions($runId: ID!) {
            p083IdentityHoldSessions(runId: $runId) {
                providerSessionId
                providerName
                cancellationEpoch
                lastSeenPid
                processStartIdentityHash
                liveProbeStatus
                liveProbeDetail
                latestReceiptId
                reasonDetail
            }
        }
        """

    private struct SessionsPayload: Decodable {
        let p083IdentityHoldSessions: [GqlSession]
        struct GqlSession: Decodable {
            let providerSessionId, providerName: String
            let cancellationEpoch, lastSeenPid: Int?
            let processStartIdentityHash, liveProbeStatus, liveProbeDetail, latestReceiptId, reasonDetail: String?
        }
    }

    private static func reasonDetail(base: String?, liveProbeStatus: String?, liveProbeDetail: String?) -> String? {
        let probe = [liveProbeStatus, liveProbeDetail].compactMap { $0 }.filter { !$0.isEmpty }.joined(separator: ": ")
        guard !probe.isEmpty else { return base }
        if let base, !base.isEmpty { return "\(base)\nLive identity probe: \(probe)" }
        return "Live identity probe: \(probe)"
    }
}
