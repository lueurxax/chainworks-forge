import Foundation
#if canImport(SwiftUI)
import SwiftUI
#endif

enum P036DeferredState: String, Codable, CaseIterable {
    case stale
    case projectionLag = "projection_lag"
    case unauthorized, redacted, unavailable, unsupported, conflict, duplicate
    case alreadyResolved = "already_resolved"

    var displayLabel: String { rawValue.replacingOccurrences(of: "_", with: " ").capitalized }

    #if canImport(SwiftUI)
    var tint: Color {
        switch self {
        case .unauthorized, .conflict, .duplicate: .red
        case .stale, .projectionLag, .unavailable, .unsupported, .redacted, .alreadyResolved: .orange
        }
    }
    #endif

    nonisolated init?(from affordance: P085ApprovalAffordanceState) {
        switch affordance.freshnessState {
        case .projectionLag: self = .projectionLag; return
        case .stale: self = .stale; return
        case .unauthorized: self = .unauthorized; return
        case .unavailable: self = .unavailable; return
        default: break
        }
        for availability in [affordance.approveAvailability, affordance.rejectAvailability] {
            if case .disabled(let code?, _) = availability {
                switch code {
                case .unauthorized, .observerScope: self = .unauthorized
                case .staleRead: self = .stale
                case .projectionLag: self = .projectionLag
                case .managedOutsideUI, .unsupportedAction, .ambiguousApprovalIdentity, .nonApprovalMutation, .capabilityOutOfScope: self = .unsupported
                case .redacted: self = .redacted
                case .conflict: self = .conflict
                case .duplicate: self = .duplicate
                case .alreadyResolved, .approvalNotActionable: self = .alreadyResolved
                case .writePathNotAvailable: self = .unavailable
                }
                return
            }
        }
        return nil
    }
}

struct P036OperatorTaskAttemptSample: Codable, Hashable, Sendable {
    let taskID, result: String
    let blockedReason: String?
    let count: Int
}

enum P036UICounterStore {
    nonisolated static let tabRouteResolutionTotal = "p036_tab_route_resolution_total"
    nonisolated static let inlineApprovalRenderTotal = "p036_inline_approval_render_total"
    nonisolated static let timelineBatchFlushTotal = "p036_timeline_batch_flush_total"
    nonisolated static let timelineCardCollapseTotal = "p036_timeline_card_collapse_total"
    nonisolated static let artifactPayloadStateTotal = "p036_artifact_payload_state_total"
    nonisolated static let projectionGapDeferredTotal = "p036_projection_gap_deferred_total"
    nonisolated static let attentionIndicatorTotal = "p036_global_attention_indicator_total"
    nonisolated static let operatorTaskAttemptTotal = "p036_operator_task_attempt_total"

    nonisolated fileprivate static let prefix = "chainworks.uiCounter."
    nonisolated private static let operatorTaskAttemptSamplesKey = prefix + "p036_operator_task_attempt_total.samples"

    nonisolated private static let allKeys = [
        tabRouteResolutionTotal, inlineApprovalRenderTotal, timelineBatchFlushTotal, timelineCardCollapseTotal,
        artifactPayloadStateTotal, projectionGapDeferredTotal, attentionIndicatorTotal, operatorTaskAttemptTotal,
    ]

    nonisolated static func value(for metric: String) -> Int { UserDefaults.standard.integer(forKey: prefix + metric) }

    nonisolated static func increment(_ metric: String, by count: Int = 1) {
        let key = prefix + metric
        UserDefaults.standard.set(UserDefaults.standard.integer(forKey: key) + count, forKey: key)
    }

    nonisolated static func recordOperatorTaskAttempt(taskID: String, result: String, blockedReason: String?) {
        increment(operatorTaskAttemptTotal)
        let normTask = trimmedOrNil(taskID) ?? "unknown_task"
        let normResult = trimmedOrNil(result) ?? "unknown_result"
        let normReason = blockedReason.flatMap(trimmedOrNil)
        var samples = operatorTaskAttemptSamples()
        if let i = samples.firstIndex(where: { $0.taskID == normTask && $0.result == normResult && $0.blockedReason == normReason }) {
            let cur = samples[i]
            samples[i] = .init(taskID: cur.taskID, result: cur.result, blockedReason: cur.blockedReason, count: cur.count + 1)
        } else {
            samples.append(.init(taskID: normTask, result: normResult, blockedReason: normReason, count: 1))
        }
        if let data = try? JSONEncoder().encode(samples) { UserDefaults.standard.set(data, forKey: operatorTaskAttemptSamplesKey) }
    }

    nonisolated static func operatorTaskAttemptSamples() -> [P036OperatorTaskAttemptSample] {
        guard let data = UserDefaults.standard.data(forKey: operatorTaskAttemptSamplesKey),
              let samples = try? JSONDecoder().decode([P036OperatorTaskAttemptSample].self, from: data)
        else { return [] }
        return samples.sorted { ($0.taskID, $0.result, $0.blockedReason ?? "") < ($1.taskID, $1.result, $1.blockedReason ?? "") }
    }

    nonisolated static func resetAll() {
        allKeys.forEach { UserDefaults.standard.removeObject(forKey: prefix + $0) }
        UserDefaults.standard.removeObject(forKey: operatorTaskAttemptSamplesKey)
    }

    nonisolated private static func trimmedOrNil(_ value: String) -> String? {
        let trimmed = value.trimmingCharacters(in: .whitespacesAndNewlines)
        return trimmed.isEmpty ? nil : trimmed
    }
}

