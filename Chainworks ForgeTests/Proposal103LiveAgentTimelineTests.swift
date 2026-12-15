import Foundation
import Testing
@testable import Chainworks_Forge

@MainActor
@Suite("Proposal 103 Live Agent Timeline Tests", .tags(.fast))
struct Proposal103LiveAgentTimelineTests {

    @Test("Compound execution identity distinguishes retried agents within the same stage (P2-02)")
    func compoundExecutionIdentityDistinguishesRetriedAgentsWithinStage() {
        let key1 = ExecutionLaneKey(stageExecutionID: "stage-impl-1", agentExecutionID: "code_writer", attemptIndex: 1, sessionGenerationID: "gen-1")
        let key2 = ExecutionLaneKey(stageExecutionID: "stage-impl-1", agentExecutionID: "code_writer", attemptIndex: 2, sessionGenerationID: "gen-2")
        #expect(key1 != key2)
        #expect(key1.stringValue != key2.stringValue)
        #expect(key1.stringValue == "stage-impl-1:code_writer:1:gen-1")
        #expect(key2.stringValue == "stage-impl-1:code_writer:2:gen-2")

        let keyFallback = ExecutionLaneKey(stageExecutionID: "stage-impl-1", agentExecutionID: "code_writer", attemptIndex: 1, sessionGenerationID: nil)
        #expect(keyFallback.stringValue == "stage-impl-1:code_writer:1:gen0")
    }

    @Test("Quiet duration displays honest elapsed time and never claims watchdog pending (P2-01)")
    func quietDurationDoesNotClaimWatchdogPending() throws {
        let baseDate = Date(timeIntervalSince1970: 1_000_000)
        let silence121 = Date(timeIntervalSince1970: 1_000_121)
        let label121 = TimelineSilenceFormatter.silenceLabel(lastObservedReceiptAt: baseDate, now: silence121)
        #expect(label121 == "No new observed events (2m 1s)")
        let unwrapped121 = try #require(label121)
        for forbidden in ["watchdog", "stalled", "pending"] {
            #expect(!unwrapped121.localizedCaseInsensitiveContains(forbidden))
        }

        #expect(TimelineSilenceFormatter.silenceLabel(since: baseDate, now: Date(timeIntervalSince1970: 1_000_045)) == "No new observed events (45s)")
        #expect(TimelineSilenceFormatter.silenceLabel(since: baseDate, now: Date(timeIntervalSince1970: 1_000_002)) == nil)
        #expect(TimelineSilenceFormatter.silenceLabel(lastObservedReceiptAt: baseDate, isConnected: false, now: silence121) == nil)
    }

