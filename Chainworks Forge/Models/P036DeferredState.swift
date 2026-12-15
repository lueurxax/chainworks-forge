import Foundation
#if canImport(SwiftUI)
import SwiftUI
#endif

enum P036DeferredState: String, Codable, CaseIterable {
    case stale
    case projectionLag = "projection_lag"
    case unauthorized, redacted, unavailable, unsupported, conflict, duplicate
    case alreadyResolved = "already_resolved"

    var displayLabel: String {
        switch self {
        case .stale: "Stale"
        case .projectionLag: "Projection Lag"
        case .unauthorized: "Unauthorized"
        case .redacted: "Redacted"
        case .unavailable: "Unavailable"
        case .unsupported: "Unsupported"
        case .conflict: "Conflict"
        case .duplicate: "Duplicate"
        case .alreadyResolved: "Already Resolved"
        }
    }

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
    static let shared = P036UICounters()

    private(set) var tabRouteResolutionTotal = P036UICounterStore.value(for: P036UICounterStore.tabRouteResolutionTotal)
    private(set) var inlineApprovalRenderTotal = P036UICounterStore.value(for: P036UICounterStore.inlineApprovalRenderTotal)
    private(set) var timelineBatchFlushTotal = P036UICounterStore.value(for: P036UICounterStore.timelineBatchFlushTotal)
    private(set) var artifactPayloadStateTotal = P036UICounterStore.value(for: P036UICounterStore.artifactPayloadStateTotal)
    private(set) var projectionGapDeferredTotal = P036UICounterStore.value(for: P036UICounterStore.projectionGapDeferredTotal)
    private(set) var attentionIndicatorTotal = P036UICounterStore.value(for: P036UICounterStore.attentionIndicatorTotal)
    private(set) var timelineCardCollapseTotal = P036UICounterStore.value(for: P036UICounterStore.timelineCardCollapseTotal)
    private(set) var operatorTaskAttemptTotal = P036UICounterStore.value(for: P036UICounterStore.operatorTaskAttemptTotal)

    func recordTabRouteResolution(source: String, target: String, result: String) {
        tabRouteResolutionTotal += 1; P036UICounterStore.increment(P036UICounterStore.tabRouteResolutionTotal)
    }
    func recordInlineApprovalRender(count: Int, freshnessState: String, actionabilityState: String) {
        inlineApprovalRenderTotal += count; P036UICounterStore.increment(P036UICounterStore.inlineApprovalRenderTotal, by: count)
    }
    func recordTimelineBatchFlush(entryCount: Int, reduceMotion: Bool) {
        timelineBatchFlushTotal += 1; P036UICounterStore.increment(P036UICounterStore.timelineBatchFlushTotal)
    }
    func recordTimelineCardCollapse(count: Int, reason: String) {
        timelineCardCollapseTotal += count; P036UICounterStore.increment(P036UICounterStore.timelineCardCollapseTotal, by: count)
    }
    func recordArtifactPayloadState(count: Int, payloadAvailabilityState: String, renderKind: String) {
        artifactPayloadStateTotal += count; P036UICounterStore.increment(P036UICounterStore.artifactPayloadStateTotal, by: count)
    }
    func recordProjectionGapDeferred(count: Int, surface: String, gapClass: String) {
        projectionGapDeferredTotal += count; P036UICounterStore.increment(P036UICounterStore.projectionGapDeferredTotal, by: count)
    }
    func recordAttentionIndicatorRecompute(attentionKind: String, countBucket: String, freshnessState: String) {
        attentionIndicatorTotal += 1; P036UICounterStore.increment(P036UICounterStore.attentionIndicatorTotal)
    }
    func recordOperatorTaskAttempt(taskID: String, result: String, blockedReason: String?) {
        operatorTaskAttemptTotal += 1; P036UICounterStore.recordOperatorTaskAttempt(taskID: taskID, result: result, blockedReason: blockedReason)
    }
    func reset() {
        P036UICounterStore.resetAll()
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
    static let shared = P103UICounters()

    private(set) var lanesRenderedTotal = P103UICounterStore.value(for: P103UICounterStore.lanesRenderedTotal)
    private(set) var identityScramblePreventedTotal = P103UICounterStore.value(for: P103UICounterStore.identityScramblePreventedTotal)
    private(set) var autoscrollInspectionProtectedTotal = P103UICounterStore.value(for: P103UICounterStore.autoscrollInspectionProtectedTotal)

    func recordLanesRendered(count: Int) {
        guard count > 0 else { return }
        lanesRenderedTotal += count; P103UICounterStore.increment(P103UICounterStore.lanesRenderedTotal, by: count)
    }
    func recordIdentityScramblePrevented() {
        identityScramblePreventedTotal += 1; P103UICounterStore.increment(P103UICounterStore.identityScramblePreventedTotal)
    }
    func recordAutoscrollInspectionProtected() {
        autoscrollInspectionProtectedTotal += 1; P103UICounterStore.increment(P103UICounterStore.autoscrollInspectionProtectedTotal)
    }
    func recordAutoscrollInspectionProtection(held: Bool = true) { if held { recordAutoscrollInspectionProtected() } }
    func reset() {
        P103UICounterStore.resetAll()
        lanesRenderedTotal = 0; identityScramblePreventedTotal = 0; autoscrollInspectionProtectedTotal = 0
    }
}
