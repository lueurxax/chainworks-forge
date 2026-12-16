import Foundation
import Testing
@testable import Chainworks_Forge

extension Proposal103LiveAgentTimelineTests {
    func runningStage(
        id: String, ordinal: Int = 1, title: String = "Implementation", ownerAgentTitle: String,
        status: String = "running", statusText: String = "In Progress", isCurrent: Bool = true,
        iterationText: String? = nil, attemptText: String? = nil, attemptNumber: Int? = nil,
        startedLabel: String? = "10:00", completedLabel: String? = nil, durationLabel: String? = nil
    ) -> RunsWorkbenchPresentationModel.StageCard {
        .init(
            id: id, ordinal: ordinal, title: title, ownerAgentTitle: ownerAgentTitle,
            status: status, statusText: statusText, isCurrent: isCurrent,
            iterationText: iterationText, attemptText: attemptText, attemptNumber: attemptNumber,
            startedLabel: startedLabel, completedLabel: completedLabel, durationLabel: durationLabel
        )
    }

    func runningAgent(
        id: String, title: String, providerID: String? = "codex", modelID: String? = nil,
        stageID: String?, stageLabel: String? = "Implementation", taskLabel: String?,
        status: String = "running", sessionID: String?, latestAt: Date = Date(), eventCount: Int,
        selectionOrder: Int? = 1, agentExecutionID: String? = nil, stageExecutionID: String? = nil,
        attemptIndex: Int? = nil, clientObservedAt: Date? = nil
    ) -> RunsWorkbenchPresentationModel.ActiveTimelineAgent {
        .init(
            id: id, title: title, providerID: providerID, modelID: modelID, stageID: stageID,
            stageLabel: stageLabel, taskLabel: taskLabel, status: status, sessionID: sessionID,
            latestAt: latestAt, eventCount: eventCount, selectionOrder: selectionOrder,
            selectionUnavailableReason: nil, agentExecutionID: agentExecutionID,
            stageExecutionID: stageExecutionID, attemptIndex: attemptIndex,
            clientObservedAt: clientObservedAt ?? Date()
        )
    }

    func timelineArtifact(
        artifactID: String, stageID: String, stageExecutionID: String?, attemptNumber: Int?,
        agentID: String? = "coder", sourceAgentExecutionID: String? = nil,
        contractID: String, format: String = "diff", title: String, subtitle: String = "diff"
    ) -> P031ArtifactViewerPresentation {
        .init(
            artifactID: artifactID, stageID: stageID, stageExecutionID: stageExecutionID,
            stageLabel: "Implementation", iteration: 1, attemptNumber: attemptNumber,
            agentID: agentID, sourceAgentExecutionID: sourceAgentExecutionID, contractID: contractID,
            format: format, title: title, subtitle: subtitle, renderMode: .plainText,
            payloadState: .available, preparedPreview: nil, unavailableReason: nil,
            freshnessState: .live, accessibilityLabel: title
        )
    }

    func escalationMeta(
        agentExecutionId: String, tierId: String = "tier-1",
        tierKindRaw: String = "same_backend_retry", tierAttemptIndex: Int = 1, triggerRaw: String
    ) -> EscalationExecutionMetaDTO {
        .init(agentExecutionId: agentExecutionId, tierId: tierId, tierKindRaw: tierKindRaw, tierAttemptIndex: tierAttemptIndex, triggerRaw: triggerRaw)
    }

