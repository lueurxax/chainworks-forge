use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::ids::{AgentExecutionId, RunId};

crate::enum_text::impl_text_codec! {
    /// Stable tier kind vocabulary for escalation_policy_v1.
    /// Raw strings are authoritative for wire/readback; this enum provides typed helpers.
    #[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum EscalationTierKind {
        SameBackendRetry => "same_backend_retry",
        BackendProfile => "backend_profile",
        LeadMediation => "lead_mediation",
        Pause => "pause",
    }
    parse_error("Unknown EscalationTierKind: ");
}

crate::enum_text::impl_text_codec! {
    /// Stable trigger vocabulary for escalation_policy_v1.
    /// Raw strings are authoritative for wire/readback; unknown values pass through as-is.
    #[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum EscalationTrigger {
        RepeatedSameBlockerDigest => "repeated_same_blocker_digest",
        ContractOutputFailure => "contract_output_failure",
        StaleNoOutput => "stale_no_output",
        ProviderQuotaExhausted => "provider_quota_exhausted",
        TransportFailure => "transport_failure",
        LoopBudgetThreshold => "loop_budget_threshold",
        OperatorForcedReservedRejected => "operator_forced_reserved_rejected",
    }
}

crate::enum_text::impl_text_codec! {
    /// Stable pause reason vocabulary for escalation_policy_v1.
    /// Raw strings are authoritative; this enum provides typed helpers for Phase 0 compile validation.
    #[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum EscalationPauseReason {
        EscalationPolicyUnknownBackendProfile => "escalation_policy_unknown_backend_profile",
        EscalationPolicyAmbiguousAtCompile => "escalation_policy_ambiguous_at_compile",
        EscalationPolicyUnsafeForSideEffectStage => "escalation_policy_unsafe_for_side_effect_stage",
        EscalationPolicyDisabled => "escalation_policy_disabled",
        EscalationKillSwitchEngaged => "escalation_kill_switch_engaged",
        EscalationChainExhausted => "escalation_chain_exhausted",
        CapacityProbeFailed => "capacity_probe_failed",
        ProviderSessionForceDetached => "provider_session_force_detached",
        EscalationRecoveryInconsistent => "escalation_recovery_inconsistent",
        EscalationRepeatedDigestNoProgress => "escalation_repeated_digest_no_progress",
        EscalationDeadlineElapsed => "escalation_deadline_elapsed",
        HumanTierDeadlineElapsed => "human_tier_deadline_elapsed",
        EscalationPolicyDrift => "escalation_policy_drift",
    }
    parse_error("Unknown EscalationPauseReason: ");
}

/// Persisted record for one escalation chain.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct EscalationLedger {
    pub id: String,
    pub run_id: RunId,
    pub stage_id: String,
    /// The concrete stage attempt that owns this chain. Legacy rows predate this field.
    #[serde(default)]
    pub stage_execution_id: Option<String>,
    pub agent_id: String,
    pub policy_id: String,
    pub policy_hash: String,
    /// Raw status string — forward-compatible with future values.
    pub status_raw: String,
    pub current_tier_id: Option<String>,
    pub current_tier_kind_raw: Option<String>,
    pub chain_attempt_index: i64,
    pub trigger_raw: Option<String>,
    pub pause_reason_raw: Option<String>,
    pub operator_action_hint: Option<String>,
    pub runbook_anchor: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// Append-only operator-opened wall-clock window for a paused P058 chain.
/// The ledger's original timestamps and attempt history remain authoritative.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EscalationDeadlineWindow {
    pub id: String,
    pub escalation_ledger_id: String,
    pub previous_window_id: Option<String>,
    pub tier_id: String,
    pub tier_kind_raw: String,
    pub policy_hash: String,
    pub source_pause_reason_raw: String,
    pub source_deadline_at: DateTime<Utc>,
    pub opened_by_principal_id: String,
    pub command_journal_id: String,
    pub resume_idempotency_key: String,
    pub resume_request_hash: String,
    pub source_stage_execution_id: String,
    pub source_agent_execution_id: String,
    pub retry_stage_execution_id: String,
    pub work_item_id: String,
    pub target_backend_profile_id: String,
    pub target_provider: String,
    pub starts_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
    pub created_at: DateTime<Utc>,
}

