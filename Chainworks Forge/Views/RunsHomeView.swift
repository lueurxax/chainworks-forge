import SwiftUI
import Combine
#if os(macOS)
import AppKit
#endif

@discardableResult
private func copyToHostPasteboard(_ value: String) -> Bool {
    #if os(macOS)
    let pasteboard = NSPasteboard.general
    pasteboard.prepareForNewContents(with: .currentHostOnly)
    return pasteboard.setString(value, forType: .string)
    #else
    return true
    #endif
}

private extension P031RuntimeTimelineEventPresentation {
    func toTimelineEntry(includeEventKind: Bool) -> RunsWorkbenchPresentationModel.TimelineEntry {
        let resolvedOutcome = includeEventKind
            ? (terminalOutcome ?? (eventKind == "session_failed" ? "failed" : (eventKind == "session_cancelled" ? "cancelled" : (eventKind == "session_completed" ? "completed" : nil))))
            : nil
        return RunsWorkbenchPresentationModel.TimelineEntry(
            id: id,
            kind: RunsWorkbenchPresentationModel.TimelineEntryKind(rawValue: surfaceLabel) ?? .sessionEvent,
            title: title, detail: detail, timestamp: timestamp,
            displayTime: timestamp.formatted(date: .omitted, time: .standard),
            stageID: stageID, surfaceLabel: surfaceLabel, agentID: agentID,
            sessionID: sessionGenerationID, isCollapsed: false,
            rawDetail: rawDetail, rawDetailBytes: rawDetailBytes,
            rawDetailTruncated: rawDetailTruncated, rawDetailHandle: rawDetailHandle,
            rawDetailDigest: rawDetailDigest, fullRawAvailable: fullRawAvailable,
            detailDigest: detailDigest, detailCharCount: detailCharCount, chunkCount: chunkCount,
            isStreaming: isStreaming, isTerminal: isTerminal, stateLabel: stateLabel,
            providerID: provider, attemptIndex: attemptIndex,
            agentExecutionID: agentExecutionID, stageExecutionID: stageExecutionID,
            receivedAt: receivedAt, terminalOutcome: resolvedOutcome,
            eventKind: includeEventKind ? eventKind : nil
        )
    }
}

struct RunsHomeView: View {
    @StateObject private var model: P031ThinReadDashboardModel
    @StateObject private var p046Model: P046SessionObservabilityModel
    @StateObject private var p083SessionsModel: P083IdentityHoldSessionsModel
    @ObservedObject var workbench: RunsWorkbenchPresentationModel
    @State private var selectedRunDetailTab: P031RunDetailTab = .overview
    @State private var focusedArtifactStageID: String?
    @State private var selectedViewerArtifactID: String? = nil
    @State private var closeoutReadinessScrollRequest = 0
    @State private var isInspectorPresented = false
    @State private var focusedLaneID: String? = nil
    private let waitingApprovalLaneID = "waiting"
    private let escalationAttentionLaneID = "escalation_attention"

    @MainActor
    init(workbench: RunsWorkbenchPresentationModel) {
        let model = P031ThinReadDashboardModel.bootstrap()
        let endpoint = DaemonClientEndpoint.operatorDefault()
        let p046Store = P031GraphQLWorkflowReadStore(
            readTransport: P031URLSessionGraphQLReadTransport(endpoint: endpoint),
            subscriptionTransport: P031URLSessionGraphQLSubscriptionTransport(endpoint: endpoint)
        )
        _model = StateObject(wrappedValue: model)
        _p046Model = StateObject(wrappedValue: P046SessionObservabilityModel.make(store: p046Store))
        _p083SessionsModel = StateObject(wrappedValue: P083IdentityHoldSessionsModel(endpoint: endpoint))
        self.workbench = workbench
        _selectedRunDetailTab = State(initialValue: .overview)
    }

    @MainActor
    init(
        model: P031ThinReadDashboardModel,
        workbench: RunsWorkbenchPresentationModel,
        initialTab: P031RunDetailTab,
        p046Model: P046SessionObservabilityModel? = nil,
        p083SessionsModel: P083IdentityHoldSessionsModel? = nil
    ) {
        _model = StateObject(wrappedValue: model)
        _p046Model = StateObject(wrappedValue: p046Model ?? P046SessionObservabilityModel.noOp())
        _p083SessionsModel = StateObject(wrappedValue: p083SessionsModel ?? P083IdentityHoldSessionsModel.noOp())
        self.workbench = workbench
        _selectedRunDetailTab = State(initialValue: initialTab)
    }

    var body: some View {
        NavigationSplitView {
            runsSidebar.navigationSplitViewColumnWidth(min: 280, ideal: 320)
        } detail: {
            runDetailPane
        }
        .inspector(isPresented: $isInspectorPresented) {
            RunInspectorView(model: model, workbench: workbench) {
                selectedRunDetailTab = .system
                closeoutReadinessScrollRequest += 1
            }
            .inspectorColumnWidth(min: 280, ideal: 320, max: 420)
        }
        .accessibilityIdentifier("runs-home-owner-view")
        .task { await model.loadIfNeeded() }
        .onChange(of: model.selectedRunID) { _, newRunID in
            p046Model.updateSelectedRun(newRunID)
            p083SessionsModel.updateSelectedRun(newRunID)
        }
        .toolbar {
            if let freshness = model.runsHome?.freshness {
                ToolbarItem(placement: .automatic) {
                    P031FreshnessBadge(snapshot: freshness)
                        .help(model.runsHome?.refreshFeedbackText ?? "Read freshness")
                }
                .forgeVisibilityPriority(.low)
                .forgeContentMarginsRemovedWhenAvailable()
            }

            ToolbarItem(placement: .primaryAction) {
                Button { Task { await model.refreshAll() } } label: {
                    if model.isLoading { ProgressView().controlSize(.small) }
                    else { Label("Refresh", systemImage: "arrow.clockwise") }
                }
                .disabled(model.isLoading)
            }
            .forgeVisibilityPriority(.high)

            ToolbarItem(placement: .primaryAction) {
                Menu { runCommandButtons } label: {
                    Label("Run Actions", systemImage: "play.circle")
                }
                .disabled(!p083RunCommandState.hasSelectedRun)
                .accessibilityLabel("Run actions")
            }
            .forgeVisibilityPriority(.high)

            ToolbarItem(placement: .primaryAction) {
                Button { isInspectorPresented.toggle() } label: {
                    Label("Inspector", systemImage: "sidebar.trailing")
                }
                .help("Toggle the run inspector")
                .accessibilityIdentifier("run-inspector-toggle-button")
            }
            .forgeVisibilityPriority(.high)
        }
        .focusedSceneValue(\.p083RunCommandState, p083RunCommandState)
        .focusedSceneValue(\.p083RunCommandActions, p083RunCommandActions)
        .onReceive(NotificationCenter.default.publisher(for: Notification.Name("chainworks.selectRunDetailTab"))) { notification in
            guard let rawValue = notification.userInfo?["tab"] as? String,
                  let tab = P031RunDetailTab(rawValue: rawValue)
            else {
                #if DEBUG
                if let rawValue = notification.userInfo?["tab"] as? String {
                    print("[P036] selectRunDetailTab: unknown rawValue '\(rawValue)'")
                }
                #endif
                return
            }
            selectedRunDetailTab = tab
        }
    }

    private var p083RunCommandState: P083RunCommandState {
        P083RunCommandState(
            hasSelectedRun: model.selectedRunID != nil,
            hasPendingApproval: !workbench.inlineApprovals.isEmpty,
            hasIdentityHold: !p083SessionsModel.sessions.isEmpty
        )
    }

    private var p083RunCommandActions: P083RunCommandActions {
        P083RunCommandActions(
            cancelRun: { p083CopyLifecycleCommandGuidance("runs.cancel") },
            retryRun: { p083CopyLifecycleCommandGuidance("runs.retry") },
            retryStage: { p083CopyLifecycleCommandGuidance("stages.retry") },
            resolveApproval: { selectedRunDetailTab = .approvals },
            shutdownProviderSession: { p083CopyLifecycleCommandGuidance("provider_session.shutdown") },
            retryIdentityCheck: { p083SessionsModel.refreshCurrentRun() },
            copyDiagnostic: { p083CopyIdentityDiagnosticGuidance() },
            exportText: { p083CopyLifecycleCommandGuidance("runs.export_text") }
        )
    }

    @ViewBuilder
    private var runCommandButtons: some View {
        Menu("Lifecycle") {
            Button("Cancel Run") { p083RunCommandActions.cancelRun() }
                .disabled(!p083RunCommandState.canUseSelectedRunCommand)
                .help("Cancel the selected run through the backend lifecycle authority")
            Button("Retry Run") { p083RunCommandActions.retryRun() }
                .disabled(!p083RunCommandState.canUseSelectedRunCommand)
                .help("Retry the selected run through the backend lifecycle authority")
            Button("Retry Stage") { p083RunCommandActions.retryStage() }
                .disabled(!p083RunCommandState.canUseSelectedRunCommand)
                .help("Retry the focused stage through the backend lifecycle authority")
            Button("Resolve Approval") { p083RunCommandActions.resolveApproval() }
                .disabled(!p083RunCommandState.canResolveApproval)
                .help("Open the approval lane for the focused run")
            Button("Shutdown Provider Session") { p083RunCommandActions.shutdownProviderSession() }
                .disabled(!p083RunCommandState.canUseSelectedRunCommand)
                .help("Request provider session shutdown through the backend lifecycle authority")
        }

        Menu("Recovery") {
            Button("Retry Identity Check") { p083RunCommandActions.retryIdentityCheck() }
                .disabled(!p083RunCommandState.canRetryIdentityCheck)
                .help("Refresh process identity evidence for held provider sessions")
            Button("Copy Diagnostic") { p083RunCommandActions.copyDiagnostic() }
                .disabled(!p083RunCommandState.canCopyDiagnostic)
                .help("Copy the focused provider-session diagnostic")
            Button("Export Text") { p083RunCommandActions.exportText() }
                .disabled(!p083RunCommandState.canExportText)
                .help("Copy a text export command for the selected run")
        }
    }

    private func p083CopyMarkProcessAbsentGuidance(providerSessionId: String) {
        let epoch = p083SessionsModel.sessions.first { $0.id == providerSessionId }?.cancellationEpoch.map(String.init) ?? "<cancellation-epoch>"
        copyToHostPasteboard("""
            P083 Mark Process Absent — use the MCP tool:
            Tool: provider_session.mark_process_absent
            provider_session_id: \(providerSessionId)
            cancellation_epoch: \(epoch)
            caller_request_id: <lowercase-uuidv4>

            This command must be issued through the approved MCP operator command path.
            """)
    }

    private func p083CopyLifecycleCommandGuidance(_ toolName: String) {
        let runID = model.selectedRunID ?? "<select-run>"
        copyToHostPasteboard("""
            P083 lifecycle command — use the approved operator command path:
            Tool: \(toolName)
            run_id: \(runID)

            The SwiftUI shell exposes this command placement but does not bypass the backend lifecycle authority.
            """)
    }

    private func p083CopyIdentityDiagnosticGuidance() {
        let sessionID = p083SessionsModel.sessions.first?.id ?? "<select-provider-session>"
        copyToHostPasteboard("""
            P083 Copy Diagnostic — use the focused provider-session diagnostic:
            provider_session_id: \(sessionID)

            Select the held provider session banner to copy the full process identity payload.
            """)
    }

    private func p083IdentityInbox(proxy: ScrollViewProxy) -> some View {
        P083IdentityAmbiguousInboxView(
            sessions: p083SessionsModel.sessions,
            onRetryIdentityCheck: { _ in p083SessionsModel.refreshCurrentRun() },
            onMarkProcessAbsent: { p083CopyMarkProcessAbsentGuidance(providerSessionId: $0) },
            onOpenProviderSessionEvidence: { _ in
                selectedRunDetailTab = .overview
                withAnimation(.easeInOut(duration: 0.16)) {
                    proxy.scrollTo("p083-provider-session-evidence-anchor", anchor: .top)
                }
            }
        )
    }

    private func runRow(row: P031RunsHomeRowPresentation) -> some View {
        Button {
            selectedRunDetailTab = .overview
            focusedArtifactStageID = nil
            focusedLaneID = nil
            model.selectRun(row.runID)
        } label: {
            P031RunsHomeRowCard(row: row, isSelected: model.selectedRunID == row.runID)
        }
        .buttonStyle(.plain)
        .listRowInsets(EdgeInsets(top: 4, leading: 0, bottom: 4, trailing: 0))
    }

    @ViewBuilder
    private func laneSectionHeader(for lane: RunsWorkbenchPresentationModel.SidebarLane) -> some View {
        if focusedLaneID == lane.id {
            Label(lane.title, systemImage: "scope")
                .font(.caption.weight(.semibold))
                .foregroundStyle(Color.accentColor)
                .accessibilityIdentifier("lane-focused-\(lane.id)")
        } else {
            Text(lane.title)
        }
    }

    private func focusWaitingApprovalLane() {
        focusedLaneID = waitingApprovalLaneID
        if let firstRun = workbench.sidebarLanes.first(where: { $0.id == waitingApprovalLaneID })?.runs.first {
            selectedRunDetailTab = .approvals
            model.selectRun(firstRun.runID)
        }
    }

    private var runsSidebar: some View {
        List {
            if focusedLaneID == waitingApprovalLaneID {
                P031AccessibilityMarker(identifier: "approval-inbox-view")
                if workbench.inlineApprovals.isEmpty {
                    P031AccessibilityMarker(identifier: "approval-inbox-empty-state")
                }
            }
            if focusedLaneID == escalationAttentionLaneID {
                P031AccessibilityMarker(identifier: "p058-escalation-attention-runs-view")
            }
            if workbench.sidebarLanes.isEmpty {
                Section("Runs") {
                    if model.isLoading {
                        VStack(alignment: .leading, spacing: 8) {
                            ForgeSkeleton.text(width: 120)
                            ForgeSkeleton.text(width: 180)
                            ForgeSkeleton.text(width: 140)
                        }
                        .padding(.vertical, 8)
                    } else {
                        ForgeEmptyState(
                            title: model.runsHome?.emptyStateTitle ?? "No runs",
                            systemImage: "house",
                            description: model.runsHome?.errorDescription ?? model.runsHome?.refreshFeedbackText ?? ""
                        )
                    }
                }
            } else if focusedLaneID == escalationAttentionLaneID {
                Section {
                    let rows = escalationAttentionRows
                    if rows.isEmpty {
                        ForgeEmptyState(
                            title: "No paused escalation runs",
                            systemImage: "clock.badge.exclamationmark",
                            description: "Escalation attention is clear."
                        )
                        .padding(.vertical, 8)
                    } else {
                        ForEach(rows, id: \.runID, content: runRow)
                    }
                } header: {
                    Label("Escalation attention", systemImage: "scope")
                        .font(.caption.weight(.semibold))
                        .foregroundStyle(Color.accentColor)
                        .accessibilityIdentifier("lane-focused-\(escalationAttentionLaneID)")
                }
            } else {
                ForEach(workbench.sidebarLanes) { lane in
                    Section {
                        ForEach(lane.runs, id: \.runID, content: runRow)
                    } header: {
                        laneSectionHeader(for: lane)
                    }
                }
            }
        }
        .listStyle(.sidebar)
        .accessibilityIdentifier("runs-home-list")
        .onReceive(model.$runDetail.compactMap { $0 }) { workbench.populate(from: $0) }
        .onReceive(model.$approvalInbox.compactMap { $0 }) { workbench.populate(from: $0) }
        .onReceive(NotificationCenter.default.publisher(for: .chainworksOpenRunInRunsHome)) { notification in
            if let runID = notification.object as? String {
                selectedRunDetailTab = .overview
                focusedArtifactStageID = nil
                model.selectRun(runID)
            }
        }
        .onReceive(NotificationCenter.default.publisher(for: .chainworksFocusWaitingApprovalLane)) { _ in
            focusWaitingApprovalLane()
        }
        .onChange(of: workbench.pendingFocusWaitingApprovalLane, initial: true) {
            guard workbench.pendingFocusWaitingApprovalLane else { return }
            workbench.clearFocusWaitingApprovalLane()
            focusWaitingApprovalLane()
        }
        .onReceive(NotificationCenter.default.publisher(for: .chainworksFocusEscalationAttentionRuns)) { _ in
            focusEscalationAttentionLane()
        }
        .onChange(of: workbench.pendingFocusEscalationAttentionLane, initial: true) {
            guard workbench.pendingFocusEscalationAttentionLane else { return }
            workbench.clearFocusEscalationAttentionLane()
            focusEscalationAttentionLane()
        }
        .onReceive(workbench.$sidebarLanes) { sidebarLanes in
            guard model.selectedRunID == nil else { return }
            if focusedLaneID == waitingApprovalLaneID,
               let firstRun = sidebarLanes.first(where: { $0.id == waitingApprovalLaneID })?.runs.first {
                selectedRunDetailTab = .approvals
                model.selectRun(firstRun.runID)
            } else if focusedLaneID == escalationAttentionLaneID,
                      let firstRun = escalationAttentionRows(from: sidebarLanes).first {
                selectedRunDetailTab = .overview
                model.selectRun(firstRun.runID)
            }
        }
        .onChange(of: model.escalationAttentionSnapshots) {
            guard focusedLaneID == escalationAttentionLaneID, model.selectedRunID == nil,
                  let firstRun = escalationAttentionRows.first else { return }
            selectedRunDetailTab = .overview
            model.selectRun(firstRun.runID)
        }
    }

    private var escalationAttentionRows: [P031RunsHomeRowPresentation] {
        escalationAttentionRows(from: workbench.sidebarLanes)
    }

    private func escalationAttentionRows(from lanes: [RunsWorkbenchPresentationModel.SidebarLane]) -> [P031RunsHomeRowPresentation] {
        let attentionRunIDs = Set(model.escalationAttentionSnapshots.map(\.runId))
        guard !attentionRunIDs.isEmpty else { return [] }
        return lanes.flatMap(\.runs).filter { attentionRunIDs.contains($0.runID) }
    }

    private func focusEscalationAttentionLane() {
        focusedLaneID = escalationAttentionLaneID
        if let firstRun = escalationAttentionRows.first {
            selectedRunDetailTab = .overview
            model.selectRun(firstRun.runID)
        }
    }

    private var runDetailPane: some View {
        VStack(alignment: .leading, spacing: 14) {
            runDetailAlert

            if let runDetail = model.runDetail {
                Picker("Run section", selection: $selectedRunDetailTab) {
                    ForEach(P031RunDetailTab.allCases) { tab in Text(tab.title).tag(tab) }
                }
                .pickerStyle(.segmented)
                .labelsHidden()
                .frame(maxWidth: 720)
                .padding(.horizontal, 20)
                .padding(.top, 20)
                .accessibilityIdentifier("run-detail-section-picker")

                runDetailTabContent(runDetail)
            } else {
                ScrollView {
                    P031CalloutCard(
                        title: "Run detail unavailable",
                        bodyText: model.runsHome?.emptyStateTitle ?? "Select a run to inspect server projections.",
                        accentColor: .secondary
                    )
                    .padding(20)
                }
            }
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
        .background(Color(nsColor: .windowBackgroundColor))
        .accessibilityIdentifier("run-detail-panel")
    }

    @ViewBuilder
    private var runDetailAlert: some View {
        if let message = model.daemonSchemaMismatchMessage ?? model.daemonBuildMismatchMessage {
            P031DaemonUpdateRequiredCard(
                title: model.daemonSchemaMismatchMessage != nil ? "Daemon schema mismatch" : "Daemon update required",
                message: message,
                restartError: model.daemonRestartError,
                isRestarting: model.isRestartingDaemon,
                onRestart: { Task { await model.restartDaemonForUpdateRequired() } }
            )
            .padding(.horizontal, 20)
            .padding(.top, 20)
        } else if let daemonLifecycle = model.daemonLifecycle,
                  daemonLifecycle.state == nil,
                  daemonLifecycle.title == "Daemon unavailable" {
            P031CalloutCard(
                title: daemonLifecycle.title,
                bodyText: daemonLifecycle.errorDescription ?? daemonLifecycle.refreshFeedbackText,
                accentColor: .orange
            ) {
                P031FreshnessBadge(snapshot: daemonLifecycle.freshness)
            }
            .padding(.horizontal, 20)
            .padding(.top, 20)
            .accessibilityIdentifier("p031-daemon-unavailable-alert-\(daemonLifecycle.freshness.state.rawValue)")
        }
    }

    @ViewBuilder
    private func runDetailTabContent(_ runDetail: P031RunDetailPresentation) -> some View {
        ScrollViewReader { proxy in
            ScrollView {
                VStack(alignment: .leading, spacing: 20) {
                    switch selectedRunDetailTab {
                    case .overview:
                        if let header = workbench.summaryHeader {
                            P036RunDetailSummaryCard(header: header) {
                                NotificationCenter.default.post(name: .chainworksOpenSystemReadiness, object: nil)
                            }
                        }
                        if !workbench.inlineApprovals.isEmpty { approvalCard }
                        if let stageMap = workbench.stageMap {
                            P036OverviewCommandCenterCard(
                                map: stageMap, activeAgents: workbench.activeTimelineAgents,
                                artifacts: workbench.artifactsAndReports, recoveryEvidence: workbench.recoveryEvidence
                            )
                        }
                        if let continuationReadback = runDetail.continuationReadback {
                            P086ContinuationReadbackCard(presentation: continuationReadback)
                        }
                        if !workbench.artifactsAndReports.isEmpty {
                            P036ArtifactWorkbenchCard(rows: workbench.artifactsAndReports)
                        }
                        if !workbench.recoveryEvidence.isEmpty {
                            P036RecoveryEvidenceCard(rows: workbench.recoveryEvidence)
                        }
                        if let health = workbench.freshnessAndHealth { P036SystemReadinessCard(health: health) }
                        P046SessionObservabilityCard(model: p046Model)
                            .id("p083-provider-session-evidence-anchor")
                        p083IdentityInbox(proxy: proxy)

                    case .stages:
                        if let stageMap = workbench.stageMap { P036StageMapCard(map: stageMap) }
                        if !p083SessionsModel.sessions.isEmpty { p083IdentityInbox(proxy: proxy) }
                    case .artifacts:
                        P031ArtifactViewerCard(
                            rows: runDetail.artifactViewerRows,
                            focusedStageID: focusedArtifactStageID,
                            loadArtifactPreview: { await model.loadArtifactPreview(artifactID: $0) },
                            externalSelectedArtifactID: $selectedViewerArtifactID
                        )
                    case .approvals:
                        approvalCard
                    case .timeline:
                        P036TimelineWorkbenchCard(
                            entries: timelineEntriesForSelectedRun(),
                            activeAgents: workbench.activeTimelineAgents,
                            stageCards: workbench.stageMap?.stages ?? [],
                            escalationChains: runDetail.escalationChains,
                            artifactViewerRows: runDetail.artifactViewerRows,
                            stageExecutions: workbench.stageExecutions,
                            inspectedEntryID: model.timelineInspectionHold.inspectedEntryID,
                            focusedEntryID: model.timelineInspectionHold.focusedEntryID,
                            inspectionHold: model.timelineInspectionHold,
                            observationState: model.timelineObservationState,
                            receiptWatermarks: model.timelineReceiptWatermarks,
                            resolveTimelineRawDetail: { await model.resolveTimelineRawDetail(handle: $0) },
                            onInspectEntryChanged: { model.updateTimelineInspectionHold(entryID: $0) },
                            onFocusEntryChanged: { model.updateTimelineFocusedHold(entryID: $0) },
                            onSelectArtifact: { artifactID in
                                selectedViewerArtifactID = artifactID
                                selectedRunDetailTab = .artifacts
                            }
                        )
                    case .reports:
                        P031ReportMetadataCard(rows: workbench.reportRows)
                        if let runID = runDetail.runID { TempArtifactInventoryView(runID: runID) }
                    case .system:
                        if let health = workbench.freshnessAndHealth { P036SystemReadinessCard(health: health) }
                        if let runID = runDetail.runID, !runDetail.escalationChains.isEmpty {
                            EscalationInspectorAdapterView(
                                runID: runID, chains: runDetail.escalationChains,
                                traceJSONRedacted: runDetail.escalationTraceJSONRedacted
                            )
                        }
                        P031DaemonLifecycleCard(presentation: model.daemonLifecycle)
                        if !p083SessionsModel.sessions.isEmpty { p083IdentityInbox(proxy: proxy) }
                    }
                }
                .padding(.horizontal, 20)
                .padding(.bottom, 20)
                .frame(maxWidth: .infinity, alignment: .topLeading)
            }
            .forgeSwipeActionsContainerWhenAvailable()
            .overlay(alignment: .bottomTrailing) {
                if selectedRunDetailTab == .timeline && (model.timelineInspectionHold.isHolding || !model.timelineInspectionHold.heldEntryIDs.isEmpty) {
                    Button {
                        model.clearTimelineInspectionHold()
                        withAnimation { proxy.scrollTo("live-timeline-bottom", anchor: .bottom) }
                    } label: {
                        Label("Follow live", systemImage: "arrow.down.to.line").font(.caption.weight(.medium))
                    }
                    .buttonStyle(.borderedProminent)
                    .controlSize(.small)
                    .shadow(radius: 4)
                    .padding(ForgeSpacing.medium)
                    .accessibilityIdentifier("timeline-floating-follow-live-button")
                }
            }
            .onChange(of: closeoutReadinessScrollRequest) {
                guard selectedRunDetailTab == .overview else { return }
                withAnimation(.easeInOut(duration: 0.16)) {
                    proxy.scrollTo(P077CloseoutReadinessAnchor.card, anchor: .top)
                }
            }
        }
    }

    private var approvalCard: some View {
        P036ApprovalWorkbenchCard(
            rows: workbench.inlineApprovals,
            onApprove: { await model.settleApproval($0, action: .approve) },
            onReject: { await model.settleApproval($0, action: .reject(reason: "inline_ui_reject")) },
            resolvingIDs: model.resolvingApprovalIDs
        )
    }

    private func timelineEntriesForSelectedRun() -> [RunsWorkbenchPresentationModel.TimelineEntry] {
        let liveEntries = model.runtimeTimelineEvents.map { $0.toTimelineEntry(includeEventKind: true) }
        return liveEntries.isEmpty ? workbench.timelineEntries : liveEntries
    }
}

struct P036RuntimeTimelineBuffer {
    private static let liveResponseDetailLimit = 64_000
    private static let retainedRawResponseDetailLimitBytes = 512 * 1024

    private(set) var events: [P031RuntimeTimelineEventPresentation] = []
    private(set) var receiptWatermarks: [P103TimelineComposer.LanePartitionKey: Date] = [:]
    private var correlator = TimelineAttemptCorrelator()

    mutating func reset() {
        events = []
        correlator.reset()
        receiptWatermarks = [:]
    }

    mutating func invalidateUnprovenAttribution() {
        correlator.invalidateUnprovenAttribution()
    }

    mutating func record(
        _ event: P031RuntimeTimelineEventPresentation,
        selectedRunID: String?
    ) {
        var dummyHold = TimelineInspectionHold()
        record(event, selectedRunID: selectedRunID, inspectionHold: &dummyHold)
    }

    private static func copyEvent(
        from base: P031RuntimeTimelineEventPresentation,
        id: String? = nil,
        stageID: String?? = nil,
        title: String? = nil,
        detail: String? = nil,
        surfaceLabel: String? = nil,
        sessionGenerationID: String?? = nil,
        rawDetail: String?? = nil,
        rawDetailBytes: Int?? = nil,
        rawDetailTruncated: Bool? = nil,
        rawDetailHandle: String?? = nil,
        rawDetailDigest: String?? = nil,
        fullRawAvailable: Bool? = nil,
        detailCharCount: Int?? = nil,
        chunkCount: Int?? = nil,
        isStreaming: Bool? = nil,
        isTerminal: Bool? = nil,
        stateLabel: String?? = nil,
        terminalOutcome: String?? = nil,
        attemptIndex: Int?? = nil,
        agentExecutionID: String?? = nil,
        stageExecutionID: String?? = nil,
        receivedAt: Date? = nil
    ) -> P031RuntimeTimelineEventPresentation {
        P031RuntimeTimelineEventPresentation(
            id: id ?? base.id, runID: base.runID, stageID: stageID ?? base.stageID,
            agentID: base.agentID, provider: base.provider, eventKind: base.eventKind,
            title: title ?? base.title, detail: detail ?? base.detail,
            surfaceLabel: surfaceLabel ?? base.surfaceLabel,
            sessionGenerationID: sessionGenerationID ?? base.sessionGenerationID,
            timestamp: base.timestamp, rawDetail: rawDetail ?? base.rawDetail,
            rawDetailBytes: rawDetailBytes ?? base.rawDetailBytes,
            rawDetailTruncated: rawDetailTruncated ?? base.rawDetailTruncated,
            rawDetailHandle: rawDetailHandle ?? base.rawDetailHandle,
            rawDetailDigest: rawDetailDigest ?? base.rawDetailDigest,
            fullRawAvailable: fullRawAvailable ?? base.fullRawAvailable,
            detailDigest: base.detailDigest, detailCharCount: detailCharCount ?? base.detailCharCount,
            chunkCount: chunkCount ?? base.chunkCount, isStreaming: isStreaming ?? base.isStreaming,
            isTerminal: isTerminal ?? base.isTerminal, stateLabel: stateLabel ?? base.stateLabel,
            terminalOutcome: terminalOutcome ?? base.terminalOutcome,
            attemptIndex: attemptIndex ?? base.attemptIndex,
            agentExecutionID: agentExecutionID ?? base.agentExecutionID,
            stageExecutionID: stageExecutionID ?? base.stageExecutionID,
            receivedAt: receivedAt ?? base.receivedAt
        )
    }

    mutating func record(
        _ event: P031RuntimeTimelineEventPresentation,
        selectedRunID: String?,
        inspectionHold: inout TimelineInspectionHold,
        durableStageAttempt: Int? = nil,
        activeAgentTimelineEntries: [P031ActiveAgentTimelinePresentation] = [],
        isTopologyStaleAfterReconnect: Bool = false
    ) {
        guard selectedRunID == event.runID else { return }

        let attribution = correlator.attribute(
            stageID: event.stageID, agentID: event.agentID, sessionGenerationID: event.sessionGenerationID,
            eventKind: event.eventKind, isTerminal: event.isTerminal, surfaceLabel: event.surfaceLabel,
            durableStageAttempt: durableStageAttempt, explicitAttemptIndex: event.attemptIndex
        )

        var attributedEvent = event
        if attributedEvent.attemptIndex == nil, let attemptNumber = attribution.attemptNumber {
            attributedEvent = attributedEvent.withAttemptIndex(attemptNumber)
        }

        if (attributedEvent.stageExecutionID == nil || attributedEvent.agentExecutionID == nil),
           let attempt = attributedEvent.attemptIndex,
           !isTopologyStaleAfterReconnect,
           let matching = activeAgentTimelineEntries.first(where: {
               $0.agentID == attributedEvent.agentID
                   && (attributedEvent.stageID == nil || $0.stageID == attributedEvent.stageID)
                   && (attributedEvent.sessionGenerationID == nil || $0.sessionID == attributedEvent.sessionGenerationID)
                   && attempt == ($0.attemptIndex ?? 1)
           }) {
            attributedEvent = attributedEvent.withExecutionLineage(
                stageExecutionID: attributedEvent.stageExecutionID ?? matching.stageExecutionID,
                agentExecutionID: attributedEvent.agentExecutionID ?? (matching.agentExecutionID ?? matching.id)
            )
        }

        if let attempt = attributedEvent.attemptIndex {
            let key = P103TimelineComposer.LanePartitionKey(
                stageExecutionID: attributedEvent.stageExecutionID ?? attributedEvent.stageID ?? "unknown_stage",
                agentExecutionID: attributedEvent.agentExecutionID ?? attributedEvent.agentID,
                attemptIndex: attempt
            )
            let receiptDate = attributedEvent.receivedAt
            receiptWatermarks[key] = receiptWatermarks[key].map { max($0, receiptDate) } ?? receiptDate
            if let explicitStage = attributedEvent.stageExecutionID, let explicitAgent = attributedEvent.agentExecutionID {
                receiptWatermarks[P103TimelineComposer.LanePartitionKey(stageExecutionID: explicitStage, agentExecutionID: explicitAgent, attemptIndex: attempt)] = receiptDate
            }
        }

        if attribution.isUnattributed {
            let fallbackDetail = attributedEvent.detail.isEmpty
                ? (attributedEvent.eventKind == "session_failed" ? "Session failed" : (attributedEvent.eventKind == "session_completed" ? "Session completed" : attributedEvent.detail))
                : attributedEvent.detail
            append(Self.copyEvent(from: attributedEvent, detail: fallbackDetail, chunkCount: .some(1), isStreaming: false, terminalOutcome: .some(nil), attemptIndex: .some(nil)), inspectionHold: &inspectionHold)
            return
        }

        if attributedEvent.surfaceLabel == "final_response" {
            collapseResponseChunks(matching: attributedEvent, fallbackTerminalEvent: attributedEvent, terminalDetailOverride: attributedEvent.detail, inspectionHold: &inspectionHold)
            return
        }
        if attributedEvent.eventKind == "session_completed" || attributedEvent.eventKind == "session_failed" {
            collapseResponseChunks(matching: attributedEvent, fallbackTerminalEvent: attributedEvent, terminalDetailOverride: nil, inspectionHold: &inspectionHold)
            return
        }
        if Self.isResponseChunk(attributedEvent) {
            mergeResponseChunk(attributedEvent, inspectionHold: &inspectionHold)
            return
        }
        if Self.isProviderActionCompletion(attributedEvent) {
            collapseProviderActionCompletion(attributedEvent, inspectionHold: &inspectionHold)
            return
        }
        append(attributedEvent, inspectionHold: &inspectionHold)
    }

    private mutating func append(_ event: P031RuntimeTimelineEventPresentation, inspectionHold: inout TimelineInspectionHold) {
        events.append(event)
        trimToVisibleLimit(retainingEntryIDs: inspectionHold.heldEntryIDs)
    }

