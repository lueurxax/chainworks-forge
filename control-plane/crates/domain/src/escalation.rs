use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::ids::{AgentExecutionId, RunId};

crate::enum_text::impl_text_codec! {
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

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct EscalationLedger {
    pub id: String,
    pub run_id: RunId,
    pub stage_id: String,
    #[serde(default)]
    pub stage_execution_id: Option<String>,
    pub agent_id: String,
    pub policy_id: String,
    pub policy_hash: String,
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

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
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
    #[serde(default)]
    pub would_select_tier_id: Option<String>,
    #[serde(default)]
    pub would_select_trigger_raw: Option<String>,
    #[serde(default)]
    pub would_select_decision_json: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct EscalationEvent {
    pub id: String,
    pub escalation_ledger_id: String,
    pub event_kind_raw: String,
    pub tier_id: Option<String>,
    pub tier_kind_raw: Option<String>,
    pub trigger_raw: Option<String>,
    pub pause_reason_raw: Option<String>,
    pub payload_json: Option<String>,
    pub redaction_version: Option<String>,
    pub created_at: DateTime<Utc>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tier_kind_roundtrip() {
        use EscalationTierKind::*;
        for k in [SameBackendRetry, BackendProfile, LeadMediation, Pause] {
            assert_eq!(k.to_string().parse::<EscalationTierKind>().unwrap(), k);
        }
    }

    #[test]
    fn pause_reason_roundtrip() {
        use EscalationPauseReason::*;
        let reasons = [
            EscalationPolicyUnknownBackendProfile,
            EscalationPolicyAmbiguousAtCompile,
            EscalationPolicyUnsafeForSideEffectStage,
            EscalationPolicyDisabled,
            EscalationKillSwitchEngaged,
            EscalationChainExhausted,
            CapacityProbeFailed,
            ProviderSessionForceDetached,
            EscalationRecoveryInconsistent,
            EscalationRepeatedDigestNoProgress,
            EscalationDeadlineElapsed,
            HumanTierDeadlineElapsed,
            EscalationPolicyDrift,
        ];
        assert_eq!(reasons.len(), 13);
        for r in reasons {
            assert_eq!(r.to_string().parse::<EscalationPauseReason>().unwrap(), r);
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
        let event = EscalationEvent {
            id: "evt-test".into(),
            escalation_ledger_id: "ledger-test".into(),
            tier_id: None,
            tier_kind_raw: None,
            trigger_raw: None,
            ..crate::test_records::test_escalation_event()
        };
        assert_eq!(event.redaction_version.as_deref(), Some("redaction_v1"));
    }
}