    func escalationChain(
        id: String = "esc-1", runId: String = "run-1", stageId: String = "stage-1",
        agentId: String = "agent-1", policyId: String = "policy-1", policyHash: String = "hash-1",
        statusRaw: String = "active", currentTierId: String? = "tier-1",
        currentTierKindRaw: String? = "same_backend_retry", chainAttemptIndex: Int = 2,
        triggerRaw: String?, pauseReasonRaw: String? = nil, operatorActionHint: String? = nil,
        createdAt: String = "2026-09-20T10:00:00Z", updatedAt: String = "2026-09-20T10:01:00Z",
        executionMetas: [EscalationExecutionMetaDTO]? = nil, executionMetasTruncated: Bool? = nil
    ) -> EscalationChainStateDTO {
        .init(
            id: id, runId: runId, stageId: stageId, agentId: agentId, policyId: policyId,
            policyHash: policyHash, statusRaw: statusRaw, currentTierId: currentTierId,
            currentTierKindRaw: currentTierKindRaw, chainAttemptIndex: chainAttemptIndex,
            triggerRaw: triggerRaw, pauseReasonRaw: pauseReasonRaw,
            operatorActionHint: operatorActionHint, runbookAnchor: nil,
            createdAt: createdAt, updatedAt: updatedAt,
            executionMetas: executionMetas, executionMetasTruncated: executionMetasTruncated
        )
    }

    func timelineEntry(
        id: String, kind: RunsWorkbenchPresentationModel.TimelineEntryKind = .sessionEvent,
        title: String, detail: String, timestamp: Date = Date(), displayTime: String? = "10:00",
        stageID: String? = "stage-1", surfaceLabel: String, agentID: String? = "coder",
        sessionID: String? = "sess-1", isTerminal: Bool = false, providerID: String? = nil,
        attemptIndex: Int? = nil, agentExecutionID: String? = nil,
        stageExecutionID: String? = nil, terminalOutcome: String? = nil
    ) -> RunsWorkbenchPresentationModel.TimelineEntry {
        .init(
            id: id, kind: kind, title: title, detail: detail, timestamp: timestamp,
            displayTime: displayTime, stageID: stageID, surfaceLabel: surfaceLabel,
            agentID: agentID, sessionID: sessionID, isCollapsed: false, isTerminal: isTerminal,
            providerID: providerID, attemptIndex: attemptIndex,
            agentExecutionID: agentExecutionID, stageExecutionID: stageExecutionID,
            terminalOutcome: terminalOutcome
        )
    }

    func toTimelineEntries(
        _ events: [P031RuntimeTimelineEventPresentation],
        fixedKind: RunsWorkbenchPresentationModel.TimelineEntryKind? = nil,
        includeRawMetadata: Bool = false
    ) -> [RunsWorkbenchPresentationModel.TimelineEntry] {
        events.map { ev in
            let kind = fixedKind ?? (RunsWorkbenchPresentationModel.TimelineEntryKind(rawValue: ev.surfaceLabel) ?? .sessionEvent)
            let preserveFlags = includeRawMetadata || fixedKind == nil
            return .init(
                id: ev.id, kind: kind, title: ev.title, detail: ev.detail, timestamp: ev.timestamp,
                displayTime: "10:00", stageID: ev.stageID, surfaceLabel: ev.surfaceLabel, agentID: ev.agentID,
                sessionID: preserveFlags ? ev.sessionGenerationID : nil, isCollapsed: false,
                rawDetail: includeRawMetadata ? ev.rawDetail : nil,
                rawDetailBytes: includeRawMetadata ? ev.rawDetailBytes : nil,
                rawDetailTruncated: includeRawMetadata ? ev.rawDetailTruncated : false,
                rawDetailHandle: includeRawMetadata ? ev.rawDetailHandle : nil,
                rawDetailDigest: includeRawMetadata ? ev.rawDetailDigest : nil,
                fullRawAvailable: includeRawMetadata ? ev.fullRawAvailable : true,
                detailDigest: includeRawMetadata ? ev.detailDigest : nil,
                detailCharCount: includeRawMetadata ? ev.detailCharCount : nil,
                chunkCount: includeRawMetadata ? ev.chunkCount : nil,
                isStreaming: preserveFlags ? ev.isStreaming : false,
                isTerminal: preserveFlags ? ev.isTerminal : false,
                stateLabel: includeRawMetadata ? ev.stateLabel : nil,
                providerID: includeRawMetadata ? ev.provider : nil,
                attemptIndex: ev.attemptIndex
            )
        }
    }

