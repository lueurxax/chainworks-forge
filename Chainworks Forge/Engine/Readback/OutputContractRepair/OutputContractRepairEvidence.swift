import Foundation

// P079: Contract-Aware Output Repair and Provider Fallback (output_contract_repair.v1).
// Unknown enum values map to .unknownDiagnostic(rawString) preserving the raw string.

nonisolated private func p079Decode<T>(_ decoder: Decoder, exact: Bool = false, _ map: [String: T], fallback: (String) -> T) throws -> T {
    let raw = try decoder.singleValueContainer().decode(String.self)
    return map[exact ? raw : raw.lowercased()] ?? fallback(raw)
}

nonisolated private func p079Encode(_ rawValue: String, to encoder: Encoder) throws {
    var container = encoder.singleValueContainer()
    try container.encode(rawValue)
}

// MARK: - Top-level status enum (api-contract-r2-001)

nonisolated enum OutputContractRepairStatus: Codable, Sendable, Equatable {
    case notAttempted, inProgress, recovered, blocked, skipped, cancelled, failed
    case unknownDiagnostic(String)

    var rawValue: String {
        switch self {
        case .notAttempted: return "not_attempted"
        case .inProgress: return "in_progress"
        case .recovered: return "recovered"
        case .blocked: return "blocked"
        case .skipped: return "skipped"
        case .cancelled: return "cancelled"
        case .failed: return "failed"
        case .unknownDiagnostic(let raw): return raw
        }
    }

    init(from decoder: Decoder) throws {
        self = try p079Decode(decoder, [
            "not_attempted": .notAttempted, "in_progress": .inProgress, "recovered": .recovered,
            "blocked": .blocked, "skipped": .skipped, "cancelled": .cancelled, "failed": .failed,
        ], fallback: Self.unknownDiagnostic)
    }

    func encode(to encoder: Encoder) throws { try p079Encode(rawValue, to: encoder) }
}

// MARK: - Presentation category (macos-r3-001)

nonisolated enum PresentationCategory: Codable, Sendable, Equatable {
    case informational, recovered, blocked, skipped, failed, cancelled
    case unknownDiagnostic(String)

    var rawValue: String {
        switch self {
        case .informational: return "informational"
        case .recovered: return "recovered"
        case .blocked: return "blocked"
        case .skipped: return "skipped"
        case .failed: return "failed"
        case .cancelled: return "cancelled"
        case .unknownDiagnostic(let raw): return raw
        }
    }

    init(from decoder: Decoder) throws {
        self = try p079Decode(decoder, [
            "informational": .informational, "recovered": .recovered, "blocked": .blocked,
            "skipped": .skipped, "failed": .failed, "cancelled": .cancelled,
        ], fallback: Self.unknownDiagnostic)
    }

    func encode(to encoder: Encoder) throws { try p079Encode(rawValue, to: encoder) }
}

// MARK: - Recommended next action (approved closed vocabulary)

nonisolated enum RecommendedNextAction: Codable, Sendable, Equatable {
    case `continue`, inspectRepairEvidence, configureFallbackPolicy, operatorResolveApproval
    case operatorResolveWorkflowConflict, retryAfterTransportRestored, cancelAcknowledged, manualInvestigation
    case unknownDiagnostic(String)

    var rawValue: String {
        switch self {
        case .continue: return "continue"
        case .inspectRepairEvidence: return "inspect_repair_evidence"
        case .configureFallbackPolicy: return "configure_fallback_policy"
        case .operatorResolveApproval: return "operator_resolve_approval"
        case .operatorResolveWorkflowConflict: return "operator_resolve_workflow_conflict"
        case .retryAfterTransportRestored: return "retry_after_transport_restored"
        case .cancelAcknowledged: return "cancel_acknowledged"
        case .manualInvestigation: return "manual_investigation"
        case .unknownDiagnostic(let raw): return raw
        }
    }

    init(from decoder: Decoder) throws {
        self = try p079Decode(decoder, [
            "continue": .continue, "inspect_repair_evidence": .inspectRepairEvidence,
            "configure_fallback_policy": .configureFallbackPolicy,
            "operator_resolve_approval": .operatorResolveApproval,
            "operator_resolve_workflow_conflict": .operatorResolveWorkflowConflict,
            "retry_after_transport_restored": .retryAfterTransportRestored,
            "cancel_acknowledged": .cancelAcknowledged, "manual_investigation": .manualInvestigation,
        ], fallback: Self.unknownDiagnostic)
    }

    func encode(to encoder: Encoder) throws { try p079Encode(rawValue, to: encoder) }
}

