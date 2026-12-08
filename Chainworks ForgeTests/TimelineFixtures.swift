import Foundation
@testable import Chainworks_Forge

extension Proposal103LiveAgentTimelineTests {
    func runningStage(
        id: String,
        ordinal: Int = 1,
        title: String = "Implementation",
        ownerAgentTitle: String,
        statusText: String = "In Progress",
        attemptText: String? = nil,
        attemptNumber: Int? = nil,
        startedLabel: String? = "10:00",
        durationLabel: String? = nil
    ) -> RunsWorkbenchPresentationModel.StageCard {
        RunsWorkbenchPresentationModel.StageCard(
            id: id,
            ordinal: ordinal,
            title: title,
            ownerAgentTitle: ownerAgentTitle,
            status: "running",
            statusText: statusText,
            isCurrent: true,
            attemptText: attemptText,
            attemptNumber: attemptNumber,
            startedLabel: startedLabel,
            durationLabel: durationLabel
        )
    }

    func runningAgent(
        id: String,
        title: String,
        providerID: String? = "codex",
        modelID: String? = nil,
        stageID: String?,
        stageLabel: String? = "Implementation",
        taskLabel: String?,
        sessionID: String?,
        latestAt: Date,
        eventCount: Int,
        selectionOrder: Int? = 1
    ) -> RunsWorkbenchPresentationModel.ActiveTimelineAgent {
        RunsWorkbenchPresentationModel.ActiveTimelineAgent(
            id: id,
            title: title,
            providerID: providerID,
            modelID: modelID,
            stageID: stageID,
            stageLabel: stageLabel,
            taskLabel: taskLabel,
            status: "running",
            sessionID: sessionID,
            latestAt: latestAt,
            eventCount: eventCount,
            selectionOrder: selectionOrder,
            selectionUnavailableReason: nil
        )
    }

    func timelineArtifact(
        artifactID: String,
        stageID: String,
        stageExecutionID: String?,
        attemptNumber: Int?,
        agentID: String? = "coder",
        sourceAgentExecutionID: String? = nil,
        contractID: String,
        format: String = "diff",
        title: String,
        subtitle: String = "diff"
    ) -> P031ArtifactViewerPresentation {
        P031ArtifactViewerPresentation(
            artifactID: artifactID,
            stageID: stageID,
            stageExecutionID: stageExecutionID,
            stageLabel: "Implementation",
            iteration: 1,
            attemptNumber: attemptNumber,
            agentID: agentID,
            sourceAgentExecutionID: sourceAgentExecutionID,
            contractID: contractID,
            format: format,
            title: title,
            subtitle: subtitle,
            renderMode: .plainText,
            payloadState: .available,
            preparedPreview: nil,
            unavailableReason: nil,
            freshnessState: .live,
            accessibilityLabel: title
        )
    }

    func escalationChain(
        id: String = "esc-1",
        runId: String = "run-1",
        stageId: String = "stage-1",
        agentId: String = "agent-1",
        policyId: String = "policy-1",
        policyHash: String = "hash-1",
        statusRaw: String = "active",
        currentTierId: String? = "tier-1",
        currentTierKindRaw: String? = "same_backend_retry",
        chainAttemptIndex: Int = 2,
        triggerRaw: String?,
        executionMetas: [EscalationExecutionMetaDTO]? = nil,
        executionMetasTruncated: Bool? = nil
    ) -> EscalationChainStateDTO {
        EscalationChainStateDTO(
            id: id,
            runId: runId,
            stageId: stageId,
            agentId: agentId,
            policyId: policyId,
            policyHash: policyHash,
            statusRaw: statusRaw,
            currentTierId: currentTierId,
            currentTierKindRaw: currentTierKindRaw,
            chainAttemptIndex: chainAttemptIndex,
            triggerRaw: triggerRaw,
            pauseReasonRaw: nil,
            operatorActionHint: nil,
            runbookAnchor: nil,
            createdAt: "2026-09-20T10:00:00Z",
            updatedAt: "2026-09-20T10:01:00Z",
            executionMetas: executionMetas,
            executionMetasTruncated: executionMetasTruncated
        )
    }

    func timelineEntry(
        id: String,
        kind: RunsWorkbenchPresentationModel.TimelineEntryKind = .sessionEvent,
        title: String,
        detail: String,
        timestamp: Date,
        displayTime: String? = "10:00",
        stageID: String? = "stage-1",
        surfaceLabel: String,
        agentID: String? = "coder",
        sessionID: String? = "sess-1",
        isTerminal: Bool = false,
        attemptIndex: Int? = nil,
        agentExecutionID: String? = nil,
        stageExecutionID: String? = nil,
        terminalOutcome: String? = nil
    ) -> RunsWorkbenchPresentationModel.TimelineEntry {
        RunsWorkbenchPresentationModel.TimelineEntry(
            id: id,
            kind: kind,
            title: title,
            detail: detail,
            timestamp: timestamp,
            displayTime: displayTime,
            stageID: stageID,
            surfaceLabel: surfaceLabel,
            agentID: agentID,
            sessionID: sessionID,
            isCollapsed: false,
            isTerminal: isTerminal,
            attemptIndex: attemptIndex,
            agentExecutionID: agentExecutionID,
            stageExecutionID: stageExecutionID,
            terminalOutcome: terminalOutcome
        )
    }

    struct EventLane {
        let runID: String
        let stageID: String?
        let agentID: String
        var provider = "codex"
        var generation: String?

        func event(
            id: String,
            kind: String,
            title: String,
            detail: String,
            surface: String? = nil,
            at timestamp: Date,
            attempt: Int? = nil
        ) -> P031RuntimeTimelineEventPresentation {
            P031RuntimeTimelineEventPresentation(
                id: id,
                runID: runID,
                stageID: stageID,
                agentID: agentID,
                provider: provider,
                eventKind: kind,
                title: title,
                detail: detail,
                surfaceLabel: surface ?? kind,
                sessionGenerationID: generation,
                timestamp: timestamp,
                attemptIndex: attempt
            )
        }
    }
}