@MainActor
final class P036UICounters {
    private typealias Store = P036UICounterStore
    static let shared = P036UICounters()

    private(set) var tabRouteResolutionTotal = Store.value(for: Store.tabRouteResolutionTotal)
    private(set) var inlineApprovalRenderTotal = Store.value(for: Store.inlineApprovalRenderTotal)
    private(set) var timelineBatchFlushTotal = Store.value(for: Store.timelineBatchFlushTotal)
    private(set) var artifactPayloadStateTotal = Store.value(for: Store.artifactPayloadStateTotal)
    private(set) var projectionGapDeferredTotal = Store.value(for: Store.projectionGapDeferredTotal)
    private(set) var attentionIndicatorTotal = Store.value(for: Store.attentionIndicatorTotal)
    private(set) var timelineCardCollapseTotal = Store.value(for: Store.timelineCardCollapseTotal)
    private(set) var operatorTaskAttemptTotal = Store.value(for: Store.operatorTaskAttemptTotal)

    private func bump(_ keyPath: ReferenceWritableKeyPath<P036UICounters, Int>, _ metric: String, by count: Int = 1) {
        self[keyPath: keyPath] += count; Store.increment(metric, by: count)
    }

    func recordTabRouteResolution(source: String, target: String, result: String) { bump(\.tabRouteResolutionTotal, Store.tabRouteResolutionTotal) }
    func recordInlineApprovalRender(count: Int, freshnessState: String, actionabilityState: String) { bump(\.inlineApprovalRenderTotal, Store.inlineApprovalRenderTotal, by: count) }
    func recordTimelineBatchFlush(entryCount: Int, reduceMotion: Bool) { bump(\.timelineBatchFlushTotal, Store.timelineBatchFlushTotal) }
    func recordTimelineCardCollapse(count: Int, reason: String) { bump(\.timelineCardCollapseTotal, Store.timelineCardCollapseTotal, by: count) }
    func recordArtifactPayloadState(count: Int, payloadAvailabilityState: String, renderKind: String) { bump(\.artifactPayloadStateTotal, Store.artifactPayloadStateTotal, by: count) }
    func recordProjectionGapDeferred(count: Int, surface: String, gapClass: String) { bump(\.projectionGapDeferredTotal, Store.projectionGapDeferredTotal, by: count) }
    func recordAttentionIndicatorRecompute(attentionKind: String, countBucket: String, freshnessState: String) { bump(\.attentionIndicatorTotal, Store.attentionIndicatorTotal) }
    func recordOperatorTaskAttempt(taskID: String, result: String, blockedReason: String?) {
        operatorTaskAttemptTotal += 1; Store.recordOperatorTaskAttempt(taskID: taskID, result: result, blockedReason: blockedReason)
    }
    func reset() {
        Store.resetAll()
        tabRouteResolutionTotal = 0; inlineApprovalRenderTotal = 0; timelineBatchFlushTotal = 0
        artifactPayloadStateTotal = 0; projectionGapDeferredTotal = 0; attentionIndicatorTotal = 0
        timelineCardCollapseTotal = 0; operatorTaskAttemptTotal = 0
    }
}

enum P103UICounterStore {
    nonisolated static let lanesRenderedTotal = "macos_runs_home_timeline_lanes_rendered_total"
    nonisolated static let identityScramblePreventedTotal = "timeline_lane_identity_scramble_prevented_total"
    nonisolated static let autoscrollInspectionProtectedTotal = "timeline_autoscroll_inspection_protection_total"

    nonisolated static func value(for metric: String) -> Int { P036UICounterStore.value(for: metric) }
    nonisolated static func increment(_ metric: String, by count: Int = 1) { P036UICounterStore.increment(metric, by: count) }
    nonisolated static func resetAll() {
        [lanesRenderedTotal, identityScramblePreventedTotal, autoscrollInspectionProtectedTotal]
            .forEach { UserDefaults.standard.removeObject(forKey: P036UICounterStore.prefix + $0) }
    }
}

@MainActor
final class P103UICounters {
    private typealias Store = P103UICounterStore
    static let shared = P103UICounters()

    private(set) var lanesRenderedTotal = Store.value(for: Store.lanesRenderedTotal)
    private(set) var identityScramblePreventedTotal = Store.value(for: Store.identityScramblePreventedTotal)
    private(set) var autoscrollInspectionProtectedTotal = Store.value(for: Store.autoscrollInspectionProtectedTotal)

    private func bump(_ keyPath: ReferenceWritableKeyPath<P103UICounters, Int>, _ metric: String, by count: Int = 1) {
        self[keyPath: keyPath] += count; Store.increment(metric, by: count)
    }

    func recordLanesRendered(count: Int) { if count > 0 { bump(\.lanesRenderedTotal, Store.lanesRenderedTotal, by: count) } }
    func recordIdentityScramblePrevented() { bump(\.identityScramblePreventedTotal, Store.identityScramblePreventedTotal) }
    func recordAutoscrollInspectionProtected() { bump(\.autoscrollInspectionProtectedTotal, Store.autoscrollInspectionProtectedTotal) }
    func recordAutoscrollInspectionProtection(held: Bool = true) { if held { recordAutoscrollInspectionProtected() } }
    func reset() {
        Store.resetAll()
        lanesRenderedTotal = 0; identityScramblePreventedTotal = 0; autoscrollInspectionProtectedTotal = 0
    }
}
