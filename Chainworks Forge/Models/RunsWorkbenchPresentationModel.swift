import Foundation
import Combine

/// P036 RunsWorkbenchPresentationModel
/// Normalizes GraphQL and P085 inputs into SwiftUI presentation rows before views render them.
@MainActor
final class RunsWorkbenchPresentationModel: ObservableObject {
    @Published private(set) var sidebarLanes: [SidebarLane] = []
    @Published private(set) var summaryHeader: SummaryHeader?
    @Published private(set) var stageMap: StageMap?
    @Published private(set) var inlineApprovals: [ApprovalRow] = []
    @Published private(set) var artifactsAndReports: [ArtifactReportRow] = []
    @Published private(set) var reportRows: [P031ReportMetadataRowPresentation] = []
    @Published private(set) var recoveryEvidence: [RecoveryEvidenceRow] = []
    @Published private(set) var freshnessAndHealth: FreshnessHealth?
    @Published private(set) var timelineEntries: [TimelineEntry] = []
    @Published private(set) var activeTimelineAgents: [ActiveTimelineAgent] = []
    @Published private(set) var stageExecutions: [P031StageAgentExecutionReadModel] = []
    @Published private(set) var selectedActiveTimelineAgentID: String?
    @Published private(set) var approvalInbox: P031ApprovalInboxPresentation?
    @Published private(set) var deferredStates: [DeferredStateRow] = []
    @Published private(set) var ideaContext: P031IdeaContextPresentation?
    @Published private(set) var catalogContext: P031CatalogContextPresentation?
    @Published private(set) var closeoutReadiness: P077CloseoutReadinessPresentation?
    @Published private(set) var implementationCompletion: P088ImplementationCompletionPresentation?
    @Published private(set) var sideEffectReadback: P078SideEffectReadbackPresentation?
    @Published private(set) var outputContractRepair: OutputContractRepairPresentation?
    @Published private(set) var pendingFocusWaitingApprovalLane = false
    @Published private(set) var pendingFocusEscalationAttentionLane = false

    init() {}

    func requestFocusWaitingApprovalLane() { pendingFocusWaitingApprovalLane = true }
    func clearFocusWaitingApprovalLane() { pendingFocusWaitingApprovalLane = false }
    func requestFocusEscalationAttentionLane() { pendingFocusEscalationAttentionLane = true }
    func clearFocusEscalationAttentionLane() { pendingFocusEscalationAttentionLane = false }
    func selectActiveTimelineAgent(_ agentID: String?) { selectedActiveTimelineAgentID = agentID }

    // MARK: - Integration

    func populate(from runsHome: P031RunsHomePresentation) {
        let grouped = Dictionary(grouping: runsHome.rows, by: \.lane)
        let specs: [(P036RunLane, String, String)] = [
            (.waiting, "waiting", "Waiting approval"),
            (.blocked, "blocked", "Blocked or failed"),
            (.running, "running", "Running"),
            (.completed, "completed", "Recently completed"),
            (.deferred, "deferred", "Status Unknown"),
        ]
        sidebarLanes = specs.compactMap { lane, id, title in
            guard let runs = grouped[lane], !runs.isEmpty else { return nil }
            return SidebarLane(id: id, title: title, runs: runs)
        }
    }