// MARK: - Initial failure classification

nonisolated enum InitialFailureClass: Codable, Sendable, Equatable {
    case noOutputProduced, emptyOutput, missingRequiredOutputs, invalidRequiredOutputs
    case outputContractMismatch, providerModeMismatch
    case unknownDiagnostic(String)

    var rawValue: String {
        switch self {
        case .noOutputProduced: return "no_output_produced"
        case .emptyOutput: return "empty_output"
        case .missingRequiredOutputs: return "missing_required_outputs"
        case .invalidRequiredOutputs: return "invalid_required_outputs"
        case .outputContractMismatch: return "output_contract_mismatch"
        case .providerModeMismatch: return "provider_mode_mismatch"
        case .unknownDiagnostic(let raw): return raw
        }
    }

    init(from decoder: Decoder) throws {
        self = try p079Decode(decoder, [
            "no_output_produced": .noOutputProduced, "empty_output": .emptyOutput,
            "missing_required_outputs": .missingRequiredOutputs,
            "invalid_required_outputs": .invalidRequiredOutputs,
            "output_contract_mismatch": .outputContractMismatch,
            "provider_mode_mismatch": .providerModeMismatch,
        ], fallback: Self.unknownDiagnostic)
    }

    func encode(to encoder: Encoder) throws { try p079Encode(rawValue, to: encoder) }
}

// MARK: - Adapter and provider family

nonisolated enum OutputContractAdapterFamily: Codable, Sendable, Equatable {
    case codex, claude, junie, auggie, antigravity, fixture
    case unknownDiagnostic(String)

    var rawValue: String {
        switch self {
        case .codex: return "codex"
        case .claude: return "claude"
        case .junie: return "junie"
        case .auggie: return "auggie"
        case .antigravity: return "antigravity"
        case .fixture: return "fixture"
        case .unknownDiagnostic(let raw): return raw
        }
    }

    init(from decoder: Decoder) throws {
        self = try p079Decode(decoder, exact: true, [
            "codex": .codex, "claude": .claude, "junie": .junie,
            "auggie": .auggie, "antigravity": .antigravity, "fixture": .fixture,
        ], fallback: Self.unknownDiagnostic)
    }

    func encode(to encoder: Encoder) throws { try p079Encode(rawValue, to: encoder) }
}

nonisolated enum OutputContractProviderFamily: Codable, Sendable, Equatable {
    case codex, claude, junie, auggie, antigravity, fixture
    case unknownDiagnostic(String)

    var rawValue: String {
        switch self {
        case .codex: return "codex"
        case .claude: return "claude"
        case .junie: return "junie"
        case .auggie: return "auggie"
        case .antigravity: return "antigravity"
        case .fixture: return "fixture"
        case .unknownDiagnostic(let raw): return raw
        }
    }

    init(from decoder: Decoder) throws {
        self = try p079Decode(decoder, exact: true, [
            "codex": .codex, "claude": .claude, "junie": .junie,
            "auggie": .auggie, "antigravity": .antigravity, "fixture": .fixture,
        ], fallback: Self.unknownDiagnostic)
    }

    func encode(to encoder: Encoder) throws { try p079Encode(rawValue, to: encoder) }
}

// MARK: - Lease, Budget, Required Output Binding

nonisolated enum LeaseState: Codable, Sendable, Equatable {
    case reserved, promptSent, settled
    case unknownDiagnostic(String)

    var rawValue: String {
        switch self {
        case .reserved: return "reserved"
        case .promptSent: return "prompt_sent"
        case .settled: return "settled"
        case .unknownDiagnostic(let raw): return raw
        }
    }

    init(from decoder: Decoder) throws {
        self = try p079Decode(decoder, ["reserved": .reserved, "prompt_sent": .promptSent, "settled": .settled], fallback: Self.unknownDiagnostic)
    }

    func encode(to encoder: Encoder) throws { try p079Encode(rawValue, to: encoder) }
}