    private mutating func trimToVisibleLimit(retainingEntryIDs: Set<String> = []) {
        while events.count > 40 {
            if let idx = events.indices.first(where: { !retainingEntryIDs.contains(events[$0].id) && !Self.isResponseChunk(events[$0]) })
                ?? events.indices.first(where: { !retainingEntryIDs.contains(events[$0].id) }) {
                events.remove(at: idx)
            } else {
                break
            }
        }
    }

    private mutating func mergeResponseChunk(_ event: P031RuntimeTimelineEventPresentation, inspectionHold: inout TimelineInspectionHold) {
        guard let existingIndex = events.indices.reversed().first(where: {
            Self.isResponseChunk(events[$0]) && Self.matchesAgentSession(events[$0], terminalEvent: event)
        }) else {
            append(Self.normalizedResponseChunk(event), inspectionHold: &inspectionHold)
            return
        }

        let previous = events.remove(at: existingIndex)
        let combinedRaw = (previous.rawDetail ?? previous.detail) + (event.rawDetail ?? event.detail)
        let truncated = previous.rawDetailTruncated || event.rawDetailTruncated || combinedRaw.utf8.count > Self.retainedRawResponseDetailLimitBytes
        let rawDetail = Self.boundedRawResponseDetail(combinedRaw)
        let handle = event.rawDetailHandle ?? previous.rawDetailHandle
        append(Self.copyEvent(
            from: event, id: previous.id, stageID: .some(event.stageID ?? previous.stageID),
            detail: Self.boundedLiveResponseDetail(rawDetail),
            sessionGenerationID: .some(previous.sessionGenerationID ?? event.sessionGenerationID),
            rawDetail: .some(rawDetail),
            rawDetailBytes: .some(Self.combinedRawDetailBytes(previous.rawDetailBytes, event.rawDetailBytes)),
            rawDetailTruncated: truncated, rawDetailHandle: .some(handle),
            rawDetailDigest: .some(event.rawDetailDigest ?? previous.rawDetailDigest),
            fullRawAvailable: !truncated || (handle != nil && event.fullRawAvailable && previous.fullRawAvailable),
            detailCharCount: .some(rawDetail.count),
            chunkCount: .some((previous.chunkCount ?? 1) + (event.chunkCount ?? 1)),
            isStreaming: true, isTerminal: false,
            stateLabel: .some(event.stateLabel ?? previous.stateLabel),
            terminalOutcome: .some(event.terminalOutcome ?? previous.terminalOutcome),
            attemptIndex: .some(event.attemptIndex ?? previous.attemptIndex),
            agentExecutionID: .some(event.agentExecutionID ?? previous.agentExecutionID),
            stageExecutionID: .some(event.stageExecutionID ?? previous.stageExecutionID),
            receivedAt: max(previous.receivedAt, event.receivedAt)
        ), inspectionHold: &inspectionHold)
    }

    private mutating func collapseProviderActionCompletion(_ event: P031RuntimeTimelineEventPresentation, inspectionHold: inout TimelineInspectionHold) {
        guard let incomingIdentity = Self.providerActionIdentity(for: event),
              let existingIndex = events.indices.reversed().first(where: {
                  Self.isProviderActionInProgress(events[$0])
                      && Self.matchesAgentSession(events[$0], terminalEvent: event)
                      && Self.providerActionIdentity(for: events[$0]) == incomingIdentity
              }) else {
            append(event, inspectionHold: &inspectionHold)
            return
        }

        let previous = events.remove(at: existingIndex)
        inspectionHold.transferID(from: previous.id, to: event.id)
        append(Self.copyEvent(
            from: event, stageID: .some(event.stageID ?? previous.stageID),
            sessionGenerationID: .some(event.sessionGenerationID ?? previous.sessionGenerationID),
            rawDetail: .some(event.rawDetail ?? event.detail),
            isStreaming: false, isTerminal: true,
            stateLabel: .some(event.stateLabel ?? previous.stateLabel),
            terminalOutcome: .some(nil),
            attemptIndex: .some(event.attemptIndex ?? previous.attemptIndex),
            agentExecutionID: .some(event.agentExecutionID ?? previous.agentExecutionID),
            stageExecutionID: .some(event.stageExecutionID ?? previous.stageExecutionID)
        ), inspectionHold: &inspectionHold)
    }

    private mutating func collapseResponseChunks(
        matching terminalEvent: P031RuntimeTimelineEventPresentation,
        fallbackTerminalEvent: P031RuntimeTimelineEventPresentation,
        terminalDetailOverride: String?,
        inspectionHold: inout TimelineInspectionHold
    ) {
        let matchingChunks = events.filter { Self.isResponseChunk($0) && Self.matchesAgentSession($0, terminalEvent: terminalEvent) }
        let rawDetail = Self.accumulatedResponseDetail(for: matchingChunks, override: terminalDetailOverride)
        let effectiveDetail = !rawDetail.isEmpty ? rawDetail
            : (!fallbackTerminalEvent.detail.isEmpty ? fallbackTerminalEvent.detail
                : (fallbackTerminalEvent.eventKind == "session_failed" ? "Session failed" : "Session completed"))
        let trimmedOverride = terminalDetailOverride?.trimmingCharacters(in: .whitespacesAndNewlines)
        let trimmedFallback = fallbackTerminalEvent.detail.trimmingCharacters(in: .whitespacesAndNewlines)
        let structuredSummaryCandidate = (trimmedOverride?.isEmpty == false ? trimmedOverride : nil)
            ?? (trimmedFallback.isEmpty ? nil : trimmedFallback)
        let summaryDetail = Self.summaryDetail(for: matchingChunks, rawDetail: effectiveDetail, structuredSummary: structuredSummaryCandidate)
        let truncated = matchingChunks.contains(where: \.rawDetailTruncated) || effectiveDetail.utf8.count >= Self.retainedRawResponseDetailLimitBytes
        let summaryID = "\(fallbackTerminalEvent.id):response-summary"
        for chunk in matchingChunks { inspectionHold.transferID(from: chunk.id, to: summaryID) }
        events.removeAll { Self.isResponseChunk($0) && Self.matchesAgentSession($0, terminalEvent: terminalEvent) }

        let lastChunk = matchingChunks.last ?? fallbackTerminalEvent
        let handle = lastChunk.rawDetailHandle ?? fallbackTerminalEvent.rawDetailHandle
        append(Self.copyEvent(
            from: fallbackTerminalEvent, id: summaryID,
            stageID: .some(lastChunk.stageID ?? fallbackTerminalEvent.stageID),
            title: fallbackTerminalEvent.eventKind == "session_failed" ? "Agent response failed" : "Agent response complete",
            detail: summaryDetail, surfaceLabel: "agent_summary",
            sessionGenerationID: .some(lastChunk.sessionGenerationID ?? fallbackTerminalEvent.sessionGenerationID),
            rawDetail: .some(effectiveDetail),
            rawDetailBytes: .some(Self.accumulatedRawDetailBytes(for: matchingChunks, fallback: fallbackTerminalEvent)),
            rawDetailTruncated: truncated, rawDetailHandle: .some(handle),
            rawDetailDigest: .some(lastChunk.rawDetailDigest ?? fallbackTerminalEvent.rawDetailDigest),
            fullRawAvailable: !truncated || (handle != nil && lastChunk.fullRawAvailable && fallbackTerminalEvent.fullRawAvailable),
            detailCharCount: .some(effectiveDetail.count),
            chunkCount: .some(matchingChunks.reduce(0) { $0 + ($1.chunkCount ?? 1) }),
            isStreaming: false, isTerminal: true,
            stateLabel: .some(fallbackTerminalEvent.stateLabel ?? lastChunk.stateLabel),
            terminalOutcome: .some(nil),
            attemptIndex: .some(fallbackTerminalEvent.attemptIndex ?? lastChunk.attemptIndex),
            agentExecutionID: .some(fallbackTerminalEvent.agentExecutionID ?? lastChunk.agentExecutionID),
            stageExecutionID: .some(fallbackTerminalEvent.stageExecutionID ?? lastChunk.stageExecutionID)
        ), inspectionHold: &inspectionHold)
    }

    private static func isResponseChunk(_ event: P031RuntimeTimelineEventPresentation) -> Bool {
        event.surfaceLabel == "agent_message_chunk" || event.surfaceLabel == "text_chunk"
    }

    private static func isProviderAction(_ event: P031RuntimeTimelineEventPresentation) -> Bool {
        event.surfaceLabel == "provider_activity" || event.surfaceLabel == "tool_call" || event.surfaceLabel == "tool_call_update"
    }

    private static func isProviderActionInProgress(_ event: P031RuntimeTimelineEventPresentation) -> Bool {
        isProviderAction(event) && event.detail.localizedCaseInsensitiveContains("in_progress")
    }

    private static func isProviderActionCompletion(_ event: P031RuntimeTimelineEventPresentation) -> Bool {
        isProviderAction(event) && event.detail.localizedCaseInsensitiveContains("completed")
    }

    private static func providerActionIdentity(for event: P031RuntimeTimelineEventPresentation) -> String? {
        let tokens = event.detail.components(separatedBy: CharacterSet.whitespacesAndNewlines.union(CharacterSet(charactersIn: "·'\"`()[]{}")))
        let pathTokens = tokens.compactMap { raw -> String? in
            let t = raw.trimmingCharacters(in: CharacterSet(charactersIn: ",;:"))
            guard t.contains("/") || t.contains(".") else { return nil }
            return t.split(separator: "/").last.map(String.init)
        }
        if let lastPath = pathTokens.last, !lastPath.isEmpty { return lastPath }
        let normalized = event.detail
            .replacingOccurrences(of: "in_progress", with: "", options: .caseInsensitive)
            .replacingOccurrences(of: "completed", with: "", options: .caseInsensitive)
            .trimmingCharacters(in: .whitespacesAndNewlines)
        return normalized.isEmpty ? nil : normalized
    }

    private static func combinedRawDetailBytes(_ lhs: Int?, _ rhs: Int?) -> Int? {
        guard let lhs, let rhs else { return nil }
        return boundedRawDetailBytes(lhs + rhs)
    }

    private static func accumulatedRawDetailBytes(for chunks: [P031RuntimeTimelineEventPresentation], fallback: P031RuntimeTimelineEventPresentation) -> Int? {
        guard !chunks.isEmpty else { return boundedRawDetailBytes(fallback.rawDetailBytes) }
        var total = 0
        for chunk in chunks {
            guard let bytes = chunk.rawDetailBytes else { return nil }
            total += bytes
        }
        return boundedRawDetailBytes(total)
    }

    private static func boundedRawDetailBytes(_ bytes: Int?) -> Int? { bytes.map { min($0, retainedRawResponseDetailLimitBytes) } }

    private static func normalizedResponseChunk(_ event: P031RuntimeTimelineEventPresentation) -> P031RuntimeTimelineEventPresentation {
        let incomingRaw = event.rawDetail ?? event.detail
        let truncated = event.rawDetailTruncated || incomingRaw.utf8.count > Self.retainedRawResponseDetailLimitBytes
        let rawDetail = Self.boundedRawResponseDetail(incomingRaw)
        return copyEvent(
            from: event, detail: Self.boundedLiveResponseDetail(rawDetail),
            rawDetail: .some(rawDetail), rawDetailBytes: .some(Self.boundedRawDetailBytes(event.rawDetailBytes)),
            rawDetailTruncated: truncated,
            fullRawAvailable: !truncated || (event.rawDetailHandle != nil && event.fullRawAvailable),
            detailCharCount: .some(rawDetail.count), chunkCount: .some(event.chunkCount ?? 1),
            isStreaming: true, isTerminal: false, terminalOutcome: .some(nil)
        )
    }

    private static func matchesAgentSession(
        _ event: P031RuntimeTimelineEventPresentation,
        terminalEvent: P031RuntimeTimelineEventPresentation
    ) -> Bool {
        guard event.agentID == terminalEvent.agentID else { return false }
        guard event.runID == terminalEvent.runID else { return false }
        guard event.stageID == terminalEvent.stageID else { return false }

        // Attempt index is strictly required to correlate attempts; fail-closed if either is unattributed
        guard let existingAttempt = event.attemptIndex,
              let termAttempt = terminalEvent.attemptIndex,
              existingAttempt == termAttempt else {
            return false
        }

        // Durable execution lineage compound keys must match when present on both (REL-001)
        if let existingAgentExec = event.agentExecutionID, let termAgentExec = terminalEvent.agentExecutionID {
            guard existingAgentExec == termAgentExec else { return false }
        }
        if let existingStageExec = event.stageExecutionID, let termStageExec = terminalEvent.stageExecutionID {
            guard existingStageExec == termStageExec else { return false }
        }

        // If session generations are present on both, they must also match
        if let existingGen = event.sessionGenerationID, let termGen = terminalEvent.sessionGenerationID {
            guard existingGen == termGen else { return false }
        }

        return true
    }

    private static func boundedLiveResponseDetail(_ detail: String) -> String {
        guard detail.count > liveResponseDetailLimit else { return detail }
        return String(detail.suffix(liveResponseDetailLimit))
    }

    private static func boundedRawResponseDetail(_ detail: String) -> String {
        guard detail.utf8.count > retainedRawResponseDetailLimitBytes else { return detail }

        var retained = ""
        retained.reserveCapacity(min(detail.count, retainedRawResponseDetailLimitBytes))
        for character in detail.reversed() {
            let next = String(character)
            if retained.utf8.count + next.utf8.count > retainedRawResponseDetailLimitBytes {
                break
            }
            retained.insert(character, at: retained.startIndex)
        }
        return retained
    }

    private static func accumulatedResponseDetail(
        for chunks: [P031RuntimeTimelineEventPresentation],
        override: String?
    ) -> String {
        var detail = chunks
            .map { $0.rawDetail ?? $0.detail }
            .filter { !$0.isEmpty }
            .joined()
            .trimmingCharacters(in: .whitespacesAndNewlines)
        if detail.isEmpty {
            detail = override?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        }
        return boundedRawResponseDetail(detail)
    }

    private static func summaryDetail(
        for chunks: [P031RuntimeTimelineEventPresentation],
        rawDetail: String,
        structuredSummary: String? = nil
    ) -> String {
        if let structured = structuredSummary, !structured.isEmpty {
            return structured
        }
        let chunkCount = chunks.reduce(0) { total, chunk in
            total + (chunk.chunkCount ?? 1)
        }
        let byteCount = rawDetail.utf8.count
        return "Response complete · \(chunkCount) chunk\(chunkCount == 1 ? "" : "s") · \(byteCount) byte\(byteCount == 1 ? "" : "s") retained"
    }
}

@MainActor
enum P031RuntimeTimelineSubscriptionLoop {
    static func run(
        runID: String,
        reconnectDelayNanoseconds: UInt64,
        shouldContinue: () -> Bool,
        subscribeStream: (String) throws -> AsyncThrowingStream<P031RuntimeTimelineStreamItem, Error>,
        onConnectionStateChanged: ((TimelineObservationState) -> Void)? = nil,
        onEvent: (P031RuntimeTimelineEventPresentation) -> Void
    ) async {
        var attempt = 0
        var currentState: TimelineObservationState? = nil
        let publishState: (TimelineObservationState) -> Void = { newState in
            if currentState != newState {
                currentState = newState
                onConnectionStateChanged?(newState)
            }
        }

        while !Task.isCancelled, shouldContinue() {
            do {
                let stream = try subscribeStream(runID)
                for try await item in stream {
                    try Task.checkCancellation()
                    guard shouldContinue() else { return }
                    switch item {
                    case .ready:
                        attempt = 0
                        publishState(.connected)
                    case .event(let event):
                        attempt = 0
                        publishState(.connected)
                        onEvent(event)
                    }
                }
            } catch is CancellationError {
                publishState(.disconnected(reason: "cancelled"))
                return
            } catch {
                // A dropped daemon or WebSocket connection is recoverable for the selected run.
            }

            guard !Task.isCancelled, shouldContinue() else {
                publishState(.disconnected(reason: "stopped"))
                return
            }
            attempt += 1
            publishState(.reconnecting(attempt: attempt, since: Date()))
            do {
                try await Task.sleep(nanoseconds: reconnectDelayNanoseconds)
            } catch {
                publishState(.disconnected(reason: "reconnect sleep cancelled"))
                return
            }
        }
        publishState(.disconnected(reason: "loop terminated"))
    }

    // Convenience overload for simple event-only streams
    static func run(
        runID: String,
        reconnectDelayNanoseconds: UInt64,
        shouldContinue: () -> Bool,
        subscribe: @escaping (String) throws -> AsyncThrowingStream<P031RuntimeTimelineEventPresentation, Error>,
        onConnectionStateChanged: ((TimelineObservationState) -> Void)? = nil,
        onEvent: @escaping (P031RuntimeTimelineEventPresentation) -> Void
    ) async {
        await run(
            runID: runID,
            reconnectDelayNanoseconds: reconnectDelayNanoseconds,
            shouldContinue: shouldContinue,
            subscribeStream: { runID in
                let eventStream = try subscribe(runID)
                return AsyncThrowingStream { continuation in
                    let task = Task {
                        continuation.yield(.ready)
                        do {
                            for try await event in eventStream {
                                continuation.yield(.event(event))
                            }
                            continuation.finish()
                        } catch {
                            continuation.finish(throwing: error)
                        }
                    }
                    continuation.onTermination = { _ in task.cancel() }
                }
            },
            onConnectionStateChanged: onConnectionStateChanged,
            onEvent: onEvent
        )
    }
}

enum P031RunDetailTab: String, CaseIterable, Identifiable {
    case overview, stages, artifacts, approvals, timeline, reports, system
    var id: String { rawValue }
    var title: String { rawValue.capitalized }
}

private enum P077CloseoutReadinessAnchor: Hashable { case card }

nonisolated final class P081ApprovalActionAttemptStore: @unchecked Sendable {
    private let defaults: UserDefaults
    private let storageKey: String
    private let makeID: @Sendable () -> String
    private let lock = NSLock()

    init(
        defaults: UserDefaults = .standard,
        storageKey: String = "chainworks.p081.approval-action-attempts.v1",
        makeID: @escaping @Sendable () -> String = { makeCallerRequestID() }
    ) {
        self.defaults = defaults
        self.storageKey = storageKey
        self.makeID = makeID
    }

    func idempotencyKey(for approvalID: String, action: P072ApprovalDecisionAction) -> String {
        let attemptKey = Self.attemptStorageKey(approvalID: approvalID, action: action)
        lock.lock()
        defer { lock.unlock() }

        var attempts = loadLocked()
        if let existing = attempts[attemptKey], Self.isValidCallerRequestID(existing) {
            return existing
        }

        let created = makeID()
        attempts[attemptKey] = created
        saveLocked(attempts)
        return created
    }

    func clear(approvalID: String, action: P072ApprovalDecisionAction) {
        let attemptKey = Self.attemptStorageKey(approvalID: approvalID, action: action)
        lock.lock()
        defer { lock.unlock() }

        var attempts = loadLocked()
        attempts.removeValue(forKey: attemptKey)
        saveLocked(attempts)
    }

    func clearAll() {
        lock.lock()
        defer { lock.unlock() }
        defaults.removeObject(forKey: storageKey)
    }

    private func loadLocked() -> [String: String] {
        guard let raw = defaults.dictionary(forKey: storageKey) else {
            return [:]
        }
        return raw.compactMapValues { $0 as? String }
    }

    private func saveLocked(_ attempts: [String: String]) {
        if attempts.isEmpty {
            defaults.removeObject(forKey: storageKey)
        } else {
            defaults.set(attempts, forKey: storageKey)
        }
    }

    private static func attemptStorageKey(
        approvalID: String,
        action: P072ApprovalDecisionAction
    ) -> String {
        let actionComponent: String
        switch action {
        case .approve:
            actionComponent = "approve"
        case .reject(let reason):
            actionComponent = "reject:\(escaped(reason))"
        }
        return "approval:\(escaped(approvalID))|action:\(actionComponent)"
    }

    private static func escaped(_ value: String) -> String {
        value.addingPercentEncoding(withAllowedCharacters: .alphanumerics) ?? value
    }

    private static func isValidCallerRequestID(_ value: String) -> Bool {
        let chars = Array(value)
        guard chars.count == 36 else { return false }
        for index in [8, 13, 18, 23] where chars[index] != "-" {
            return false
        }
        guard chars[14] == "4" else { return false }
        guard ["8", "9", "a", "b"].contains(chars[19]) else { return false }
        return value.unicodeScalars.allSatisfy { scalar in
            switch scalar.value {
            case 45, 48...57, 97...102:
                return true
            default:
                return false
            }
        }
    }
}

@MainActor
final class P031ThinReadDashboardModel: ObservableObject {
    @Published private(set) var runsHome: P031RunsHomePresentation?
    @Published private(set) var runDetail: P031RunDetailPresentation?
    @Published private(set) var isTopologyStaleAfterReconnect = false
    @Published private(set) var approvalInbox: P031ApprovalInboxPresentation?
    @Published private(set) var daemonLifecycle: P031DaemonLifecyclePresentation?
    @Published private(set) var schedulerHealth: SchedulerHealthReadback?
    @Published private(set) var isLoading = false
    @Published private(set) var isRestartingDaemon = false
    @Published private(set) var resolvingApprovalIDs: Set<String> = []
    @Published private(set) var approvalActionError: String?
    @Published private(set) var daemonRestartError: String?
    @Published private(set) var selectedRunID: String?
    @Published private(set) var runtimeTimelineEvents: [P031RuntimeTimelineEventPresentation] = []
    @Published private(set) var escalationAttentionSnapshots: [EscalationSnapshot] = []

    var totalPendingApprovalCount: Int {
        approvalInbox?.rows.count ?? 0
    }

    private let loadRunsHomeAction: @Sendable (P031FreshnessSnapshot, Bool) async -> P031RunsHomePresentation
    private let loadRunDetailAction: @Sendable (String, P031FreshnessSnapshot) async -> P031RunDetailPresentation
    private let loadArtifactPreviewAction: (String) async -> P031ArtifactViewerPresentation?
    private let resolveTimelineRawDetailAction: @Sendable (String) async -> P031TimelineRawDetailReadModel
    private let loadApprovalInboxAction: @Sendable (P031FreshnessSnapshot) async -> P031ApprovalInboxPresentation
    private let loadDaemonLifecycleAction: @Sendable (P031FreshnessSnapshot) async -> P031DaemonLifecyclePresentation
    private let loadSchedulerHealthAction: @Sendable () async -> SchedulerHealthReadback?
    private let subscribeRunStatusAction: @Sendable (String, P031FreshnessSnapshot) throws -> AsyncThrowingStream<P031RunStatusSubscriptionPresentation, Error>
    private let subscribeAllRunStatusAction: @Sendable (P031FreshnessSnapshot) throws -> AsyncThrowingStream<P031RunStatusSubscriptionPresentation, Error>
    private let subscribeRuntimeTimelineAction: @Sendable (String) throws -> AsyncThrowingStream<P031RuntimeTimelineEventPresentation, Error>
    private let subscribeRuntimeTimelineStreamAction: @Sendable (String) throws -> AsyncThrowingStream<P031RuntimeTimelineStreamItem, Error>
    private let settleApprovalAction: @Sendable (String, P072ApprovalDecisionAction) async -> String?
    private let restartDaemonAction: @MainActor @Sendable () async -> String?
    private let bundledDaemonBuildSHAAction: @Sendable () -> String?

    private var didLoad = false
    private var runsFreshness = P031FreshnessSnapshot(state: .refreshing)
    private var runDetailFreshness = P031FreshnessSnapshot(state: .refreshing)
    private var approvalFreshness = P031FreshnessSnapshot(state: .refreshing)
    private var daemonFreshness = P031FreshnessSnapshot(state: .refreshing)
    private var runStatusSubscriptionTask: Task<Void, Never>?
    private var allRunStatusSubscriptionTask: Task<Void, Never>?
    private var runtimeTimelineSubscriptionTask: Task<Void, Never>?
    private var runtimeTimelinePublishTask: Task<Void, Never>?
    private var subscribedRunID: String?
    private var subscribedRuntimeTimelineRunID: String?
    private var runtimeTimelineBuffer = P036RuntimeTimelineBuffer()
    private var selectionEpoch: Int = 0
    private var detailRequestEpoch: Int = 0
    private var subscriptionEpoch: Int = 0
    private var reconnectDetailTask: Task<Void, Never>?

    var timelineReceiptWatermarks: [P103TimelineComposer.LanePartitionKey: Date] {
        runtimeTimelineBuffer.receiptWatermarks
    }
    @Published private(set) var timelineObservationState: TimelineObservationState = .connected
    @Published private(set) var timelineInspectionHold = TimelineInspectionHold()
    private var runtimeTimelineLastPublish = Date.distantPast
    private let runtimeTimelineFlushInterval: TimeInterval
    private let runtimeTimelineReconnectDelayNanoseconds: UInt64 = 1_000_000_000
    private var escalationAttentionObserverID: UUID?

    func updateTimelineInspectionHold(entryID: String?) {
        let entry = entryID.flatMap { id in runtimeTimelineEvents.first { $0.id == id } }
        timelineInspectionHold.updateForInspected(entry: entry?.toTimelineEntry(includeEventKind: false))
    }

    func updateTimelineFocusedHold(entryID: String?) {
        timelineInspectionHold.updateForFocused(entryID: entryID)
    }

    func clearTimelineInspectionHold() {
        timelineInspectionHold.clear()
        P103UICounters.shared.recordAutoscrollInspectionProtection(held: false)
    }

    var daemonSchemaMismatchMessage: String? {
        [
            runsHome?.errorDescription,
            runDetail?.errorDescription,
            approvalInbox?.errorDescription,
            daemonLifecycle?.errorDescription,
        ]
        .compactMap { $0 }
        .first(where: P031ReadErrorPresenter.isSchemaMismatchDescription)
    }

    var daemonBuildMismatchMessage: String? {
        guard let liveBuildSHA = daemonLifecycle?.buildSHA?.trimmingCharacters(in: .whitespacesAndNewlines),
              !liveBuildSHA.isEmpty,
              let bundledBuildSHA = bundledDaemonBuildSHAAction()?.trimmingCharacters(in: .whitespacesAndNewlines),
              !bundledBuildSHA.isEmpty,
              !Self.buildSHA(liveBuildSHA, matches: bundledBuildSHA)
        else {
            return nil
        }
        return "Live daemon build \(liveBuildSHA) does not match bundled daemon build \(bundledBuildSHA). Restart daemon to load the bundled control plane."
    }

    init<Store: P031WorkflowReadStore>(
        coordinator: P031ThinWorkflowScreenCoordinator<Store>,
        settleApprovalAction: @escaping @Sendable (String, P072ApprovalDecisionAction) async -> String? = { _, _ in
            "Approval write path is unavailable in this build."
        },
        restartDaemonAction: @escaping @MainActor @Sendable () async -> String? = {
            await P031ThinReadDashboardModel.restartPackagedDaemon()
        },
        bundledDaemonBuildSHAAction: @escaping @Sendable () -> String? = {
            P031ThinReadDashboardModel.bundledDaemonBuildSHA()
        },
        loadSchedulerHealthAction: @escaping @Sendable () async -> SchedulerHealthReadback? = { nil },
        runtimeTimelineFlushInterval: TimeInterval = 2.0
    ) {
        self.settleApprovalAction = settleApprovalAction
        self.restartDaemonAction = restartDaemonAction
        self.bundledDaemonBuildSHAAction = bundledDaemonBuildSHAAction
        self.loadSchedulerHealthAction = loadSchedulerHealthAction
        self.runtimeTimelineFlushInterval = runtimeTimelineFlushInterval
        loadRunsHomeAction = { currentFreshness, showFirstRunOrientation in
            await coordinator.loadRunsHome(
                currentFreshness: currentFreshness,
                showFirstRunOrientation: showFirstRunOrientation
            )
        }
        loadRunDetailAction = { runID, currentFreshness in
            await coordinator.loadRunDetail(runID: runID, currentFreshness: currentFreshness)
        }
        loadArtifactPreviewAction = { artifactID in
            await coordinator.loadArtifactPreview(artifactID: artifactID)
        }
        resolveTimelineRawDetailAction = { handle in
            await coordinator.resolveTimelineRawDetail(handle: handle)
        }
        loadApprovalInboxAction = { currentFreshness in
            await coordinator.loadApprovalInbox(currentFreshness: currentFreshness)
        }
        loadDaemonLifecycleAction = { currentFreshness in
            await coordinator.loadDaemonLifecycle(currentFreshness: currentFreshness)
        }
        let subscriptionCoordinator = P031ThinWorkflowSubscriptionCoordinator(store: coordinator.store)
        subscribeRunStatusAction = { runID, currentFreshness in
            try subscriptionCoordinator.runStatusPresentations(
                runID: runID,
                currentFreshness: currentFreshness
            )
        }
        subscribeAllRunStatusAction = { currentFreshness in
            try subscriptionCoordinator.allRunStatusPresentations(
                currentFreshness: currentFreshness
            )
        }
        subscribeRuntimeTimelineAction = { runID in
            try subscriptionCoordinator.runtimeTimelinePresentations(runID: runID)
        }
        subscribeRuntimeTimelineStreamAction = { runID in
            try subscriptionCoordinator.runtimeTimelineStream(runID: runID)
        }
    }

    deinit {
        runStatusSubscriptionTask?.cancel()
        allRunStatusSubscriptionTask?.cancel()
        runtimeTimelineSubscriptionTask?.cancel()
        runtimeTimelinePublishTask?.cancel()
    }

    static func bootstrap(
        approvalActionAttemptStore: P081ApprovalActionAttemptStore = P081ApprovalActionAttemptStore()
    ) -> P031ThinReadDashboardModel {
        let endpoint = DaemonClientEndpoint.operatorDefault()
        let guideResource = P031OperatorWritePathGuideBootstrap.load()
        let store = P031GraphQLWorkflowReadStore(
            readTransport: P031URLSessionGraphQLReadTransport(endpoint: endpoint),
            subscriptionTransport: P031URLSessionGraphQLSubscriptionTransport(endpoint: endpoint)
        )
        let approvalMutationClient = P072ApprovalMutationClient(
            transport: P031URLSessionGraphQLReadTransport(endpoint: endpoint)
        )
        let coordinator = P031ThinWorkflowScreenCoordinator(
            store: store,
            writePathGuideData: guideResource.data
        )
        let lifecycleClient = DaemonLifecycleClient(endpoint: endpoint)
        return P031ThinReadDashboardModel(
            coordinator: coordinator,
            settleApprovalAction: { approvalID, action in
                do {
                    let idempotencyKey = approvalActionAttemptStore.idempotencyKey(
                        for: approvalID,
                        action: action
                    )
                    switch action {
                    case .approve:
                        _ = try await approvalMutationClient.approve(
                            approvalID: approvalID,
                            idempotencyKey: idempotencyKey
                        )
                    case .reject(let reason):
                        _ = try await approvalMutationClient.reject(
                            approvalID: approvalID,
                            reason: reason,
                            idempotencyKey: idempotencyKey
                        )
                    }
                    approvalActionAttemptStore.clear(approvalID: approvalID, action: action)
                    return nil
                } catch {
                    // On error the key is retained so the next retry reuses the same key.
                    return P031ReadErrorPresenter.description(for: error)
                }
            },
            loadSchedulerHealthAction: {
                try? await lifecycleClient.schedulerReadback()
            }
        )
    }

#if DEBUG
    nonisolated private static func emptyStream<T>() -> AsyncThrowingStream<T, Error> {
        AsyncThrowingStream { $0.finish() }
    }

    static func testLoaded(runDetail: P031RunDetailPresentation) -> P031ThinReadDashboardModel {
        let f = runDetail.freshness
        return P031ThinReadDashboardModel(
            runsHome: P031RunsHomePresentation(orientation: nil, rows: [], freshness: f, refreshFeedbackText: runDetail.refreshFeedbackText, emptyStateTitle: nil, errorDescription: nil),
            runDetail: runDetail,
            approvalInbox: P031ApprovalInboxPresentation(rows: [], freshness: f, refreshFeedbackText: "No pending approvals", emptyStateTitle: "No approvals", errorDescription: nil),
            daemonLifecycle: P031DaemonLifecyclePresentation(state: .ready, buildSHA: nil, pid: nil, uptimeSeconds: nil, title: "Control plane daemon", detailLabel: "Test fixture", badgeLabels: ["Running"], copyItems: [], freshness: f, refreshFeedbackText: "Live projection", errorDescription: nil),
            selectedRunID: runDetail.runID ?? "test-run"
        )
    }

    static func previewLoaded() -> P031ThinReadDashboardModel { previewLoaded(includeCloseoutReadiness: false) }
    static func previewLoadedWithCloseoutReadiness() -> P031ThinReadDashboardModel { previewLoaded(includeCloseoutReadiness: true) }

    private static func previewLoaded(includeCloseoutReadiness: Bool) -> P031ThinReadDashboardModel {
        let freshness = P031FreshnessSnapshot(state: .live, lastCheckedAt: Date())
        let runID = "preview-run-proposal-review"
        let detail = previewRunDetail(runID: runID, freshness: freshness, artifacts: previewArtifacts(freshness: freshness), includeCloseoutReadiness: includeCloseoutReadiness)
        let runsHome = P031RunsHomePresentation(
            orientation: nil,
            rows: [
                P031RunsHomeRowPresentation(
                    runID: runID, title: "Proposal review run", workflowLabel: "chainworks_proposal_review",
                    statusLabel: "Running", progressLabel: "13 stages, 48 artifacts", pendingApprovalsLabel: nil,
                    closeoutReadinessSignalLabel: detail.closeoutReadiness?.compactSignalLabel,
                    implementationCompletionSignalLabel: detail.implementationCompletion?.compactSignalLabel,
                    sideEffectSignalLabel: detail.sideEffectReadback?.compactSignalLabel,
                    freshnessState: .live, accessibilityLabel: "Proposal review run, running",
                    rawStatus: "running", failedStages: 0, pendingApprovals: 0
                ),
                P031RunsHomeRowPresentation(
                    runID: "preview-run-implementation", title: "Implementation closeout", workflowLabel: "chainworks_implementation",
                    statusLabel: "Completed", progressLabel: "9 stages, 31 artifacts", pendingApprovalsLabel: nil,
                    closeoutReadinessSignalLabel: nil, freshnessState: .live,
                    accessibilityLabel: "Implementation closeout, completed",
                    rawStatus: "completed", failedStages: 0, pendingApprovals: 0
                ),
            ],
            freshness: freshness, refreshFeedbackText: "Live projection", emptyStateTitle: nil, errorDescription: nil
        )
        let approvals = P031ApprovalInboxPresentation(rows: [], freshness: freshness, refreshFeedbackText: "No pending approvals", emptyStateTitle: "No approvals", errorDescription: nil)
        let daemon = P031DaemonLifecyclePresentation(state: .ready, buildSHA: "preview", pid: 1234, uptimeSeconds: 3600, title: "Control plane daemon", detailLabel: "Running on local GraphQL endpoint", badgeLabels: ["Running", "Live"], copyItems: [], freshness: freshness, refreshFeedbackText: "Live projection", errorDescription: nil)
        return P031ThinReadDashboardModel(runsHome: runsHome, runDetail: detail, approvalInbox: approvals, daemonLifecycle: daemon, selectedRunID: runID)
    }

