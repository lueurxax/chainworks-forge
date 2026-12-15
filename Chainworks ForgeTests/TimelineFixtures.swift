import Foundation
@testable import Chainworks_Forge

extension Proposal103LiveAgentTimelineTests {
    func runningStage(
        id: String, ordinal: Int = 1, title: String = "Implementation",
        ownerAgentTitle: String, status: String = "running", statusText: String = "In Progress",
        isCurrent: Bool = true, iterationText: String? = nil, attemptText: String? = nil,
        attemptNumber: Int? = nil, startedLabel: String? = "10:00",
        completedLabel: String? = nil, durationLabel: String? = nil
    ) -> RunsWorkbenchPresentationModel.StageCard {
        RunsWorkbenchPresentationModel.StageCard(
            id: id, ordinal: ordinal, title: title, ownerAgentTitle: ownerAgentTitle,
            status: status, statusText: statusText, isCurrent: isCurrent,
            iterationText: iterationText, attemptText: attemptText, attemptNumber: attemptNumber,
            startedLabel: startedLabel, completedLabel: completedLabel, durationLabel: durationLabel
        )
    }

    func runningAgent(
        id: String, title: String, providerID: String? = "codex", modelID: String? = nil,
        stageID: String?, stageLabel: String? = "Implementation", taskLabel: String?,
        status: String = "running", sessionID: String?, latestAt: Date = Date(),
        eventCount: Int, selectionOrder: Int? = 1, agentExecutionID: String? = nil,
        stageExecutionID: String? = nil, attemptIndex: Int? = nil, clientObservedAt: Date? = nil
    ) -> RunsWorkbenchPresentationModel.ActiveTimelineAgent {
        if let clientObservedAt {
            return RunsWorkbenchPresentationModel.ActiveTimelineAgent(
                id: id, title: title, providerID: providerID, modelID: modelID,
                stageID: stageID, stageLabel: stageLabel, taskLabel: taskLabel, status: status,
                sessionID: sessionID, latestAt: latestAt, eventCount: eventCount,
                selectionOrder: selectionOrder, selectionUnavailableReason: nil,
                agentExecutionID: agentExecutionID, stageExecutionID: stageExecutionID,
                attemptIndex: attemptIndex, clientObservedAt: clientObservedAt
            )
        }
        return RunsWorkbenchPresentationModel.ActiveTimelineAgent(
            id: id, title: title, providerID: providerID, modelID: modelID,
            stageID: stageID, stageLabel: stageLabel, taskLabel: taskLabel, status: status,
            sessionID: sessionID, latestAt: latestAt, eventCount: eventCount,
            selectionOrder: selectionOrder, selectionUnavailableReason: nil,
            agentExecutionID: agentExecutionID, stageExecutionID: stageExecutionID,
            attemptIndex: attemptIndex
        )
    }

    func timelineArtifact(
        artifactID: String, stageID: String, stageExecutionID: String?,
        attemptNumber: Int?, agentID: String? = "coder", sourceAgentExecutionID: String? = nil,
        contractID: String, format: String = "diff", title: String, subtitle: String = "diff"
    ) -> P031ArtifactViewerPresentation {
        P031ArtifactViewerPresentation(
            artifactID: artifactID, stageID: stageID, stageExecutionID: stageExecutionID,
            stageLabel: "Implementation", iteration: 1, attemptNumber: attemptNumber,
            agentID: agentID, sourceAgentExecutionID: sourceAgentExecutionID,
            contractID: contractID, format: format, title: title, subtitle: subtitle,
            renderMode: .plainText, payloadState: .available, preparedPreview: nil,
            unavailableReason: nil, freshnessState: .live, accessibilityLabel: title
        )
    }

    func escalationMeta(
        agentExecutionId: String, tierId: String = "tier-1",
        tierKindRaw: String = "same_backend_retry", tierAttemptIndex: Int = 1,
        triggerRaw: String
    ) -> EscalationExecutionMetaDTO {
        EscalationExecutionMetaDTO(
            agentExecutionId: agentExecutionId, tierId: tierId, tierKindRaw: tierKindRaw,
            tierAttemptIndex: tierAttemptIndex, triggerRaw: triggerRaw
        )
    }

