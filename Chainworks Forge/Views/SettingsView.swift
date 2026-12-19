import SwiftUI

struct SettingsView: View {
    @ObservedObject var runsModel: P031ThinReadDashboardModel
    @ObservedObject var workbench: RunsWorkbenchPresentationModel
    var returnRunID: String? = nil
    var onClearReturnRunID: (() -> Void)? = nil
    @State private var selectedSegment: Segment = .readiness
    @State private var showDiagnosticsDetail = false
    @State private var antigravityInstallation: AntigravityInstallationReadback?

    enum Segment: String, CaseIterable {
        case readiness = "System readiness"
        case provider = "Provider"
    }

    var body: some View {
        VStack(spacing: 0) {
            Picker("Segment", selection: $selectedSegment) {
                ForEach(Segment.allCases, id: \.self) { Text($0.rawValue).tag($0) }
            }
            .pickerStyle(.segmented).padding()
            Divider()
            Group {
                switch selectedSegment {
                case .readiness: systemReadinessView
                case .provider: providerSettingsView
                }
            }
            .frame(maxWidth: .infinity, maxHeight: .infinity)
        }
        .accessibilityIdentifier("settings-view")
        .onReceive(NotificationCenter.default.publisher(for: .chainworksOpenSystemReadiness)) { _ in selectedSegment = .readiness }
    }

    private var systemReadinessView: some View {
        List {
            Section("Overall readiness") {
                let status: (String, String, Color) = workbench.freshnessAndHealth?.isReadinessDeferred == true
                    ? ("Readiness pending", "clock.badge.questionmark", .secondary)
                    : workbench.freshnessAndHealth?.isSystemReady == true
                        ? ("Ready", "checkmark.circle.fill", ForgeStatusColor.success)
                        : ("Check diagnostics", "exclamationmark.triangle.fill", ForgeStatusColor.warning)
                HStack {
                    Text("Status")
                    Spacer()
                    Label(status.0, systemImage: status.1).foregroundStyle(status.2)
                }
            }

            Section {
                DisclosureGroup("Diagnostics and configuration paths") {
                    VStack(alignment: .leading, spacing: 10) {
                        LabeledContent("App bundle", value: forgeRedactedPath(Bundle.main.bundlePath))
                        LabeledContent("Working directory", value: forgeRedactedPath(FileManager.default.currentDirectoryPath))
                    }
                    .padding(.vertical, 4)
                }
            }
            .accessibilityIdentifier("settings-diagnostics-section")

            Section("Provider health") {
                LabeledContent("Antigravity CLI", value: antigravityInstallation?.availabilityLabel ?? "Unknown")
                if showDiagnosticsDetail, let path = antigravityInstallation?.path {
                    LabeledContent("Antigravity executable", value: path).textSelection(.enabled)
                }
                if let readback = runsModel.schedulerHealth, !readback.activeProviders.isEmpty {
                    ForEach(readback.activeProviders) { LabeledContent($0.providerFamily, value: "\($0.activeCount) active") }
                } else {
                    Text("No providers reported").foregroundStyle(.secondary)
                }
            }

            Section("Readiness") {
                LabeledContent("Server status", value: workbench.freshnessAndHealth?.daemonHealth ?? "Unknown")
                LabeledContent("MCP hub", value: workbench.freshnessAndHealth?.mcpHubStatus ?? "Unknown")
                LabeledContent("Capabilities", value: workbench.freshnessAndHealth?.capabilitiesStatus ?? "Pending")
            }

            Section("Scheduler health") {
                if let schedulerLabel = workbench.freshnessAndHealth?.schedulerHealth {
                    LabeledContent("Status", value: schedulerLabel)
                } else {
                    Text("Waiting for scheduler readback...").foregroundStyle(.secondary)
                }
            }

            Section("Daemon connection") {
                if let daemon = runsModel.daemonLifecycle {
                    LabeledContent("Mode", value: daemon.state?.rawValue.capitalized ?? "Unknown")
                    LabeledContent("Uptime", value: "\(daemon.uptimeSeconds ?? 0)s")
                    if showDiagnosticsDetail { LabeledContent("PID", value: "\(daemon.pid ?? 0)") }
                } else {
                    Text("Daemon disconnected or unavailable").foregroundStyle(ForgeStatusColor.error)
                }
            }

            if let runID = returnRunID {
                let returnTitle = runsModel.runsHome?.rows.first(where: { $0.runID == runID })?.title
                Section("Context") {
                    runNavigationRow(title: "Return to run", subtitle: returnTitle, icon: "arrow.uturn.left", iconColor: Color.accentColor) {
                        NotificationCenter.default.post(name: .chainworksOpenRunInRunsHome, object: runID)
                        onClearReturnRunID?()
                    }
                    .accessibilityIdentifier("settings-return-to-run")
                    .accessibilityLabel(returnTitle.map { "Return to run: \($0)" } ?? "Return to run")
                }
            }

            if let blocked = runsModel.runsHome?.rows.filter({ $0.lane == .blocked }), !blocked.isEmpty {
                Section("Actionable runs") {
                    ForEach(blocked, id: \.runID) { run in
                        runNavigationRow(title: run.title, subtitle: run.runID, icon: "arrow.right.circle", iconColor: .primary) {
                            NotificationCenter.default.post(name: .chainworksOpenRunInRunsHome, object: run.runID)
                        }
                    }
                }
            }

            Section {
                Toggle("Show diagnostics detail", isOn: $showDiagnosticsDetail)
                    .accessibilityIdentifier("settings-diagnostics-detail-toggle")
                Button("Refresh readiness") {
                    Task {
                        async let daemon: Void = runsModel.refreshDaemonLifecycle()
                        await refreshAntigravityInstallation()
                        await daemon
                    }
                }
                .frame(maxWidth: .infinity)
            }
        }
        .listStyle(.inset)
        .accessibilityIdentifier("system-readiness-view")
        .task { await refreshAntigravityInstallation() }
    }