    private init(
        runsHome: P031RunsHomePresentation, runDetail: P031RunDetailPresentation,
        approvalInbox: P031ApprovalInboxPresentation, daemonLifecycle: P031DaemonLifecyclePresentation,
        selectedRunID: String
    ) {
        loadRunsHomeAction = { _, _ in runsHome }
        loadRunDetailAction = { _, _ in runDetail }
        loadArtifactPreviewAction = { id in runDetail.artifactViewerRows.first { $0.artifactID == id } }
        resolveTimelineRawDetailAction = { _ in
            P031TimelineRawDetailReadModel(status: .missing, rawDetail: nil, rawDetailBytes: nil, rawDetailDigest: nil, errorReason: .handleNotFound)
        }
        loadApprovalInboxAction = { _ in approvalInbox }
        loadDaemonLifecycleAction = { _ in daemonLifecycle }
        subscribeRunStatusAction = { _, _ in Self.emptyStream() }
        subscribeAllRunStatusAction = { _ in Self.emptyStream() }
        subscribeRuntimeTimelineAction = { _ in Self.emptyStream() }
        subscribeRuntimeTimelineStreamAction = { _ in Self.emptyStream() }
        settleApprovalAction = { _, _ in nil }
        restartDaemonAction = { nil }
        bundledDaemonBuildSHAAction = { "preview" }
        loadSchedulerHealthAction = { nil }
        runtimeTimelineFlushInterval = 2.0
        self.runsHome = runsHome; self.runDetail = runDetail; self.approvalInbox = approvalInbox
        self.daemonLifecycle = daemonLifecycle; self.selectedRunID = selectedRunID
        runsFreshness = runsHome.freshness; runDetailFreshness = runDetail.freshness
        approvalFreshness = approvalInbox.freshness; daemonFreshness = daemonLifecycle.freshness
        didLoad = true
    }

    private static func previewRunDetail(
        runID: String, freshness: P031FreshnessSnapshot,
        artifacts: [P031ArtifactViewerPresentation], includeCloseoutReadiness: Bool = false
    ) -> P031RunDetailPresentation {
        let transitions = [
            P031StageTransitionPresentation(stageExecutionID: "stage-iteration-11-attempt-1", stageTitle: "Proposal reviewed", statusText: "Skipped", attemptText: "Iteration 11, attempt 1", startedLabel: "Started: 2026-05-09 09:12", completedLabel: "Completed: 2026-05-09 09:12", durationLabel: "Duration: 8s", connectorState: .pending, evidenceLabels: ["Artifacts", "Skipped"], accessibilityLabel: "Proposal reviewed, iteration 11 attempt 1, skipped"),
            P031StageTransitionPresentation(stageExecutionID: "stage-iteration-11-attempt-6", stageTitle: "Proposal reviewed", statusText: "Completed", attemptText: "Iteration 11, attempt 6", startedLabel: "Started: 2026-05-09 09:30", completedLabel: "Completed: 2026-05-09 09:34", durationLabel: "Duration: 4m 18s", connectorState: .completed, evidenceLabels: ["Artifacts", "Validation", "Completed"], accessibilityLabel: "Proposal reviewed, iteration 11 attempt 6, completed"),
            P031StageTransitionPresentation(stageExecutionID: "stage-iteration-13-attempt-1", stageTitle: "Proposal reviewed", statusText: "Running", attemptText: "Iteration 13, attempt 1", startedLabel: "Started: 2026-05-09 10:02", completedLabel: nil, durationLabel: "Duration: 2m 41s", connectorState: .running, evidenceLabels: ["Artifacts"], accessibilityLabel: "Proposal reviewed, iteration 13 attempt 1, running"),
        ]
        return P031RunDetailPresentation(
            title: "Proposal review run", workflowLabel: "chainworks_proposal_review", statusLabel: "Running",
            progressLabel: "3 visible stages, 48 artifacts", pendingApprovalsLabel: nil, rolloutDecisionSummary: nil,
            ideaContext: P031IdeaContextPresentation(id: "idea-preview", title: "Improve artifact navigation", statusLabel: "In review", projectKey: "P031", body: "Make repeated artifacts understandable across iterations and attempts.", createdAt: "2026-04-30", archivedAt: nil, accessibilityLabel: "Improve artifact navigation"),
            stageTransitions: transitions, approvalRows: [], artifactRows: [], artifactViewerRows: artifacts, reportRows: [],
            catalogContext: P031CatalogContextPresentation(workflowID: "chainworks_proposal_review", workflowTitle: "Proposal review", workflowSnapshotHash: "preview-workflow", catalogSnapshotHash: "preview-catalog", statusText: "Catalog snapshot available", accessibilityLabel: "Proposal review catalog snapshot available"),
            closeoutReadiness: includeCloseoutReadiness ? previewCloseoutReadiness(runID: runID) : nil,
            implementationCompletion: previewImplementationCompletion(),
            freshness: freshness, refreshFeedbackText: "Live projection", emptyStateTitle: nil, errorDescription: nil,
            rawStatus: "running", failedStages: 0
        )
    }

    private static func previewCloseoutReadiness(runID: String) -> P077CloseoutReadinessPresentation? {
        let json = """
        {"run_id":"\(runID)","stage_id":"state_9_implementation_reviewed","readiness_status":"not_ready","readiness_decision":"return_to_code_refine","readiness_generation_id":"abcdef1234567890","readiness_mode":"enforcement","gate_status":"failed","gate_generation_id":"gateabcdef123456","audit_status":"not_ready","diagnostic_reason":"proposal-077 gate failed","primary_unblock":"Fix implementation blockers","code_blocker_count":2,"handoff_count":0,"risk_settlement_required":false,"accepted_risk_count":0,"fingerprint_hash":"sha256:fixture","summary":"Fix implementation blockers","synthesized_at":"2026-05-06T09:55:45Z","is_applicable":true}
        """
        guard let data = json.data(using: .utf8),
              let summary = try? JSONDecoder().decode(P077CloseoutReadinessSummaryReadModel.self, from: data)
        else { return nil }
        return P077CloseoutReadinessPresenter.presentation(for: summary)
    }

    private static func previewImplementationCompletion() -> P088ImplementationCompletionPresentation {
        P088ImplementationCompletionPresenter.presentation(for: P088ImplementationCompletionReadModel(
            status: .known(value: "partial_evidence"), failureClass: "work_completed_missing_current_attempt_outputs",
            workChangeKind: "current_attempt_diff", activationSource: "declared_output_settlement_failed",
            ingestionBoundaryFailure: .known(value: "chainworks_output_not_extracted"), completionTurnAttempted: true,
            completionTurnResult: .known(value: "failed_missing_outputs"), terminalResponseStatus: "completed",
            completionTextCaptures: [], freshRequiredOutputCount: 1, staleRequiredOutputCount: 1,
            missingRequiredOutputCount: 2, controlPlaneOutputCount: 1,
            receiptArtifactPath: ".chainworks/p088/receipt.json", failedStageEvidencePath: ".chainworks/p088/failed-stage.json",
            nextOperatorAction: .known(value: "fix_chainworks_output_extraction")
        ))
    }

    private static func previewArtifacts(freshness: P031FreshnessSnapshot) -> [P031ArtifactViewerPresentation] {
        [
            previewArtifact(id: "artifact-review-summary-11-1", stageID: "state_4_proposal_reviewed", stageExecutionID: "stage-iteration-11-attempt-1", iteration: 11, attempt: 1, title: "proposal_review_summary", contractID: "proposal_review_summary_v2", content: "# Review summary\n\nSkipped attempt retained its artifact set for audit history.", freshness: freshness),
            previewArtifact(id: "artifact-review-summary-11-6", stageID: "state_4_proposal_reviewed", stageExecutionID: "stage-iteration-11-attempt-6", iteration: 11, attempt: 6, title: "proposal_review_summary", contractID: "proposal_review_summary_v2", content: "# Review summary\n\nThe latest completed attempt includes validation and closeout notes.", freshness: freshness),
            previewArtifact(id: "artifact-review-corpus-11-6", stageID: "state_4_proposal_reviewed", stageExecutionID: "stage-iteration-11-attempt-6", iteration: 11, attempt: 6, title: "review_corpus_bundle", contractID: "review_corpus_bundle_v1", content: "{\n  \"documents\": 12,\n  \"latestReport\": \"proposal_review_summary\"\n}", freshness: freshness),
            previewArtifact(id: "artifact-review-summary-13-1", stageID: "state_4_proposal_reviewed", stageExecutionID: "stage-iteration-13-attempt-1", iteration: 13, attempt: 1, title: "proposal_review_summary", contractID: "proposal_review_summary_v2", content: "# Running review\n\nThis attempt is still collecting artifacts.", freshness: freshness),
        ]
    }

    private static func previewArtifact(
        id: String, stageID: String, stageExecutionID: String, iteration: Int, attempt: Int,
        title: String, contractID: String, content: String, freshness: P031FreshnessSnapshot
    ) -> P031ArtifactViewerPresentation {
        let isJSON = title == "review_corpus_bundle"
        let fmt = isJSON ? "json" : "markdown"
        return P031ArtifactViewerPresentation(
            artifactID: id, stageID: stageID, stageExecutionID: stageExecutionID, stageLabel: "Proposal reviewed",
            iteration: iteration, attemptNumber: attempt, agentID: "lead_orchestrator", contractID: contractID,
            format: fmt, title: title, subtitle: "\(contractID) / \(fmt) / lead_orchestrator",
            renderMode: isJSON ? .json : .markdown, payloadState: .available,
            preparedPreview: ArtifactPreviewPolicy.prepare(content: content, intent: isJSON ? .jsonTree(rescuedFrom: nil) : .markdownDocument),
            unavailableReason: nil, freshnessState: freshness.state,
            accessibilityLabel: "\(title), iteration \(iteration), attempt \(attempt)"
        )
    }
#endif

    func loadIfNeeded() async {
        ensureEscalationAttentionObserver()
        startAllRunEscalationAttentionSubscription()
        guard !didLoad else { return }
        didLoad = true
        await refreshAll()
    }

    func refreshAll() async {
        ensureEscalationAttentionObserver()
        startAllRunEscalationAttentionSubscription()
        guard !isLoading else { return }
        isLoading = true
        defer { isLoading = false }

        async let runsTask = loadRunsHomeAction(runsFreshness, false)
        async let approvalsTask = loadApprovalInboxAction(approvalFreshness)
        async let daemonTask = loadDaemonLifecycleAction(daemonFreshness)
        async let schedulerTask = loadSchedulerHealthAction()

        let runsPresentation = await runsTask
        let approvalsPresentation = await approvalsTask
        let daemonPresentation = await daemonTask
        let schedulerResult = await schedulerTask

        runsFreshness = runsPresentation.freshness
        approvalFreshness = approvalsPresentation.freshness
        daemonFreshness = daemonPresentation.freshness

        runsHome = runsPresentation
        approvalInbox = approvalsPresentation
        daemonLifecycle = daemonPresentation
        schedulerHealth = schedulerResult

        let availableRunIDs = runsPresentation.rows.map { $0.runID }
        if let selectedRunID, availableRunIDs.contains(selectedRunID) {
            let currentSelectionEpoch = selectionEpoch
            await loadRunDetail(for: selectedRunID, expectedSelectionEpoch: currentSelectionEpoch)
            startLiveSubscriptions(for: selectedRunID)
        } else if let firstRunID = availableRunIDs.first {
            selectionEpoch += 1
            let currentSelectionEpoch = selectionEpoch
            selectedRunID = firstRunID
            await loadRunDetail(for: firstRunID, expectedSelectionEpoch: currentSelectionEpoch)
            startLiveSubscriptions(for: firstRunID)
        } else {
            selectedRunID = nil
            runDetail = nil
            stopLiveSubscriptions()
        }
        await refreshEscalationAttentionSnapshots(for: availableRunIDs)
    }

    func selectRun(_ runID: String) {
        guard selectedRunID != runID else { return }
        selectionEpoch += 1
        let currentSelectionEpoch = selectionEpoch
        P036UICounters.shared.recordOperatorTaskAttempt(
            taskID: "runs.select_run",
            result: "started",
            blockedReason: nil
        )
        selectedRunID = runID
        runDetail = nil
        isTopologyStaleAfterReconnect = false
        resetRuntimeTimelineBuffer()
        reconnectDetailTask?.cancel()
        reconnectDetailTask = nil
        startLiveSubscriptions(for: runID)
        Task { await loadRunDetail(for: runID, expectedSelectionEpoch: currentSelectionEpoch) }
    }

    func loadArtifactPreview(artifactID: String) async -> P031ArtifactViewerPresentation? {
        let preview = await loadArtifactPreviewAction(artifactID)
        P036UICounters.shared.recordOperatorTaskAttempt(
            taskID: "runs.load_artifact_preview",
            result: preview == nil ? "blocked" : "succeeded",
            blockedReason: preview == nil ? "payload_unavailable" : nil
        )
        return preview
    }

    func resolveTimelineRawDetail(handle: String) async -> P031TimelineRawDetailReadModel {
        await resolveTimelineRawDetailAction(handle)
    }

    func isResolvingApproval(_ approvalID: String) -> Bool {
        resolvingApprovalIDs.contains(approvalID)
    }

    func settleApproval(_ approvalID: String, action: P072ApprovalDecisionAction) async {
        guard !resolvingApprovalIDs.contains(approvalID) else {
            P036UICounters.shared.recordOperatorTaskAttempt(
                taskID: "runs.settle_approval",
                result: "blocked",
                blockedReason: "already_resolving"
            )
            return
        }
        resolvingApprovalIDs.insert(approvalID)
        approvalActionError = nil
        defer { resolvingApprovalIDs.remove(approvalID) }

        if let error = await settleApprovalAction(approvalID, action) {
            approvalActionError = error
            P036UICounters.shared.recordOperatorTaskAttempt(
                taskID: "runs.settle_approval",
                result: "blocked",
                blockedReason: "write_failed"
            )
            return
        }
        P036UICounters.shared.recordOperatorTaskAttempt(
            taskID: "runs.settle_approval",
            result: "succeeded",
            blockedReason: nil
        )
        await refreshAll()
    }

    func restartDaemonForSchemaMismatch() async {
        await restartDaemonForUpdateRequired()
    }

    func restartDaemonForUpdateRequired() async {
        guard !isRestartingDaemon else {
            P036UICounters.shared.recordOperatorTaskAttempt(
                taskID: "system.restart_daemon",
                result: "blocked",
                blockedReason: "already_restarting"
            )
            return
        }
        isRestartingDaemon = true
        daemonRestartError = nil
        defer { isRestartingDaemon = false }

        if let error = await restartDaemonAction() {
            daemonRestartError = error
            P036UICounters.shared.recordOperatorTaskAttempt(
                taskID: "system.restart_daemon",
                result: "blocked",
                blockedReason: "restart_failed"
            )
            return
        }
        P036UICounters.shared.recordOperatorTaskAttempt(
            taskID: "system.restart_daemon",
            result: "succeeded",
            blockedReason: nil
        )
        await refreshAll()
    }

    func refreshDaemonLifecycle() async {
        let presentation = await loadDaemonLifecycleAction(daemonFreshness)
        daemonFreshness = presentation.freshness
        daemonLifecycle = presentation

        let schedulerResult = await loadSchedulerHealthAction()
        schedulerHealth = schedulerResult
    }

    private func loadRunDetail(for runID: String, expectedSelectionEpoch: Int? = nil) async {
        detailRequestEpoch += 1
        let thisDetailEpoch = detailRequestEpoch
        let targetSelectionEpoch = expectedSelectionEpoch ?? selectionEpoch
        ensureEscalationAttentionObserver()
        let presentation = await loadRunDetailAction(runID, runDetailFreshness)
        guard selectedRunID == runID,
              selectionEpoch == targetSelectionEpoch,
              detailRequestEpoch == thisDetailEpoch else { return }

        // OPS-002: Preserve clientObservedAt for unchanged active agents across refetches
        var adjustedEntries = presentation.activeAgentTimelineEntries
        if let existing = runDetail, existing.runID == runID {
            adjustedEntries = adjustedEntries.map { newEntry in
                if let old = existing.activeAgentTimelineEntries.first(where: {
                    $0.agentID == newEntry.agentID &&
                    $0.agentExecutionID == newEntry.agentExecutionID &&
                    $0.stageExecutionID == newEntry.stageExecutionID &&
                    $0.attemptIndex == newEntry.attemptIndex
                }) {
                    let hasChanged = old.status != newEntry.status
                        || old.eventCount != newEntry.eventCount
                        || old.timestamp != newEntry.timestamp
                    if !hasChanged {
                        return newEntry.withClientObservedAt(old.clientObservedAt)
                    }
                }
                return newEntry
            }
        }

        runDetailFreshness = presentation.freshness
        runDetail = presentation.withActiveAgentTimelineEntries(adjustedEntries)
        isTopologyStaleAfterReconnect = false
        if presentation.escalationChains.isEmpty {
            EscalationReadAdapterRegistry.shared.reset(runId: runID)
        } else {
            EscalationReadAdapterRegistry.shared.applyChains(presentation.escalationChains, for: runID)
        }
    }

    private func refreshEscalationAttentionSnapshots(for runIDs: [String]) async {
        ensureEscalationAttentionObserver()
        let uniqueRunIDs = Array(Set(runIDs)).sorted()
        guard !uniqueRunIDs.isEmpty else {
            EscalationReadAdapterRegistry.shared.applyVisibleRunChains([:])
            return
        }

        var chainsByRunID: [String: [EscalationChainStateDTO]] = [:]
        for runID in uniqueRunIDs {
            if selectedRunID == runID, let runDetail {
                chainsByRunID[runID] = runDetail.escalationChains
            } else {
                let presentation = await loadRunDetailAction(runID, runDetailFreshness)
                chainsByRunID[runID] = presentation.escalationChains
            }
        }
        EscalationReadAdapterRegistry.shared.applyVisibleRunChains(chainsByRunID)
    }

    private func ensureEscalationAttentionObserver() {
        guard escalationAttentionObserverID == nil else { return }
        escalationAttentionObserverID = EscalationReadAdapterRegistry.shared.addAttentionObserver { [weak self] snapshots in
            self?.escalationAttentionSnapshots = snapshots
        }
    }

    private func startLiveSubscriptions(for runID: String) {
        startAllRunEscalationAttentionSubscription()
        startRunStatusSubscription(for: runID)
        startRuntimeTimelineSubscription(for: runID)
    }

    private func startAllRunEscalationAttentionSubscription() {
        guard allRunStatusSubscriptionTask == nil else { return }
        let freshness = runsFreshness
        allRunStatusSubscriptionTask = Task { [weak self] in
            guard let self else { return }
            do {
                let stream = try self.subscribeAllRunStatusAction(freshness)
                for try await _ in stream {
                    try Task.checkCancellation()
                    await self.refreshEscalationAttentionFromAllRuns()
                }
            } catch is CancellationError {
                return
            } catch {
                return
            }
        }
    }

    private func startRunStatusSubscription(for runID: String) {
        guard subscribedRunID != runID || runStatusSubscriptionTask == nil || runStatusSubscriptionTask?.isCancelled == true else { return }
        runStatusSubscriptionTask?.cancel()
        subscribedRunID = runID
        let freshness = runDetailFreshness
        let currentSelectionEpoch = selectionEpoch
        runStatusSubscriptionTask = Task { [weak self] in
            guard let self else { return }
            do {
                let stream = try self.subscribeRunStatusAction(runID, freshness)
                for try await event in stream {
                    try Task.checkCancellation()
                    guard self.selectedRunID == runID, self.selectionEpoch == currentSelectionEpoch else { return }
                    await self.refreshSelectedRunAfterSubscriptionEvent(runID: event.runID)
                }
            } catch is CancellationError {
                return
            } catch {
                guard self.selectedRunID == runID, self.selectionEpoch == currentSelectionEpoch else { return }
                await self.refreshSelectedRunAfterSubscriptionEvent(runID: runID)
            }
        }
    }

    private func handleTimelineReconnectOrGap(runID: String, expectedSelectionEpoch: Int) {
        isTopologyStaleAfterReconnect = true
        runtimeTimelineBuffer.invalidateUnprovenAttribution()
        reconnectDetailTask?.cancel()
        reconnectDetailTask = Task { [weak self] in
            await self?.loadRunDetail(for: runID, expectedSelectionEpoch: expectedSelectionEpoch)
        }
    }

    private func startRuntimeTimelineSubscription(for runID: String) {
        guard subscribedRuntimeTimelineRunID != runID || runtimeTimelineSubscriptionTask == nil || runtimeTimelineSubscriptionTask?.isCancelled == true else { return }
        runtimeTimelineSubscriptionTask?.cancel()
        subscribedRuntimeTimelineRunID = runID
        subscriptionEpoch += 1
        let thisSubEpoch = subscriptionEpoch
        let thisSelEpoch = selectionEpoch
        let isCurrent: @MainActor () -> Bool = { [weak self] in
            guard let self else { return false }
            return self.selectedRunID == runID && self.subscribedRuntimeTimelineRunID == runID
                && self.subscriptionEpoch == thisSubEpoch && self.selectionEpoch == thisSelEpoch
        }
        resetRuntimeTimelineBuffer()
        timelineObservationState = .connecting
        runtimeTimelineSubscriptionTask = Task { [weak self] in
            guard let self else { return }
            await P031RuntimeTimelineSubscriptionLoop.run(
                runID: runID,
                reconnectDelayNanoseconds: self.runtimeTimelineReconnectDelayNanoseconds,
                shouldContinue: isCurrent,
                subscribeStream: self.subscribeRuntimeTimelineStreamAction,
                onConnectionStateChanged: { [weak self] state in
                    guard let self, isCurrent() else { return }
                    self.timelineObservationState = state
                    if state.isReconnecting {
                        self.handleTimelineReconnectOrGap(runID: runID, expectedSelectionEpoch: thisSelEpoch)
                    }
                },
                onEvent: { [weak self] event in
                    guard let self, isCurrent() else { return }
                    if event.gapDetected {
                        self.handleTimelineReconnectOrGap(runID: runID, expectedSelectionEpoch: thisSelEpoch)
                    }
                    self.recordRuntimeTimelineEvent(event)
                }
            )
        }
    }

    private func stopLiveSubscriptions() {
        stopRunStatusSubscription()
        runtimeTimelineSubscriptionTask?.cancel()
        runtimeTimelineSubscriptionTask = nil
        reconnectDetailTask?.cancel()
        reconnectDetailTask = nil
        runtimeTimelinePublishTask?.cancel()
        runtimeTimelinePublishTask = nil
        subscribedRuntimeTimelineRunID = nil
        timelineObservationState = .disconnected(reason: "subscriptions stopped")
        resetRuntimeTimelineBuffer()
    }

    private func stopRunStatusSubscription() {
        runStatusSubscriptionTask?.cancel()
        runStatusSubscriptionTask = nil
        subscribedRunID = nil
    }

    private func recordRuntimeTimelineEvent(_ event: P031RuntimeTimelineEventPresentation) {
        let forcePublish = Self.isRuntimeTimelineTerminalEvent(event)
        let durableAttempt = currentDurableStageAttempt(for: event.stageID, runID: event.runID)
        let activeEntries: [P031ActiveAgentTimelinePresentation] = {
            guard !isTopologyStaleAfterReconnect,
                  let currentRunDetail = runDetail,
                  currentRunDetail.runID == event.runID,
                  event.runID == selectedRunID else { return [] }
            return currentRunDetail.activeAgentTimelineEntries
        }()
        var holdCopy = timelineInspectionHold
        runtimeTimelineBuffer.record(
            event,
            selectedRunID: selectedRunID,
            inspectionHold: &holdCopy,
            durableStageAttempt: durableAttempt,
            activeAgentTimelineEntries: activeEntries,
            isTopologyStaleAfterReconnect: isTopologyStaleAfterReconnect
        )
        if holdCopy != timelineInspectionHold {
            timelineInspectionHold = holdCopy
        }
        scheduleRuntimeTimelinePublish(force: forcePublish || runtimeTimelineEvents.isEmpty)
    }

    private func currentDurableStageAttempt(for stageID: String?, runID: String? = nil) -> Int? {
        guard !isTopologyStaleAfterReconnect else { return nil }
        guard let stageID, let currentRunDetail = runDetail else { return nil }
        if let runID, currentRunDetail.runID != runID { return nil }
        guard currentRunDetail.runID == selectedRunID else { return nil }
        guard let stage = currentRunDetail.stageTopology.first(where: { $0.stageID == stageID }) else {
            return nil
        }
        if let attemptNumber = stage.attemptNumber {
            return attemptNumber
        }
        if let attemptText = stage.attemptText,
           let lastToken = attemptText.split(separator: " ").last,
           let num = Int(lastToken) {
            return num
        }
        if !stage.occurrences.isEmpty {
            return stage.occurrences.count
        }
        return nil
    }

    private func scheduleRuntimeTimelinePublish(force: Bool) {
        guard !runtimeTimelineBuffer.events.isEmpty else { return }
        let elapsed = Date().timeIntervalSince(runtimeTimelineLastPublish)
        if force || runtimeTimelineFlushInterval <= 0 || elapsed >= runtimeTimelineFlushInterval {
            publishRuntimeTimelineEvents()
            return
        }
        guard runtimeTimelinePublishTask == nil else { return }
        let delay = max(0, runtimeTimelineFlushInterval - elapsed)
        runtimeTimelinePublishTask = Task { [weak self] in
            try? await Task.sleep(nanoseconds: UInt64(delay * 1_000_000_000))
            await MainActor.run {
                self?.publishRuntimeTimelineEvents()
            }
        }
    }

    private func publishRuntimeTimelineEvents() {
        runtimeTimelinePublishTask?.cancel()
        runtimeTimelinePublishTask = nil
        runtimeTimelineEvents = runtimeTimelineBuffer.events
        runtimeTimelineLastPublish = Date()
        P036UICounters.shared.recordTimelineBatchFlush(
            entryCount: runtimeTimelineEvents.count,
            reduceMotion: false
        )
    }

    private func resetRuntimeTimelineBuffer() {
        runtimeTimelinePublishTask?.cancel()
        runtimeTimelinePublishTask = nil
        runtimeTimelineBuffer.reset()
        timelineInspectionHold.clear()
        runtimeTimelineEvents = []
        runtimeTimelineLastPublish = Date.distantPast
    }

    private static func isRuntimeTimelineTerminalEvent(
        _ event: P031RuntimeTimelineEventPresentation
    ) -> Bool {
        event.surfaceLabel == "final_response"
            || event.eventKind == "session_completed"
            || event.eventKind == "session_failed"
    }

    private func refreshSelectedRunAfterSubscriptionEvent(runID: String) async {
        let expectedSelectionEpoch = selectionEpoch
        guard selectedRunID == runID else { return }

        async let runsTask = loadRunsHomeAction(runsFreshness, false)
        async let approvalsTask = loadApprovalInboxAction(approvalFreshness)
        async let schedulerTask = loadSchedulerHealthAction()

        let runsPresentation = await runsTask
        let approvalsPresentation = await approvalsTask
        let schedulerResult = await schedulerTask

        guard selectedRunID == runID, selectionEpoch == expectedSelectionEpoch else { return }
        runsFreshness = runsPresentation.freshness
        approvalFreshness = approvalsPresentation.freshness
        runsHome = runsPresentation
        approvalInbox = approvalsPresentation
        schedulerHealth = schedulerResult
        await refreshEscalationAttentionSnapshots(for: runsPresentation.rows.map(\.runID))
        await loadRunDetail(for: runID, expectedSelectionEpoch: expectedSelectionEpoch)
    }

    private func refreshEscalationAttentionFromAllRuns() async {
        let runsPresentation = await loadRunsHomeAction(runsFreshness, false)
        runsFreshness = runsPresentation.freshness
        runsHome = runsPresentation
        await refreshEscalationAttentionSnapshots(for: runsPresentation.rows.map(\.runID))
    }

    private static func restartPackagedDaemon() async -> String? {
#if os(macOS)
        do {
            try await Chainworks_ForgeApp.restartPackagedDaemonAgent()
            return nil
        } catch {
            return error.localizedDescription
        }
#else
        return "Daemon restart is only available on macOS."
#endif
    }

    nonisolated static func bundledDaemonBuildSHA(bundle: Bundle = .main) -> String? {
        guard let url = bundle.url(forResource: "bundled-daemon-build-sha", withExtension: "txt"),
              let data = try? Data(contentsOf: url),
              let raw = String(data: data, encoding: .utf8)
        else {
            return nil
        }
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        return trimmed.isEmpty ? nil : trimmed
    }

    nonisolated private static func buildSHA(
        _ liveBuildSHA: String,
        matches bundledBuildSHA: String
    ) -> Bool {
        liveBuildSHA == bundledBuildSHA
            || liveBuildSHA.hasPrefix("\(bundledBuildSHA)-")
            || bundledBuildSHA.hasPrefix("\(liveBuildSHA)-")
    }
}

private struct P031DaemonUpdateRequiredCard: View {
    let title: String
    let message: String
    let restartError: String?
    let isRestarting: Bool
    let onRestart: () -> Void

    var body: some View {
        P031CalloutCard(
            title: title,
            bodyText: message,
            accentColor: .orange
        ) {
            HStack(spacing: 10) {
                Button {
                    onRestart()
                } label: {
                    Label(
                        isRestarting ? "Restarting daemon" : "Restart daemon",
                        systemImage: "arrow.triangle.2.circlepath"
                    )
                }
                .disabled(isRestarting)
                .controlSize(.small)
                .accessibilityIdentifier("p031-daemon-schema-mismatch-restart")

                if let restartError {
                    Text(restartError)
                        .font(.caption)
                        .foregroundStyle(.red)
                }
            }
        }
    }
}

struct P031OperatorWritePathGuideBootstrapResource {
    let data: Data?
    let url: URL?
}

enum P031OperatorWritePathGuideBootstrap {
    private static let guideResourceName = "p031-operator-write-path-guide"
    private static let guideResourceExtension = "json"
    private static let guideRepoRelativePath = "docs/reference/p031-operator-write-path-guide.json"

    static func load(
        currentDirectoryPath: String = FileManager.default.currentDirectoryPath,
        bundledURL: URL? = Bundle.main.url(
            forResource: guideResourceName,
            withExtension: guideResourceExtension
        ),
        sourceFilePath: String = #filePath,
        environment: [String: String] = ProcessInfo.processInfo.environment
    ) -> P031OperatorWritePathGuideBootstrapResource {
        if let bundledURL, let data = try? Data(contentsOf: bundledURL) {
            return P031OperatorWritePathGuideBootstrapResource(data: data, url: bundledURL)
        }
        guard shouldUseSourceFallback(environment: environment) else {
            return P031OperatorWritePathGuideBootstrapResource(data: nil, url: nil)
        }

        let url = AppConfiguration.preferredExampleURL(
            repoRelativePath: guideRepoRelativePath,
            bundledURL: bundledURL,
            currentDirectoryPath: currentDirectoryPath,
            sourceFilePath: sourceFilePath
        )
        let data = url.flatMap { try? Data(contentsOf: $0) }
        return P031OperatorWritePathGuideBootstrapResource(data: data, url: url)
    }

    static func shouldUseSourceFallback(environment: [String: String]) -> Bool {
        environment["CHAINWORKS_ALLOW_SOURCE_GUIDE_FALLBACK"] == "1"
    }
}

private struct P031CalloutCard<Footer: View>: View {
    let title: String
    let bodyText: String
    let accentColor: Color
    @ViewBuilder var footer: Footer

    init(
        title: String,
        bodyText: String,
        accentColor: Color,
        @ViewBuilder footer: () -> Footer = { EmptyView() }
    ) {
        self.title = title
        self.bodyText = bodyText
        self.accentColor = accentColor
        self.footer = footer()
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            Text(title)
                .font(.headline)
            Text(bodyText)
                .font(.callout)
                .foregroundStyle(.secondary)
            footer
        }
        .padding(16)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(accentColor.opacity(0.12), in: RoundedRectangle(cornerRadius: 14))
        .overlay(
            RoundedRectangle(cornerRadius: 14)
                .stroke(accentColor.opacity(0.2), lineWidth: 1)
        )
    }
}

