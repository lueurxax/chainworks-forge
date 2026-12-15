import Foundation
import Testing
@testable import Chainworks_Forge

@Suite("P046 session observability Swift guardrails", .tags(.fast))
@MainActor
struct Proposal046Tests {

    @Test("P046SessionObservabilityModel transitions to unavailable on disabled-schema error")
    func disabledSchemaTransitionsToUnavailable() async throws {
        let queriesFired = LockedBox<[String]>([])
        let model = Self.makeGatingModel(queriesFired: queriesFired) {
            throw P031GraphQLReadBoundaryError.graphqlErrors(["Cannot query field 'sessionObservabilityAvailable' on type 'QueryRoot'."])
        }
        model.updateSelectedRun("run-1")
        try await Task.sleep(nanoseconds: 100_000_000)
        #expect(model.availability == .unavailable, "Model must report unavailable when capability probe fails with disabled-schema error")
        #expect(queriesFired.value == ["capability"], "Only capability probe must fire on disabled-schema error; fired: \(queriesFired.value)")
    }

    @Test("P046SessionObservabilityModel transitions to unavailable when capability returns false")
    func capabilityFalseTransitionsToUnavailable() async throws {
        let queriesFired = LockedBox<[String]>([])
        let model = Self.makeGatingModel(queriesFired: queriesFired) { false }
        model.updateSelectedRun("run-1")
        try await Task.sleep(nanoseconds: 100_000_000)
        #expect(model.availability == .unavailable, "Model must report unavailable when capability returns false")
        #expect(queriesFired.value == ["capability"], "Only capability probe must fire when capability returns false; fired: \(queriesFired.value)")
    }

    @Test("P046SessionObservabilityModel does not fire any P046 docs when run is nil")
    func nilRunFiresNoQueries() async throws {
        let queriesFired = LockedBox<[String]>([])
        let model = Self.makeGatingModel(queriesFired: queriesFired) { true }
        model.updateSelectedRun(nil)
        try await Task.sleep(nanoseconds: 50_000_000)
        #expect(queriesFired.value.isEmpty, "No P046 documents must be issued when runID is nil")
        #expect(model.availability == .unknown)
    }

    @Test("P046 GraphQL documents contain no session reset or control mutations")
    func noResetOrControlMutationInP046Documents() {
        let documents = [
            ("capabilityCheck", P046GraphQLDocuments.capabilityCheck),
            ("sessionLineages", P046GraphQLDocuments.sessionLineages),
            ("sessionKpiSummary", P046GraphQLDocuments.sessionKpiSummary),
            ("sessionHealth", P046GraphQLDocuments.sessionHealth),
            ("sessionStatusChanged", P046GraphQLDocuments.sessionStatusChanged),
        ]
        let forbiddenNames = [
            "resetSession", "resetAgentSession", "sessionsReset", "closeSession",
            "invalidateSession", "compactSession", "retrySession", "recoverSession", "cancelSession",
        ]
        for (name, doc) in documents {
            for forbidden in forbiddenNames {
                #expect(!doc.contains(forbidden), "P046 document '\(name)' must not contain '\(forbidden)'")
            }
        }
    }

    @Test("P046 query and subscription documents are read-only operations, not mutations")
    func p046DocumentsAreReadOnly() throws {
        let queries = [
            ("P046CapabilityCheck", P046GraphQLDocuments.capabilityCheck),
            ("P046SessionLineages", P046GraphQLDocuments.sessionLineages),
            ("P046SessionKpiSummary", P046GraphQLDocuments.sessionKpiSummary),
            ("P046SessionHealth", P046GraphQLDocuments.sessionHealth),
        ]
        for (opName, doc) in queries {
            let request = try P031GraphQLReadRequest(operationName: opName, document: doc)
            #expect(request.operationKind == .query, "'\(opName)' must be a query operation per P031 read boundary")
        }
        let subRequest = try P031GraphQLReadRequest(operationName: "P046SessionStatusChanged", document: P046GraphQLDocuments.sessionStatusChanged)
        #expect(subRequest.operationKind == .subscription, "P046SessionStatusChanged must be a subscription, not a mutation")
    }