/// Per-execution escalation attribution row.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct EscalationExecutionMetadata {
    pub agent_execution_id: AgentExecutionId,
    pub escalation_ledger_id: String,
    pub tier_id: String,
    pub tier_kind_raw: String,
    pub tier_attempt_index: i64,
    pub trigger_raw: Option<String>,
    pub digest_version: Option<String>,
    pub capacity_probe_counter: i64,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    /// P058 Phase 1b+: Shadow tier selection — which tier would have been selected.
    /// Read from agent_execution_runtime_facts.would_select_tier_id via LEFT JOIN.
    #[serde(default)]
    pub would_select_tier_id: Option<String>,
    /// P058 Phase 1b+: Shadow trigger classification — which trigger would have fired.
    /// Read from agent_execution_runtime_facts.would_select_trigger_raw via LEFT JOIN.
    #[serde(default)]
    pub would_select_trigger_raw: Option<String>,
    /// P058 Phase 1b+: Shadow decision JSON — the full decision context for shadow selection.
    /// Read from agent_execution_runtime_facts.would_select_decision_json via LEFT JOIN.
    /// Redacted and validated before persisting; null until Phase 1b shadow writer is live.
    #[serde(default)]
    pub would_select_decision_json: Option<String>,
}

/// Event journal entry for an escalation chain.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct EscalationEvent {
    pub id: String,
    pub escalation_ledger_id: String,
    pub event_kind_raw: String,
    pub tier_id: Option<String>,
    pub tier_kind_raw: Option<String>,
    pub trigger_raw: Option<String>,
    pub pause_reason_raw: Option<String>,
    /// Optional JSON payload. Repository layer validates this is well-formed JSON when present.
    pub payload_json: Option<String>,
    /// Redaction version stamp for this event's projection. Proposal requires this on every write.
    pub redaction_version: Option<String>,
    pub created_at: DateTime<Utc>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tier_kind_roundtrip() {
        for kind in &[
            EscalationTierKind::SameBackendRetry,
            EscalationTierKind::BackendProfile,
            EscalationTierKind::LeadMediation,
            EscalationTierKind::Pause,
        ] {
            let s = kind.to_string();
            let parsed: EscalationTierKind = s.parse().expect("should parse");
            assert_eq!(kind, &parsed);
        }
    }

    #[test]
    fn pause_reason_roundtrip() {
        let reasons = [
            EscalationPauseReason::EscalationPolicyUnknownBackendProfile,
            EscalationPauseReason::EscalationPolicyAmbiguousAtCompile,
            EscalationPauseReason::EscalationPolicyUnsafeForSideEffectStage,
            EscalationPauseReason::EscalationPolicyDisabled,
            EscalationPauseReason::EscalationKillSwitchEngaged,
            EscalationPauseReason::EscalationChainExhausted,
            EscalationPauseReason::CapacityProbeFailed,
            EscalationPauseReason::ProviderSessionForceDetached,
            EscalationPauseReason::EscalationRecoveryInconsistent,
            EscalationPauseReason::EscalationRepeatedDigestNoProgress,
            EscalationPauseReason::EscalationDeadlineElapsed,
            EscalationPauseReason::HumanTierDeadlineElapsed,
            EscalationPauseReason::EscalationPolicyDrift,
        ];
        assert_eq!(
            reasons.len(),
            13,
            "proposal pause_reason_catalog has 13 entries"
        );
        for reason in &reasons {
            let s = reason.to_string();
            let parsed: EscalationPauseReason = s.parse().expect("should parse");
            assert_eq!(reason, &parsed);
        }
    }

    #[test]
    fn trigger_display() {
        assert_eq!(
            EscalationTrigger::RepeatedSameBlockerDigest.to_string(),
            "repeated_same_blocker_digest"
        );
        assert_eq!(
            EscalationTrigger::OperatorForcedReservedRejected.to_string(),
            "operator_forced_reserved_rejected"
        );
    }

    #[test]
    fn escalation_event_redaction_version_field_present() {
        use chrono::Utc;
        let event = EscalationEvent {
            id: "evt-test".into(),
            escalation_ledger_id: "ledger-test".into(),
            event_kind_raw: "escalation.tier_selected".into(),
            tier_id: None,
            tier_kind_raw: None,
            trigger_raw: None,
            pause_reason_raw: None,
            payload_json: None,
            redaction_version: Some("redaction_v1".into()),
            created_at: Utc::now(),
        };
        assert_eq!(event.redaction_version.as_deref(), Some("redaction_v1"));
    }
}