private struct P031RunsHomeRowCard: View {
    let row: P031RunsHomeRowPresentation
    let isSelected: Bool

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            HStack {
                Text(row.title)
                    .font(.headline)
                    .foregroundStyle(.primary)
                Spacer()
                P031FreshnessBadge(state: row.freshnessState)
            }
            if let workflowLabel = row.workflowLabel {
                Text(workflowLabel)
                    .font(.caption)
                    .foregroundStyle(.secondary)
                    .lineLimit(2)
            }
            Text(row.statusLabel)
                .font(.subheadline.weight(.medium))
            if let closeoutReadinessSignalLabel = row.closeoutReadinessSignalLabel {
                Label(closeoutReadinessSignalLabel, systemImage: "checkmark.seal")
                    .font(.caption.weight(.medium))
                    .foregroundStyle(.secondary)
                    .accessibilityIdentifier("p077-closeout-readiness-sidebar-signal")
            }
            if let implementationCompletionSignalLabel = row.implementationCompletionSignalLabel {
                Label(implementationCompletionSignalLabel, systemImage: "wrench.and.screwdriver")
                    .font(.caption.weight(.medium))
                    .foregroundStyle(.secondary)
                    .accessibilityIdentifier("p088-implementation-completion-sidebar-signal")
            }
            if let sideEffectSignalLabel = row.sideEffectSignalLabel {
                Label(sideEffectSignalLabel, systemImage: "externaldrive.badge.exclamationmark")
                    .font(.caption.weight(.medium))
                    .foregroundStyle(.secondary)
                    .accessibilityIdentifier("p078-side-effect-sidebar-signal")
            }
            if let progressLabel = row.progressLabel {
                Text(progressLabel)
                    .font(.caption)
                    .foregroundStyle(.secondary)
            }
            if let pendingApprovalsLabel = row.pendingApprovalsLabel {
                Label(pendingApprovalsLabel, systemImage: "checklist")
                    .font(.caption)
                    .foregroundStyle(.secondary)
            }
        }
        .padding(14)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(
            RoundedRectangle(cornerRadius: 14)
                .fill(isSelected ? Color.accentColor.opacity(0.16) : Color(nsColor: .controlBackgroundColor))
        )
        .overlay(
            RoundedRectangle(cornerRadius: 14)
                .stroke(isSelected ? Color.accentColor.opacity(0.45) : Color.clear, lineWidth: 1)
        )
        .accessibilityLabel(row.accessibilityLabel)
        .accessibilityIdentifier("runs-home-run-row")
    }
}

private struct TimelineEntryRow: View {
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    let entry: RunsWorkbenchPresentationModel.TimelineEntry
    let displayOrder: Int
    let isExpanded: Bool
    var focusedEntryID: String? = nil
    var artifacts: [P031ArtifactViewerPresentation] = []
    let resolveTimelineRawDetail: (String) async -> P031TimelineRawDetailReadModel
    let formatterCache: P093TimelineFormatterCache
    let onToggleExpanded: () -> Void
    var onFocusChanged: ((String?) -> Void)? = nil
    var onSelectArtifact: ((String) -> Void)? = nil

    @State private var isHovering = false
    @State private var resolvedFullRawDetail: String?
    @State private var rawDetailResolutionStatus: P031TimelineRawDetailStatus?
    @State private var rawDetailResolutionErrorReason: P031TimelineRawDetailErrorReason?
    @State private var isResolvingRawDetail = false
    @FocusState private var isFocused: Bool
    @AccessibilityFocusState private var isAccessibilityFocused: Bool

    var body: some View {
        cardContent
            .padding(ForgeSpacing.small)
            .frame(maxWidth: .infinity, alignment: .leading)
            .contentShape(RoundedRectangle(cornerRadius: ForgeRadius.card, style: .continuous))
            .onTapGesture {
                onToggleExpanded()
            }
            .background(ForgeColor.Surface.elevated, in: RoundedRectangle(cornerRadius: ForgeRadius.card, style: .continuous))
            .overlay(
                RoundedRectangle(cornerRadius: ForgeRadius.card, style: .continuous)
                    .strokeBorder(tint.opacity(isExpanded ? 0.46 : 0.20), lineWidth: isExpanded ? 1.5 : 1)
            )
            .focusable(true)
            .focused($isFocused)
            .accessibilityFocused($isAccessibilityFocused)
            .onAppear {
                if focusedEntryID == entry.id {
                    isFocused = true
                    isAccessibilityFocused = true
                }
            }
            .onChange(of: isFocused) { focused in
                handleFocusChanged(focused)
            }
            .onChange(of: isAccessibilityFocused) { focused in
                handleAccessibilityFocusChanged(focused)
            }
            .onChange(of: focusedEntryID) { targetID in
                handleTargetFocusChanged(targetID)
            }
            .onKeyPress(.space) {
                onToggleExpanded()
                return .handled
            }
            .onKeyPress(.return) {
                onToggleExpanded()
                return .handled
            }
            .onHover { isHovering = $0 }
            .help(metadataHelp)
            .contextMenu {
                rowContextMenu
            }
            .accessibilityElement(children: .contain)
            .accessibilityIdentifier("p093-timeline-entry")
            .overlay(alignment: .topLeading) {
                accessibilityMarkers
            }
            .task(id: isExpanded) {
                if isExpanded {
                    await resolveRawDetailIfNeeded()
                }
            }
            .id(entry.id)
            .transition(reduceMotion ? .opacity : .asymmetric(
                insertion: .push(from: .bottom).combined(with: .opacity),
                removal: .opacity
            ))
    }

    @ViewBuilder
    private var rowContextMenu: some View {
        Button("Copy event ID") {
            copyToPasteboard(entry.id)
        }
        Button(rawCopyLabel) {
            Task { await copyRawDetail() }
        }
    }

    @ViewBuilder
    private var accessibilityMarkers: some View {
        VStack {
            P031AccessibilityMarker(identifier: "p093-timeline-entry")
            P031AccessibilityMarker(identifier: "p093-timeline-entry-id-\(entry.id)")
            P031AccessibilityMarker(identifier: "p093-timeline-order-\(displayOrder)-\(entry.id)")
            if !isExpanded && entry.isTerminal && isResponseEntry {
                P031AccessibilityMarker(identifier: "p093-timeline-collapsed-terminal-summary-\(entry.id)")
            }
            if isExpanded {
                P031AccessibilityMarker(identifier: "p093-timeline-expanded-\(entry.id)")
            }
            if isExpanded && !expandedDetail.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
                P031AccessibilityMarker(identifier: "p093-timeline-detail-non-empty")
            }
        }
    }

    @ViewBuilder
    private var cardContent: some View {
        VStack(alignment: .leading, spacing: ForgeSpacing.compact) {
            HStack(alignment: .firstTextBaseline, spacing: ForgeSpacing.compact) {
                Button {
                    isFocused = true
                    isAccessibilityFocused = true
                    onToggleExpanded()
                } label: {
                    Image(systemName: isExpanded ? "chevron.down.circle.fill" : "chevron.right.circle")
                        .imageScale(.small)
                }
                .buttonStyle(.plain)
                .foregroundStyle(tint)
                .accessibilityLabel(isExpanded ? "Collapse Timeline event" : "Expand Timeline event")
                .accessibilityIdentifier("p093-timeline-toggle")

                Image(systemName: iconName)
                    .foregroundStyle(tint)
                    .accessibilityHidden(true)

                Text(entry.title)
                    .font(.subheadline.weight(.semibold))
                    .foregroundStyle(ForgeColor.Text.primary)
                    .lineLimit(1)

                if let status = statusCapsuleSpec {
                    StatusCapsule(text: status.text, color: status.color, icon: status.icon, size: .small)
                        .accessibilityLabel("Timeline status \(status.text)")
                        .accessibilityIdentifier("p093-timeline-status-badge")
                }

                Spacer(minLength: ForgeSpacing.small)

                Text(entry.surfaceLabel)
                    .font(.caption2)
                    .foregroundStyle(ForgeColor.Text.secondary)
                    .lineLimit(1)
            }

            if isExpanded {
                expandedControls
                P093FormattedTimelineDetail(
                    result: formatterCache.render(
                        event: entry,
                        detail: expandedDetail,
                        detailDigest: entry.detailDigest,
                        detailCharCount: entry.detailCharCount,
                        chunkCount: entry.chunkCount
                    )
                )
                    .frame(
                        minHeight: P093TimelineFormattedResult.expandedMinimumHeight(for: expandedDetail),
                        maxHeight: 420,
                        alignment: .top
                    )
                    .clipShape(RoundedRectangle(cornerRadius: 8, style: .continuous))
                    .transaction { transaction in
                        transaction.animation = nil
                    }
                    .accessibilityIdentifier("p093-timeline-formatted-detail")
            } else if !entry.detail.isEmpty {
                Text(collapsedDetail)
                    .font(.caption)
                    .foregroundStyle(ForgeColor.Text.secondary)
                    .lineLimit(3)
                    .fixedSize(horizontal: false, vertical: false)
                    .frame(maxHeight: 64, alignment: .top)
                    .clipped()
            }

            HStack(spacing: ForgeSpacing.small) {
                if let providerID = entry.providerID, !providerID.isEmpty {
                    Text(providerID)
                        .accessibilityLabel("Provider \(providerID)")
                        .accessibilityIdentifier("p093-timeline-provider-badge")
                }
                if let agentID = entry.agentID, !agentID.isEmpty {
                    Text(agentID)
                        .accessibilityLabel("Agent \(agentID)")
                        .accessibilityIdentifier("p093-timeline-agent-badge")
                }
                Button {
                    copyToPasteboard(entry.id)
                } label: {
                    Label(shortID(entry.id), systemImage: "doc.on.doc")
                        .labelStyle(.titleAndIcon)
                }
                .buttonStyle(.plain)
                .accessibilityLabel("Copy Timeline event ID")
                .accessibilityIdentifier("p093-timeline-copy-id")
                .help("Copy Timeline event ID")

                if isHovering || isFocused {
                    metadataText
                }
            }
            .font(.caption2)
            .foregroundStyle(ForgeColor.Text.tertiary)
            .lineLimit(1)
        }
    }

    private var expandedControls: some View {
        HStack(spacing: ForgeSpacing.compact) {
            Button {
                copyToPasteboard(entry.id)
            } label: {
                Label("Copy ID", systemImage: "doc.on.doc")
            }
            .buttonStyle(.bordered)
            .controlSize(.small)
            .accessibilityLabel("Copy Timeline event ID")
            .accessibilityIdentifier("p093-timeline-copy-id")

            Button {
                Task { await copyRawDetail() }
            } label: {
                Label(rawCopyLabel, systemImage: "doc.text")
            }
            .buttonStyle(.bordered)
            .controlSize(.small)
            .accessibilityLabel(rawCopyLabel)
            .disabled(isResolvingRawDetail)

            if let rawDetailStatusLabel {
                Text(rawDetailStatusLabel)
                    .font(.caption2)
                    .foregroundStyle(ForgeColor.Text.tertiary)
            }

            // UI-001 & API-003: Settled output artifact actions (filtered by full execution lineage)
            let matchingArtifacts = artifacts.filter { artifact in
                P103TimelineComposer.matchesArtifact(entry: entry, artifact: artifact)
            }
            if !matchingArtifacts.isEmpty {
                ForEach(matchingArtifacts, id: \.artifactID) { artifact in
                    Button {
                        if let onSelectArtifact {
                            onSelectArtifact(artifact.artifactID)
                        } else {
                            copyToPasteboard(artifact.contractID)
                        }
                    } label: {
                        Label(artifact.title, systemImage: "doc")
                    }
                    .buttonStyle(.bordered)
                    .controlSize(.small)
                    .help("Contract: \(artifact.contractID)")
                    .accessibilityLabel("Artifact \(artifact.title)")
                    .accessibilityIdentifier("p103-artifact-chip-\(artifact.artifactID)")
                    .contextMenu {
                        Button("Copy contract ID") {
                            copyToPasteboard(artifact.contractID)
                        }
                        Button("Copy artifact ID") {
                            copyToPasteboard(artifact.artifactID)
                        }
                    }
                }
            } else if entry.isTerminal {
                Text("No artifacts produced")
                    .font(.caption2)
                    .foregroundStyle(ForgeColor.Text.tertiary)
                    .accessibilityIdentifier("p103-no-artifacts-label")
            }

            Spacer(minLength: 0)
        }
        .overlay(alignment: .topLeading) {
            Color.clear
                .frame(width: 1, height: 1)
                .accessibilityIdentifier("p093-timeline-expanded-controls")
        }
    }

    private var iconName: String {
        switch entry.kind {
        case .text: return "text.alignleft"
        case .mergedTool: return "hammer"
        case .sessionEvent: return "person.2.fill"
        case .agentSummary: return "doc.text.magnifyingglass"
        case .policyWarning: return "exclamationmark.shield"
        case .implementationCompletion: return "flag.checkered"
        case .persisted: return "tray.full"
        }
    }

    private var tint: Color {
        switch entry.kind {
        case .implementationCompletion: return ForgeStatusColor.success
        case .policyWarning: return ForgeStatusColor.approval
        case .sessionEvent: return ForgeStatusColor.running
        case .agentSummary: return ForgeStatusColor.neutral
        case .persisted: return ForgeColor.Brand.accent
        case .mergedTool: return ForgeStatusColor.warning
        case .text: return ForgeStatusColor.neutral
        }
    }

    private var previewDetail: String {
        guard isResponseEntry else { return entry.detail }
        let limit = 16_000
        guard entry.detail.count > limit else { return entry.detail }
        return "...\n" + String(entry.detail.suffix(limit))
    }

    private var collapsedDetail: String {
        guard isResponseEntry else { return previewDetail }
        if entry.isTerminal {
            return entry.detail
        }
        if entry.isStreaming {
            return streamingResponseSummary
        }
        return previewDetail
    }

    private var streamingResponseSummary: String {
        let chunks = entry.chunkCount ?? 1
        let chunkText = "\(chunks) chunk\(chunks == 1 ? "" : "s")"
        guard let bytes = entry.rawDetailBytes else {
            return "Response streaming · \(chunkText)"
        }
        return "Response streaming · \(chunkText) · \(bytes) byte\(bytes == 1 ? "" : "s") retained"
    }

    private var expandedDetail: String {
        resolvedFullRawDetail ?? retainedRawDetail
    }

    private var retainedRawDetail: String {
        entry.rawDetail?.isEmpty == false ? entry.rawDetail! : entry.detail
    }

    private var rawCopyLabel: String {
        resolvedFullRawDetail != nil || (entry.fullRawAvailable && !entry.rawDetailTruncated)
            ? "Copy full raw content"
            : "Copy retained raw content"
    }

    private var rawDetailStatusLabel: String? {
        if isResolvingRawDetail {
            return "Resolving full raw content"
        }
        if let rawDetailResolutionStatus, rawDetailResolutionStatus != .available {
            let reason = rawDetailResolutionErrorReason.map(rawDetailErrorLabel(for:))
                ?? rawDetailResolutionStatus.rawValue
            return "Full raw content unavailable: \(reason)"
        }
        if entry.rawDetailTruncated && resolvedFullRawDetail == nil {
            return "Full raw content unavailable"
        }
        if let rawDetailResolutionStatus {
            return "Raw detail: \(rawDetailResolutionStatus.rawValue)"
        }
        return nil
    }

    private var statusCapsuleSpec: (text: String, color: Color, icon: String)? {
        if entry.isStreaming { return ("Streaming", ForgeStatusColor.running, "waveform") }
        guard entry.isTerminal else { return nil }
        if entry.terminalOutcome == "failed" || entry.eventKind == "session_failed" || entry.surfaceLabel == "session_failed" {
            return ("Failed", ForgeStatusColor.error, "xmark.circle")
        }
        if entry.terminalOutcome == "cancelled" || entry.eventKind == "session_cancelled" || entry.surfaceLabel == "session_cancelled" {
            return ("Cancelled", ForgeStatusColor.cancelled, "slash.circle")
        }
        return ("Complete", ForgeStatusColor.neutral, "checkmark.circle")
    }

    private func rawDetailErrorLabel(for reason: P031TimelineRawDetailErrorReason) -> String {
        reason == .digestValidationFailed ? "digest_mismatch" : reason.rawValue
    }

    private var metadataText: some View {
        HStack(spacing: ForgeSpacing.small) {
            if let stageID = entry.stageID, !stageID.isEmpty { Text(stageID) }
            if let stateLabel = entry.stateLabel, !stateLabel.isEmpty { Text(stateLabel) }
            if let displayTime = entry.displayTime { Text(displayTime).monospacedDigit() }
            if let rawDetailBytes = entry.rawDetailBytes { Text("\(rawDetailBytes) bytes") }
            if entry.rawDetailTruncated { Text("truncated") }
            if let rawDetailResolutionStatus { Text(rawDetailResolutionStatus.rawValue) }
        }
        .accessibilityLabel(metadataHelp)
        .accessibilityIdentifier("p093-timeline-metadata")
    }

    private var metadataHelp: String {
        [
            entry.stageID.map { "State: \($0)" },
            entry.agentID.map { "Agent: \($0)" },
            entry.providerID.map { "Provider: \($0)" },
            entry.displayTime.map { "Time: \($0)" },
        ].compactMap { $0 }.joined(separator: "\n")
    }

    private func shortID(_ id: String) -> String { id.count > 12 ? String(id.prefix(8)) + "..." : id }
    private func copyToPasteboard(_ value: String) { copyToHostPasteboard(value) }

    @MainActor
    private func copyRawDetail() async {
        await resolveRawDetailIfNeeded()
        copyToPasteboard(expandedDetail)
    }

    @MainActor
    private func resolveRawDetailIfNeeded() async {
        guard resolvedFullRawDetail == nil, rawDetailResolutionStatus == nil,
              let handle = entry.rawDetailHandle?.trimmingCharacters(in: .whitespacesAndNewlines),
              !handle.isEmpty, entry.fullRawAvailable
        else { return }
        isResolvingRawDetail = true
        let result = await resolveTimelineRawDetail(handle)
        isResolvingRawDetail = false
        rawDetailResolutionStatus = result.status
        rawDetailResolutionErrorReason = result.errorReason
        guard result.status == .available, let rawDetail = result.rawDetail,
              result.rawDetailBytes == rawDetail.utf8.count, resolverDigestMatches(result.rawDetailDigest)
        else {
            if result.status == .available {
                rawDetailResolutionStatus = .digestMismatch
                rawDetailResolutionErrorReason = .digestValidationFailed
            }
            return
        }
        resolvedFullRawDetail = rawDetail
    }

    private func resolverDigestMatches(_ resolverDigest: String?) -> Bool {
        guard let expected = entry.rawDetailDigest?.trimmingCharacters(in: .whitespacesAndNewlines), !expected.isEmpty else { return true }
        return resolverDigest == expected
    }

    private func handleFocusChanged(_ focused: Bool) {
        if focused { onFocusChanged?(entry.id) }
        else if focusedEntryID == entry.id && !isAccessibilityFocused { onFocusChanged?(nil) }
    }

    private func handleAccessibilityFocusChanged(_ focused: Bool) {
        if focused { onFocusChanged?(entry.id) }
        else if focusedEntryID == entry.id && !isFocused { onFocusChanged?(nil) }
    }

    private func handleTargetFocusChanged(_ targetID: String?) {
        let shouldBeFocused = (targetID == entry.id)
        if isFocused != shouldBeFocused { isFocused = shouldBeFocused }
        if isAccessibilityFocused != shouldBeFocused { isAccessibilityFocused = shouldBeFocused }
    }

    private var isResponseEntry: Bool {
        entry.surfaceLabel == "text_chunk" || entry.surfaceLabel == "agent_message_chunk" || entry.surfaceLabel == "agent_summary"
    }
}

@MainActor
private final class P093TimelineFormatterCache {
    private let maxCacheEntries = 32
    private var entries: [String: P093TimelineFormattedResult] = [:]
    private var accessOrder: [String] = []

    func render(
        event: RunsWorkbenchPresentationModel.TimelineEntry,
        detail: String,
        detailDigest: String?,
        detailCharCount: Int?,
        chunkCount: Int?
    ) -> P093TimelineFormattedResult {
        let key = cacheKey(
            event: event,
            detailDigest: detailDigest,
            detailCharCount: detailCharCount,
            chunkCount: chunkCount
        )
        if let cached = entries[key] {
            markRecentlyUsed(key)
            return cached
        }
        let rendered = P093TimelineFormattedResult.render(detail: detail, now: Date.init)
        entries[key] = rendered
        markRecentlyUsed(key)
        evictLeastRecentlyUsedEntry()
        return rendered
    }

    private func cacheKey(
        event: RunsWorkbenchPresentationModel.TimelineEntry,
        detailDigest: String?,
        detailCharCount: Int?,
        chunkCount: Int?
    ) -> String {
        let formatterVersion = P093TimelineFormattedResult.formatterVersion
        if let detailDigest, !detailDigest.isEmpty {
            return "\(event.id):\(detailDigest):\(formatterVersion)"
        }
        return "\(event.id):\(detailCharCount ?? 0):\(chunkCount ?? 0):\(formatterVersion)"
    }

    private func markRecentlyUsed(_ key: String) {
        accessOrder.removeAll { $0 == key }
        accessOrder.append(key)
    }

    private func evictLeastRecentlyUsedEntry() {
        while accessOrder.count > maxCacheEntries, let evicted = accessOrder.first {
            accessOrder.removeFirst()
            entries.removeValue(forKey: evicted)
        }
    }
}

struct P093TimelineFormattedResult: Equatable {
    static let formatterVersion = "p093-markdown-document-v1"
    static let formattedPreviewInputLimit = 96 * 1024
    static let jsonPrettyPrintInputLimit = 64 * 1024
    static let codeBlockPreviewLimit = 32 * 1024
    static let parseTimeFallbackLimitSeconds = 0.050

    let content: String
    let blocks: [Block]
    let previewTruncated: Bool
    let fallbackReason: FallbackReason?

    enum Block: Equatable {
        case text(String)
        case code(String)
    }

    enum FallbackReason: Equatable {
        case parseBudgetExceeded
    }

    static func expandedMinimumHeight(for detail: String) -> CGFloat {
        let trimmed = detail.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { return 0 }
        let lineCount = max(1, min(trimmed.split(separator: "\n", omittingEmptySubsequences: false).count, 8))
        return min(max(CGFloat(lineCount * 22 + 36), 72), 220)
    }

    static func render(detail: String) -> P093TimelineFormattedResult {
        render(detail: detail, now: Date.init)
    }

    static func render(detail: String, now: () -> Date) -> P093TimelineFormattedResult {
        let startedAt = now()
        let budgeted = capped(detail, utf8Limit: formattedPreviewInputLimit)
        let normalizedContent = P093FormattedTimelineDetail.normalizedMarkdownContent(from: budgeted.text)
        let blocks = P093FormattedTimelineDetail.blocks(from: normalizedContent)
        if now().timeIntervalSince(startedAt) > parseTimeFallbackLimitSeconds {
            return P093TimelineFormattedResult(
                content: normalizedContent,
                blocks: [.text(normalizedContent)],
                previewTruncated: true,
                fallbackReason: .parseBudgetExceeded
            )
        }
        return P093TimelineFormattedResult(
            content: normalizedContent,
            blocks: blocks.isEmpty ? [.text(normalizedContent)] : blocks,
            previewTruncated: budgeted.truncated,
            fallbackReason: nil
        )
    }

    static func capped(_ text: String, utf8Limit: Int) -> (text: String, truncated: Bool) {
        guard text.utf8.count > utf8Limit else {
            return (text, false)
        }
        var capped = ""
        capped.reserveCapacity(utf8Limit)
        for character in text {
            if (capped.utf8.count + String(character).utf8.count) > utf8Limit {
                break
            }
            capped.append(character)
        }
        return (capped, true)
    }
}

private struct P093FormattedTimelineDetail: View {
    fileprivate let result: P093TimelineFormattedResult

    fileprivate init(result: P093TimelineFormattedResult) {
        self.result = result
    }

    var body: some View {
        stableScrollContainer
        .background(ForgeColor.Surface.muted.opacity(0.6), in: RoundedRectangle(cornerRadius: 8, style: .continuous))
        .overlay(alignment: .topLeading) {
            if hasAccessibleContent {
                P031AccessibilityMarker(identifier: "p093-timeline-detail-non-empty")
                    .accessibilityLabel(accessibilitySummary)
            }
        }
        .accessibilityElement(children: .combine)
        .accessibilityLabel(accessibilitySummary)
    }

    @ViewBuilder
    private var stableScrollContainer: some View {
        ScrollView {
            formattedContent
                .frame(maxWidth: .infinity, alignment: .leading)
        }
    }

    private var formattedContent: some View {
        VStack(alignment: .leading, spacing: 8) {
            if result.previewTruncated {
                Label("Preview truncated", systemImage: "scissors")
                    .font(.caption2.weight(.semibold))
                    .foregroundStyle(ForgeColor.Text.tertiary)
            }
            if result.fallbackReason == .parseBudgetExceeded {
                Label("Formatter budget fallback", systemImage: "timer")
                    .font(.caption2.weight(.semibold))
                    .foregroundStyle(ForgeColor.Text.tertiary)
            }

            ForEach(Array(result.blocks.enumerated()), id: \.offset) { _, block in
                switch block {
                case .text(let text):
                    P093TimelineMarkdownTextBlock(text: text)
                case .code(let code):
                    P093TimelineCodeBlock(code: code)
                }
            }
        }
        .padding(8)
    }

    private var accessibilitySummary: String {
        let text = result.blocks
            .map { block -> String in
                switch block {
                case .text(let text), .code(let text):
                    return text
                }
            }
            .joined(separator: "\n")
            .trimmingCharacters(in: .whitespacesAndNewlines)
        guard !text.isEmpty else { return "Timeline detail preview is empty" }
        return String(text.prefix(1_000))
    }

    private var hasAccessibleContent: Bool {
        accessibilitySummary != "Timeline detail preview is empty"
    }

    fileprivate static func normalizedMarkdownContent(from detail: String) -> String {
        let normalizedNewlines = detail.replacingOccurrences(of: "\r\n", with: "\n")
        let lines = normalizedNewlines.split(separator: "\n", omittingEmptySubsequences: false).map(String.init)
        var output: [String] = []
        var inCodeFence = false

        func appendLine(_ line: String) {
            output.append(line)
        }

        func processTextLine(_ line: String) {
            guard let markerRange = line.range(of: "```") else {
                appendLine(line)
                return
            }

            let prefix = String(line[..<markerRange.lowerBound])
            if !prefix.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
                appendLine(prefix)
            }

            let afterMarker = String(line[markerRange.upperBound...])
            let parsed = parseOpeningFenceRemainder(afterMarker, forceSplitPayload: !prefix.isEmpty)
            appendLine("```" + parsed.info)
            inCodeFence = true
            if let payload = parsed.payload, !payload.isEmpty {
                appendLine(payload)
            }
        }

        func processCodeLine(_ line: String) {
            guard let markerRange = line.range(of: "```") else {
                appendLine(line)
                return
            }

            let codePrefix = String(line[..<markerRange.lowerBound])
            if !codePrefix.isEmpty {
                appendLine(codePrefix)
            }
            appendLine("```")
            inCodeFence = false

            let trailing = String(line[markerRange.upperBound...])
                .trimmingCharacters(in: .whitespacesAndNewlines)
            if !trailing.isEmpty {
                processTextLine(trailing)
            }
        }

        for line in lines {
            if inCodeFence {
                processCodeLine(line)
            } else {
                processTextLine(line)
            }
        }

        return output.joined(separator: "\n")
    }

    private static func parseOpeningFenceRemainder(
        _ remainder: String,
        forceSplitPayload: Bool
    ) -> (info: String, payload: String?) {
        let trimmedLeading = remainder.trimmingCharacters(in: .whitespaces)
        guard !trimmedLeading.isEmpty else {
            return ("", nil)
        }

        guard forceSplitPayload else {
            return (trimmedLeading, nil)
        }

        let pieces = trimmedLeading.split(maxSplits: 1, whereSeparator: { $0 == " " || $0 == "\t" })
        guard let first = pieces.first else {
            return ("", nil)
        }

        let language = String(first)
        guard isLikelyFenceLanguage(language) else {
            return ("", trimmedLeading)
        }

        let payload = pieces.count > 1
            ? String(pieces[1]).trimmingCharacters(in: .whitespaces)
            : nil
        return (language, payload?.isEmpty == true ? nil : payload)
    }

    private static func isLikelyFenceLanguage(_ value: String) -> Bool {
        guard !value.isEmpty, value.count <= 32 else { return false }
        return value.allSatisfy { character in
            character.isLetter
                || character.isNumber
                || character == "_"
                || character == "-"
                || character == "+"
                || character == "#"
                || character == "."
        }
    }

    private static func cappedCodeBlock(_ text: String) -> P093TimelineFormattedResult.Block {
        let capped = P093TimelineFormattedResult.capped(text, utf8Limit: P093TimelineFormattedResult.codeBlockPreviewLimit)
        return .code(capped.truncated ? capped.text + "\nPreview truncated" : capped.text)
    }

    fileprivate static func blocks(from detail: String) -> [P093TimelineFormattedResult.Block] {
        let lines = detail.split(separator: "\n", omittingEmptySubsequences: false).map(String.init)
        var blocks: [P093TimelineFormattedResult.Block] = []
        var current: [String] = []
        var code: [String] = []
        var inCode = false

        func flushText() {
            let text = current.joined(separator: "\n").trimmingCharacters(in: .whitespacesAndNewlines)
            if !text.isEmpty { blocks.append(contentsOf: plainTextBlocks(from: text)) }
            current.removeAll()
        }
        func flushCode() {
            let text = code.joined(separator: "\n").trimmingCharacters(in: .whitespacesAndNewlines)
            if !text.isEmpty { blocks.append(cappedCodeBlock(text)) }
            code.removeAll()
        }

        for line in lines {
            if line.trimmingCharacters(in: .whitespaces).hasPrefix("```") {
                if inCode { flushCode() } else { flushText() }
                inCode.toggle()
                continue
            }
            if inCode { code.append(line) } else { current.append(line) }
        }
        if inCode { flushCode() } else { flushText() }
        return blocks.isEmpty ? [.text(detail)] : blocks
    }

    private static func plainTextBlocks(from text: String) -> [P093TimelineFormattedResult.Block] {
        if let prettyJSON = prettyPrintedJSON(text) { return [.code(prettyJSON)] }
        if looksLikeChainworksOutputJSON(text) { return [cappedCodeBlock(text.trimmingCharacters(in: .whitespacesAndNewlines))] }
        if let markerBlocks = chainworksOutputBlocks(from: text) { return markerBlocks }
        return [.text(text)]
    }

    private static func chainworksOutputBlocks(from text: String) -> [P093TimelineFormattedResult.Block]? {
        guard let markerRange = chainworksOutputMarkerRange(in: text) else { return nil }
        var blocks: [P093TimelineFormattedResult.Block] = []
        let preface = String(text[..<markerRange.lowerBound]).trimmingCharacters(in: .whitespacesAndNewlines)
        if !preface.isEmpty { blocks.append(.text(preface)) }
        blocks.append(.text("CHAINWORKS_OUTPUT"))

        let payload = String(text[markerRange.upperBound...]).trimmingCharacters(in: .whitespacesAndNewlines)
        guard !payload.isEmpty else { return blocks }

        if let prettyJSON = prettyPrintedJSON(payload) {
            blocks.append(.code(prettyJSON))
        } else if let extracted = firstPrettyPrintedJSONFragment(in: payload) {
            let prefix = String(payload[..<extracted.range.lowerBound]).trimmingCharacters(in: .whitespacesAndNewlines)
            if !prefix.isEmpty { blocks.append(.text(prefix)) }
            blocks.append(.code(extracted.prettyJSON))
            let suffix = String(payload[extracted.range.upperBound...]).trimmingCharacters(in: .whitespacesAndNewlines)
            if !suffix.isEmpty { blocks.append(.text(suffix)) }
        } else {
            blocks.append(cappedCodeBlock(payload))
        }
        return blocks
    }

    private static func looksLikeChainworksOutputJSON(_ text: String) -> Bool {
        let trimmed = text.trimmingCharacters(in: .whitespacesAndNewlines)
        return trimmed.hasPrefix(#"{"CHAINWORKS_OUTPUT""#)
            || trimmed.hasPrefix(#"{ "CHAINWORKS_OUTPUT""#)
    }

    private static func chainworksOutputMarkerRange(in text: String) -> Range<String.Index>? {
        var cursor = text.startIndex
        while cursor < text.endIndex {
            let lineEnd = text[cursor...].firstIndex(of: "\n") ?? text.endIndex
            let lineRange = cursor..<lineEnd
            let trimmed = text[lineRange].trimmingCharacters(in: .whitespacesAndNewlines)
            if trimmed == "CHAINWORKS_OUTPUT" || trimmed == "CHAINWORKS_OUTPUT:" {
                return lineRange
            }
            cursor = lineEnd == text.endIndex ? text.endIndex : text.index(after: lineEnd)
        }
        return nil
    }

    private static func firstPrettyPrintedJSONFragment(
        in text: String
    ) -> (range: Range<String.Index>, prettyJSON: String)? {
        for start in text.indices where text[start] == "{" || text[start] == "[" {
            guard let end = matchingJSONEnd(in: text, startingAt: start) else {
                continue
            }
            let candidateRange = start..<text.index(after: end)
            let candidate = String(text[candidateRange])
            if let prettyJSON = prettyPrintedJSON(candidate) {
                return (candidateRange, prettyJSON)
            }
        }
        return nil
    }

    private static func matchingJSONEnd(in text: String, startingAt start: String.Index) -> String.Index? {
        var stack: [Character] = []
        var isInString = false
        var isEscaped = false
        var index = start
        while index < text.endIndex {
            let character = text[index]
            if isInString {
                if isEscaped {
                    isEscaped = false
                } else if character == "\\" {
                    isEscaped = true
                } else if character == "\"" {
                    isInString = false
                }
            } else {
                switch character {
                case "\"":
                    isInString = true
                case "{":
                    stack.append("}")
                case "[":
                    stack.append("]")
                case "}", "]":
                    guard stack.last == character else {
                        return nil
                    }
                    stack.removeLast()
                    if stack.isEmpty {
                        return index
                    }
                default:
                    break
                }
            }
            index = text.index(after: index)
        }
        return nil
    }

    private static func prettyPrintedJSON(_ text: String) -> String? {
        let trimmed = text.trimmingCharacters(in: .whitespacesAndNewlines)
        guard trimmed.hasPrefix("{") || trimmed.hasPrefix("["),
              trimmed.utf8.count <= P093TimelineFormattedResult.jsonPrettyPrintInputLimit,
              let data = trimmed.data(using: .utf8),
              let object = try? JSONSerialization.jsonObject(with: data),
              JSONSerialization.isValidJSONObject(object),
              let pretty = try? JSONSerialization.data(withJSONObject: object, options: [.prettyPrinted, .sortedKeys]),
              let rendered = String(data: pretty, encoding: .utf8)
        else {
            return nil
        }
        return rendered
    }
}

private struct P093TimelineMarkdownTextBlock: View {
    let text: String

    var body: some View {
        Text(renderedText)
            .font(.system(size: 13))
            .foregroundStyle(ForgeColor.Text.secondary)
            .lineSpacing(3)
            .textSelection(.enabled)
            .fixedSize(horizontal: false, vertical: true)
            .frame(maxWidth: .infinity, alignment: .leading)
            .accessibilityLabel(text)
    }

    private var renderedText: AttributedString {
        if let attributed = try? AttributedString(
            markdown: text,
            options: .init(interpretedSyntax: .full)
        ) {
            return attributed
        }
        return AttributedString(text)
    }
}

private struct P093TimelineCodeBlock: View {
    let code: String

    var body: some View {
        Text(code)
            .font(.system(size: 12, design: .monospaced))
            .foregroundStyle(ForgeColor.Text.secondary)
            .textSelection(.enabled)
            .lineSpacing(2)
            .fixedSize(horizontal: false, vertical: true)
            .frame(maxWidth: .infinity, alignment: .leading)
            .padding(10)
            .background(Color(nsColor: .textBackgroundColor).opacity(0.72), in: RoundedRectangle(cornerRadius: 8, style: .continuous))
    }
}

private struct P086ContinuationReadbackCard: View {
    let presentation: P086ContinuationReadbackPresentation

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            ForgeSectionHeader(
                title: presentation.title,
                subtitle: presentation.summary,
                symbol: "arrow.triangle.2.circlepath"
            )

            HStack(alignment: .top, spacing: 12) {
                Label(presentation.latestStatus, systemImage: statusSymbolName)
                    .font(ForgeTypography.supporting.weight(.semibold))
                    .padding(.horizontal, 8)
                    .padding(.vertical, 5)
                    .background(statusColor.opacity(0.15), in: Capsule())
                    .foregroundStyle(statusColor)

                VStack(alignment: .leading, spacing: 6) {
                    Text(presentation.latestMode)
                        .font(ForgeTypography.body.weight(.semibold))
                        .foregroundStyle(ForgeColor.Text.primary)
                    Text([
                        presentation.latestTrigger,
                        presentation.artifactSummary,
                        presentation.metricSummary,
                    ].joined(separator: " · "))
                    .font(ForgeTypography.supporting)
                    .foregroundStyle(ForgeColor.Text.secondary)
                    .fixedSize(horizontal: false, vertical: true)
                }
                Spacer()
            }

            LazyVGrid(columns: [GridItem(.adaptive(minimum: 220), spacing: 10)], spacing: 8) {
                if let id = presentation.latestContinuationID {
                    P086ContinuationMetadataPill(label: "Continuation", value: id)
                }
                if let id = presentation.latestAgentExecutionID {
                    P086ContinuationMetadataPill(label: "Agent execution", value: id)
                }
                if let id = presentation.latestStageExecutionID {
                    P086ContinuationMetadataPill(label: "Stage execution", value: id)
                }
            }
        }
        .forgePanel()
        .accessibilityIdentifier("p086-continuation-readback-card")
        .accessibilityLabel(presentation.accessibilityLabel)
    }

    private var statusColor: Color {
        let status = presentation.latestStatus.lowercased()
        if status.contains("succeeded") { return ForgeColor.Status.success }
        if status.contains("failed") || status.contains("no progress") { return ForgeColor.Status.error }
        if status.contains("cancel") { return ForgeColor.Status.warning }
        return ForgeColor.Status.running
    }

    private var statusSymbolName: String {
        let status = presentation.latestStatus.lowercased()
        if status.contains("succeeded") { return "checkmark.circle.fill" }
        if status.contains("failed") || status.contains("no progress") { return "exclamationmark.triangle.fill" }
        if status.contains("cancel") { return "xmark.circle.fill" }
        return "arrow.triangle.2.circlepath"
    }
}

