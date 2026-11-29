import Foundation
import Testing
@testable import Chainworks_Forge

@MainActor
@Suite("Proposal 031 thin GraphQL read boundary", .tags(.fast))
struct Proposal031ThinGraphQLReadBoundaryTests {

    // MARK: - Stage Topology & Attempt Parsing (REL-001 / READY-002)

    @Test("Stage read model decodes authoritative attemptNumber from GraphQL JSON")
    func testStageTopologyParsesAuthoritativeAttemptNumber() throws {
        let json = """
        {
            "id": "stage-exec-001",
            "runId": "run-001",
            "stageId": "stage-implement",
            "label": "Implement feature",
            "status": "running",
            "iteration": 1,
            "attemptNumber": 3,
            "projectionPresent": true,
            "projectionLag": false,
            "freshnessState": "fresh",
            "executions": []
        }
        """
        let stage = try JSONDecoder().decode(P031StageReadModel.self, from: Data(json.utf8))
        #expect(stage.attemptNumber == 3)
        #expect(stage.iteration == 1)
        #expect(stage.stageID == "stage-implement")
    }

    @Test("Stage read model handles null or missing attemptNumber gracefully")
    func testStageTopologyHandlesMissingAttemptNumber() throws {
        let json = """
        {
            "id": "stage-exec-002",
            "runId": "run-001",
            "stageId": "stage-review",
            "label": "Review",
            "status": "completed",
            "projectionPresent": true,
            "projectionLag": false,
            "freshnessState": "fresh",
            "executions": []
        }
        """
        let stage = try JSONDecoder().decode(P031StageReadModel.self, from: Data(json.utf8))
        #expect(stage.attemptNumber == nil)
    }

    // MARK: - Execution Identity & Lineage (ARCH-001 / READY-002)

    @Test("Runtime timeline event presentation preserves execution identity and lineage")
    func testRuntimeTimelineEventPreservesExecutionIdentity() {
        let original = P031RuntimeTimelineEventPresentation(
            id: "event-001",
            runID: "run-001",
            stageID: "stage-implement",
            agentID: "agent-coder",
            provider: "codex",
            eventKind: "model_response",
            title: "Code generated",
            detail: "Generated code snippet",
            surfaceLabel: "response_chunk",
            sessionGenerationID: "gen-1",
            timestamp: Date(timeIntervalSince1970: 1700000000),
            agentExecutionID: "exec-coder-1",
            stageExecutionID: "stage-exec-1"
        )

        #expect(original.agentExecutionID == "exec-coder-1")
        #expect(original.stageExecutionID == "stage-exec-1")

        let updated = original.withExecutionLineage(
            stageExecutionID: "stage-exec-2",
            agentExecutionID: "exec-coder-2"
        )
        #expect(updated.stageExecutionID == "stage-exec-2")
        #expect(updated.agentExecutionID == "exec-coder-2")
        #expect(updated.id == original.id)
    }

    // MARK: - Escalation Readback with ExecutionMetas (API-001 / API-002 / READY-002)

    @Test("Escalation chain state decodes executionMetas with multi-attempt metadata")
    func testEscalationChainsIncludeExecutionMetas() throws {
        let json = """
        {
            "id": "chain-001",
            "runId": "run-001",
            "stageId": "stage-implement",
            "agentId": "agent-coder",
            "policyId": "policy-default",
            "policyHash": "hash123",
            "statusRaw": "active",
            "chainAttemptIndex": 2,
            "createdAt": "2026-09-20T12:00:00Z",
            "updatedAt": "2026-09-20T12:05:00Z",
            "executionMetas": [
                {
                    "agentExecutionId": "exec-coder-attempt-1",
                    "escalationLedgerId": "ledger-001",
                    "tierId": "tier-profile-retry",
                    "tierKindRaw": "same_backend_retry",
                    "tierAttemptIndex": 1,
                    "triggerRaw": "rate_limit",
                    "digestVersion": "v1",
                    "capacityProbeCounter": 0,
                    "createdAt": "2026-09-20T12:01:00Z",
                    "updatedAt": "2026-09-20T12:02:00Z"
                },
                {
                    "agentExecutionId": "exec-coder-attempt-2",
                    "escalationLedgerId": "ledger-002",
                    "tierId": "tier-fallback",
                    "tierKindRaw": "backend_profile",
                    "tierAttemptIndex": 2,
                    "triggerRaw": "model_unavailable",
                    "digestVersion": "v1",
                    "capacityProbeCounter": 1,
                    "createdAt": "2026-09-20T12:03:00Z",
                    "updatedAt": "2026-09-20T12:04:00Z"
                }
            ]
        }
        """
        let chain = try JSONDecoder().decode(EscalationChainStateDTO.self, from: Data(json.utf8))
        #expect(chain.id == "chain-001")
        #expect(chain.executionMetas?.count == 2)
        #expect(chain.executionMetas?[0].agentExecutionId == "exec-coder-attempt-1")
        #expect(chain.executionMetas?[0].tierAttemptIndex == 1)
        #expect(chain.executionMetas?[1].agentExecutionId == "exec-coder-attempt-2")
        #expect(chain.executionMetas?[1].tierAttemptIndex == 2)
    }

    @Test("Escalation chain state decodes executionMetasTruncated flag (API-001)")
    func testEscalationChainDecodesExecutionMetasTruncated() throws {
        let jsonTruncated = """
        {
            "id": "chain-trunc",
            "runId": "run-001",
            "stageId": "stage-implement",
            "agentId": "agent-coder",
            "policyId": "policy-default",
            "policyHash": "hash123",
            "statusRaw": "active",
            "chainAttemptIndex": 2,
            "createdAt": "2026-09-20T12:00:00Z",
            "updatedAt": "2026-09-20T12:05:00Z",
            "executionMetasTruncated": true,
            "executionMetas": []
        }
        """
        let chainTruncated = try JSONDecoder().decode(EscalationChainStateDTO.self, from: Data(jsonTruncated.utf8))
        #expect(chainTruncated.executionMetasTruncated == true)

        let jsonNormal = """
        {
            "id": "chain-norm",
            "runId": "run-001",
            "stageId": "stage-implement",
            "agentId": "agent-coder",
            "policyId": "policy-default",
            "policyHash": "hash123",
            "statusRaw": "active",
            "chainAttemptIndex": 2,
            "createdAt": "2026-09-20T12:00:00Z",
            "updatedAt": "2026-09-20T12:05:00Z",
            "executionMetas": []
        }
        """
        let chainNormal = try JSONDecoder().decode(EscalationChainStateDTO.self, from: Data(jsonNormal.utf8))
        #expect(chainNormal.executionMetasTruncated == nil)
    }

    @Test("Runtime timeline subscription selects replay gap recovery fields")
    func testRuntimeTimelineSubscriptionSelectsReplayGapFields() {
        let selection = P031GraphQLDocuments.runtimeStatusChanged
            .split(whereSeparator: \.isNewline)
            .map { String($0).trimmingCharacters(in: .whitespaces) }

        #expect(selection.contains("gapDetected"))
        #expect(selection.contains("requiresFullRefetch"))
    }

    // MARK: - Read Boundary Mutation Protection (READY-002)

    @Test("Read boundary rejects forbidden mutation requests")
    func testReadBoundaryRejectsMutations() {
        let mutationDocument = """
        mutation ModifyRun($runId: String!) {
            abortRun(runId: $runId) {
                success
            }
        }
        """
        #expect(throws: P031GraphQLReadBoundaryError.self) {
            _ = try P031GraphQLReadRequest(
                operationName: "ModifyRun",
                document: mutationDocument
            )
        }
    }
}
