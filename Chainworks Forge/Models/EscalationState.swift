import Foundation

struct EscalationExecutionMetaDTO: Codable, Sendable, Equatable {
    let agentExecutionId: String
    private(set) var escalationLedgerId: String?
    let tierId, tierKindRaw: String
    let tierAttemptIndex: Int
    private(set) var triggerRaw, digestVersion: String?
    private(set) var capacityProbeCounter: Int?
    private(set) var createdAt, updatedAt: String?
}

struct EscalationChainStateDTO: Codable, Sendable, Equatable {
    let id, runId, stageId, agentId, policyId, policyHash, statusRaw: String
    let currentTierId, currentTierKindRaw: String?
    let chainAttemptIndex: Int
    let triggerRaw, pauseReasonRaw, operatorActionHint, runbookAnchor: String?
    private(set) var waitingRetryAfterUntil, traceUnavailableReasonRaw, escalationTraceJSONRedacted: String?
    private(set) var policyDriftState, externalAcknowledgementRef, featureFlagState: String?
    let createdAt, updatedAt: String
    private(set) var executionMetas: [EscalationExecutionMetaDTO]?
    private(set) var executionMetasTruncated: Bool?

    enum CodingKeys: String, CodingKey {
        case id, runId, stageId, agentId, policyId, policyHash, statusRaw, currentTierId, currentTierKindRaw
        case chainAttemptIndex, triggerRaw, pauseReasonRaw, operatorActionHint, runbookAnchor
        case waitingRetryAfterUntil, traceUnavailableReasonRaw
        case escalationTraceJSONRedacted = "escalationTraceJsonRedacted"
        case policyDriftState, externalAcknowledgementRef, featureFlagState, createdAt, updatedAt
        case executionMetas, executionMetasTruncated
    }
}

enum EscalationReadPipelineState: String, Sendable, Equatable {
    case unavailable, subscribing, ready, stale, transportDisconnected, decodeFailed
}

enum EscalationPauseReasonCode: String, Sendable, CaseIterable {
    case escalationPolicyUnknownBackendProfile = "escalation_policy_unknown_backend_profile"
    case escalationPolicyAmbiguousAtCompile = "escalation_policy_ambiguous_at_compile"
    case escalationPolicyUnsafeForSideEffectStage = "escalation_policy_unsafe_for_side_effect_stage"
    case escalationPolicyDisabled = "escalation_policy_disabled"
    case escalationKillSwitchEngaged = "escalation_kill_switch_engaged"
    case escalationChainExhausted = "escalation_chain_exhausted"
    case capacityProbeFailed = "capacity_probe_failed"
    case providerSessionForceDetached = "provider_session_force_detached"
    case escalationRecoveryInconsistent = "escalation_recovery_inconsistent"
    case escalationRepeatedDigestNoProgress = "escalation_repeated_digest_no_progress"
    case escalationDeadlineElapsed = "escalation_deadline_elapsed"
    case humanTierDeadlineElapsed = "human_tier_deadline_elapsed"
    case escalationPolicyDrift = "escalation_policy_drift"
}

enum EscalationTierKindCode: String, Sendable, CaseIterable {
    case sameBackendRetry = "same_backend_retry"
    case backendProfile = "backend_profile"
    case leadMediation = "lead_mediation"
    case pause
}

struct EscalationSnapshot: Sendable, Equatable {
    let runId: String
    let activeChains: [EscalationChainStateDTO]
    let pauseReasonRaw: String?
    let readPipelineState: EscalationReadPipelineState
    let isKillSwitchEngaged, isPolicyDrift, hasActiveEscalation: Bool
    let pausedChainCount: Int

    nonisolated var requiresAttention: Bool {
        pausedChainCount > 0 || isPolicyDrift || isKillSwitchEngaged || hasActiveEscalation
    }

    static let empty = EscalationSnapshot(
        runId: "", activeChains: [], pauseReasonRaw: nil, readPipelineState: .unavailable,
        isKillSwitchEngaged: false, isPolicyDrift: false, hasActiveEscalation: false, pausedChainCount: 0
    )

    nonisolated static func build(
        runId: String,
        chains: [EscalationChainStateDTO],
        readPipelineState: EscalationReadPipelineState = .ready
    ) -> EscalationSnapshot {
        let paused = chains.filter { $0.statusRaw == "paused" || $0.statusRaw == "exhausted" }
        return EscalationSnapshot(
            runId: runId,
            activeChains: chains,
            pauseReasonRaw: paused.first?.pauseReasonRaw,
            readPipelineState: readPipelineState,
            isKillSwitchEngaged: chains.contains { $0.pauseReasonRaw == EscalationPauseReasonCode.escalationKillSwitchEngaged.rawValue },
            isPolicyDrift: chains.contains { $0.pauseReasonRaw == EscalationPauseReasonCode.escalationPolicyDrift.rawValue },
            hasActiveEscalation: chains.contains { $0.triggerRaw != nil || $0.statusRaw != "active" },
            pausedChainCount: paused.count
        )
    }
}