private struct P086ContinuationMetadataPill: View {
    let label: String
    let value: String

    var body: some View {
        VStack(alignment: .leading, spacing: 3) {
            Text(label)
                .font(ForgeTypography.micro.weight(.semibold))
                .foregroundStyle(ForgeColor.Text.tertiary)
            Text(value)
                .font(ForgeTypography.micro.monospaced())
                .foregroundStyle(ForgeColor.Text.secondary)
                .lineLimit(1)
                .truncationMode(.middle)
                .textSelection(.enabled)
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .padding(.horizontal, 10)
        .padding(.vertical, 8)
        .background(ForgeColor.Surface.muted, in: RoundedRectangle(cornerRadius: 8))
    }
}

private struct P078SideEffectReadbackCard: View {
    let presentation: P078SideEffectReadbackPresentation
    @State private var copyFeedback: String?

    var body: some View {
        P031CalloutCard(
            title: "Release Side Effects",
            bodyText: presentation.statusLabel,
            accentColor: presentation.visualState == .blocking ? .red : .secondary
        ) {
            VStack(alignment: .leading, spacing: 10) {
                Label(presentation.nextOperatorActionLabel, systemImage: "arrow.right.circle")
                    .font(.caption.weight(.medium))
                    .accessibilityIdentifier("p078-side-effect-next-action")

                if !presentation.diagnosticRows.isEmpty {
                    VStack(alignment: .leading, spacing: 4) {
                        ForEach(presentation.diagnosticRows, id: \.self) { row in
                            Text(row)
                                .font(.caption2)
                                .foregroundStyle(.secondary)
                                .textSelection(.enabled)
                        }
                    }
                    .accessibilityIdentifier("p078-side-effect-diagnostics")
                }

                if !presentation.copyItems.isEmpty {
                    HStack(spacing: 8) {
                        ForEach(presentation.copyItems, id: \.label) { item in
                            Button {
                                copy(item)
                            } label: {
                                Label(item.label, systemImage: "doc.on.doc")
                            }
                            .controlSize(.small)
                        }
                    }
                }

                if let copyFeedback {
                    Text(copyFeedback)
                        .font(.caption2)
                        .foregroundStyle(.secondary)
                        .accessibilityIdentifier("p078-side-effect-copy-feedback")
                }
            }
            .accessibilityElement(children: .combine)
            .accessibilityLabel(presentation.accessibilityLabel)
            .accessibilityIdentifier("p078-side-effect-readback-card")
        }
    }

    private func copy(_ item: P031DiagnosticCopyItem) {
        copyFeedback = copyToHostPasteboard(item.value) ? "Copied \(item.label.lowercased())" : "Copy failed"
    }
}

private struct P031ArtifactViewerCard: View {
    let rows: [P031ArtifactViewerPresentation]
    let focusedStageID: String?
    let loadArtifactPreview: (String) async -> P031ArtifactViewerPresentation?
    var externalSelectedArtifactID: Binding<String?>? = nil
    @State private var internalSelectedArtifactID: String? = nil

    private var selectedArtifactID: String? {
        get { externalSelectedArtifactID?.wrappedValue ?? internalSelectedArtifactID }
        nonmutating set {
            if let binding = externalSelectedArtifactID {
                binding.wrappedValue = newValue
            } else {
                internalSelectedArtifactID = newValue
            }
        }
    }
    @State private var previewRowsByArtifactID: [String: P031ArtifactViewerPresentation] = [:]
    @State private var loadingPreviewArtifactID: String?
    @State private var artifactSearchText = ""
    @State private var selectedStageID = P031ArtifactViewerCard.allFilterID
    @State private var selectedAgentID = P031ArtifactViewerCard.allFilterID
    @State private var selectedTypeID = P031ArtifactViewerCard.allFilterID
    @State private var selectedGrouping: P031ArtifactGrouping = .iteration
    private let artifactViewerPaneHeight: CGFloat = 620
    private let artifactPreviewTopAnchorID = "p031-artifact-preview-top"
    private static let allFilterID = "__all__"
    private static let unknownAgentID = "__unknown_agent__"

    private func selectedRow(in visibleRows: [P031ArtifactViewerPresentation]) -> P031ArtifactViewerPresentation? {
        if let selectedArtifactID,
           let row = visibleRows.first(where: { $0.artifactID == selectedArtifactID }) {
            return row
        }
        return nil
    }

    private var visibleRows: [P031ArtifactViewerPresentation] {
        rows.filter(matchesFilters)
    }

    private func groupedRows(from visibleRows: [P031ArtifactViewerPresentation]) -> [P031ArtifactGroup] {
        var groups: [P031ArtifactGroup] = []
        var groupIndexByID: [String: Int] = [:]
        for row in visibleRows {
            let group = selectedGrouping.group(for: row)
            if let index = groupIndexByID[group.id] {
                groups[index].rows.append(row)
            } else {
                groupIndexByID[group.id] = groups.count
                groups.append(P031ArtifactGroup(id: group.id, title: group.title, rows: [row]))
            }
        }
        return selectedGrouping.sortedGroups(groups)
    }

    private var stageOptions: [P031ArtifactFilterOption] {
        filterOptions(from: rows.map { (stageFilterID(for: $0), stageTitle(for: $0)) })
    }

    private var agentOptions: [P031ArtifactFilterOption] {
        filterOptions(
            from: rows.map { row in
                let id = agentFilterID(for: row)
                return (id, agentTitle(forFilterID: id))
            }
        )
    }

    private var typeOptions: [P031ArtifactFilterOption] {
        filterOptions(
            from: rows.map { row in
                let kind = P031ArtifactTypeFilter.resolve(row)
                return (kind.rawValue, kind.title)
            }
        )
    }

    private var filtersAreActive: Bool {
        !artifactSearchText.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
            || selectedStageID != Self.allFilterID
            || selectedAgentID != Self.allFilterID
            || selectedTypeID != Self.allFilterID
    }

    var body: some View {
        let visibleRows = visibleRows
        let selectedListRow = selectedRow(in: visibleRows)
        let selectedRow = selectedListRow.flatMap { row in
            previewRowsByArtifactID[row.artifactID] ?? row
        }
        let groupedRows = groupedRows(from: visibleRows)
        let selectedRowID = selectedListRow?.artifactID

        VStack(alignment: .leading, spacing: 12) {
            Text("Artifacts")
                .font(.headline)
            if rows.isEmpty {
                ForgeEmptyState(
                    title: "No artifacts",
                    systemImage: "doc",
                    description: "No artifact projections returned."
                )
            } else {
                VStack(alignment: .leading, spacing: 12) {
                    filterControls(visibleCount: visibleRows.count)

                    HStack(alignment: .top, spacing: 14) {
                        artifactList(
                            visibleRows: visibleRows,
                            groupedRows: groupedRows,
                            selectedRowID: selectedRowID
                        )
                            .frame(width: 340)

                        Divider()

                        artifactPreviewScroll(selectedRow: selectedRow, selectedListRow: selectedListRow)
                            .frame(maxWidth: .infinity, alignment: .topLeading)
                    }
                    .frame(height: artifactViewerPaneHeight)
                }
                .padding(14)
                .frame(maxWidth: .infinity, alignment: .leading)
                .background(Color(nsColor: .textBackgroundColor), in: RoundedRectangle(cornerRadius: 12))
            }
        }
        .onAppear {
            applyFocusedStageIfNeeded(focusedStageID)
            synchronizeSelection(with: visibleRows)
        }
        .onChange(of: focusedStageID) {
            applyFocusedStageIfNeeded(focusedStageID)
            synchronizeSelection(with: visibleRows)
        }
        .onChange(of: visibleRows.map(\.artifactID)) {
            synchronizeSelection(with: visibleRows)
        }
        .accessibilityIdentifier("p031-artifact-viewer-card")
    }

    private func filterMenuPicker(
        _ title: String, allLabel: String, options: [P031ArtifactFilterOption],
        selection: Binding<String>
    ) -> some View {
        Picker(title, selection: selection) {
            Text(allLabel).tag(Self.allFilterID)
            ForEach(options) { Text($0.title).tag($0.id) }
        }
        .pickerStyle(.menu)
    }

    private func filterControls(visibleCount: Int) -> some View {
        VStack(alignment: .leading, spacing: 8) {
            HStack(spacing: 10) {
                filterMenuPicker("Stage", allLabel: "All stages", options: stageOptions, selection: $selectedStageID)
                    .accessibilityIdentifier("p031-artifact-stage-filter")
                filterMenuPicker("Agent", allLabel: "All agents", options: agentOptions, selection: $selectedAgentID)
                    .accessibilityIdentifier("p031-artifact-agent-filter")
                filterMenuPicker("Type", allLabel: "All types", options: typeOptions, selection: $selectedTypeID)
                    .accessibilityIdentifier("p031-artifact-type-filter")

                Picker("Group", selection: $selectedGrouping) {
                    ForEach(P031ArtifactGrouping.allCases) { Text($0.title).tag($0) }
                }
                .pickerStyle(.segmented)
                .frame(minWidth: 300, maxWidth: 360)
                .accessibilityIdentifier("p031-artifact-grouping-picker")

                Spacer(minLength: 8)

                if filtersAreActive {
                    Button("Reset", systemImage: "xmark.circle") { resetFilters() }
                        .buttonStyle(.borderless)
                        .controlSize(.small)
                }
            }

            HStack(spacing: 8) {
                TextField("Search artifacts", text: $artifactSearchText)
                    .textFieldStyle(.roundedBorder)
                    .accessibilityIdentifier("p031-artifact-filter-search")

                Text("\(visibleCount)/\(rows.count)")
                    .font(.caption.monospacedDigit())
                    .foregroundStyle(.secondary)
            }
        }
    }

    private func artifactList(
        visibleRows: [P031ArtifactViewerPresentation],
        groupedRows: [P031ArtifactGroup],
        selectedRowID: String?
    ) -> some View {
        ScrollViewReader { proxy in
            List {
                if visibleRows.isEmpty {
                    ForgeEmptyState(
                        title: "No matching artifacts",
                        systemImage: "line.3.horizontal.decrease.circle",
                        description: "Adjust artifact filters or search text."
                    )
                } else {
                    ForEach(groupedRows) { group in
                        artifactGroupSection(
                            group,
                            selectedRowID: selectedRowID,
                            isLatestGroup: selectedGrouping == .iteration
                                && group.id == groupedRows.first?.id
                        )
                    }
                }
            }
            .listStyle(.plain)
            .accessibilityIdentifier("p031-artifact-list-scroll")
            .onChange(of: selectedRowID) {
                guard let newValue = selectedRowID else { return }
                withAnimation(.easeInOut(duration: 0.16)) {
                    proxy.scrollTo(newValue, anchor: .center)
                }
            }
        }
    }

    private func artifactGroupSection(
        _ group: P031ArtifactGroup,
        selectedRowID: String?,
        isLatestGroup: Bool
    ) -> some View {
        Section {
            ForEach(group.rows, id: \.artifactID) { row in
                artifactListRow(for: row, selectedRowID: selectedRowID)
                    .id(row.artifactID)
                    .listRowInsets(EdgeInsets(top: 3, leading: 0, bottom: 3, trailing: 4))
                    .listRowSeparator(.hidden)
            }
        } header: {
            HStack {
                Text(group.title)
                    .font(.caption2.weight(.semibold))
                    .foregroundStyle(.secondary)
                    .lineLimit(1)
                    .truncationMode(.middle)
                if isLatestGroup {
                    Text("Latest")
                        .font(.caption2.weight(.semibold))
                        .foregroundStyle(ForgeStatusColor.success)
                        .padding(.horizontal, 6)
                        .padding(.vertical, 2)
                        .background(ForgeStatusColor.success.opacity(0.12), in: Capsule())
                }
                Spacer()
                Text("\(group.rows.count)")
                    .font(.caption2.monospacedDigit())
                    .foregroundStyle(.tertiary)
            }
            .accessibilityIdentifier("p031-artifact-group-section")
        }
    }

    private func artifactListRow(for row: P031ArtifactViewerPresentation, selectedRowID: String?) -> some View {
        let displayRow = displayRow(for: row)
        return Button {
            ForgeLogger.ui.info(
                "P031 artifact selected artifactID=\(row.artifactID) title=\(row.title) payloadState=\(row.payloadState.rawValue) renderMode=\(String(describing: row.renderMode)) hasCachedPreview=\((previewRowsByArtifactID[row.artifactID] != nil)) listReason=\(row.unavailableReason ?? "nil")"
            )
            selectedArtifactID = row.artifactID
        } label: {
            VStack(alignment: .leading, spacing: 4) {
                HStack(alignment: .firstTextBaseline, spacing: 8) {
                    Text(displayRow.title)
                        .font(.caption.weight(.semibold))
                        .lineLimit(1)
                        .truncationMode(.middle)
                    Spacer()
                    P031FreshnessBadge(state: row.freshnessState)
                }
                HStack(spacing: 8) {
                    Label(label(for: displayRow), systemImage: symbol(for: displayRow))
                        .font(.caption2.weight(.medium))
                    Text(shortContext(for: displayRow))
                        .font(.caption2)
                        .foregroundStyle(.secondary)
                        .lineLimit(1)
                        .truncationMode(.middle)
                }
            }
            .padding(.horizontal, 10)
            .padding(.vertical, 8)
            .frame(maxWidth: .infinity, alignment: .leading)
            .background(
                row.artifactID == selectedRowID
                    ? Color.accentColor.opacity(0.12)
                    : Color(nsColor: .controlBackgroundColor),
                in: RoundedRectangle(cornerRadius: 10)
            )
            .overlay(
                RoundedRectangle(cornerRadius: 10)
                    .stroke(
                        row.artifactID == selectedRowID
                            ? Color.accentColor.opacity(0.45)
                            : Color.clear,
                        lineWidth: 1
                    )
            )
        }
        .buttonStyle(.plain)
        .accessibilityLabel(row.accessibilityLabel)
    }

    private func displayRow(
        for row: P031ArtifactViewerPresentation
    ) -> P031ArtifactViewerPresentation {
        previewRowsByArtifactID[row.artifactID] ?? row
    }

    private func artifactPreviewScroll(
        selectedRow: P031ArtifactViewerPresentation?,
        selectedListRow: P031ArtifactViewerPresentation?
    ) -> some View {
        ScrollViewReader { proxy in
            ScrollView {
                Color.clear
                    .frame(height: 0)
                    .id(artifactPreviewTopAnchorID)
                artifactPreview(selectedRow: selectedRow)
                    .padding(.trailing, 6)
                    .frame(maxWidth: .infinity, alignment: .topLeading)
            }
            .accessibilityIdentifier("p031-artifact-preview-scroll")
            .onChange(of: selectedRow?.artifactID) {
                proxy.scrollTo(artifactPreviewTopAnchorID, anchor: .top)
            }
            .task(id: selectedListRow?.artifactID) {
                await loadPreviewIfNeeded(for: selectedListRow)
            }
        }
    }

    @ViewBuilder
    private func artifactPreview(selectedRow: P031ArtifactViewerPresentation?) -> some View {
        if let selectedRow {
            VStack(alignment: .leading, spacing: 10) {
                HStack(alignment: .top, spacing: 12) {
                    VStack(alignment: .leading, spacing: 3) {
                        Text(selectedRow.title)
                            .font(.subheadline.weight(.semibold))
                            .lineLimit(2)
                            .truncationMode(.middle)
                        Text(selectedRow.subtitle)
                            .font(.caption)
                            .foregroundStyle(.secondary)
                            .lineLimit(2)
                            .truncationMode(.middle)
                    }
                    Spacer()
                    Label(label(for: selectedRow), systemImage: symbol(for: selectedRow))
                        .font(.caption.weight(.medium))
                        .foregroundStyle(.secondary)
                }
                Divider()
                if loadingPreviewArtifactID == selectedRow.artifactID,
                   selectedRow.preparedPreview == nil {
                    VStack(alignment: .leading, spacing: 12) {
                        ForgeSkeleton.headline(width: 250)
                        ForgeSkeleton.text(width: .infinity)
                        ForgeSkeleton.text(width: .infinity)
                        ForgeSkeleton.text(width: 300)
                    }
                    .frame(maxWidth: .infinity, minHeight: 180, alignment: .topLeading)
                } else if let preparedPreview = selectedRow.preparedPreview,
                   let context = renderContext(for: selectedRow) {
                    ArtifactContentRenderer(preparedPreview: preparedPreview, context: context)
                        .frame(maxWidth: .infinity, minHeight: 180, alignment: .topLeading)
                } else {
                    ForgeEmptyState(
                        title: "Payload unavailable",
                        systemImage: "exclamationmark.triangle",
                        description: selectedRow.unavailableReason ?? "GraphQL did not return renderable artifact content."
                    )
                }
            }
        } else if !rows.isEmpty {
            ForgeEmptyState(
                title: "No artifact selected",
                systemImage: "doc.text.magnifyingglass",
                description: "The first visible artifact is selected automatically when filters match results."
            )
        }
    }

    private func synchronizeSelection(with visibleRows: [P031ArtifactViewerPresentation]) {
        let displayedRows = groupedRows(from: visibleRows).flatMap(\.rows)
        let visibleIDs = Set(visibleRows.map(\.artifactID))
        if let selectedArtifactID, visibleIDs.contains(selectedArtifactID) {
            return
        }
        selectedArtifactID = displayedRows.first?.artifactID
    }

    private func applyFocusedStageIfNeeded(_ stageID: String?) {
        guard let stageID,
              rows.contains(where: { stageFilterID(for: $0) == stageID })
        else { return }
        selectedStageID = stageID
    }

    private func loadPreviewIfNeeded(for row: P031ArtifactViewerPresentation?) async {
        guard let row else {
            ForgeLogger.ui.debug("P031 artifact preview skipped: no selected row")
            return
        }
        guard previewRowsByArtifactID[row.artifactID] == nil else {
            ForgeLogger.ui.debug("P031 artifact preview skipped: cached artifactID=\(row.artifactID)")
            return
        }
        ForgeLogger.ui.info(
            "P031 artifact preview request starting artifactID=\(row.artifactID) listPayloadState=\(row.payloadState.rawValue) listRenderMode=\(String(describing: row.renderMode)) listHasPreview=\((row.preparedPreview != nil)) listReason=\(row.unavailableReason ?? "nil")"
        )
        loadingPreviewArtifactID = row.artifactID
        let preview = await loadArtifactPreview(row.artifactID)
        guard selectedArtifactID == row.artifactID else {
            ForgeLogger.ui.info(
                "P031 artifact preview ignored stale response artifactID=\(row.artifactID) currentSelection=\(selectedArtifactID ?? "nil")"
            )
            if loadingPreviewArtifactID == row.artifactID {
                loadingPreviewArtifactID = nil
            }
            return
        }
        if let preview {
            ForgeLogger.ui.info(
                "P031 artifact preview received artifactID=\(row.artifactID) payloadState=\(preview.payloadState.rawValue) renderMode=\(String(describing: preview.renderMode)) hasPreview=\((preview.preparedPreview != nil)) previewChars=\(preview.preparedPreview?.content.count ?? 0) reason=\(preview.unavailableReason ?? "nil")"
            )
            previewRowsByArtifactID[row.artifactID] = preview
        } else {
            ForgeLogger.ui.error(
                "P031 artifact preview loader returned nil artifactID=\(row.artifactID)"
            )
        }
        if loadingPreviewArtifactID == row.artifactID {
            loadingPreviewArtifactID = nil
        }
    }

    private func matchesFilters(_ row: P031ArtifactViewerPresentation) -> Bool {
        if selectedStageID != Self.allFilterID, stageFilterID(for: row) != selectedStageID {
            return false
        }
        if selectedAgentID != Self.allFilterID, agentFilterID(for: row) != selectedAgentID {
            return false
        }
        if selectedTypeID != Self.allFilterID,
           P031ArtifactTypeFilter.resolve(row).rawValue != selectedTypeID {
            return false
        }

        let query = artifactSearchText.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !query.isEmpty else { return true }
        return searchableText(for: row).localizedCaseInsensitiveContains(query)
    }

    private func searchableText(for row: P031ArtifactViewerPresentation) -> String {
        [
            row.title,
            row.subtitle,
            row.stageID,
            row.stageLabel,
            row.iteration.map { "Iteration \($0)" },
            row.attemptNumber.map { "Attempt \($0)" },
            row.agentID,
            row.contractID,
            row.format,
            row.unavailableReason,
        ]
        .compactMap { $0 }
        .joined(separator: " ")
    }

    private func filterOptions(from pairs: [(String, String)]) -> [P031ArtifactFilterOption] {
        var titleByID: [String: String] = [:]
        for pair in pairs where !pair.0.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
            titleByID[pair.0, default: pair.1] = pair.1
        }
        return titleByID
            .map { P031ArtifactFilterOption(id: $0.key, title: $0.value) }
            .sorted {
                $0.title.localizedStandardCompare($1.title) == .orderedAscending
            }
    }

    private func agentFilterID(for row: P031ArtifactViewerPresentation) -> String {
        let agent = row.agentID?.trimmingCharacters(in: .whitespacesAndNewlines)
        return agent?.isEmpty == false ? agent! : Self.unknownAgentID
    }

    private func agentTitle(forFilterID id: String) -> String {
        id == Self.unknownAgentID ? "Unknown agent" : id
    }

    private func stageTitle(for row: P031ArtifactViewerPresentation) -> String {
        let label = row.stageLabel?.trimmingCharacters(in: .whitespacesAndNewlines)
        return label?.isEmpty == false ? label! : "Stage \(row.stageID)"
    }

    private func stageFilterID(for row: P031ArtifactViewerPresentation) -> String {
        row.stageExecutionID ?? row.stageID
    }

    private func shortContext(for row: P031ArtifactViewerPresentation) -> String {
        let labels = [
            row.iteration.map { "Iter \($0)" },
            row.attemptNumber.map { "att \($0)" },
            row.agentID,
        ]
        .compactMap { $0?.trimmingCharacters(in: .whitespacesAndNewlines) }
        .filter { !$0.isEmpty }
        return labels.isEmpty ? row.subtitle : labels.joined(separator: " / ")
    }

    private func resetFilters() {
        artifactSearchText = ""
        selectedStageID = Self.allFilterID
        selectedAgentID = Self.allFilterID
        selectedTypeID = Self.allFilterID
    }

    private func renderContext(for row: P031ArtifactViewerPresentation) -> ArtifactRenderContext? {
        let format: ArtifactFormat?
        switch row.renderMode {
        case .markdown: format = .markdown
        case .json: format = .json
        case .diff: format = .diff
        case .plainText: format = .report
        case .metadataOnly, .unavailable: format = nil
        }
        return format.map { ArtifactRenderContext.explicitNamed(format: $0, artifactName: row.title) }
    }

    private func label(for row: P031ArtifactViewerPresentation) -> String {
        switch row.renderMode {
        case .markdown: return "Markdown"
        case .json: return "JSON"
        case .diff: return "Diff"
        case .plainText: return "Text"
        case .metadataOnly: return "Metadata"
        case .unavailable: return row.payloadState == .available ? "Open to preview" : "No preview"
        }
    }

    private func symbol(for row: P031ArtifactViewerPresentation) -> String {
        switch row.renderMode {
        case .markdown: return "doc.richtext"
        case .json: return "curlybraces"
        case .diff: return "plusminus"
        case .plainText: return "doc.text"
        case .metadataOnly: return "info.circle"
        case .unavailable: return row.payloadState == .available ? "doc.text.magnifyingglass" : "exclamationmark.triangle"
        }
    }
}

private struct P031ArtifactFilterOption: Identifiable, Equatable {
    let id: String
    let title: String
}

private struct P031ArtifactGroup: Identifiable, Equatable {
    let id: String
    let title: String
    var rows: [P031ArtifactViewerPresentation]
}

private enum P031ArtifactGrouping: String, CaseIterable, Identifiable {
    case iteration, stage, agent, type
    var id: String { rawValue }
    var title: String { rawValue.capitalized }

    func group(for row: P031ArtifactViewerPresentation) -> P031ArtifactGroup {
        switch self {
        case .iteration:
            return P031ArtifactGroup(id: iterationGroupID(for: row), title: iterationGroupTitle(for: row), rows: [])
        case .stage:
            let label = row.stageLabel?.trimmingCharacters(in: .whitespacesAndNewlines)
            return P031ArtifactGroup(id: "stage:\(row.stageID)", title: label?.isEmpty == false ? label! : "Stage \(row.stageID)", rows: [])
        case .agent:
            let agent = row.agentID?.trimmingCharacters(in: .whitespacesAndNewlines)
            let title = agent?.isEmpty == false ? agent! : "Unknown agent"
            return P031ArtifactGroup(id: "agent:\(title)", title: title, rows: [])
        case .type:
            let kind = P031ArtifactTypeFilter.resolve(row)
            return P031ArtifactGroup(id: "type:\(kind.rawValue)", title: kind.title, rows: [])
        }
    }

    func sortedGroups(_ groups: [P031ArtifactGroup]) -> [P031ArtifactGroup] {
        guard self == .iteration else { return groups }
        return groups.sorted { lhs, rhs in
            let l = iterationSortKey(for: lhs), r = iterationSortKey(for: rhs)
            if l.iteration != r.iteration { return l.iteration < r.iteration }
            if l.attempt != r.attempt { return l.attempt < r.attempt }
            return l.title.localizedStandardCompare(r.title) == .orderedAscending
        }
    }

    private func iterationGroupID(for row: P031ArtifactViewerPresentation) -> String {
        guard let iteration = row.iteration else { return "iteration:unknown" }
        return "iteration:\(iteration):attempt:\(row.attemptNumber.map(String.init) ?? "unknown")"
    }

    private func iterationGroupTitle(for row: P031ArtifactViewerPresentation) -> String {
        guard let iteration = row.iteration else { return "Unknown iteration" }
        return row.attemptNumber.map { "Iteration \(iteration), attempt \($0)" } ?? "Iteration \(iteration)"
    }

    private func iterationSortKey(for group: P031ArtifactGroup) -> (iteration: Int, attempt: Int, title: String) {
        guard let row = group.rows.first, let iteration = row.iteration else { return (Int.max, Int.max, group.title) }
        return (-iteration, -(row.attemptNumber ?? 0), group.title)
    }
}

private enum P031ArtifactTypeFilter: String, CaseIterable, Identifiable {
    case summary, review, report, diff, diagnostic, receipt, transcript, release
    case delivery, test, markdown, json, text, metadata, unavailable, other
    var id: String { rawValue }
    var title: String { self == .json ? "JSON" : rawValue.capitalized }

    static func resolve(_ row: P031ArtifactViewerPresentation) -> P031ArtifactTypeFilter {
        let h = [row.title, row.contractID, row.subtitle, row.format].joined(separator: " ").lowercased()
        if h.contains("summary") { return .summary }
        if h.contains("review") { return .review }
        if h.contains("report") { return .report }
        if h.contains("diff") || h.contains("patch") || row.renderMode == .diff { return .diff }
        if h.contains("diagnostic") || h.contains("trace") || h.contains("debug") || h.contains("log") { return .diagnostic }
        if h.contains("receipt") { return .receipt }
        if h.contains("transcript") { return .transcript }
        if h.contains("release") || h.contains("manifest") { return .release }
        if h.contains("delivery") || h.contains("publish") || h.contains("upload") { return .delivery }
        if h.contains("test") { return .test }
        switch row.renderMode {
        case .markdown: return .markdown
        case .json: return .json
        case .diff: return .diff
        case .plainText: return .text
        case .metadataOnly: return .metadata
        case .unavailable: return .unavailable
        }
    }
}

private struct P031ReportMetadataCard: View {
    let rows: [P031ReportMetadataRowPresentation]

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            Text("Reports")
                .font(.headline)
            if rows.isEmpty {
                ForgeEmptyState(
                    title: "No reports",
                    systemImage: "terminal",
                    description: "No report metadata projections returned."
                )
            } else {
                ForEach(Array(rows.enumerated()), id: \.offset) { _, row in
                    VStack(alignment: .leading, spacing: 8) {
                        HStack(alignment: .center, spacing: 12) {
                            Text(row.title)
                                .font(.subheadline.weight(.semibold))
                                .lineLimit(1)
                                .truncationMode(.middle)
                            Spacer(minLength: 8)
                            Label(row.availabilityLabel, systemImage: row.availabilitySymbolName)
                                .font(.caption.weight(.medium))
                                .foregroundStyle(row.canOpenPayload ? .primary : .secondary)
                                .lineLimit(1)
                                .truncationMode(.middle)
                                .frame(width: CGFloat(row.payloadIndicatorSlotWidth), alignment: .trailing)
                        }
                        P031CopyItemsView(items: row.copyItems)
                    }
                    .padding(12)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .background(Color(nsColor: .controlBackgroundColor), in: RoundedRectangle(cornerRadius: 12))
                    .accessibilityLabel(row.accessibilityLabel)
                }
            }
        }
    }
}

private struct P031DaemonLifecycleCard: View {
    let presentation: P031DaemonLifecyclePresentation?

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            HStack {
                Text("Daemon lifecycle")
                    .font(.headline)
                Spacer()
                if let presentation {
                    P031FreshnessBadge(snapshot: presentation.freshness)
                }
            }
            if let presentation {
                P031CalloutCard(
                    title: presentation.title,
                    bodyText: presentation.detailLabel ?? presentation.refreshFeedbackText,
                    accentColor: daemonAccentColor(for: presentation.state)
                ) {
                    VStack(alignment: .leading, spacing: 10) {
                        P031BadgeRow(labels: presentation.badgeLabels)
                        P031CopyItemsView(items: presentation.copyItems)
                        if let errorDescription = presentation.errorDescription {
                            Text(errorDescription)
                                .font(.caption)
                                .foregroundStyle(.secondary)
                        }
                    }
                }
            } else {
                VStack(alignment: .leading, spacing: 6) {
                    ForgeSkeleton.headline(width: 200)
                    ForgeSkeleton.text(width: 150)
                }
                .padding()
            }
        }
        .accessibilityIdentifier("p031-daemon-lifecycle-card")
    }

    private func daemonAccentColor(for state: P031DaemonLifecycleState?) -> Color {
        switch state {
        case .ready:
            return .green
        case .degraded:
            return .orange
        case .failed:
            return .red
        case .restarting, .starting, .notStarted, .shutdown, nil:
            return .secondary
        }
    }
}

private struct P031CopyItemsView: View {
    let items: [P031DiagnosticCopyItem]