    private func refreshAntigravityInstallation() async {
        let result = try? await AntigravityInstallationReadback.fetch()
        guard !Task.isCancelled else { return }
        antigravityInstallation = result
    }

    private var providerSettingsView: some View {
        List {
            Section("Provider capacity") {
                if let readback = runsModel.schedulerHealth, !readback.activeProviders.isEmpty {
                    ForEach(readback.activeProviders) { provider in
                        VStack(alignment: .leading, spacing: 6) {
                            HStack {
                                Text(provider.providerFamily).font(ForgeTypography.cardTitle)
                                Spacer()
                                StatusCapsule(
                                    text: "\(provider.activeCount) active",
                                    color: provider.activeCount > 0 ? ForgeStatusColor.running : ForgeStatusColor.neutral,
                                    icon: provider.activeCount > 0 ? "bolt.fill" : "pause.circle",
                                    size: .small
                                )
                            }
                            Text("Control-plane provider family").font(ForgeTypography.supporting).foregroundStyle(ForgeColor.Text.secondary)
                        }
                        .padding(.vertical, 4)
                    }
                } else {
                    ContentUnavailableView(
                        "No provider readback",
                        systemImage: "externaldrive.badge.questionmark",
                        description: Text("Refresh readiness to load provider capacity from the control plane.")
                    )
                }
            }

            Section("Runtime diagnostics") {
                LabeledContent("Daemon", value: workbench.freshnessAndHealth?.daemonHealth ?? "Unknown")
                LabeledContent("Scheduler", value: workbench.freshnessAndHealth?.schedulerHealth ?? "Unavailable")
                LabeledContent("Capabilities", value: workbench.freshnessAndHealth?.capabilitiesStatus ?? "Pending")
                Button("Refresh provider diagnostics") { Task { await runsModel.refreshDaemonLifecycle() } }
            }
        }
        .listStyle(.inset)
        .accessibilityIdentifier("provider-settings-view")
    }

    private func runNavigationRow(title: String, subtitle: String?, icon: String, iconColor: Color, action: @escaping () -> Void) -> some View {
        Button(action: action) {
            HStack {
                VStack(alignment: .leading, spacing: 2) {
                    Text(title).font(.body)
                    if let subtitle { Text(subtitle).font(.caption).foregroundStyle(.secondary) }
                }
                Spacer()
                Image(systemName: icon).foregroundStyle(iconColor)
            }
        }
        .buttonStyle(.plain)
    }
}