    @Test("P046SessionObservabilityModel is created without SwiftData container and holds no persisted fields")
    func p046StateIsTransientNoSwiftData() {
        let model = P046SessionObservabilityModel.noOp()
        #expect(model.availability == .unknown, "noOp model availability must start as unknown")
        #expect(model.lineages.isEmpty)
        #expect(model.kpiSummary == nil)
        #expect(model.health == nil)
        #expect(!model.isLoading)
        #expect(!model.isStale)
        #expect(model.loadError == nil)
    }

    @Test("Switching selected run cancels prior observation and clears state")
    func switchingRunClearsPriorState() async throws {
        let model = P046SessionObservabilityModel.noOp()
        model.updateSelectedRun("run-a")
        try await Task.sleep(nanoseconds: 50_000_000)
        #expect(model.availability == .unavailable)
        model.updateSelectedRun(nil)
        #expect(model.availability == .unknown)
        #expect(model.lineages.isEmpty)
    }

    @Test("Resync refresh failure keeps P046 session readback stale")
    func resyncRefreshFailureKeepsSessionReadbackStale() async throws {
        let fetchCount = LockedBox(0)
        let continuation = LockedBox<AsyncThrowingStream<P046SessionStatusChangedReadModel, Error>.Continuation?>(nil)
        let model = Self.makeModel(
            fetchLineages: { runID in
                if fetchCount.withLock({ $0 += 1; return $0 }) == 1 {
                    return Self.lineageConnection(runID: runID, marker: "initial")
                }
                throw P031GraphQLReadBoundaryError.graphqlErrors(["refresh failed"])
            },
            subscribeStatus: { _ in AsyncThrowingStream { c in continuation.withLock { $0 = c } } }
        )
        model.updateSelectedRun("run-1")
        try await Task.sleep(nanoseconds: 100_000_000)
        continuation.value?.yield(Self.statusEvent(runID: "run-1", eventID: nil, status: "RESYNC_REQUIRED", resyncRequired: true))
        try await Task.sleep(nanoseconds: 100_000_000)
        #expect(model.isStale, "stale must remain true until a full fresh readback succeeds")
        #expect(model.loadError == "refresh failed")
    }

    @Test("Normal subscription completion refreshes before clearing stale state")
    func subscriptionCompletionRefreshesBeforeClearingStaleState() async throws {
        let fetchCount = LockedBox(0)
        let model = Self.makeModel(
            fetchLineages: { Self.lineageConnection(runID: $0, marker: "fetch-\(fetchCount.withLock { $0 += 1; return $0 })") },
            subscribeStatus: { _ in AsyncThrowingStream { $0.finish() } }
        )
        model.updateSelectedRun("run-1")
        try await Task.sleep(nanoseconds: 150_000_000)
        #expect(fetchCount.value >= 2, "stream completion must trigger a fresh readback")
        #expect(!model.isStale, "successful completion refresh may clear stale state")
        #expect(model.lineages.first?.lineageKey == "fetch-2")
    }

    @Test("Subscription error attempts fresh readback before staying stale")
    func subscriptionErrorAttemptsFreshReadback() async throws {
        struct SubscriptionClosed: Error {}
        let fetchCount = LockedBox(0)
        let model = Self.makeModel(
            fetchLineages: { Self.lineageConnection(runID: $0, marker: "fetch-\(fetchCount.withLock { $0 += 1; return $0 })") },
            subscribeStatus: { _ in AsyncThrowingStream { $0.finish(throwing: SubscriptionClosed()) } }
        )
        model.updateSelectedRun("run-1")
        try await Task.sleep(nanoseconds: 150_000_000)
        #expect(fetchCount.value >= 2, "subscription error must attempt a fresh readback")
        #expect(!model.isStale, "successful error refresh may clear stale state")
        #expect(model.lineages.first?.lineageKey == "fetch-2")
    }