    var body: some View {
        if items.isEmpty {
            EmptyView()
        } else {
            FlowLayout(spacing: 8) {
                ForEach(Array(items.enumerated()), id: \.offset) { _, item in
                    Button {
                        copyToPasteboard(item.value)
                    } label: {
                        Label(item.label, systemImage: "doc.on.doc")
                            .font(.caption)
                    }
                    .buttonStyle(.bordered)
                    .controlSize(.small)
                }
            }
        }
    }

    private func copyToPasteboard(_ value: String) { copyToHostPasteboard(value) }
}

private struct P031BadgeRow: View {
    let labels: [String]

    var body: some View {
        FlowLayout(spacing: 6) {
            ForEach(labels, id: \.self) { label in
                Text(label)
                    .font(.caption2.weight(.medium))
                    .padding(.horizontal, 8)
                    .padding(.vertical, 4)
                    .background(Color.accentColor.opacity(0.12), in: Capsule())
            }
        }
    }
}

private struct P031FreshnessBadge: View {
    let label: String
    let tint: Color

    init(snapshot: P031FreshnessSnapshot) { self.init(state: snapshot.state) }

    init(state: P031FreshnessState) {
        switch state {
        case .live: (label, tint) = ("Live", .green)
        case .refreshing: (label, tint) = ("Refreshing", .blue)
        case .projectionLag: (label, tint) = ("Projection lag", .orange)
        case .stale: (label, tint) = ("Stale", .yellow)
        case .unavailable: (label, tint) = ("Unavailable", .red)
        case .unauthorized: (label, tint) = ("Unauthorized", .secondary)
        }
    }

    var body: some View {
        Text(label)
            .font(.caption2.weight(.semibold))
            .padding(.horizontal, 8)
            .padding(.vertical, 4)
            .background(tint.opacity(0.14), in: Capsule())
            .foregroundStyle(tint)
            .accessibilityIdentifier("p031-freshness-\(label.lowercased().replacingOccurrences(of: " ", with: "-"))")
    }
}

private nonisolated func makeCallerRequestID() -> String {
    UUID().uuidString.lowercased()
}

#if DEBUG
#Preview("Stages") {
    P036RunsHomePreviewHost(initialTab: .stages)
        .frame(width: 1200, height: 780)
}

#Preview("Artifacts") {
    P036RunsHomePreviewHost(initialTab: .artifacts)
        .frame(width: 1200, height: 780)
}

#Preview("Overview") {
    P036RunsHomePreviewHost(initialTab: .overview)
        .frame(width: 1200, height: 780)
}

#Preview("Timeline") {
    P036RunsHomePreviewHost(initialTab: .timeline)
        .frame(width: 1200, height: 780)
}

private struct P036RunsHomePreviewHost: View {
    let initialTab: P031RunDetailTab

    @StateObject private var model = P031ThinReadDashboardModel.previewLoaded()
    @StateObject private var workbench = RunsWorkbenchPresentationModel()

    var body: some View {
        RunsHomeView(model: model, workbench: workbench, initialTab: initialTab)
            .onAppear {
                if let runsHome = model.runsHome {
                    workbench.populate(from: runsHome)
                }
                if let runDetail = model.runDetail {
                    workbench.populate(from: runDetail)
                }
                workbench.populate(daemon: model.daemonLifecycle, scheduler: model.schedulerHealth)
            }
    }
}

#endif

#Preview("Timeline Card") {
    P036TimelineWorkbenchCard(entries: [
        .init(id: "agent-session", kind: .sessionEvent, title: "Code Writer", detail: "Session started", timestamp: Date(), displayTime: "08:00", stageID: "implementation_refined", surfaceLabel: "session_event", agentID: "code-writer", sessionID: "session-active", isCollapsed: false),
        .init(id: "agent-tool", kind: .mergedTool, title: "Code Writer", detail: "Tool: edit (running)", timestamp: Date(), displayTime: "08:01", stageID: "implementation_refined", surfaceLabel: "merged_tool", agentID: "code-writer", sessionID: "session-active", isCollapsed: false),
        .init(id: "completed-agent-noise", kind: .text, title: "Previous Agent", detail: "Collapsed after completion", timestamp: Date(), displayTime: "07:58", stageID: "implementation_reviewed", surfaceLabel: "text", agentID: "previous-agent", sessionID: "session-complete", isCollapsed: true),
    ], activeAgents: [], resolveTimelineRawDetail: { _ in
        P031TimelineRawDetailReadModel(status: .missing, rawDetail: nil, rawDetailBytes: nil, rawDetailDigest: nil, errorReason: .handleNotFound)
    })
    .frame(width: 760)
    .padding()
}

private let p093TimelinePromptPreviewDetail = """
## System Instructions
Review the proposal as a macOS specialist. Focus on native macOS interaction patterns, SwiftUI/AppKit fit, accessibility, windowing, menus, keyboard workflows, and platform-specific UX risk. Output only the proposal_review_v1 contract.
---
## Task: dynamic_review_proposal_reviewer_macos
Run meta-root (absolute): /Users/user/Documents/Chainworks Forge/.chainworks/runs/260ec20f-549a-487c-9bbe-698166801218
Workspace root: /Users/user/Documents/Chainworks Forge

### Input Artifacts
- `idea_brief` -> `/Users/user/Documents/Chainworks Forge/.chainworks/runs/260ec20f-549a-487c-9bbe-698166801218/context/idea.md`
- `proposal_current` -> `/Users/user/Documents/Chainworks Forge/.chainworks/runs/260ec20f-549a-487c-9bbe-698166801218/proposals/current/proposal.md`
- `proposal_feedback_coverage` -> `/Users/user/Documents/Chainworks Forge/.chainworks/runs/260ec20f-549a-487c-9bbe-698166801218/reviews/proposal/feedback-coverage.json`
- `reviewer_scope_plan` -> `/Users/user/Documents/Chainworks Forge/.chainworks/runs/260ec20f-549a-487c-9bbe-698166801218/reviews/proposal/reviewer-scope-plan.json`
- `score_lift_backlog` -> `/Users/user/Documents/Chainworks Forge/.chainworks/runs/260ec20f-549a-487c-9bbe-698166801218/reviews/proposal/score-lift-backlog.json`

### Required Outputs
Return each required output through the final `CHAINWORKS_OUTPUT` object using the canonical path keys below; the engine will materialize canonical files after contract validation.
Tool stdout is not an output channel. Only the final assistant message is settled for `CHAINWORKS_OUTPUT`. Do not call shell `echo`, `printf`, or file-writing commands to return `CHAINWORKS_OUTPUT`.
- `proposal_review_macos` -> `/Users/user/Documents/Chainworks Forge/.chainworks/runs/260ec20f-549a-487c-9bbe-698166801218/reviews/proposal/macos.json`

### Structured Output Requirements
CRITICAL: Each required output file must contain exactly one top-level JSON object and nothing else.
- Do NOT wrap the JSON in code fences.
- Do NOT emit markdown, prose, or companion files unless they are explicitly listed as required outputs.
- Every listed field below MUST be present in the JSON, with its correct type.
"""

#Preview("Timeline Prompt Detail") {
    P093FormattedTimelineDetail(
        result: P093TimelineFormattedResult.render(detail: p093TimelinePromptPreviewDetail)
    )
    .frame(width: 1200, height: 420)
    .padding()
}

#if DEBUG
struct P093TimelineProofSurface: View {
    var singleAgentOnly = false

    var body: some View {
        ZStack(alignment: .topLeading) {
            ScrollView {
                P036TimelineWorkbenchCard(
                    entries: proofEntries,
                    activeAgents: proofAgents,
                    resolveTimelineRawDetail: { _ in
                        P031TimelineRawDetailReadModel(
                            status: .available,
                            rawDetail: p093TimelinePromptPreviewDetail,
                            rawDetailBytes: p093TimelinePromptPreviewDetail.utf8.count,
                            rawDetailDigest: "p093-proof-detail",
                            errorReason: nil
                        )
                    }
                )
                .padding(24)
            }
            .frame(minWidth: 920, minHeight: 620)

            Color.clear
                .frame(width: 1, height: 1)
                .accessibilityIdentifier("ui-test-direct-surface-ready-p093_timeline_proof")
        }
    }

    private var proofAgents: [RunsWorkbenchPresentationModel.ActiveTimelineAgent] {
        let agents: [RunsWorkbenchPresentationModel.ActiveTimelineAgent] = [
            .init(id: "code_writer", title: "Code Writer", providerID: "codex", stageID: "state_10_implementation_refined", stageLabel: "Implementation refined", taskLabel: "refine_implementation", status: "running", sessionID: "session-p093-code-writer", latestAt: Date(timeIntervalSince1970: 1_778_000_000), eventCount: 2, selectionOrder: 0, selectionUnavailableReason: nil),
            .init(id: "reviewer", title: "Reviewer", providerID: "claude", stageID: "state_9_implementation_reviewed", stageLabel: "Implementation reviewed", taskLabel: "review_implementation", status: "running", sessionID: "session-p093-reviewer", latestAt: Date(timeIntervalSince1970: 1_777_999_900), eventCount: 1, selectionOrder: 1, selectionUnavailableReason: nil),
        ]
        return singleAgentOnly ? Array(agents.prefix(1)) : agents
    }

    private var proofEntries: [RunsWorkbenchPresentationModel.TimelineEntry] {
        let responseBody = """
            Streaming response body with `inline code` and a short list.

            - first
            - second

            ```json
            {
              "contract": "proposal_review_v1",
              "verdict": "ready"
            }
            ```
            """
        let codeWriterEntries: [RunsWorkbenchPresentationModel.TimelineEntry] = [
            .init(id: "rte_p093_prompt", kind: .text, title: "Prompt sent", detail: p093TimelinePromptPreviewDetail, timestamp: Date(timeIntervalSince1970: 1_778_000_010), displayTime: "10:00:10", stageID: "state_10_implementation_refined", surfaceLabel: "operator_prompt", agentID: "code_writer", sessionID: "session-p093-code-writer", isCollapsed: false, rawDetail: p093TimelinePromptPreviewDetail, rawDetailBytes: p093TimelinePromptPreviewDetail.utf8.count, rawDetailTruncated: false, rawDetailHandle: nil, rawDetailDigest: "p093-proof-detail", fullRawAvailable: true, detailDigest: "p093-proof-detail", detailCharCount: p093TimelinePromptPreviewDetail.count, chunkCount: 1, isStreaming: false, isTerminal: true, stateLabel: "state_10_implementation_refined", providerID: "codex"),
            .init(id: "rte_p093_tool", kind: .mergedTool, title: "Provider activity", detail: "completed · rg -n \"TimelineEntryRow\" \"Chainworks Forge/Views/RunsHomeView.swift\"", timestamp: Date(timeIntervalSince1970: 1_778_000_015), displayTime: "10:00:15", stageID: "state_10_implementation_refined", surfaceLabel: "provider_activity", agentID: "code_writer", sessionID: "session-p093-code-writer", isCollapsed: false, isStreaming: false, isTerminal: true, stateLabel: "state_10_implementation_refined", providerID: "codex"),
            .init(id: "rte_p093_response", kind: .text, title: "Agent response complete", detail: "Completed response summary: proposal review output ready.", timestamp: Date(timeIntervalSince1970: 1_778_000_020), displayTime: "10:00:20", stageID: "state_10_implementation_refined", surfaceLabel: "agent_summary", agentID: "code_writer", sessionID: "session-p093-code-writer", isCollapsed: false, rawDetail: responseBody, rawDetailBytes: responseBody.utf8.count, rawDetailTruncated: false, rawDetailHandle: nil, rawDetailDigest: "p093-proof-response-detail", fullRawAvailable: true, detailDigest: "p093-proof-response-detail", detailCharCount: 164, chunkCount: 4, isStreaming: false, isTerminal: true, stateLabel: "state_10_implementation_refined", providerID: "codex"),
        ]
        guard !singleAgentOnly else { return codeWriterEntries }
        return codeWriterEntries + [
            .init(id: "rte_p093_reviewer", kind: .text, title: "Reviewer note", detail: "Reviewer-only timeline entry.", timestamp: Date(timeIntervalSince1970: 1_778_000_030), displayTime: "10:00:30", stageID: "state_9_implementation_reviewed", surfaceLabel: "text_chunk", agentID: "reviewer", sessionID: "session-p093-reviewer", isCollapsed: false, isStreaming: true, isTerminal: false, stateLabel: "state_9_implementation_reviewed", providerID: "claude"),
        ]
    }
}

struct P103TimelineProofSurface: View {
    @State private var selectedArtifactID: String? = nil

    var body: some View {
        ZStack(alignment: .topLeading) {
            ScrollView {
                VStack(alignment: .leading, spacing: 20) {
                    P036TimelineWorkbenchCard(
                        entries: proofEntries, activeAgents: proofAgents, stageCards: proofStages, artifactViewerRows: proofArtifacts,
                        resolveTimelineRawDetail: { _ in
                            P031TimelineRawDetailReadModel(status: .available, rawDetail: "Proof details for P103", rawDetailBytes: 24, rawDetailDigest: "p103-proof-digest", errorReason: nil)
                        },
                        onSelectArtifact: { selectedArtifactID = $0 }
                    )

                    if let selectedArtifactID {
                        P031ArtifactViewerCard(
                            rows: proofArtifacts, focusedStageID: nil,
                            loadArtifactPreview: { id in proofArtifacts.first { $0.artifactID == id } },
                            externalSelectedArtifactID: Binding(get: { selectedArtifactID }, set: { self.selectedArtifactID = $0 })
                        )
                    }
                }
                .padding(24)
            }
            .frame(minWidth: 920, minHeight: 620)

            Color.clear.frame(width: 1, height: 1)
                .accessibilityIdentifier("ui-test-direct-surface-ready-p103_timeline_proof")
        }
    }

    private var proofStages: [RunsWorkbenchPresentationModel.StageCard] {
        [.init(id: "stage-impl", ordinal: 1, title: "Implementation", ownerAgentTitle: "Coder", status: "running", statusText: "In Progress", isCurrent: true, iterationText: "Iteration 1", attemptText: "Attempt 1", attemptNumber: 1, startedLabel: "10:00:00", completedLabel: nil, durationLabel: "2m", evidenceLabels: [], artifactCount: 0, communicationCount: 0, approvalRequired: false, occurrences: [], hiddenOccurrenceCount: 0, transitions: [])]
    }

    private var proofAgents: [RunsWorkbenchPresentationModel.ActiveTimelineAgent] {
        [
            .init(id: "coder", title: "Coder", providerID: "codex", stageID: "stage-impl", stageLabel: "Implementation", taskLabel: "write_code", status: "running", sessionID: "sess-coder", latestAt: Date(timeIntervalSince1970: 1_778_000_020), eventCount: 1, selectionOrder: 0, selectionUnavailableReason: nil),
            .init(id: "reviewer", title: "Reviewer", providerID: "claude", stageID: "stage-impl", stageLabel: "Implementation", taskLabel: "review_code", status: "running", sessionID: "sess-reviewer", latestAt: Date(timeIntervalSince1970: 1_778_000_015), eventCount: 1, selectionOrder: 1, selectionUnavailableReason: nil),
        ]
    }

    private var proofEntries: [RunsWorkbenchPresentationModel.TimelineEntry] {
        [
            .init(id: "rte_p103_coder_chunk", kind: .sessionEvent, title: "Code generated", detail: "Writing Swift presentation model", timestamp: Date(timeIntervalSince1970: 1_778_000_020), displayTime: "10:00:20", stageID: "stage-impl", surfaceLabel: "final_response", agentID: "coder", sessionID: "sess-coder", isCollapsed: false, isStreaming: false, isTerminal: true, providerID: "codex", attemptIndex: 1, agentExecutionID: "exec-coder-1", stageExecutionID: "stage-impl-1"),
            .init(id: "rte_p103_reviewer_event", kind: .sessionEvent, title: "Review completed", detail: "Architecture conformance verified", timestamp: Date(timeIntervalSince1970: 1_778_000_015), displayTime: "10:00:15", stageID: "stage-impl", surfaceLabel: "final_response", agentID: "reviewer", sessionID: "sess-reviewer", isCollapsed: false, isStreaming: false, isTerminal: true, providerID: "claude", attemptIndex: 1, agentExecutionID: "exec-reviewer-1", stageExecutionID: "stage-impl-1"),
        ]
    }

    private var proofArtifacts: [P031ArtifactViewerPresentation] {
        [
            .init(artifactID: "art-p103-1", stageID: "stage-impl", stageExecutionID: "stage-impl-1", stageLabel: "Implementation", iteration: 1, attemptNumber: 1, agentID: "coder", sourceAgentExecutionID: "exec-coder-1", contractID: "contract-impl-patch", format: "diff", title: "Implementation Patch", subtitle: "contract-impl-patch / diff / coder", renderMode: .plainText, payloadState: .available, preparedPreview: nil, unavailableReason: nil, freshnessState: .live, accessibilityLabel: "Implementation Patch, iteration 1, attempt 1"),
            .init(artifactID: "art-p103-2", stageID: "stage-impl", stageExecutionID: "stage-impl-1", stageLabel: "Implementation", iteration: 1, attemptNumber: 1, agentID: "reviewer", sourceAgentExecutionID: "exec-reviewer-1", contractID: "contract-review-notes", format: "markdown", title: "Review Notes", subtitle: "contract-review-notes / markdown / reviewer", renderMode: .plainText, payloadState: .available, preparedPreview: nil, unavailableReason: nil, freshnessState: .live, accessibilityLabel: "Review Notes, iteration 1, attempt 1"),
        ]
    }
}
#endif

private struct P036SystemReadinessCard: View {
    let health: RunsWorkbenchPresentationModel.FreshnessHealth

    var body: some View {
        VStack(alignment: .leading, spacing: 16) {
            HStack {
                Text("System readiness")
                    .font(ForgeTypography.sectionHeader)
                Spacer()
                if health.isReadinessDeferred {
                    Label("Readiness pending", systemImage: "clock.badge.questionmark")
                        .foregroundStyle(.secondary)
                        .accessibilityIdentifier("readiness-deferred")
                } else if health.isSystemReady {
                    Label("Ready", systemImage: "checkmark.circle.fill")
                        .foregroundStyle(ForgeStatusColor.success)
                } else {
                    Label("Action required", systemImage: "exclamationmark.triangle.fill")
                        .foregroundStyle(ForgeStatusColor.warning)
                }
            }

            Divider()

            Grid(alignment: .leading, horizontalSpacing: 20, verticalSpacing: 10) {
                GridRow {
                    Text("Daemon")
                    Text(health.daemonHealth)
                        .foregroundStyle(.secondary)
                }
                GridRow {
                    Text("MCP Hub")
                    Text(health.mcpHubStatus)
                        .foregroundStyle(.secondary)
                }
                GridRow {
                    Text("Capabilities")
                    Text(health.capabilitiesStatus)
                        .foregroundStyle(.secondary)
                }
                if let scheduler = health.schedulerHealth {
                    GridRow {
                        Text("Scheduler")
                        Text(scheduler)
                            .foregroundStyle(.secondary)
                    }
                }
                GridRow {
                    Text("Freshness")
                    Text(health.freshness)
                        .foregroundStyle(.secondary)
                }
            }
            .font(.subheadline)
        }
        .padding(20)
        .background(Color.primary.opacity(0.03))
        .cornerRadius(12)
    }
}

private struct P036RunDetailSummaryCard: View {
    let header: RunsWorkbenchPresentationModel.SummaryHeader
    let onCheckSystemReadiness: () -> Void
    @State private var copyFeedback: String?

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            HStack {
                VStack(alignment: .leading, spacing: 4) {
                    Text(header.title)
                        .font(.title2.weight(.bold))
                    Text(header.status)
                        .font(.subheadline)
                        .foregroundStyle(.secondary)
                    if let runID = header.runID {
                        runIDCopyControl(runID)
                    }
                }
                Spacer()

                Button(action: onCheckSystemReadiness) {
                        Label("Check readiness", systemImage: "checkmark.shield")
                }
                .buttonStyle(.bordered)
                .controlSize(.small)
            }
        }
        .padding(20)
        .background(Color.primary.opacity(0.03))
        .cornerRadius(12)
    }

    private func runIDCopyControl(_ runID: String) -> some View {
        Button {
            copyRunID(runID)
        } label: {
            Label("Run \(shortRunID(runID))", systemImage: "doc.on.doc")
                .labelStyle(.titleAndIcon)
        }
        .buttonStyle(.bordered)
        .controlSize(.small)
        .font(.caption.weight(.semibold))
        .foregroundStyle(ForgeColor.Text.secondary)
        .help(copyFeedback ?? "Copy full run ID: \(runID)")
        .accessibilityLabel("Copy run ID \(runID)")
        .accessibilityIdentifier("run-overview-copy-run-id")
    }

    private func shortRunID(_ runID: String) -> String {
        let prefix = String(runID.prefix(5))
        return runID.count > 5 ? "\(prefix)..." : prefix
    }

    private func copyRunID(_ runID: String) {
        #if os(macOS)
        copyToHostPasteboard(runID)
        copyFeedback = "Copied full run ID"
        #endif
    }
}

private struct P036OverviewCommandCenterCard: View {
    let map: RunsWorkbenchPresentationModel.StageMap
    let activeAgents: [RunsWorkbenchPresentationModel.ActiveTimelineAgent]
    let artifacts: [RunsWorkbenchPresentationModel.ArtifactReportRow]
    let recoveryEvidence: [RunsWorkbenchPresentationModel.RecoveryEvidenceRow]

    private var markedCurrentStage: RunsWorkbenchPresentationModel.StageCard? {
        map.stages.first(where: \.isCurrent)
    }

    private var currentStage: RunsWorkbenchPresentationModel.StageCard? {
        markedCurrentStage
            ?? map.stages.first(where: { $0.status == "active" })
            ?? map.stages.first(where: { $0.status == "blocked" })
    }

    private var currentStageIndex: Int? {
        guard let currentStage else { return nil }
        return map.stages.firstIndex(where: { $0.id == currentStage.id })
    }

    private var previousStage: RunsWorkbenchPresentationModel.StageCard? {
        if let currentStageIndex {
            return map.stages[..<currentStageIndex].last(where: { $0.status == "terminal" })
        }
        return map.stages.last(where: { $0.status == "terminal" })
    }

    private var nextTransitions: [RunsWorkbenchPresentationModel.StageTransition] {
        Array((currentStage?.transitions ?? []).prefix(4))
    }

    private var latestCompletedStageArtifacts: [RunsWorkbenchPresentationModel.ArtifactReportRow] {
        guard let previousStage else { return [] }
        let rows = artifacts.filter { $0.presentation.stageID == previousStage.id }
        guard !rows.isEmpty else { return [] }
        let latestIteration = rows.map { $0.presentation.iteration ?? -1 }.max() ?? -1
        let iterationRows = rows.filter { ($0.presentation.iteration ?? -1) == latestIteration }
        let latestAttempt = iterationRows.map { $0.presentation.attemptNumber ?? -1 }.max() ?? -1
        return Array(iterationRows
            .filter { ($0.presentation.attemptNumber ?? -1) == latestAttempt }
            .prefix(5))
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 16) {
            ForgeSectionHeader(
                title: "Run focus",
                subtitle: "Current stage, immediate context, and latest evidence",
                symbol: "scope"
            )

            if map.stages.isEmpty {
                ForgeEmptyState(
                    title: "No stage readback",
                    systemImage: "scope",
                    description: "The control plane has not returned stage topology for this run yet."
                )
            } else {
                P036OverviewStageSnapshotCard(
                    title: "Current stage",
                    stage: currentStage,
                    fallback: "No active stage is marked in readback.",
                    emphasis: .primary
                )

                P036ActiveAgentsReadbackCard(
                    title: "Agents in work",
                    subtitle: markedCurrentStage.map { "Current stage · \($0.title)" } ?? "No current topology stage",
                    agents: activeAgents,
                    stageID: markedCurrentStage?.id,
                    emptyText: "No active agent executions for the current stage."
                )

                HStack(alignment: .top, spacing: 12) {
                    P036OverviewStageSnapshotCard(
                        title: "Previous outcome",
                        stage: previousStage,
                        fallback: "No completed stage before the current one.",
                        emphasis: .secondary
                    )

                    P036OverviewNextStagesCard(transitions: nextTransitions)
                }

                HStack(alignment: .top, spacing: 12) {
                    P036OverviewArtifactsCard(
                        stage: previousStage,
                        rows: latestCompletedStageArtifacts
                    )

                    P036OverviewRecoveryDigest(rows: recoveryEvidence)
                }
            }
        }
        .forgePanel()
        .accessibilityIdentifier("p036-overview-command-center")
    }
}

private enum P036StageStatusStyle {
    static func resolve(_ status: String) -> (label: String, color: Color, icon: String) {
        switch status {
        case "terminal": return ("Completed", ForgeStatusColor.success, "checkmark.circle.fill")
        case "active": return ("Running", ForgeStatusColor.running, "play.circle.fill")
        case "blocked": return ("Blocked", ForgeStatusColor.error, "exclamationmark.octagon.fill")
        case "pending": return ("Pending", ForgeStatusColor.neutral, "clock.fill")
        default: return ("Unavailable", ForgeStatusColor.neutral, "questionmark.circle.fill")
        }
    }
}

private struct P036MetadataChipRow: View {
    let chips: [String]
    var body: some View {
        HStack(spacing: 6) {
            ForEach(chips, id: \.self) { chip in
                Text(chip)
                    .font(ForgeTypography.micro)
                    .foregroundStyle(ForgeColor.Text.secondary)
                    .lineLimit(1)
                    .padding(.horizontal, 7)
                    .padding(.vertical, 3)
                    .background(ForgeColor.Surface.muted, in: Capsule())
            }
        }
    }
}

private struct P036OverviewStageSnapshotCard: View {
    enum Emphasis { case primary, secondary }

    let title: String
    let stage: RunsWorkbenchPresentationModel.StageCard?
    let fallback: String
    let emphasis: Emphasis

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            if let stage {
                if emphasis == .primary {
                    HStack(alignment: .top, spacing: 16) {
                        VStack(alignment: .leading, spacing: 12) {
                            stageHeader(stage)
                            occurrenceStack(for: stage, limit: 3)
                        }
                        .frame(maxWidth: .infinity, alignment: .topLeading)
                        liveFacts(for: stage)
                    }
                } else {
                    stageHeader(stage)
                    let chips = metadataChips(for: stage)
                    if !chips.isEmpty { P036MetadataChipRow(chips: chips) }
                    Divider()
                    occurrenceStack(for: stage, limit: 2)
                }
            } else {
                Text(fallback)
                    .font(ForgeTypography.body)
                    .foregroundStyle(ForgeColor.Text.secondary)
                    .frame(maxWidth: .infinity, minHeight: 86, alignment: .topLeading)
            }
        }
        .padding(emphasis == .primary ? 14 : 12)
        .frame(maxWidth: .infinity, minHeight: emphasis == .primary ? 184 : 156, alignment: .topLeading)
        .background(
            RoundedRectangle(cornerRadius: emphasis == .primary ? 12 : 10, style: .continuous)
                .fill(emphasis == .primary ? ForgeStatusColor.running.opacity(0.07) : ForgeColor.Surface.elevated)
        )
        .overlay {
            RoundedRectangle(cornerRadius: emphasis == .primary ? 12 : 10, style: .continuous)
                .strokeBorder(
                    emphasis == .primary ? ForgeStatusColor.running.opacity(0.72) : ForgeColor.Surface.border,
                    lineWidth: emphasis == .primary ? 2 : 1
                )
        }
    }

    private func stageHeader(_ stage: RunsWorkbenchPresentationModel.StageCard) -> some View {
        let style = P036StageStatusStyle.resolve(stage.status)
        return HStack(alignment: .top, spacing: 10) {
            Text(String(format: "%02d", stage.ordinal))
                .font(ForgeTypography.body.monospacedDigit().weight(.semibold))
                .foregroundStyle(emphasis == .primary ? ForgeStatusColor.running : ForgeColor.Text.tertiary)
                .frame(width: 30, alignment: .leading)

            VStack(alignment: .leading, spacing: 5) {
                Text(title.uppercased())
                    .font(ForgeTypography.micro.weight(.semibold))
                    .foregroundStyle(ForgeColor.Text.tertiary)
                Text(stage.title)
                    .font(emphasis == .primary ? ForgeTypography.sectionHeader : ForgeTypography.body.weight(.semibold))
                    .foregroundStyle(ForgeColor.Text.primary)
                    .lineLimit(emphasis == .primary ? 2 : 3)
                    .fixedSize(horizontal: false, vertical: true)
                Text(stage.ownerAgentTitle)
                    .font(ForgeTypography.micro)
                    .foregroundStyle(ForgeColor.Text.secondary)
                    .lineLimit(1)
            }

            Spacer(minLength: 8)
            StatusCapsule(text: style.label, color: style.color, icon: style.icon, size: .small)
        }
    }

    @ViewBuilder
    private func occurrenceStack(for stage: RunsWorkbenchPresentationModel.StageCard, limit: Int) -> some View {
        if stage.occurrences.isEmpty {
            Text(stage.status == "terminal" ? "No agent rows in latest readback." : "No active agent rows in latest readback.")
                .font(ForgeTypography.supporting)
                .foregroundStyle(ForgeColor.Text.tertiary)
        } else {
            VStack(alignment: .leading, spacing: 7) {
                ForEach(stage.occurrences.prefix(limit)) { P036StageOccurrenceRow(occurrence: $0) }
                if stage.hiddenOccurrenceCount > 0 {
                    Text("+ \(stage.hiddenOccurrenceCount) more")
                        .font(ForgeTypography.micro)
                        .foregroundStyle(ForgeColor.Text.tertiary)
                }
            }
        }
    }

    private func liveFacts(for stage: RunsWorkbenchPresentationModel.StageCard) -> some View {
        VStack(alignment: .leading, spacing: 8) {
            Text("LIVE FACTS").font(ForgeTypography.micro.weight(.semibold)).foregroundStyle(ForgeColor.Text.tertiary)
            factRow("Owner", stage.ownerAgentTitle)
            factRow("Iteration", stage.iterationText.flatMap { $0.isEmpty ? nil : $0 } ?? "—")
            factRow("Attempt", stage.attemptText.flatMap { $0.isEmpty ? nil : $0 } ?? "—")
            factRow("Artifacts", "\(stage.artifactCount)")
            factRow("Events", "\(stage.communicationCount)")
        }
        .padding(12)
        .frame(width: 190, alignment: .topLeading)
        .background(ForgeColor.Surface.elevated.opacity(0.72), in: RoundedRectangle(cornerRadius: 10, style: .continuous))
        .overlay { RoundedRectangle(cornerRadius: 10, style: .continuous).strokeBorder(ForgeColor.Surface.border, lineWidth: 1) }
    }

    private func factRow(_ label: String, _ value: String) -> some View {
        HStack(alignment: .firstTextBaseline, spacing: 8) {
            Text(label).font(ForgeTypography.micro).foregroundStyle(ForgeColor.Text.tertiary)
            Spacer(minLength: 8)
            Text(value).font(ForgeTypography.micro.monospacedDigit().weight(.semibold))
                .foregroundStyle(ForgeColor.Text.primary).lineLimit(1).truncationMode(.middle)
        }
    }

    private func metadataChips(for stage: RunsWorkbenchPresentationModel.StageCard) -> [String] {
        [
            stage.iterationText, stage.attemptText,
            stage.approvalRequired ? "Approval" : nil,
            stage.artifactCount > 0 ? "\(stage.artifactCount) artifacts" : nil,
            stage.communicationCount > 0 ? "\(stage.communicationCount) events" : nil,
        ].compactMap { $0 }.filter { !$0.isEmpty }
    }
}

private struct P036OverviewNextStagesCard: View {
    let transitions: [RunsWorkbenchPresentationModel.StageTransition]

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            HStack(alignment: .firstTextBaseline, spacing: 8) {
                Text("NEXT ROUTES")
                    .font(ForgeTypography.micro.weight(.semibold))
                    .foregroundStyle(ForgeColor.Text.tertiary)
                Spacer(minLength: 8)
                if !transitions.isEmpty {
                    Text("\(transitions.count) route\(transitions.count == 1 ? "" : "s")")
                        .font(ForgeTypography.micro.monospacedDigit())
                        .foregroundStyle(ForgeColor.Text.tertiary)
                }
            }

            if transitions.isEmpty {
                Text("No next route in topology readback.")
                    .font(ForgeTypography.body)
                    .foregroundStyle(ForgeColor.Text.secondary)
                    .frame(maxWidth: .infinity, minHeight: 86, alignment: .topLeading)
            } else {
                VStack(alignment: .leading, spacing: 8) {
                    ForEach(transitions) { transition in
                        let route = routePresentation(for: transition)
                        HStack(alignment: .top, spacing: 10) {
                            Image(systemName: route.iconName)
                                .font(.system(size: 16, weight: .semibold))
                                .foregroundStyle(route.color)
                                .frame(width: 18, height: 22)

                            VStack(alignment: .leading, spacing: 5) {
                                HStack(alignment: .firstTextBaseline, spacing: 8) {
                                    Text(route.label)
                                        .font(ForgeTypography.micro.weight(.semibold))
                                        .foregroundStyle(route.color)
                                        .lineLimit(1)
                                        .padding(.horizontal, 7)
                                        .padding(.vertical, 2)
                                        .background(route.color.opacity(0.14), in: Capsule())
                                    Spacer(minLength: 6)
                                }

                                Text(transition.toLabel)
                                    .font(ForgeTypography.body.weight(.semibold))
                                    .foregroundStyle(ForgeColor.Text.primary)
                                    .lineLimit(2)
                                Text(route.summary)
                                    .font(ForgeTypography.micro)
                                    .foregroundStyle(ForgeColor.Text.secondary)
                                    .lineLimit(2)
                            }
                        }
                        .padding(10)
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .background(ForgeColor.Surface.muted, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                    }
                }
            }
        }
        .padding(12)
        .frame(maxWidth: .infinity, minHeight: 156, alignment: .topLeading)
        .background(ForgeColor.Surface.elevated, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
        .overlay {
            RoundedRectangle(cornerRadius: 10, style: .continuous)
                .strokeBorder(ForgeColor.Surface.border, lineWidth: 1)
        }
    }