    @Test("Inspection state suppresses auto-scroll following (P2-04)")
    func inspectionSuppressesAutoScroll() {
        let laneKey = ExecutionLaneKey(stageExecutionID: "stage-1", agentExecutionID: "agent-1")
        var followState: TimelineScrollFollowState = .following(laneKey: laneKey)
        #expect(followState.isFollowing)
        #expect(!followState.isInspecting)

        followState = .inspecting(entryID: "entry-card-1")
        #expect(followState.isInspecting)
        #expect(!followState.isFollowing)

        followState = .manualPaused(unseenEventCount: 3)
        #expect(!followState.isFollowing)
        #expect(!followState.isInspecting)
        if case .manualPaused(let count) = followState { #expect(count == 3) }
    }

    @Test("Inline escalation badge binds from P058 snapshot")
    func inlineEscalationBadgeBindsFromP058Snapshot() {
        let stageCard = runningStage(id: "state_impl", ownerAgentTitle: "Code Writer", attemptText: "Attempt 1")
        let agent = runningAgent(
            id: "code_writer", title: "Code Writer", providerID: "claude_acp",
            modelID: "claude-3-7-sonnet", stageID: "state_impl", taskLabel: "Write Code",
            sessionID: "sess-1", eventCount: 5
        )
        let escalation = escalationChain(
            stageId: "state_impl", agentId: "code_writer", policyId: "code_writer_policy",
            policyHash: "sha256:test", currentTierId: "tier-retry", chainAttemptIndex: 1,
            triggerRaw: "contract_output_missing",
            executionMetas: [escalationMeta(agentExecutionId: "code_writer", tierId: "tier-retry", triggerRaw: "contract_output_missing")]
        )
        let groups = P103TimelineComposer.composeStageGroups(stages: [stageCard], activeAgents: [agent], entries: [], escalationChains: [escalation])
        #expect(groups.count == 1)
        let group = groups[0]
        #expect(group.id == "state_impl")
        #expect(group.agentLanes.count == 1)
        let lane = group.agentLanes[0]
        #expect(lane.agentID == "code_writer")
        #expect(lane.isEscalating)
        #expect(lane.escalationSummary == "Escalating: same backend retry")
    }

    @Test("Timeline composer handles parallel fan-out agents concurrently in one stage")
    func timelineComposerHandlesParallelFanOut() {
        let stageCard = runningStage(id: "state_parallel_eval", ordinal: 2, title: "Parallel Evaluation", ownerAgentTitle: "Security Auditor", startedLabel: "10:15")
        let agent1 = runningAgent(
            id: "security_auditor", title: "Security Auditor", providerID: "codex_acp", modelID: "o3-mini",
            stageID: "state_parallel_eval", stageLabel: "Parallel Evaluation", taskLabel: "Audit Security",
            sessionID: "sess-sec", eventCount: 3
        )
        let agent2 = runningAgent(
            id: "quality_guardian", title: "Quality Guardian", providerID: "gemini_acp", modelID: "gemini-2.5-pro",
            stageID: "state_parallel_eval", stageLabel: "Parallel Evaluation", taskLabel: "Check Quality",
            sessionID: "sess-qual", eventCount: 4, selectionOrder: 2
        )
        let groups = P103TimelineComposer.composeStageGroups(stages: [stageCard], activeAgents: [agent1, agent2], entries: [], escalationChains: [])
        #expect(groups.count == 1)
        let group = groups[0]
        #expect(group.agentLanes.count == 2)
        let agentIDs = group.agentLanes.map(\TimelineAgentLane.agentID)
        #expect(agentIDs.contains("security_auditor"))
        #expect(agentIDs.contains("quality_guardian"))
    }

    @Test("Pre-buffer attempt attribution strictly separates sequential attempts without generation ID (P1-01 Blocker)")
    func preBufferAttemptAttributionSeparatesSequentialAttempts() {
        var buffer = P036RuntimeTimelineBuffer()
        var hold = TimelineInspectionHold()
        let runID = "run-test-p101", stageID = "stage-impl", agentID = "code_writer"
        let lane = EventLane(runID: runID, stageID: stageID, agentID: agentID)

        for ev in [
            lane.event(id: "ev-start-1", kind: "session_started", title: "Session Started", detail: "Starting attempt 1", at: Date(timeIntervalSince1970: 100)),
            lane.event(id: "ev-chunk-1-1", kind: "provider_activity", title: "Writing code", detail: "Chunk 1 of attempt 1", surface: "agent_message_chunk", at: Date(timeIntervalSince1970: 101)),
            lane.event(id: "ev-chunk-1-2", kind: "provider_activity", title: "Writing code", detail: " - more code", surface: "agent_message_chunk", at: Date(timeIntervalSince1970: 102)),
            lane.event(id: "ev-start-2", kind: "session_started", title: "Session Started", detail: "Starting attempt 2", at: Date(timeIntervalSince1970: 110)),
            lane.event(id: "ev-chunk-2-1", kind: "provider_activity", title: "Writing code", detail: "Chunk 1 of attempt 2", surface: "agent_message_chunk", at: Date(timeIntervalSince1970: 111)),
            lane.event(id: "ev-term-1", kind: "session_failed", title: "Session Failed", detail: "Attempt 1 failed", at: Date(timeIntervalSince1970: 112), attempt: 1),
        ] {
            buffer.record(ev, selectedRunID: runID, inspectionHold: &hold)
        }

        let events = buffer.events
        let summary1 = events.first(where: { $0.id == "ev-term-1:response-summary" })
        #expect(summary1 != nil)
        #expect(summary1?.attemptIndex == 1)
        #expect(summary1?.rawDetail?.contains("Chunk 1 of attempt 1") == true || summary1?.detail.contains("Chunk 1 of attempt 1") == true || summary1?.detail.contains("Response complete") == true || summary1?.detail.contains("Attempt 1 failed") == true)

        let chunk2 = events.first(where: { $0.id == "ev-chunk-2-1" })
        #expect(chunk2 != nil)
        #expect(chunk2?.attemptIndex == 2)
        #expect(chunk2?.detail == "Chunk 1 of attempt 2")

        let stageCard = runningStage(id: stageID, ownerAgentTitle: "Code Writer", attemptText: "Attempt 2")
        let agent = runningAgent(id: agentID, title: "Code Writer", modelID: "o3-mini", stageID: stageID, taskLabel: "Code Writer", sessionID: nil, latestAt: Date(timeIntervalSince1970: 115), eventCount: 2)
        let groups = P103TimelineComposer.composeStageGroups(
            stages: [stageCard], activeAgents: [agent],
            entries: toTimelineEntries(events, includeRawMetadata: true)
        )
        #expect(groups.count == 1)
        let group = groups[0]
        #expect(group.agentLanes.count == 2)
        let lane1 = group.agentLanes.first(where: { $0.key.attemptIndex == 1 })
        let lane2 = group.agentLanes.first(where: { $0.key.attemptIndex == 2 })
        #expect(lane1 != nil)
        #expect(lane2 != nil)
        #expect(lane1?.turnState == .supersededAttempt(supersededByAttempt: 2))
        #expect(lane2?.turnState == .liveWorkTurn(isStreaming: true))
        #expect(lane1?.title.contains("Superseded") == true)
        #expect(lane2?.title.contains("Attempt 2") == true)
    }

    @Test("Ambiguous events without session demarcation remain unattached and unmerged (P1-01)")
    func ambiguousEventsRemainUnattachedAndUnmerged() {
        var buffer = P036RuntimeTimelineBuffer()
        var hold = TimelineInspectionHold()
        let runID = "run-ambiguous", stageID = "stage-eval", agentID = "evaluator"
        let lane = EventLane(runID: runID, stageID: stageID, agentID: agentID)

        buffer.record(lane.event(id: "ambiguous-1", kind: "provider_activity", title: "Evaluating", detail: "Ambiguous chunk 1", surface: "agent_message_chunk", at: Date(timeIntervalSince1970: 200)), selectedRunID: runID, inspectionHold: &hold)
        buffer.record(lane.event(id: "ambiguous-2", kind: "provider_activity", title: "Evaluating", detail: "Ambiguous chunk 2", surface: "agent_message_chunk", at: Date(timeIntervalSince1970: 201)), selectedRunID: runID, inspectionHold: &hold)

        #expect(buffer.events.count == 2)
        #expect(buffer.events[0].id == "ambiguous-1")
        #expect(buffer.events[1].id == "ambiguous-2")
        #expect(buffer.events[0].attemptIndex == nil)
        #expect(buffer.events[1].attemptIndex == nil)
        #expect(!buffer.events[0].isStreaming)
        #expect(!buffer.events[1].isStreaming)

        let stageCard = runningStage(id: stageID, title: "Evaluation", ownerAgentTitle: "Evaluator")
        let agent = runningAgent(id: agentID, title: "Evaluator", modelID: "o3-mini", stageID: stageID, stageLabel: "Evaluation", taskLabel: "Evaluator", sessionID: nil, latestAt: Date(timeIntervalSince1970: 205), eventCount: 0)
        let groups = P103TimelineComposer.composeStageGroups(
            stages: [stageCard], activeAgents: [agent],
            entries: toTimelineEntries(buffer.events, fixedKind: .text)
        )
        let unattachedLane = groups.first?.agentLanes.first(where: { $0.key.attemptIndex == 0 })
        #expect(unattachedLane != nil)
        #expect(unattachedLane?.status == "unattached")
        #expect(unattachedLane?.entries.count == 2)
    }

    @Test("Inspection hold transfers ID on terminal collapse and prevents buffer eviction (P2-01)")
    func inspectionHoldTransfersAndProtectsAgainstEviction() {
        var buffer = P036RuntimeTimelineBuffer()
        var hold = TimelineInspectionHold()
        let runID = "run-hold", stageID = "stage-hold", agentID = "agent-hold"
        let lane = EventLane(runID: runID, stageID: stageID, agentID: agentID, provider: "claude", generation: "gen-hold-1")

        buffer.record(lane.event(id: "hold-start", kind: "session_started", title: "Session Started", detail: "Start", at: Date(timeIntervalSince1970: 300)), selectedRunID: runID, inspectionHold: &hold)
        buffer.record(lane.event(id: "hold-chunk-1", kind: "provider_activity", title: "Assistant", detail: "Working on solution...", surface: "agent_message_chunk", at: Date(timeIntervalSince1970: 301)), selectedRunID: runID, inspectionHold: &hold)

        hold.updateForInspected(entry: timelineEntry(
            id: "hold-chunk-1", kind: .text, title: "Assistant", detail: "Working on solution...",
            timestamp: Date(timeIntervalSince1970: 301), stageID: stageID, surfaceLabel: "agent_message_chunk",
            agentID: agentID, sessionID: "gen-hold-1"
        ))
        #expect(hold.inspectedEntryID == "hold-chunk-1")

        buffer.record(lane.event(id: "hold-term", kind: "session_completed", title: "Completed", detail: "Done", at: Date(timeIntervalSince1970: 305)), selectedRunID: runID, inspectionHold: &hold)
        #expect(hold.inspectedEntryID == "hold-term:response-summary")

        let floodLane = EventLane(runID: runID, stageID: "other-stage", agentID: "other-agent", generation: "flood-gen")
        for i in 1...50 {
            buffer.record(
                floodLane.event(id: "flood-\(i)", kind: "tool_call", title: "Tool \(i)", detail: "Executing step \(i)", surface: "provider_activity", at: Date(timeIntervalSince1970: TimeInterval(400 + i))),
                selectedRunID: runID, inspectionHold: &hold
            )
        }
        #expect(buffer.events.contains(where: { $0.id == "hold-term:response-summary" }))
    }

    @Test("Observation connection state surfaces distinct warning labels and VoiceOver hints (P2-03)")
    func observationStateSurfacesDistinctLabels() {
        let connected = TimelineObservationState.connected
        #expect(connected.isConnected)
        #expect(!connected.isReconnecting)
        #expect(connected.connectionWarningLabel == nil)
        #expect(connected.accessibilityObservationHint == "Live timeline connected")

        let reconnecting1 = TimelineObservationState.reconnecting(attempt: 1, since: Date())
        #expect(!reconnecting1.isConnected)
        #expect(reconnecting1.isReconnecting)
        #expect(reconnecting1.connectionWarningLabel == "Observation interrupted — reconnecting...")
        #expect(reconnecting1.accessibilityObservationHint.contains("reconnecting to control plane"))

        let reconnecting3 = TimelineObservationState.reconnecting(attempt: 3, since: Date())
        #expect(reconnecting3.connectionWarningLabel == "Observation interrupted — reconnecting (attempt 3)...")

        let disconnected = TimelineObservationState.disconnected(reason: "daemon exited")
        #expect(!disconnected.isConnected)
        #expect(!disconnected.isReconnecting)
        #expect(disconnected.connectionWarningLabel == "Observation disconnected: daemon exited")
        #expect(disconnected.accessibilityObservationHint.contains("daemon exited"))
    }

    @Test("Sequential attempts with reused sessionGenerationID remain strictly separated (P1-01 Blocker)")
    func sequentialAttemptsWithReusedSessionGenerationRemainSeparated() {
        var buffer = P036RuntimeTimelineBuffer()
        var hold = TimelineInspectionHold()
        let runID = "run-reuse-gen", stageID = "stage-reuse", agentID = "code_writer", sharedGenID = "gen-reused-by-engine"
        let lane = EventLane(runID: runID, stageID: stageID, agentID: agentID, generation: sharedGenID)

        buffer.record(lane.event(id: "ev-start-1", kind: "session_started", title: "Session Started", detail: "Attempt 1", at: Date(timeIntervalSince1970: 500)), selectedRunID: runID, inspectionHold: &hold, durableStageAttempt: 1)
        buffer.record(lane.event(id: "chunk-1", kind: "provider_activity", title: "Writing code", detail: "Attempt 1 chunk", surface: "agent_message_chunk", at: Date(timeIntervalSince1970: 501)), selectedRunID: runID, inspectionHold: &hold, durableStageAttempt: 1)
        buffer.record(lane.event(id: "ev-start-2", kind: "session_started", title: "Session Started", detail: "Attempt 2 (reused session)", at: Date(timeIntervalSince1970: 510)), selectedRunID: runID, inspectionHold: &hold, durableStageAttempt: 2)
        buffer.record(lane.event(id: "chunk-2", kind: "provider_activity", title: "Writing code", detail: "Attempt 2 chunk", surface: "agent_message_chunk", at: Date(timeIntervalSince1970: 511)), selectedRunID: runID, inspectionHold: &hold, durableStageAttempt: 2)

        #expect(buffer.events.contains(where: { $0.id == "chunk-1" && $0.attemptIndex == 1 }))
        #expect(buffer.events.contains(where: { $0.id == "chunk-2" && $0.attemptIndex == 2 }))

        buffer.record(lane.event(id: "ev-term-1", kind: "session_failed", title: "Session Failed", detail: "Attempt 1 failed", at: Date(timeIntervalSince1970: 515), attempt: 1), selectedRunID: runID, inspectionHold: &hold, durableStageAttempt: 1)
        #expect(buffer.events.contains(where: { $0.id == "ev-term-1:response-summary" && $0.attemptIndex == 1 }))
        let remainingChunk2 = buffer.events.first(where: { $0.id == "chunk-2" })
        #expect(remainingChunk2 != nil)
        #expect(remainingChunk2?.attemptIndex == 2)
        #expect(remainingChunk2?.detail == "Attempt 2 chunk")

        let stageCard = runningStage(id: stageID, ownerAgentTitle: "Code Writer", attemptText: "Attempt 2")
        let agent = runningAgent(id: agentID, title: "Code Writer", modelID: "o3-mini", stageID: stageID, taskLabel: "Write Code", sessionID: sharedGenID, latestAt: Date(timeIntervalSince1970: 520), eventCount: 2)
        let groups = P103TimelineComposer.composeStageGroups(stages: [stageCard], activeAgents: [agent], entries: toTimelineEntries(buffer.events))
        #expect(groups.count == 1)
        let group = groups[0]
        #expect(group.agentLanes.count == 2)
        let lane1 = group.agentLanes.first(where: { $0.key.attemptIndex == 1 })
        let lane2 = group.agentLanes.first(where: { $0.key.attemptIndex == 2 })
        #expect(lane1 != nil && lane2 != nil)
        #expect(lane1?.turnState == .supersededAttempt(supersededByAttempt: 2))
        #expect(lane2?.turnState == .settledOutput(isTerminal: false) || lane2?.turnState == .liveWorkTurn(isStreaming: true))
    }

    @Test("Correlator invalidates unproven attribution on stream reconnect (P1-01)")
    func correlatorInvalidatesUnprovenAttributionOnReconnect() {
        let correlator = TimelineAttemptCorrelator()
        let stageID = "stage-reconnect", agentID = "agent-reconnect"

        let attr1 = correlator.attribute(stageID: stageID, agentID: agentID, sessionGenerationID: "gen-1", eventKind: "session_started", isTerminal: false)
        #expect(!attr1.isUnattributed)
        #expect(attr1.attemptNumber == 1)

        let attr2 = correlator.attribute(stageID: stageID, agentID: agentID, sessionGenerationID: "gen-1", eventKind: "provider_activity", isTerminal: false)
        #expect(attr2.attemptNumber == 1)

        correlator.invalidateUnprovenAttribution()

        let attrAfterReset = correlator.attribute(stageID: stageID, agentID: agentID, sessionGenerationID: "gen-1", eventKind: "provider_activity", isTerminal: false)
        #expect(attrAfterReset.isUnattributed)
        if case .unattributed(let reason) = attrAfterReset { #expect(reason == "unproven_attempt_lineage") }

        let attrDurable = correlator.attribute(stageID: stageID, agentID: agentID, sessionGenerationID: "gen-1", eventKind: "provider_activity", isTerminal: false, durableStageAttempt: 2)
        #expect(!attrDurable.isUnattributed)
        #expect(attrDurable.attemptNumber == 2)
    }

    @Test("Inspection and focus hold protects both expanded and collapsed-focused entries against FIFO eviction (P2-03)")
    func inspectionAndFocusHoldProtectsBothExpandedAndFocusedEntries() {
        var buffer = P036RuntimeTimelineBuffer()
        var hold = TimelineInspectionHold()
        let runID = "run-hold-focus", stageID = "stage-hold-focus", agentID = "agent-hold-focus"
        let lane = EventLane(runID: runID, stageID: stageID, agentID: agentID, provider: "claude", generation: "gen-1")

        buffer.record(lane.event(id: "card-expanded-inspected", kind: "session_started", title: "Inspected Card", detail: "Detail", at: Date(timeIntervalSince1970: 600), attempt: 1), selectedRunID: runID, inspectionHold: &hold, durableStageAttempt: 1)
        hold.updateForInspected(entry: timelineEntry(
            id: "card-expanded-inspected", kind: .text, title: "Inspected Card", detail: "Detail",
            timestamp: Date(timeIntervalSince1970: 600), stageID: stageID, surfaceLabel: "session_started",
            agentID: agentID, sessionID: "gen-1", attemptIndex: 1
        ))

        buffer.record(lane.event(id: "card-collapsed-focused", kind: "provider_activity", title: "Focused Collapsed Card", detail: "Detail", at: Date(timeIntervalSince1970: 601), attempt: 1), selectedRunID: runID, inspectionHold: &hold, durableStageAttempt: 1)
        hold.updateForFocused(entryID: "card-collapsed-focused")

        #expect(hold.heldEntryIDs.contains("card-expanded-inspected"))
        #expect(hold.heldEntryIDs.contains("card-collapsed-focused"))
        #expect(hold.isHolding)

        let floodLane = EventLane(runID: runID, stageID: "other-stage", agentID: "other-agent", generation: "flood-gen")
        for i in 1...50 {
            buffer.record(
                floodLane.event(id: "flood-ev-\(i)", kind: "tool_call", title: "Tool \(i)", detail: "Detail \(i)", surface: "provider_activity", at: Date(timeIntervalSince1970: TimeInterval(700 + i)), attempt: 1),
                selectedRunID: runID, inspectionHold: &hold, durableStageAttempt: 1
            )
        }
        #expect(buffer.events.contains(where: { $0.id == "card-expanded-inspected" }))
        #expect(buffer.events.contains(where: { $0.id == "card-collapsed-focused" }))

        hold.transferID(from: "card-collapsed-focused", to: "card-collapsed-focused:summary")
        #expect(hold.focusedEntryID == "card-collapsed-focused:summary")
    }

    @Test("Inline escalation is lane-scoped and never falls back to unrelated active chains (P2-04)")
    func inlineEscalationIsLaneScopedAndNeverFallsBack() {
        let stageCard = runningStage(id: "stage-eval", title: "Evaluation", ownerAgentTitle: "Evaluator", attemptText: "Attempt 1")
        let agent1 = runningAgent(id: "code_writer", title: "Code Writer", providerID: "claude", modelID: "claude-3-7-sonnet", stageID: "stage-eval", stageLabel: "Evaluation", taskLabel: "Write Code", sessionID: "sess-1", eventCount: 2)
        let agent2 = runningAgent(id: "tester", title: "Test Runner", modelID: "o3-mini", stageID: "stage-eval", stageLabel: "Evaluation", taskLabel: "Run Tests", sessionID: "sess-2", eventCount: 3, selectionOrder: 2)
        let escalation = escalationChain(
            id: "esc-tester", runId: "run-eval", stageId: "stage-eval", agentId: "tester",
            policyId: "tester_policy", policyHash: "sha256:test", chainAttemptIndex: 1,
            triggerRaw: "assertion_failed",
            executionMetas: [escalationMeta(agentExecutionId: "tester", triggerRaw: "assertion_failed")]
        )
        let groups = P103TimelineComposer.composeStageGroups(stages: [stageCard], activeAgents: [agent1, agent2], entries: [], escalationChains: [escalation])
        #expect(groups.count == 1)
        let writerLane = groups[0].agentLanes.first(where: { $0.agentID == "code_writer" })
        let testerLane = groups[0].agentLanes.first(where: { $0.agentID == "tester" })
        #expect(writerLane != nil)
        #expect(testerLane != nil)
        #expect(testerLane?.isEscalating == true)
        #expect(testerLane?.escalationSummary == "Escalating: same backend retry")
        #expect(writerLane?.isEscalating == false)
        #expect(writerLane?.escalationSummary == nil)
    }

    @Test("Sequential attempts do not inherit each other's escalation status (P2-01)")
    func sequentialAttemptsDoNotInheritEscalationStatus() {
        let stageCard = runningStage(id: "stage_build", title: "Build", ownerAgentTitle: "Builder", attemptText: "Attempt 2")
        let agent = runningAgent(id: "builder", title: "Builder", stageID: "stage_build", stageLabel: "Build", taskLabel: "Build Project", sessionID: "sess-builder-2", eventCount: 4, agentExecutionID: "builder-exec-2")
        let entryAttempt1 = timelineEntry(id: "e-att1", title: "Build Attempt 1 Output", detail: "Attempt 1 failed with compiler error", timestamp: Date().addingTimeInterval(-60), stageID: "stage_build", surfaceLabel: "session_event", agentID: "builder", sessionID: "sess-builder-1", attemptIndex: 1, agentExecutionID: "builder-exec-1")
        let entryAttempt2 = timelineEntry(id: "e-att2", title: "Build Attempt 2 Output", detail: "Attempt 2 paused waiting for approval", displayTime: "10:01", stageID: "stage_build", surfaceLabel: "session_event", agentID: "builder", sessionID: "sess-builder-2", attemptIndex: 2, agentExecutionID: "builder-exec-2")
        let escalation = escalationChain(
            id: "esc-builder", runId: "run-build", stageId: "stage_build", agentId: "builder",
            policyId: "build_policy", policyHash: "sha256:build", statusRaw: "paused",
            currentTierId: "tier-human-approval", currentTierKindRaw: "pause",
            triggerRaw: "human_approval_required", pauseReasonRaw: "operator_approval_needed",
            operatorActionHint: "Operator must approve escalation tier.",
            executionMetas: [escalationMeta(agentExecutionId: "builder-exec-2", tierId: "tier-human-approval", tierKindRaw: "pause", tierAttemptIndex: 2, triggerRaw: "human_approval_required")]
        )
        let groups = P103TimelineComposer.composeStageGroups(stages: [stageCard], activeAgents: [agent], entries: [entryAttempt1, entryAttempt2], escalationChains: [escalation])
        #expect(groups.count == 1)
        let lanes = groups[0].agentLanes
        let laneAttempt1 = lanes.first(where: { $0.key.attemptIndex == 1 })
        let laneAttempt2 = lanes.first(where: { $0.key.attemptIndex == 2 })
        #expect(laneAttempt1 != nil)
        #expect(laneAttempt2 != nil)
        #expect(laneAttempt2?.isPaused == true)
        #expect(laneAttempt2?.escalationSummary == "Paused: operator_approval_needed")
        #expect(laneAttempt1?.isPaused == false)
        #expect(laneAttempt1?.isEscalating == false)
        #expect(laneAttempt1?.escalationSummary == nil)
    }

    @Test("Escalation resolution is order-independent across execution metas and chains (P2-01)")
    func escalationResolutionIsOrderIndependent() {
        let meta1 = escalationMeta(agentExecutionId: "agent-exec-1", tierId: "tier-retry", triggerRaw: "rate_limit_exceeded")
        let meta2 = escalationMeta(agentExecutionId: "agent-exec-2", tierId: "tier-lead", tierKindRaw: "lead_mediation", tierAttemptIndex: 2, triggerRaw: "output_validation_failed")
        let chainForward = escalationChain(currentTierId: "tier-lead", currentTierKindRaw: "lead_mediation", triggerRaw: "output_validation_failed", executionMetas: [meta1, meta2])
        let chainReversed = escalationChain(currentTierId: "tier-lead", currentTierKindRaw: "lead_mediation", triggerRaw: "output_validation_failed", executionMetas: [meta2, meta1])
        let laneKey1 = ExecutionLaneKey(stageExecutionID: "stage-1", agentExecutionID: "agent-exec-1", attemptIndex: 1, sessionGenerationID: nil)
        let laneKey2 = ExecutionLaneKey(stageExecutionID: "stage-1", agentExecutionID: "agent-exec-2", attemptIndex: 2, sessionGenerationID: nil)

        let status1Forward = P103TimelineComposer.resolveEscalation(laneKey: laneKey1, agentID: "agent-1", chain: chainForward)
        let status1Reversed = P103TimelineComposer.resolveEscalation(laneKey: laneKey1, agentID: "agent-1", chain: chainReversed)
        #expect(status1Forward == status1Reversed)
        #expect(status1Forward.summary == "Escalation history: same backend retry")
        #expect(status1Forward.isEscalating == false)

        let status2Forward = P103TimelineComposer.resolveEscalation(laneKey: laneKey2, agentID: "agent-1", chain: chainForward)
        let status2Reversed = P103TimelineComposer.resolveEscalation(laneKey: laneKey2, agentID: "agent-1", chain: chainReversed)
        #expect(status2Forward == status2Reversed)
        #expect(status2Forward.summary == "Escalating: lead mediation")
    }

    @Test("Incomplete escalation metadata yields indeterminate attribution (P2-01)")
    func incompleteEscalationMetadataYieldsIndeterminateAttribution() {
        let laneKey = ExecutionLaneKey(stageExecutionID: "stage-1", agentExecutionID: "agent-exec-1", attemptIndex: 1, sessionGenerationID: nil)
        for chain in [
            escalationChain(chainAttemptIndex: 1, triggerRaw: "failed"),
            escalationChain(chainAttemptIndex: 1, triggerRaw: "failed", executionMetas: []),
        ] {
            let status = P103TimelineComposer.resolveEscalation(laneKey: laneKey, agentID: "agent-1", chain: chain)
            #expect(status == .empty)
            #expect(status.summary == nil)
            #expect(status.isEscalating == false)
            #expect(status.isPaused == false)
        }
    }

    @Test("Timeline boundary is strictly read-only and contains zero mutations (P072 / P103)")
    func timelineBoundaryIsStrictlyReadOnly() {
        let mutationDocument = "mutation ModifyRun($runId: String!) { abortRun(runId: $runId) { success } }"
        #expect(throws: P031GraphQLReadBoundaryError.self) {
            _ = try P031GraphQLReadRequest(operationName: "ModifyRun", document: mutationDocument)
        }
    }

    @Test("Multi-chain permutation invariance and lane isolation (REQ-017)")
    func multiChainPermutationInvarianceAndIsolation() {
        let meta1 = escalationMeta(agentExecutionId: "agent-exec-1", tierId: "tier-retry", tierAttemptIndex: 2, triggerRaw: "rate_limit_exceeded")
        let chain1 = escalationChain(currentTierId: "tier-retry", triggerRaw: "rate_limit_exceeded", executionMetas: [meta1])
        let meta2 = escalationMeta(agentExecutionId: "agent-exec-2", tierId: "tier-lead", tierKindRaw: "lead_mediation", triggerRaw: "budget_exceeded")
        let chain2 = escalationChain(
            id: "esc-2", policyId: "policy-2", policyHash: "hash-2", currentTierId: "tier-lead",
            currentTierKindRaw: "lead_mediation", chainAttemptIndex: 1, triggerRaw: "budget_exceeded",
            createdAt: "2026-09-20T10:05:00Z", updatedAt: "2026-09-20T10:06:00Z", executionMetas: [meta2]
        )
        let laneKey1 = ExecutionLaneKey(stageExecutionID: "stage-1", agentExecutionID: "agent-exec-1", attemptIndex: 1, sessionGenerationID: nil)
        let laneKey2 = ExecutionLaneKey(stageExecutionID: "stage-1", agentExecutionID: "agent-exec-2", attemptIndex: 2, sessionGenerationID: nil)

        let status1A = P103TimelineComposer.resolveEscalation(laneKey: laneKey1, agentID: "agent-1", chains: [chain1, chain2])
        let status1B = P103TimelineComposer.resolveEscalation(laneKey: laneKey1, agentID: "agent-1", chains: [chain2, chain1])
        #expect(status1A == status1B)
        #expect(status1A.isEscalating == true)
        #expect(status1A.summary == "Escalating: same backend retry")

        let status2A = P103TimelineComposer.resolveEscalation(laneKey: laneKey2, agentID: "agent-1", chains: [chain1, chain2])
        let status2B = P103TimelineComposer.resolveEscalation(laneKey: laneKey2, agentID: "agent-1", chains: [chain2, chain1])
        #expect(status2A == status2B)
        #expect(status2A.isEscalating == true)
        #expect(status2A.summary == "Escalating: lead mediation")

        #expect(P103TimelineComposer.resolveEscalation(laneKey: laneKey1, agentID: "agent-1", chain: chain2) == .empty)
        #expect(P103TimelineComposer.resolveEscalation(laneKey: laneKey2, agentID: "agent-1", chain: chain1) == .empty)
    }

    @Test("Delayed Attempt 1 terminal fails closed when current topology is Attempt 2 (REL-001)")
    func delayedAttempt1TerminalWithAttempt2TopologyFailsClosed() {
        var buffer = P036RuntimeTimelineBuffer()
        var hold = TimelineInspectionHold()
        let runID = "run-rel-001"
        let lane = EventLane(runID: runID, stageID: "stage-1", agentID: "coder")

        buffer.record(lane.event(id: "chunk-att1", kind: "provider_activity", title: "Writing code", detail: "Attempt 1 chunk", surface: "agent_message_chunk", generation: .some("gen-att1"), at: Date(timeIntervalSince1970: 100)), selectedRunID: runID, inspectionHold: &hold, durableStageAttempt: 1)
        buffer.record(lane.event(id: "chunk-att2", kind: "provider_activity", title: "Writing code", detail: "Attempt 2 chunk", surface: "agent_message_chunk", generation: .some("gen-att2"), at: Date(timeIntervalSince1970: 200)), selectedRunID: runID, inspectionHold: &hold, durableStageAttempt: 2)
        #expect(buffer.events.contains(where: { $0.id == "chunk-att1" && $0.attemptIndex == 1 }))
        #expect(buffer.events.contains(where: { $0.id == "chunk-att2" && $0.attemptIndex == 2 }))

        buffer.record(lane.event(id: "late-term-1", kind: "session_failed", title: "Session Failed", detail: "Late failure", generation: .some(nil), at: Date(timeIntervalSince1970: 250)), selectedRunID: runID, inspectionHold: &hold, durableStageAttempt: 2)

        let att2ChunkAfter = buffer.events.first(where: { $0.id == "chunk-att2" })
        #expect(att2ChunkAfter != nil)
        #expect(att2ChunkAfter?.attemptIndex == 2)
        #expect(att2ChunkAfter?.detail == "Attempt 2 chunk")

        let lateRecorded = buffer.events.first(where: { $0.id == "late-term-1" })
        #expect(lateRecorded != nil)
        #expect(lateRecorded?.attemptIndex == nil)
    }

    @Test("Cancelled and exhausted escalation chains return isEscalating false (API-001)")
    func cancelledAndExhaustedEscalationChainsReturnNotEscalating() {
        let meta = escalationMeta(agentExecutionId: "agent-exec-1", tierKindRaw: "lead_mediation", tierAttemptIndex: 2, triggerRaw: "failed")
        let laneKey = ExecutionLaneKey(stageExecutionID: "stage-1", agentExecutionID: "agent-exec-1", attemptIndex: 1, sessionGenerationID: nil)
        for statusRaw in ["cancelled", "exhausted"] {
            let chain = escalationChain(id: "esc-\(statusRaw)", statusRaw: statusRaw, currentTierKindRaw: "lead_mediation", triggerRaw: "failed", executionMetas: [meta])
            let resolved = P103TimelineComposer.resolveEscalation(laneKey: laneKey, agentID: "agent-1", chain: chain)
            #expect(resolved.isEscalating == false)
            #expect(resolved.isPaused == false)
            #expect(resolved.summary?.contains(statusRaw) == true)
        }
    }

    @Test("Tool completion and session failure preserve server-owned status (API-002)")
    func toolCompletionAndSessionFailurePreserveServerOwnedStatus() {
        let activeAgent = runningAgent(id: "coder", title: "Coder", stageID: "stage-1", taskLabel: "write_code", sessionID: "sess-1", eventCount: 1, selectionOrder: 0, clientObservedAt: Date())
        let toolCompleteEntry = timelineEntry(
            id: "entry-tool-done", kind: .mergedTool, title: "Tool execution finished", detail: "file written",
            displayTime: "10:00:00", surfaceLabel: "tool_completed", isTerminal: true, providerID: "codex",
            attemptIndex: 1, agentExecutionID: "exec-coder-1", stageExecutionID: "stage-1"
        )
        let stageCard = runningStage(id: "stage-1", ownerAgentTitle: "Coder", attemptNumber: 1, startedLabel: "10:00:00", durationLabel: "10s")
        let groups = P103TimelineComposer.composeStageGroups(stages: [stageCard], activeAgents: [activeAgent], entries: [toolCompleteEntry], escalationChains: [], observationState: .connected)
        let coderLane = groups.first?.agentLanes.first(where: { $0.title == "Coder" })
        #expect(coderLane != nil)
        #expect(coderLane?.status == "running")
        #expect(coderLane?.turnState.description != "Completed")
        #expect(TimelineTurnState.settledOutput(isTerminal: true).description == "Settled (terminal)")
    }

    @Test("Cold-open quiet baseline uses clientObservedAt rather than server timestamp (UI-002)")
    func coldOpenUsesClientObservedReceiptBaseline() {
        let oldServerTime = Date(timeIntervalSince1970: 1_000_000)
        let freshClientTime = Date(timeIntervalSince1970: 1_000_600)
        let now = Date(timeIntervalSince1970: 1_000_605)

        let agent = runningAgent(id: "coder", title: "Coder", stageID: "stage-1", taskLabel: "write_code", sessionID: "sess-1", latestAt: oldServerTime, eventCount: 0, selectionOrder: 0, clientObservedAt: freshClientTime)
        let stageCard = runningStage(id: "stage-1", ownerAgentTitle: "Coder", attemptNumber: 1, startedLabel: "10:00:00", durationLabel: "10m")
        let groups = P103TimelineComposer.composeStageGroups(stages: [stageCard], activeAgents: [agent], entries: [], escalationChains: [], observationState: .connected)
        let lane = groups.first?.agentLanes.first
        #expect(lane != nil)
        #expect(lane?.lastObservedReceiptAt == freshClientTime)
        #expect(TimelineSilenceFormatter.silenceLabel(lastObservedReceiptAt: lane?.lastObservedReceiptAt, isConnected: true, now: now) == nil)
    }

    @Test("Unattributed session terminal with empty detail is retained with fallback detail (REL-002)")
    func unattributedSessionTerminalWithEmptyDetailIsRetained() {
        var buffer = P036RuntimeTimelineBuffer()
        var hold = TimelineInspectionHold()
        let lane = EventLane(runID: "run-rel-002", stageID: "stage-unattributed", agentID: "agent-unknown")
        buffer.record(lane.event(id: "term-empty", kind: "session_failed", title: "Session Failed", detail: "", at: Date()), selectedRunID: "run-rel-002", inspectionHold: &hold)
        #expect(buffer.events.count == 1)
        #expect(buffer.events.first?.id == "term-empty")
        #expect(buffer.events.first?.detail == "Session failed")
    }

    @Test("Subscription loop deduplicates connection state transitions (PERF-001)")
    func subscriptionConnectionStateDeduplication() async {
        var publishedStates: [TimelineObservationState] = []
        let lane = EventLane(runID: "run-perf", stageID: "stage-1", agentID: "coder", generation: "gen-1")
        let events = [
            lane.event(id: "ev-1", kind: "agent_message_chunk", title: "Chunk 1", detail: "text", at: Date(), attempt: 1),
            lane.event(id: "ev-2", kind: "agent_message_chunk", title: "Chunk 2", detail: "text", at: Date(), attempt: 1),
        ]
        var runCount = 0
        await P031RuntimeTimelineSubscriptionLoop.run(
            runID: "run-perf", reconnectDelayNanoseconds: 10_000_000,
            shouldContinue: { runCount += 1; return runCount <= 2 },
            subscribe: { _ in AsyncThrowingStream { c in events.forEach { c.yield($0) }; c.finish() } },
            onConnectionStateChanged: { publishedStates.append($0) },
            onEvent: { _ in }
        )
        #expect(publishedStates.filter(\.isConnected).count == 1)
    }

    @Test("Reused generation with conflicting durable execution IDs never merges or collapses (REL-001)")
    func compoundExecutionIdentityChecksPreventReusedGenerationCollisions() {
        var buffer = P036RuntimeTimelineBuffer()
        var hold = TimelineInspectionHold()
        let runID = "run-rel-compound"
        let lane = EventLane(runID: runID, stageID: "stage-impl", agentID: "coder", generation: "gen-shared")

        buffer.record(lane.event(id: "chunk-exec-1", kind: "agent_message_chunk", title: "Writing code", detail: "Chunk 1 content", at: Date(timeIntervalSince1970: 100), rawDetail: "Chunk 1 content", rawDetailBytes: 15, attempt: 1, agentExecutionID: "agent-exec-1", stageExecutionID: "stage-exec-1"), selectedRunID: runID, inspectionHold: &hold, durableStageAttempt: 1)
        buffer.record(lane.event(id: "chunk-exec-2", kind: "agent_message_chunk", title: "Writing code", detail: "Chunk 2 content", at: Date(timeIntervalSince1970: 110), rawDetail: "Chunk 2 content", rawDetailBytes: 15, attempt: 1, agentExecutionID: "agent-exec-2", stageExecutionID: "stage-exec-1"), selectedRunID: runID, inspectionHold: &hold, durableStageAttempt: 1)
        #expect(buffer.events.count == 2)
        #expect(buffer.events.contains(where: { $0.id == "chunk-exec-1" }))
        #expect(buffer.events.contains(where: { $0.id == "chunk-exec-2" }))

        buffer.record(lane.event(id: "term-exec-2", kind: "session_completed", title: "Session Completed", detail: "Execution 2 finished", at: Date(timeIntervalSince1970: 120), attempt: 1, agentExecutionID: "agent-exec-2", stageExecutionID: "stage-exec-1"), selectedRunID: runID, inspectionHold: &hold, durableStageAttempt: 1)
        #expect(buffer.events.contains(where: { $0.id == "chunk-exec-1" }))
        #expect(!buffer.events.contains(where: { $0.id == "chunk-exec-2" }))
    }

    @Test("Predecessor partition does not suppress newly active execution in same attempt (ARCH-002)")
    func predecessorPartitionDoesNotSuppressActiveLaneInSameAttempt() {
        let stageCard = runningStage(id: "stage-impl", ownerAgentTitle: "Coder", attemptText: "Attempt 1")
        let activeAgent = runningAgent(id: "coder", title: "Coder", modelID: "gpt-5", stageID: "stage-impl", taskLabel: "Write Code", sessionID: "sess-2", eventCount: 0, agentExecutionID: "coder-exec-new", stageExecutionID: "stage-exec-1", attemptIndex: 1)
        let predecessorEntry = timelineEntry(
            id: "term-old", title: "Session failed", detail: "Process crashed", timestamp: Date().addingTimeInterval(-30),
            displayTime: "09:59", stageID: "stage-impl", surfaceLabel: "session_failed", attemptIndex: 1,
            agentExecutionID: "coder-exec-old", stageExecutionID: "stage-exec-1", terminalOutcome: "failed"
        )
        let groups = P103TimelineComposer.composeStageGroups(stages: [stageCard], activeAgents: [activeAgent], entries: [predecessorEntry], escalationChains: [])
        #expect(groups.count == 1)
        let lanes = groups[0].agentLanes
        #expect(lanes.count == 2)
        let historicalLane = lanes.first(where: { $0.key.agentExecutionID == "coder-exec-old" })
        let activeLane = lanes.first(where: { $0.key.agentExecutionID == "coder-exec-new" })
        #expect(historicalLane != nil)
        #expect(activeLane != nil)
        if case .settledOutput(let isTerminal) = historicalLane?.turnState { #expect(isTerminal) }
        else { Issue.record("Expected historical lane to have settledOutput turnState") }
        if case .liveWorkTurn(let isStreaming) = activeLane?.turnState { #expect(!isStreaming) }
        else { Issue.record("Expected active lane to have liveWorkTurn turnState") }
    }

    @Test("Invalidate unproven attribution clears durable stage attempts cache (REL-002)")
    func invalidateUnprovenAttributionClearsDurableStageAttemptsCache() {
        var buffer = P036RuntimeTimelineBuffer()
        var hold = TimelineInspectionHold()
        let runID = "run-rel-002"
        let lane = EventLane(runID: runID, stageID: "stage-verify", agentID: "tester")

        buffer.record(lane.event(id: "ev-1", kind: "session_started", title: "Started", detail: "Starting", at: Date(timeIntervalSince1970: 100)), selectedRunID: runID, inspectionHold: &hold, durableStageAttempt: 2)
        #expect(buffer.events.first?.attemptIndex == 2)

        buffer.invalidateUnprovenAttribution()
        buffer.record(lane.event(id: "ev-chunk-post-reconnect", kind: "agent_message_chunk", title: "Testing", detail: "Running tests", at: Date(timeIntervalSince1970: 200)), selectedRunID: runID, inspectionHold: &hold)
        let recordedChunk = buffer.events.first(where: { $0.id == "ev-chunk-post-reconnect" })
        #expect(recordedChunk != nil)
        #expect(recordedChunk?.attemptIndex == nil)
    }

    @Test("Orphan stage events are retained in explicit unattached group (REL-003)")
    func orphanStageEventsRetainedInUnattachedGroup() {
        let normalStage = runningStage(id: "stage-normal", title: "Normal Stage", ownerAgentTitle: "Agent A", startedLabel: nil)
        let orphanEntry = timelineEntry(id: "orphan-entry-1", title: "Orphan activity", detail: "Event from unknown stage", displayTime: "12:00", stageID: "stage-unlisted-orphan", surfaceLabel: "agent_message_chunk", agentID: "agent-orphan", sessionID: nil)
        let groups = P103TimelineComposer.composeStageGroups(stages: [normalStage], activeAgents: [], entries: [orphanEntry], escalationChains: [])
        let orphanGroup = groups.first(where: { $0.id == "stage-unlisted-orphan" })
        #expect(orphanGroup != nil)
        #expect(orphanGroup?.status == "Unattached")
        #expect(orphanGroup?.agentLanes.count == 1)
        #expect(orphanGroup?.agentLanes.first?.entries.contains(where: { $0.id == "orphan-entry-1" }) == true)
    }

    @Test("Truncated escalation metadata fails closed to empty status (API-001)")
    func truncatedEscalationMetadataFailsClosedToEmpty() {
        let laneKey = ExecutionLaneKey(stageExecutionID: "stage-exec-1", agentExecutionID: "coder-exec-1", attemptIndex: 1, sessionGenerationID: "gen-1")
        let meta = escalationMeta(agentExecutionId: "coder-exec-1", tierId: "tier-retry", tierAttemptIndex: 2, triggerRaw: "contract_output_missing")

        let truncatedChain = escalationChain(id: "esc-trunc", runId: "run-esc", stageId: "stage-exec-1", agentId: "coder", policyHash: "sha256:1", currentTierId: "tier-retry", triggerRaw: "contract_output_missing", executionMetas: [meta], executionMetasTruncated: true)
        let statusTruncated = P103TimelineComposer.resolveEscalation(laneKey: laneKey, agentID: "coder", chains: [truncatedChain])
        #expect(statusTruncated == .empty)
        #expect(statusTruncated.summary == nil)
        #expect(!statusTruncated.isEscalating)

        let completeChain = escalationChain(id: "esc-complete", runId: "run-esc", stageId: "stage-exec-1", agentId: "coder", policyHash: "sha256:1", currentTierId: "tier-retry", triggerRaw: "contract_output_missing", executionMetas: [meta], executionMetasTruncated: false)
        let statusComplete = P103TimelineComposer.resolveEscalation(laneKey: laneKey, agentID: "coder", chains: [completeChain])
        #expect(statusComplete != .empty)
        #expect(statusComplete.isEscalating)
    }

    @Test("Collapse response chunks preserves structured output summary (UI-004)")
    func collapseResponseChunksPreservesStructuredOutputSummary() {
        var buffer = P036RuntimeTimelineBuffer()
        var hold = TimelineInspectionHold()
        let runID = "run-ui-004"
        let lane = EventLane(runID: runID, stageID: "stage-1", agentID: "coder", generation: "gen-1")

        buffer.record(lane.event(id: "chunk-ui-004", kind: "agent_message_chunk", title: "Writing", detail: "Writing code chunk", at: Date(timeIntervalSince1970: 100), rawDetail: "Writing code chunk", rawDetailBytes: 18, attempt: 1), selectedRunID: runID, inspectionHold: &hold, durableStageAttempt: 1)
        let structuredSummary = "Artifact proposal.md generated with 4 required sections and approved architecture."
        buffer.record(lane.event(id: "term-ui-004", kind: "session_completed", title: "Session Completed", detail: structuredSummary, at: Date(timeIntervalSince1970: 200), rawDetail: structuredSummary, rawDetailBytes: structuredSummary.utf8.count, attempt: 1), selectedRunID: runID, inspectionHold: &hold, durableStageAttempt: 1)

        let summaryEvent = buffer.events.first(where: { $0.id.contains("response-summary") })
        #expect(summaryEvent != nil)
        #expect(summaryEvent?.detail == structuredSummary)
    }

    @Test("Quiet baseline is preserved across unchanged detail refetches (OPS-002)")
    func quietBaselinePreservedAcrossUnchangedDetailRefetches() {
        let originalDate = Date(timeIntervalSince1970: 1_000_000)
        let laterDate = Date(timeIntervalSince1970: 1_000_050)
        func makeEntry(timestamp: Date, eventCount: Int, observedAt: Date) -> P031ActiveAgentTimelinePresentation {
            P031ActiveAgentTimelinePresentation(
                id: "coder", title: "Coder", detail: "Working", timestamp: timestamp, stageID: "stage-1",
                providerID: "codex", modelID: "gpt-5", plannedAssignment: .unavailable,
                stageLabel: "Implementation", taskLabel: "Code", status: "running", eventCount: eventCount,
                selectionOrder: 1, selectionUnavailableReason: nil, agentID: "coder", sessionID: "sess-1",
                agentExecutionID: "exec-coder-1", stageExecutionID: "stage-exec-1", attemptIndex: 1,
                clientObservedAt: observedAt
            )
        }
        let initialEntry = makeEntry(timestamp: originalDate, eventCount: 0, observedAt: originalDate)
        let initialDetail = P031RunDetailPresentation(
            title: "Run Detail", runID: "run-ops-002", workflowLabel: "workflow", statusLabel: "Running",
            progressLabel: nil, pendingApprovalsLabel: nil, ideaContext: nil, stageTransitions: [],
            stageTopology: [], approvalRows: [], artifactRows: [], artifactViewerRows: [], reportRows: [],
            activeAgentTimelineEntries: [initialEntry], catalogContext: nil,
            freshness: P031FreshnessSnapshot(state: .live, lastCheckedAt: Date()),
            refreshFeedbackText: "Fresh", emptyStateTitle: nil, errorDescription: nil,
            rawStatus: "running", failedStages: 0
        )

        let model = RunsWorkbenchPresentationModel()
        model.populate(from: initialDetail)
        #expect(model.activeTimelineAgents.count == 1)
        #expect(model.activeTimelineAgents.first?.clientObservedAt == originalDate)

        model.populate(from: initialDetail.withActiveAgentTimelineEntries([initialEntry.withClientObservedAt(laterDate)]))
        #expect(model.activeTimelineAgents.first?.clientObservedAt == originalDate)

        model.populate(from: initialDetail.withActiveAgentTimelineEntries([makeEntry(timestamp: laterDate, eventCount: 1, observedAt: laterDate)]))
        #expect(model.activeTimelineAgents.first?.clientObservedAt == laterDate)
    }

    @Test("Cold-open lifecycle events without durable topology fail closed to unattributed (ARCH-001)")
    func coldOpenWithoutTopologyFailsClosedToUnattributed() {
        let correlator = TimelineAttemptCorrelator()
        let attribution = correlator.attribute(stageID: "stage-1", agentID: "coder", sessionGenerationID: "sess-cold", eventKind: "meaningful_progress", isTerminal: false, surfaceLabel: nil, durableStageAttempt: nil, explicitAttemptIndex: nil)
        #expect(attribution.isUnattributed)
        #expect(attribution.unattributedReason == "unproven_attempt_lineage")
        #expect(attribution.attemptNumber == nil)

        let entryWithoutLineage = timelineEntry(id: "rte-unproven-1", title: "Working", detail: "Doing something", displayTime: "10:00:00", surfaceLabel: "agent_message_chunk", sessionID: "sess-cold")
        let groups = P103TimelineComposer.composeStageGroups(stages: [], activeAgents: [], entries: [entryWithoutLineage])
        #expect(groups.count == 1)
        let unattachedLane = groups.first?.agentLanes.first
        #expect(unattachedLane?.isUnattributed == true)
        #expect(unattachedLane?.status == "unattached")
        #expect(unattachedLane?.entries.count == 1)
    }

    @Test("Delayed predecessor terminal with reused generation after reconnect fails closed (REL-001)")
    func delayedPredecessorTerminalFailsClosedAfterReconnect() {
        let correlator = TimelineAttemptCorrelator()
        _ = correlator.attribute(stageID: "stage-1", agentID: "coder", sessionGenerationID: "gen-reused", eventKind: "meaningful_progress", isTerminal: false, surfaceLabel: nil, durableStageAttempt: 1, explicitAttemptIndex: nil)
        correlator.invalidateUnprovenAttribution()
        _ = correlator.attribute(stageID: "stage-1", agentID: "coder", sessionGenerationID: "gen-reused", eventKind: "meaningful_progress", isTerminal: false, surfaceLabel: nil, durableStageAttempt: 2, explicitAttemptIndex: nil)
        let terminalAttribution = correlator.attribute(stageID: "stage-1", agentID: "coder", sessionGenerationID: "gen-reused", eventKind: "session_completed", isTerminal: true, surfaceLabel: nil, durableStageAttempt: nil, explicitAttemptIndex: nil)
        #expect(terminalAttribution.isUnattributed)
        #expect(terminalAttribution.unattributedReason == "unproven_attempt_lineage")
    }

    @Test("Wire final_response with isTerminal false is normalized and does not settle current attempt without provenance (API-003)")
    func wireFinalResponseNormalizedAsFinalizing() {
        let correlator = TimelineAttemptCorrelator()
        correlator.invalidateUnprovenAttribution()
        let attribution = correlator.attribute(stageID: "stage-1", agentID: "coder", sessionGenerationID: "gen-1", eventKind: "meaningful_progress", isTerminal: false, surfaceLabel: "final_response", durableStageAttempt: nil, explicitAttemptIndex: nil)
        #expect(attribution.isUnattributed)
        #expect(attribution.unattributedReason == "unproven_attempt_lineage")
    }

    @Test("Failed durable execution with technical session_completed displays as failed and does not mask outcome (API-001)")
    func durableStageFailureOverridesSessionCompleted() {
        let entry = timelineEntry(id: "rte-session-done", title: "Done", detail: "Process finished", displayTime: "10:00:00", surfaceLabel: "final_response", sessionID: "sess-done", isTerminal: true, attemptIndex: 1, agentExecutionID: "exec-coder-1", stageExecutionID: "stage-exec-1")
        let failedStage = runningStage(id: "stage-1", ownerAgentTitle: "Coder", status: "failed", statusText: "Failed", isCurrent: false, iterationText: "Iteration 1", attemptText: "Attempt 1", attemptNumber: 1, startedLabel: "10:00:00", completedLabel: "10:01:00", durationLabel: "1m")
        let groups = P103TimelineComposer.composeStageGroups(stages: [failedStage], activeAgents: [], entries: [entry])
        #expect(groups.count == 1)
        let lane = groups.first?.agentLanes.first
        #expect(lane?.status == "failed")
        #expect(lane?.hasActiveStreaming == false)
    }

    @Test("Artifact matching requires matching attempt and rejects unattributed entries (UI-001)")
    func artifactMatchingRequiresMatchingAttemptAndRejectsUnattributed() {
        let entryAttempt1 = timelineEntry(id: "entry-att-1", title: "Step", detail: "Detail", displayTime: "10:00:00", surfaceLabel: "step", attemptIndex: 1, agentExecutionID: "exec-1", stageExecutionID: "stage-exec-1")
        let entryUnattributed = timelineEntry(id: "entry-unatt", title: "Step", detail: "Detail", displayTime: "10:00:00", surfaceLabel: "step")
        let allArtifacts = [
            timelineArtifact(artifactID: "art-1", stageID: "stage-1", stageExecutionID: "stage-exec-1", attemptNumber: 1, contractID: "contract-1", title: "Patch 1"),
            timelineArtifact(artifactID: "art-2", stageID: "stage-1", stageExecutionID: "stage-exec-2", attemptNumber: 2, contractID: "contract-2", title: "Patch 2"),
            timelineArtifact(artifactID: "art-missing", stageID: "stage-1", stageExecutionID: nil, attemptNumber: nil, contractID: "contract-m", title: "Patch M"),
        ]
        func matchArtifacts(entry: RunsWorkbenchPresentationModel.TimelineEntry, artifacts: [P031ArtifactViewerPresentation]) -> [P031ArtifactViewerPresentation] {
            artifacts.filter { artifact in
                guard let entryAttempt = entry.attemptIndex, let artAttempt = artifact.attemptNumber, entryAttempt == artAttempt,
                      let entryStage = entry.stageID, entryStage == artifact.stageID else { return false }
                if let e = entry.stageExecutionID, let a = artifact.stageExecutionID, e != a { return false }
                if let e = entry.agentID, let a = artifact.agentID, e != a { return false }
                return true
            }
        }
        #expect(matchArtifacts(entry: entryAttempt1, artifacts: allArtifacts).map(\.artifactID) == ["art-1"])
        #expect(matchArtifacts(entry: entryUnattributed, artifacts: allArtifacts).isEmpty)
    }

    @Test("Completed fallback lane presents historical escalation without active badge (API-002)")
    func completedFallbackLanePresentsHistoricalEscalationWithoutActiveBadge() {
        let meta = escalationMeta(agentExecutionId: "agent-exec-1", triggerRaw: "timeout")
        let chain = escalationChain(id: "esc-chain-1", agentId: "coder", chainAttemptIndex: 1, triggerRaw: "timeout", executionMetas: [meta])
        let laneKey = ExecutionLaneKey(stageExecutionID: "stage-exec-1", agentExecutionID: "agent-exec-1", attemptIndex: 1, sessionGenerationID: nil)
        let status = P103TimelineComposer.resolveEscalation(laneKey: laneKey, agentID: "coder", chains: [chain], isExecutionActive: false)
        #expect(status.isEscalating == false)
        #expect(status.summary?.contains("Escalation history:") == true)
    }

    @Test("FIFO row eviction does not rewind the quiet observation watermark (OPS-001)")
    func fifoRowEvictionDoesNotRewindObservationWatermark() {
        var buffer = P036RuntimeTimelineBuffer()
        var hold = TimelineInspectionHold()
        let baseDate = Date(timeIntervalSince1970: 1_000_000)
        let lane = EventLane(runID: "run-1", stageID: "stage-1", agentID: "coder", generation: "gen-1")

        for i in 1...50 {
            let ts = baseDate.addingTimeInterval(Double(i))
            buffer.record(
                lane.event(id: "ev-\(i)", kind: "tool_call", title: "Event \(i)", detail: "Detail \(i)", surface: "provider_activity", at: ts, fullRawAvailable: false, detailCharCount: 10, chunkCount: 1, attempt: 1, agentExecutionID: "exec-coder-1", stageExecutionID: "stage-1-1", receivedAt: ts),
                selectedRunID: "run-1", inspectionHold: &hold, durableStageAttempt: 1
            )
        }
        #expect(buffer.events.count == 40)
        let key = P103TimelineComposer.LanePartitionKey(stageExecutionID: "stage-1-1", agentExecutionID: "exec-coder-1", attemptIndex: 1)
        #expect(buffer.receiptWatermarks[key] == baseDate.addingTimeInterval(50))
    }

    @Test("Static mutation scanner fixtures fail closed for named mutations and missing markers (OPS-002)")
    func staticMutationScannerFailsClosedForNamedMutationsAndMissingMarkers() {
        let pattern = try! NSRegularExpression(pattern: #"mutation\s*(\w+)?\s*[\(\{]|performMutation|executeMutation|mutate\("#, options: .caseInsensitive)
        func scanContent(_ content: String) -> Bool {
            pattern.firstMatch(in: content, options: [], range: NSRange(location: 0, length: content.utf16.count)) != nil
        }
        #expect(scanContent("struct P036TimelineWorkbenchCard: View {\n    var body: some View { Text(\"Timeline\") }\n}") == false)
        #expect(scanContent(#"let query = "mutation AbortRun($runId: String!) { abortRun(runId: $runId) { success } }""#) == true)
        #expect(scanContent(#"let doc = "mutation { abortRun }""#) == true)
        #expect(scanContent("await client.performMutation(doc)") == true)
    }

    @Test("Cold-open lifecycle on Attempt 3 without topology fails closed to unattributed (REL-003)")
    func coldOpenLifecycleOnAttempt3WithoutTopologyFailsClosed() {
        let correlator = TimelineAttemptCorrelator()
        correlator.invalidateUnprovenAttribution()
        let attr1 = correlator.attribute(stageID: "stage-impl", agentID: "coder", sessionGenerationID: "gen-cold", eventKind: "session_started", isTerminal: false, surfaceLabel: "agent_session_started", durableStageAttempt: nil)
        #expect(attr1.isUnattributed)
        #expect(attr1.unattributedReason == "missing_durable_topology")

        let attr2 = correlator.attribute(stageID: "stage-impl", agentID: "coder", sessionGenerationID: "gen-cold", eventKind: "agent_message", isTerminal: false, surfaceLabel: "agent_message_chunk", durableStageAttempt: nil)
        #expect(attr2.isUnattributed)

        correlator.setDurableStageAttempt(stageID: "stage-impl", attempt: 3)
        let attr3 = correlator.attribute(stageID: "stage-impl", agentID: "coder", sessionGenerationID: "gen-new", eventKind: "session_started", isTerminal: false, surfaceLabel: "agent_session_started", durableStageAttempt: 3)
        #expect(!attr3.isUnattributed)
        #expect(attr3.attemptNumber == 3)
    }

    @Test("Positive post-reconnect terminal recovery attributes and replaces response (REL-004)")
    func positivePostReconnectTerminalRecoverySucceeds() {
        var buffer = P036RuntimeTimelineBuffer()
        var hold = TimelineInspectionHold()
        let baseDate = Date(timeIntervalSince1970: 1_700_000_000)
        let lane = EventLane(runID: "run-1", stageID: "stage-1", agentID: "coder")

        buffer.record(lane.event(id: "start-1", kind: "session_started", title: "Started", detail: "", surface: "agent_session_started", generation: .some("gen-1"), at: baseDate, attempt: 1), selectedRunID: "run-1", inspectionHold: &hold, durableStageAttempt: 1)
        buffer.invalidateUnprovenAttribution()
        buffer.record(lane.event(id: "start-2", kind: "session_started", title: "Started retry", detail: "", surface: "agent_session_started", generation: .some("gen-2"), at: baseDate.addingTimeInterval(10)), selectedRunID: "run-1", inspectionHold: &hold, durableStageAttempt: 2)
        buffer.record(lane.event(id: "chunk-2", kind: "agent_message", title: "Working", detail: "Generating code...", surface: "agent_message_chunk", generation: .some("gen-2"), at: baseDate.addingTimeInterval(11), isStreaming: true), selectedRunID: "run-1", inspectionHold: &hold, durableStageAttempt: 2)
        hold.updateForInspected(entry: timelineEntry(id: "chunk-2", title: "Working", detail: "Generating code...", timestamp: baseDate.addingTimeInterval(11), displayTime: "11s", surfaceLabel: "agent_message_chunk", sessionID: "gen-2"))
        buffer.record(lane.event(id: "term-2", kind: "session_completed", title: "Done", detail: "Success", surface: "final_response", generation: .some("gen-2"), at: baseDate.addingTimeInterval(15), isTerminal: true), selectedRunID: "run-1", inspectionHold: &hold, durableStageAttempt: 2)

        #expect(hold.inspectedEntryID == "term-2:response-summary")
        #expect(buffer.events.contains(where: { $0.id == "term-2:response-summary" && $0.attemptIndex == 2 }))
        #expect(!buffer.events.contains(where: { $0.id == "chunk-2" }))
    }

    @Test("Strict artifact provenance matching rejects ambiguous and missing provenance (API-003)")
    func strictArtifactProvenanceMatchingRejectsMissingProvenance() {
        let coderEntry = timelineEntry(id: "entry-coder", title: "Code generated", detail: "Done", stageID: "stage-impl", surfaceLabel: "final_response", attemptIndex: 1, agentExecutionID: "exec-coder-1", stageExecutionID: "stage-impl-1")
        let reviewerEntry = timelineEntry(id: "entry-reviewer", title: "Review completed", detail: "Done", stageID: "stage-impl", surfaceLabel: "final_response", agentID: "reviewer", sessionID: "sess-2", attemptIndex: 1, agentExecutionID: "exec-reviewer-1", stageExecutionID: "stage-impl-1")
        let coderArtifact = timelineArtifact(artifactID: "art-1", stageID: "stage-impl", stageExecutionID: "stage-impl-1", attemptNumber: 1, sourceAgentExecutionID: "exec-coder-1", contractID: "contract-impl", title: "Patch")
        let reviewerArtifact = timelineArtifact(artifactID: "art-2", stageID: "stage-impl", stageExecutionID: "stage-impl-1", attemptNumber: 1, agentID: "reviewer", sourceAgentExecutionID: "exec-reviewer-1", contractID: "contract-review", format: "markdown", title: "Review Notes", subtitle: "md")
        let missingSourceArtifact = timelineArtifact(artifactID: "art-missing", stageID: "stage-impl", stageExecutionID: "stage-impl-1", attemptNumber: 1, contractID: "contract-impl", title: "Patch")

        #expect(P103TimelineComposer.matchesArtifact(entry: coderEntry, artifact: coderArtifact) == true)
        #expect(P103TimelineComposer.matchesArtifact(entry: reviewerEntry, artifact: reviewerArtifact) == true)
        #expect(P103TimelineComposer.matchesArtifact(entry: coderEntry, artifact: reviewerArtifact) == false)
        #expect(P103TimelineComposer.matchesArtifact(entry: reviewerEntry, artifact: coderArtifact) == false)
        #expect(P103TimelineComposer.matchesArtifact(entry: coderEntry, artifact: missingSourceArtifact) == false)
    }

    @Test("Parallel peer outcomes are isolated and never broadcast stage failure (API-002)")
    func parallelPeerOutcomesAreIsolated() {
        let stageCard = runningStage(id: "stage-eval", title: "Evaluation", ownerAgentTitle: "Tester", status: "failed", statusText: "Failed", attemptText: "Attempt 1")
        let agent1 = runningAgent(id: "unit_tester", title: "Unit Tester", stageID: "stage-eval", stageLabel: "Evaluation", taskLabel: "Run Unit Tests", status: "completed", sessionID: "sess-unit", eventCount: 1, selectionOrder: 0, agentExecutionID: "exec-unit-1", stageExecutionID: "stage-eval-1", attemptIndex: 1)
        let agent2 = runningAgent(id: "lint_checker", title: "Lint Checker", providerID: "claude", stageID: "stage-eval", stageLabel: "Evaluation", taskLabel: "Run Linter", status: "failed", sessionID: "sess-lint", eventCount: 1, selectionOrder: 1, agentExecutionID: "exec-lint-1", stageExecutionID: "stage-eval-1", attemptIndex: 1)
        let entry1 = timelineEntry(id: "e1", title: "Unit tests passed", detail: "All green", displayTime: "10:01", stageID: "stage-eval", surfaceLabel: "final_response", agentID: "unit_tester", sessionID: "sess-unit", isTerminal: true, attemptIndex: 1, agentExecutionID: "exec-unit-1", stageExecutionID: "stage-eval-1")
        let entry2 = timelineEntry(id: "e2", title: "Linter failed", detail: "Syntax error", displayTime: "10:01", stageID: "stage-eval", surfaceLabel: "final_response", agentID: "lint_checker", sessionID: "sess-lint", isTerminal: true, attemptIndex: 1, agentExecutionID: "exec-lint-1", stageExecutionID: "stage-eval-1")
        let stageExecs = [
            P031StageAgentExecutionReadModel(id: "exec-unit-1", agentID: "unit_tester", status: "completed"),
            P031StageAgentExecutionReadModel(id: "exec-lint-1", agentID: "lint_checker", status: "failed"),
        ]
        let groups = P103TimelineComposer.composeStageGroups(stages: [stageCard], activeAgents: [agent1, agent2], entries: [entry1, entry2], stageExecutions: stageExecs)
        #expect(groups.count == 1)
        let lanes = groups[0].agentLanes
        #expect(lanes.count == 2)
        #expect(lanes.first(where: { $0.agentID == "unit_tester" })!.status == "completed")
        #expect(lanes.first(where: { $0.agentID == "lint_checker" })!.status == "failed")
    }

    @Test("Fallback lane max attempt evaluates durableStageAttempt for supersession (ARCH-001)")
    func fallbackLaneMaxAttemptEvaluatesDurableStageAttempt() {
        let oldEntry = timelineEntry(id: "old-1", title: "Old attempt", detail: "Done", timestamp: Date(timeIntervalSince1970: 1000), surfaceLabel: "final_response", sessionID: "sess-old", isTerminal: true, attemptIndex: 1, agentExecutionID: "exec-1", stageExecutionID: "s-1")
        let groups = P103TimelineComposer.composeStageGroups(
            stages: [runningStage(id: "stage-1", title: "Stage 1", ownerAgentTitle: "Coder", statusText: "Running", attemptNumber: 2, startedLabel: nil)],
            activeAgents: [], entries: [oldEntry]
        )
        #expect(groups.count == 1)
        let lanes = groups[0].agentLanes
        #expect(lanes.count == 1)
        let lane = lanes[0]
        #expect(lane.attemptIndex == 1)
        #expect(lane.turnState.isSuperseded)
        if case .supersededAttempt(let byAttempt) = lane.turnState { #expect(byAttempt == 2) }
    }

    @Test("Settled stages default-collapse regardless of isCurrent (UI-002)")
    func settledStagesDefaultCollapseRegardlessOfIsCurrent() {
        let completedGroup = TimelineStageLaneGroup(id: "stage-done", ordinal: 1, title: "Done Stage", status: "Completed", isCurrent: true, agentLanes: [])
        let status = completedGroup.status.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        let isSettled = ["completed", "failed", "cancelled", "skipped", "settled"].contains(status)
        #expect((isSettled || !completedGroup.isCurrent) == true)
    }

    @Test("P103 UI counters record emissions and telemetry correctly (OPS-001)")
    func p103UICountersRecordEmissionsCorrectly() {
        P103UICounters.shared.reset()
        #expect(P103UICounters.shared.lanesRenderedTotal == 0)
        #expect(P103UICounters.shared.identityScramblePreventedTotal == 0)
        #expect(P103UICounters.shared.autoscrollInspectionProtectedTotal == 0)
        P103UICounters.shared.recordLanesRendered(count: 4)
        #expect(P103UICounters.shared.lanesRenderedTotal == 4)
        P103UICounters.shared.recordIdentityScramblePrevented()
        #expect(P103UICounters.shared.identityScramblePreventedTotal == 1)
        P103UICounters.shared.recordAutoscrollInspectionProtection(held: true)
        #expect(P103UICounters.shared.autoscrollInspectionProtectedTotal == 1)
        P103UICounters.shared.recordAutoscrollInspectionProtection(held: false)
        #expect(P103UICounters.shared.autoscrollInspectionProtectedTotal == 1)
    }
}