    @Test("Duplicate subscription events are ignored by event id")
    func duplicateSubscriptionEventsAreIgnored() async throws {
        let fetchCount = LockedBox(0)
        let continuation = LockedBox<AsyncThrowingStream<P046SessionStatusChangedReadModel, Error>.Continuation?>(nil)
        let model = Self.makeModel(
            fetchLineages: { Self.lineageConnection(runID: $0, marker: "fetch-\(fetchCount.withLock { $0 += 1; return $0 })") },
            subscribeStatus: { _ in AsyncThrowingStream { c in continuation.withLock { $0 = c } } }
        )
        model.updateSelectedRun("run-1")
        try await Task.sleep(nanoseconds: 100_000_000)
        continuation.value?.yield(Self.statusEvent(runID: "run-1", eventID: "event-1"))
        continuation.value?.yield(Self.statusEvent(runID: "run-1", eventID: "event-1"))
        try await Task.sleep(nanoseconds: 150_000_000)
        #expect(fetchCount.value == 2, "initial read plus one unique event refresh expected; got \(fetchCount.value)")
        model.updateSelectedRun(nil)
    }

    private static func makeGatingModel(
        queriesFired: LockedBox<[String]>,
        checkCapability: @escaping @Sendable () async throws -> Bool
    ) -> P046SessionObservabilityModel {
        P046SessionObservabilityModel(
            checkCapability: { queriesFired.withLock { $0.append("capability") }; return try await checkCapability() },
            fetchLineages: { _ in queriesFired.withLock { $0.append("lineages") }; throw P031GraphQLReadBoundaryError.graphqlErrors(["should not be called"]) },
            fetchKpi: { _ in queriesFired.withLock { $0.append("kpi") }; throw P031GraphQLReadBoundaryError.graphqlErrors(["should not be called"]) },
            fetchHealth: { _ in queriesFired.withLock { $0.append("health") }; throw P031GraphQLReadBoundaryError.graphqlErrors(["should not be called"]) },
            subscribeStatus: { _ in queriesFired.withLock { $0.append("subscribe") }; return AsyncThrowingStream { _ in } }
        )
    }

    private static func makeModel(
        fetchLineages: @escaping @Sendable (String) async throws -> P046SessionLineageConnectionReadModel,
        subscribeStatus: @escaping @Sendable (String) throws -> AsyncThrowingStream<P046SessionStatusChangedReadModel, Error>
    ) -> P046SessionObservabilityModel {
        P046SessionObservabilityModel(
            checkCapability: { true },
            fetchLineages: fetchLineages,
            fetchKpi: { P046SessionKpiSummaryReadModel(runId: $0, lineageCount: 1, generationCount: 1, activeGenerationCount: 1, closedGenerationCount: 0, totalTurnCount: 0, totalCostCents: 0, latestActivityAt: nil) },
            fetchHealth: { P046SessionHealthReadModel(runId: $0, state: "HEALTHY", thresholdsVersion: "p046_session_health_thresholds_v1", warnings: [], checkedAt: nil) },
            subscribeStatus: subscribeStatus
        )
    }

    nonisolated private static func lineageConnection(runID: String, marker: String) -> P046SessionLineageConnectionReadModel {
        P046SessionLineageConnectionReadModel(
            nodes: [P046SessionLineageReadModel(
                id: "\(runID)-lineage", agentId: "code_writer", lineageKey: marker, sessionReuseScope: "run",
                activeGenerationId: "generation-1", generationCount: 1, latestEventAt: nil, healthState: "HEALTHY", createdAt: nil
            )],
            pageInfo: .init(hasNextPage: false, endCursor: nil)
        )
    }

    nonisolated private static func statusEvent(
        runID: String, eventID: String?, status: String = "ACTIVE", resyncRequired: Bool = false
    ) -> P046SessionStatusChangedReadModel {
        P046SessionStatusChangedReadModel(
            runId: runID, lineageId: "lineage-1", generationId: "generation-1",
            eventId: eventID, status: status, recordedAt: "2026-05-24T00:00:00Z", resyncRequired: resyncRequired
        )
    }
}