    private struct RoutePresentation {
        let label: String
        let summary: String
        let iconName: String
        let color: Color
    }

    private func routePresentation(for transition: RunsWorkbenchPresentationModel.StageTransition) -> RoutePresentation {
        let target = transition.toLabel.lowercased()
        let detail = (transition.detail ?? "").lowercased()

        if target.contains("continued") || target.contains("refined") || detail.contains("needs_code_fixes") || detail.contains("invalid") {
            return RoutePresentation(
                label: "Fix path",
                summary: "Used when review finds code-owned fixes, invalid output, or remaining implementation work.",
                iconName: "arrow.uturn.left.circle.fill",
                color: ForgeStatusColor.warning
            )
        }

        if target.contains("manual release") || target.contains("workflow complete") || detail.contains("complete") || detail.contains("handoff_required") {
            return RoutePresentation(
                label: "Ready path",
                summary: "Used when implementation is complete or the remaining work is a downstream handoff.",
                iconName: "arrow.right.circle.fill",
                color: ForgeStatusColor.success
            )
        }

        if target.contains("approval") || detail.contains("approval") {
            return RoutePresentation(
                label: "Approval path",
                summary: "Routes to an explicit operator decision before execution continues.",
                iconName: "checkmark.seal.fill",
                color: ForgeStatusColor.approval
            )
        }

        return RoutePresentation(
            label: "Conditional path",
            summary: readableCondition(from: transition.detail),
            iconName: "arrow.right.circle.fill",
            color: ForgeStatusColor.running
        )
    }

    private func readableCondition(from detail: String?) -> String {
        guard let detail, !detail.isEmpty else {
            return "Available when the current stage transition condition passes."
        }
        let normalized = detail
            .replacingOccurrences(of: "implementation_self_assessment_v2.status", with: "self-assessment status")
            .replacingOccurrences(of: "==", with: "is")
            .replacingOccurrences(of: "||", with: "or")
            .replacingOccurrences(of: "&&", with: "and")
            .replacingOccurrences(of: "_", with: " ")
            .replacingOccurrences(of: "'", with: "")
        return "When \(normalized)"
    }
}

private struct P036OverviewArtifactsCard: View {
    let stage: RunsWorkbenchPresentationModel.StageCard?
    let rows: [RunsWorkbenchPresentationModel.ArtifactReportRow]

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            Text("Latest completed-stage artifacts")
                .font(ForgeTypography.body.weight(.semibold))
                .foregroundStyle(ForgeColor.Text.primary)
            Text(stage.map { "From \($0.title)" } ?? "No completed stage selected")
                .font(ForgeTypography.micro)
                .foregroundStyle(ForgeColor.Text.secondary)
                .lineLimit(1)

            if rows.isEmpty {
                Text("No latest-iteration artifacts returned for the previous completed stage.")
                    .font(ForgeTypography.micro)
                    .foregroundStyle(ForgeColor.Text.tertiary)
                    .frame(maxWidth: .infinity, minHeight: 54, alignment: .topLeading)
            } else {
                VStack(spacing: 6) {
                    ForEach(rows) { row in
                        HStack(spacing: 8) {
                            Image(systemName: "doc.text")
                                .foregroundStyle(ForgeColor.Text.secondary)
                            Text(row.title)
                                .font(ForgeTypography.micro.weight(.semibold))
                                .foregroundStyle(ForgeColor.Text.primary)
                                .lineLimit(1)
                            Spacer(minLength: 8)
                            Text(row.payloadAvailability.rawValue.replacingOccurrences(of: "_", with: " "))
                                .font(ForgeTypography.micro)
                                .foregroundStyle(ForgeColor.Text.secondary)
                                .lineLimit(1)
                        }
                        .padding(.vertical, 6)
                        .padding(.horizontal, 8)
                        .background(ForgeColor.Surface.muted, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                    }
                }
            }
        }
        .padding(12)
        .frame(maxWidth: .infinity, alignment: .topLeading)
        .background(ForgeColor.Surface.elevated, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
        .overlay {
            RoundedRectangle(cornerRadius: 10, style: .continuous)
                .strokeBorder(ForgeColor.Surface.border, lineWidth: 1)
        }
    }
}

private struct P036OverviewRecoveryDigest: View {
    let rows: [RunsWorkbenchPresentationModel.RecoveryEvidenceRow]

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            Text("Recovery evidence")
                .font(ForgeTypography.body.weight(.semibold))
                .foregroundStyle(ForgeColor.Text.primary)
            Text(rows.isEmpty ? "No recovery facts" : "\(rows.count) diagnostic row\(rows.count == 1 ? "" : "s")")
                .font(ForgeTypography.micro)
                .foregroundStyle(ForgeColor.Text.secondary)

            if rows.isEmpty {
                Text("Nothing to review.")
                    .font(ForgeTypography.micro)
                    .foregroundStyle(ForgeColor.Text.tertiary)
                    .frame(maxWidth: .infinity, minHeight: 54, alignment: .topLeading)
            } else {
                VStack(alignment: .leading, spacing: 6) {
                    ForEach(rows.prefix(3)) { row in
                        Label(row.title, systemImage: "bandage.fill")
                            .font(ForgeTypography.micro)
                            .foregroundStyle(ForgeColor.Text.secondary)
                            .lineLimit(2)
                    }
                    if rows.count > 3 {
                        Text("+ \(rows.count - 3) more")
                            .font(ForgeTypography.micro)
                            .foregroundStyle(ForgeColor.Text.tertiary)
                    }
                }
            }
        }
        .padding(12)
        .frame(width: 260, alignment: .topLeading)
        .background(ForgeColor.Surface.elevated, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
        .overlay {
            RoundedRectangle(cornerRadius: 10, style: .continuous)
                .strokeBorder(ForgeColor.Surface.border, lineWidth: 1)
        }
    }
}

private struct P036ActiveAgentsReadbackCard: View {
    let title: String
    let subtitle: String
    let agents: [RunsWorkbenchPresentationModel.ActiveTimelineAgent]
    let stageID: String?
    let emptyText: String

    private var visibleAgents: [RunsWorkbenchPresentationModel.ActiveTimelineAgent] {
        RunsWorkbenchPresentationModel.activeAgents(agents, forCurrentStageID: stageID)
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            HStack(alignment: .firstTextBaseline, spacing: 8) {
                Text(title.uppercased())
                    .font(ForgeTypography.micro.weight(.semibold))
                    .foregroundStyle(ForgeColor.Text.tertiary)
                Text(subtitle)
                    .font(ForgeTypography.micro)
                    .foregroundStyle(ForgeColor.Text.secondary)
                    .lineLimit(1)
                Spacer()
                if !visibleAgents.isEmpty {
                    Text("\(visibleAgents.count) active")
                        .font(ForgeTypography.micro.monospacedDigit().weight(.semibold))
                        .foregroundStyle(ForgeStatusColor.running)
                }
            }

            if visibleAgents.isEmpty {
                Text(emptyText)
                    .font(ForgeTypography.supporting)
                    .foregroundStyle(ForgeColor.Text.tertiary)
                    .frame(maxWidth: .infinity, minHeight: 36, alignment: .leading)
            } else {
                VStack(alignment: .leading, spacing: 7) {
                    ForEach(visibleAgents) { agent in
                        P036ActiveAgentReadbackRow(agent: agent)
                    }
                }
            }
        }
        .padding(12)
        .frame(maxWidth: .infinity, alignment: .topLeading)
        .background(ForgeColor.Surface.elevated.opacity(0.72), in: RoundedRectangle(cornerRadius: 8, style: .continuous))
        .overlay {
            RoundedRectangle(cornerRadius: 8, style: .continuous)
                .strokeBorder(ForgeColor.Surface.border, lineWidth: 1)
        }
    }
}

struct P036ActiveAgentReadbackRow: View {
    let agent: RunsWorkbenchPresentationModel.ActiveTimelineAgent

    var body: some View {
        P036ActiveAgentReadbackRowContent(agent: agent)
            .accessibilityElement(children: .ignore)
            .accessibilityLabel(activeAccessibilityLabel)
            .accessibilityIdentifier("p036-active-agent-\(agent.id)")
            .help(agent.plannedAssignment.fullAccessibilityValue)
    }

    private var statusLabel: String {
        let status = agent.status.trimmingCharacters(in: .whitespacesAndNewlines)
        return status.isEmpty ? "running" : status
    }

    private var activeAccessibilityLabel: String {
        P036PlannedAssignmentAccessibility.overviewLabel(
            agentTitle: agent.title,
            status: statusLabel,
            presentation: agent.plannedAssignment,
            stage: agent.stageLabel,
            task: agent.taskLabel,
            session: agent.sessionID,
            eventCount: agent.eventCount
        )
    }
}

struct P036ActiveAgentReadbackRowContent: View {
    let agent: RunsWorkbenchPresentationModel.ActiveTimelineAgent

    var body: some View {
        HStack(alignment: .firstTextBaseline, spacing: 8) {
            Image(systemName: "bolt.circle.fill")
                .font(.system(size: 12, weight: .semibold))
                .foregroundStyle(ForgeStatusColor.running)
                .frame(width: 14)

            VStack(alignment: .leading, spacing: 2) {
                HStack(alignment: .firstTextBaseline, spacing: 6) {
                    Text(agent.title)
                        .font(ForgeTypography.micro.weight(.semibold))
                        .foregroundStyle(ForgeColor.Text.primary)
                        .lineLimit(1)
                    Text(statusLabel)
                        .font(ForgeTypography.micro)
                        .foregroundStyle(ForgeStatusColor.running)
                        .lineLimit(1)
                }

                P036PlannedAssignmentLine(
                    presentation: agent.plannedAssignment,
                    trailingComponents: activeTrailingComponents
                )
            }

            Spacer(minLength: 8)

            if agent.eventCount > 0 {
                Text("\(agent.eventCount) events")
                    .font(ForgeTypography.micro.monospacedDigit())
                    .foregroundStyle(ForgeColor.Text.secondary)
                    .lineLimit(1)
            }
        }
        .accessibilityElement(children: .contain)
        .accessibilityIdentifier("p036-active-agent-content-\(agent.id)")
    }

    private var statusLabel: String {
        let status = agent.status.trimmingCharacters(in: .whitespacesAndNewlines)
        return status.isEmpty ? "running" : status
    }

    private var activeTrailingComponents: [String] {
        [
            agent.stageLabel,
            agent.taskLabel,
            agent.sessionID.map { "session \($0)" },
        ].compactMap { value -> String? in
            let trimmed = value?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
            return trimmed.isEmpty ? nil : trimmed
        }
    }
}

struct P036PlannedAssignmentLine: View {
    let presentation: CodexPlannedAssignmentPresentation
    let trailingComponents: [String]

    var body: some View {
        HStack(alignment: .firstTextBaseline, spacing: 4) {
            if let token = presentation.variantToken {
                Text(token)
                    .font(ForgeTypography.micro.weight(.semibold))
                    .foregroundStyle(ForgeColor.Text.secondary)
                    .fixedSize(horizontal: true, vertical: false)
                    .layoutPriority(2)
            }
            Text(suffixText)
                .font(ForgeTypography.micro)
                .foregroundStyle(ForgeColor.Text.tertiary)
                .lineLimit(1)
                .truncationMode(.tail)
                .layoutPriority(1)
        }
        .help(presentation.fullAccessibilityValue)
    }

    private var suffixText: String {
        ([presentation.visualSuffix] + trailingComponents)
            .filter { !$0.isEmpty }
            .joined(separator: " · ")
    }
}

private struct P036StageMapCard: View {
    let map: RunsWorkbenchPresentationModel.StageMap

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            ForgeSectionHeader(
                title: "Stages",
                subtitle: "Frozen workflow snapshot · \(map.stages.count) stage\(map.stages.count == 1 ? "" : "s")",
                symbol: "point.topleft.down.curvedto.point.bottomright.up"
            )

            if map.stages.isEmpty {
                Text("No topology readback yet")
                    .font(ForgeTypography.body)
                    .foregroundStyle(ForgeColor.Text.secondary)
                    .frame(maxWidth: .infinity, minHeight: 92, alignment: .center)
                    .background(ForgeColor.Surface.muted, in: RoundedRectangle(cornerRadius: 8))
            } else {
                ScrollView(.horizontal, showsIndicators: false) {
                    HStack(alignment: .top, spacing: 10) {
                        ForEach(Array(map.layoutColumns.enumerated()), id: \.element.id) { index, column in
                            P036StageTopologyColumnView(column: column)
                            if index < map.connectorColumns.count {
                                P036StageTopologyConnectorColumnView(
                                    column: map.connectorColumns[index]
                                )
                            }
                        }
                    }
                    .padding(.vertical, 2)
                    .padding(.trailing, 4)
                }
            }
        }
        .forgePanel()
    }
}

enum P036StageTopologyMetrics {
    static let cardWidth: CGFloat = 292
    static let cardHeight: CGFloat = 210
    static let cardGap: CGFloat = 12
    static let columnHeaderHeight: CGFloat = 22
    static let connectorWidth: CGFloat = 34

    static func slotHeight(units: Int) -> CGFloat {
        let safeUnits = max(1, units)
        return CGFloat(safeUnits) * cardHeight + CGFloat(safeUnits - 1) * cardGap
    }
}

private struct P036StageTopologyColumnView: View {
    let column: RunsWorkbenchPresentationModel.StageTopologyColumn

    var body: some View {
        VStack(alignment: .leading, spacing: P036StageTopologyMetrics.cardGap) {
            Text(column.title.uppercased())
                .font(ForgeTypography.micro.weight(.semibold))
                .foregroundStyle(ForgeColor.Text.tertiary)
                .lineLimit(1)
                .frame(
                    width: P036StageTopologyMetrics.cardWidth,
                    height: P036StageTopologyMetrics.columnHeaderHeight,
                    alignment: .leading
                )

            ForEach(column.slots) { slot in
                switch slot.kind {
                case .stage:
                    if let stage = slot.stage {
                        P036StageTopologyCard(stage: stage, heightUnits: slot.heightUnits)
                    }
                case .bridge:
                    P036StageTopologyBridgeLane(
                        label: slot.bridgeLabel ?? "Transition",
                        heightUnits: slot.heightUnits
                    )
                }
            }
        }
    }
}

private struct P036StageTopologyConnectorColumnView: View {
    let column: RunsWorkbenchPresentationModel.StageTopologyConnectorColumn

    var body: some View {
        VStack(spacing: P036StageTopologyMetrics.cardGap) {
            Color.clear
                .frame(
                    width: P036StageTopologyMetrics.connectorWidth,
                    height: P036StageTopologyMetrics.columnHeaderHeight
                )

            ForEach(column.connectors) { connector in
                P036StageTopologyConnectorView(style: connector.style)
                    .frame(
                        width: P036StageTopologyMetrics.connectorWidth,
                        height: P036StageTopologyMetrics.cardHeight
                    )
            }
        }
        .accessibilityHidden(true)
    }
}

struct P036StageTopologyConnectorView: View {
    let style: RunsWorkbenchPresentationModel.StageTopologyConnector.Style

    var body: some View {
        Group {
            switch style {
            case .primary:
                connector(symbol: "arrow.right", tint: ForgeStatusColor.running)
            case .retry:
                connector(symbol: "arrow.uturn.left", tint: ForgeStatusColor.error)
            case .manual:
                connector(symbol: "arrow.right", tint: ForgeStatusColor.warning)
            case .hidden:
                Color.clear
            }
        }
    }

    private func connector(symbol: String, tint: Color) -> some View {
        Image(systemName: symbol)
            .font(.system(size: 18, weight: .semibold))
            .foregroundStyle(tint)
            .frame(width: 30, height: 30)
            .background(tint.opacity(0.12), in: Circle())
            .overlay {
                Circle().strokeBorder(tint.opacity(0.45), lineWidth: 1)
            }
    }
}

private struct P036StageTopologyBridgeLane: View {
    let label: String
    let heightUnits: Int

    var body: some View {
        VStack(spacing: 8) {
            Spacer()
            Image(systemName: "arrow.right")
                .font(.system(size: 22, weight: .semibold))
                .foregroundStyle(ForgeStatusColor.running)
                .frame(width: 42, height: 42)
                .background(ForgeStatusColor.running.opacity(0.12), in: Circle())
                .overlay {
                    Circle().strokeBorder(ForgeStatusColor.running.opacity(0.4), lineWidth: 1)
                }
            Text(label.uppercased())
                .font(ForgeTypography.micro.weight(.semibold))
                .foregroundStyle(ForgeColor.Text.tertiary)
                .lineLimit(1)
            Spacer()
        }
        .frame(
            width: P036StageTopologyMetrics.cardWidth,
            height: P036StageTopologyMetrics.slotHeight(units: heightUnits)
        )
        .background(ForgeColor.Surface.elevated.opacity(0.45), in: RoundedRectangle(cornerRadius: 8))
        .overlay {
            RoundedRectangle(cornerRadius: 8)
                .strokeBorder(style: StrokeStyle(lineWidth: 1, dash: [4, 3]))
                .foregroundStyle(ForgeColor.Surface.border.opacity(0.7))
        }
        .accessibilityLabel("\(label) transition lane")
    }
}

struct P036StageTopologyCard: View {
    let stage: RunsWorkbenchPresentationModel.StageCard
    let heightUnits: Int

    init(stage: RunsWorkbenchPresentationModel.StageCard, heightUnits: Int = 1) {
        self.stage = stage
        self.heightUnits = heightUnits
    }

    var body: some View {
        let style = P036StageStatusStyle.resolve(stage.status)
        VStack(alignment: .leading, spacing: 10) {
            HStack(alignment: .top, spacing: 8) {
                Text(String(format: "%02d", stage.ordinal))
                    .font(ForgeTypography.micro.monospacedDigit())
                    .foregroundStyle(ForgeColor.Text.tertiary)
                    .frame(width: 24, alignment: .leading)

                VStack(alignment: .leading, spacing: 3) {
                    Text(stage.title)
                        .font(ForgeTypography.cardTitle)
                        .foregroundStyle(ForgeColor.Text.primary)
                        .lineLimit(2)
                        .fixedSize(horizontal: false, vertical: true)
                    Text(stage.ownerAgentTitle)
                        .font(ForgeTypography.micro)
                        .foregroundStyle(ForgeColor.Text.secondary)
                        .lineLimit(1)
                }

                Spacer(minLength: 8)
                StatusCapsule(text: style.label, color: style.color, icon: style.icon, size: .small)
            }
            .accessibilityElement(children: .combine)
            .accessibilityLabel("\(stage.ordinal). \(stage.title), \(stage.ownerAgentTitle), \(style.label), \(stageMetadata)")

            P036MetadataChipRow(chips: stageMetadataChips)
                .accessibilityHidden(true)

            VStack(alignment: .leading, spacing: 6) {
                ForEach(stage.occurrences) { P036StageOccurrenceRow(occurrence: $0) }
                if stage.hiddenOccurrenceCount > 0 {
                    Text("+ \(stage.hiddenOccurrenceCount) more")
                        .font(ForgeTypography.micro)
                        .foregroundStyle(ForgeColor.Text.tertiary)
                }
            }
            .frame(minHeight: 46, alignment: .topLeading)

            if !stage.transitions.isEmpty {
                VStack(alignment: .leading, spacing: 3) {
                    ForEach(stage.transitions.prefix(2)) { transition in
                        HStack(spacing: 5) {
                            Image(systemName: "arrow.right")
                                .font(.system(size: 10, weight: .semibold))
                                .foregroundStyle(ForgeColor.Text.tertiary)
                            Text(transition.toLabel)
                                .font(ForgeTypography.micro)
                                .foregroundStyle(ForgeColor.Text.secondary)
                                .lineLimit(1)
                        }
                    }
                }
            }
        }
        .frame(width: P036StageTopologyMetrics.cardWidth, height: P036StageTopologyMetrics.slotHeight(units: heightUnits), alignment: .topLeading)
        .padding(12)
        .background(RoundedRectangle(cornerRadius: 8).fill(stage.isCurrent ? ForgeStatusColor.running.opacity(0.08) : ForgeColor.Surface.elevated))
        .overlay {
            RoundedRectangle(cornerRadius: 8)
                .strokeBorder(stage.isCurrent ? ForgeStatusColor.running : ForgeColor.Surface.border, lineWidth: stage.isCurrent ? 2 : 1)
        }
        .modifier(P036RunningPulse(isActive: stage.status == "active" && stage.isCurrent))
        .accessibilityElement(children: .contain)
    }

    private var stageMetadata: String {
        let parts = stageMetadataChips + stage.evidenceLabels
        return parts.isEmpty ? "No stage evidence yet" : parts.joined(separator: " · ")
    }

    private var stageMetadataChips: [String] {
        [
            stage.iterationText, stage.attemptText,
            stage.approvalRequired ? "Approval" : nil,
            stage.artifactCount > 0 ? "\(stage.artifactCount) artifacts" : nil,
        ].compactMap { $0 }.filter { !$0.isEmpty }
    }
}

struct P036StageOccurrenceRow: View {
    let occurrence: RunsWorkbenchPresentationModel.StageOccurrence

    var body: some View {
        P036StageOccurrenceRowContent(occurrence: occurrence)
            .accessibilityElement(children: .ignore)
            .accessibilityLabel(stageAccessibilityLabel)
            .accessibilityIdentifier("p036-stage-occurrence-\(occurrence.id)")
            .help(occurrence.plannedAssignment.fullAccessibilityValue)
    }

    private var stageAccessibilityLabel: String {
        P036PlannedAssignmentAccessibility.stageOccurrenceLabel(
            agentTitle: occurrence.agentTitle,
            task: occurrence.taskName,
            status: occurrence.statusText,
            presentation: occurrence.plannedAssignment,
            executionCount: occurrence.executionCountLabel
        )
    }
}

struct P036StageOccurrenceRowContent: View {
    let occurrence: RunsWorkbenchPresentationModel.StageOccurrence

    var body: some View {
        HStack(alignment: .firstTextBaseline, spacing: 6) {
            Image(systemName: "person.crop.circle")
                .font(.system(size: 11, weight: .medium))
                .foregroundStyle(ForgeColor.Text.tertiary)
            VStack(alignment: .leading, spacing: 1) {
                Text(occurrence.agentTitle)
                    .font(ForgeTypography.micro.weight(.semibold))
                    .foregroundStyle(ForgeColor.Text.primary)
                    .lineLimit(1)
                P036StageOccurrenceDetailLine(occurrence: occurrence)
            }
        }
        .accessibilityElement(children: .contain)
        .accessibilityIdentifier("p036-stage-occurrence-content-\(occurrence.id)")
    }
}

struct P036StageOccurrenceDetailLine: View {
    let occurrence: RunsWorkbenchPresentationModel.StageOccurrence

    var body: some View {
        if occurrence.plannedAssignment.isCodexPlannedLine {
            P036PlannedAssignmentLine(
                presentation: occurrence.plannedAssignment,
                trailingComponents: stageTrailingComponents
            )
        } else {
            Text(legacyDetailText)
                .font(ForgeTypography.micro)
                .foregroundStyle(ForgeColor.Text.tertiary)
                .lineLimit(1)
                .accessibilityIdentifier("p036-stage-legacy-detail")
        }
    }

    private var stageTrailingComponents: [String] {
        [
            occurrence.taskName,
            occurrence.statusText,
            occurrence.executionCountLabel,
        ].compactMap { $0 }
    }

    private var legacyDetailText: String {
        (stageTrailingComponents + [occurrence.plannedAssignment.visualSuffix])
            .filter { !$0.isEmpty }
            .joined(separator: " · ")
    }
}

private struct P036RunningPulse: ViewModifier {
    let isActive: Bool

    func body(content: Content) -> some View {
        if isActive {
            content
                .shadow(color: ForgeStatusColor.running.opacity(0.35), radius: 5)
        } else {
            content
        }
    }
}

private struct P036TimelineWorkbenchCard: View {
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    let entries: [RunsWorkbenchPresentationModel.TimelineEntry]
    let activeAgents: [RunsWorkbenchPresentationModel.ActiveTimelineAgent]
    var stageCards: [RunsWorkbenchPresentationModel.StageCard] = []
    var escalationChains: [EscalationChainStateDTO] = []
    var artifactViewerRows: [P031ArtifactViewerPresentation] = []
    var stageExecutions: [P031StageAgentExecutionReadModel] = []
    var inspectedEntryID: String? = nil
    var focusedEntryID: String? = nil
    var inspectionHold: TimelineInspectionHold? = nil
    var observationState: TimelineObservationState = .connected
    var receiptWatermarks: [P103TimelineComposer.LanePartitionKey: Date] = [:]
    let resolveTimelineRawDetail: (String) async -> P031TimelineRawDetailReadModel
    var onInspectEntryChanged: ((String?) -> Void)? = nil
    var onFocusEntryChanged: ((String?) -> Void)? = nil
    var onSelectArtifact: ((String) -> Void)? = nil

    @State private var localExpandedEntryID: String?
    @State private var localFocusedEntryID: String?
    @State private var selectedAgentID: String?
    @State private var collapsedStageIDs: Set<String> = []
    @State private var followState: TimelineScrollFollowState = .following(laneKey: nil)
    @State private var formatterCache = P093TimelineFormatterCache()

    private var effectiveExpandedEntryID: String? {
        inspectedEntryID ?? localExpandedEntryID
    }

    private var effectiveFocusedEntryID: String? {
        focusedEntryID ?? localFocusedEntryID
    }

    private var heldEntryIDs: Set<String> {
        var ids = inspectionHold?.heldEntryIDs ?? []
        if let effectiveExpandedEntryID { ids.insert(effectiveExpandedEntryID) }
        if let effectiveFocusedEntryID { ids.insert(effectiveFocusedEntryID) }
        return ids
    }

    private var allVisibleEntries: [RunsWorkbenchPresentationModel.TimelineEntry] {
        entries.filter { !$0.isCollapsed }.sorted { lhs, rhs in
            if lhs.timestamp == rhs.timestamp { return lhs.id > rhs.id }
            return lhs.timestamp > rhs.timestamp
        }
    }

    private var stageGroups: [TimelineStageLaneGroup] {
        P103TimelineComposer.composeStageGroups(
            stages: stageCards,
            activeAgents: activeAgents,
            entries: allVisibleEntries,
            escalationChains: escalationChains,
            observationState: observationState,
            receiptWatermarks: receiptWatermarks,
            stageExecutions: stageExecutions
        )
    }

    private var agentOptions: [TimelineAgentOption] {
        activeAgents.map { agent in
            TimelineAgentOption(
                id: agent.id,
                title: agent.title,
                providerID: agent.providerID,
                stageID: agent.stageID,
                stageLabel: agent.stageLabel,
                taskLabel: agent.taskLabel,
                status: agent.status,
                sessionID: agent.sessionID,
                latestAt: agent.latestAt,
                eventCount: agent.eventCount,
                selectionOrder: agent.selectionOrder,
                selectionUnavailableReason: agent.selectionUnavailableReason
            )
        }
    }

    private var resolvedSelectedAgentID: String? {
        if let selectedAgentID,
           agentOptions.contains(where: { $0.id == selectedAgentID }) {
            return selectedAgentID
        }
        return agentOptions.first?.id
    }

    private var visibleEntries: [RunsWorkbenchPresentationModel.TimelineEntry] {
        guard let agentID = resolvedSelectedAgentID else { return [] }
        return allVisibleEntries.filter { $0.agentID == agentID }
    }

    private var activeAgentReadbackUnavailable: Bool {
        activeAgents.isEmpty && !allVisibleEntries.isEmpty && stageCards.isEmpty
    }

    var body: some View {
        ScrollViewReader { proxy in
            VStack(alignment: .leading, spacing: ForgeSpacing.medium) {
                VStack(alignment: .leading, spacing: ForgeSpacing.compact) {
                    HStack(alignment: .center, spacing: ForgeSpacing.small) {
                        Text("Timeline")
                            .font(.title3.weight(.semibold))
                        if let warningLabel = observationState.connectionWarningLabel {
                            let newestReceipt = allVisibleEntries.compactMap(\.receivedAt).max()
                            StatusCapsule(
                                text: warningLabel,
                                color: ForgeStatusColor.warning
                            )
                            .accessibilityLabel(observationState.accessibilityObservationHint(lastObservedReceiptAt: newestReceipt))
                            .accessibilityIdentifier("timeline-observation-warning-capsule")
                        }
                        Spacer()
                        if isHeldFromFollowing {
                            followLiveButton(proxy: proxy, prominent: false)
                                .accessibilityIdentifier("timeline-follow-live-button")
                        }
                    }
                    Text(timelineSubtitle)
                        .font(.caption)
                        .foregroundStyle(ForgeColor.Text.secondary)
                }

                if activeAgentReadbackUnavailable {
                    ContentUnavailableView(
                        "Active-agent selector unavailable",
                        systemImage: "person.crop.circle.badge.exclamationmark",
                        description: Text("Control-plane active-agent readback is unavailable; Timeline will resume when daemon selector data is present.")
                    )
                    .frame(maxWidth: .infinity, minHeight: 120)
                }

                if !stageGroups.isEmpty {
                    VStack(alignment: .leading, spacing: ForgeSpacing.medium) {
                        ForEach(stageGroups) { group in
                            let hasHeld = group.agentLanes.contains { $0.entries.contains { heldEntryIDs.contains($0.id) } }
                            let settledStatuses: Set<String> = ["completed", "failed", "cancelled", "skipped", "settled"]
                            let defaultCollapsed = settledStatuses.contains(group.status.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()) || !group.isCurrent
                            let isStageCollapsed = collapsedStageIDs.contains(group.id) || (!hasHeld && defaultCollapsed && !collapsedStageIDs.contains("expanded_\(group.id)"))
                            P103StageGroupView(
                                group: group, isStageCollapsed: isStageCollapsed,
                                expandedEntryID: effectiveExpandedEntryID, focusedEntryID: effectiveFocusedEntryID,
                                heldEntryIDs: heldEntryIDs, observationState: observationState,
                                artifacts: artifactViewerRows, resolveTimelineRawDetail: resolveTimelineRawDetail,
                                formatterCache: formatterCache,
                                onToggleStageCollapse: {
                                    if isStageCollapsed {
                                        collapsedStageIDs.remove(group.id); collapsedStageIDs.insert("expanded_\(group.id)")
                                    } else {
                                        collapsedStageIDs.insert(group.id); collapsedStageIDs.remove("expanded_\(group.id)")
                                    }
                                },
                                onToggleEntry: { entryID, laneKey in
                                    let nextID = effectiveExpandedEntryID == entryID ? nil : entryID
                                    localExpandedEntryID = nextID
                                    if let nextID { followState = .inspecting(entryID: nextID) }
                                    else if effectiveFocusedEntryID != nil || !heldEntryIDs.isEmpty { followState = .manualPaused(unseenEventCount: 0) }
                                    else { followState = .following(laneKey: laneKey) }
                                    onInspectEntryChanged?(nextID)
                                },
                                onFocusEntry: { entryID in
                                    localFocusedEntryID = entryID
                                    if entryID != nil { followState = .manualPaused(unseenEventCount: 0) }
                                    onFocusEntryChanged?(entryID)
                                },
                                onSelectArtifact: onSelectArtifact
                            )
                        }
                    }
                } else if visibleEntries.isEmpty && !activeAgentReadbackUnavailable {
                    ContentUnavailableView(
                        "No Timeline Data",
                        systemImage: "waveform.path.ecg",
                        description: Text("No active control-plane timeline events for the selected agent yet.")
                    )
                    .frame(maxWidth: .infinity, minHeight: 160)
                } else if !visibleEntries.isEmpty {
                    GroupBox("Timeline") {
                        VStack(alignment: .leading, spacing: ForgeSpacing.compact) {
                            if agentOptions.count > 1 {
                                TimelineAgentSelector(options: agentOptions, selectedAgentID: resolvedSelectedAgentID) { agentID in
                                    selectedAgentID = agentID; localExpandedEntryID = nil; onInspectEntryChanged?(nil)
                                }
                            }
                            ForEach(Array(visibleEntries.enumerated()), id: \.element.id) { index, entry in
                                TimelineEntryRow(
                                    entry: entry, displayOrder: index, isExpanded: effectiveExpandedEntryID == entry.id,
                                    resolveTimelineRawDetail: resolveTimelineRawDetail, formatterCache: formatterCache,
                                    onToggleExpanded: {
                                        let nextID = effectiveExpandedEntryID == entry.id ? nil : entry.id
                                        localExpandedEntryID = nextID
                                        if let nextID { followState = .inspecting(entryID: nextID) }
                                        onInspectEntryChanged?(nextID)
                                    },
                                    onSelectArtifact: onSelectArtifact
                                )
                            }
                        }
                        .frame(maxWidth: .infinity, alignment: .leading)
                    }
                    .animation(reduceMotion ? nil : .spring(response: 0.45, dampingFraction: 0.82), value: visibleEntries.map(\.id))
                }

                Color.clear.frame(height: 1).id("live-timeline-bottom")
            }
            .overlay(alignment: .bottomTrailing) {
                if isHeldFromFollowing {
                    followLiveButton(proxy: proxy, prominent: true)
                        .shadow(radius: 4)
                        .padding(ForgeSpacing.medium)
                        .accessibilityIdentifier("timeline-floating-follow-live-button")
                }
            }
            .onChange(of: inspectedEntryID) { _, newValue in
                if let newValue { localExpandedEntryID = newValue }
                else if followState.isFollowing { scrollToNewestIfNotInspecting(proxy) }
            }
            .onChange(of: entries.count) { scrollToNewestIfNotInspecting(proxy) }
            .onChange(of: entries.first?.id) { scrollToNewestIfNotInspecting(proxy) }
            .onChange(of: entries.first?.chunkCount) { scrollToNewestIfNotInspecting(proxy) }
        }
        .forgePanel()
        .overlay(alignment: .topLeading) {
            Color.clear.frame(width: 1, height: 1)
                .accessibilityIdentifier("p036-timeline-workbench-card")
        }
    }

    private var isHeldFromFollowing: Bool {
        !followState.isFollowing || effectiveExpandedEntryID != nil || effectiveFocusedEntryID != nil || !heldEntryIDs.isEmpty
    }