    func escalationChain(
        id: String = "esc-1", runId: String = "run-1", stageId: String = "stage-1",
        agentId: String = "agent-1", policyId: String = "policy-1", policyHash: String = "hash-1",
        statusRaw: String = "active", currentTierId: String? = "tier-1",
        currentTierKindRaw: String? = "same_backend_retry", chainAttemptIndex: Int = 2,
        triggerRaw: String?, pauseReasonRaw: String? = nil, operatorActionHint: String? = nil,
        createdAt: String = "2026-09-20T10:00:00Z", updatedAt: String = "2026-09-20T10:01:00Z",
        executionMetas: [EscalationExecutionMetaDTO]? = nil,
        executionMetasTruncated: Bool? = nil
    ) -> EscalationChainStateDTO {
        EscalationChainStateDTO(
            id: id, runId: runId, stageId: stageId, agentId: agentId,
            policyId: policyId, policyHash: policyHash, statusRaw: statusRaw,
            currentTierId: currentTierId, currentTierKindRaw: currentTierKindRaw,
            chainAttemptIndex: chainAttemptIndex, triggerRaw: triggerRaw,
            pauseReasonRaw: pauseReasonRaw, operatorActionHint: operatorActionHint,
            runbookAnchor: nil, createdAt: createdAt, updatedAt: updatedAt,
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
        RunsWorkbenchPresentationModel.TimelineEntry(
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
            if includeRawMetadata {
                return RunsWorkbenchPresentationModel.TimelineEntry(
                    id: ev.id, kind: kind, title: ev.title, detail: ev.detail, timestamp: ev.timestamp,
                    displayTime: "10:00", stageID: ev.stageID, surfaceLabel: ev.surfaceLabel,
                    agentID: ev.agentID, sessionID: ev.sessionGenerationID, isCollapsed: false,
                    rawDetail: ev.rawDetail, rawDetailBytes: ev.rawDetailBytes,
                    rawDetailTruncated: ev.rawDetailTruncated, rawDetailHandle: ev.rawDetailHandle,
                    rawDetailDigest: ev.rawDetailDigest, fullRawAvailable: ev.fullRawAvailable,
                    detailDigest: ev.detailDigest, detailCharCount: ev.detailCharCount,
                    chunkCount: ev.chunkCount, isStreaming: ev.isStreaming, isTerminal: ev.isTerminal,
                    stateLabel: ev.stateLabel, providerID: ev.provider, attemptIndex: ev.attemptIndex
                )
            }
            return RunsWorkbenchPresentationModel.TimelineEntry(
                id: ev.id, kind: kind, title: ev.title, detail: ev.detail, timestamp: ev.timestamp,
                displayTime: "10:00", stageID: ev.stageID, surfaceLabel: ev.surfaceLabel,
                agentID: ev.agentID, sessionID: fixedKind == nil ? ev.sessionGenerationID : nil,
                isCollapsed: false, isStreaming: fixedKind == nil ? ev.isStreaming : false,
                isTerminal: fixedKind == nil ? ev.isTerminal : false, attemptIndex: ev.attemptIndex
            )
        }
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
            let gen = overrideGeneration ?? generation
            if let receivedAt {
                return P031RuntimeTimelineEventPresentation(
                    id: id, runID: runID, stageID: stageID, agentID: agentID, provider: provider,
                    eventKind: kind, title: title, detail: detail, surfaceLabel: surface ?? kind,
                    sessionGenerationID: gen, timestamp: timestamp, rawDetail: rawDetail,
                    rawDetailBytes: rawDetailBytes, fullRawAvailable: fullRawAvailable,
                    detailCharCount: detailCharCount, chunkCount: chunkCount,
                    isStreaming: isStreaming, isTerminal: isTerminal, attemptIndex: attempt,
                    agentExecutionID: agentExecutionID, stageExecutionID: stageExecutionID,
                    receivedAt: receivedAt
                )
            }
            return P031RuntimeTimelineEventPresentation(
                id: id, runID: runID, stageID: stageID, agentID: agentID, provider: provider,
                eventKind: kind, title: title, detail: detail, surfaceLabel: surface ?? kind,
                sessionGenerationID: gen, timestamp: timestamp, rawDetail: rawDetail,
                rawDetailBytes: rawDetailBytes, fullRawAvailable: fullRawAvailable,
                detailCharCount: detailCharCount, chunkCount: chunkCount,
                isStreaming: isStreaming, isTerminal: isTerminal, attemptIndex: attempt,
                agentExecutionID: agentExecutionID, stageExecutionID: stageExecutionID
            )
        }
    }
}
