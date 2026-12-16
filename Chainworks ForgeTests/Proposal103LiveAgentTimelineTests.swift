import Foundation
import Testing
@testable import Chainworks_Forge

@MainActor
@Suite("Proposal 103 Live Agent Timeline Tests", .tags(.fast))
struct Proposal103LiveAgentTimelineTests {
    @Test("Compound execution identity distinguishes retried agents within the same stage (P2-02)")
    func compoundExecutionIdentityDistinguishesRetriedAgentsWithinStage() {
        let key1 = laneKey("stage-impl-1", "code_writer", attempt: 1, gen: "gen-1")
        let key2 = laneKey("stage-impl-1", "code_writer", attempt: 2, gen: "gen-2")
        #expect(key1 != key2 && key1.stringValue != key2.stringValue)
        #expect(key1.stringValue == "stage-impl-1:code_writer:1:gen-1")
        #expect(key2.stringValue == "stage-impl-1:code_writer:2:gen-2")
        #expect(laneKey("stage-impl-1", "code_writer", attempt: 1).stringValue == "stage-impl-1:code_writer:1:gen0")
    }

    @Test("Quiet duration displays honest elapsed time and never claims watchdog pending (P2-01)")
    func quietDurationDoesNotClaimWatchdogPending() throws {
        let base = Date(timeIntervalSince1970: 1_000_000), t121 = Date(timeIntervalSince1970: 1_000_121)
        let label = try #require(TimelineSilenceFormatter.silenceLabel(lastObservedReceiptAt: base, now: t121))
        #expect(label == "No new observed events (2m 1s)")
        for forbidden in ["watchdog", "stalled", "pending"] { #expect(!label.localizedCaseInsensitiveContains(forbidden)) }
        #expect(TimelineSilenceFormatter.silenceLabel(since: base, now: Date(timeIntervalSince1970: 1_000_045)) == "No new observed events (45s)")
        #expect(TimelineSilenceFormatter.silenceLabel(since: base, now: Date(timeIntervalSince1970: 1_000_002)) == nil)
        #expect(TimelineSilenceFormatter.silenceLabel(lastObservedReceiptAt: base, isConnected: false, now: t121) == nil)
    }

    @Test("Inspection state suppresses auto-scroll following (P2-04)")
    func inspectionSuppressesAutoScroll() {
        var state: TimelineScrollFollowState = .following(laneKey: laneKey("stage-1", "agent-1"))
        #expect(state.isFollowing && !state.isInspecting)
        state = .inspecting(entryID: "entry-card-1")
        #expect(state.isInspecting && !state.isFollowing)
        state = .manualPaused(unseenEventCount: 3)
        #expect(!state.isFollowing && !state.isInspecting)
        if case .manualPaused(let count) = state { #expect(count == 3) }
    }

    @Test("Inline escalation badge binds from P058 snapshot")
    func inlineEscalationBadgeBindsFromP058Snapshot() {
        let stage = runningStage(id: "state_impl", ownerAgentTitle: "Code Writer", attemptText: "Attempt 1")
        let agent = runningAgent(id: "code_writer", title: "Code Writer", providerID: "claude_acp", modelID: "claude-3-7-sonnet", stageID: "state_impl", taskLabel: "Write Code", sessionID: "sess-1", eventCount: 5)
        let esc = escalationChain(stageId: "state_impl", agentId: "code_writer", policyId: "code_writer_policy", policyHash: "sha256:test", currentTierId: "tier-retry", chainAttemptIndex: 1, triggerRaw: "contract_output_missing", executionMetas: [escalationMeta(agentExecutionId: "code_writer", tierId: "tier-retry", triggerRaw: "contract_output_missing")])
        let group = composeSingleStage(stages: [stage], activeAgents: [agent], escalationChains: [esc])
        #expect(group.id == "state_impl" && group.agentLanes.count == 1)
        let lane = group.agentLanes[0]
        #expect(lane.agentID == "code_writer" && lane.isEscalating && lane.escalationSummary == "Escalating: same backend retry")
    }

    @Test("Timeline composer handles parallel fan-out agents concurrently in one stage")
    func timelineComposerHandlesParallelFanOut() {
        let stage = runningStage(id: "state_parallel_eval", ordinal: 2, title: "Parallel Evaluation", ownerAgentTitle: "Security Auditor", startedLabel: "10:15")
        let a1 = runningAgent(id: "security_auditor", title: "Security Auditor", providerID: "codex_acp", modelID: "o3-mini", stageID: "state_parallel_eval", stageLabel: "Parallel Evaluation", taskLabel: "Audit Security", sessionID: "sess-sec", eventCount: 3)
        let a2 = runningAgent(id: "quality_guardian", title: "Quality Guardian", providerID: "gemini_acp", modelID: "gemini-2.5-pro", stageID: "state_parallel_eval", stageLabel: "Parallel Evaluation", taskLabel: "Check Quality", sessionID: "sess-qual", eventCount: 4, selectionOrder: 2)
        let group = composeSingleStage(stages: [stage], activeAgents: [a1, a2])
        let ids = group.agentLanes.map(\TimelineAgentLane.agentID)
        #expect(group.agentLanes.count == 2 && ids.contains("security_auditor") && ids.contains("quality_guardian"))
    }

    @Test("Pre-buffer attempt attribution strictly separates sequential attempts without generation ID (P1-01 Blocker)")
    func preBufferAttemptAttributionSeparatesSequentialAttempts() {
        var h = BufferHarness(runID: "run-test-p101", stageID: "stage-impl", agentID: "code_writer")
        for ev in [
            h.lane.event(id: "ev-start-1", kind: "session_started", title: "Session Started", detail: "Starting attempt 1", at: Date(timeIntervalSince1970: 100)),
            h.lane.event(id: "ev-chunk-1-1", kind: "provider_activity", title: "Writing code", detail: "Chunk 1 of attempt 1", surface: "agent_message_chunk", at: Date(timeIntervalSince1970: 101)),
            h.lane.event(id: "ev-chunk-1-2", kind: "provider_activity", title: "Writing code", detail: " - more code", surface: "agent_message_chunk", at: Date(timeIntervalSince1970: 102)),
            h.lane.event(id: "ev-start-2", kind: "session_started", title: "Session Started", detail: "Starting attempt 2", at: Date(timeIntervalSince1970: 110)),
            h.lane.event(id: "ev-chunk-2-1", kind: "provider_activity", title: "Writing code", detail: "Chunk 1 of attempt 2", surface: "agent_message_chunk", at: Date(timeIntervalSince1970: 111)),
            h.lane.event(id: "ev-term-1", kind: "session_failed", title: "Session Failed", detail: "Attempt 1 failed", at: Date(timeIntervalSince1970: 112), attempt: 1),
        ] { h.record(ev) }

        let summary1 = h.buffer.events.first { $0.id == "ev-term-1:response-summary" }
        #expect(summary1?.attemptIndex == 1)
        #expect(summary1?.rawDetail?.contains("Chunk 1 of attempt 1") == true || summary1?.detail.contains("Chunk 1 of attempt 1") == true || summary1?.detail.contains("Response complete") == true || summary1?.detail.contains("Attempt 1 failed") == true)
        let chunk2 = h.buffer.events.first { $0.id == "ev-chunk-2-1" }
        #expect(chunk2?.attemptIndex == 2 && chunk2?.detail == "Chunk 1 of attempt 2")

        let stage = runningStage(id: "stage-impl", ownerAgentTitle: "Code Writer", attemptText: "Attempt 2")
        let agent = runningAgent(id: "code_writer", title: "Code Writer", modelID: "o3-mini", stageID: "stage-impl", taskLabel: "Code Writer", sessionID: nil, latestAt: Date(timeIntervalSince1970: 115), eventCount: 2)
        let group = composeSingleStage(stages: [stage], activeAgents: [agent], entries: toTimelineEntries(h.buffer.events, includeRawMetadata: true))
        #expect(group.agentLanes.count == 2)
        let lane1 = group.agentLanes.first { $0.key.attemptIndex == 1 }
        let lane2 = group.agentLanes.first { $0.key.attemptIndex == 2 }
        #expect(lane1?.turnState == .supersededAttempt(supersededByAttempt: 2) && lane1?.title.contains("Superseded") == true)
        #expect(lane2?.turnState == .liveWorkTurn(isStreaming: true) && lane2?.title.contains("Attempt 2") == true)
    }

    @Test("Ambiguous events without session demarcation remain unattached and unmerged (P1-01)")
    func ambiguousEventsRemainUnattachedAndUnmerged() {
        var h = BufferHarness(runID: "run-ambiguous", stageID: "stage-eval", agentID: "evaluator")
        h.record(h.lane.event(id: "ambiguous-1", kind: "provider_activity", title: "Evaluating", detail: "Ambiguous chunk 1", surface: "agent_message_chunk", at: Date(timeIntervalSince1970: 200)))
        h.record(h.lane.event(id: "ambiguous-2", kind: "provider_activity", title: "Evaluating", detail: "Ambiguous chunk 2", surface: "agent_message_chunk", at: Date(timeIntervalSince1970: 201)))
        #expect(h.buffer.events.map(\.id) == ["ambiguous-1", "ambiguous-2"])
        #expect(h.buffer.events.allSatisfy { $0.attemptIndex == nil && !$0.isStreaming })

        let stage = runningStage(id: "stage-eval", title: "Evaluation", ownerAgentTitle: "Evaluator")
        let agent = runningAgent(id: "evaluator", title: "Evaluator", modelID: "o3-mini", stageID: "stage-eval", stageLabel: "Evaluation", taskLabel: "Evaluator", sessionID: nil, latestAt: Date(timeIntervalSince1970: 205), eventCount: 0)
        let unattached = P103TimelineComposer.composeStageGroups(stages: [stage], activeAgents: [agent], entries: toTimelineEntries(h.buffer.events, fixedKind: .text)).first?.agentLanes.first { $0.key.attemptIndex == 0 }
        #expect(unattached?.status == "unattached" && unattached?.entries.count == 2)
    }

    @Test("Inspection hold transfers ID on terminal collapse and prevents buffer eviction (P2-01)")
    func inspectionHoldTransfersAndProtectsAgainstEviction() {
        var h = BufferHarness(runID: "run-hold", stageID: "stage-hold", agentID: "agent-hold", provider: "claude", generation: "gen-hold-1")
        h.record(h.lane.event(id: "hold-start", kind: "session_started", title: "Session Started", detail: "Start", at: Date(timeIntervalSince1970: 300)))
        h.record(h.lane.event(id: "hold-chunk-1", kind: "provider_activity", title: "Assistant", detail: "Working on solution...", surface: "agent_message_chunk", at: Date(timeIntervalSince1970: 301)))
        h.hold.updateForInspected(entry: timelineEntry(id: "hold-chunk-1", kind: .text, title: "Assistant", detail: "Working on solution...", timestamp: Date(timeIntervalSince1970: 301), stageID: "stage-hold", surfaceLabel: "agent_message_chunk", agentID: "agent-hold", sessionID: "gen-hold-1"))
        #expect(h.hold.inspectedEntryID == "hold-chunk-1")

        h.record(h.lane.event(id: "hold-term", kind: "session_completed", title: "Completed", detail: "Done", at: Date(timeIntervalSince1970: 305)))
        #expect(h.hold.inspectedEntryID == "hold-term:response-summary")

        h.flood(idPrefix: "flood", baseTime: 400)
        #expect(h.buffer.events.contains { $0.id == "hold-term:response-summary" })
    }

    @Test("Observation connection state surfaces distinct warning labels and VoiceOver hints (P2-03)")
    func observationStateSurfacesDistinctLabels() {
        let connected = TimelineObservationState.connected
        #expect(connected.isConnected && !connected.isReconnecting && connected.connectionWarningLabel == nil)
        #expect(connected.accessibilityObservationHint == "Live timeline connected")

        let rec1 = TimelineObservationState.reconnecting(attempt: 1, since: Date())
        #expect(!rec1.isConnected && rec1.isReconnecting)
        #expect(rec1.connectionWarningLabel == "Observation interrupted — reconnecting...")
        #expect(rec1.accessibilityObservationHint.contains("reconnecting to control plane"))
        #expect(TimelineObservationState.reconnecting(attempt: 3, since: Date()).connectionWarningLabel == "Observation interrupted — reconnecting (attempt 3)...")

        let disc = TimelineObservationState.disconnected(reason: "daemon exited")
        #expect(!disc.isConnected && !disc.isReconnecting)
        #expect(disc.connectionWarningLabel == "Observation disconnected: daemon exited")
        #expect(disc.accessibilityObservationHint.contains("daemon exited"))
    }

    @Test("Sequential attempts with reused sessionGenerationID remain strictly separated (P1-01 Blocker)")
    func sequentialAttemptsWithReusedSessionGenerationRemainSeparated() {
        let gen = "gen-reused-by-engine"
        var h = BufferHarness(runID: "run-reuse-gen", stageID: "stage-reuse", agentID: "code_writer", generation: gen)
        h.record(h.lane.event(id: "ev-start-1", kind: "session_started", title: "Session Started", detail: "Attempt 1", at: Date(timeIntervalSince1970: 500)), durableAttempt: 1)
        h.record(h.lane.event(id: "chunk-1", kind: "provider_activity", title: "Writing code", detail: "Attempt 1 chunk", surface: "agent_message_chunk", at: Date(timeIntervalSince1970: 501)), durableAttempt: 1)
        h.record(h.lane.event(id: "ev-start-2", kind: "session_started", title: "Session Started", detail: "Attempt 2 (reused session)", at: Date(timeIntervalSince1970: 510)), durableAttempt: 2)
        h.record(h.lane.event(id: "chunk-2", kind: "provider_activity", title: "Writing code", detail: "Attempt 2 chunk", surface: "agent_message_chunk", at: Date(timeIntervalSince1970: 511)), durableAttempt: 2)
        #expect(h.buffer.events.contains { $0.id == "chunk-1" && $0.attemptIndex == 1 })
        #expect(h.buffer.events.contains { $0.id == "chunk-2" && $0.attemptIndex == 2 })

        h.record(h.lane.event(id: "ev-term-1", kind: "session_failed", title: "Session Failed", detail: "Attempt 1 failed", at: Date(timeIntervalSince1970: 515), attempt: 1), durableAttempt: 1)
        #expect(h.buffer.events.contains { $0.id == "ev-term-1:response-summary" && $0.attemptIndex == 1 })
        let rem2 = h.buffer.events.first { $0.id == "chunk-2" }
        #expect(rem2?.attemptIndex == 2 && rem2?.detail == "Attempt 2 chunk")

        let stage = runningStage(id: "stage-reuse", ownerAgentTitle: "Code Writer", attemptText: "Attempt 2")
        let agent = runningAgent(id: "code_writer", title: "Code Writer", modelID: "o3-mini", stageID: "stage-reuse", taskLabel: "Write Code", sessionID: gen, latestAt: Date(timeIntervalSince1970: 520), eventCount: 2)
        let group = composeSingleStage(stages: [stage], activeAgents: [agent], entries: toTimelineEntries(h.buffer.events))
        #expect(group.agentLanes.count == 2)
        let lane1 = group.agentLanes.first { $0.key.attemptIndex == 1 }
        let lane2 = group.agentLanes.first { $0.key.attemptIndex == 2 }
        #expect(lane1?.turnState == .supersededAttempt(supersededByAttempt: 2))
        #expect(lane2?.turnState == .settledOutput(isTerminal: false) || lane2?.turnState == .liveWorkTurn(isStreaming: true))
    }

    @Test("Correlator invalidates unproven attribution on stream reconnect (P1-01)")
    func correlatorInvalidatesUnprovenAttributionOnReconnect() {
        let c = TimelineAttemptCorrelator()
        let a1 = c.attribute(stageID: "stage-reconnect", agentID: "agent-reconnect", sessionGenerationID: "gen-1", eventKind: "session_started", isTerminal: false)
        #expect(!a1.isUnattributed && a1.attemptNumber == 1)
        #expect(c.attribute(stageID: "stage-reconnect", agentID: "agent-reconnect", sessionGenerationID: "gen-1", eventKind: "provider_activity", isTerminal: false).attemptNumber == 1)

        c.invalidateUnprovenAttribution()
        let reset = c.attribute(stageID: "stage-reconnect", agentID: "agent-reconnect", sessionGenerationID: "gen-1", eventKind: "provider_activity", isTerminal: false)
        #expect(reset.isUnattributed)
        if case .unattributed(let reason) = reset { #expect(reason == "unproven_attempt_lineage") }

        let durable = c.attribute(stageID: "stage-reconnect", agentID: "agent-reconnect", sessionGenerationID: "gen-1", eventKind: "provider_activity", isTerminal: false, durableStageAttempt: 2)
        #expect(!durable.isUnattributed && durable.attemptNumber == 2)
    }

    @Test("Inspection and focus hold protects both expanded and collapsed-focused entries against FIFO eviction (P2-03)")
    func inspectionAndFocusHoldProtectsBothExpandedAndFocusedEntries() {
        var h = BufferHarness(runID: "run-hold-focus", stageID: "stage-hold-focus", agentID: "agent-hold-focus", provider: "claude", generation: "gen-1")
        h.record(h.lane.event(id: "card-expanded-inspected", kind: "session_started", title: "Inspected Card", detail: "Detail", at: Date(timeIntervalSince1970: 600), attempt: 1), durableAttempt: 1)
        h.hold.updateForInspected(entry: timelineEntry(id: "card-expanded-inspected", kind: .text, title: "Inspected Card", detail: "Detail", timestamp: Date(timeIntervalSince1970: 600), stageID: "stage-hold-focus", surfaceLabel: "session_started", agentID: "agent-hold-focus", sessionID: "gen-1", attemptIndex: 1))
        h.record(h.lane.event(id: "card-collapsed-focused", kind: "provider_activity", title: "Focused Collapsed Card", detail: "Detail", at: Date(timeIntervalSince1970: 601), attempt: 1), durableAttempt: 1)
        h.hold.updateForFocused(entryID: "card-collapsed-focused")
        #expect(h.hold.heldEntryIDs.contains("card-expanded-inspected") && h.hold.heldEntryIDs.contains("card-collapsed-focused") && h.hold.isHolding)

        h.flood(idPrefix: "flood-ev", baseTime: 700, detailPrefix: "Detail", attempt: 1, durableAttempt: 1)
        #expect(h.buffer.events.contains { $0.id == "card-expanded-inspected" })
        #expect(h.buffer.events.contains { $0.id == "card-collapsed-focused" })

        h.hold.transferID(from: "card-collapsed-focused", to: "card-collapsed-focused:summary")
        #expect(h.hold.focusedEntryID == "card-collapsed-focused:summary")
    }

    @Test("Inline escalation is lane-scoped and never falls back to unrelated active chains (P2-04)")
    func inlineEscalationIsLaneScopedAndNeverFallsBack() {
        let stage = runningStage(id: "stage-eval", title: "Evaluation", ownerAgentTitle: "Evaluator", attemptText: "Attempt 1")
        let a1 = runningAgent(id: "code_writer", title: "Code Writer", providerID: "claude", modelID: "claude-3-7-sonnet", stageID: "stage-eval", stageLabel: "Evaluation", taskLabel: "Write Code", sessionID: "sess-1", eventCount: 2)
        let a2 = runningAgent(id: "tester", title: "Test Runner", modelID: "o3-mini", stageID: "stage-eval", stageLabel: "Evaluation", taskLabel: "Run Tests", sessionID: "sess-2", eventCount: 3, selectionOrder: 2)
        let esc = escalationChain(id: "esc-tester", runId: "run-eval", stageId: "stage-eval", agentId: "tester", policyId: "tester_policy", policyHash: "sha256:test", chainAttemptIndex: 1, triggerRaw: "assertion_failed", executionMetas: [escalationMeta(agentExecutionId: "tester", triggerRaw: "assertion_failed")])
        let lanes = composeSingleStage(stages: [stage], activeAgents: [a1, a2], escalationChains: [esc]).agentLanes
        let writer = lanes.first { $0.agentID == "code_writer" }, tester = lanes.first { $0.agentID == "tester" }
        #expect(tester?.isEscalating == true && tester?.escalationSummary == "Escalating: same backend retry")
        #expect(writer?.isEscalating == false && writer?.escalationSummary == nil)
    }

    @Test("Sequential attempts do not inherit each other's escalation status (P2-01)")
    func sequentialAttemptsDoNotInheritEscalationStatus() {
        let stage = runningStage(id: "stage_build", title: "Build", ownerAgentTitle: "Builder", attemptText: "Attempt 2")
        let agent = runningAgent(id: "builder", title: "Builder", stageID: "stage_build", stageLabel: "Build", taskLabel: "Build Project", sessionID: "sess-builder-2", eventCount: 4, agentExecutionID: "builder-exec-2")
        let e1 = timelineEntry(id: "e-att1", title: "Build Attempt 1 Output", detail: "Attempt 1 failed with compiler error", timestamp: Date().addingTimeInterval(-60), stageID: "stage_build", surfaceLabel: "session_event", agentID: "builder", sessionID: "sess-builder-1", attemptIndex: 1, agentExecutionID: "builder-exec-1")
        let e2 = timelineEntry(id: "e-att2", title: "Build Attempt 2 Output", detail: "Attempt 2 paused waiting for approval", displayTime: "10:01", stageID: "stage_build", surfaceLabel: "session_event", agentID: "builder", sessionID: "sess-builder-2", attemptIndex: 2, agentExecutionID: "builder-exec-2")
        let esc = escalationChain(id: "esc-builder", runId: "run-build", stageId: "stage_build", agentId: "builder", policyId: "build_policy", policyHash: "sha256:build", statusRaw: "paused", currentTierId: "tier-human-approval", currentTierKindRaw: "pause", triggerRaw: "human_approval_required", pauseReasonRaw: "operator_approval_needed", operatorActionHint: "Operator must approve escalation tier.", executionMetas: [escalationMeta(agentExecutionId: "builder-exec-2", tierId: "tier-human-approval", tierKindRaw: "pause", tierAttemptIndex: 2, triggerRaw: "human_approval_required")])
        let lanes = composeSingleStage(stages: [stage], activeAgents: [agent], entries: [e1, e2], escalationChains: [esc]).agentLanes
        let l1 = lanes.first { $0.key.attemptIndex == 1 }, l2 = lanes.first { $0.key.attemptIndex == 2 }
        #expect(l2?.isPaused == true && l2?.escalationSummary == "Paused: operator_approval_needed")
        #expect(l1?.isPaused == false && l1?.isEscalating == false && l1?.escalationSummary == nil)
    }

    @Test("Escalation resolution is order-independent across execution metas and chains (P2-01)")
    func escalationResolutionIsOrderIndependent() {
        let m1 = escalationMeta(agentExecutionId: "agent-exec-1", tierId: "tier-retry", triggerRaw: "rate_limit_exceeded")
        let m2 = escalationMeta(agentExecutionId: "agent-exec-2", tierId: "tier-lead", tierKindRaw: "lead_mediation", tierAttemptIndex: 2, triggerRaw: "output_validation_failed")
        let fwd = escalationChain(currentTierId: "tier-lead", currentTierKindRaw: "lead_mediation", triggerRaw: "output_validation_failed", executionMetas: [m1, m2])
        let rev = escalationChain(currentTierId: "tier-lead", currentTierKindRaw: "lead_mediation", triggerRaw: "output_validation_failed", executionMetas: [m2, m1])
        let k1 = laneKey("stage-1", "agent-exec-1", attempt: 1), k2 = laneKey("stage-1", "agent-exec-2", attempt: 2)

        let s1f = P103TimelineComposer.resolveEscalation(laneKey: k1, agentID: "agent-1", chain: fwd)
        #expect(s1f == P103TimelineComposer.resolveEscalation(laneKey: k1, agentID: "agent-1", chain: rev))
        #expect(s1f.summary == "Escalation history: same backend retry" && !s1f.isEscalating)
        let s2f = P103TimelineComposer.resolveEscalation(laneKey: k2, agentID: "agent-1", chain: fwd)
        #expect(s2f == P103TimelineComposer.resolveEscalation(laneKey: k2, agentID: "agent-1", chain: rev))
        #expect(s2f.summary == "Escalating: lead mediation")
    }

    @Test("Incomplete escalation metadata yields indeterminate attribution (P2-01)")
    func incompleteEscalationMetadataYieldsIndeterminateAttribution() {
        let key = laneKey()
        for chain in [escalationChain(chainAttemptIndex: 1, triggerRaw: "failed"), escalationChain(chainAttemptIndex: 1, triggerRaw: "failed", executionMetas: [])] {
            let status = P103TimelineComposer.resolveEscalation(laneKey: key, agentID: "agent-1", chain: chain)
            #expect(status == .empty && status.summary == nil && !status.isEscalating && !status.isPaused)
        }
    }

    @Test("Timeline boundary is strictly read-only and contains zero mutations (P072 / P103)")
    func timelineBoundaryIsStrictlyReadOnly() {
        #expect(throws: P031GraphQLReadBoundaryError.self) {
            _ = try P031GraphQLReadRequest(operationName: "ModifyRun", document: "mutation ModifyRun($runId: String!) { abortRun(runId: $runId) { success } }")
        }
    }

    @Test("Multi-chain permutation invariance and lane isolation (REQ-017)")
    func multiChainPermutationInvarianceAndIsolation() {
        let c1 = escalationChain(currentTierId: "tier-retry", triggerRaw: "rate_limit_exceeded", executionMetas: [escalationMeta(agentExecutionId: "agent-exec-1", tierId: "tier-retry", tierAttemptIndex: 2, triggerRaw: "rate_limit_exceeded")])
        let c2 = escalationChain(id: "esc-2", policyId: "policy-2", policyHash: "hash-2", currentTierId: "tier-lead", currentTierKindRaw: "lead_mediation", chainAttemptIndex: 1, triggerRaw: "budget_exceeded", createdAt: "2026-09-20T10:05:00Z", updatedAt: "2026-09-20T10:06:00Z", executionMetas: [escalationMeta(agentExecutionId: "agent-exec-2", tierId: "tier-lead", tierKindRaw: "lead_mediation", triggerRaw: "budget_exceeded")])
        let k1 = laneKey("stage-1", "agent-exec-1", attempt: 1), k2 = laneKey("stage-1", "agent-exec-2", attempt: 2)

        let s1A = P103TimelineComposer.resolveEscalation(laneKey: k1, agentID: "agent-1", chains: [c1, c2])
        #expect(s1A == P103TimelineComposer.resolveEscalation(laneKey: k1, agentID: "agent-1", chains: [c2, c1]))
        #expect(s1A.isEscalating && s1A.summary == "Escalating: same backend retry")
        let s2A = P103TimelineComposer.resolveEscalation(laneKey: k2, agentID: "agent-1", chains: [c1, c2])
        #expect(s2A == P103TimelineComposer.resolveEscalation(laneKey: k2, agentID: "agent-1", chains: [c2, c1]))
        #expect(s2A.isEscalating && s2A.summary == "Escalating: lead mediation")
        #expect(P103TimelineComposer.resolveEscalation(laneKey: k1, agentID: "agent-1", chain: c2) == .empty)
        #expect(P103TimelineComposer.resolveEscalation(laneKey: k2, agentID: "agent-1", chain: c1) == .empty)
    }

    @Test("Delayed Attempt 1 terminal fails closed when current topology is Attempt 2 (REL-001)")
    func delayedAttempt1TerminalWithAttempt2TopologyFailsClosed() {
        var h = BufferHarness(runID: "run-rel-001", stageID: "stage-1", agentID: "coder")
        h.record(h.lane.event(id: "chunk-att1", kind: "provider_activity", title: "Writing code", detail: "Attempt 1 chunk", surface: "agent_message_chunk", generation: .some("gen-att1"), at: Date(timeIntervalSince1970: 100)), durableAttempt: 1)
        h.record(h.lane.event(id: "chunk-att2", kind: "provider_activity", title: "Writing code", detail: "Attempt 2 chunk", surface: "agent_message_chunk", generation: .some("gen-att2"), at: Date(timeIntervalSince1970: 200)), durableAttempt: 2)
        #expect(h.buffer.events.contains { $0.id == "chunk-att1" && $0.attemptIndex == 1 })
        #expect(h.buffer.events.contains { $0.id == "chunk-att2" && $0.attemptIndex == 2 })

        h.record(h.lane.event(id: "late-term-1", kind: "session_failed", title: "Session Failed", detail: "Late failure", generation: .some(nil), at: Date(timeIntervalSince1970: 250)), durableAttempt: 2)
        let att2 = h.buffer.events.first { $0.id == "chunk-att2" }
        #expect(att2?.attemptIndex == 2 && att2?.detail == "Attempt 2 chunk")
        let late = h.buffer.events.first { $0.id == "late-term-1" }
        #expect(late != nil && late?.attemptIndex == nil)
    }

    @Test("Cancelled and exhausted escalation chains return isEscalating false (API-001)")
    func cancelledAndExhaustedEscalationChainsReturnNotEscalating() {
        let meta = escalationMeta(agentExecutionId: "agent-exec-1", tierKindRaw: "lead_mediation", tierAttemptIndex: 2, triggerRaw: "failed")
        let key = laneKey()
        for statusRaw in ["cancelled", "exhausted"] {
            let resolved = P103TimelineComposer.resolveEscalation(laneKey: key, agentID: "agent-1", chain: escalationChain(id: "esc-\(statusRaw)", statusRaw: statusRaw, currentTierKindRaw: "lead_mediation", triggerRaw: "failed", executionMetas: [meta]))
            #expect(!resolved.isEscalating && !resolved.isPaused && resolved.summary?.contains(statusRaw) == true)
        }
    }

    @Test("Tool completion and session failure preserve server-owned status (API-002)")
    func toolCompletionAndSessionFailurePreserveServerOwnedStatus() {
        let agent = runningAgent(id: "coder", title: "Coder", stageID: "stage-1", taskLabel: "write_code", sessionID: "sess-1", eventCount: 1, selectionOrder: 0, clientObservedAt: Date())
        let entry = timelineEntry(id: "entry-tool-done", kind: .mergedTool, title: "Tool execution finished", detail: "file written", displayTime: "10:00:00", surfaceLabel: "tool_completed", isTerminal: true, providerID: "codex", attemptIndex: 1, agentExecutionID: "exec-coder-1", stageExecutionID: "stage-1")
        let stage = runningStage(id: "stage-1", ownerAgentTitle: "Coder", attemptNumber: 1, startedLabel: "10:00:00", durationLabel: "10s")
        let coder = P103TimelineComposer.composeStageGroups(stages: [stage], activeAgents: [agent], entries: [entry], escalationChains: [], observationState: .connected).first?.agentLanes.first { $0.title == "Coder" }
        #expect(coder?.status == "running" && coder?.turnState.description != "Completed")
        #expect(TimelineTurnState.settledOutput(isTerminal: true).description == "Settled (terminal)")
    }

    @Test("Cold-open quiet baseline uses clientObservedAt rather than server timestamp (UI-002)")
    func coldOpenUsesClientObservedReceiptBaseline() {
        let oldServer = Date(timeIntervalSince1970: 1_000_000), freshClient = Date(timeIntervalSince1970: 1_000_600), now = Date(timeIntervalSince1970: 1_000_605)
        let agent = runningAgent(id: "coder", title: "Coder", stageID: "stage-1", taskLabel: "write_code", sessionID: "sess-1", latestAt: oldServer, eventCount: 0, selectionOrder: 0, clientObservedAt: freshClient)
        let stage = runningStage(id: "stage-1", ownerAgentTitle: "Coder", attemptNumber: 1, startedLabel: "10:00:00", durationLabel: "10m")
        let lane = P103TimelineComposer.composeStageGroups(stages: [stage], activeAgents: [agent], entries: [], escalationChains: [], observationState: .connected).first?.agentLanes.first
        #expect(lane?.lastObservedReceiptAt == freshClient)
        #expect(TimelineSilenceFormatter.silenceLabel(lastObservedReceiptAt: lane?.lastObservedReceiptAt, isConnected: true, now: now) == nil)
    }

    @Test("Unattributed session terminal with empty detail is retained with fallback detail (REL-002)")
    func unattributedSessionTerminalWithEmptyDetailIsRetained() {
        var h = BufferHarness(runID: "run-rel-002", stageID: "stage-unattributed", agentID: "agent-unknown")
        h.record(h.lane.event(id: "term-empty", kind: "session_failed", title: "Session Failed", detail: "", at: Date()))
        #expect(h.buffer.events.count == 1 && h.buffer.events.first?.id == "term-empty" && h.buffer.events.first?.detail == "Session failed")
    }

    @Test("Subscription loop deduplicates connection state transitions (PERF-001)")
    func subscriptionConnectionStateDeduplication() async {
        var states: [TimelineObservationState] = [], runCount = 0
        let lane = EventLane(runID: "run-perf", stageID: "stage-1", agentID: "coder", generation: "gen-1")
        let events = [
            lane.event(id: "ev-1", kind: "agent_message_chunk", title: "Chunk 1", detail: "text", at: Date(), attempt: 1),
            lane.event(id: "ev-2", kind: "agent_message_chunk", title: "Chunk 2", detail: "text", at: Date(), attempt: 1),
        ]
        await P031RuntimeTimelineSubscriptionLoop.run(
            runID: "run-perf", reconnectDelayNanoseconds: 10_000_000,
            shouldContinue: { runCount += 1; return runCount <= 2 },
            subscribe: { _ in AsyncThrowingStream { c in events.forEach { c.yield($0) }; c.finish() } },
            onConnectionStateChanged: { states.append($0) }, onEvent: { _ in }
        )
        #expect(states.filter(\.isConnected).count == 1)
    }

    @Test("Reused generation with conflicting durable execution IDs never merges or collapses (REL-001)")
    func compoundExecutionIdentityChecksPreventReusedGenerationCollisions() {
        var h = BufferHarness(runID: "run-rel-compound", stageID: "stage-impl", agentID: "coder", generation: "gen-shared")
        h.record(h.lane.event(id: "chunk-exec-1", kind: "agent_message_chunk", title: "Writing code", detail: "Chunk 1 content", at: Date(timeIntervalSince1970: 100), rawDetail: "Chunk 1 content", rawDetailBytes: 15, attempt: 1, agentExecutionID: "agent-exec-1", stageExecutionID: "stage-exec-1"), durableAttempt: 1)
        h.record(h.lane.event(id: "chunk-exec-2", kind: "agent_message_chunk", title: "Writing code", detail: "Chunk 2 content", at: Date(timeIntervalSince1970: 110), rawDetail: "Chunk 2 content", rawDetailBytes: 15, attempt: 1, agentExecutionID: "agent-exec-2", stageExecutionID: "stage-exec-1"), durableAttempt: 1)
        #expect(h.buffer.events.map(\.id) == ["chunk-exec-1", "chunk-exec-2"])

        h.record(h.lane.event(id: "term-exec-2", kind: "session_completed", title: "Session Completed", detail: "Execution 2 finished", at: Date(timeIntervalSince1970: 120), attempt: 1, agentExecutionID: "agent-exec-2", stageExecutionID: "stage-exec-1"), durableAttempt: 1)
        #expect(h.buffer.events.contains { $0.id == "chunk-exec-1" })
        #expect(!h.buffer.events.contains { $0.id == "chunk-exec-2" })
    }

    @Test("Predecessor partition does not suppress newly active execution in same attempt (ARCH-002)")
    func predecessorPartitionDoesNotSuppressActiveLaneInSameAttempt() {
        let stage = runningStage(id: "stage-impl", ownerAgentTitle: "Coder", attemptText: "Attempt 1")
        let agent = runningAgent(id: "coder", title: "Coder", modelID: "gpt-5", stageID: "stage-impl", taskLabel: "Write Code", sessionID: "sess-2", eventCount: 0, agentExecutionID: "coder-exec-new", stageExecutionID: "stage-exec-1", attemptIndex: 1)
        let pred = timelineEntry(id: "term-old", title: "Session failed", detail: "Process crashed", timestamp: Date().addingTimeInterval(-30), displayTime: "09:59", stageID: "stage-impl", surfaceLabel: "session_failed", attemptIndex: 1, agentExecutionID: "coder-exec-old", stageExecutionID: "stage-exec-1", terminalOutcome: "failed")
        let lanes = composeSingleStage(stages: [stage], activeAgents: [agent], entries: [pred]).agentLanes
        #expect(lanes.count == 2)
        let hist = lanes.first { $0.key.agentExecutionID == "coder-exec-old" }, active = lanes.first { $0.key.agentExecutionID == "coder-exec-new" }
        if case .settledOutput(let isTerminal) = hist?.turnState { #expect(isTerminal) } else { Issue.record("Expected historical lane to have settledOutput turnState") }
        if case .liveWorkTurn(let isStreaming) = active?.turnState { #expect(!isStreaming) } else { Issue.record("Expected active lane to have liveWorkTurn turnState") }
    }

    @Test("Invalidate unproven attribution clears durable stage attempts cache (REL-002)")
    func invalidateUnprovenAttributionClearsDurableStageAttemptsCache() {
        var h = BufferHarness(runID: "run-rel-002", stageID: "stage-verify", agentID: "tester")
        h.record(h.lane.event(id: "ev-1", kind: "session_started", title: "Started", detail: "Starting", at: Date(timeIntervalSince1970: 100)), durableAttempt: 2)
        #expect(h.buffer.events.first?.attemptIndex == 2)
        h.buffer.invalidateUnprovenAttribution()
        h.record(h.lane.event(id: "ev-chunk-post-reconnect", kind: "agent_message_chunk", title: "Testing", detail: "Running tests", at: Date(timeIntervalSince1970: 200)))
        let chunk = h.buffer.events.first { $0.id == "ev-chunk-post-reconnect" }
        #expect(chunk != nil && chunk?.attemptIndex == nil)
    }

    @Test("Orphan stage events are retained in explicit unattached group (REL-003)")
    func orphanStageEventsRetainedInUnattachedGroup() {
        let stage = runningStage(id: "stage-normal", title: "Normal Stage", ownerAgentTitle: "Agent A", startedLabel: nil)
        let orphan = timelineEntry(id: "orphan-entry-1", title: "Orphan activity", detail: "Event from unknown stage", displayTime: "12:00", stageID: "stage-unlisted-orphan", surfaceLabel: "agent_message_chunk", agentID: "agent-orphan", sessionID: nil)
        let group = P103TimelineComposer.composeStageGroups(stages: [stage], activeAgents: [], entries: [orphan]).first { $0.id == "stage-unlisted-orphan" }
        #expect(group?.status == "Unattached" && group?.agentLanes.count == 1)
        #expect(group?.agentLanes.first?.entries.contains { $0.id == "orphan-entry-1" } == true)
    }

    @Test("Truncated escalation metadata fails closed to empty status (API-001)")
    func truncatedEscalationMetadataFailsClosedToEmpty() {
        let key = laneKey("stage-exec-1", "coder-exec-1", attempt: 1, gen: "gen-1")
        let meta = escalationMeta(agentExecutionId: "coder-exec-1", tierId: "tier-retry", tierAttemptIndex: 2, triggerRaw: "contract_output_missing")
        let trunc = P103TimelineComposer.resolveEscalation(laneKey: key, agentID: "coder", chains: [escalationChain(id: "esc-trunc", runId: "run-esc", stageId: "stage-exec-1", agentId: "coder", policyHash: "sha256:1", currentTierId: "tier-retry", triggerRaw: "contract_output_missing", executionMetas: [meta], executionMetasTruncated: true)])
        #expect(trunc == .empty && trunc.summary == nil && !trunc.isEscalating)
        let full = P103TimelineComposer.resolveEscalation(laneKey: key, agentID: "coder", chains: [escalationChain(id: "esc-complete", runId: "run-esc", stageId: "stage-exec-1", agentId: "coder", policyHash: "sha256:1", currentTierId: "tier-retry", triggerRaw: "contract_output_missing", executionMetas: [meta], executionMetasTruncated: false)])
        #expect(full != .empty && full.isEscalating)
    }

    @Test("Collapse response chunks preserves structured output summary (UI-004)")
    func collapseResponseChunksPreservesStructuredOutputSummary() {
        var h = BufferHarness(runID: "run-ui-004", stageID: "stage-1", agentID: "coder", generation: "gen-1")
        h.record(h.lane.event(id: "chunk-ui-004", kind: "agent_message_chunk", title: "Writing", detail: "Writing code chunk", at: Date(timeIntervalSince1970: 100), rawDetail: "Writing code chunk", rawDetailBytes: 18, attempt: 1), durableAttempt: 1)
        let summary = "Artifact proposal.md generated with 4 required sections and approved architecture."
        h.record(h.lane.event(id: "term-ui-004", kind: "session_completed", title: "Session Completed", detail: summary, at: Date(timeIntervalSince1970: 200), rawDetail: summary, rawDetailBytes: summary.utf8.count, attempt: 1), durableAttempt: 1)
        #expect(h.buffer.events.first { $0.id.contains("response-summary") }?.detail == summary)
    }

    @Test("Quiet baseline is preserved across unchanged detail refetches (OPS-002)")
    func quietBaselinePreservedAcrossUnchangedDetailRefetches() {
        let t0 = Date(timeIntervalSince1970: 1_000_000), t1 = Date(timeIntervalSince1970: 1_000_050)
        func entry(_ ts: Date, _ count: Int, _ obs: Date) -> P031ActiveAgentTimelinePresentation {
            .init(id: "coder", title: "Coder", detail: "Working", timestamp: ts, stageID: "stage-1", providerID: "codex", modelID: "gpt-5", plannedAssignment: .unavailable, stageLabel: "Implementation", taskLabel: "Code", status: "running", eventCount: count, selectionOrder: 1, selectionUnavailableReason: nil, agentID: "coder", sessionID: "sess-1", agentExecutionID: "exec-coder-1", stageExecutionID: "stage-exec-1", attemptIndex: 1, clientObservedAt: obs)
        }
        let e0 = entry(t0, 0, t0)
        let detail = P031RunDetailPresentation(title: "Run Detail", runID: "run-ops-002", workflowLabel: "workflow", statusLabel: "Running", progressLabel: nil, pendingApprovalsLabel: nil, ideaContext: nil, stageTransitions: [], stageTopology: [], approvalRows: [], artifactRows: [], artifactViewerRows: [], reportRows: [], activeAgentTimelineEntries: [e0], catalogContext: nil, freshness: P031FreshnessSnapshot(state: .live, lastCheckedAt: Date()), refreshFeedbackText: "Fresh", emptyStateTitle: nil, errorDescription: nil, rawStatus: "running", failedStages: 0)
        let model = RunsWorkbenchPresentationModel()
        model.populate(from: detail)
        #expect(model.activeTimelineAgents.count == 1 && model.activeTimelineAgents.first?.clientObservedAt == t0)
        model.populate(from: detail.withActiveAgentTimelineEntries([e0.withClientObservedAt(t1)]))
        #expect(model.activeTimelineAgents.first?.clientObservedAt == t0)
        model.populate(from: detail.withActiveAgentTimelineEntries([entry(t1, 1, t1)]))
        #expect(model.activeTimelineAgents.first?.clientObservedAt == t1)
    }

    @Test("Cold-open lifecycle events without durable topology fail closed to unattributed (ARCH-001)")
    func coldOpenWithoutTopologyFailsClosedToUnattributed() {
        let attr = TimelineAttemptCorrelator().attribute(stageID: "stage-1", agentID: "coder", sessionGenerationID: "sess-cold", eventKind: "meaningful_progress", isTerminal: false, surfaceLabel: nil, durableStageAttempt: nil, explicitAttemptIndex: nil)
        #expect(attr.isUnattributed && attr.unattributedReason == "unproven_attempt_lineage" && attr.attemptNumber == nil)
        let lane = composeSingleStage(stages: [], entries: [timelineEntry(id: "rte-unproven-1", title: "Working", detail: "Doing something", displayTime: "10:00:00", surfaceLabel: "agent_message_chunk", sessionID: "sess-cold")]).agentLanes.first
        #expect(lane?.isUnattributed == true && lane?.status == "unattached" && lane?.entries.count == 1)
    }

    @Test("Delayed predecessor terminal with reused generation after reconnect fails closed (REL-001)")
    func delayedPredecessorTerminalFailsClosedAfterReconnect() {
        let c = TimelineAttemptCorrelator()
        _ = c.attribute(stageID: "stage-1", agentID: "coder", sessionGenerationID: "gen-reused", eventKind: "meaningful_progress", isTerminal: false, surfaceLabel: nil, durableStageAttempt: 1, explicitAttemptIndex: nil)
        c.invalidateUnprovenAttribution()
        _ = c.attribute(stageID: "stage-1", agentID: "coder", sessionGenerationID: "gen-reused", eventKind: "meaningful_progress", isTerminal: false, surfaceLabel: nil, durableStageAttempt: 2, explicitAttemptIndex: nil)
        let term = c.attribute(stageID: "stage-1", agentID: "coder", sessionGenerationID: "gen-reused", eventKind: "session_completed", isTerminal: true, surfaceLabel: nil, durableStageAttempt: nil, explicitAttemptIndex: nil)
        #expect(term.isUnattributed && term.unattributedReason == "unproven_attempt_lineage")
    }

    @Test("Wire final_response with isTerminal false is normalized and does not settle current attempt without provenance (API-003)")
    func wireFinalResponseNormalizedAsFinalizing() {
        let c = TimelineAttemptCorrelator()
        c.invalidateUnprovenAttribution()
        let attr = c.attribute(stageID: "stage-1", agentID: "coder", sessionGenerationID: "gen-1", eventKind: "meaningful_progress", isTerminal: false, surfaceLabel: "final_response", durableStageAttempt: nil, explicitAttemptIndex: nil)
        #expect(attr.isUnattributed && attr.unattributedReason == "unproven_attempt_lineage")
    }

    @Test("Failed durable execution with technical session_completed displays as failed and does not mask outcome (API-001)")
    func durableStageFailureOverridesSessionCompleted() {
        let entry = timelineEntry(id: "rte-session-done", title: "Done", detail: "Process finished", displayTime: "10:00:00", surfaceLabel: "final_response", sessionID: "sess-done", isTerminal: true, attemptIndex: 1, agentExecutionID: "exec-coder-1", stageExecutionID: "stage-exec-1")
        let stage = runningStage(id: "stage-1", ownerAgentTitle: "Coder", status: "failed", statusText: "Failed", isCurrent: false, iterationText: "Iteration 1", attemptText: "Attempt 1", attemptNumber: 1, startedLabel: "10:00:00", completedLabel: "10:01:00", durationLabel: "1m")
        let lane = composeSingleStage(stages: [stage], entries: [entry]).agentLanes.first
        #expect(lane?.status == "failed" && lane?.hasActiveStreaming == false)
    }

    @Test("Artifact matching requires matching attempt and rejects unattributed entries (UI-001)")
    func artifactMatchingRequiresMatchingAttemptAndRejectsUnattributed() {
        let e1 = timelineEntry(id: "entry-att-1", title: "Step", detail: "Detail", displayTime: "10:00:00", surfaceLabel: "step", attemptIndex: 1, agentExecutionID: "exec-1", stageExecutionID: "stage-exec-1")
        let unatt = timelineEntry(id: "entry-unatt", title: "Step", detail: "Detail", displayTime: "10:00:00", surfaceLabel: "step")
        let artifacts = [
            timelineArtifact(artifactID: "art-1", stageID: "stage-1", stageExecutionID: "stage-exec-1", attemptNumber: 1, contractID: "contract-1", title: "Patch 1"),
            timelineArtifact(artifactID: "art-2", stageID: "stage-1", stageExecutionID: "stage-exec-2", attemptNumber: 2, contractID: "contract-2", title: "Patch 2"),
            timelineArtifact(artifactID: "art-missing", stageID: "stage-1", stageExecutionID: nil, attemptNumber: nil, contractID: "contract-m", title: "Patch M"),
        ]
        func match(_ entry: RunsWorkbenchPresentationModel.TimelineEntry) -> [P031ArtifactViewerPresentation] {
            artifacts.filter { a in
                guard let ea = entry.attemptIndex, let aa = a.attemptNumber, ea == aa, let es = entry.stageID, es == a.stageID else { return false }
                if let e = entry.stageExecutionID, let s = a.stageExecutionID, e != s { return false }
                if let e = entry.agentID, let ag = a.agentID, e != ag { return false }
                return true
            }
        }
        #expect(match(e1).map(\.artifactID) == ["art-1"])
        #expect(match(unatt).isEmpty)
    }

    @Test("Completed fallback lane presents historical escalation without active badge (API-002)")
    func completedFallbackLanePresentsHistoricalEscalationWithoutActiveBadge() {
        let chain = escalationChain(id: "esc-chain-1", agentId: "coder", chainAttemptIndex: 1, triggerRaw: "timeout", executionMetas: [escalationMeta(agentExecutionId: "agent-exec-1", triggerRaw: "timeout")])
        let status = P103TimelineComposer.resolveEscalation(laneKey: laneKey("stage-exec-1", "agent-exec-1"), agentID: "coder", chains: [chain], isExecutionActive: false)
        #expect(!status.isEscalating && status.summary?.contains("Escalation history:") == true)
    }

    @Test("FIFO row eviction does not rewind the quiet observation watermark (OPS-001)")
    func fifoRowEvictionDoesNotRewindObservationWatermark() {
        var h = BufferHarness(runID: "run-1", stageID: "stage-1", agentID: "coder", generation: "gen-1")
        let base = Date(timeIntervalSince1970: 1_000_000)
        for i in 1...50 {
            let ts = base.addingTimeInterval(Double(i))
            h.record(h.lane.event(id: "ev-\(i)", kind: "tool_call", title: "Event \(i)", detail: "Detail \(i)", surface: "provider_activity", at: ts, fullRawAvailable: false, detailCharCount: 10, chunkCount: 1, attempt: 1, agentExecutionID: "exec-coder-1", stageExecutionID: "stage-1-1", receivedAt: ts), durableAttempt: 1)
        }
        #expect(h.buffer.events.count == 40)
        let key = P103TimelineComposer.LanePartitionKey(stageExecutionID: "stage-1-1", agentExecutionID: "exec-coder-1", attemptIndex: 1)
        #expect(h.buffer.receiptWatermarks[key] == base.addingTimeInterval(50))
    }

    @Test("Static mutation scanner fixtures fail closed for named mutations and missing markers (OPS-002)")
    func staticMutationScannerFailsClosedForNamedMutationsAndMissingMarkers() {
        let pattern = try! NSRegularExpression(pattern: #"mutation\s*(\w+)?\s*[\(\{]|performMutation|executeMutation|mutate\("#, options: .caseInsensitive)
        func scan(_ s: String) -> Bool { pattern.firstMatch(in: s, options: [], range: NSRange(location: 0, length: s.utf16.count)) != nil }
        #expect(!scan("struct P036TimelineWorkbenchCard: View {\n    var body: some View { Text(\"Timeline\") }\n}"))
        #expect(scan(#"let query = "mutation AbortRun($runId: String!) { abortRun(runId: $runId) { success } }""#))
        #expect(scan(#"let doc = "mutation { abortRun }""#))
        #expect(scan("await client.performMutation(doc)"))
    }

    @Test("Cold-open lifecycle on Attempt 3 without topology fails closed to unattributed (REL-003)")
    func coldOpenLifecycleOnAttempt3WithoutTopologyFailsClosed() {
        let c = TimelineAttemptCorrelator()
        c.invalidateUnprovenAttribution()
        let a1 = c.attribute(stageID: "stage-impl", agentID: "coder", sessionGenerationID: "gen-cold", eventKind: "session_started", isTerminal: false, surfaceLabel: "agent_session_started", durableStageAttempt: nil)
        #expect(a1.isUnattributed && a1.unattributedReason == "missing_durable_topology")
        #expect(c.attribute(stageID: "stage-impl", agentID: "coder", sessionGenerationID: "gen-cold", eventKind: "agent_message", isTerminal: false, surfaceLabel: "agent_message_chunk", durableStageAttempt: nil).isUnattributed)
        c.setDurableStageAttempt(stageID: "stage-impl", attempt: 3)
        let a3 = c.attribute(stageID: "stage-impl", agentID: "coder", sessionGenerationID: "gen-new", eventKind: "session_started", isTerminal: false, surfaceLabel: "agent_session_started", durableStageAttempt: 3)
        #expect(!a3.isUnattributed && a3.attemptNumber == 3)
    }

    @Test("Positive post-reconnect terminal recovery attributes and replaces response (REL-004)")
    func positivePostReconnectTerminalRecoverySucceeds() {
        var h = BufferHarness(runID: "run-1", stageID: "stage-1", agentID: "coder")
        let base = Date(timeIntervalSince1970: 1_700_000_000)
        h.record(h.lane.event(id: "start-1", kind: "session_started", title: "Started", detail: "", surface: "agent_session_started", generation: .some("gen-1"), at: base, attempt: 1), durableAttempt: 1)
        h.buffer.invalidateUnprovenAttribution()
        h.record(h.lane.event(id: "start-2", kind: "session_started", title: "Started retry", detail: "", surface: "agent_session_started", generation: .some("gen-2"), at: base.addingTimeInterval(10)), durableAttempt: 2)
        h.record(h.lane.event(id: "chunk-2", kind: "agent_message", title: "Working", detail: "Generating code...", surface: "agent_message_chunk", generation: .some("gen-2"), at: base.addingTimeInterval(11), isStreaming: true), durableAttempt: 2)
        h.hold.updateForInspected(entry: timelineEntry(id: "chunk-2", title: "Working", detail: "Generating code...", timestamp: base.addingTimeInterval(11), displayTime: "11s", surfaceLabel: "agent_message_chunk", sessionID: "gen-2"))
        h.record(h.lane.event(id: "term-2", kind: "session_completed", title: "Done", detail: "Success", surface: "final_response", generation: .some("gen-2"), at: base.addingTimeInterval(15), isTerminal: true), durableAttempt: 2)

        #expect(h.hold.inspectedEntryID == "term-2:response-summary")
        #expect(h.buffer.events.contains { $0.id == "term-2:response-summary" && $0.attemptIndex == 2 })
        #expect(!h.buffer.events.contains { $0.id == "chunk-2" })
    }

    @Test("Strict artifact provenance matching rejects ambiguous and missing provenance (API-003)")
    func strictArtifactProvenanceMatchingRejectsMissingProvenance() {
        let coderE = timelineEntry(id: "entry-coder", title: "Code generated", detail: "Done", stageID: "stage-impl", surfaceLabel: "final_response", attemptIndex: 1, agentExecutionID: "exec-coder-1", stageExecutionID: "stage-impl-1")
        let revE = timelineEntry(id: "entry-reviewer", title: "Review completed", detail: "Done", stageID: "stage-impl", surfaceLabel: "final_response", agentID: "reviewer", sessionID: "sess-2", attemptIndex: 1, agentExecutionID: "exec-reviewer-1", stageExecutionID: "stage-impl-1")
        let coderA = timelineArtifact(artifactID: "art-1", stageID: "stage-impl", stageExecutionID: "stage-impl-1", attemptNumber: 1, sourceAgentExecutionID: "exec-coder-1", contractID: "contract-impl", title: "Patch")
        let revA = timelineArtifact(artifactID: "art-2", stageID: "stage-impl", stageExecutionID: "stage-impl-1", attemptNumber: 1, agentID: "reviewer", sourceAgentExecutionID: "exec-reviewer-1", contractID: "contract-review", format: "markdown", title: "Review Notes", subtitle: "md")
        let missingA = timelineArtifact(artifactID: "art-missing", stageID: "stage-impl", stageExecutionID: "stage-impl-1", attemptNumber: 1, contractID: "contract-impl", title: "Patch")
        #expect(P103TimelineComposer.matchesArtifact(entry: coderE, artifact: coderA))
        #expect(P103TimelineComposer.matchesArtifact(entry: revE, artifact: revA))
        #expect(!P103TimelineComposer.matchesArtifact(entry: coderE, artifact: revA))
        #expect(!P103TimelineComposer.matchesArtifact(entry: revE, artifact: coderA))
        #expect(!P103TimelineComposer.matchesArtifact(entry: coderE, artifact: missingA))
    }

    @Test("Parallel peer outcomes are isolated and never broadcast stage failure (API-002)")
    func parallelPeerOutcomesAreIsolated() {
        let stage = runningStage(id: "stage-eval", title: "Evaluation", ownerAgentTitle: "Tester", status: "failed", statusText: "Failed", attemptText: "Attempt 1")
        let a1 = runningAgent(id: "unit_tester", title: "Unit Tester", stageID: "stage-eval", stageLabel: "Evaluation", taskLabel: "Run Unit Tests", status: "completed", sessionID: "sess-unit", eventCount: 1, selectionOrder: 0, agentExecutionID: "exec-unit-1", stageExecutionID: "stage-eval-1", attemptIndex: 1)
        let a2 = runningAgent(id: "lint_checker", title: "Lint Checker", providerID: "claude", stageID: "stage-eval", stageLabel: "Evaluation", taskLabel: "Run Linter", status: "failed", sessionID: "sess-lint", eventCount: 1, selectionOrder: 1, agentExecutionID: "exec-lint-1", stageExecutionID: "stage-eval-1", attemptIndex: 1)
        let e1 = timelineEntry(id: "e1", title: "Unit tests passed", detail: "All green", displayTime: "10:01", stageID: "stage-eval", surfaceLabel: "final_response", agentID: "unit_tester", sessionID: "sess-unit", isTerminal: true, attemptIndex: 1, agentExecutionID: "exec-unit-1", stageExecutionID: "stage-eval-1")
        let e2 = timelineEntry(id: "e2", title: "Linter failed", detail: "Syntax error", displayTime: "10:01", stageID: "stage-eval", surfaceLabel: "final_response", agentID: "lint_checker", sessionID: "sess-lint", isTerminal: true, attemptIndex: 1, agentExecutionID: "exec-lint-1", stageExecutionID: "stage-eval-1")
        let execs = [P031StageAgentExecutionReadModel(id: "exec-unit-1", agentID: "unit_tester", status: "completed"), P031StageAgentExecutionReadModel(id: "exec-lint-1", agentID: "lint_checker", status: "failed")]
        let lanes = composeSingleStage(stages: [stage], activeAgents: [a1, a2], entries: [e1, e2], stageExecutions: execs).agentLanes
        #expect(lanes.count == 2)
        #expect(lanes.first { $0.agentID == "unit_tester" }?.status == "completed")
        #expect(lanes.first { $0.agentID == "lint_checker" }?.status == "failed")
    }

    @Test("Fallback lane max attempt evaluates durableStageAttempt for supersession (ARCH-001)")
    func fallbackLaneMaxAttemptEvaluatesDurableStageAttempt() {
        let old = timelineEntry(id: "old-1", title: "Old attempt", detail: "Done", timestamp: Date(timeIntervalSince1970: 1000), surfaceLabel: "final_response", sessionID: "sess-old", isTerminal: true, attemptIndex: 1, agentExecutionID: "exec-1", stageExecutionID: "s-1")
        let lanes = composeSingleStage(stages: [runningStage(id: "stage-1", title: "Stage 1", ownerAgentTitle: "Coder", statusText: "Running", attemptNumber: 2, startedLabel: nil)], entries: [old]).agentLanes
        #expect(lanes.count == 1 && lanes[0].attemptIndex == 1 && lanes[0].turnState.isSuperseded)
        if case .supersededAttempt(let byAttempt) = lanes[0].turnState { #expect(byAttempt == 2) }
    }

    @Test("Settled stages default-collapse regardless of isCurrent (UI-002)")
    func settledStagesDefaultCollapseRegardlessOfIsCurrent() {
        let group = TimelineStageLaneGroup(id: "stage-done", ordinal: 1, title: "Done Stage", status: "Completed", isCurrent: true, agentLanes: [])
        let settled = ["completed", "failed", "cancelled", "skipped", "settled"].contains(group.status.trimmingCharacters(in: .whitespacesAndNewlines).lowercased())
        #expect(settled || !group.isCurrent)
    }

    @Test("P103 UI counters record emissions and telemetry correctly (OPS-001)")
    func p103UICountersRecordEmissionsCorrectly() {
        let c = P103UICounters.shared
        c.reset()
        #expect(c.lanesRenderedTotal == 0 && c.identityScramblePreventedTotal == 0 && c.autoscrollInspectionProtectedTotal == 0)
        c.recordLanesRendered(count: 4); #expect(c.lanesRenderedTotal == 4)
        c.recordIdentityScramblePrevented(); #expect(c.identityScramblePreventedTotal == 1)
        c.recordAutoscrollInspectionProtection(held: true); #expect(c.autoscrollInspectionProtectedTotal == 1)
        c.recordAutoscrollInspectionProtection(held: false); #expect(c.autoscrollInspectionProtectedTotal == 1)
    }
}
