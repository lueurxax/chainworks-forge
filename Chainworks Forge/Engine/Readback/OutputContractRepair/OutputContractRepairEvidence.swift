import Foundation

// P079: Contract-Aware Output Repair and Provider Fallback (output_contract_repair.v1).
// Unknown enum values map to .unknownDiagnostic(rawString) preserving the raw string.

nonisolated protocol P079RawStringCodable: Codable, Sendable, Equatable {
    static var cases: [(String, Self)] { get }
    static var exactMatch: Bool { get }
    static func unknownDiagnostic(_ raw: String) -> Self
    var unknownRawValue: String? { get }
}

extension P079RawStringCodable {
    nonisolated static var exactMatch: Bool { false }
    nonisolated var rawValue: String { unknownRawValue ?? Self.cases.first { $0.1 == self }!.0 }

    nonisolated init(from decoder: Decoder) throws {
        let raw = try decoder.singleValueContainer().decode(String.self)
        let key = Self.exactMatch ? raw : raw.lowercased()
        self = Self.cases.first { $0.0 == key }?.1 ?? Self.unknownDiagnostic(raw)
    }

    nonisolated func encode(to encoder: Encoder) throws {
        var container = encoder.singleValueContainer()
        try container.encode(rawValue)
    }
}

// MARK: - Top-level status & presentation enums (api-contract-r2-001, macos-r3-001)

nonisolated enum OutputContractRepairStatus: P079RawStringCodable {
    case notAttempted, inProgress, recovered, blocked, skipped, cancelled, failed
    case unknownDiagnostic(String)
    static let cases: [(String, Self)] = [
        ("not_attempted", .notAttempted), ("in_progress", .inProgress), ("recovered", .recovered),
        ("blocked", .blocked), ("skipped", .skipped), ("cancelled", .cancelled), ("failed", .failed),
    ]
    var unknownRawValue: String? { if case .unknownDiagnostic(let raw) = self { return raw }; return nil }
}

nonisolated enum PresentationCategory: P079RawStringCodable {
    case informational, recovered, blocked, skipped, failed, cancelled
    case unknownDiagnostic(String)
    static let cases: [(String, Self)] = [
        ("informational", .informational), ("recovered", .recovered), ("blocked", .blocked),
        ("skipped", .skipped), ("failed", .failed), ("cancelled", .cancelled),
    ]
    var unknownRawValue: String? { if case .unknownDiagnostic(let raw) = self { return raw }; return nil }
}

nonisolated enum RecommendedNextAction: P079RawStringCodable {
    case `continue`, inspectRepairEvidence, configureFallbackPolicy, operatorResolveApproval
    case operatorResolveWorkflowConflict, retryAfterTransportRestored, cancelAcknowledged, manualInvestigation
    case unknownDiagnostic(String)
    static let cases: [(String, Self)] = [
        ("continue", .continue), ("inspect_repair_evidence", .inspectRepairEvidence),
        ("configure_fallback_policy", .configureFallbackPolicy), ("operator_resolve_approval", .operatorResolveApproval),
        ("operator_resolve_workflow_conflict", .operatorResolveWorkflowConflict),
        ("retry_after_transport_restored", .retryAfterTransportRestored),
        ("cancel_acknowledged", .cancelAcknowledged), ("manual_investigation", .manualInvestigation),
    ]
    var unknownRawValue: String? { if case .unknownDiagnostic(let raw) = self { return raw }; return nil }
}

nonisolated enum InitialFailureClass: P079RawStringCodable {
    case noOutputProduced, emptyOutput, missingRequiredOutputs, invalidRequiredOutputs
    case outputContractMismatch, providerModeMismatch
    case unknownDiagnostic(String)
    static let cases: [(String, Self)] = [
        ("no_output_produced", .noOutputProduced), ("empty_output", .emptyOutput),
        ("missing_required_outputs", .missingRequiredOutputs), ("invalid_required_outputs", .invalidRequiredOutputs),
        ("output_contract_mismatch", .outputContractMismatch), ("provider_mode_mismatch", .providerModeMismatch),
    ]
    var unknownRawValue: String? { if case .unknownDiagnostic(let raw) = self { return raw }; return nil }
}

// MARK: - Adapter and provider family

nonisolated enum OutputContractAdapterFamily: P079RawStringCodable {
    case codex, claude, junie, auggie, antigravity, fixture
    case unknownDiagnostic(String)
    static let exactMatch = true
    static let cases: [(String, Self)] = [
        ("codex", .codex), ("claude", .claude), ("junie", .junie),
        ("auggie", .auggie), ("antigravity", .antigravity), ("fixture", .fixture),
    ]
    var unknownRawValue: String? { if case .unknownDiagnostic(let raw) = self { return raw }; return nil }
}

nonisolated enum OutputContractProviderFamily: P079RawStringCodable {
    case codex, claude, junie, auggie, antigravity, fixture
    case unknownDiagnostic(String)
    static let exactMatch = true
    static let cases: [(String, Self)] = [
        ("codex", .codex), ("claude", .claude), ("junie", .junie),
        ("auggie", .auggie), ("antigravity", .antigravity), ("fixture", .fixture),
    ]
    var unknownRawValue: String? { if case .unknownDiagnostic(let raw) = self { return raw }; return nil }
}

