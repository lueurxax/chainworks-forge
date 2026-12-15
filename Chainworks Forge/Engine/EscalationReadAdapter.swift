import Combine
import Foundation

/// EscalationReadAdapter is the governed read-only UI source for escalation state.
@MainActor
final class EscalationReadAdapter: ObservableObject {
    @Published private(set) var snapshot: EscalationSnapshot = .empty
    @Published private(set) var lastOperatorNotice: EscalationOperatorNotice?
    nonisolated let runId: String

    init(runId: String) { self.runId = runId }

    func applyChains(_ chains: [EscalationChainStateDTO]) {
        let snap = EscalationSnapshot.build(runId: runId, chains: chains, readPipelineState: .ready)
        snapshot = snap
        lastOperatorNotice = EscalationOperatorNotice.notice(for: snap)
    }

    private func setPipelineState(_ state: EscalationReadPipelineState) {
        snapshot = EscalationSnapshot.build(runId: runId, chains: snapshot.activeChains, readPipelineState: state)
    }

    func markSubscribing() { setPipelineState(.subscribing) }
    func markTransportDisconnected() { setPipelineState(.transportDisconnected) }
    func markStaleSnapshot() { setPipelineState(.stale) }
    func markDecodeFailed() { setPipelineState(.decodeFailed) }
    func reset() { snapshot = .empty }

    var dockBadgeEscalationCount: Int { max(snapshot.pausedChainCount, snapshot.hasActiveEscalation ? 1 : 0) }
    func runbookURL(for anchor: String) -> URL { URL(fileURLWithPath: "docs/runbooks/\(anchor).md", relativeTo: nil) }
}

struct EscalationOperatorNotice: Equatable, Sendable {
    let title, body: String
    let requiresUserAttention: Bool

    static func notice(for snapshot: EscalationSnapshot) -> EscalationOperatorNotice? {
        if snapshot.isKillSwitchEngaged {
            return .init(title: "Escalation disabled", body: "Escalation scheduling is paused by the kill switch.", requiresUserAttention: false)
        }
        if snapshot.isPolicyDrift {
            return .init(title: "Escalation policy drift", body: "Review the frozen and current escalation policy before further escalation.", requiresUserAttention: true)
        }
        if let reason = snapshot.pauseReasonRaw, snapshot.pausedChainCount > 0 {
            return .init(title: EscalationPresentationStyle.pauseTitle(for: reason), body: "Open the escalation runbook before resuming or cancelling.", requiresUserAttention: true)
        }
        return nil
    }
}

@MainActor
final class EscalationReadAdapterRegistry {
    static let shared = EscalationReadAdapterRegistry()
    private var adapters: [String: EscalationReadAdapter] = [:]
    private var retainedRunIds: Set<String> = []
    private var attentionObservers: [UUID: ([EscalationSnapshot]) -> Void] = [:]

    private init() {}

    func adapter(for runId: String) -> EscalationReadAdapter {
        if let existing = adapters[runId] { return existing }
        let created = EscalationReadAdapter(runId: runId)
        adapters[runId] = created
        return created
    }

    @discardableResult
    func applyChains(_ chains: [EscalationChainStateDTO], for runId: String) -> EscalationSnapshot {
        applyChains(chains, for: runId, notify: true)
    }

    @discardableResult
    private func applyChains(_ chains: [EscalationChainStateDTO], for runId: String, notify: Bool) -> EscalationSnapshot {
        let adapter = adapter(for: runId)
        adapter.applyChains(chains)
        if notify { notifyAttentionObservers() }
        return adapter.snapshot
    }

    func applyVisibleRunChains(_ chainsByRunId: [String: [EscalationChainStateDTO]]) {
        let visible = Set(chainsByRunId.keys)
        for runId in Array(adapters.keys) where !visible.contains(runId) && !retainedRunIds.contains(runId) {
            adapters.removeValue(forKey: runId)
        }
        for (runId, chains) in chainsByRunId {
            if chains.isEmpty { reset(runId: runId, notify: false) } else { applyChains(chains, for: runId, notify: false) }
        }
        notifyAttentionObservers()
    }

    func retainAdapter(for runId: String) { retainedRunIds.insert(runId); _ = adapter(for: runId) }
    func releaseAdapter(for runId: String) { retainedRunIds.remove(runId) }
    func reset(runId: String) { reset(runId: runId, notify: true) }

    private func reset(runId: String, notify: Bool) {
        adapter(for: runId).reset()
        if notify { notifyAttentionObservers() }
    }

    var snapshots: [EscalationSnapshot] {
        adapters.values.map(\.snapshot).filter { !$0.runId.isEmpty }.sorted { $0.runId < $1.runId }
    }

    var attentionSnapshots: [EscalationSnapshot] {
        snapshots.filter { $0.pausedChainCount > 0 || $0.isPolicyDrift || $0.isKillSwitchEngaged || $0.hasActiveEscalation }
    }

    func removeAdapter(for runId: String) {
        retainedRunIds.remove(runId)
        adapters.removeValue(forKey: runId)
        notifyAttentionObservers()
    }

    @discardableResult
    func addAttentionObserver(_ observer: @escaping ([EscalationSnapshot]) -> Void) -> UUID {
        let id = UUID()
        attentionObservers[id] = observer
        observer(attentionSnapshots)
        return id
    }

    func removeAttentionObserver(_ id: UUID?) {
        if let id { attentionObservers.removeValue(forKey: id) }
    }

    private func notifyAttentionObservers() {
        let current = attentionSnapshots
        attentionObservers.values.forEach { $0(current) }
    }
}