nonisolated struct OutputContractLease: Codable, Sendable, Equatable {
    let key: String, kind: String, state: LeaseState
    let settledResult: String?, reclamationReason: String?, ownerPrincipalId: String
    let acquiredAt: String, expiresAt: String, leaseSeconds: Int

    enum CodingKeys: String, CodingKey {
        case key, kind, state
        case settledResult = "settled_result", reclamationReason = "reclamation_reason"
        case ownerPrincipalId = "owner_principal_id", acquiredAt = "acquired_at"
        case expiresAt = "expires_at", leaseSeconds = "lease_seconds"
    }
}

nonisolated struct OutputContractBudget: Codable, Sendable, Equatable {
    let repairConsumed: Bool, fallbackConsumed: Bool
    let repairMaxPerInvocation: Int?, fallbackMaxPerInvocation: Int?

    enum CodingKeys: String, CodingKey {
        case repairConsumed = "repair_consumed", fallbackConsumed = "fallback_consumed"
        case repairMaxPerInvocation = "repair_max_per_invocation", fallbackMaxPerInvocation = "fallback_max_per_invocation"
    }
}

nonisolated struct RequiredOutputBinding: Codable, Sendable, Equatable {
    let name: String, contractId: String, canonicalPath: String

    enum CodingKeys: String, CodingKey {
        case name, contractId = "contract_id", canonicalPath = "canonical_path"
    }
}

// MARK: - Same-session repair

nonisolated enum SameSessionRepairResult: Codable, Sendable, Equatable {
    case notNeeded, accepted, rejectedInvalid, unavailable, skippedIneligible
    case failedTransport, budgetExhausted, deadlineExceeded, cancelled, supersededIgnored
    case unknownDiagnostic(String)

    var rawValue: String {
        switch self {
        case .notNeeded: return "not_needed"
        case .accepted: return "accepted"
        case .rejectedInvalid: return "rejected_invalid"
        case .unavailable: return "unavailable"
        case .skippedIneligible: return "skipped_ineligible"
        case .failedTransport: return "failed_transport"
        case .budgetExhausted: return "budget_exhausted"
        case .deadlineExceeded: return "deadline_exceeded"
        case .cancelled: return "cancelled"
        case .supersededIgnored: return "superseded_ignored"
        case .unknownDiagnostic(let raw): return raw
        }
    }

    init(from decoder: Decoder) throws {
        self = try p079Decode(decoder, [
            "not_needed": .notNeeded, "accepted": .accepted, "rejected_invalid": .rejectedInvalid,
            "unavailable": .unavailable, "skipped_ineligible": .skippedIneligible,
            "failed_transport": .failedTransport, "budget_exhausted": .budgetExhausted,
            "deadline_exceeded": .deadlineExceeded, "cancelled": .cancelled,
            "superseded_ignored": .supersededIgnored,
        ], fallback: Self.unknownDiagnostic)
    }

    func encode(to encoder: Encoder) throws { try p079Encode(rawValue, to: encoder) }
}

nonisolated struct OutputContractRepairAttempt: Codable, Sendable, Equatable {
    let result: SameSessionRepairResult, turnCount: Int
    let deadlineSeconds: Int?, reason: String?, repairAttemptId: String?

    enum CodingKeys: String, CodingKey {
        case result, reason
        case turnCount = "turn_count", deadlineSeconds = "deadline_seconds", repairAttemptId = "repair_attempt_id"
    }
}

// MARK: - Transcript recovery

nonisolated enum TranscriptRecoveryResult: Codable, Sendable, Equatable {
    case notNeeded, accepted, rejectedInvalid, skippedIneligible, failedTransport, cancelled, unavailable
    case unknownDiagnostic(String)

    var rawValue: String {
        switch self {
        case .notNeeded: return "not_needed"
        case .accepted: return "accepted"
        case .rejectedInvalid: return "rejected_invalid"
        case .skippedIneligible: return "skipped_ineligible"
        case .failedTransport: return "failed_transport"
        case .cancelled: return "cancelled"
        case .unavailable: return "unavailable"
        case .unknownDiagnostic(let raw): return raw
        }
    }

    init(from decoder: Decoder) throws {
        self = try p079Decode(decoder, [
            "not_needed": .notNeeded, "accepted": .accepted, "rejected_invalid": .rejectedInvalid,
            "skipped_ineligible": .skippedIneligible, "failed_transport": .failedTransport,
            "cancelled": .cancelled, "unavailable": .unavailable,
        ], fallback: Self.unknownDiagnostic)
    }

    func encode(to encoder: Encoder) throws { try p079Encode(rawValue, to: encoder) }
}