    func laneKey(_ stage: String = "stage-1", _ agent: String = "agent-exec-1", attempt: Int = 1, gen: String? = nil) -> ExecutionLaneKey {
        ExecutionLaneKey(stageExecutionID: stage, agentExecutionID: agent, attemptIndex: attempt, sessionGenerationID: gen)
    }

    func composeSingleStage(
        stages: [RunsWorkbenchPresentationModel.StageCard],
        activeAgents: [RunsWorkbenchPresentationModel.ActiveTimelineAgent] = [],
        entries: [RunsWorkbenchPresentationModel.TimelineEntry] = [],
        escalationChains: [EscalationChainStateDTO] = [],
        stageExecutions: [P031StageAgentExecutionReadModel] = []
    ) -> TimelineStageLaneGroup {
        let groups = P103TimelineComposer.composeStageGroups(
            stages: stages, activeAgents: activeAgents, entries: entries,
            escalationChains: escalationChains, stageExecutions: stageExecutions
        )
        #expect(groups.count == 1)
        return groups[0]
    }

    struct EventLane {
        let runID: String
        let stageID: String?
        let agentID: String
        var provider = "codex"
        var generation: String?

        func event(
            id: String, kind: String, title: String, detail: String, surface: String? = nil,
            generation overrideGeneration: String?? = nil, at timestamp: Date,
            rawDetail: String? = nil, rawDetailBytes: Int? = nil, fullRawAvailable: Bool = true,
            detailCharCount: Int? = nil, chunkCount: Int? = nil, isStreaming: Bool = false,
            isTerminal: Bool = false, attempt: Int? = nil, agentExecutionID: String? = nil,
            stageExecutionID: String? = nil, receivedAt: Date? = nil
        ) -> P031RuntimeTimelineEventPresentation {
            .init(
                id: id, runID: runID, stageID: stageID, agentID: agentID, provider: provider,
                eventKind: kind, title: title, detail: detail, surfaceLabel: surface ?? kind,
                sessionGenerationID: overrideGeneration ?? generation, timestamp: timestamp,
                rawDetail: rawDetail, rawDetailBytes: rawDetailBytes, fullRawAvailable: fullRawAvailable,
                detailCharCount: detailCharCount, chunkCount: chunkCount,
                isStreaming: isStreaming, isTerminal: isTerminal, attemptIndex: attempt,
                agentExecutionID: agentExecutionID, stageExecutionID: stageExecutionID,
                receivedAt: receivedAt ?? Date()
            )
        }
    }

    @MainActor
    struct BufferHarness {
        var buffer = P036RuntimeTimelineBuffer()
        var hold = TimelineInspectionHold()
        let lane: EventLane

        init(runID: String, stageID: String?, agentID: String, provider: String = "codex", generation: String? = nil) {
            self.lane = EventLane(runID: runID, stageID: stageID, agentID: agentID, provider: provider, generation: generation)
        }

        mutating func record(_ ev: P031RuntimeTimelineEventPresentation, durableAttempt: Int? = nil) {
            buffer.record(ev, selectedRunID: lane.runID, inspectionHold: &hold, durableStageAttempt: durableAttempt)
        }

        mutating func flood(idPrefix: String, baseTime: TimeInterval, detailPrefix: String = "Executing step", attempt: Int? = nil, durableAttempt: Int? = nil) {
            let floodLane = EventLane(runID: lane.runID, stageID: "other-stage", agentID: "other-agent", generation: "flood-gen")
            for i in 1...50 {
                record(floodLane.event(id: "\(idPrefix)-\(i)", kind: "tool_call", title: "Tool \(i)", detail: "\(detailPrefix) \(i)", surface: "provider_activity", at: Date(timeIntervalSince1970: baseTime + Double(i)), attempt: attempt), durableAttempt: durableAttempt)
            }
        }
    }
}
