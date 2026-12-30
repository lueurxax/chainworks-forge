import Foundation
import SwiftUI
#if os(macOS)
import AppKit
#endif
import UniformTypeIdentifiers

enum DaemonDiagnosticsExportCommand {
    static func run(status: DaemonStatus? = nil) {
        #if os(macOS)
        let panel = NSSavePanel()
        panel.nameFieldStringValue = defaultFilename()
        panel.allowedContentTypes = [.zip]
        panel.canCreateDirectories = true
        panel.title = "Export Diagnostics"
        panel.begin { response in
            guard response == .OK, let url = panel.url else { return }
            Task.detached {
                do {
                    var inputs = DiagnosticsBundleInputs.defaults(status: status)
                    if let snapshots = try? await DaemonLifecycleClient(endpoint: .operatorDefault()).storageDiagnosticsSnapshots() {
                        inputs.storageHealthSnapshotData = snapshots.storageHealthData
                        inputs.evidenceSpoolSummaryData = snapshots.evidenceSpoolSummaryData
                    }
                    _ = try DiagnosticsBundleBuilder.export(inputs: inputs, to: url)
                } catch {
                    await MainActor.run { presentExportError(error) }
                }
            }
        }
        #endif
    }

    private static func defaultFilename() -> String {
        let formatter = ISO8601DateFormatter()
        formatter.formatOptions = [.withFullDate]
        return "chainworks-diagnostics-\(formatter.string(from: Date())).zip"
    }

    #if os(macOS)
    private static func presentExportError(_ error: Error) {
        let alert = NSAlert()
        alert.messageText = "Could not export diagnostics"
        alert.informativeText = "\(error)"
        alert.alertStyle = .warning
        alert.addButton(withTitle: "OK")
        alert.runModal()
    }
    #endif
}

struct DaemonLifecycleBanner: View {
    @ObservedObject var viewModel: DaemonStatusViewModel
    @ObservedObject var supervisor: DaemonProcessSupervisor = .shared
    var schedulerHealthIssue: SchedulerHealthBannerIssue?
    var onOpenSchedulerHealth: (() -> Void)?
    @State private var showAnomalousPidLockAlert = false
    @State private var showCrashBudgetResetResultAlert = false
    @State private var crashBudgetResetResultSummary = ""

    var body: some View { bannerContent }

    private var bannerContent: some View {
        Group {
            if let status = viewModel.status {
                phaseView(for: status)
            } else {
                row(symbol: "bolt.horizontal.icloud", tint: .orange, text: "Daemon unavailable") {
                    diagnosticActions(includeRetry: true)
                }
            }
        }
        .onReceive(supervisor.anomalousPidLockPublisher) { _ in showAnomalousPidLockAlert = true }
        .alert("Daemon PID-lock is held by another process", isPresented: $showAnomalousPidLockAlert) {
            Button("Export Diagnostics") { DaemonDiagnosticsExportCommand.run(status: viewModel.status) }
            Button("Dismiss", role: .cancel) {}
        } message: {
            Text(
                "The Chainworks Forge daemon exited with EX_TEMPFAIL (75) because another process still holds the PID-lock. "
                + "Re-register the LaunchAgent or sign out / sign back in to release the stale holder, then relaunch the app."
            )
        }
        .alert("Crash budget reset", isPresented: $showCrashBudgetResetResultAlert) {
            Button("OK", role: .cancel) {}
        } message: {
            Text(crashBudgetResetResultSummary)
        }
    }

    @ViewBuilder
    private func phaseView(for status: DaemonStatus) -> some View {
        VStack(spacing: 8) {
            if let schedulerHealthIssue, status.state != .failed {
                row(
                    symbol: schedulerHealthIssue.systemImage,
                    tint: schedulerHealthIssue.kind == .staleProjection ? .yellow : .orange,
                    text: "\(schedulerHealthIssue.title) — \(schedulerHealthIssue.detail)",
                    action: schedulerHealthAction
                )
                .accessibilityIdentifier("daemon-scheduler-health-banner")
            } else {
                lifecycleRow(for: status)
            }
            if let error = viewModel.subscriptionError {
                row(symbol: "exclamationmark.arrow.trianglehead.2.clockwise.rotate.90", tint: .orange, text: "Daemon live updates unavailable — \(error)") {
                    Button("Retry") { Task { await viewModel.refresh() } }.controlSize(.small)
                }
                .accessibilityIdentifier("daemon-live-feed-unavailable")
            }
            if let xcodeBrokerHealth = status.xcodeBrokerHealth {
                let p = xcodeBrokerHealthPresentation(xcodeBrokerHealth)
                row(symbol: p.symbol, tint: p.tint, text: p.text)
                    .accessibilityIdentifier("xcode-broker-health")
            }
        }
    }