// MARK: - Lease, Budget, Required Output Binding

nonisolated enum LeaseState: P079RawStringCodable {
    case reserved, promptSent, settled
    case unknownDiagnostic(String)
    static let cases: [(String, Self)] = [("reserved", .reserved), ("prompt_sent", .promptSent), ("settled", .settled)]
    var unknownRawValue: String? { if case .unknownDiagnostic(let raw) = self { return raw }; return nil }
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
    enum CodingKeys: String, CodingKey { case name, contractId = "contract_id", canonicalPath = "canonical_path" }
}

// MARK: - Same-session repair, Transcript recovery, Provider fallback

nonisolated enum SameSessionRepairResult: P079RawStringCodable {
    case notNeeded, accepted, rejectedInvalid, unavailable, skippedIneligible
    case failedTransport, budgetExhausted, deadlineExceeded, cancelled, supersededIgnored
    case unknownDiagnostic(String)
    static let cases: [(String, Self)] = [
        ("not_needed", .notNeeded), ("accepted", .accepted), ("rejected_invalid", .rejectedInvalid),
        ("unavailable", .unavailable), ("skipped_ineligible", .skippedIneligible),
        ("failed_transport", .failedTransport), ("budget_exhausted", .budgetExhausted),
        ("deadline_exceeded", .deadlineExceeded), ("cancelled", .cancelled), ("superseded_ignored", .supersededIgnored),
    ]
    var unknownRawValue: String? { if case .unknownDiagnostic(let raw) = self { return raw }; return nil }
}

nonisolated struct OutputContractRepairAttempt: Codable, Sendable, Equatable {
    let result: SameSessionRepairResult, turnCount: Int
    let deadlineSeconds: Int?, reason: String?, repairAttemptId: String?
    enum CodingKeys: String, CodingKey {
        case result, reason
        case turnCount = "turn_count", deadlineSeconds = "deadline_seconds", repairAttemptId = "repair_attempt_id"
    }
}

nonisolated enum TranscriptRecoveryResult: P079RawStringCodable {
    case notNeeded, accepted, rejectedInvalid, skippedIneligible, failedTransport, cancelled, unavailable
    case unknownDiagnostic(String)
    static let cases: [(String, Self)] = [
        ("not_needed", .notNeeded), ("accepted", .accepted), ("rejected_invalid", .rejectedInvalid),
        ("skipped_ineligible", .skippedIneligible), ("failed_transport", .failedTransport),
        ("cancelled", .cancelled), ("unavailable", .unavailable),
    ]
    var unknownRawValue: String? { if case .unknownDiagnostic(let raw) = self { return raw }; return nil }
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

nonisolated enum ProviderFallbackResult: P079RawStringCodable {
    case notNeeded, scheduled, accepted, rejectedInvalid, unavailable, skippedIneligible
    case failedTransport, deadlineExceeded, cancelled, budgetExhausted, leaseContended, supersededIgnored
    case unknownDiagnostic(String)
    static let cases: [(String, Self)] = [
        ("not_needed", .notNeeded), ("scheduled", .scheduled), ("accepted", .accepted),
        ("rejected_invalid", .rejectedInvalid), ("unavailable", .unavailable),
        ("skipped_ineligible", .skippedIneligible), ("failed_transport", .failedTransport),
        ("deadline_exceeded", .deadlineExceeded), ("cancelled", .cancelled),
        ("budget_exhausted", .budgetExhausted), ("lease_contended", .leaseContended),
        ("superseded_ignored", .supersededIgnored),
    ]
    var unknownRawValue: String? { if case .unknownDiagnostic(let raw) = self { return raw }; return nil }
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

nonisolated enum PermissionDecisionValue: P079RawStringCodable {
    case allowed, denied
    case unknownDiagnostic(String)
    static let cases: [(String, Self)] = [("allowed", .allowed), ("denied", .denied)]
    var unknownRawValue: String? { if case .unknownDiagnostic(let raw) = self { return raw }; return nil }
}

nonisolated struct OutputContractPermissionDecision: Codable, Sendable, Equatable {
    let method: String, resourceKind: String, decision: PermissionDecisionValue, reason: String
    enum CodingKeys: String, CodingKey { case method, resourceKind = "resource_kind", decision, reason }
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
        case .notAttempted, .inProgress: .informational
        case .recovered: .recovered
        case .blocked: .blocked
        case .skipped: .skipped
        case .cancelled: .cancelled
        case .failed: .failed
        case .unknownDiagnostic(let raw): .unknownDiagnostic(raw)
        }
    }
}

extension KeyedDecodingContainer {
    func decodeOutputContractRepairEvidenceIfPresent(forKey key: Key) throws -> OutputContractRepairEvidence? {
        guard contains(key), !(try decodeNil(forKey: key)) else { return nil }
        return try decode(OutputContractRepairEvidence.self, forKey: key)
    }
}
