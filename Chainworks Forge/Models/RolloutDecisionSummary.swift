import Foundation

struct RolloutDecisionSummary: Codable, Equatable, Sendable {
    let schemaVersion: String
    let authoritativeRecordID, runID, proposalID, proposalRevisionID: String?
    let status, backendDecision: String
    let failureReasons: [String]
    let waiverState: String
    let waiverExpiresAt: String?
    let enforcementMode: String
    let enforcementModeReason: String?
    let holdConditions: [String]
    let rollbackDisposition: RollbackDisposition
    let enabledState: String
    let disabledReasonCode, actionID: String?
    let operatorMessage, sourceLane, projectionIntegrity: String
    let cutoverPolicyRevision: String?
    let diagnosticRedaction: String
    let nextSteps: [String]
    let updatedAt: String?

    struct RollbackDisposition: Codable, Equatable, Sendable {
        let mode, dataLossRisk: String
        let steps: [String]

        enum CodingKeys: String, CodingKey {
            case mode, steps
            case dataLossRisk = "data_loss_risk"
        }

        enum GraphQLCodingKeys: String, CodingKey {
            case mode, dataLossRisk, steps
        }
    }

    enum CodingKeys: String, CodingKey {
        case status
        case schemaVersion = "schema_version", authoritativeRecordID = "authoritative_record_id"
        case runID = "run_id", proposalID = "proposal_id", proposalRevisionID = "proposal_revision_id"
        case backendDecision = "backend_decision", failureReasons = "failure_reasons"
        case waiverState = "waiver_state", waiverExpiresAt = "waiver_expires_at"
        case enforcementMode = "enforcement_mode", enforcementModeReason = "enforcement_mode_reason"
        case holdConditions = "hold_conditions", rollbackDisposition = "rollback_disposition"
        case enabledState = "enabled_state", disabledReasonCode = "disabled_reason_code"
        case actionID = "action_id", operatorMessage = "operator_message"
        case sourceLane = "source_lane", projectionIntegrity = "projection_integrity"
        case cutoverPolicyRevision = "cutover_policy_revision", diagnosticRedaction = "diagnostic_redaction"
        case nextSteps = "next_steps", updatedAt = "updated_at"
    }

    enum GraphQLCodingKeys: String, CodingKey {
        case schemaVersion, status, backendDecision, failureReasons, waiverState, waiverExpiresAt
        case enforcementMode, enforcementModeReason, holdConditions, rollbackDisposition
        case enabledState, disabledReasonCode, operatorMessage, sourceLane, projectionIntegrity
        case cutoverPolicyRevision, diagnosticRedaction, nextSteps, updatedAt
        case authoritativeRecordID = "authoritativeRecordId", runID = "runId", proposalID = "proposalId"
        case proposalRevisionID = "proposalRevisionId", actionID = "actionId"
    }
}

extension RolloutDecisionSummary {
    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: P031FlexibleCodingKey.self)
        let isSnake = c.contains(P031FlexibleCodingKey("schema_version"))
        func k(_ snake: String, _ camel: String) -> P031FlexibleCodingKey { P031FlexibleCodingKey(isSnake ? snake : camel) }

        schemaVersion = try c.decode(String.self, forKey: k("schema_version", "schemaVersion"))
        authoritativeRecordID = try c.decodeIfPresent(String.self, forKey: k("authoritative_record_id", "authoritativeRecordId"))
        runID = try c.decodeIfPresent(String.self, forKey: k("run_id", "runId"))
        proposalID = try c.decodeIfPresent(String.self, forKey: k("proposal_id", "proposalId"))
        proposalRevisionID = try c.decodeIfPresent(String.self, forKey: k("proposal_revision_id", "proposalRevisionId"))
        status = try c.decode(String.self, forKey: P031FlexibleCodingKey("status"))
        backendDecision = try c.decode(String.self, forKey: k("backend_decision", "backendDecision"))
        failureReasons = try c.decode([String].self, forKey: k("failure_reasons", "failureReasons"))
        waiverState = try c.decode(String.self, forKey: k("waiver_state", "waiverState"))
        waiverExpiresAt = try c.decodeIfPresent(String.self, forKey: k("waiver_expires_at", "waiverExpiresAt"))
        enforcementMode = try c.decode(String.self, forKey: k("enforcement_mode", "enforcementMode"))
        enforcementModeReason = try c.decodeIfPresent(String.self, forKey: k("enforcement_mode_reason", "enforcementModeReason"))
        holdConditions = try c.decode([String].self, forKey: k("hold_conditions", "holdConditions"))
        rollbackDisposition = try c.decode(RollbackDisposition.self, forKey: k("rollback_disposition", "rollbackDisposition"))
        enabledState = try c.decode(String.self, forKey: k("enabled_state", "enabledState"))
        disabledReasonCode = try c.decodeIfPresent(String.self, forKey: k("disabled_reason_code", "disabledReasonCode"))
        actionID = try c.decodeIfPresent(String.self, forKey: k("action_id", "actionId"))
        operatorMessage = try c.decode(String.self, forKey: k("operator_message", "operatorMessage"))
        sourceLane = try c.decode(String.self, forKey: k("source_lane", "sourceLane"))
        projectionIntegrity = try c.decode(String.self, forKey: k("projection_integrity", "projectionIntegrity"))
        cutoverPolicyRevision = try c.decodeIfPresent(String.self, forKey: k("cutover_policy_revision", "cutoverPolicyRevision"))
        diagnosticRedaction = try c.decode(String.self, forKey: k("diagnostic_redaction", "diagnosticRedaction"))
        nextSteps = try c.decode([String].self, forKey: k("next_steps", "nextSteps"))
        updatedAt = try c.decodeIfPresent(String.self, forKey: k("updated_at", "updatedAt"))
    }
}

extension RolloutDecisionSummary.RollbackDisposition {
    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: P031FlexibleCodingKey.self)
        mode = try c.decode(String.self, forKey: P031FlexibleCodingKey("mode"))
        dataLossRisk = try c.decodeFlexible(String.self, keys: ["data_loss_risk", "dataLossRisk"])
        steps = try c.decodeIfPresent([String].self, forKey: P031FlexibleCodingKey("steps")) ?? []
    }
}

extension KeyedDecodingContainer {
    /// Before its first rollout check, a run reports only how it carries artifacts.
    /// That readback has no schema version and holds no decision to show.
    func decodeRolloutDecisionIfRecorded(forKey key: Key) throws -> RolloutDecisionSummary? {
        guard contains(key), try !decodeNil(forKey: key) else { return nil }
        let readback = try nestedContainer(keyedBy: P031FlexibleCodingKey.self, forKey: key)
        guard ["schema_version", "schemaVersion"].contains(where: { readback.contains(.init($0)) }) else { return nil }
        return try decode(RolloutDecisionSummary.self, forKey: key)
    }
}