nonisolated struct OutputContractTranscriptRecovery: Codable, Sendable, Equatable {
    let result: TranscriptRecoveryResult, resultSubtype: String?, recoverySource: String?
    let bytesExamined: Int?, maxRecoveryPayloadBytes: Int, maxJsonDepth: Int
    let maxChunksExamined: Int, recoveryParserVersion: String

    enum CodingKeys: String, CodingKey {
        case result
        case resultSubtype = "result_subtype", recoverySource = "recovery_source"
        case bytesExamined = "bytes_examined", maxRecoveryPayloadBytes = "max_recovery_payload_bytes"
        case maxJsonDepth = "max_json_depth", maxChunksExamined = "max_chunks_examined"
        case recoveryParserVersion = "recovery_parser_version"
    }
}

// MARK: - Provider fallback

nonisolated enum ProviderFallbackResult: Codable, Sendable, Equatable {
    case notNeeded, scheduled, accepted, rejectedInvalid, unavailable, skippedIneligible
    case failedTransport, deadlineExceeded, cancelled, budgetExhausted, leaseContended, supersededIgnored
    case unknownDiagnostic(String)

    var rawValue: String {
        switch self {
        case .notNeeded: return "not_needed"
        case .scheduled: return "scheduled"
        case .accepted: return "accepted"
        case .rejectedInvalid: return "rejected_invalid"
        case .unavailable: return "unavailable"
        case .skippedIneligible: return "skipped_ineligible"
        case .failedTransport: return "failed_transport"
        case .deadlineExceeded: return "deadline_exceeded"
        case .cancelled: return "cancelled"
        case .budgetExhausted: return "budget_exhausted"
        case .leaseContended: return "lease_contended"
        case .supersededIgnored: return "superseded_ignored"
        case .unknownDiagnostic(let raw): return raw
        }
    }

    init(from decoder: Decoder) throws {
        self = try p079Decode(decoder, [
            "not_needed": .notNeeded, "scheduled": .scheduled, "accepted": .accepted,
            "rejected_invalid": .rejectedInvalid, "unavailable": .unavailable,
            "skipped_ineligible": .skippedIneligible, "failed_transport": .failedTransport,
            "deadline_exceeded": .deadlineExceeded, "cancelled": .cancelled,
            "budget_exhausted": .budgetExhausted, "lease_contended": .leaseContended,
            "superseded_ignored": .supersededIgnored,
        ], fallback: Self.unknownDiagnostic)
    }

    func encode(to encoder: Encoder) throws { try p079Encode(rawValue, to: encoder) }
}

nonisolated struct OutputContractProviderFallback: Codable, Sendable, Equatable {
    let result: ProviderFallbackResult
    let fallbackProfile: String?, fallbackAgentExecutionId: String?, parentFailedAgentExecutionId: String?
    let fallbackPacketHash: String?, fallbackPrincipalId: String?, fallbackPrincipalCapabilityHash: String?
    let deadlineSeconds: Int?

    enum CodingKeys: String, CodingKey {
        case result
        case fallbackProfile = "fallback_profile", fallbackAgentExecutionId = "fallback_agent_execution_id"
        case parentFailedAgentExecutionId = "parent_failed_agent_execution_id"
        case fallbackPacketHash = "fallback_packet_hash", fallbackPrincipalId = "fallback_principal_id"
        case fallbackPrincipalCapabilityHash = "fallback_principal_capability_hash"
        case deadlineSeconds = "deadline_seconds"
    }
}

// MARK: - Provider plan evidence & Permission decisions

nonisolated struct OutputContractPlanEvidence: Codable, Sendable, Equatable {
    let paths: [String], redactionsApplied: [String], truncatedAtCap: Bool, acceptedAsOutput: Bool

    enum CodingKeys: String, CodingKey {
        case paths
        case redactionsApplied = "redactions_applied", truncatedAtCap = "truncated_at_cap"
        case acceptedAsOutput = "accepted_as_output"
    }
}

nonisolated enum PermissionDecisionValue: Codable, Sendable, Equatable {
    case allowed, denied
    case unknownDiagnostic(String)

    var rawValue: String {
        switch self {
        case .allowed: return "allowed"
        case .denied: return "denied"
        case .unknownDiagnostic(let raw): return raw
        }
    }

    init(from decoder: Decoder) throws {
        self = try p079Decode(decoder, ["allowed": .allowed, "denied": .denied], fallback: Self.unknownDiagnostic)
    }

    func encode(to encoder: Encoder) throws { try p079Encode(rawValue, to: encoder) }
}