    func populate(from detail: P031RunDetailPresentation) {
        summaryHeader = SummaryHeader(
            title: detail.title, runID: detail.runID, status: detail.statusLabel,
            workflowLabel: detail.workflowLabel, progressLabel: detail.progressLabel,
            pendingApprovalsLabel: detail.pendingApprovalsLabel,
            rolloutDecisionSummary: detail.rolloutDecisionSummary.map { "Rollout \($0.backendDecision)" },
            refreshFeedbackText: detail.refreshFeedbackText, errorDescription: detail.errorDescription,
            freshness: detail.freshness.state.rawValue
        )

        stageMap = StageMap(stages: detail.stageTopology.map { stage in
            StageCard(
                id: stage.stageID, ordinal: stage.ordinal, title: stage.title, ownerAgentTitle: stage.ownerAgentTitle,
                status: Self.stageTopologyStatus(for: stage.status), statusText: stage.statusText, isCurrent: stage.isCurrent,
                iterationText: stage.iterationText, attemptText: stage.attemptText, attemptNumber: stage.attemptNumber,
                startedLabel: stage.startedLabel, completedLabel: stage.completedLabel, durationLabel: stage.durationLabel,
                evidenceLabels: Self.stageTopologyEvidenceLabels(for: stage),
                artifactCount: stage.artifactCount, communicationCount: stage.communicationCount, approvalRequired: stage.approvalRequired,
                occurrences: stage.occurrences.map { occ in
                    StageOccurrence(
                        id: "\(stage.stageID)-\(occ.agentID)-\(occ.taskName)", agentTitle: occ.agentTitle, taskName: occ.taskName,
                        statusText: occ.statusText, providerLabel: occ.providerLabel,
                        plannedAssignment: occ.plannedAssignment, executionCountLabel: occ.executionCountLabel
                    )
                },
                hiddenOccurrenceCount: 0,
                transitions: stage.transitions.map {
                    StageTransition(id: "\(stage.stageID)-\($0.toStageID)", toLabel: $0.toLabel, detail: $0.detail)
                }
            )
        })

        let mappedApprovals = detail.approvalRows.map { row -> ApprovalRow in
            let aff = row.affordance
            let deferred: P036DeferredState? = {
                switch aff.freshnessState {
                case .refreshing: return .unavailable
                case .unknown: return .unsupported
                default: return P036DeferredState(from: aff)
                }
            }()
            func isActionable(_ a: P085ApprovalActionAvailability) -> Bool {
                guard deferred == nil else { return false }
                if case .actionable = a { return true }
                return false
            }
            func disabledHelp(_ a: P085ApprovalActionAvailability) -> String? {
                if case .disabled(_, let helpText) = a { return helpText }
                return nil
            }
            let isRedacted = deferred == .redacted
            let redactedMessage = "Redacted — details unavailable"
            let trimmedBody = row.body.trimmingCharacters(in: .whitespacesAndNewlines)
            return ApprovalRow(
                id: row.approvalID, title: row.title,
                body: isRedacted || trimmedBody.isEmpty ? nil : trimmedBody,
                canApprove: isActionable(aff.approveAvailability), canReject: isActionable(aff.rejectAvailability),
                approveDisabledReason: isRedacted ? redactedMessage : disabledHelp(aff.approveAvailability),
                rejectDisabledReason: isRedacted ? redactedMessage : disabledHelp(aff.rejectAvailability),
                deferredState: deferred,
                accessibilityLabel: isRedacted ? "Approval pending review — details restricted" : row.accessibilityLabel,
                followUpID: isRedacted ? nil : row.followUpID,
                copyItems: isRedacted ? [] : row.copyItems
            )
        }
        inlineApprovals = mappedApprovals
        if !mappedApprovals.isEmpty {
            P036UICounters.shared.recordInlineApprovalRender(
                count: mappedApprovals.count,
                freshnessState: detail.freshness.state.rawValue,
                actionabilityState: mappedApprovals.first?.canApprove == true ? "actionable" : "disabled"
            )
        }

        artifactsAndReports = detail.artifactViewerRows.map { row in
            let availability: ArtifactPayloadAvailability
            switch row.payloadState {
            case .available: availability = .available
            case .metadataOnly: availability = .metadataOnly
            case .payloadDeferred: availability = .deferred
            case .generating: availability = .generating
            case .unavailable: availability = .unavailable
            }
            return ArtifactReportRow(id: row.artifactID, title: row.title, payloadAvailability: availability, presentation: row)
        }
        if !artifactsAndReports.isEmpty {
            P036UICounters.shared.recordArtifactPayloadState(count: artifactsAndReports.count, payloadAvailabilityState: "mixed", renderKind: "workbench_row_batch")
        }

        reportRows = detail.reportRows
        recoveryEvidence = (detail.closeoutReadiness?.diagnosticRows ?? []).enumerated().map {
            RecoveryEvidenceRow(id: "recovery-\($0.offset)", title: $0.element)
        }
        freshnessAndHealth = FreshnessHealth(
            freshness: detail.freshness.state.rawValue,
            daemonHealth: freshnessAndHealth?.daemonHealth ?? "Unknown",
            schedulerHealth: freshnessAndHealth?.schedulerHealth,
            mcpHubStatus: freshnessAndHealth?.mcpHubStatus ?? "Unknown",
            capabilitiesStatus: freshnessAndHealth?.capabilitiesStatus ?? "Pending",
            isSystemReady: freshnessAndHealth?.isSystemReady ?? false,
            isReadinessDeferred: freshnessAndHealth?.isReadinessDeferred ?? true
        )

        ideaContext = detail.ideaContext
        catalogContext = detail.catalogContext
        closeoutReadiness = detail.closeoutReadiness
        implementationCompletion = detail.implementationCompletion
        sideEffectReadback = detail.sideEffectReadback
        outputContractRepair = detail.outputContractRepair
        let existingAgents = activeTimelineAgents
        activeTimelineAgents = detail.activeAgentTimelineEntries.map { entry in
            let existing = existingAgents.first {
                $0.id == entry.agentID && $0.agentExecutionID == entry.agentExecutionID
                    && $0.stageExecutionID == entry.stageExecutionID && $0.attemptIndex == entry.attemptIndex
            }
            let clientObservedAt: Date = {
                guard let existing else { return entry.clientObservedAt }
                let changed = existing.status != entry.status || existing.eventCount != (entry.eventCount ?? 0) || existing.latestAt != entry.timestamp
                return changed ? entry.clientObservedAt : existing.clientObservedAt
            }()
            return ActiveTimelineAgent(
                id: entry.agentID, title: entry.title, providerID: entry.providerID, modelID: entry.modelID,
                plannedAssignment: entry.plannedAssignment, stageID: entry.stageID, stageLabel: entry.stageLabel,
                taskLabel: entry.taskLabel, status: entry.status, sessionID: entry.sessionID,
                latestAt: entry.timestamp, eventCount: entry.eventCount ?? 0,
                selectionOrder: entry.selectionOrder, selectionUnavailableReason: entry.selectionUnavailableReason,
                agentExecutionID: entry.agentExecutionID, stageExecutionID: entry.stageExecutionID,
                attemptIndex: entry.attemptIndex, clientObservedAt: clientObservedAt
            )
        }
        stageExecutions = detail.stageExecutions
        timelineEntries = []
        deferredStates = detail.errorDescription.map { [DeferredStateRow(id: "error", summary: $0, state: .unavailable)] } ?? []
    }