    @ViewBuilder
    private func followLiveButton(proxy: ScrollViewProxy, prominent: Bool) -> some View {
        let button = Button {
            localExpandedEntryID = nil
            localFocusedEntryID = nil
            onInspectEntryChanged?(nil)
            onFocusEntryChanged?(nil)
            followState = .following(laneKey: nil)
            forceScrollToNewest(proxy)
        } label: {
            Label("Follow live", systemImage: "arrow.down.to.line").font(.caption.weight(.medium))
        }
        .controlSize(.small)
        if prominent { button.buttonStyle(.borderedProminent) } else { button.buttonStyle(.bordered) }
    }

    private var timelineSubtitle: String {
        if !stageGroups.isEmpty {
            let totalEvents = stageGroups.reduce(0) { $0 + $1.totalEventCount }
            return "\(stageGroups.count) stage\(stageGroups.count == 1 ? "" : "s"), \(totalEvents) focused event\(totalEvents == 1 ? "" : "s") from active execution lanes."
        }
        if visibleEntries.isEmpty { return "Focused run-detail timeline from control-plane active-agent readback." }
        return "\(visibleEntries.count) focused event\(visibleEntries.count == 1 ? "" : "s") from the selected active agent."
    }

    private func forceScrollToNewest(_ proxy: ScrollViewProxy) {
        withAnimation(reduceMotion ? nil : .spring(response: 0.45, dampingFraction: 0.82)) {
            proxy.scrollTo(visibleEntries.first?.id ?? stageGroups.first?.agentLanes.first?.entries.first?.id ?? "live-timeline-bottom", anchor: .top)
        }
    }

    private func scrollToNewestIfNotInspecting(_ proxy: ScrollViewProxy) {
        guard effectiveExpandedEntryID == nil, effectiveFocusedEntryID == nil, heldEntryIDs.isEmpty,
              !followState.isInspecting, !followState.isManualPaused else { return }
        forceScrollToNewest(proxy)
    }
}

private struct P103StageGroupView: View {
    let group: TimelineStageLaneGroup
    let isStageCollapsed: Bool
    let expandedEntryID: String?
    var focusedEntryID: String? = nil
    let heldEntryIDs: Set<String>
    let observationState: TimelineObservationState
    var artifacts: [P031ArtifactViewerPresentation] = []
    let resolveTimelineRawDetail: (String) async -> P031TimelineRawDetailReadModel
    let formatterCache: P093TimelineFormatterCache
    let onToggleStageCollapse: () -> Void
    let onToggleEntry: (String, ExecutionLaneKey) -> Void
    var onFocusEntry: ((String?) -> Void)? = nil
    var onSelectArtifact: ((String) -> Void)? = nil

    var body: some View {
        VStack(alignment: .leading, spacing: ForgeSpacing.small) {
            Button(action: onToggleStageCollapse) {
                HStack(spacing: ForgeSpacing.small) {
                    Image(systemName: isStageCollapsed ? "chevron.right" : "chevron.down")
                        .imageScale(.small)
                        .foregroundStyle(ForgeColor.Text.secondary)
                    Text(group.title)
                        .font(.subheadline.weight(.semibold))
                        .foregroundStyle(ForgeColor.Text.primary)
                    Text("#\(group.ordinal)")
                        .font(.caption2.monospaced())
                        .foregroundStyle(ForgeColor.Text.tertiary)
                    StatusCapsule(
                        text: group.status,
                        color: group.isCurrent ? ForgeStatusColor.running : ForgeStatusColor.neutral
                    )
                    if group.hasActiveStreaming {
                        StatusCapsule(text: "Live", color: ForgeStatusColor.running)
                    }
                    Spacer()
                    Text("\(group.totalEventCount) event\(group.totalEventCount == 1 ? "" : "s")")
                        .font(.caption2)
                        .foregroundStyle(ForgeColor.Text.tertiary)
                }
                .padding(.horizontal, ForgeSpacing.compact)
                .padding(.vertical, ForgeSpacing.compact)
                .background(ForgeColor.Surface.muted, in: RoundedRectangle(cornerRadius: ForgeRadius.card, style: .continuous))
            }
            .buttonStyle(.plain)
            .accessibilityLabel("Stage \(group.title), status \(group.status), \(group.totalEventCount) events, \(isStageCollapsed ? "collapsed" : "expanded")")

            if !isStageCollapsed {
                VStack(alignment: .leading, spacing: ForgeSpacing.compact) {
                    ForEach(group.agentLanes) { lane in
                        P103AgentLaneView(
                            lane: lane,
                            expandedEntryID: expandedEntryID,
                            focusedEntryID: focusedEntryID,
                            heldEntryIDs: heldEntryIDs,
                            observationState: observationState,
                            artifacts: artifacts,
                            resolveTimelineRawDetail: resolveTimelineRawDetail,
                            formatterCache: formatterCache,
                            onToggleEntry: { entryID in
                                onToggleEntry(entryID, lane.key)
                            },
                            onFocusEntry: onFocusEntry,
                            onSelectArtifact: onSelectArtifact
                        )
                    }
                }
                .padding(.leading, ForgeSpacing.small)
            }
        }
    }
}

private struct P103AgentLaneView: View {
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    let lane: TimelineAgentLane
    let expandedEntryID: String?
    var focusedEntryID: String? = nil
    let heldEntryIDs: Set<String>
    let observationState: TimelineObservationState
    var artifacts: [P031ArtifactViewerPresentation] = []
    let resolveTimelineRawDetail: (String) async -> P031TimelineRawDetailReadModel
    let formatterCache: P093TimelineFormatterCache
    let onToggleEntry: (String) -> Void
    var onFocusEntry: ((String?) -> Void)? = nil
    var onSelectArtifact: ((String) -> Void)? = nil

    @State private var isOlderExpanded: Bool = false
    @State private var isPulsing: Bool = false
    private let recentLimit = 5

    private func compoundAccessibilityLabel(now: Date = Date()) -> String {
        var parts: [String] = [
            "Agent \(lane.title)",
            "Stage \(lane.effectiveStageLabel)",
            "Attempt \(lane.attemptIndex)",
            "Turn \(lane.turnState.description)",
            "Status \(lane.status.capitalized)",
            "\(lane.eventCount) event\(lane.eventCount == 1 ? "" : "s")"
        ]
        if let silenceText = TimelineSilenceFormatter.silenceLabel(
            lastObservedReceiptAt: lane.lastObservedReceiptAt,
            isConnected: observationState.isConnected,
            now: now
        ) {
            parts.append(silenceText)
        }
        if let escalationSummary = lane.escalationSummary, lane.isEscalating || lane.isPaused {
            parts.append("Escalation: \(escalationSummary)")
        }
        return parts.joined(separator: ", ")
    }

    private var recentEntries: [RunsWorkbenchPresentationModel.TimelineEntry] {
        Array(lane.entries.prefix(recentLimit))
    }

    private var olderEntries: [RunsWorkbenchPresentationModel.TimelineEntry] {
        Array(lane.entries.dropFirst(recentLimit))
    }

    private var olderEntriesContainHeld: Bool {
        olderEntries.contains(where: { heldEntryIDs.contains($0.id) })
    }

    private var laneBackgroundColor: Color {
        if lane.turnState.isStreaming {
            return ForgeColor.Brand.accent.opacity(0.04)
        } else if lane.turnState.isWorking {
            return ForgeColor.Brand.accent.opacity(0.02)
        } else if lane.turnState.isSettled {
            return ForgeColor.Surface.elevated
        } else if lane.turnState.isUnattributed {
            return ForgeColor.Surface.muted.opacity(0.5)
        } else {
            return Color.clear
        }
    }

    private var laneBorderColor: Color {
        if lane.turnState.isStreaming {
            let opacity = reduceMotion ? 0.35 : (isPulsing ? 0.75 : 0.35)
            return ForgeColor.Brand.accent.opacity(opacity)
        } else if lane.turnState.isWorking {
            let opacity = reduceMotion ? 0.30 : (isPulsing ? 0.60 : 0.30)
            return ForgeColor.Brand.accent.opacity(opacity)
        } else if lane.turnState.isUnattributed {
            return ForgeStatusColor.warning.opacity(0.4)
        } else if lane.turnState.isSettled {
            return Color.clear
        } else {
            return ForgeColor.Surface.border
        }
    }

    private var laneBorderWidth: CGFloat {
        lane.turnState.isSettled ? 0 : 1
    }

    @ViewBuilder
    private var turnStatusCapsule: some View {
        switch lane.turnState {
        case .liveWorkTurn(let isStreaming):
            if isStreaming {
                StatusCapsule(text: "Live turn", color: ForgeStatusColor.running)
            } else {
                StatusCapsule(text: "Working", color: ForgeStatusColor.neutral)
            }
        case .settledOutput(let isTerminal):
            if isTerminal {
                let statusLower = lane.status.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
                if statusLower == "failed" {
                    StatusCapsule(text: "Failed", color: ForgeStatusColor.error)
                } else if statusLower == "cancelled" {
                    StatusCapsule(text: "Cancelled", color: ForgeStatusColor.cancelled)
                } else if statusLower == "completed" {
                    StatusCapsule(text: "Completed", color: ForgeStatusColor.success)
                } else {
                    StatusCapsule(text: "Settled", color: ForgeStatusColor.neutral)
                }
            }
        case .supersededAttempt(let supersededByAttempt):
            StatusCapsule(text: "Superseded by Attempt \(supersededByAttempt)", color: ForgeStatusColor.neutral)
        case .unattributed:
            StatusCapsule(text: "Unattributed", color: ForgeStatusColor.warning)
        }
    }

    @ViewBuilder
    private var laneHeader: some View {
        TimelineView(.periodic(from: .now, by: 1.0)) { (timeline: TimelineViewDefaultContext) in
            HStack(spacing: ForgeSpacing.small) {
                Text(lane.title)
                    .font(.caption.weight(.semibold))
                    .foregroundStyle(ForgeColor.Text.primary)
                if let providerID = lane.providerID {
                    Text(providerID)
                        .font(.caption2)
                        .foregroundStyle(ForgeColor.Text.secondary)
                }
                if let silenceText = TimelineSilenceFormatter.silenceLabel(
                    lastObservedReceiptAt: lane.lastObservedReceiptAt,
                    isConnected: observationState.isConnected,
                    now: timeline.date
                ) {
                    Text(silenceText)
                        .font(.caption2)
                        .foregroundStyle(ForgeColor.Text.tertiary)
                        .accessibilityIdentifier("timeline-silence-label")
                }

                if lane.isEscalating || lane.isPaused {
                    StatusCapsule(text: lane.escalationSummary ?? "Escalating", color: ForgeStatusColor.warning)
                }

                turnStatusCapsule

                Spacer()
                Text("\(lane.eventCount) event\(lane.eventCount == 1 ? "" : "s")")
                    .font(.caption2)
                    .foregroundStyle(ForgeColor.Text.tertiary)
            }
            .padding(.horizontal, ForgeSpacing.small)
            .padding(.vertical, ForgeSpacing.compact)
            .accessibilityElement(children: .combine)
            .accessibilityLabel(compoundAccessibilityLabel(now: timeline.date))
        }
    }

    private func entryRow(_ entry: RunsWorkbenchPresentationModel.TimelineEntry, displayOrder: Int) -> some View {
        TimelineEntryRow(
            entry: entry, displayOrder: displayOrder, isExpanded: expandedEntryID == entry.id,
            focusedEntryID: focusedEntryID, artifacts: artifacts,
            resolveTimelineRawDetail: resolveTimelineRawDetail, formatterCache: formatterCache,
            onToggleExpanded: { onToggleEntry(entry.id) },
            onFocusChanged: onFocusEntry, onSelectArtifact: onSelectArtifact
        )
    }

    private var shouldPulse: Bool { (lane.isStreaming || lane.turnState.isWorking) && !reduceMotion }

    var body: some View {
        VStack(alignment: .leading, spacing: ForgeSpacing.compact) {
            laneHeader

            ForEach(Array(recentEntries.enumerated()), id: \.element.id) { index, entry in
                entryRow(entry, displayOrder: index)
            }

            if !olderEntries.isEmpty {
                DisclosureGroup(
                    isExpanded: Binding(get: { isOlderExpanded || olderEntriesContainHeld }, set: { isOlderExpanded = $0 })
                ) {
                    ForEach(Array(olderEntries.enumerated()), id: \.element.id) { index, entry in
                        entryRow(entry, displayOrder: recentLimit + index)
                    }
                } label: {
                    Text("Show \(olderEntries.count) earlier event\(olderEntries.count == 1 ? "" : "s") in attempt \(lane.attemptIndex)")
                        .font(.caption2.weight(.medium))
                        .foregroundStyle(ForgeColor.Text.secondary)
                }
                .accessibilityIdentifier("p103-lane-history-accordion-\(lane.key.stringValue)")
            }
        }
        .padding(ForgeSpacing.small)
        .opacity(lane.turnState.isSuperseded ? 0.65 : 1.0)
        .background(laneBackgroundColor, in: RoundedRectangle(cornerRadius: ForgeRadius.card, style: .continuous))
        .overlay(RoundedRectangle(cornerRadius: ForgeRadius.card, style: .continuous).strokeBorder(laneBorderColor, lineWidth: laneBorderWidth))
        .onChange(of: shouldPulse, initial: true) { _, active in
            if active {
                withAnimation(.easeInOut(duration: 1.2).repeatForever(autoreverses: true)) { isPulsing = true }
            } else {
                isPulsing = false
            }
        }
    }
}

private struct TimelineAgentOption: Identifiable, Equatable {
    let id: String
    let title: String
    let providerID: String?
    let stageID: String?
    let stageLabel: String?
    let taskLabel: String?
    let status: String
    let sessionID: String?
    let latestAt: Date
    let eventCount: Int
    let selectionOrder: Int?
    let selectionUnavailableReason: String?
}

private struct TimelineAgentSelector: View {
    let options: [TimelineAgentOption]
    let selectedAgentID: String?
    let onSelect: (String) -> Void

    var body: some View {
        ScrollView(.horizontal, showsIndicators: false) {
            HStack(spacing: 8) {
                ForEach(options) { option in
                    Button {
                        onSelect(option.id)
                    } label: {
                        VStack(alignment: .leading, spacing: 3) {
                            HStack(spacing: 6) {
                                Text(option.title.isEmpty ? option.id.replacingOccurrences(of: "_", with: " ").capitalized : option.title)
                                    .font(.caption.weight(.semibold))
                                    .foregroundStyle(ForgeColor.Text.primary)
                                if let providerID = option.providerID, !providerID.isEmpty {
                                    Text(providerID)
                                        .font(.caption2.weight(.medium))
                                        .foregroundStyle(ForgeColor.Text.secondary)
                                }
                            }
                            Text(selectorDetailLabel(for: option))
                                .font(.caption2)
                                .foregroundStyle(ForgeColor.Text.tertiary)
                                .lineLimit(1)
                            HStack(spacing: 6) {
                                Text(selectionStatusLabel(for: option))
                                Text(latestActivityLabel(for: option))
                            }
                            .font(.caption2)
                            .foregroundStyle(ForgeColor.Text.tertiary)
                            .lineLimit(1)
                        }
                        .padding(.horizontal, 10)
                        .padding(.vertical, 7)
                        .background(
                            ForgeColor.Surface.muted,
                            in: RoundedRectangle(cornerRadius: 8, style: .continuous)
                        )
                        .overlay(
                            RoundedRectangle(cornerRadius: 8, style: .continuous)
                                .strokeBorder(
                                    option.id == selectedAgentID ? ForgeColor.Brand.accent : Color.clear,
                                    lineWidth: 1
                                )
                        )
                    }
                    .buttonStyle(.plain)
                    .accessibilityLabel(
                        "Timeline agent \(option.id), provider \(option.providerID ?? "unknown"), \(selectorDetailLabel(for: option)), \(selectionStatusLabel(for: option)), \(latestActivityLabel(for: option))"
                    )
                    .accessibilityIdentifier("p093-active-agent-option-\(option.id)")
                }
            }
        }
        .accessibilityIdentifier("p093-active-agent-selector")
    }

    private func selectorDetailLabel(for option: TimelineAgentOption) -> String {
        if let taskLabel = option.taskLabel?.trimmingCharacters(in: .whitespacesAndNewlines), !taskLabel.isEmpty {
            return taskLabel
        }
        if let stageLabel = option.stageLabel?.trimmingCharacters(in: .whitespacesAndNewlines), !stageLabel.isEmpty {
            return stageLabel
        }
        if let sessionSummary = sessionSummaryLabel(for: option) {
            return sessionSummary
        }
        return "\(option.eventCount) event\(option.eventCount == 1 ? "" : "s")"
    }

    private func sessionSummaryLabel(for option: TimelineAgentOption) -> String? {
        guard let sessionID = option.sessionID?.trimmingCharacters(in: .whitespacesAndNewlines), !sessionID.isEmpty else {
            return nil
        }
        return "Session \(shortSessionID(sessionID))"
    }

    private func selectionStatusLabel(for option: TimelineAgentOption) -> String {
        if let reason = option.selectionUnavailableReason?.trimmingCharacters(in: .whitespacesAndNewlines), !reason.isEmpty {
            return "Selector unavailable: \(reason)"
        }
        let status = option.status.trimmingCharacters(in: .whitespacesAndNewlines)
        return status.isEmpty ? "Status unavailable" : status.replacingOccurrences(of: "_", with: " ").capitalized
    }

    private func latestActivityLabel(for option: TimelineAgentOption) -> String {
        let age = max(0, Int(Date().timeIntervalSince(option.latestAt)))
        if age < 60 {
            return "Latest \(age)s ago"
        }
        let minutes = age / 60
        if minutes < 60 {
            return "Latest \(minutes)m ago"
        }
        return "Latest \(minutes / 60)h ago"
    }

    private func shortSessionID(_ id: String) -> String {
        guard id.count > 8 else { return id }
        return String(id.prefix(8))
    }
}

private struct P036ApprovalWorkbenchCard: View {
    let rows: [RunsWorkbenchPresentationModel.ApprovalRow]
    let onApprove: (String) async -> Void
    let onReject: (String) async -> Void
    let resolvingIDs: Set<String>

    // Operator-local priority order for the approval queue (macOS 27 drag-to-reorder).
    // Ephemeral, view-side only — never written back to the server; reconciled against the
    // latest `rows` on every refresh so it survives projection updates by approval ID.
    @State private var orderedRows: [RunsWorkbenchPresentationModel.ApprovalRow] = []

    private func reconcileOrder() {
        let incomingByID = Dictionary(rows.map { ($0.id, $0) }, uniquingKeysWith: { _, last in last })
        var next = orderedRows.compactMap { incomingByID[$0.id] }
        let known = Set(next.map(\.id))
        for row in rows where !known.contains(row.id) {
            next.append(row)
        }
        orderedRows = next
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            Text("Pending approvals")
                .font(ForgeTypography.sectionHeader)

            if rows.isEmpty {
                Text("No pending approvals for this run.")
                    .font(.subheadline)
                    .foregroundStyle(.secondary)
            } else {
                if orderedRows.count > 1 {
                    Label("Drag to prioritize · swipe for actions", systemImage: "arrow.up.arrow.down")
                        .font(.caption2)
                        .foregroundStyle(.secondary)
                }
                VStack(spacing: 8) {
                    ForEach(orderedRows) { row in
                        HStack(alignment: .top) {
                            VStack(alignment: .leading, spacing: 4) {
                                Text(row.title)
                                    .font(.subheadline.weight(.medium))
                                if let body = row.body {
                                    Text(body)
                                        .font(.caption)
                                        .foregroundStyle(.secondary)
                                        .lineLimit(3)
                                }
                                // PC-001: follow-up reference (e.g. ticket or issue ID)
                                if let followUpID = row.followUpID {
                                    Label(followUpID, systemImage: "link")
                                        .font(.caption2)
                                        .foregroundStyle(.secondary)
                                }
                                if let deferred = row.deferredState {
                                    Text(deferred.displayLabel)
                                        .font(.caption2)
                                    .foregroundStyle(deferred.tint)
                                }
                            }
                            Spacer()

                            HStack(spacing: 8) {
                                // PC-001: diagnostic copy menu when copy items are available
                                if !row.copyItems.isEmpty {
                                    Menu {
                                        ForEach(row.copyItems, id: \.label) { item in
                                            Button(item.label) { copyToHostPasteboard(item.value) }
                                        }
                                    } label: {
                                        Image(systemName: "doc.on.doc")
                                            .imageScale(.small)
                                    }
                                    .menuStyle(.borderlessButton)
                                    .controlSize(.small)
                                    .help("Copy diagnostic details")
                                }

                                Button("Reject") {
                                    Task { await onReject(row.id) }
                                }
                                .buttonStyle(.bordered)
                                .controlSize(.small)
                                .tint(ForgeStatusColor.error)
                                .disabled(!row.canReject || resolvingIDs.contains(row.id))
                                .help(row.rejectDisabledReason ?? "")
                                .accessibilityIdentifier("approval-reject-button")

                                Button("Approve") {
                                    Task { await onApprove(row.id) }
                                }
                                .buttonStyle(.borderedProminent)
                                .controlSize(.small)
                                .tint(ForgeStatusColor.success)
                                .disabled(!row.canApprove || resolvingIDs.contains(row.id))
                                .help(row.approveDisabledReason ?? "")
                                .accessibilityIdentifier("approval-approve-button")
                            }
                        }
                        .padding(10)
                        .background(Color.primary.opacity(0.04))
                        .cornerRadius(8)
                        .accessibilityLabel(row.accessibilityLabel)
                        // macOS 27 swipe actions outside List — quick approve/reject.
                        // Full-swipe disabled: these are consequential, require a tap on
                        // the revealed action rather than a single fling.
                        .swipeActions(edge: .trailing, allowsFullSwipe: false) {
                            Button("Reject", role: .destructive) {
                                Task { await onReject(row.id) }
                            }
                            .disabled(!row.canReject || resolvingIDs.contains(row.id))

                            Button("Approve") {
                                Task { await onApprove(row.id) }
                            }
                            .tint(ForgeStatusColor.success)
                            .disabled(!row.canApprove || resolvingIDs.contains(row.id))
                        }
                    }
                    .forgeReorderableWhenAvailable()
                }
                .p036ApprovalReorderContainer(orderedRows: $orderedRows)
            }
        }
        .forgePanel(tint: rows.isEmpty ? ForgeColor.Surface.border : ForgeStatusColor.approval)
        .onAppear { reconcileOrder() }
        .onChange(of: rows.map(\.id)) { reconcileOrder() }
    }
}

private extension View {
    @ViewBuilder
    func p036ApprovalReorderContainer(
        orderedRows: Binding<[RunsWorkbenchPresentationModel.ApprovalRow]>
    ) -> some View {
        #if compiler(>=6.4)
        if #available(macOS 27.0, *) {
            reorderContainer(for: RunsWorkbenchPresentationModel.ApprovalRow.self) { difference in
                var rows = orderedRows.wrappedValue
                difference.apply(to: &rows)
                orderedRows.wrappedValue = rows
            }
        } else {
            self
        }
        #else
        self
        #endif
    }
}

private struct P036ArtifactWorkbenchCard: View {
    let rows: [RunsWorkbenchPresentationModel.ArtifactReportRow]

    private let visibleRowLimit = 24

    private var visibleRows: ArraySlice<RunsWorkbenchPresentationModel.ArtifactReportRow> {
        rows.prefix(visibleRowLimit)
    }

    private var hiddenRowCount: Int {
        max(0, rows.count - visibleRows.count)
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            ForgeSectionHeader(
                title: "Artifacts and reports",
                subtitle: rows.isEmpty ? "No durable outputs yet" : "\(rows.count) durable output\(rows.count == 1 ? "" : "s")",
                symbol: "doc.text"
            )

            if rows.isEmpty {
                Text("No artifacts available.")
                    .font(.subheadline)
                    .foregroundStyle(.secondary)
            } else {
                VStack(spacing: 8) {
                    ForEach(visibleRows) { row in
                        ArtifactRowView(row: row)
                    }
                    if hiddenRowCount > 0 {
                        Text("\(hiddenRowCount) more durable output\(hiddenRowCount == 1 ? "" : "s") available in artifact detail")
                            .font(ForgeTypography.micro)
                            .foregroundStyle(ForgeColor.Text.secondary)
                            .frame(maxWidth: .infinity, alignment: .leading)
                            .padding(.top, 2)
                    }
                }
            }
        }
        .forgePanel()
    }

    private struct ArtifactRowView: View {
        let row: RunsWorkbenchPresentationModel.ArtifactReportRow

        var body: some View {
            HStack {
                Label(row.title, systemImage: "doc.fill")
                    .font(.subheadline)
                Spacer()
                availabilityBadge(row.payloadAvailability)
            }
            .padding(10)
            .background(Color.primary.opacity(0.04))
            .cornerRadius(8)
        }

        @ViewBuilder
        private func availabilityBadge(_ availability: RunsWorkbenchPresentationModel.ArtifactPayloadAvailability) -> some View {
            let color = availabilityColor(availability)
            Text(availability.rawValue.capitalized)
                .font(.caption2)
                .padding(.horizontal, 6)
                .padding(.vertical, 2)
                .background(color.opacity(0.15))
                .foregroundStyle(color)
                .clipShape(Capsule())
        }

        private func availabilityColor(_ availability: RunsWorkbenchPresentationModel.ArtifactPayloadAvailability) -> Color {
            switch availability {
            case .available: return ForgeStatusColor.success
            case .metadataOnly: return ForgeStatusColor.running
            case .generating: return ForgeStatusColor.warning
            case .deferred: return .secondary
            case .unavailable, .unknown: return ForgeStatusColor.error
            }
        }
    }
}

private struct P036RecoveryEvidenceCard: View {
    let rows: [RunsWorkbenchPresentationModel.RecoveryEvidenceRow]

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            ForgeSectionHeader(
                title: "Recovery evidence",
                subtitle: rows.isEmpty ? "No recovery facts yet" : "\(rows.count) diagnostic row\(rows.count == 1 ? "" : "s")",
                symbol: "bandage"
            )

            if rows.isEmpty {
                Text("No recovery evidence found.")
                    .font(.subheadline)
                    .foregroundStyle(.secondary)
            } else {
                VStack(alignment: .leading, spacing: 6) {
                    ForEach(rows) { row in
                        Label(row.title, systemImage: "bandage.fill")
                            .font(.subheadline)
                            .foregroundStyle(.secondary)
                    }
                }
            }
        }
        .forgePanel()
    }
}

// MARK: - P046 Session Observability Card

// Renders P046 session observability readback in the selected-run overview tab.
// Shows lineage list, KPI summary, health warnings, and generic MCP reset guidance.
// Hides itself when P046 is unavailable (schema absent or rollback mode).
private struct P046SessionObservabilityCard: View {
    @ObservedObject var model: P046SessionObservabilityModel

    var body: some View {
        switch model.availability {
        case .unavailable:
            EmptyView()
        case .unknown:
            if model.isLoading {
                loadingShell
            } else {
                EmptyView()
            }
        case .available:
            contentCard
        }
    }

    private var loadingShell: some View {
        HStack(spacing: 10) {
            ProgressView().controlSize(.small)
            Text("Loading session observability…")
                .font(.subheadline)
                .foregroundStyle(.secondary)
        }
        .padding(20)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(Color.primary.opacity(0.03))
        .cornerRadius(12)
        .accessibilityIdentifier("p046-session-observability-loading")
    }

    private var contentCard: some View {
        VStack(alignment: .leading, spacing: 16) {
            headerRow
            if let health = model.health {
                healthSection(health)
            }
            if !model.lineages.isEmpty {
                lineagesSection
            }
            if let kpi = model.kpiSummary {
                kpiRow(kpi)
            }
            if shouldShowResetGuidance {
                Text("Suggested MCP action: use the MCP session reset capability.")
                    .font(.caption)
                    .foregroundStyle(.secondary)
                    .accessibilityIdentifier("p046-mcp-reset-guidance")
            }
        }
        .padding(20)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(Color.primary.opacity(0.03))
        .cornerRadius(12)
        .accessibilityIdentifier("p046-session-observability-card")
    }

    private var shouldShowResetGuidance: Bool {
        guard let state = model.health?.state else { return false }
        return state == "WARNING" || state == "CRITICAL"
    }

    private var headerRow: some View {
        HStack {
            Text("Session Observability")
                .font(.headline)
            if model.isStale {
                Label("Stale", systemImage: "arrow.clockwise")
                    .font(.caption)
                    .foregroundStyle(.orange)
            }
            Spacer()
            if let kpi = model.kpiSummary {
                Text("\(kpi.lineageCount) lineage\(kpi.lineageCount == 1 ? "" : "s")")
                    .font(.caption)
                    .foregroundStyle(.secondary)
            }
        }
    }

    @ViewBuilder
    private func healthSection(_ health: P046SessionHealthReadModel) -> some View {
        let style = healthStyle(health.state)
        VStack(alignment: .leading, spacing: 6) {
            Label(style.label, systemImage: style.icon)
                .font(.subheadline.weight(.medium))
                .foregroundStyle(style.color)
            if !health.warnings.isEmpty {
                ForEach(health.warnings, id: \.reasonCode) { warning in
                    HStack(alignment: .top, spacing: 6) {
                        Image(systemName: "exclamationmark.triangle.fill")
                            .font(.caption)
                            .foregroundStyle(severityColor(warning.severity))
                        VStack(alignment: .leading, spacing: 2) {
                            Text(warning.reasonCode.replacingOccurrences(of: "_", with: " ").capitalized)
                                .font(.caption.weight(.medium))
                            if let message = warning.message {
                                Text(message)
                                    .font(.caption)
                                    .foregroundStyle(.secondary)
                                    .fixedSize(horizontal: false, vertical: true)
                            }
                        }
                    }
                }
            }
        }
    }

    private var lineagesSection: some View {
        VStack(alignment: .leading, spacing: 4) {
            Text("Agent Sessions")
                .font(.subheadline.weight(.medium))
            ForEach(model.lineages) { lineage in
                HStack(spacing: 8) {
                    Circle()
                        .fill(lineageColor(lineage.healthState))
                        .frame(width: 7, height: 7)
                    VStack(alignment: .leading, spacing: 1) {
                        HStack(spacing: 4) {
                            Text(lineage.agentId)
                                .font(.caption.weight(.medium))
                            if let scope = lineage.sessionReuseScope {
                                Text("·")
                                    .font(.caption)
                                    .foregroundStyle(.tertiary)
                                Text(scope)
                                    .font(.caption)
                                    .foregroundStyle(.secondary)
                            }
                        }
                        if let count = lineage.generationCount {
                            Text("\(count) generation\(count == 1 ? "" : "s")")
                                .font(.caption2)
                                .foregroundStyle(.secondary)
                        }
                    }
                    Spacer()
                    if lineage.activeGenerationId != nil {
                        Text("active")
                            .font(.caption2)
                            .padding(.horizontal, 4)
                            .padding(.vertical, 2)
                            .background(Color.green.opacity(0.12))
                            .foregroundStyle(.green)
                            .cornerRadius(4)
                    }
                }
                .padding(.vertical, 1)
            }
        }
    }

    private func kpiRow(_ kpi: P046SessionKpiSummaryReadModel) -> some View {
        HStack(spacing: 20) {
            kpiChip("Active", value: "\(kpi.activeGenerationCount)")
            if let closed = kpi.closedGenerationCount {
                kpiChip("Closed", value: "\(closed)")
            }
            if let turns = kpi.totalTurnCount {
                kpiChip("Turns", value: "\(turns)")
            }
            Spacer()
        }
    }

    private func kpiChip(_ label: String, value: String) -> some View {
        VStack(alignment: .leading, spacing: 1) {
            Text(value).font(.subheadline.weight(.semibold))
            Text(label).font(.caption2).foregroundStyle(.secondary)
        }
    }

    private func healthStyle(_ state: String) -> (label: String, icon: String, color: Color) {
        switch state {
        case "HEALTHY": return ("Healthy", "checkmark.circle.fill", .green)
        case "WARNING": return ("Warning", "exclamationmark.triangle", .orange)
        case "CRITICAL": return ("Critical", "xmark.circle.fill", .red)
        default: return ("Unknown", "questionmark.circle", .secondary)
        }
    }

    private func severityColor(_ severity: String) -> Color {
        severity == "INFO" ? .blue : healthStyle(severity).color
    }

    private func lineageColor(_ healthState: String?) -> Color {
        guard let state = healthState else { return Color(nsColor: .secondaryLabelColor) }
        return ["HEALTHY", "WARNING", "CRITICAL"].contains(state) ? healthStyle(state).color : Color(nsColor: .secondaryLabelColor)
    }
}

/// Simple flow layout for stage cards
private struct FlowLayout: Layout {
    var spacing: CGFloat

    func sizeThatFits(proposal: ProposedViewSize, subviews: Subviews, cache: inout ()) -> CGSize {
        let width = proposal.width ?? 0
        var currentX: CGFloat = 0
        var currentY: CGFloat = 0
        var maxHeight: CGFloat = 0

        for subview in subviews {
            let size = subview.sizeThatFits(.unspecified)
            if currentX + size.width > width && currentX > 0 {
                currentX = 0
                currentY += maxHeight + spacing
                maxHeight = 0
            }
            currentX += size.width + spacing
            maxHeight = max(maxHeight, size.height)
        }

        return CGSize(width: width, height: currentY + maxHeight)
    }

    func placeSubviews(in bounds: CGRect, proposal: ProposedViewSize, subviews: Subviews, cache: inout ()) {
        var currentX: CGFloat = bounds.minX
        var currentY: CGFloat = bounds.minY
        var maxHeight: CGFloat = 0

        for subview in subviews {
            let size = subview.sizeThatFits(.unspecified)
            if currentX + size.width > bounds.maxX && currentX > bounds.minX {
                currentX = bounds.minX
                currentY += maxHeight + spacing
                maxHeight = 0
            }
            subview.place(at: CGPoint(x: currentX, y: currentY), proposal: .unspecified)
            currentX += size.width + spacing
            maxHeight = max(maxHeight, size.height)
        }
    }
}
