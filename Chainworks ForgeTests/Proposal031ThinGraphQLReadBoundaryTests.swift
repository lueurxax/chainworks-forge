import Foundation
import Testing
@testable import Chainworks_Forge

@MainActor
@Suite("Proposal 031 thin GraphQL read boundary", .tags(.fast))
struct Proposal031ThinGraphQLReadBoundaryTests {
    private func escalationChainJSON(id: String, extra: String = "", metas: String = "[]") -> String {
        let mid = extra.isEmpty ? "" : ",\(extra)"
        return #"{"id":"\#(id)","runId":"run-001","stageId":"stage-implement","agentId":"agent-coder","policyId":"policy-default","policyHash":"hash123","statusRaw":"active","chainAttemptIndex":2,"createdAt":"2026-09-20T12:00:00Z","updatedAt":"2026-09-20T12:05:00Z"\#(mid),"executionMetas":\#(metas)}"#
    }

    @Test("Stage read model decodes authoritative attemptNumber from GraphQL JSON")
    func testStageTopologyParsesAuthoritativeAttemptNumber() throws {
        let stage = try decodeJSON(
            P031StageReadModel.self,
            #"{"id":"stage-exec-001","runId":"run-001","stageId":"stage-implement","label":"Implement feature","status":"running","iteration":1,"attemptNumber":3,"projectionPresent":true,"projectionLag":false,"freshnessState":"fresh","executions":[]}"#
        )
        #expect(stage.attemptNumber == 3)
        #expect(stage.iteration == 1)
        #expect(stage.stageID == "stage-implement")
    }

    @Test("Stage read model handles null or missing attemptNumber gracefully")
    func testStageTopologyHandlesMissingAttemptNumber() throws {
        let stage = try decodeJSON(
            P031StageReadModel.self,
            #"{"id":"stage-exec-002","runId":"run-001","stageId":"stage-review","label":"Review","status":"completed","projectionPresent":true,"projectionLag":false,"freshnessState":"fresh","executions":[]}"#
        )
        #expect(stage.attemptNumber == nil)
    }

    @Test("Runtime timeline event presentation preserves execution identity and lineage")
    func testRuntimeTimelineEventPreservesExecutionIdentity() {
        let original = P031RuntimeTimelineEventPresentation(
            id: "event-001", runID: "run-001", stageID: "stage-implement", agentID: "agent-coder",
            provider: "codex", eventKind: "model_response", title: "Code generated", detail: "Generated code snippet",
            surfaceLabel: "response_chunk", sessionGenerationID: "gen-1",
            timestamp: Date(timeIntervalSince1970: 1_700_000_000),
            agentExecutionID: "exec-coder-1", stageExecutionID: "stage-exec-1"
        )
        #expect(original.agentExecutionID == "exec-coder-1")
        #expect(original.stageExecutionID == "stage-exec-1")
        let updated = original.withExecutionLineage(stageExecutionID: "stage-exec-2", agentExecutionID: "exec-coder-2")
        #expect(updated.stageExecutionID == "stage-exec-2")
        #expect(updated.agentExecutionID == "exec-coder-2")
        #expect(updated.id == original.id)
    }

    @Test("Escalation chain state decodes executionMetas with multi-attempt metadata")
    func testEscalationChainsIncludeExecutionMetas() throws {
        let metas = #"[{"agentExecutionId":"exec-coder-attempt-1","escalationLedgerId":"ledger-001","tierId":"tier-profile-retry","tierKindRaw":"same_backend_retry","tierAttemptIndex":1,"triggerRaw":"rate_limit","digestVersion":"v1","capacityProbeCounter":0,"createdAt":"2026-09-20T12:01:00Z","updatedAt":"2026-09-20T12:02:00Z"},{"agentExecutionId":"exec-coder-attempt-2","escalationLedgerId":"ledger-002","tierId":"tier-fallback","tierKindRaw":"backend_profile","tierAttemptIndex":2,"triggerRaw":"model_unavailable","digestVersion":"v1","capacityProbeCounter":1,"createdAt":"2026-09-20T12:03:00Z","updatedAt":"2026-09-20T12:04:00Z"}]"#
        let chain = try decodeJSON(EscalationChainStateDTO.self, escalationChainJSON(id: "chain-001", metas: metas))
        #expect(chain.id == "chain-001")
        #expect(chain.executionMetas?.count == 2)
        #expect(chain.executionMetas?[0].agentExecutionId == "exec-coder-attempt-1")
        #expect(chain.executionMetas?[0].tierAttemptIndex == 1)
        #expect(chain.executionMetas?[1].agentExecutionId == "exec-coder-attempt-2")
        #expect(chain.executionMetas?[1].tierAttemptIndex == 2)
    }

    @Test("Escalation chain state decodes executionMetasTruncated flag (API-001)")
    func testEscalationChainDecodesExecutionMetasTruncated() throws {
        let truncated = try decodeJSON(EscalationChainStateDTO.self, escalationChainJSON(id: "chain-trunc", extra: #""executionMetasTruncated":true"#))
        #expect(truncated.executionMetasTruncated == true)
        let normal = try decodeJSON(EscalationChainStateDTO.self, escalationChainJSON(id: "chain-norm"))
        #expect(normal.executionMetasTruncated == nil)
    }

    @Test("Runtime timeline subscription selects replay gap recovery fields")
    func testRuntimeTimelineSubscriptionSelectsReplayGapFields() {
        let selection = P031GraphQLDocuments.runtimeStatusChanged
            .split(whereSeparator: \.isNewline)
            .map { String($0).trimmingCharacters(in: .whitespaces) }
        #expect(selection.contains("gapDetected"))
        #expect(selection.contains("requiresFullRefetch"))
    }

    @Test("Read boundary rejects forbidden mutation requests")
    func testReadBoundaryRejectsMutations() {
        #expect(throws: P031GraphQLReadBoundaryError.self) {
            _ = try P031GraphQLReadRequest(
                operationName: "ModifyRun",
                document: "mutation ModifyRun($runId: String!) { abortRun(runId: $runId) { success } }"
            )
        }
    }
}
