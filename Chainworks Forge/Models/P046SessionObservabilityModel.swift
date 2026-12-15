import Combine
import Foundation

struct P046SessionLineageReadModel: Decodable, Identifiable, Sendable {
    let id, agentId: String
    let lineageKey, sessionReuseScope, activeGenerationId: String?
    let generationCount: Int?
    let latestEventAt, healthState, createdAt: String?
}

struct P046SessionLineageConnectionReadModel: Decodable, Sendable {
    struct PageInfo: Decodable, Sendable {
        let hasNextPage: Bool
        let endCursor: String?
    }
    let nodes: [P046SessionLineageReadModel]
    let pageInfo: PageInfo
}

struct P046SessionKpiSummaryReadModel: Decodable, Sendable {
    let runId: String
    let lineageCount, generationCount, activeGenerationCount: Int
    let closedGenerationCount, totalTurnCount, totalCostCents: Int?
    let latestActivityAt: String?
}

struct P046SessionHealthWarningReadModel: Decodable, Sendable {
    let reasonCode, severity: String
    let message: String?
}

struct P046SessionHealthReadModel: Decodable, Sendable {
    let runId, state: String
    let thresholdsVersion: String?
    let warnings: [P046SessionHealthWarningReadModel]
    let checkedAt: String?
}

struct P046SessionStatusChangedReadModel: Decodable, Sendable {
    let runId: String
    let lineageId, generationId, eventId: String?
    let status: String
    let recordedAt: String?
    let resyncRequired: Bool
}

protocol P046SessionStore: Sendable {
    func checkP046SchemaAvailability() async throws -> Bool
    func fetchP046SessionLineages(runID: String) async throws -> P046SessionLineageConnectionReadModel
    func fetchP046SessionKpiSummary(runID: String) async throws -> P046SessionKpiSummaryReadModel
    func fetchP046SessionHealth(runID: String) async throws -> P046SessionHealthReadModel
    nonisolated func subscribeP046SessionStatusChanged(runID: String) throws -> AsyncThrowingStream<P046SessionStatusChangedReadModel, Error>
}

nonisolated enum P046GraphQLDocuments {
    static let capabilityCheck = """
        query P046CapabilityCheck {
          sessionObservabilityAvailable
        }
        """

    static let sessionLineages = """
        query P046SessionLineages($runId: ID!, $first: Int) {
          sessionLineages(runId: $runId, first: $first) {
            nodes {
              id
              agentId
              lineageKey
              sessionReuseScope
              activeGenerationId
              generationCount
              latestEventAt
              healthState
              createdAt
            }
            pageInfo {
              hasNextPage
              endCursor
            }
          }
        }
        """

    static let sessionKpiSummary = """
        query P046SessionKpiSummary($runId: ID!) {
          sessionKpiSummary(runId: $runId) {
            runId
            lineageCount
            generationCount
            activeGenerationCount
            closedGenerationCount
            totalTurnCount
            totalCostCents
            latestActivityAt
          }
        }
        """

    static let sessionHealth = """
        query P046SessionHealth($runId: ID!) {
          sessionHealth(runId: $runId) {
            runId
            state
            thresholdsVersion
            warnings {
              reasonCode
              severity
              message
            }
            checkedAt
          }
        }
        """

    static let sessionStatusChanged = """
        subscription P046SessionStatusChanged($runId: ID!) {
          sessionStatusChanged(runId: $runId) {
            runId
            lineageId
            generationId
            eventId
            status
            recordedAt
            resyncRequired
          }
        }
        """
}

@MainActor
final class P046SessionObservabilityModel: ObservableObject {
    enum Availability: Equatable { case unknown, available, unavailable }

    @Published private(set) var availability: Availability = .unknown
    @Published private(set) var lineages: [P046SessionLineageReadModel] = []
    @Published private(set) var kpiSummary: P046SessionKpiSummaryReadModel?
    @Published private(set) var health: P046SessionHealthReadModel?
    @Published private(set) var isLoading = false
    @Published private(set) var isStale = false
    @Published private(set) var loadError: String?

    private let checkCapability: @Sendable () async throws -> Bool
    private let fetchLineages: @Sendable (String) async throws -> P046SessionLineageConnectionReadModel
    private let fetchKpi: @Sendable (String) async throws -> P046SessionKpiSummaryReadModel
    private let fetchHealth: @Sendable (String) async throws -> P046SessionHealthReadModel
    private let subscribeStatus: @Sendable (String) throws -> AsyncThrowingStream<P046SessionStatusChangedReadModel, Error>

    private var observationTask: Task<Void, Never>?
    private var observedRunID: String?
    private var seenSubscriptionEventKeys: Set<String> = []

    init(
        checkCapability: @escaping @Sendable () async throws -> Bool,
        fetchLineages: @escaping @Sendable (String) async throws -> P046SessionLineageConnectionReadModel,
        fetchKpi: @escaping @Sendable (String) async throws -> P046SessionKpiSummaryReadModel,
        fetchHealth: @escaping @Sendable (String) async throws -> P046SessionHealthReadModel,
        subscribeStatus: @escaping @Sendable (String) throws -> AsyncThrowingStream<P046SessionStatusChangedReadModel, Error>
    ) {
        self.checkCapability = checkCapability
        self.fetchLineages = fetchLineages
        self.fetchKpi = fetchKpi
        self.fetchHealth = fetchHealth
        self.subscribeStatus = subscribeStatus
    }

