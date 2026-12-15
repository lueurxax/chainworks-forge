import SwiftUI
#if canImport(AppKit)
import AppKit
#endif

/// P083 SCORE-LIFT-UI-P083-R66-001: Manual process identity check recovery banner.
struct ManualProcessIdentityCheckBanner: View {
    let providerName: String
    let sessionId: String
    let cancellationEpoch: Int?
    let lastSeenPid: Int?
    let processStartIdentityHash: String?
    let latestReceiptId: String?
    let reasonDetail: String?
    let onRetryIdentityCheck: () -> Void
    let onMarkProcessAbsent: () -> Void
    let onOpenProviderSessionEvidence: () -> Void

    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @State private var copyConfirmed = false
    @State private var isRetryChecking = false
    @State private var retryStatusText: String?
    @State private var showingMarkAbsentConfirmation = false

    private var effectiveReason: String {
        reasonDetail ?? "Forge could not prove this provider process is still the same process that was cancelled. Automatic retry is paused until you verify the process identity."
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            HStack(alignment: .firstTextBaseline, spacing: 8) {
                Image(systemName: "person.badge.key.fill")
                    .foregroundStyle(.orange).font(.subheadline.weight(.semibold)).accessibilityHidden(true)
                VStack(alignment: .leading, spacing: 2) {
                    Text("Process identity needs review").font(.subheadline.weight(.semibold)).foregroundStyle(.primary)
                        .accessibilityAddTraits(.isHeader)
                    Text(providerName).font(.caption).foregroundStyle(.secondary)
                }
            }
            Text(effectiveReason).font(.caption).foregroundStyle(.secondary).fixedSize(horizontal: false, vertical: true)
                .accessibilityLabel("Reason: \(effectiveReason)")
            HStack(alignment: .center, spacing: 8) {
                retryIdentityCheckButton
                markProcessAbsentButton
                Spacer(minLength: 8)
                openEvidenceButton
                copyDiagnosticButton
            }
            if let retryStatusText {
                Text(retryStatusText).font(.caption2.weight(.medium)).foregroundStyle(.secondary)
                    .accessibilityLabel(retryStatusText)
            }
            HStack(spacing: 4) {
                Image(systemName: "exclamationmark.triangle").foregroundStyle(.orange).font(.caption2).accessibilityHidden(true)
                Text("Automatic retry paused: process identity is ambiguous.").font(.caption2).foregroundStyle(.secondary)
            }
            .accessibilityElement(children: .combine)
            .accessibilityLabel("Automatic retry paused: process identity is ambiguous.")
        }
        .padding(12)
        .background(Color.orange.opacity(0.08), in: RoundedRectangle(cornerRadius: 10))
        .overlay(RoundedRectangle(cornerRadius: 10).stroke(Color.orange.opacity(0.3), lineWidth: 1))
        .accessibilityElement(children: .contain)
        .accessibilityLabel("Process identity review required for \(providerName). \(effectiveReason)")
    }

    private var copyDiagnosticButton: some View {
        HStack(spacing: 4) {
            Button(action: copyDiagnostic) {
                Image(systemName: copyConfirmed ? "checkmark.circle.fill" : "doc.on.clipboard")
                    .font(.caption.weight(.medium)).foregroundStyle(copyConfirmed ? Color.green : Color.secondary)
            }
            .buttonStyle(.borderless)
            .accessibilityLabel(copyConfirmed ? "Diagnostic copied" : "Copy Diagnostic")
            .accessibilityHint("Copies the provider session diagnostic payload to the clipboard for sharing")
            if copyConfirmed {
                Text("Copied").font(.caption2.weight(.medium)).foregroundStyle(Color.green).accessibilityHidden(true)
            }
        }
    }

    private var retryIdentityCheckButton: some View {
        Button(action: retryIdentityCheck) {
            HStack(spacing: 6) {
                Text(isRetryChecking ? "Checking identity..." : "Retry Identity Check")
                if isRetryChecking {
                    ProgressView(value: 0.55).controlSize(.mini).frame(width: 34).accessibilityHidden(true)
                }
            }
            .font(.caption.weight(.medium))
        }
        .buttonStyle(.borderedProminent).disabled(isRetryChecking)
        .accessibilityLabel("Retry identity check for \(providerName)")
        .accessibilityHint("Attempts to re-verify that the provider process identity matches the stored record")
    }

    private var markProcessAbsentButton: some View {
        Button(role: .destructive) { showingMarkAbsentConfirmation = true } label: {
            Label("Mark Process Absent", systemImage: "person.crop.circle.badge.xmark").font(.caption.weight(.medium))
        }
        .buttonStyle(.bordered)
        .confirmationDialog("Mark provider process absent?", isPresented: $showingMarkAbsentConfirmation, titleVisibility: .visible) {
            Button("Mark Process Absent", role: .destructive) {
                onMarkProcessAbsent()
                showingMarkAbsentConfirmation = false
            }
            Button("Cancel", role: .cancel) {}
        } message: {
            Text("This copies the approved MCP operator command for \(providerName). It does not bypass backend lifecycle authority.")
        }
        .accessibilityLabel("Mark \(providerName) process as absent")
        .accessibilityHint("Records that the provider process is no longer running and clears the identity hold")
    }

    private var openEvidenceButton: some View {
        Menu { Button("Open Provider Session Evidence", action: onOpenProviderSessionEvidence) } label: {
            Image(systemName: "ellipsis.circle").font(.caption.weight(.medium)).foregroundStyle(Color.secondary)
        }
        .menuStyle(.borderlessButton)
        .accessibilityLabel("More process identity actions")
        .accessibilityHint("Opens recovery actions including provider session evidence")
    }

    private func copyDiagnostic() {
        let payload = defaultDiagnosticPayload
        #if canImport(AppKit)
        let pasteboard = NSPasteboard.general
        pasteboard.prepareForNewContents(with: .currentHostOnly)
        pasteboard.setString(payload, forType: .string)
        #endif
        setCopyConfirmed(true)
        Task {
            try? await Task.sleep(nanoseconds: 1_500_000_000)
            await MainActor.run { setCopyConfirmed(false) }
        }
    }

    private func retryIdentityCheck() {
        isRetryChecking = true
        retryStatusText = nil
        onRetryIdentityCheck()
        Task {
            try? await Task.sleep(nanoseconds: 650_000_000)
            await MainActor.run {
                isRetryChecking = false
                retryStatusText = "Identity refresh requested."
            }
            try? await Task.sleep(nanoseconds: 1_500_000_000)
            await MainActor.run { retryStatusText = nil }
        }
    }

    private func setCopyConfirmed(_ value: Bool) {
        if reduceMotion { copyConfirmed = value } else { withAnimation(.easeInOut(duration: 0.18)) { copyConfirmed = value } }
    }

    private var defaultDiagnosticPayload: String {
        var lines = [
            "provider_session_id: \(sessionId)",
            "provider: \(providerName)",
            "process_fate: identity_ambiguous",
            "operator_next_step_code: manual_process_identity_check",
        ]
        if let epoch = cancellationEpoch { lines.append("cancellation_epoch: \(epoch)") }
        if let pid = lastSeenPid { lines.append("last_seen_pid: \(pid)") }
        lines.append("process_start_identity_hash: \(processStartIdentityHash ?? "<not_available>")")
        lines.append("latest_receipt_id: \(latestReceiptId ?? "<not_available>")")
        return lines.joined(separator: "\n")
    }
}

#if DEBUG
struct ManualProcessIdentityCheckBanner_Previews: PreviewProvider {
    static var previews: some View {
        VStack(spacing: 16) {
            ManualProcessIdentityCheckBanner(
                providerName: "codex", sessionId: "psess-preview-1", cancellationEpoch: 3, lastSeenPid: 12345,
                processStartIdentityHash: "abc123def456", latestReceiptId: "rcpt-preview-1",
                reasonDetail: "PID mismatch detected between stored identity and current OS process.",
                onRetryIdentityCheck: {}, onMarkProcessAbsent: {}, onOpenProviderSessionEvidence: {}
            ).padding()
            ManualProcessIdentityCheckBanner(
                providerName: "claude", sessionId: "psess-preview-2", cancellationEpoch: nil, lastSeenPid: nil,
                processStartIdentityHash: nil, latestReceiptId: nil, reasonDetail: nil,
                onRetryIdentityCheck: {}, onMarkProcessAbsent: {}, onOpenProviderSessionEvidence: {}
            ).padding()
        }
        .frame(width: 480)
    }
}
#endif