    func populate(from inbox: P031ApprovalInboxPresentation) { approvalInbox = inbox }

    func populate(daemon: P031DaemonLifecyclePresentation?, scheduler: SchedulerHealthReadback?) {
        let isReady: Bool = {
            guard daemon?.state == .ready else { return false }
            guard let health = scheduler?.health else { return true }
            let state = health.sustainedBackpressureState.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
            return ["", "none", "clear", "healthy", "idle"].contains(state) && health.oldestQueuedAgeMs < 5 * 60 * 1000
        }()
        freshnessAndHealth = FreshnessHealth(
            freshness: freshnessAndHealth?.freshness ?? "unknown",
            daemonHealth: daemon?.state?.rawValue.capitalized ?? "Unavailable",
            schedulerHealth: scheduler?.health.map { "Queued: \($0.queuedCount) / Active: \($0.activeAgentExecutions)" },
            mcpHubStatus: scheduler?.health.map { $0.isStale ? "Disconnected" : "Connected" } ?? "Unknown",
            capabilitiesStatus: scheduler.map { $0.activeProviders.isEmpty ? "Unavailable" : "Validated" } ?? "Pending",
            isSystemReady: isReady,
            isReadinessDeferred: daemon == nil
        )
    }

    private nonisolated static func stageTopologyStatus(for rawStatus: String) -> String {
        let s = rawStatus.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        if s.contains("complete") || s == "succeeded" || s == "approved" { return "terminal" }
        if s.contains("run") || s.contains("active") || s.contains("progress") { return "active" }
        if s.contains("block") || s.contains("fail") { return "blocked" }
        if s.contains("pending") || s.contains("waiting") { return "pending" }
        return "unavailable"
    }

