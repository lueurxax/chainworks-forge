import SwiftUI

/// P083 SCORE-LIFT-UI-P083-R66-001: Host view for identity-ambiguous provider sessions.
struct P083IdentityAmbiguousInboxView: View {
    struct IdentityAmbiguousSession: Identifiable {
        let id: String
        let providerName: String
        let cancellationEpoch: Int?
        let lastSeenPid: Int?
        let processStartIdentityHash: String?
        let latestReceiptId: String?
        let reasonDetail: String?
    }

    let sessions: [IdentityAmbiguousSession]
    var onRetryIdentityCheck: (String) -> Void = { _ in }
    var onMarkProcessAbsent: (String) -> Void = { _ in }
    var onOpenProviderSessionEvidence: (String) -> Void = { _ in }

    @State private var selectedSessionID: String?

    var body: some View {
        let visibleSessions = deduplicatedSessions
        if let focusedSession = selectedSessionID.flatMap({ id in visibleSessions.first { $0.id == id } }) ?? visibleSessions.first {
            VStack(alignment: .leading, spacing: 8) {
                if visibleSessions.count > 1 {
                    Picker("Provider session", selection: Binding(
                        get: { selectedSessionID ?? visibleSessions.first?.id ?? "" },
                        set: { selectedSessionID = $0 }
                    )) {
                        ForEach(visibleSessions) { Text("\($0.providerName) · \($0.id)").tag($0.id) }
                    }
                    .pickerStyle(.menu)
                    .accessibilityLabel("Provider session requiring identity review")
                }

                ManualProcessIdentityCheckBanner(
                    providerName: focusedSession.providerName,
                    sessionId: focusedSession.id,
                    cancellationEpoch: focusedSession.cancellationEpoch,
                    lastSeenPid: focusedSession.lastSeenPid,
                    processStartIdentityHash: focusedSession.processStartIdentityHash,
                    latestReceiptId: focusedSession.latestReceiptId,
                    reasonDetail: focusedSession.reasonDetail,
                    onRetryIdentityCheck: { onRetryIdentityCheck(focusedSession.id) },
                    onMarkProcessAbsent: { onMarkProcessAbsent(focusedSession.id) },
                    onOpenProviderSessionEvidence: { onOpenProviderSessionEvidence(focusedSession.id) }
                )
            }
            .accessibilityElement(children: .contain)
            .accessibilityLabel("Provider session identity holds: \(visibleSessions.count) session\(visibleSessions.count == 1 ? "" : "s") require attention")
            .onChange(of: visibleSessions.map(\.id)) { _, sessionIDs in
                guard let selectedSessionID, !sessionIDs.contains(selectedSessionID) else { return }
                self.selectedSessionID = sessionIDs.first
            }
        }
    }

    private var deduplicatedSessions: [IdentityAmbiguousSession] {
        var seen = Set<String>()
        return sessions.filter { seen.insert($0.id).inserted }
    }
}

#if DEBUG
struct P083IdentityAmbiguousInboxView_Previews: PreviewProvider {
    static var previews: some View {
        P083IdentityAmbiguousInboxView(sessions: [
            .init(id: "psess-abc", providerName: "codex", cancellationEpoch: 2, lastSeenPid: 99001, processStartIdentityHash: "deadbeef1234", latestReceiptId: "rcpt-001", reasonDetail: "Process identity could not be confirmed after restart recovery."),
            .init(id: "psess-def", providerName: "claude", cancellationEpoch: nil, lastSeenPid: nil, processStartIdentityHash: nil, latestReceiptId: nil, reasonDetail: nil),
        ])
        .padding().frame(width: 500)
    }
}
#endif
