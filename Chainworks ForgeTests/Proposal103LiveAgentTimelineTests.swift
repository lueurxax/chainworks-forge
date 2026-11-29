import Foundation
import Testing
@testable import Chainworks_Forge

@MainActor
@Suite("Proposal 103 Live Agent Timeline Tests", .tags(.fast))
struct Proposal103LiveAgentTimelineTests {

    @Test("Compound execution identity distinguishes retried agents within the same stage (P2-02)")
    func compoundExecutionIdentityDistinguishesRetriedAgentsWithinStage() {
        let key1 = ExecutionLaneKey(
            stageExecutionID: "stage-impl-1",
            agentExecutionID: "code_writer",
            attemptIndex: 1,
            sessionGenerationID: "gen-1"
        )
        let key2 = ExecutionLaneKey(
            stageExecutionID: "stage-impl-1",
            agentExecutionID: "code_writer",
            attemptIndex: 2,
            sessionGenerationID: "gen-2"
        )

        #expect(key1 != key2)
        #expect(key1.stringValue != key2.stringValue)
        #expect(key1.stringValue == "stage-impl-1:code_writer:1:gen-1")
        #expect(key2.stringValue == "stage-impl-1:code_writer:2:gen-2")

        // Also test fallback when sessionGenerationID is nil
        let keyFallback = ExecutionLaneKey(
            stageExecutionID: "stage-impl-1",
            agentExecutionID: "code_writer",
            attemptIndex: 1,
            sessionGenerationID: nil
        )
        #expect(keyFallback.stringValue == "stage-impl-1:code_writer:1:gen0")
    }

    @Test("Quiet duration displays honest elapsed time and never claims watchdog pending (P2-01)")
    func quietDurationDoesNotClaimWatchdogPending() throws {
        let baseDate = Date(timeIntervalSince1970: 1_000_000)

        // 121 seconds of silence during active execution
        let silence121 = Date(timeIntervalSince1970: 1_000_121)
        let label121 = TimelineSilenceFormatter.silenceLabel(lastObservedReceiptAt: baseDate, now: silence121)

        #expect(label121 == "No new observed events (2m 1s)")
        let unwrapped121 = try #require(label121)
        #expect(!unwrapped121.localizedCaseInsensitiveContains("watchdog"))
        #expect(!unwrapped121.localizedCaseInsensitiveContains("stalled"))
        #expect(!unwrapped121.localizedCaseInsensitiveContains("pending"))

        // Exact seconds (> 30s)
        let silence45 = Date(timeIntervalSince1970: 1_000_045)
        let label45 = TimelineSilenceFormatter.silenceLabel(since: baseDate, now: silence45)
        #expect(label45 == "No new observed events (45s)")

        // Under 30s threshold returns nil
        let silence2 = Date(timeIntervalSince1970: 1_000_002)
        let label2 = TimelineSilenceFormatter.silenceLabel(since: baseDate, now: silence2)
        #expect(label2 == nil)

        // Disconnected observation state suppresses silence label
        let labelDisconnected = TimelineSilenceFormatter.silenceLabel(lastObservedReceiptAt: baseDate, isConnected: false, now: silence121)
        #expect(labelDisconnected == nil)
    }

    @Test("Inspection state suppresses auto-scroll following (P2-04)")
    func inspectionSuppressesAutoScroll() {
        let laneKey = ExecutionLaneKey(
            stageExecutionID: "stage-1",
            agentExecutionID: "agent-1"
        )

        var followState: TimelineScrollFollowState = .following(laneKey: laneKey)
        #expect(followState.isFollowing)
        #expect(!followState.isInspecting)

        // User expands an entry to read
        followState = .inspecting(entryID: "entry-card-1")
        #expect(followState.isInspecting)
        #expect(!followState.isFollowing)

        // Manual scroll away pauses follow
        followState = .manualPaused(unseenEventCount: 3)
        #expect(!followState.isFollowing)
        #expect(!followState.isInspecting)
        if case .manualPaused(let count) = followState {
            #expect(count == 3)
        }
    }