    private nonisolated static func stageTopologyEvidenceLabels(for stage: P031StageTopologyPresentation) -> [String] {
        [
            stage.approvalRequired ? "Approval" : nil,
            stage.artifactCount > 0 ? "\(stage.artifactCount) artifact\(stage.artifactCount == 1 ? "" : "s")" : nil,
            stage.communicationCount > 0 ? "\(stage.communicationCount) signals" : nil,
        ].compactMap { $0 }
    }

    // MARK: - Supporting Types

    struct SidebarLane: Identifiable, Equatable {
        let id: String, title: String, runs: [P031RunsHomeRowPresentation]
    }

    struct SummaryHeader: Equatable {
        let title: String, runID: String?, status: String, workflowLabel: String?, progressLabel: String?
        let pendingApprovalsLabel: String?, rolloutDecisionSummary: String?, refreshFeedbackText: String?
        let errorDescription: String?, freshness: String
    }

    struct StageMap: Equatable {
        let stages: [StageCard]
        let layoutColumns: [StageTopologyColumn]
        let connectorColumns: [StageTopologyConnectorColumn]

        init(stages: [StageCard]) {
            self.stages = stages
            let layout = StageTopologyLayoutBuilder.layout(for: stages)
            self.layoutColumns = layout.columns
            self.connectorColumns = layout.connectors
        }
    }

    struct StageCard: Identifiable, Equatable {
        let id: String, ordinal: Int, title: String, ownerAgentTitle: String
        let status: String, statusText: String, isCurrent: Bool
        private(set) var iterationText: String?
        private(set) var attemptText: String?
        private(set) var attemptNumber: Int?
        private(set) var startedLabel: String?
        private(set) var completedLabel: String?
        private(set) var durationLabel: String?
        private(set) var evidenceLabels: [String] = []
        private(set) var artifactCount: Int = 0
        private(set) var communicationCount: Int = 0
        private(set) var approvalRequired: Bool = false
        private(set) var occurrences: [StageOccurrence] = []
        private(set) var hiddenOccurrenceCount: Int = 0
        private(set) var transitions: [StageTransition] = []
    }

    struct StageTopologyColumn: Identifiable, Equatable {
        let id: String, title: String, slots: [StageTopologySlot]
    }

    struct StageTopologySlot: Identifiable, Equatable {
        enum Kind: Equatable { case stage, bridge }
        let id: String, kind: Kind, stage: StageCard?, bridgeLabel: String?, heightUnits: Int

        static func stage(_ stage: StageCard, heightUnits: Int = 1) -> StageTopologySlot {
            StageTopologySlot(id: "slot-\(stage.id)", kind: .stage, stage: stage, bridgeLabel: nil, heightUnits: max(1, heightUnits))
        }

        static func bridge(id: String, label: String, heightUnits: Int = 1) -> StageTopologySlot {
            StageTopologySlot(id: id, kind: .bridge, stage: nil, bridgeLabel: label, heightUnits: max(1, heightUnits))
        }
    }

    struct StageTopologyConnectorColumn: Identifiable, Equatable {
        let id: String, connectors: [StageTopologyConnector]
    }

    struct StageTopologyConnector: Identifiable, Equatable {
        enum Style: Equatable { case primary, retry, manual, hidden }
        let id: String, style: Style
    }

    struct StageOccurrence: Identifiable, Equatable {
        let id: String, agentTitle: String, taskName: String, statusText: String, providerLabel: String
        let plannedAssignment: CodexPlannedAssignmentPresentation, executionCountLabel: String?
    }

    struct StageTransition: Identifiable, Equatable {
        let id: String, toLabel: String, detail: String?
    }

    private struct StageTopologyLayoutBuilder {
        struct Layout { let columns: [StageTopologyColumn]; let connectors: [StageTopologyConnectorColumn] }