nonisolated struct OutputContractPermissionDecision: Codable, Sendable, Equatable {
    let method: String, resourceKind: String, decision: PermissionDecisionValue, reason: String

    enum CodingKeys: String, CodingKey {
        case method, resourceKind = "resource_kind", decision, reason
    }
}

// MARK: - Top-level evidence record

nonisolated struct OutputContractRepairEvidence: Codable, Sendable, Equatable, Identifiable {
    let schemaVersion: String, repairAttemptId: String, runId: String
    let stageExecutionId: String, agentExecutionId: String, sessionGenerationId: String
    let role: String, providerFamily: OutputContractProviderFamily, adapterFamily: OutputContractAdapterFamily
    let requiredOutputMode: String, initialFailureClass: InitialFailureClass, initialFailureSubtype: String?
    let status: OutputContractRepairStatus, presentationCategory: PresentationCategory
    let recommendedNextAction: RecommendedNextAction?, requiredOutputs: [RequiredOutputBinding]
    let sameSessionRepair: OutputContractRepairAttempt?, transcriptRecovery: OutputContractTranscriptRecovery?
    let providerFallback: OutputContractProviderFallback?, providerPlanEvidence: OutputContractPlanEvidence?
    let permissionDecisions: [OutputContractPermissionDecision], budget: OutputContractBudget?, lease: OutputContractLease?
    let policyFeatureFlags: [String], repairPromptTemplateVersion: String?, recoveryParserVersion: String?
    let finalOutputSettlement: String?, evidenceArtifactPath: String?, evidenceVersion: Int
    let projectionIntegrity: String, projectionStaleSince: String?, recordedAt: String?
    let createdAt: String, updatedAt: String

    /// Stable SwiftUI row identity: (repairAttemptId, agentExecutionId); evidenceVersion excluded.
    nonisolated var id: String { "\(repairAttemptId):\(agentExecutionId)" }

    enum CodingKeys: String, CodingKey {
        case role, status, budget, lease
        case schemaVersion = "schema_version", repairAttemptId = "repair_attempt_id", runId = "run_id"
        case stageExecutionId = "stage_execution_id", agentExecutionId = "agent_execution_id"
        case sessionGenerationId = "session_generation_id", providerFamily = "provider_family"
        case adapterFamily = "adapter_family", requiredOutputMode = "required_output_mode"
        case initialFailureClass = "initial_failure_class", initialFailureSubtype = "initial_failure_subtype"
        case presentationCategory = "presentation_category", recommendedNextAction = "recommended_next_action"
        case requiredOutputs = "required_outputs", sameSessionRepair = "same_session_repair"
        case transcriptRecovery = "transcript_recovery", providerFallback = "provider_fallback"
        case providerPlanEvidence = "provider_plan_evidence", permissionDecisions = "permission_decisions"
        case policyFeatureFlags = "policy_feature_flags", repairPromptTemplateVersion = "repair_prompt_template_version"
        case recoveryParserVersion = "recovery_parser_version", finalOutputSettlement = "final_output_settlement"
        case evidenceArtifactPath = "evidence_artifact_path", evidenceVersion = "evidence_version"
        case projectionIntegrity = "projection_integrity", projectionStaleSince = "projection_stale_since"
        case recordedAt = "recorded_at", createdAt = "created_at", updatedAt = "updated_at"
    }
}

extension OutputContractRepairStatus {
    nonisolated var presentationCategory: PresentationCategory {
        switch self {
        case .notAttempted, .inProgress: return .informational
        case .recovered: return .recovered
        case .blocked: return .blocked
        case .skipped: return .skipped
        case .cancelled: return .cancelled
        case .failed: return .failed
        case .unknownDiagnostic(let raw): return .unknownDiagnostic(raw)
        }
    }
}

extension KeyedDecodingContainer {
    func decodeOutputContractRepairEvidenceIfPresent(forKey key: Key) throws -> OutputContractRepairEvidence? {
        guard contains(key), !(try decodeNil(forKey: key)) else { return nil }
        return try decode(OutputContractRepairEvidence.self, forKey: key)
    }
}