    static func make<Store: P046SessionStore>(store: Store) -> P046SessionObservabilityModel {
        P046SessionObservabilityModel(
            checkCapability: { try await store.checkP046SchemaAvailability() },
            fetchLineages: { try await store.fetchP046SessionLineages(runID: $0) },
            fetchKpi: { try await store.fetchP046SessionKpiSummary(runID: $0) },
            fetchHealth: { try await store.fetchP046SessionHealth(runID: $0) },
            subscribeStatus: { try store.subscribeP046SessionStatusChanged(runID: $0) }
        )
    }

    static func noOp() -> P046SessionObservabilityModel {
        P046SessionObservabilityModel(
            checkCapability: { false },
            fetchLineages: { _ in .init(nodes: [], pageInfo: .init(hasNextPage: false, endCursor: nil)) },
            fetchKpi: { .init(runId: $0, lineageCount: 0, generationCount: 0, activeGenerationCount: 0, closedGenerationCount: nil, totalTurnCount: nil, totalCostCents: nil, latestActivityAt: nil) },
            fetchHealth: { .init(runId: $0, state: "UNKNOWN", thresholdsVersion: nil, warnings: [], checkedAt: nil) },
            subscribeStatus: { _ in AsyncThrowingStream { _ in } }
        )
    }

    deinit { observationTask?.cancel() }

    func updateSelectedRun(_ runID: String?) {
        guard observedRunID != runID else { return }
        observationTask?.cancel()
        observationTask = nil
        observedRunID = runID
        seenSubscriptionEventKeys.removeAll()
        lineages = []; kpiSummary = nil; health = nil; isStale = false; loadError = nil

        guard let runID else { availability = .unknown; isLoading = false; return }
        observationTask = Task { [weak self] in await self?.runObservation(runID: runID) }
    }

    private func runObservation(runID: String) async {
        isLoading = true
        loadError = nil

        do {
            try Task.checkCancellation()
            guard try await checkCapability() else { availability = .unavailable; isLoading = false; return }
            try await applySnapshot(runID: runID)
            availability = .available
            isLoading = false
            isStale = false
        } catch is CancellationError {
            isLoading = false
            return
        } catch {
            isLoading = false
            if isP046DisabledSchemaError(error) { availability = .unavailable } else { loadError = Self.describeError(error) }
            return
        }

        do {
            for try await event in try subscribeStatus(runID) {
                try Task.checkCancellation()
                guard event.runId == runID, markSubscriptionEventIfNew(event) else { continue }
                if event.resyncRequired { await markStaleAndRequery(runID: runID) } else { _ = await requery(runID: runID) }
            }
            await markStaleAndRequery(runID: runID)
        } catch is CancellationError {
            return
        } catch {
            await markStaleAndRequery(runID: runID)
        }
    }

    private func markStaleAndRequery(runID: String) async {
        isStale = true
        if await requery(runID: runID) { isStale = false }
    }

    private func applySnapshot(runID: String) async throws {
        try Task.checkCancellation()
        async let conn = fetchLineages(runID)
        async let kpi = fetchKpi(runID)
        async let hlth = fetchHealth(runID)
        let (lineagesConn, summary, healthSnapshot) = try await (conn, kpi, hlth)
        try Task.checkCancellation()
        lineages = lineagesConn.nodes
        kpiSummary = summary
        health = healthSnapshot
    }

    private func requery(runID: String) async -> Bool {
        do {
            try await applySnapshot(runID: runID)
            loadError = nil
            return true
        } catch is CancellationError {
            return false
        } catch {
            loadError = Self.describeError(error)
            return false
        }
    }

    private func markSubscriptionEventIfNew(_ event: P046SessionStatusChangedReadModel) -> Bool {
        let key: String
        if let eventId = event.eventId, !eventId.isEmpty {
            key = "event:\(eventId)"
        } else {
            key = ["fallback", event.lineageId ?? "_", event.generationId ?? "_", event.recordedAt ?? "_", event.status, event.resyncRequired ? "resync" : "status"].joined(separator: "\u{1f}")
        }
        return seenSubscriptionEventKeys.insert(key).inserted
    }

    private func isP046DisabledSchemaError(_ error: Error) -> Bool {
        guard case P031GraphQLReadBoundaryError.graphqlErrors(let messages) = error else { return false }
        let p046Fields = ["sessionobservabilityavailable", "sessionlineages", "sessionkpisummary", "sessionhealth", "sessionstatuschanged", "sessionlineage", "sessiongenerations", "sessionevents"]
        return messages.contains { msg in
            let lower = msg.lowercased()
            return (lower.contains("cannot query field") || lower.contains("unknown field") || lower.contains("p046") || lower.contains("disabled"))
                && p046Fields.contains(where: lower.contains)
        }
    }

    private static func describeError(_ error: Error) -> String {
        if case P031GraphQLReadBoundaryError.graphqlErrors(let msgs) = error {
            return msgs.first ?? "session observability query failed"
        }
        return error.localizedDescription
    }
}