        private static let fullMVPOrder = [
            "state_1_idea_received", "state_2_proposal_drafted", "state_3_initial_proposal_approval",
            "state_4_proposal_reviewed", "state_5_proposal_refined", "state_6_implementation_approval",
            "state_7_implementation_started", "state_8_implementation_continued", "state_9_implementation_reviewed",
            "state_10_implementation_refined", "state_11_manual_release", "state_12_workflow_complete",
        ]

        static func layout(for stages: [StageCard]) -> Layout {
            let byID = Dictionary(uniqueKeysWithValues: stages.map { ($0.id, $0) })
            return fullMVPOrder.allSatisfy { byID[$0] != nil } ? fullMVPLayout(byID: byID) : sequentialLayout(for: stages)
        }

        private static func fullMVPLayout(byID: [String: StageCard]) -> Layout {
            func stage(_ id: String, heightUnits: Int? = nil) -> StageTopologySlot {
                let s = byID[id]!
                return .stage(s, heightUnits: heightUnits ?? defaultHeightUnits(for: s))
            }
            func col(_ id: String, _ title: String, _ slots: [StageTopologySlot]) -> StageTopologyColumn {
                StageTopologyColumn(id: "column-\(id)", title: title, slots: slots)
            }
            func conn(_ id: String, _ styles: [StageTopologyConnector.Style]) -> StageTopologyConnectorColumn {
                StageTopologyConnectorColumn(
                    id: "connector-\(id)",
                    connectors: styles.enumerated().map { StageTopologyConnector(id: "connector-\(id)-\($0.offset)", style: $0.element) }
                )
            }
            return Layout(
                columns: [
                    col("intake", "Intake", [stage("state_1_idea_received")]),
                    col("draft", "Draft", [stage("state_2_proposal_drafted")]),
                    col("approval", "Approval", [stage("state_3_initial_proposal_approval")]),
                    col("proposal-review-loop", "Proposal review loop", [stage("state_4_proposal_reviewed", heightUnits: 2)]),
                    col("unique-targets", "Unique targets", [stage("state_6_implementation_approval"), stage("state_5_proposal_refined")]),
                    col("implementation-start", "Implementation start", [stage("state_7_implementation_started", heightUnits: 2)]),
                    col("implementation-work-loop", "Implementation work loop", [stage("state_8_implementation_continued"), .bridge(id: "bridge-implementation-review-gate", label: "Review gate")]),
                    col("review-gate", "Review gate", [stage("state_9_implementation_reviewed", heightUnits: 2)]),
                    col("closeout-branch", "Closeout branch", [stage("state_10_implementation_refined"), stage("state_11_manual_release")]),
                    col("terminal", "Terminal", [stage("state_12_workflow_complete")]),
                ],
                connectors: [
                    conn("intake", [.primary]), conn("draft", [.primary]), conn("approval", [.primary]),
                    conn("proposal-review-loop", [.primary, .retry]), conn("unique-targets", [.primary, .hidden]),
                    conn("implementation-start", [.primary, .hidden]), conn("implementation-work-loop", [.primary, .hidden]),
                    conn("review-gate", [.retry, .manual]), conn("closeout-branch", [.hidden, .primary]),
                ]
            )
        }

        private static func sequentialLayout(for stages: [StageCard]) -> Layout {
            Layout(
                columns: stages.map {
                    StageTopologyColumn(id: "column-\($0.id)", title: "Stage \($0.ordinal)", slots: [.stage($0, heightUnits: defaultHeightUnits(for: $0))])
                },
                connectors: stages.dropLast().map {
                    StageTopologyConnectorColumn(id: "connector-\($0.id)", connectors: [StageTopologyConnector(id: "connector-\($0.id)-primary", style: .primary)])
                }
            )
        }

        private static func defaultHeightUnits(for stage: StageCard) -> Int {
            switch stage.occurrences.count {
            case 0...2: return 1
            case 3...5: return 2
            default: return 3
            }
        }
    }

