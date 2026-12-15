use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

crate::enum_text::impl_text_codec! {
    #[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum OwnerKind {
        StageExecution => "stage_execution",
        LeadConflictMediation => "lead_conflict_mediation",
    }
    parse_error("Unknown OwnerKind: ");
}

crate::enum_text::impl_text_codec! {
    #[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum LeadMediationStatus {
        #[default]
        Pending => "pending",
        Queued => "queued",
        Running => "running",
        AwaitingOutputValidation => "awaiting_output_validation",
        OperatorConfirmationRequired => "operator_confirmation_required",
        Settled => "settled",
        TerminalUnverifiable => "terminal_unverifiable",
        Canceled => "canceled",
        Superseded => "superseded",
    }
    parse_error("Unknown LeadMediationStatus: ");
}

impl LeadMediationStatus {
    pub fn is_terminal(&self) -> bool {
        matches!(
            self,
            Self::Settled | Self::TerminalUnverifiable | Self::Canceled | Self::Superseded
        )
    }

    pub fn graphql_name(&self) -> &'static str {
        match self {
            Self::Pending => "PENDING",
            Self::Queued => "QUEUED",
            Self::Running => "RUNNING",
            Self::AwaitingOutputValidation => "AWAITING_OUTPUT_VALIDATION",
            Self::OperatorConfirmationRequired => "OPERATOR_CONFIRMATION_REQUIRED",
            Self::Settled => "SETTLED",
            Self::TerminalUnverifiable => "TERMINAL_UNVERIFIABLE",
            Self::Canceled => "CANCELED",
            Self::Superseded => "SUPERSEDED",
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LeadConflictMediationRecord {
    pub id: String,
    pub run_id: String,
    pub conflict_id: String,
    pub conflict_fingerprint: String,
    pub lead_agent_id: String,
    pub status: LeadMediationStatus,
    pub settlement_result: Option<String>,
    pub recovery_action: Option<String>,
    pub chosen_action: Option<String>,
    pub chosen_next_state_id: Option<String>,
    pub chosen_next_state_label: Option<String>,
    pub operator_rationale: Option<String>,
    pub sanitized_progress: Option<String>,
    pub validation_errors_json: Option<String>,
    pub cost_summary_json: Option<String>,
    pub metric_event_id: Option<String>,
    pub superseded_by_event_ref: Option<String>,
    pub agent_execution_id: Option<String>,
    pub confirmation_subject_id: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub settled_at: Option<DateTime<Utc>>,
}

crate::enum_text::impl_text_codec! {
    #[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum MediationConfirmationStatus {
        Pending => "pending",
        Resolved => "resolved",
        Superseded => "superseded",
        Expired => "expired",
        Canceled => "canceled",
    }
    parse_error("Unknown MediationConfirmationStatus: ");
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LeadMediationConfirmation {
    pub id: String,
    pub mediation_record_id: String,
    pub run_id: String,
    pub conflict_id: String,
    pub conflict_fingerprint: String,
    pub status: MediationConfirmationStatus,
    pub suggested_action: Option<String>,
    pub requested_at: DateTime<Utc>,
    pub deadline_at: Option<DateTime<Utc>>,
    pub readback_ref: Option<String>,
    pub idempotency_scope_key: Option<String>,
    pub resolved_at: Option<DateTime<Utc>>,
    pub resolved_by_principal_id: Option<String>,
    pub resolution_decision: Option<String>,
    pub resolution_comment: Option<String>,
}

crate::enum_text::impl_text_codec! {
    #[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum MediationConfirmationDecision {
        Confirm => "confirm",
        ManualFallback => "manual_fallback",
    }
    parse_error("Unknown MediationConfirmationDecision: ");
}

crate::enum_text::impl_text_codec! {
    #[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum ApprovalSubjectKind {
        StageApproval => "stage_approval",
        LeadMediationConfirmation => "lead_mediation_confirmation",
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ApprovalInboxItem {
    pub subject_kind: ApprovalSubjectKind,
    pub subject_id: String,
    pub run_id: String,
    pub status: String,
    pub requested_at: String,
    pub deadline_at: Option<String>,
    pub readback_ref: Option<String>,
    pub stage_id: Option<String>,
    pub decision: Option<String>,
    pub conflict_id: Option<String>,
    pub conflict_fingerprint: Option<String>,
    pub suggested_action: Option<String>,
    pub resolution_mode: Option<String>,
}

pub fn derive_resolution_mode(record: &LeadConflictMediationRecord) -> Option<String> {
    Some(
        match record.status {
            LeadMediationStatus::OperatorConfirmationRequired => "operator_confirmation",
            LeadMediationStatus::Settled if record.settlement_result.is_some() => {
                "operator_confirmation"
            }
            LeadMediationStatus::TerminalUnverifiable => {
                record.recovery_action.as_deref().unwrap_or("expired")
            }
            LeadMediationStatus::Superseded => "superseded",
            LeadMediationStatus::Canceled => "canceled",
            _ => "system_lead",
        }
        .to_string(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn owner_kind_roundtrip() {
        for kind in [OwnerKind::StageExecution, OwnerKind::LeadConflictMediation] {
            assert_eq!(kind.to_string().parse::<OwnerKind>().unwrap(), kind);
        }
    }

    #[test]
    fn lead_mediation_status_terminal() {
        use LeadMediationStatus::*;
        assert!(!Pending.is_terminal() && !Running.is_terminal());
        for s in [Settled, TerminalUnverifiable, Canceled, Superseded] {
            assert!(s.is_terminal());
        }
    }

    #[test]
    fn mediation_confirmation_decision_roundtrip() {
        for d in [
            MediationConfirmationDecision::Confirm,
            MediationConfirmationDecision::ManualFallback,
        ] {
            assert_eq!(
                d.to_string()
                    .parse::<MediationConfirmationDecision>()
                    .unwrap(),
                d
            );
        }
    }
}