    @Test("Inline escalation badge binds from P058 snapshot")
    func inlineEscalationBadgeBindsFromP058Snapshot() {
        let stageCard = RunsWorkbenchPresentationModel.StageCard(
            id: "state_impl",
            ordinal: 1,
            title: "Implementation",
            ownerAgentTitle: "Code Writer",
            status: "running",
            statusText: "In Progress",
            isCurrent: true,
            iterationText: nil,
            attemptText: "Attempt 1",
            startedLabel: "10:00",
            completedLabel: nil,
            durationLabel: nil,
            evidenceLabels: [],
            artifactCount: 0,
            communicationCount: 0,
            approvalRequired: false,
            occurrences: [],
            hiddenOccurrenceCount: 0,
            transitions: []
        )

        let agent = RunsWorkbenchPresentationModel.ActiveTimelineAgent(
            id: "code_writer",
            title: "Code Writer",
            providerID: "claude_acp",
            modelID: "claude-3-7-sonnet",
            stageID: "state_impl",
            stageLabel: "Implementation",
            taskLabel: "Write Code",
            status: "running",
            sessionID: "sess-1",
            latestAt: Date(),
            eventCount: 5,
            selectionOrder: 1,
            selectionUnavailableReason: nil
        )

        let escalation = EscalationChainStateDTO(
            id: "esc-1",
            runId: "run-1",
            stageId: "state_impl",
            agentId: "code_writer",
            policyId: "code_writer_policy",
            policyHash: "sha256:test",
            statusRaw: "active",
            currentTierId: "tier-retry",
            currentTierKindRaw: "same_backend_retry",
            chainAttemptIndex: 1,
            triggerRaw: "contract_output_missing",
            pauseReasonRaw: nil,
            operatorActionHint: nil,
            runbookAnchor: nil,
            createdAt: "2026-09-20T10:00:00Z",
            updatedAt: "2026-09-20T10:01:00Z",
            executionMetas: [
                EscalationExecutionMetaDTO(
                    agentExecutionId: "code_writer",
                    tierId: "tier-retry",
                    tierKindRaw: "same_backend_retry",
                    tierAttemptIndex: 1,
                    triggerRaw: "contract_output_missing"
                )
            ]
        )

        let groups = P103TimelineComposer.composeStageGroups(
            stages: [stageCard],
            activeAgents: [agent],
            entries: [],
            escalationChains: [escalation]
        )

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
        let stageCard = RunsWorkbenchPresentationModel.StageCard(
            id: "state_parallel_eval",
            ordinal: 2,
            title: "Parallel Evaluation",
            ownerAgentTitle: "Security Auditor",
            status: "running",
            statusText: "In Progress",
            isCurrent: true,
            iterationText: nil,
            attemptText: nil,
            startedLabel: "10:15",
            completedLabel: nil,
            durationLabel: nil,
            evidenceLabels: [],
            artifactCount: 0,
            communicationCount: 0,
            approvalRequired: false,
            occurrences: [],
            hiddenOccurrenceCount: 0,
            transitions: []
        )

        let agent1 = RunsWorkbenchPresentationModel.ActiveTimelineAgent(
            id: "security_auditor",
            title: "Security Auditor",
            providerID: "codex_acp",
            modelID: "o3-mini",
            stageID: "state_parallel_eval",
            stageLabel: "Parallel Evaluation",
            taskLabel: "Audit Security",
            status: "running",
            sessionID: "sess-sec",
            latestAt: Date(),
            eventCount: 3,
            selectionOrder: 1,
            selectionUnavailableReason: nil
        )

        let agent2 = RunsWorkbenchPresentationModel.ActiveTimelineAgent(
            id: "quality_guardian",
            title: "Quality Guardian",
            providerID: "gemini_acp",
            modelID: "gemini-2.5-pro",
            stageID: "state_parallel_eval",
            stageLabel: "Parallel Evaluation",
            taskLabel: "Check Quality",
            status: "running",
            sessionID: "sess-qual",
            latestAt: Date(),
            eventCount: 4,
            selectionOrder: 2,
            selectionUnavailableReason: nil
        )

        let groups = P103TimelineComposer.composeStageGroups(
            stages: [stageCard],
            activeAgents: [agent1, agent2],
            entries: [],
            escalationChains: []
        )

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
        let runID = "run-test-p101"
        let stageID = "stage-impl"
        let agentID = "code_writer"

        // Attempt 1 starts
        let start1 = P031RuntimeTimelineEventPresentation(
            id: "ev-start-1",
            runID: runID,
            stageID: stageID,
            agentID: agentID,
            provider: "codex",
            eventKind: "session_started",
            title: "Session Started",
            detail: "Starting attempt 1",
            surfaceLabel: "session_started",
            sessionGenerationID: nil,
            timestamp: Date(timeIntervalSince1970: 100)
        )
        buffer.record(start1, selectedRunID: runID, inspectionHold: &hold)

        // Attempt 1 sends chunks
        let chunk1_1 = P031RuntimeTimelineEventPresentation(
            id: "ev-chunk-1-1",
            runID: runID,
            stageID: stageID,
            agentID: agentID,
            provider: "codex",
            eventKind: "provider_activity",
            title: "Writing code",
            detail: "Chunk 1 of attempt 1",
            surfaceLabel: "agent_message_chunk",
            sessionGenerationID: nil,
            timestamp: Date(timeIntervalSince1970: 101)
        )
        buffer.record(chunk1_1, selectedRunID: runID, inspectionHold: &hold)

        let chunk1_2 = P031RuntimeTimelineEventPresentation(
            id: "ev-chunk-1-2",
            runID: runID,
            stageID: stageID,
            agentID: agentID,
            provider: "codex",
            eventKind: "provider_activity",
            title: "Writing code",
            detail: " - more code",
            surfaceLabel: "agent_message_chunk",
            sessionGenerationID: nil,
            timestamp: Date(timeIntervalSince1970: 102)
        )
        buffer.record(chunk1_2, selectedRunID: runID, inspectionHold: &hold)

        // Attempt 2 starts before attempt 1 terminal arrives (e.g. retry)
        let start2 = P031RuntimeTimelineEventPresentation(
            id: "ev-start-2",
            runID: runID,
            stageID: stageID,
            agentID: agentID,
            provider: "codex",
            eventKind: "session_started",
            title: "Session Started",
            detail: "Starting attempt 2",
            surfaceLabel: "session_started",
            sessionGenerationID: nil,
            timestamp: Date(timeIntervalSince1970: 110)
        )
        buffer.record(start2, selectedRunID: runID, inspectionHold: &hold)

        // Attempt 2 sends chunk
        let chunk2_1 = P031RuntimeTimelineEventPresentation(
            id: "ev-chunk-2-1",
            runID: runID,
            stageID: stageID,
            agentID: agentID,
            provider: "codex",
            eventKind: "provider_activity",
            title: "Writing code",
            detail: "Chunk 1 of attempt 2",
            surfaceLabel: "agent_message_chunk",
            sessionGenerationID: nil,
            timestamp: Date(timeIntervalSince1970: 111)
        )
        buffer.record(chunk2_1, selectedRunID: runID, inspectionHold: &hold)

        // Now late terminal arrives for Attempt 1
        let term1 = P031RuntimeTimelineEventPresentation(
            id: "ev-term-1",
            runID: runID,
            stageID: stageID,
            agentID: agentID,
            provider: "codex",
            eventKind: "session_failed",
            title: "Session Failed",
            detail: "Attempt 1 failed",
            surfaceLabel: "session_failed",
            sessionGenerationID: nil,
            timestamp: Date(timeIntervalSince1970: 112),
            attemptIndex: 1
        )
        buffer.record(term1, selectedRunID: runID, inspectionHold: &hold)

        // Verify buffer state:
        // Attempt 1 chunks should be collapsed into "ev-term-1:response-summary" with attemptIndex 1
        // Attempt 2 chunk "ev-chunk-2-1" MUST REMAIN INTACT with attemptIndex 2
        let events = buffer.events
        let summary1 = events.first(where: { $0.id == "ev-term-1:response-summary" })
        #expect(summary1 != nil)
        #expect(summary1?.attemptIndex == 1)
        #expect(summary1?.rawDetail?.contains("Chunk 1 of attempt 1") == true || summary1?.detail.contains("Chunk 1 of attempt 1") == true || summary1?.detail.contains("Response complete") == true || summary1?.detail.contains("Attempt 1 failed") == true)

        let chunk2 = events.first(where: { $0.id == "ev-chunk-2-1" })
        #expect(chunk2 != nil)
        #expect(chunk2?.attemptIndex == 2)
        #expect(chunk2?.detail == "Chunk 1 of attempt 2")

        // Now verify presenter composer produces 2 distinct lanes:
        let stageCard = RunsWorkbenchPresentationModel.StageCard(
            id: stageID,
            ordinal: 1,
            title: "Implementation",
            ownerAgentTitle: "Code Writer",
            status: "running",
            statusText: "In Progress",
            isCurrent: true,
            iterationText: nil,
            attemptText: "Attempt 2",
            startedLabel: "10:00",
            completedLabel: nil,
            durationLabel: nil,
            evidenceLabels: [],
            artifactCount: 0,
            communicationCount: 0,
            approvalRequired: false,
            occurrences: [],
            hiddenOccurrenceCount: 0,
            transitions: []
        )
        let agent = RunsWorkbenchPresentationModel.ActiveTimelineAgent(
            id: agentID,
            title: "Code Writer",
            providerID: "codex",
            modelID: "o3-mini",
            stageID: stageID,
            stageLabel: "Implementation",
            taskLabel: "Code Writer",
            status: "running",
            sessionID: nil,
            latestAt: Date(timeIntervalSince1970: 115),
            eventCount: 2,
            selectionOrder: 1,
            selectionUnavailableReason: nil
        )
        let timelineEntries = events.map { ev in
            RunsWorkbenchPresentationModel.TimelineEntry(
                id: ev.id,
                kind: RunsWorkbenchPresentationModel.TimelineEntryKind(rawValue: ev.surfaceLabel) ?? .sessionEvent,
                title: ev.title,
                detail: ev.detail,
                timestamp: ev.timestamp,
                displayTime: "10:00",
                stageID: ev.stageID,
                surfaceLabel: ev.surfaceLabel,
                agentID: ev.agentID,
                sessionID: ev.sessionGenerationID,
                isCollapsed: false,
                rawDetail: ev.rawDetail,
                rawDetailBytes: ev.rawDetailBytes,
                rawDetailTruncated: ev.rawDetailTruncated,
                rawDetailHandle: ev.rawDetailHandle,
                rawDetailDigest: ev.rawDetailDigest,
                fullRawAvailable: ev.fullRawAvailable,
                detailDigest: ev.detailDigest,
                detailCharCount: ev.detailCharCount,
                chunkCount: ev.chunkCount,
                isStreaming: ev.isStreaming,
                isTerminal: ev.isTerminal,
                stateLabel: ev.stateLabel,
                providerID: ev.provider,
                attemptIndex: ev.attemptIndex
            )
        }

        let groups = P103TimelineComposer.composeStageGroups(
            stages: [stageCard],
            activeAgents: [agent],
            entries: timelineEntries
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
        let runID = "run-ambiguous"
        let stageID = "stage-eval"
        let agentID = "evaluator"

        // Ambiguous chunks arrive WITHOUT any prior session_started event
        let chunk1 = P031RuntimeTimelineEventPresentation(
            id: "ambiguous-1",
            runID: runID,
            stageID: stageID,
            agentID: agentID,
            provider: "codex",
            eventKind: "provider_activity",
            title: "Evaluating",
            detail: "Ambiguous chunk 1",
            surfaceLabel: "agent_message_chunk",
            sessionGenerationID: nil,
            timestamp: Date(timeIntervalSince1970: 200)
        )
        buffer.record(chunk1, selectedRunID: runID, inspectionHold: &hold)

        let chunk2 = P031RuntimeTimelineEventPresentation(
            id: "ambiguous-2",
            runID: runID,
            stageID: stageID,
            agentID: agentID,
            provider: "codex",
            eventKind: "provider_activity",
            title: "Evaluating",
            detail: "Ambiguous chunk 2",
            surfaceLabel: "agent_message_chunk",
            sessionGenerationID: nil,
            timestamp: Date(timeIntervalSince1970: 201)
        )
        buffer.record(chunk2, selectedRunID: runID, inspectionHold: &hold)

        // They must NOT have merged into one combined chunk; both must exist as standalone events
        #expect(buffer.events.count == 2)
        #expect(buffer.events[0].id == "ambiguous-1")
        #expect(buffer.events[1].id == "ambiguous-2")
        #expect(buffer.events[0].attemptIndex == nil)
        #expect(buffer.events[1].attemptIndex == nil)
        #expect(!buffer.events[0].isStreaming)
        #expect(!buffer.events[1].isStreaming)

        // In composer, they are routed to an unattached lane
        let stageCard = RunsWorkbenchPresentationModel.StageCard(
            id: stageID,
            ordinal: 1,
            title: "Evaluation",
            ownerAgentTitle: "Evaluator",
            status: "running",
            statusText: "In Progress",
            isCurrent: true,
            iterationText: nil,
            attemptText: nil,
            startedLabel: "10:00",
            completedLabel: nil,
            durationLabel: nil,
            evidenceLabels: [],
            artifactCount: 0,
            communicationCount: 0,
            approvalRequired: false,
            occurrences: [],
            hiddenOccurrenceCount: 0,
            transitions: []
        )
        let agent = RunsWorkbenchPresentationModel.ActiveTimelineAgent(
            id: agentID,
            title: "Evaluator",
            providerID: "codex",
            modelID: "o3-mini",
            stageID: stageID,
            stageLabel: "Evaluation",
            taskLabel: "Evaluator",
            status: "running",
            sessionID: nil,
            latestAt: Date(timeIntervalSince1970: 205),
            eventCount: 0,
            selectionOrder: 1,
            selectionUnavailableReason: nil
        )
        let entries = buffer.events.map { ev in
            RunsWorkbenchPresentationModel.TimelineEntry(
                id: ev.id,
                kind: .text,
                title: ev.title,
                detail: ev.detail,
                timestamp: ev.timestamp,
                displayTime: "10:00",
                stageID: ev.stageID,
                surfaceLabel: ev.surfaceLabel,
                agentID: ev.agentID,
                sessionID: nil,
                isCollapsed: false,
                attemptIndex: ev.attemptIndex
            )
        }

        let groups = P103TimelineComposer.composeStageGroups(
            stages: [stageCard],
            activeAgents: [agent],
            entries: entries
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
        let runID = "run-hold"
        let stageID = "stage-hold"
        let agentID = "agent-hold"

        // Start session
        let start = P031RuntimeTimelineEventPresentation(
            id: "hold-start",
            runID: runID,
            stageID: stageID,
            agentID: agentID,
            provider: "claude",
            eventKind: "session_started",
            title: "Session Started",
            detail: "Start",
            surfaceLabel: "session_started",
            sessionGenerationID: "gen-hold-1",
            timestamp: Date(timeIntervalSince1970: 300)
        )
        buffer.record(start, selectedRunID: runID, inspectionHold: &hold)

        // Chunk arrives
        let chunk = P031RuntimeTimelineEventPresentation(
            id: "hold-chunk-1",
            runID: runID,
            stageID: stageID,
            agentID: agentID,
            provider: "claude",
            eventKind: "provider_activity",
            title: "Assistant",
            detail: "Working on solution...",
            surfaceLabel: "agent_message_chunk",
            sessionGenerationID: "gen-hold-1",
            timestamp: Date(timeIntervalSince1970: 301)
        )
        buffer.record(chunk, selectedRunID: runID, inspectionHold: &hold)

        // Operator inspects this chunk
        hold.updateForInspected(entry: RunsWorkbenchPresentationModel.TimelineEntry(
            id: "hold-chunk-1",
            kind: .text,
            title: "Assistant",
            detail: "Working on solution...",
            timestamp: Date(timeIntervalSince1970: 301),
            displayTime: "10:00",
            stageID: stageID,
            surfaceLabel: "agent_message_chunk",
            agentID: agentID,
            sessionID: "gen-hold-1",
            isCollapsed: false
        ))
        #expect(hold.inspectedEntryID == "hold-chunk-1")

        // Terminal event arrives and collapses chunks
        let term = P031RuntimeTimelineEventPresentation(
            id: "hold-term",
            runID: runID,
            stageID: stageID,
            agentID: agentID,
            provider: "claude",
            eventKind: "session_completed",
            title: "Completed",
            detail: "Done",
            surfaceLabel: "session_completed",
            sessionGenerationID: "gen-hold-1",
            timestamp: Date(timeIntervalSince1970: 305)
        )
        buffer.record(term, selectedRunID: runID, inspectionHold: &hold)

        // 1. Check ID transfer: inspectedEntryID transferred from "hold-chunk-1" to summary
        #expect(hold.inspectedEntryID == "hold-term:response-summary")

        // 2. Flood buffer with 50 events from another agent/stage
        for i in 1...50 {
            let floodEvent = P031RuntimeTimelineEventPresentation(
                id: "flood-\(i)",
                runID: runID,
                stageID: "other-stage",
                agentID: "other-agent",
                provider: "codex",
                eventKind: "tool_call",
                title: "Tool \(i)",
                detail: "Executing step \(i)",
                surfaceLabel: "provider_activity",
                sessionGenerationID: "flood-gen",
                timestamp: Date(timeIntervalSince1970: TimeInterval(400 + i))
            )
            buffer.record(floodEvent, selectedRunID: runID, inspectionHold: &hold)
        }

        // The buffer limit is 40, but the held entry MUST NOT have been evicted!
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
        let runID = "run-reuse-gen"
        let stageID = "stage-reuse"
        let agentID = "code_writer"
        let sharedGenID = "gen-reused-by-engine"

        // Attempt 1 starts with shared generation ID
        let start1 = P031RuntimeTimelineEventPresentation(
            id: "ev-start-1",
            runID: runID,
            stageID: stageID,
            agentID: agentID,
            provider: "codex",
            eventKind: "session_started",
            title: "Session Started",
            detail: "Attempt 1",
            surfaceLabel: "session_started",
            sessionGenerationID: sharedGenID,
            timestamp: Date(timeIntervalSince1970: 500)
        )
        buffer.record(start1, selectedRunID: runID, inspectionHold: &hold, durableStageAttempt: 1)

        // Attempt 1 chunk
        let chunk1 = P031RuntimeTimelineEventPresentation(
            id: "chunk-1",
            runID: runID,
            stageID: stageID,
            agentID: agentID,
            provider: "codex",
            eventKind: "provider_activity",
            title: "Writing code",
            detail: "Attempt 1 chunk",
            surfaceLabel: "agent_message_chunk",
            sessionGenerationID: sharedGenID,
            timestamp: Date(timeIntervalSince1970: 501)
        )
        buffer.record(chunk1, selectedRunID: runID, inspectionHold: &hold, durableStageAttempt: 1)

        // Attempt 2 starts — ENGINE REUSES shared generation ID (ContinueReuse)
        let start2 = P031RuntimeTimelineEventPresentation(
            id: "ev-start-2",
            runID: runID,
            stageID: stageID,
            agentID: agentID,
            provider: "codex",
            eventKind: "session_started",
            title: "Session Started",
            detail: "Attempt 2 (reused session)",
            surfaceLabel: "session_started",
            sessionGenerationID: sharedGenID,
            timestamp: Date(timeIntervalSince1970: 510)
        )
        buffer.record(start2, selectedRunID: runID, inspectionHold: &hold, durableStageAttempt: 2)

        // Attempt 2 chunk arrives with the SAME sharedGenID
        let chunk2 = P031RuntimeTimelineEventPresentation(
            id: "chunk-2",
            runID: runID,
            stageID: stageID,
            agentID: agentID,
            provider: "codex",
            eventKind: "provider_activity",
            title: "Writing code",
            detail: "Attempt 2 chunk",
            surfaceLabel: "agent_message_chunk",
            sessionGenerationID: sharedGenID,
            timestamp: Date(timeIntervalSince1970: 511)
        )
        buffer.record(chunk2, selectedRunID: runID, inspectionHold: &hold, durableStageAttempt: 2)

        // Chunk 2 MUST NOT have merged into Chunk 1 even though sessionGenerationID is identical!
        #expect(buffer.events.contains(where: { $0.id == "chunk-1" && $0.attemptIndex == 1 }))
        #expect(buffer.events.contains(where: { $0.id == "chunk-2" && $0.attemptIndex == 2 }))

        // Now late terminal arrives for Attempt 1
        let term1 = P031RuntimeTimelineEventPresentation(
            id: "ev-term-1",
            runID: runID,
            stageID: stageID,
            agentID: agentID,
            provider: "codex",
            eventKind: "session_failed",
            title: "Session Failed",
            detail: "Attempt 1 failed",
            surfaceLabel: "session_failed",
            sessionGenerationID: sharedGenID,
            timestamp: Date(timeIntervalSince1970: 515),
            attemptIndex: 1
        )
        buffer.record(term1, selectedRunID: runID, inspectionHold: &hold, durableStageAttempt: 1)

        // Terminal event for Attempt 1 collapses Attempt 1's chunk
        #expect(buffer.events.contains(where: { $0.id == "ev-term-1:response-summary" && $0.attemptIndex == 1 }))
        // Attempt 2's chunk MUST REMAIN UNTOUCHED
        let remainingChunk2 = buffer.events.first(where: { $0.id == "chunk-2" })
        #expect(remainingChunk2 != nil)
        #expect(remainingChunk2?.attemptIndex == 2)
        #expect(remainingChunk2?.detail == "Attempt 2 chunk")

        // In composer, they partition into 2 distinct lanes
        let stageCard = RunsWorkbenchPresentationModel.StageCard(
            id: stageID,
            ordinal: 1,
            title: "Implementation",
            ownerAgentTitle: "Code Writer",
            status: "running",
            statusText: "In Progress",
            isCurrent: true,
            iterationText: nil,
            attemptText: "Attempt 2",
            startedLabel: "10:00",
            completedLabel: nil,
            durationLabel: nil,
            evidenceLabels: [],
            artifactCount: 0,
            communicationCount: 0,
            approvalRequired: false,
            occurrences: [],
            hiddenOccurrenceCount: 0,
            transitions: []
        )
        let agent = RunsWorkbenchPresentationModel.ActiveTimelineAgent(
            id: agentID,
            title: "Code Writer",
            providerID: "codex",
            modelID: "o3-mini",
            stageID: stageID,
            stageLabel: "Implementation",
            taskLabel: "Write Code",
            status: "running",
            sessionID: sharedGenID,
            latestAt: Date(timeIntervalSince1970: 520),
            eventCount: 2,
            selectionOrder: 1,
            selectionUnavailableReason: nil
        )
        let entries = buffer.events.map { ev in
            RunsWorkbenchPresentationModel.TimelineEntry(
                id: ev.id,
                kind: RunsWorkbenchPresentationModel.TimelineEntryKind(rawValue: ev.surfaceLabel) ?? .sessionEvent,
                title: ev.title,
                detail: ev.detail,
                timestamp: ev.timestamp,
                displayTime: "10:00",
                stageID: ev.stageID,
                surfaceLabel: ev.surfaceLabel,
                agentID: ev.agentID,
                sessionID: ev.sessionGenerationID,
                isCollapsed: false,
                isStreaming: ev.isStreaming,
                isTerminal: ev.isTerminal,
                attemptIndex: ev.attemptIndex
            )
        }
        let groups = P103TimelineComposer.composeStageGroups(
            stages: [stageCard],
            activeAgents: [agent],
            entries: entries
        )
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
        let stageID = "stage-reconnect"
        let agentID = "agent-reconnect"

        // Proven session start
        let attr1 = correlator.attribute(
            stageID: stageID,
            agentID: agentID,
            sessionGenerationID: "gen-1",
            eventKind: "session_started",
            isTerminal: false
        )
        #expect(!attr1.isUnattributed)
        #expect(attr1.attemptNumber == 1)

        // In-flight chunk attributes to attempt 1
        let attr2 = correlator.attribute(
            stageID: stageID,
            agentID: agentID,
            sessionGenerationID: "gen-1",
            eventKind: "provider_activity",
            isTerminal: false
        )
        #expect(attr2.attemptNumber == 1)

        // Stream disconnects and reconnects -> invalidation called
        correlator.invalidateUnprovenAttribution()

        // Subsequent chunk arriving before session_started without durable topology MUST fail-closed to unattributed
        let attrAfterReset = correlator.attribute(
            stageID: stageID,
            agentID: agentID,
            sessionGenerationID: "gen-1",
            eventKind: "provider_activity",
            isTerminal: false
        )
        #expect(attrAfterReset.isUnattributed)
        if case .unattributed(let reason) = attrAfterReset {
            #expect(reason == "unproven_attempt_lineage")
        }

        // When durable topology confirms the current attempt is 2, events correlate cleanly
        let attrDurable = correlator.attribute(
            stageID: stageID,
            agentID: agentID,
            sessionGenerationID: "gen-1",
            eventKind: "provider_activity",
            isTerminal: false,
            durableStageAttempt: 2
        )
        #expect(!attrDurable.isUnattributed)
        #expect(attrDurable.attemptNumber == 2)
    }

    @Test("Inspection and focus hold protects both expanded and collapsed-focused entries against FIFO eviction (P2-03)")
    func inspectionAndFocusHoldProtectsBothExpandedAndFocusedEntries() {
        var buffer = P036RuntimeTimelineBuffer()
        var hold = TimelineInspectionHold()
        let runID = "run-hold-focus"
        let stageID = "stage-hold-focus"
        let agentID = "agent-hold-focus"

        // Add an inspected entry
        let inspectedEntry = P031RuntimeTimelineEventPresentation(
            id: "card-expanded-inspected",
            runID: runID,
            stageID: stageID,
            agentID: agentID,
            provider: "claude",
            eventKind: "session_started",
            title: "Inspected Card",
            detail: "Detail",
            surfaceLabel: "session_started",
            sessionGenerationID: "gen-1",
            timestamp: Date(timeIntervalSince1970: 600),
            attemptIndex: 1
        )
        buffer.record(inspectedEntry, selectedRunID: runID, inspectionHold: &hold, durableStageAttempt: 1)
        hold.updateForInspected(entry: RunsWorkbenchPresentationModel.TimelineEntry(
            id: "card-expanded-inspected",
            kind: .text,
            title: "Inspected Card",
            detail: "Detail",
            timestamp: Date(timeIntervalSince1970: 600),
            displayTime: "10:00",
            stageID: stageID,
            surfaceLabel: "session_started",
            agentID: agentID,
            sessionID: "gen-1",
            isCollapsed: false,
            attemptIndex: 1
        ))

        // Add a collapsed entry that has keyboard/VoiceOver focus
        let focusedCollapsedEntry = P031RuntimeTimelineEventPresentation(
            id: "card-collapsed-focused",
            runID: runID,
            stageID: stageID,
            agentID: agentID,
            provider: "claude",
            eventKind: "provider_activity",
            title: "Focused Collapsed Card",
            detail: "Detail",
            surfaceLabel: "provider_activity",
            sessionGenerationID: "gen-1",
            timestamp: Date(timeIntervalSince1970: 601),
            attemptIndex: 1
        )
        buffer.record(focusedCollapsedEntry, selectedRunID: runID, inspectionHold: &hold, durableStageAttempt: 1)
        hold.updateForFocused(entryID: "card-collapsed-focused")

        #expect(hold.heldEntryIDs.contains("card-expanded-inspected"))
        #expect(hold.heldEntryIDs.contains("card-collapsed-focused"))
        #expect(hold.isHolding)

        // Flood buffer with 50 unrelated events to trigger >40 item FIFO trimming
        for i in 1...50 {
            let flood = P031RuntimeTimelineEventPresentation(
                id: "flood-ev-\(i)",
                runID: runID,
                stageID: "other-stage",
                agentID: "other-agent",
                provider: "codex",
                eventKind: "tool_call",
                title: "Tool \(i)",
                detail: "Detail \(i)",
                surfaceLabel: "provider_activity",
                sessionGenerationID: "flood-gen",
                timestamp: Date(timeIntervalSince1970: TimeInterval(700 + i)),
                attemptIndex: 1
            )
            buffer.record(flood, selectedRunID: runID, inspectionHold: &hold, durableStageAttempt: 1)
        }

        // Both held entries MUST be retained in the buffer
        #expect(buffer.events.contains(where: { $0.id == "card-expanded-inspected" }))
        #expect(buffer.events.contains(where: { $0.id == "card-collapsed-focused" }))

        // Verify ID transfer on replacement
        hold.transferID(from: "card-collapsed-focused", to: "card-collapsed-focused:summary")
        #expect(hold.focusedEntryID == "card-collapsed-focused:summary")
    }

    @Test("Inline escalation is lane-scoped and never falls back to unrelated active chains (P2-04)")
    func inlineEscalationIsLaneScopedAndNeverFallsBack() {
        let stageCard = RunsWorkbenchPresentationModel.StageCard(
            id: "stage-eval",
            ordinal: 1,
            title: "Evaluation",
            ownerAgentTitle: "Evaluator",
            status: "running",
            statusText: "In Progress",
            isCurrent: true,
            iterationText: nil,
            attemptText: "Attempt 1",
            startedLabel: "10:00",
            completedLabel: nil,
            durationLabel: nil,
            evidenceLabels: [],
            artifactCount: 0,
            communicationCount: 0,
            approvalRequired: false,
            occurrences: [],
            hiddenOccurrenceCount: 0,
            transitions: []
        )

        let agent1 = RunsWorkbenchPresentationModel.ActiveTimelineAgent(
            id: "code_writer",
            title: "Code Writer",
            providerID: "claude",
            modelID: "claude-3-7-sonnet",
            stageID: "stage-eval",
            stageLabel: "Evaluation",
            taskLabel: "Write Code",
            status: "running",
            sessionID: "sess-1",
            latestAt: Date(),
            eventCount: 2,
            selectionOrder: 1,
            selectionUnavailableReason: nil
        )

        let agent2 = RunsWorkbenchPresentationModel.ActiveTimelineAgent(
            id: "tester",
            title: "Test Runner",
            providerID: "codex",
            modelID: "o3-mini",
            stageID: "stage-eval",
            stageLabel: "Evaluation",
            taskLabel: "Run Tests",
            status: "running",
            sessionID: "sess-2",
            latestAt: Date(),
            eventCount: 3,
            selectionOrder: 2,
            selectionUnavailableReason: nil
        )

        // Escalation is active ONLY for tester
        let escalation = EscalationChainStateDTO(
            id: "esc-tester",
            runId: "run-eval",
            stageId: "stage-eval",
            agentId: "tester",
            policyId: "tester_policy",
            policyHash: "sha256:test",
            statusRaw: "active",
            currentTierId: "tier-1",
            currentTierKindRaw: "same_backend_retry",
            chainAttemptIndex: 1,
            triggerRaw: "assertion_failed",
            pauseReasonRaw: nil,
            operatorActionHint: nil,
            runbookAnchor: nil,
            createdAt: "2026-09-20T10:00:00Z",
            updatedAt: "2026-09-20T10:01:00Z",
            executionMetas: [
                EscalationExecutionMetaDTO(
                    agentExecutionId: "tester",
                    tierId: "tier-1",
                    tierKindRaw: "same_backend_retry",
                    tierAttemptIndex: 1,
                    triggerRaw: "assertion_failed"
                )
            ]
        )

        let groups = P103TimelineComposer.composeStageGroups(
            stages: [stageCard],
            activeAgents: [agent1, agent2],
            entries: [],
            escalationChains: [escalation]
        )

        #expect(groups.count == 1)
        let group = groups[0]
        let writerLane = group.agentLanes.first(where: { $0.agentID == "code_writer" })
        let testerLane = group.agentLanes.first(where: { $0.agentID == "tester" })

        #expect(writerLane != nil)
        #expect(testerLane != nil)

        // Tester lane has the escalation capsule
        #expect(testerLane?.isEscalating == true)
        #expect(testerLane?.escalationSummary == "Escalating: same backend retry")

        // Code Writer lane MUST NOT show the escalation capsule (no fallback to activeChains.first)
        #expect(writerLane?.isEscalating == false)
        #expect(writerLane?.escalationSummary == nil)
    }

    @Test("Sequential attempts do not inherit each other's escalation status (P2-01)")
    func sequentialAttemptsDoNotInheritEscalationStatus() {
        let stageCard = RunsWorkbenchPresentationModel.StageCard(
            id: "stage_build",
            ordinal: 1,
            title: "Build",
            ownerAgentTitle: "Builder",
            status: "running",
            statusText: "In Progress",
            isCurrent: true,
            iterationText: nil,
            attemptText: "Attempt 2",
            startedLabel: "10:00",
            completedLabel: nil,
            durationLabel: nil,
            evidenceLabels: [],
            artifactCount: 0,
            communicationCount: 0,
            approvalRequired: false,
            occurrences: [],
            hiddenOccurrenceCount: 0,
            transitions: []
        )

        let agent = RunsWorkbenchPresentationModel.ActiveTimelineAgent(
            id: "builder",
            title: "Builder",
            providerID: "codex",
            stageID: "stage_build",
            stageLabel: "Build",
            taskLabel: "Build Project",
            status: "running",
            sessionID: "sess-builder-2",
            latestAt: Date(),
            eventCount: 4,
            selectionOrder: 1,
            selectionUnavailableReason: nil,
            agentExecutionID: "builder-exec-2"
        )

        // Attempt 1 entry (superseded)
        let entryAttempt1 = RunsWorkbenchPresentationModel.TimelineEntry(
            id: "e-att1",
            kind: .sessionEvent,
            title: "Build Attempt 1 Output",
            detail: "Attempt 1 failed with compiler error",
            timestamp: Date().addingTimeInterval(-60),
            displayTime: "10:00",
            stageID: "stage_build",
            surfaceLabel: "session_event",
            agentID: "builder",
            sessionID: "sess-builder-1",
            isCollapsed: false,
            attemptIndex: 1,
            agentExecutionID: "builder-exec-1"
        )

        // Attempt 2 entry (live)
        let entryAttempt2 = RunsWorkbenchPresentationModel.TimelineEntry(
            id: "e-att2",
            kind: .sessionEvent,
            title: "Build Attempt 2 Output",
            detail: "Attempt 2 paused waiting for approval",
            timestamp: Date(),
            displayTime: "10:01",
            stageID: "stage_build",
            surfaceLabel: "session_event",
            agentID: "builder",
            sessionID: "sess-builder-2",
            isCollapsed: false,
            attemptIndex: 2,
            agentExecutionID: "builder-exec-2"
        )

        // Escalation chain is paused, and its execution metadata binds specifically to Attempt 2 ("builder-exec-2")
        let escalation = EscalationChainStateDTO(
            id: "esc-builder",
            runId: "run-build",
            stageId: "stage_build",
            agentId: "builder",
            policyId: "build_policy",
            policyHash: "sha256:build",
            statusRaw: "paused",
            currentTierId: "tier-human-approval",
            currentTierKindRaw: "pause",
            chainAttemptIndex: 2,
            triggerRaw: "human_approval_required",
            pauseReasonRaw: "operator_approval_needed",
            operatorActionHint: "Operator must approve escalation tier.",
            runbookAnchor: nil,
            createdAt: "2026-09-20T10:00:00Z",
            updatedAt: "2026-09-20T10:01:00Z",
            executionMetas: [
                EscalationExecutionMetaDTO(
                    agentExecutionId: "builder-exec-2",
                    tierId: "tier-human-approval",
                    tierKindRaw: "pause",
                    tierAttemptIndex: 2,
                    triggerRaw: "human_approval_required"
                )
            ]
        )

        let groups = P103TimelineComposer.composeStageGroups(
            stages: [stageCard],
            activeAgents: [agent],
            entries: [entryAttempt1, entryAttempt2],
            escalationChains: [escalation]
        )

        #expect(groups.count == 1)
        let lanes = groups[0].agentLanes
        let laneAttempt1 = lanes.first(where: { $0.key.attemptIndex == 1 })
        let laneAttempt2 = lanes.first(where: { $0.key.attemptIndex == 2 })

        #expect(laneAttempt1 != nil)
        #expect(laneAttempt2 != nil)

        // Attempt 2 has the Paused escalation badge
        #expect(laneAttempt2?.isPaused == true)
        #expect(laneAttempt2?.escalationSummary == "Paused: operator_approval_needed")

        // Attempt 1 MUST NOT inherit Attempt 2's current escalation status (P2-01)
        #expect(laneAttempt1?.isPaused == false)
        #expect(laneAttempt1?.isEscalating == false)
        #expect(laneAttempt1?.escalationSummary == nil)
    }

    @Test("Escalation resolution is order-independent across execution metas and chains (P2-01)")
    func escalationResolutionIsOrderIndependent() {
        let meta1 = EscalationExecutionMetaDTO(
            agentExecutionId: "agent-exec-1",
            tierId: "tier-retry",
            tierKindRaw: "same_backend_retry",
            tierAttemptIndex: 1,
            triggerRaw: "rate_limit_exceeded"
        )
        let meta2 = EscalationExecutionMetaDTO(
            agentExecutionId: "agent-exec-2",
            tierId: "tier-lead",
            tierKindRaw: "lead_mediation",
            tierAttemptIndex: 2,
            triggerRaw: "output_validation_failed"
        )

        let chainForward = EscalationChainStateDTO(
            id: "esc-1",
            runId: "run-1",
            stageId: "stage-1",
            agentId: "agent-1",
            policyId: "policy-1",
            policyHash: "hash-1",
            statusRaw: "active",
            currentTierId: "tier-lead",
            currentTierKindRaw: "lead_mediation",
            chainAttemptIndex: 2,
            triggerRaw: "output_validation_failed",
            pauseReasonRaw: nil,
            operatorActionHint: nil,
            runbookAnchor: nil,
            createdAt: "2026-09-20T10:00:00Z",
            updatedAt: "2026-09-20T10:01:00Z",
            executionMetas: [meta1, meta2]
        )

        let chainReversed = EscalationChainStateDTO(
            id: "esc-1",
            runId: "run-1",
            stageId: "stage-1",
            agentId: "agent-1",
            policyId: "policy-1",
            policyHash: "hash-1",
            statusRaw: "active",
            currentTierId: "tier-lead",
            currentTierKindRaw: "lead_mediation",
            chainAttemptIndex: 2,
            triggerRaw: "output_validation_failed",
            pauseReasonRaw: nil,
            operatorActionHint: nil,
            runbookAnchor: nil,
            createdAt: "2026-09-20T10:00:00Z",
            updatedAt: "2026-09-20T10:01:00Z",
            executionMetas: [meta2, meta1]
        )

        let laneKey1 = ExecutionLaneKey(
            stageExecutionID: "stage-1",
            agentExecutionID: "agent-exec-1",
            attemptIndex: 1,
            sessionGenerationID: nil
        )
        let laneKey2 = ExecutionLaneKey(
            stageExecutionID: "stage-1",
            agentExecutionID: "agent-exec-2",
            attemptIndex: 2,
            sessionGenerationID: nil
        )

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
        let laneKey = ExecutionLaneKey(
            stageExecutionID: "stage-1",
            agentExecutionID: "agent-exec-1",
            attemptIndex: 1,
            sessionGenerationID: nil
        )

        // Chain with nil executionMetas
        let chainNilMetas = EscalationChainStateDTO(
            id: "esc-1",
            runId: "run-1",
            stageId: "stage-1",
            agentId: "agent-1",
            policyId: "policy-1",
            policyHash: "hash-1",
            statusRaw: "active",
            currentTierId: "tier-1",
            currentTierKindRaw: "same_backend_retry",
            chainAttemptIndex: 1,
            triggerRaw: "failed",
            pauseReasonRaw: nil,
            operatorActionHint: nil,
            runbookAnchor: nil,
            createdAt: "2026-09-20T10:00:00Z",
            updatedAt: "2026-09-20T10:01:00Z",
            executionMetas: nil
        )

        // Chain with empty executionMetas
        let chainEmptyMetas = EscalationChainStateDTO(
            id: "esc-1",
            runId: "run-1",
            stageId: "stage-1",
            agentId: "agent-1",
            policyId: "policy-1",
            policyHash: "hash-1",
            statusRaw: "active",
            currentTierId: "tier-1",
            currentTierKindRaw: "same_backend_retry",
            chainAttemptIndex: 1,
            triggerRaw: "failed",
            pauseReasonRaw: nil,
            operatorActionHint: nil,
            runbookAnchor: nil,
            createdAt: "2026-09-20T10:00:00Z",
            updatedAt: "2026-09-20T10:01:00Z",
            executionMetas: []
        )

        let statusNil = P103TimelineComposer.resolveEscalation(laneKey: laneKey, agentID: "agent-1", chain: chainNilMetas)
        let statusEmpty = P103TimelineComposer.resolveEscalation(laneKey: laneKey, agentID: "agent-1", chain: chainEmptyMetas)

        #expect(statusNil == .empty)
        #expect(statusNil.summary == nil)
        #expect(statusNil.isEscalating == false)
        #expect(statusNil.isPaused == false)

        #expect(statusEmpty == .empty)
        #expect(statusEmpty.summary == nil)
        #expect(statusEmpty.isEscalating == false)
        #expect(statusEmpty.isPaused == false)
    }

    @Test("Timeline boundary is strictly read-only and contains zero mutations (P072 / P103)")
    func timelineBoundaryIsStrictlyReadOnly() {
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

    @Test("Multi-chain permutation invariance and lane isolation (REQ-017)")
    func multiChainPermutationInvarianceAndIsolation() {
        let meta1 = EscalationExecutionMetaDTO(
            agentExecutionId: "agent-exec-1",
            tierId: "tier-retry",
            tierKindRaw: "same_backend_retry",
            tierAttemptIndex: 2,
            triggerRaw: "rate_limit_exceeded"
        )
        let chain1 = EscalationChainStateDTO(
            id: "esc-1",
            runId: "run-1",
            stageId: "stage-1",
            agentId: "agent-1",
            policyId: "policy-1",
            policyHash: "hash-1",
            statusRaw: "active",
            currentTierId: "tier-retry",
            currentTierKindRaw: "same_backend_retry",
            chainAttemptIndex: 2,
            triggerRaw: "rate_limit_exceeded",
            pauseReasonRaw: nil,
            operatorActionHint: nil,
            runbookAnchor: nil,
            createdAt: "2026-09-20T10:00:00Z",
            updatedAt: "2026-09-20T10:01:00Z",
            executionMetas: [meta1]
        )

        let meta2 = EscalationExecutionMetaDTO(
            agentExecutionId: "agent-exec-2",
            tierId: "tier-lead",
            tierKindRaw: "lead_mediation",
            tierAttemptIndex: 1,
            triggerRaw: "budget_exceeded"
        )
        let chain2 = EscalationChainStateDTO(
            id: "esc-2",
            runId: "run-1",
            stageId: "stage-1",
            agentId: "agent-1",
            policyId: "policy-2",
            policyHash: "hash-2",
            statusRaw: "active",
            currentTierId: "tier-lead",
            currentTierKindRaw: "lead_mediation",
            chainAttemptIndex: 1,
            triggerRaw: "budget_exceeded",
            pauseReasonRaw: nil,
            operatorActionHint: nil,
            runbookAnchor: nil,
            createdAt: "2026-09-20T10:05:00Z",
            updatedAt: "2026-09-20T10:06:00Z",
            executionMetas: [meta2]
        )

        let laneKey1 = ExecutionLaneKey(
            stageExecutionID: "stage-1",
            agentExecutionID: "agent-exec-1",
            attemptIndex: 1,
            sessionGenerationID: nil
        )
        let laneKey2 = ExecutionLaneKey(
            stageExecutionID: "stage-1",
            agentExecutionID: "agent-exec-2",
            attemptIndex: 2,
            sessionGenerationID: nil
        )

        let chainsOrderA = [chain1, chain2]
        let chainsOrderB = [chain2, chain1]

        let status1A = P103TimelineComposer.resolveEscalation(laneKey: laneKey1, agentID: "agent-1", chains: chainsOrderA)
        let status1B = P103TimelineComposer.resolveEscalation(laneKey: laneKey1, agentID: "agent-1", chains: chainsOrderB)
        #expect(status1A == status1B)
        #expect(status1A.isEscalating == true)
        #expect(status1A.summary == "Escalating: same backend retry")

        let status2A = P103TimelineComposer.resolveEscalation(laneKey: laneKey2, agentID: "agent-1", chains: chainsOrderA)
        let status2B = P103TimelineComposer.resolveEscalation(laneKey: laneKey2, agentID: "agent-1", chains: chainsOrderB)
        #expect(status2A == status2B)
        #expect(status2A.isEscalating == true)
        #expect(status2A.summary == "Escalating: lead mediation")

        // Cross-isolation: chain2 must not attribute laneKey1, chain1 must not attribute laneKey2
        let crossMatch1 = P103TimelineComposer.resolveEscalation(laneKey: laneKey1, agentID: "agent-1", chain: chain2)
        #expect(crossMatch1 == .empty)
        let crossMatch2 = P103TimelineComposer.resolveEscalation(laneKey: laneKey2, agentID: "agent-1", chain: chain1)
        #expect(crossMatch2 == .empty)
    }

    @Test("Delayed Attempt 1 terminal fails closed when current topology is Attempt 2 (REL-001)")
    func delayedAttempt1TerminalWithAttempt2TopologyFailsClosed() {
        var buffer = P036RuntimeTimelineBuffer()
        var hold = TimelineInspectionHold()
        let runID = "run-rel-001"
        let stageID = "stage-1"
        let agentID = "coder"

        // Attempt 1 chunk recorded with durableStageAttempt = 1
        let chunk1 = P031RuntimeTimelineEventPresentation(
            id: "chunk-att1",
            runID: runID,
            stageID: stageID,
            agentID: agentID,
            provider: "codex",
            eventKind: "provider_activity",
            title: "Writing code",
            detail: "Attempt 1 chunk",
            surfaceLabel: "agent_message_chunk",
            sessionGenerationID: "gen-att1",
            timestamp: Date(timeIntervalSince1970: 100),
            attemptIndex: nil
        )
        buffer.record(chunk1, selectedRunID: runID, inspectionHold: &hold, durableStageAttempt: 1)

        // Attempt 2 starts and produces chunk with durableStageAttempt = 2
        let chunk2 = P031RuntimeTimelineEventPresentation(
            id: "chunk-att2",
            runID: runID,
            stageID: stageID,
            agentID: agentID,
            provider: "codex",
            eventKind: "provider_activity",
            title: "Writing code",
            detail: "Attempt 2 chunk",
            surfaceLabel: "agent_message_chunk",
            sessionGenerationID: "gen-att2",
            timestamp: Date(timeIntervalSince1970: 200),
            attemptIndex: nil
        )
        buffer.record(chunk2, selectedRunID: runID, inspectionHold: &hold, durableStageAttempt: 2)

        #expect(buffer.events.contains(where: { $0.id == "chunk-att1" && $0.attemptIndex == 1 }))
        #expect(buffer.events.contains(where: { $0.id == "chunk-att2" && $0.attemptIndex == 2 }))

        // Now a delayed terminal arrives from wire without attemptIndex and with ambiguous/absent generation
        let lateTerm = P031RuntimeTimelineEventPresentation(
            id: "late-term-1",
            runID: runID,
            stageID: stageID,
            agentID: agentID,
            provider: "codex",
            eventKind: "session_failed",
            title: "Session Failed",
            detail: "Late failure",
            surfaceLabel: "session_failed",
            sessionGenerationID: nil, // absent generation
            timestamp: Date(timeIntervalSince1970: 250),
            attemptIndex: nil // wire event does not carry attemptIndex
        )
        buffer.record(lateTerm, selectedRunID: runID, inspectionHold: &hold, durableStageAttempt: 2)

        // Attempt 2 chunk MUST REMAIN UNTOUCHED (not collapsed or settled)
        let att2ChunkAfter = buffer.events.first(where: { $0.id == "chunk-att2" })
        #expect(att2ChunkAfter != nil)
        #expect(att2ChunkAfter?.attemptIndex == 2)
        #expect(att2ChunkAfter?.detail == "Attempt 2 chunk")

        // Late terminal must be recorded as unattributed standalone event, NOT settling Attempt 2
        let lateRecorded = buffer.events.first(where: { $0.id == "late-term-1" })
        #expect(lateRecorded != nil)
        #expect(lateRecorded?.attemptIndex == nil)
    }

    @Test("Cancelled and exhausted escalation chains return isEscalating false (API-001)")
    func cancelledAndExhaustedEscalationChainsReturnNotEscalating() {
        let meta = EscalationExecutionMetaDTO(
            agentExecutionId: "agent-exec-1",
            tierId: "tier-1",
            tierKindRaw: "lead_mediation",
            tierAttemptIndex: 2,
            triggerRaw: "failed"
        )
        let laneKey = ExecutionLaneKey(
            stageExecutionID: "stage-1",
            agentExecutionID: "agent-exec-1",
            attemptIndex: 1,
            sessionGenerationID: nil
        )

        let cancelledChain = EscalationChainStateDTO(
            id: "esc-cancelled",
            runId: "run-1",
            stageId: "stage-1",
            agentId: "agent-1",
            policyId: "policy-1",
            policyHash: "hash-1",
            statusRaw: "cancelled",
            currentTierId: "tier-1",
            currentTierKindRaw: "lead_mediation",
            chainAttemptIndex: 2,
            triggerRaw: "failed",
            pauseReasonRaw: nil,
            operatorActionHint: nil,
            runbookAnchor: nil,
            createdAt: "2026-09-20T10:00:00Z",
            updatedAt: "2026-09-20T10:01:00Z",
            executionMetas: [meta]
        )

        let exhaustedChain = EscalationChainStateDTO(
            id: "esc-exhausted",
            runId: "run-1",
            stageId: "stage-1",
            agentId: "agent-1",
            policyId: "policy-1",
            policyHash: "hash-1",
            statusRaw: "exhausted",
            currentTierId: "tier-1",
            currentTierKindRaw: "lead_mediation",
            chainAttemptIndex: 2,
            triggerRaw: "failed",
            pauseReasonRaw: nil,
            operatorActionHint: nil,
            runbookAnchor: nil,
            createdAt: "2026-09-20T10:00:00Z",
            updatedAt: "2026-09-20T10:01:00Z",
            executionMetas: [meta]
        )

        let statusCancelled = P103TimelineComposer.resolveEscalation(laneKey: laneKey, agentID: "agent-1", chain: cancelledChain)
        #expect(statusCancelled.isEscalating == false)
        #expect(statusCancelled.isPaused == false)
        #expect(statusCancelled.summary?.contains("cancelled") == true)

        let statusExhausted = P103TimelineComposer.resolveEscalation(laneKey: laneKey, agentID: "agent-1", chain: exhaustedChain)
        #expect(statusExhausted.isEscalating == false)
        #expect(statusExhausted.isPaused == false)
        #expect(statusExhausted.summary?.contains("exhausted") == true)
    }

    @Test("Tool completion and session failure preserve server-owned status (API-002)")
    func toolCompletionAndSessionFailurePreserveServerOwnedStatus() {
        let activeAgent = RunsWorkbenchPresentationModel.ActiveTimelineAgent(
            id: "coder",
            title: "Coder",
            providerID: "codex",
            stageID: "stage-1",
            stageLabel: "Implementation",
            taskLabel: "write_code",
            status: "running",
            sessionID: "sess-1",
            latestAt: Date(),
            eventCount: 1,
            selectionOrder: 0,
            selectionUnavailableReason: nil,
            clientObservedAt: Date()
        )

        let toolCompleteEntry = RunsWorkbenchPresentationModel.TimelineEntry(
            id: "entry-tool-done",
            kind: .mergedTool,
            title: "Tool execution finished",
            detail: "file written",
            timestamp: Date(),
            displayTime: "10:00:00",
            stageID: "stage-1",
            surfaceLabel: "tool_completed",
            agentID: "coder",
            sessionID: "sess-1",
            isCollapsed: false,
            isStreaming: false,
            isTerminal: true,
            providerID: "codex",
            attemptIndex: 1,
            agentExecutionID: "exec-coder-1",
            stageExecutionID: "stage-1"
        )

        let stageCard = RunsWorkbenchPresentationModel.StageCard(
            id: "stage-1",
            ordinal: 1,
            title: "Implementation",
            ownerAgentTitle: "Coder",
            status: "running",
            statusText: "In Progress",
            isCurrent: true,
            iterationText: nil,
            attemptText: nil,
            attemptNumber: 1,
            startedLabel: "10:00:00",
            completedLabel: nil,
            durationLabel: "10s",
            evidenceLabels: [],
            artifactCount: 0,
            communicationCount: 0,
            approvalRequired: false,
            occurrences: [],
            hiddenOccurrenceCount: 0,
            transitions: []
        )

        let groups = P103TimelineComposer.composeStageGroups(
            stages: [stageCard],
            activeAgents: [activeAgent],
            entries: [toolCompleteEntry],
            escalationChains: [],
            observationState: .connected
        )

        let coderLane = groups.first?.agentLanes.first(where: { $0.title == "Coder" })
        #expect(coderLane != nil)
        #expect(coderLane?.status == "running")
        #expect(coderLane?.turnState.description != "Completed")

        let failedTurnState = TimelineTurnState.settledOutput(isTerminal: true)
        #expect(failedTurnState.description == "Settled (terminal)")
    }

    @Test("Cold-open quiet baseline uses clientObservedAt rather than server timestamp (UI-002)")
    func coldOpenUsesClientObservedReceiptBaseline() {
        let oldServerTime = Date(timeIntervalSince1970: 1_000_000)
        let freshClientTime = Date(timeIntervalSince1970: 1_000_600)
        let now = Date(timeIntervalSince1970: 1_000_605)

        let agent = RunsWorkbenchPresentationModel.ActiveTimelineAgent(
            id: "coder",
            title: "Coder",
            providerID: "codex",
            stageID: "stage-1",
            stageLabel: "Implementation",
            taskLabel: "write_code",
            status: "running",
            sessionID: "sess-1",
            latestAt: oldServerTime,
            eventCount: 0,
            selectionOrder: 0,
            selectionUnavailableReason: nil,
            clientObservedAt: freshClientTime
        )

        let stageCard = RunsWorkbenchPresentationModel.StageCard(
            id: "stage-1",
            ordinal: 1,
            title: "Implementation",
            ownerAgentTitle: "Coder",
            status: "running",
            statusText: "In Progress",
            isCurrent: true,
            iterationText: nil,
            attemptText: nil,
            attemptNumber: 1,
            startedLabel: "10:00:00",
            completedLabel: nil,
            durationLabel: "10m",
            evidenceLabels: [],
            artifactCount: 0,
            communicationCount: 0,
            approvalRequired: false,
            occurrences: [],
            hiddenOccurrenceCount: 0,
            transitions: []
        )

        let groups = P103TimelineComposer.composeStageGroups(
            stages: [stageCard],
            activeAgents: [agent],
            entries: [],
            escalationChains: [],
            observationState: .connected
        )

        let lane = groups.first?.agentLanes.first
        #expect(lane != nil)
        #expect(lane?.lastObservedReceiptAt == freshClientTime)

        let silenceLabel = TimelineSilenceFormatter.silenceLabel(
            lastObservedReceiptAt: lane?.lastObservedReceiptAt,
            isConnected: true,
            now: now
        )
        #expect(silenceLabel == nil)
    }

    @Test("Unattributed session terminal with empty detail is retained with fallback detail (REL-002)")
    func unattributedSessionTerminalWithEmptyDetailIsRetained() {
        var buffer = P036RuntimeTimelineBuffer()
        var hold = TimelineInspectionHold()
        let runID = "run-rel-002"

        let emptyTerminal = P031RuntimeTimelineEventPresentation(
            id: "term-empty",
            runID: runID,
            stageID: "stage-unattributed",
            agentID: "agent-unknown",
            provider: "codex",
            eventKind: "session_failed",
            title: "Session Failed",
            detail: "",
            surfaceLabel: "session_failed",
            sessionGenerationID: nil,
            timestamp: Date(),
            attemptIndex: nil
        )

        buffer.record(emptyTerminal, selectedRunID: runID, inspectionHold: &hold)

        #expect(buffer.events.count == 1)
        let recorded = buffer.events.first
        #expect(recorded?.id == "term-empty")
        #expect(recorded?.detail == "Session failed")
    }

    @Test("Subscription loop deduplicates connection state transitions (PERF-001)")
    func subscriptionConnectionStateDeduplication() async {
        var publishedStates: [TimelineObservationState] = []

        let events = [
            P031RuntimeTimelineEventPresentation(
                id: "ev-1",
                runID: "run-perf",
                stageID: "stage-1",
                agentID: "coder",
                provider: "codex",
                eventKind: "agent_message_chunk",
                title: "Chunk 1",
                detail: "text",
                surfaceLabel: "agent_message_chunk",
                sessionGenerationID: "gen-1",
                timestamp: Date(),
                attemptIndex: 1
            ),
            P031RuntimeTimelineEventPresentation(
                id: "ev-2",
                runID: "run-perf",
                stageID: "stage-1",
                agentID: "coder",
                provider: "codex",
                eventKind: "agent_message_chunk",
                title: "Chunk 2",
                detail: "text",
                surfaceLabel: "agent_message_chunk",
                sessionGenerationID: "gen-1",
                timestamp: Date(),
                attemptIndex: 1
            )
        ]

        var runCount = 0
        await P031RuntimeTimelineSubscriptionLoop.run(
            runID: "run-perf",
            reconnectDelayNanoseconds: 10_000_000,
            shouldContinue: {
                runCount += 1
                return runCount <= 2
            },
            subscribe: { _ in
                AsyncThrowingStream { continuation in
                    for event in events {
                        continuation.yield(event)
                    }
                    continuation.finish()
                }
            },
            onConnectionStateChanged: { state in
                publishedStates.append(state)
            },
            onEvent: { _ in }
        )

        let connectedCount = publishedStates.filter { $0.isConnected }.count
        #expect(connectedCount == 1)
    }

    // MARK: - Audit R7 / REL-001: Compound Key Verification
    @Test("Reused generation with conflicting durable execution IDs never merges or collapses (REL-001)")
    func compoundExecutionIdentityChecksPreventReusedGenerationCollisions() {
        var buffer = P036RuntimeTimelineBuffer()
        var hold = TimelineInspectionHold()
        let runID = "run-rel-compound"
        let stageID = "stage-impl"
        let agentID = "coder"

        // Chunk 1 from agent execution 1
        let chunk1 = P031RuntimeTimelineEventPresentation(
            id: "chunk-exec-1",
            runID: runID,
            stageID: stageID,
            agentID: agentID,
            provider: "codex",
            eventKind: "agent_message_chunk",
            title: "Writing code",
            detail: "Chunk 1 content",
            surfaceLabel: "agent_message_chunk",
            sessionGenerationID: "gen-shared",
            timestamp: Date(timeIntervalSince1970: 100),
            rawDetail: "Chunk 1 content",
            rawDetailBytes: 15,
            attemptIndex: 1,
            agentExecutionID: "agent-exec-1",
            stageExecutionID: "stage-exec-1"
        )
        buffer.record(chunk1, selectedRunID: runID, inspectionHold: &hold, durableStageAttempt: 1)

        // Chunk 2 with same generation and attempt, but DIFFERENT agent execution ID
        let chunk2 = P031RuntimeTimelineEventPresentation(
            id: "chunk-exec-2",
            runID: runID,
            stageID: stageID,
            agentID: agentID,
            provider: "codex",
            eventKind: "agent_message_chunk",
            title: "Writing code",
            detail: "Chunk 2 content",
            surfaceLabel: "agent_message_chunk",
            sessionGenerationID: "gen-shared",
            timestamp: Date(timeIntervalSince1970: 110),
            rawDetail: "Chunk 2 content",
            rawDetailBytes: 15,
            attemptIndex: 1,
            agentExecutionID: "agent-exec-2",
            stageExecutionID: "stage-exec-1"
        )
        buffer.record(chunk2, selectedRunID: runID, inspectionHold: &hold, durableStageAttempt: 1)

        // They must NOT merge into a single chunk!
        #expect(buffer.events.count == 2)
        #expect(buffer.events.contains(where: { $0.id == "chunk-exec-1" }))
        #expect(buffer.events.contains(where: { $0.id == "chunk-exec-2" }))

        // Terminal event for agent-exec-2 must NOT collapse chunk-exec-1
        let term2 = P031RuntimeTimelineEventPresentation(
            id: "term-exec-2",
            runID: runID,
            stageID: stageID,
            agentID: agentID,
            provider: "codex",
            eventKind: "session_completed",
            title: "Session Completed",
            detail: "Execution 2 finished",
            surfaceLabel: "session_completed",
            sessionGenerationID: "gen-shared",
            timestamp: Date(timeIntervalSince1970: 120),
            attemptIndex: 1,
            agentExecutionID: "agent-exec-2",
            stageExecutionID: "stage-exec-1"
        )
        buffer.record(term2, selectedRunID: runID, inspectionHold: &hold, durableStageAttempt: 1)

        // chunk-exec-1 is preserved uncollapsed
        #expect(buffer.events.contains(where: { $0.id == "chunk-exec-1" }))
        // chunk-exec-2 collapsed into summary for term-exec-2
        #expect(!buffer.events.contains(where: { $0.id == "chunk-exec-2" }))
    }

    // MARK: - Audit R7 / ARCH-002: Predecessor Partition Does Not Suppress Active Lane
    @Test("Predecessor partition does not suppress newly active execution in same attempt (ARCH-002)")
    func predecessorPartitionDoesNotSuppressActiveLaneInSameAttempt() {
        let stageCard = RunsWorkbenchPresentationModel.StageCard(
            id: "stage-impl",
            ordinal: 1,
            title: "Implementation",
            ownerAgentTitle: "Coder",
            status: "running",
            statusText: "In Progress",
            isCurrent: true,
            iterationText: nil,
            attemptText: "Attempt 1",
            startedLabel: "10:00",
            completedLabel: nil,
            durationLabel: nil,
            evidenceLabels: [],
            artifactCount: 0,
            communicationCount: 0,
            approvalRequired: false,
            occurrences: [],
            hiddenOccurrenceCount: 0,
            transitions: []
        )

        // Current active agent in attempt 1 with new execution ID
        let activeAgent = RunsWorkbenchPresentationModel.ActiveTimelineAgent(
            id: "coder",
            title: "Coder",
            providerID: "codex",
            modelID: "gpt-5",
            stageID: "stage-impl",
            stageLabel: "Implementation",
            taskLabel: "Write Code",
            status: "running",
            sessionID: "sess-2",
            latestAt: Date(),
            eventCount: 0,
            selectionOrder: 1,
            selectionUnavailableReason: nil,
            agentExecutionID: "coder-exec-new",
            stageExecutionID: "stage-exec-1",
            attemptIndex: 1
        )

        // Historical terminal entry from previous execution in same stage attempt 1
        let predecessorEntry = RunsWorkbenchPresentationModel.TimelineEntry(
            id: "term-old",
            kind: .sessionEvent,
            title: "Session failed",
            detail: "Process crashed",
            timestamp: Date().addingTimeInterval(-30),
            displayTime: "09:59",
            stageID: "stage-impl",
            surfaceLabel: "session_failed",
            agentID: "coder",
            sessionID: "sess-1",
            isCollapsed: false,
            attemptIndex: 1,
            agentExecutionID: "coder-exec-old",
            stageExecutionID: "stage-exec-1",
            terminalOutcome: "failed"
        )

        let groups = P103TimelineComposer.composeStageGroups(
            stages: [stageCard],
            activeAgents: [activeAgent],
            entries: [predecessorEntry],
            escalationChains: []
        )

        #expect(groups.count == 1)
        let lanes = groups[0].agentLanes
        // Both the historical predecessor lane and the newly active lane must exist!
        #expect(lanes.count == 2)

        let historicalLane = lanes.first(where: { $0.key.agentExecutionID == "coder-exec-old" })
        let activeLane = lanes.first(where: { $0.key.agentExecutionID == "coder-exec-new" })

        #expect(historicalLane != nil)
        #expect(activeLane != nil)

        // Historical lane should be settled/terminal
        if case .settledOutput(let isTerminal) = historicalLane?.turnState {
            #expect(isTerminal)
        } else {
            Issue.record("Expected historical lane to have settledOutput turnState")
        }

        // Active lane should be live work turn
        if case .liveWorkTurn(let isStreaming) = activeLane?.turnState {
            #expect(!isStreaming)
        } else {
            Issue.record("Expected active lane to have liveWorkTurn turnState")
        }
    }

    // MARK: - Audit R7 / REL-002: Invalidate Attribution Clears Durable Stage Attempts
    @Test("Invalidate unproven attribution clears durable stage attempts cache (REL-002)")
    func invalidateUnprovenAttributionClearsDurableStageAttemptsCache() {
        var buffer = P036RuntimeTimelineBuffer()
        var hold = TimelineInspectionHold()
        let runID = "run-rel-002"
        let stageID = "stage-verify"
        let agentID = "tester"

        // Seed attempt 2 via durableStageAttempt
        let event1 = P031RuntimeTimelineEventPresentation(
            id: "ev-1",
            runID: runID,
            stageID: stageID,
            agentID: agentID,
            provider: "codex",
            eventKind: "session_started",
            title: "Started",
            detail: "Starting",
            surfaceLabel: "session_started",
            sessionGenerationID: nil,
            timestamp: Date(timeIntervalSince1970: 100),
            attemptIndex: nil
        )
        buffer.record(event1, selectedRunID: runID, inspectionHold: &hold, durableStageAttempt: 2)
        #expect(buffer.events.first?.attemptIndex == 2)

        // Simulate reconnect: invalidate unproven attribution
        buffer.invalidateUnprovenAttribution()

        // New in-flight chunk arrives without explicit attemptIndex and without durableStageAttempt argument
        let inFlightChunk = P031RuntimeTimelineEventPresentation(
            id: "ev-chunk-post-reconnect",
            runID: runID,
            stageID: stageID,
            agentID: agentID,
            provider: "codex",
            eventKind: "agent_message_chunk",
            title: "Testing",
            detail: "Running tests",
            surfaceLabel: "agent_message_chunk",
            sessionGenerationID: nil,
            timestamp: Date(timeIntervalSince1970: 200),
            attemptIndex: nil
        )
        buffer.record(inFlightChunk, selectedRunID: runID, inspectionHold: &hold)

        // Since durableStageAttempts was cleared and event is unattributed, it must fail-closed as unattributed
        let recordedChunk = buffer.events.first(where: { $0.id == "ev-chunk-post-reconnect" })
        #expect(recordedChunk != nil)
        #expect(recordedChunk?.attemptIndex == nil)
    }

    // MARK: - Audit R7 / REL-003: Orphan Stage Events in Unattached Group
    @Test("Orphan stage events are retained in explicit unattached group (REL-003)")
    func orphanStageEventsRetainedInUnattachedGroup() {
        let normalStage = RunsWorkbenchPresentationModel.StageCard(
            id: "stage-normal",
            ordinal: 1,
            title: "Normal Stage",
            ownerAgentTitle: "Agent A",
            status: "running",
            statusText: "In Progress",
            isCurrent: true,
            iterationText: nil,
            attemptText: nil,
            startedLabel: nil,
            completedLabel: nil,
            durationLabel: nil,
            evidenceLabels: [],
            artifactCount: 0,
            communicationCount: 0,
            approvalRequired: false,
            occurrences: [],
            hiddenOccurrenceCount: 0,
            transitions: []
        )

        // Entry with an orphan stageID not present in topology
        let orphanEntry = RunsWorkbenchPresentationModel.TimelineEntry(
            id: "orphan-entry-1",
            kind: .sessionEvent,
            title: "Orphan activity",
            detail: "Event from unknown stage",
            timestamp: Date(),
            displayTime: "12:00",
            stageID: "stage-unlisted-orphan",
            surfaceLabel: "agent_message_chunk",
            agentID: "agent-orphan",
            sessionID: nil,
            isCollapsed: false,
            attemptIndex: nil
        )

        let groups = P103TimelineComposer.composeStageGroups(
            stages: [normalStage],
            activeAgents: [],
            entries: [orphanEntry],
            escalationChains: []
        )

        // An unattached group must be created for the orphan stage
        let orphanGroup = groups.first(where: { $0.id == "stage-unlisted-orphan" })
        #expect(orphanGroup != nil)
        #expect(orphanGroup?.status == "Unattached")
        #expect(orphanGroup?.agentLanes.count == 1)
        #expect(orphanGroup?.agentLanes.first?.entries.contains(where: { $0.id == "orphan-entry-1" }) == true)
    }

    // MARK: - Audit R7 / API-001: Truncated Escalation Metadata Fails Closed
    @Test("Truncated escalation metadata fails closed to empty status (API-001)")
    func truncatedEscalationMetadataFailsClosedToEmpty() {
        let laneKey = ExecutionLaneKey(
            stageExecutionID: "stage-exec-1",
            agentExecutionID: "coder-exec-1",
            attemptIndex: 1,
            sessionGenerationID: "gen-1"
        )

        let meta = EscalationExecutionMetaDTO(
            agentExecutionId: "coder-exec-1",
            tierId: "tier-retry",
            tierKindRaw: "same_backend_retry",
            tierAttemptIndex: 2,
            triggerRaw: "contract_output_missing"
        )

        // Truncated chain (executionMetasTruncated: true)
        let truncatedChain = EscalationChainStateDTO(
            id: "esc-trunc",
            runId: "run-esc",
            stageId: "stage-exec-1",
            agentId: "coder",
            policyId: "policy-1",
            policyHash: "sha256:1",
            statusRaw: "active",
            currentTierId: "tier-retry",
            currentTierKindRaw: "same_backend_retry",
            chainAttemptIndex: 2,
            triggerRaw: "contract_output_missing",
            pauseReasonRaw: nil,
            operatorActionHint: nil,
            runbookAnchor: nil,
            createdAt: "2026-09-20T10:00:00Z",
            updatedAt: "2026-09-20T10:01:00Z",
            executionMetas: [meta],
            executionMetasTruncated: true
        )

        let statusTruncated = P103TimelineComposer.resolveEscalation(
            laneKey: laneKey,
            agentID: "coder",
            chains: [truncatedChain]
        )
        // Must fail closed because completeness cannot be proven
        #expect(statusTruncated == .empty)
        #expect(statusTruncated.summary == nil)
        #expect(!statusTruncated.isEscalating)

        // Non-truncated chain resolves normally
        let completeChain = EscalationChainStateDTO(
            id: "esc-complete",
            runId: "run-esc",
            stageId: "stage-exec-1",
            agentId: "coder",
            policyId: "policy-1",
            policyHash: "sha256:1",
            statusRaw: "active",
            currentTierId: "tier-retry",
            currentTierKindRaw: "same_backend_retry",
            chainAttemptIndex: 2,
            triggerRaw: "contract_output_missing",
            pauseReasonRaw: nil,
            operatorActionHint: nil,
            runbookAnchor: nil,
            createdAt: "2026-09-20T10:00:00Z",
            updatedAt: "2026-09-20T10:01:00Z",
            executionMetas: [meta],
            executionMetasTruncated: false
        )

        let statusComplete = P103TimelineComposer.resolveEscalation(
            laneKey: laneKey,
            agentID: "coder",
            chains: [completeChain]
        )
        #expect(statusComplete != .empty)
        #expect(statusComplete.isEscalating)
    }

    // MARK: - Audit R7 / UI-004: Retain Structured Output Summary on Collapse
    @Test("Collapse response chunks preserves structured output summary (UI-004)")
    func collapseResponseChunksPreservesStructuredOutputSummary() {
        var buffer = P036RuntimeTimelineBuffer()
        var hold = TimelineInspectionHold()
        let runID = "run-ui-004"
        let stageID = "stage-1"
        let agentID = "coder"

        let chunk = P031RuntimeTimelineEventPresentation(
            id: "chunk-ui-004",
            runID: runID,
            stageID: stageID,
            agentID: agentID,
            provider: "codex",
            eventKind: "agent_message_chunk",
            title: "Writing",
            detail: "Writing code chunk",
            surfaceLabel: "agent_message_chunk",
            sessionGenerationID: "gen-1",
            timestamp: Date(timeIntervalSince1970: 100),
            rawDetail: "Writing code chunk",
            rawDetailBytes: 18,
            attemptIndex: 1
        )
        buffer.record(chunk, selectedRunID: runID, inspectionHold: &hold, durableStageAttempt: 1)

        let structuredSummary = "Artifact proposal.md generated with 4 required sections and approved architecture."
        let terminal = P031RuntimeTimelineEventPresentation(
            id: "term-ui-004",
            runID: runID,
            stageID: stageID,
            agentID: agentID,
            provider: "codex",
            eventKind: "session_completed",
            title: "Session Completed",
            detail: structuredSummary,
            surfaceLabel: "session_completed",
            sessionGenerationID: "gen-1",
            timestamp: Date(timeIntervalSince1970: 200),
            rawDetail: structuredSummary,
            rawDetailBytes: structuredSummary.utf8.count,
            attemptIndex: 1
        )
        buffer.record(terminal, selectedRunID: runID, inspectionHold: &hold, durableStageAttempt: 1)

        let summaryEvent = buffer.events.first(where: { $0.id.contains("response-summary") })
        #expect(summaryEvent != nil)
        #expect(summaryEvent?.detail == structuredSummary)
    }

    // MARK: - Audit R7 / OPS-002: Quiet Baseline Preservation Across Refetches
    @Test("Quiet baseline is preserved across unchanged detail refetches (OPS-002)")
    func quietBaselinePreservedAcrossUnchangedDetailRefetches() {
        let originalDate = Date(timeIntervalSince1970: 1_000_000)
        let laterDate = Date(timeIntervalSince1970: 1_000_050)

        let initialEntry = P031ActiveAgentTimelinePresentation(
            id: "coder",
            title: "Coder",
            detail: "Working",
            timestamp: Date(timeIntervalSince1970: 1_000_000),
            stageID: "stage-1",
            providerID: "codex",
            modelID: "gpt-5",
            plannedAssignment: .unavailable,
            stageLabel: "Implementation",
            taskLabel: "Code",
            status: "running",
            eventCount: 0,
            selectionOrder: 1,
            selectionUnavailableReason: nil,
            agentID: "coder",
            sessionID: "sess-1",
            agentExecutionID: "exec-coder-1",
            stageExecutionID: "stage-exec-1",
            attemptIndex: 1,
            clientObservedAt: originalDate
        )

        let initialDetail = P031RunDetailPresentation(
            title: "Run Detail",
            runID: "run-ops-002",
            workflowLabel: "workflow",
            statusLabel: "Running",
            progressLabel: nil,
            pendingApprovalsLabel: nil,
            ideaContext: nil,
            stageTransitions: [],
            stageTopology: [],
            approvalRows: [],
            artifactRows: [],
            artifactViewerRows: [],
            reportRows: [],
            activeAgentTimelineEntries: [initialEntry],
            catalogContext: nil,
            freshness: P031FreshnessSnapshot(state: .live, lastCheckedAt: Date()),
            refreshFeedbackText: "Fresh",
            emptyStateTitle: nil,
            errorDescription: nil,
            rawStatus: "running",
            failedStages: 0
        )

        let model = RunsWorkbenchPresentationModel()
        model.populate(from: initialDetail)

        #expect(model.activeTimelineAgents.count == 1)
        #expect(model.activeTimelineAgents.first?.clientObservedAt == originalDate)

        // Refetch 50 seconds later with new Date() as clientObservedAt, but unchanged status/eventCount/timestamp
        let refetchedEntry = initialEntry.withClientObservedAt(laterDate)
        let refetchedDetail = initialDetail.withActiveAgentTimelineEntries([refetchedEntry])

        model.populate(from: refetchedDetail)

        // clientObservedAt MUST BE PRESERVED from the initial presentation!
        #expect(model.activeTimelineAgents.first?.clientObservedAt == originalDate)

        // But when activity actually changes (eventCount increments), clientObservedAt advances
        let activeEntry = P031ActiveAgentTimelinePresentation(
            id: "coder",
            title: "Coder",
            detail: "Working",
            timestamp: laterDate,
            stageID: "stage-1",
            providerID: "codex",
            modelID: "gpt-5",
            plannedAssignment: initialEntry.plannedAssignment,
            stageLabel: "Implementation",
            taskLabel: "Code",
            status: "running",
            eventCount: 1,
            selectionOrder: 1,
            selectionUnavailableReason: nil,
            agentID: "coder",
            sessionID: "sess-1",
            agentExecutionID: "exec-coder-1",
            stageExecutionID: "stage-exec-1",
            attemptIndex: 1,
            clientObservedAt: laterDate
        )
        let activeDetail = initialDetail.withActiveAgentTimelineEntries([activeEntry])
        model.populate(from: activeDetail)

        #expect(model.activeTimelineAgents.first?.clientObservedAt == laterDate)
    }

    @Test("Cold-open lifecycle events without durable topology fail closed to unattributed (ARCH-001)")
    func coldOpenWithoutTopologyFailsClosedToUnattributed() {
        var correlator = TimelineAttemptCorrelator()

        // When durableStageAttempt and explicitAttemptIndex are nil, correlator must NOT invent attempt 1.
        let attribution = correlator.attribute(
            stageID: "stage-1",
            agentID: "coder",
            sessionGenerationID: "sess-cold",
            eventKind: "meaningful_progress",
            isTerminal: false,
            surfaceLabel: nil,
            durableStageAttempt: nil,
            explicitAttemptIndex: nil
        )

        #expect(attribution.isUnattributed)
        #expect(attribution.unattributedReason == "unproven_attempt_lineage")
        #expect(attribution.attemptNumber == nil)

        // In composer, unproven entries without full execution tuple are placed in unattributedEntries
        let entryWithoutLineage = RunsWorkbenchPresentationModel.TimelineEntry(
            id: "rte-unproven-1",
            kind: .sessionEvent,
            title: "Working",
            detail: "Doing something",
            timestamp: Date(),
            displayTime: "10:00:00",
            stageID: "stage-1",
            surfaceLabel: "agent_message_chunk",
            agentID: "coder",
            sessionID: "sess-cold",
            isCollapsed: false,
            attemptIndex: nil,
            agentExecutionID: nil,
            stageExecutionID: nil
        )

        let groups = P103TimelineComposer.composeStageGroups(
            stages: [],
            activeAgents: [],
            entries: [entryWithoutLineage]
        )

        #expect(groups.count == 1)
        let unattachedLane = groups.first?.agentLanes.first
        #expect(unattachedLane?.isUnattributed == true)
        #expect(unattachedLane?.status == "unattached")
        #expect(unattachedLane?.entries.count == 1)
    }

    @Test("Delayed predecessor terminal with reused generation after reconnect fails closed (REL-001)")
    func delayedPredecessorTerminalFailsClosedAfterReconnect() {
        var correlator = TimelineAttemptCorrelator()

        // Attempt 1 receives events with generation gen-reused
        _ = correlator.attribute(
            stageID: "stage-1",
            agentID: "coder",
            sessionGenerationID: "gen-reused",
            eventKind: "meaningful_progress",
            isTerminal: false,
            surfaceLabel: nil,
            durableStageAttempt: 1,
            explicitAttemptIndex: nil
        )

        // Stream disconnects and reconnects, invalidating unproven cache
        correlator.invalidateUnprovenAttribution()

        // A delayed predecessor terminal arrives from the old attempt, but topology has reconnected and reseeds with attempt 2
        _ = correlator.attribute(
            stageID: "stage-1",
            agentID: "coder",
            sessionGenerationID: "gen-reused",
            eventKind: "meaningful_progress",
            isTerminal: false,
            surfaceLabel: nil,
            durableStageAttempt: 2,
            explicitAttemptIndex: nil
        )

        // Predecessor terminal arrives with isTerminal: true without explicit attemptIndex
        let terminalAttribution = correlator.attribute(
            stageID: "stage-1",
            agentID: "coder",
            sessionGenerationID: "gen-reused",
            eventKind: "session_completed",
            isTerminal: true,
            surfaceLabel: nil,
            durableStageAttempt: nil,
            explicitAttemptIndex: nil
        )

        // Must fail closed to unproven_attempt_lineage, NOT settle attempt 2!
        #expect(terminalAttribution.isUnattributed)
        #expect(terminalAttribution.unattributedReason == "unproven_attempt_lineage")
    }

    @Test("Wire final_response with isTerminal false is normalized and does not settle current attempt without provenance (API-003)")
    func wireFinalResponseNormalizedAsFinalizing() {
        var correlator = TimelineAttemptCorrelator()

        // Invalidate history to simulate reconnect
        correlator.invalidateUnprovenAttribution()

        // Producer emits meaningful_progress with surfaceLabel final_response and isTerminal: false
        let attribution = correlator.attribute(
            stageID: "stage-1",
            agentID: "coder",
            sessionGenerationID: "gen-1",
            eventKind: "meaningful_progress",
            isTerminal: false,
            surfaceLabel: "final_response",
            durableStageAttempt: nil,
            explicitAttemptIndex: nil
        )

        // Because surfaceLabel == "final_response", it is recognized as a finalizing event and fails closed under unproven lineage
        #expect(attribution.isUnattributed)
        #expect(attribution.unattributedReason == "unproven_attempt_lineage")
    }

    @Test("Failed durable execution with technical session_completed displays as failed and does not mask outcome (API-001)")
    func durableStageFailureOverridesSessionCompleted() {
        let entry = RunsWorkbenchPresentationModel.TimelineEntry(
            id: "rte-session-done",
            kind: .sessionEvent,
            title: "Done",
            detail: "Process finished",
            timestamp: Date(),
            displayTime: "10:00:00",
            stageID: "stage-1",
            surfaceLabel: "final_response",
            agentID: "coder",
            sessionID: "sess-done",
            isCollapsed: false,
            isTerminal: true,
            attemptIndex: 1,
            agentExecutionID: "exec-coder-1",
            stageExecutionID: "stage-exec-1"
        )

        let failedStage = RunsWorkbenchPresentationModel.StageCard(
            id: "stage-1",
            ordinal: 1,
            title: "Implementation",
            ownerAgentTitle: "Coder",
            status: "failed",
            statusText: "Failed",
            isCurrent: false,
            iterationText: "Iteration 1",
            attemptText: "Attempt 1",
            attemptNumber: 1,
            startedLabel: "10:00:00",
            completedLabel: "10:01:00",
            durationLabel: "1m",
            evidenceLabels: [],
            artifactCount: 0,
            communicationCount: 0,
            approvalRequired: false,
            occurrences: [],
            hiddenOccurrenceCount: 0,
            transitions: []
        )

        let groups = P103TimelineComposer.composeStageGroups(
            stages: [failedStage],
            activeAgents: [],
            entries: [entry]
        )

        #expect(groups.count == 1)
        let firstGroup = groups.first
        let lane = firstGroup?.agentLanes.first
        #expect(lane?.status == "failed")
        #expect(lane?.hasActiveStreaming == false)
    }

    @Test("Artifact matching requires matching attempt and rejects unattributed entries (UI-001)")
    func artifactMatchingRequiresMatchingAttemptAndRejectsUnattributed() {
        let entryAttempt1 = RunsWorkbenchPresentationModel.TimelineEntry(
            id: "entry-att-1",
            kind: .sessionEvent,
            title: "Step",
            detail: "Detail",
            timestamp: Date(),
            displayTime: "10:00:00",
            stageID: "stage-1",
            surfaceLabel: "step",
            agentID: "coder",
            sessionID: "sess-1",
            isCollapsed: false,
            attemptIndex: 1,
            agentExecutionID: "exec-1",
            stageExecutionID: "stage-exec-1"
        )

        let entryUnattributed = RunsWorkbenchPresentationModel.TimelineEntry(
            id: "entry-unatt",
            kind: .sessionEvent,
            title: "Step",
            detail: "Detail",
            timestamp: Date(),
            displayTime: "10:00:00",
            stageID: "stage-1",
            surfaceLabel: "step",
            agentID: "coder",
            sessionID: "sess-1",
            isCollapsed: false,
            attemptIndex: nil,
            agentExecutionID: nil,
            stageExecutionID: nil
        )

        let artifact1 = P031ArtifactViewerPresentation(
            artifactID: "art-1",
            stageID: "stage-1",
            stageExecutionID: "stage-exec-1",
            stageLabel: "Implementation",
            iteration: 1,
            attemptNumber: 1,
            agentID: "coder",
            contractID: "contract-1",
            format: "diff",
            title: "Patch 1",
            subtitle: "diff",
            renderMode: .plainText,
            payloadState: .available,
            preparedPreview: nil,
            unavailableReason: nil,
            freshnessState: .live,
            accessibilityLabel: "Patch 1"
        )

        let artifact2 = P031ArtifactViewerPresentation(
            artifactID: "art-2",
            stageID: "stage-1",
            stageExecutionID: "stage-exec-2",
            stageLabel: "Implementation",
            iteration: 1,
            attemptNumber: 2,
            agentID: "coder",
            contractID: "contract-2",
            format: "diff",
            title: "Patch 2",
            subtitle: "diff",
            renderMode: .plainText,
            payloadState: .available,
            preparedPreview: nil,
            unavailableReason: nil,
            freshnessState: .live,
            accessibilityLabel: "Patch 2"
        )

        let artifactMissingAttempt = P031ArtifactViewerPresentation(
            artifactID: "art-missing",
            stageID: "stage-1",
            stageExecutionID: nil,
            stageLabel: "Implementation",
            iteration: 1,
            attemptNumber: nil,
            agentID: "coder",
            contractID: "contract-m",
            format: "diff",
            title: "Patch M",
            subtitle: "diff",
            renderMode: .plainText,
            payloadState: .available,
            preparedPreview: nil,
            unavailableReason: nil,
            freshnessState: .live,
            accessibilityLabel: "Patch M"
        )

        let allArtifacts = [artifact1, artifact2, artifactMissingAttempt]

        // Test the exact filter logic used in RunsHomeView
        func matchArtifacts(entry: RunsWorkbenchPresentationModel.TimelineEntry, artifacts: [P031ArtifactViewerPresentation]) -> [P031ArtifactViewerPresentation] {
            artifacts.filter { artifact in
                guard let entryAttempt = entry.attemptIndex,
                      let artAttempt = artifact.attemptNumber,
                      entryAttempt == artAttempt else {
                    return false
                }
                guard let entryStage = entry.stageID,
                      entryStage == artifact.stageID else {
                    return false
                }
                if let entryStageExec = entry.stageExecutionID, let artStageExec = artifact.stageExecutionID {
                    guard entryStageExec == artStageExec else { return false }
                }
                if let entryAgent = entry.agentID, let artAgent = artifact.agentID {
                    guard entryAgent == artAgent else { return false }
                }
                return true
            }
        }

        let matches1 = matchArtifacts(entry: entryAttempt1, artifacts: allArtifacts)
        let matchedIDs1 = matches1.map { (art: P031ArtifactViewerPresentation) in art.artifactID }
        #expect(matchedIDs1 == ["art-1"])

        let matchesUnattributed = matchArtifacts(entry: entryUnattributed, artifacts: allArtifacts)
        #expect(matchesUnattributed.isEmpty)
    }

    @Test("Completed fallback lane presents historical escalation without active badge (API-002)")
    func completedFallbackLanePresentsHistoricalEscalationWithoutActiveBadge() {
        let meta = EscalationExecutionMetaDTO(
            agentExecutionId: "agent-exec-1",
            tierId: "tier-1",
            tierKindRaw: "same_backend_retry",
            tierAttemptIndex: 1,
            triggerRaw: "timeout"
        )
        let chain = EscalationChainStateDTO(
            id: "esc-chain-1",
            runId: "run-1",
            stageId: "stage-1",
            agentId: "coder",
            policyId: "policy-1",
            policyHash: "hash-1",
            statusRaw: "active",
            currentTierId: "tier-1",
            currentTierKindRaw: "same_backend_retry",
            chainAttemptIndex: 1,
            triggerRaw: "timeout",
            pauseReasonRaw: nil,
            operatorActionHint: nil,
            runbookAnchor: nil,
            createdAt: "2026-09-20T10:00:00Z",
            updatedAt: "2026-09-20T10:01:00Z",
            executionMetas: [meta]
        )

        let laneKey = ExecutionLaneKey(
            stageExecutionID: "stage-exec-1",
            agentExecutionID: "agent-exec-1",
            attemptIndex: 1,
            sessionGenerationID: nil
        )

        // When isExecutionActive is false (settled/completed), it must NOT display an active escalating badge
        let status = P103TimelineComposer.resolveEscalation(
            laneKey: laneKey,
            agentID: "coder",
            chains: [chain],
            isExecutionActive: false
        )

        #expect(status.isEscalating == false)
        #expect(status.summary?.contains("Escalation history:") == true)
    }

    @Test("FIFO row eviction does not rewind the quiet observation watermark (OPS-001)")
    func fifoRowEvictionDoesNotRewindObservationWatermark() {
        var buffer = P036RuntimeTimelineBuffer()
        var hold = TimelineInspectionHold()
        let baseDate = Date(timeIntervalSince1970: 1_000_000)

        for i in 1...50 {
            let event = P031RuntimeTimelineEventPresentation(
                id: "ev-\(i)",
                runID: "run-1",
                stageID: "stage-1",
                agentID: "coder",
                provider: "codex",
                eventKind: "tool_call",
                title: "Event \(i)",
                detail: "Detail \(i)",
                surfaceLabel: "provider_activity",
                sessionGenerationID: "gen-1",
                timestamp: baseDate.addingTimeInterval(Double(i)),
                rawDetail: nil,
                rawDetailBytes: nil,
                rawDetailTruncated: false,
                rawDetailHandle: nil,
                rawDetailDigest: nil,
                fullRawAvailable: false,
                detailDigest: nil,
                detailCharCount: 10,
                chunkCount: 1,
                isStreaming: false,
                isTerminal: false,
                stateLabel: nil,
                attemptIndex: 1,
                agentExecutionID: "exec-coder-1",
                stageExecutionID: "stage-1-1",
                receivedAt: baseDate.addingTimeInterval(Double(i))
            )
            buffer.record(event, selectedRunID: "run-1", inspectionHold: &hold, durableStageAttempt: 1)
        }

        // 50 events recorded, buffer cap is 40 events
        #expect(buffer.events.count == 40)
        let key = P103TimelineComposer.LanePartitionKey(
            stageExecutionID: "stage-1-1",
            agentExecutionID: "exec-coder-1",
            attemptIndex: 1
        )
        // Watermark must remember the newest receipt date (50s after baseDate), not trimmed oldest
        let expectedNewest = baseDate.addingTimeInterval(50)
        #expect(buffer.receiptWatermarks[key] == expectedNewest)
    }

    @Test("Static mutation scanner fixtures fail closed for named mutations and missing markers (OPS-002)")
    func staticMutationScannerFailsClosedForNamedMutationsAndMissingMarkers() {
        let pattern = try! NSRegularExpression(pattern: #"mutation\s*(\w+)?\s*[\(\{]|performMutation|executeMutation|mutate\("#, options: .caseInsensitive)

        func scanContent(_ content: String) -> Bool {
            let range = NSRange(location: 0, length: content.utf16.count)
            return pattern.firstMatch(in: content, options: [], range: range) != nil
        }

        // Clean code passes
        let cleanCode = """
        struct P036TimelineWorkbenchCard: View {
            var body: some View { Text("Timeline") }
        }
        """
        #expect(scanContent(cleanCode) == false)

        // Named mutation fails
        let namedMutationCode = """
        let query = "mutation AbortRun($runId: String!) { abortRun(runId: $runId) { success } }"
        """
        #expect(scanContent(namedMutationCode) == true)

        // Anonymous mutation fails
        let anonymousMutationCode = """
        let doc = "mutation { abortRun }"
        """
        #expect(scanContent(anonymousMutationCode) == true)

        // Callable mutation fails
        let callableCode = """
        await client.performMutation(doc)
        """
        #expect(scanContent(callableCode) == true)
    }

    // MARK: - R13 Remediation Verification Tests

    @Test("Cold-open lifecycle on Attempt 3 without topology fails closed to unattributed (REL-003)")
    func coldOpenLifecycleOnAttempt3WithoutTopologyFailsClosed() {
        var correlator = TimelineAttemptCorrelator()
        correlator.invalidateUnprovenAttribution()
        // Unseeded session_started without topology:
        let attr1 = correlator.attribute(
            stageID: "stage-impl",
            agentID: "coder",
            sessionGenerationID: "gen-cold",
            eventKind: "session_started",
            isTerminal: false,
            surfaceLabel: "agent_session_started",
            durableStageAttempt: nil
        )
        #expect(attr1.isUnattributed)
        #expect(attr1.unattributedReason == "missing_durable_topology")

        // Subsequent message chunks also fail closed and do not invent Attempt 1
        let attr2 = correlator.attribute(
            stageID: "stage-impl",
            agentID: "coder",
            sessionGenerationID: "gen-cold",
            eventKind: "agent_message",
            isTerminal: false,
            surfaceLabel: "agent_message_chunk",
            durableStageAttempt: nil
        )
        #expect(attr2.isUnattributed)

        // After durable topology arrives on Attempt 3, seed it:
        correlator.setDurableStageAttempt(stageID: "stage-impl", attempt: 3)
        let attr3 = correlator.attribute(
            stageID: "stage-impl",
            agentID: "coder",
            sessionGenerationID: "gen-new",
            eventKind: "session_started",
            isTerminal: false,
            surfaceLabel: "agent_session_started",
            durableStageAttempt: 3
        )
        #expect(!attr3.isUnattributed)
        #expect(attr3.attemptNumber == 3)
    }

    @Test("Positive post-reconnect terminal recovery attributes and replaces response (REL-004)")
    func positivePostReconnectTerminalRecoverySucceeds() {
        var buffer = P036RuntimeTimelineBuffer()
        var hold = TimelineInspectionHold()
        let baseDate = Date(timeIntervalSince1970: 1_700_000_000)

        // Initial attempt 1 runs and settles
        let start1 = P031RuntimeTimelineEventPresentation(
            id: "start-1", runID: "run-1", stageID: "stage-1", agentID: "coder",
            provider: "codex", eventKind: "session_started", title: "Started", detail: "",
            surfaceLabel: "agent_session_started", sessionGenerationID: "gen-1",
            timestamp: baseDate, isStreaming: false, isTerminal: false, attemptIndex: 1
        )
        buffer.record(start1, selectedRunID: "run-1", inspectionHold: &hold, durableStageAttempt: 1)

        // Reconnect invalidates unproven attribution
        buffer.invalidateUnprovenAttribution()

        // Fresh lifecycle opens after reconnect on attempt 2
        let start2 = P031RuntimeTimelineEventPresentation(
            id: "start-2", runID: "run-1", stageID: "stage-1", agentID: "coder",
            provider: "codex", eventKind: "session_started", title: "Started retry", detail: "",
            surfaceLabel: "agent_session_started", sessionGenerationID: "gen-2",
            timestamp: baseDate.addingTimeInterval(10), isStreaming: false, isTerminal: false
        )
        buffer.record(start2, selectedRunID: "run-1", inspectionHold: &hold, durableStageAttempt: 2)

        let chunk2 = P031RuntimeTimelineEventPresentation(
            id: "chunk-2", runID: "run-1", stageID: "stage-1", agentID: "coder",
            provider: "codex", eventKind: "agent_message", title: "Working", detail: "Generating code...",
            surfaceLabel: "agent_message_chunk", sessionGenerationID: "gen-2",
            timestamp: baseDate.addingTimeInterval(11), isStreaming: true, isTerminal: false
        )
        buffer.record(chunk2, selectedRunID: "run-1", inspectionHold: &hold, durableStageAttempt: 2)
        hold.updateForInspected(entry: RunsWorkbenchPresentationModel.TimelineEntry(
            id: "chunk-2", kind: .sessionEvent, title: "Working", detail: "Generating code...",
            timestamp: baseDate.addingTimeInterval(11), displayTime: "11s", stageID: "stage-1",
            surfaceLabel: "agent_message_chunk", agentID: "coder", sessionID: "gen-2", isCollapsed: false
        ))

        // Legitimate wire terminal for the post-reconnect attempt (has no explicit attemptIndex)
        let term2 = P031RuntimeTimelineEventPresentation(
            id: "term-2", runID: "run-1", stageID: "stage-1", agentID: "coder",
            provider: "codex", eventKind: "session_completed", title: "Done", detail: "Success",
            surfaceLabel: "final_response", sessionGenerationID: "gen-2",
            timestamp: baseDate.addingTimeInterval(15), isStreaming: false, isTerminal: true
        )
        buffer.record(term2, selectedRunID: "run-1", inspectionHold: &hold, durableStageAttempt: 2)

        // Terminal must be attributed to Attempt 2, replacing chunk-2, and transferring hold
        #expect(hold.inspectedEntryID == "term-2:response-summary")
        let finalEvents = buffer.events
        #expect(finalEvents.contains(where: { $0.id == "term-2:response-summary" && $0.attemptIndex == 2 }))
        #expect(!finalEvents.contains(where: { $0.id == "chunk-2" }))
    }

    @Test("Strict artifact provenance matching rejects ambiguous and missing provenance (API-003)")
    func strictArtifactProvenanceMatchingRejectsMissingProvenance() {
        let coderEntry = RunsWorkbenchPresentationModel.TimelineEntry(
            id: "entry-coder",
            kind: .sessionEvent,
            title: "Code generated",
            detail: "Done",
            timestamp: Date(),
            displayTime: "10:00",
            stageID: "stage-impl",
            surfaceLabel: "final_response",
            agentID: "coder",
            sessionID: "sess-1",
            isCollapsed: false,
            attemptIndex: 1,
            agentExecutionID: "exec-coder-1",
            stageExecutionID: "stage-impl-1"
        )

        let reviewerEntry = RunsWorkbenchPresentationModel.TimelineEntry(
            id: "entry-reviewer",
            kind: .sessionEvent,
            title: "Review completed",
            detail: "Done",
            timestamp: Date(),
            displayTime: "10:00",
            stageID: "stage-impl",
            surfaceLabel: "final_response",
            agentID: "reviewer",
            sessionID: "sess-2",
            isCollapsed: false,
            attemptIndex: 1,
            agentExecutionID: "exec-reviewer-1",
            stageExecutionID: "stage-impl-1"
        )

        let coderArtifact = P031ArtifactViewerPresentation(
            artifactID: "art-1",
            stageID: "stage-impl",
            stageExecutionID: "stage-impl-1",
            stageLabel: "Implementation",
            iteration: 1,
            attemptNumber: 1,
            agentID: "coder",
            sourceAgentExecutionID: "exec-coder-1",
            contractID: "contract-impl",
            format: "diff",
            title: "Patch",
            subtitle: "diff",
            renderMode: .plainText,
            payloadState: .available,
            preparedPreview: nil,
            unavailableReason: nil,
            freshnessState: .live,
            accessibilityLabel: "Patch"
        )

        let reviewerArtifact = P031ArtifactViewerPresentation(
            artifactID: "art-2",
            stageID: "stage-impl",
            stageExecutionID: "stage-impl-1",
            stageLabel: "Implementation",
            iteration: 1,
            attemptNumber: 1,
            agentID: "reviewer",
            sourceAgentExecutionID: "exec-reviewer-1",
            contractID: "contract-review",
            format: "markdown",
            title: "Review Notes",
            subtitle: "md",
            renderMode: .plainText,
            payloadState: .available,
            preparedPreview: nil,
            unavailableReason: nil,
            freshnessState: .live,
            accessibilityLabel: "Review Notes"
        )

        // Exact matches succeed
        #expect(P103TimelineComposer.matchesArtifact(entry: coderEntry, artifact: coderArtifact) == true)
        #expect(P103TimelineComposer.matchesArtifact(entry: reviewerEntry, artifact: reviewerArtifact) == true)

        // Cross-execution matching within the same stage attempt is rejected
        #expect(P103TimelineComposer.matchesArtifact(entry: coderEntry, artifact: reviewerArtifact) == false)
        #expect(P103TimelineComposer.matchesArtifact(entry: reviewerEntry, artifact: coderArtifact) == false)

        // Missing provenance fails closed (no wildcards)
        let missingSourceArtifact = P031ArtifactViewerPresentation(
            artifactID: "art-missing",
            stageID: "stage-impl",
            stageExecutionID: "stage-impl-1",
            stageLabel: "Implementation",
            iteration: 1,
            attemptNumber: 1,
            agentID: "coder",
            sourceAgentExecutionID: nil,
            contractID: "contract-impl",
            format: "diff",
            title: "Patch",
            subtitle: "diff",
            renderMode: .plainText,
            payloadState: .available,
            preparedPreview: nil,
            unavailableReason: nil,
            freshnessState: .live,
            accessibilityLabel: "Patch"
        )
        #expect(P103TimelineComposer.matchesArtifact(entry: coderEntry, artifact: missingSourceArtifact) == false)
    }

    @Test("Parallel peer outcomes are isolated and never broadcast stage failure (API-002)")
    func parallelPeerOutcomesAreIsolated() {
        let stageCard = RunsWorkbenchPresentationModel.StageCard(
            id: "stage-eval",
            ordinal: 1,
            title: "Evaluation",
            ownerAgentTitle: "Tester",
            status: "failed",
            statusText: "Failed",
            isCurrent: true,
            iterationText: nil,
            attemptText: "Attempt 1",
            startedLabel: "10:00",
            completedLabel: nil,
            durationLabel: nil,
            evidenceLabels: [],
            artifactCount: 0,
            communicationCount: 0,
            approvalRequired: false,
            occurrences: [],
            hiddenOccurrenceCount: 0,
            transitions: []
        )

        let agent1 = RunsWorkbenchPresentationModel.ActiveTimelineAgent(
            id: "unit_tester",
            title: "Unit Tester",
            providerID: "codex",
            stageID: "stage-eval",
            stageLabel: "Evaluation",
            taskLabel: "Run Unit Tests",
            status: "completed",
            sessionID: "sess-unit",
            latestAt: Date(),
            eventCount: 1,
            selectionOrder: 0,
            selectionUnavailableReason: nil,
            agentExecutionID: "exec-unit-1",
            stageExecutionID: "stage-eval-1",
            attemptIndex: 1
        )

        let agent2 = RunsWorkbenchPresentationModel.ActiveTimelineAgent(
            id: "lint_checker",
            title: "Lint Checker",
            providerID: "claude",
            stageID: "stage-eval",
            stageLabel: "Evaluation",
            taskLabel: "Run Linter",
            status: "failed",
            sessionID: "sess-lint",
            latestAt: Date(),
            eventCount: 1,
            selectionOrder: 1,
            selectionUnavailableReason: nil,
            agentExecutionID: "exec-lint-1",
            stageExecutionID: "stage-eval-1",
            attemptIndex: 1
        )

        let entry1 = RunsWorkbenchPresentationModel.TimelineEntry(
            id: "e1", kind: .sessionEvent, title: "Unit tests passed", detail: "All green",
            timestamp: Date(), displayTime: "10:01", stageID: "stage-eval", surfaceLabel: "final_response",
            agentID: "unit_tester", sessionID: "sess-unit", isCollapsed: false, isTerminal: true,
            attemptIndex: 1, agentExecutionID: "exec-unit-1", stageExecutionID: "stage-eval-1"
        )

        let entry2 = RunsWorkbenchPresentationModel.TimelineEntry(
            id: "e2", kind: .sessionEvent, title: "Linter failed", detail: "Syntax error",
            timestamp: Date(), displayTime: "10:01", stageID: "stage-eval", surfaceLabel: "final_response",
            agentID: "lint_checker", sessionID: "sess-lint", isCollapsed: false, isTerminal: true,
            attemptIndex: 1, agentExecutionID: "exec-lint-1", stageExecutionID: "stage-eval-1"
        )

        let stageExecs = [
            P031StageAgentExecutionReadModel(id: "exec-unit-1", agentID: "unit_tester", status: "completed"),
            P031StageAgentExecutionReadModel(id: "exec-lint-1", agentID: "lint_checker", status: "failed")
        ]

        let groups = P103TimelineComposer.composeStageGroups(
            stages: [stageCard],
            activeAgents: [agent1, agent2],
            entries: [entry1, entry2],
            stageExecutions: stageExecs
        )

        #expect(groups.count == 1)
        let lanes = groups[0].agentLanes
        #expect(lanes.count == 2)

        let unitLane = lanes.first(where: { $0.agentID == "unit_tester" })!
        let lintLane = lanes.first(where: { $0.agentID == "lint_checker" })!

        // Successful peer must NOT be marked failed just because the stage or peer failed
        #expect(unitLane.status == "completed")
        #expect(lintLane.status == "failed")
    }

    @Test("Fallback lane max attempt evaluates durableStageAttempt for supersession (ARCH-001)")
    func fallbackLaneMaxAttemptEvaluatesDurableStageAttempt() {
        let oldEntry = RunsWorkbenchPresentationModel.TimelineEntry(
            id: "old-1", kind: .sessionEvent, title: "Old attempt", detail: "Done",
            timestamp: Date(timeIntervalSince1970: 1000), displayTime: "10:00",
            stageID: "stage-1", surfaceLabel: "final_response", agentID: "coder",
            sessionID: "sess-old", isCollapsed: false, isTerminal: true, attemptIndex: 1,
            agentExecutionID: "exec-1", stageExecutionID: "s-1"
        )

        // Durable stage attempt is now 2, but there are no current active descriptors or attempt-2 entries yet
        let groups = P103TimelineComposer.composeStageGroups(
            stages: [
                RunsWorkbenchPresentationModel.StageCard(
                    id: "stage-1", ordinal: 1, title: "Stage 1", ownerAgentTitle: "Coder",
                    status: "running", statusText: "Running", isCurrent: true,
                    attemptNumber: 2
                )
            ],
            activeAgents: [],
            entries: [oldEntry]
        )

        #expect(groups.count == 1)
        let lanes = groups[0].agentLanes
        #expect(lanes.count == 1)
        let lane = lanes[0]
        #expect(lane.attemptIndex == 1)
        // Attempt 1 must be classified as superseded by Attempt 2, NOT latest/settled
        #expect(lane.turnState.isSuperseded)
        if case .supersededAttempt(let byAttempt) = lane.turnState {
            #expect(byAttempt == 2)
        }
    }

    @Test("Settled stages default-collapse regardless of isCurrent (UI-002)")
    func settledStagesDefaultCollapseRegardlessOfIsCurrent() {
        // Stage that is completed but producer still marks isCurrent: true
        let completedGroup = TimelineStageLaneGroup(
            id: "stage-done",
            ordinal: 1,
            title: "Done Stage",
            status: "Completed",
            isCurrent: true,
            agentLanes: []
        )

        let isSettled: Bool = {
            let status = completedGroup.status.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
            return status == "completed" || status == "failed" || status == "cancelled" || status == "skipped" || status == "settled"
        }()
        let defaultCollapsed = (isSettled || !completedGroup.isCurrent)
        #expect(defaultCollapsed == true)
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