    struct ApprovalRow: Identifiable, Equatable {
        let id: String, title: String, body: String?, canApprove: Bool, canReject: Bool
        let approveDisabledReason: String?, rejectDisabledReason: String?, deferredState: P036DeferredState?
        let accessibilityLabel: String, followUpID: String?, copyItems: [P031DiagnosticCopyItem]
    }

    struct ArtifactReportRow: Identifiable, Equatable {
        let id: String, title: String, payloadAvailability: ArtifactPayloadAvailability, presentation: P031ArtifactViewerPresentation
    }

    enum ArtifactPayloadAvailability: String, Codable, Equatable {
        case available, metadataOnly = "metadata_only", deferred, generating, unavailable, unknown

        init(from p085: P085ArtifactAffordanceState.PayloadPresentation) {
            switch p085 {
            case .available: self = .available
            case .metadataOnly: self = .metadataOnly
            case .deferred: self = .deferred
            case .generating: self = .generating
            case .unavailable: self = .unavailable
            case .unknown: self = .unknown
            }
        }
    }

    struct RecoveryEvidenceRow: Identifiable, Equatable { let id: String; let title: String }

    struct FreshnessHealth: Equatable {
        let freshness: String, daemonHealth: String, schedulerHealth: String?
        let mcpHubStatus: String, capabilitiesStatus: String, isSystemReady: Bool, isReadinessDeferred: Bool
    }

    struct ActiveTimelineAgent: Identifiable, Equatable, Sendable {
        let id: String, title: String, providerID: String?
        private(set) var modelID: String?
        private(set) var plannedAssignment: CodexPlannedAssignmentPresentation = .unavailable
        let stageID: String?, stageLabel: String?, taskLabel: String?, status: String, sessionID: String?
        let latestAt: Date, eventCount: Int, selectionOrder: Int?, selectionUnavailableReason: String?
        private(set) var agentExecutionID: String?
        private(set) var stageExecutionID: String?
        private(set) var attemptIndex: Int?
        private(set) var clientObservedAt: Date = Date()
    }

    nonisolated static func activeAgents(_ agents: [ActiveTimelineAgent], forCurrentStageID stageID: String?) -> [ActiveTimelineAgent] {
        guard let stageID else { return [] }
        return agents
            .filter { $0.stageID == stageID && $0.status.trimmingCharacters(in: .whitespacesAndNewlines).lowercased() == "running" }
            .sorted {
                if let lhs = $0.selectionOrder, let rhs = $1.selectionOrder, lhs != rhs { return lhs < rhs }
                if $0.latestAt != $1.latestAt { return $0.latestAt > $1.latestAt }
                return $0.title.localizedStandardCompare($1.title) == .orderedAscending
            }
    }

    struct TimelineEntry: Identifiable, Equatable {
        let id: String, kind: TimelineEntryKind, title: String, detail: String, timestamp: Date
        let displayTime: String?, stageID: String?, surfaceLabel: String, agentID: String?, sessionID: String?, isCollapsed: Bool
        private(set) var rawDetail: String?
        private(set) var rawDetailBytes: Int?
        private(set) var rawDetailTruncated: Bool = false
        private(set) var rawDetailHandle: String?
        private(set) var rawDetailDigest: String?
        private(set) var fullRawAvailable: Bool = true
        private(set) var detailDigest: String?
        private(set) var detailCharCount: Int?
        private(set) var chunkCount: Int?
        private(set) var isStreaming: Bool = false
        private(set) var isTerminal: Bool = false
        private(set) var stateLabel: String?
        private(set) var providerID: String?
        private(set) var attemptIndex: Int?
        private(set) var agentExecutionID: String?
        private(set) var stageExecutionID: String?
        private(set) var receivedAt: Date = Date()
        private(set) var terminalOutcome: String?
        private(set) var eventKind: String?
    }

    enum TimelineEntryKind: String, Codable, CaseIterable {
        case text, mergedTool = "merged_tool", sessionEvent = "session_event", agentSummary = "agent_summary"
        case policyWarning = "policy_warning", implementationCompletion = "implementation_completion", persisted
    }

    struct DeferredStateRow: Identifiable, Equatable { let id: String; let summary: String; let state: P036DeferredState }
}