    @ViewBuilder
    private func lifecycleRow(for status: DaemonStatus) -> some View {
        switch status.state {
        case .starting, .restarting, .notStarted:
            row(symbol: "hourglass", tint: .gray, text: "Daemon starting…")
        case .ready:
            row(symbol: "checkmark.circle.fill", tint: .green, text: "Daemon ready")
        case .degraded:
            let kinds = status.degraded.map { $0.kind.rawValue }.joined(separator: ", ")
            row(symbol: "exclamationmark.triangle.fill", tint: .yellow, text: "Degraded — \(kinds.isEmpty ? "reason unknown" : kinds)")
        case .failed:
            let reason = status.failure?.kind.rawValue ?? "unknown"
            row(symbol: "xmark.octagon.fill", tint: .red, text: "Daemon failed — \(reason)") {
                diagnosticActions(includeResetCrashBudget: status.failure?.kind == .crashLoopBudgetExhausted)
            }
        case .shutdown:
            row(symbol: "power", tint: .gray, text: "Daemon shut down")
        }
    }

    private func diagnosticActions(includeRetry: Bool = false, includeResetCrashBudget: Bool = false) -> some View {
        HStack(spacing: 8) {
            if includeRetry { Button("Retry") { Task { await viewModel.refresh() } }.controlSize(.small) }
            if includeResetCrashBudget {
                Button("Reset Crash Budget") { performCrashBudgetReset() }
                    .controlSize(.small).accessibilityIdentifier("daemon-reset-crash-budget-button")
            }
            Button("Export Diagnostics") { DaemonDiagnosticsExportCommand.run(status: viewModel.status) }.controlSize(.small)
            schedulerHealthAction()
        }
    }

    private func xcodeBrokerHealthPresentation(_ health: XcodeBrokerHealthSnapshot) -> (symbol: String, tint: Color, text: String) {
        let persistence = health.observationPersistenceFailures > 0 ? ", \(health.observationPersistenceFailures) observation write failures" : ""
        let helperCleanup = health.staleLeaseCount > 0 || health.helperCleanupReapedLeasesTotal > 0
            ? ", \(health.staleLeaseCount) stale, \(health.backendSessionCount) backend sessions, \(health.helperCleanupReapedLeasesTotal) cleaned"
            : ""
        let suffix = "\(health.activeLeases)/\(health.maxActiveLeases) active, \(health.queuedLeases)/\(health.maxQueuedLeases) queued, "
            + "\(health.backendAvailable ? "backend ready" : "backend missing"), "
            + "\(health.canAcquireNewXcodeLeases ? "leases available" : "leases blocked")\(persistence)\(helperCleanup)"
        let message = health.operatorMessage.isEmpty ? nil : health.operatorMessage
        switch health.state {
        case .disabled: return ("pause.circle.fill", .gray, "\(message ?? "Xcode Broker disabled") — \(suffix)")
        case .healthy: return ("checkmark.shield.fill", .green, "\(message ?? "Xcode Broker healthy") — \(suffix)")
        case .degraded: return ("exclamationmark.triangle.fill", .yellow, "\(message ?? "Xcode Broker degraded") — \(suffix)")
        case .failed: return ("xmark.octagon.fill", .red, "\(message ?? "Xcode Broker failed") — \(suffix)")
        }
    }

    private func row(symbol: String, tint: Color, text: String, @ViewBuilder action: () -> some View = { EmptyView() }) -> some View {
        HStack(spacing: 12) {
            Image(systemName: symbol).foregroundStyle(tint)
            Text(text).font(.callout).foregroundStyle(.primary)
            Spacer(minLength: 0)
            action()
        }
        .padding(.horizontal, 12).padding(.vertical, 8)
        .background(tint.opacity(0.12), in: RoundedRectangle(cornerRadius: 8))
    }

    private func performCrashBudgetReset() {
        Task { @MainActor in
            let result = await CrashBudgetResetCoordinator.shared.performReset()
            crashBudgetResetResultSummary = result.summary
            showCrashBudgetResetResultAlert = true
            if result.isFullySuccessful { await viewModel.refresh() }
        }
    }

    @ViewBuilder
    private func schedulerHealthAction() -> some View {
        if schedulerHealthIssue != nil, let onOpenSchedulerHealth {
            Button("Scheduler Health", action: onOpenSchedulerHealth)
                .controlSize(.small)
                .accessibilityIdentifier("daemon-open-scheduler-health")
        }
    }
}
