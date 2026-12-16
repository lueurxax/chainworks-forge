use serde::{Deserialize, Serialize};

crate::enum_text::text_enums! {
    [#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)] #[serde(rename_all = "snake_case")]]
    [test_pairs(ALL); parse_error_auto("unknown ");];
    pub enum ContinuationMode {
        LiveHandleContinuation => "live_handle_continuation",
        ProviderSessionResurrection => "provider_session_resurrection",
        OutputOnlyRecovery => "output_only_recovery",
    }
    pub enum ContinuationTriggerKind {
        OperatorMcp => "operator_mcp", LeadAuto => "lead_auto",
    }
    pub enum ContinuationStatus {
        Accepted => "accepted", Queued => "queued", Starting => "starting", Running => "running",
        PreflightPassed => "preflight_passed", PromptSent => "prompt_sent", Observing => "observing",
        WorktreeObserved => "worktree_observed",
        NeedsContinuationReconciliation => "needs_continuation_reconciliation",
        Finalizing => "finalizing", Cancelling => "cancelling", Succeeded => "succeeded",
        NoProgress => "no_progress", Failed => "failed", Cancelled => "cancelled",
    }
    pub enum ResurrectionPhase {
        Admitted => "admitted", Launching => "launching", Launched => "launched",
        Attaching => "attaching", AttachedUnprompted => "attached_unprompted",
        Prompting => "prompting", Settling => "settling", Cancelling => "cancelling",
        Completed => "completed", FailedClosed => "failed_closed",
    }
}

impl ContinuationStatus {
    pub fn is_terminal(&self) -> bool {
        matches!(
            self,
            Self::Succeeded | Self::NoProgress | Self::Failed | Self::Cancelled
        )
    }
}

impl ResurrectionPhase {
    pub fn is_terminal(&self) -> bool {
        matches!(
            self,
            ResurrectionPhase::Completed | ResurrectionPhase::FailedClosed
        )
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ContinuationRecord {
    pub id: String,
    pub run_id: String,
    pub stage_execution_id: String,
    pub agent_execution_id: String,
    pub command_journal_id: String,
    pub mode: String,
    pub trigger_kind: String,
    pub status: String,
    pub failure_reason: Option<String>,
    pub reconciliation_status: Option<String>,
    pub resurrection_phase: Option<ResurrectionPhase>,
    pub idempotency_scope: String,
    pub idempotency_key: String,
    pub request_fingerprint_sha256: String,
    pub canonical_request_artifact_id: Option<String>,
    pub attach_receipt_artifact_id: Option<String>,
    pub evidence_bundle_artifact_id: Option<String>,
    pub worktree_readback_artifact_id: Option<String>,
    pub continuation_report_artifact_id: Option<String>,
    pub response_fingerprint_sha256: Option<String>,
    pub response_artifact_id: Option<String>,
    pub result_or_no_progress_artifact_id: Option<String>,
    pub conflict_count: i64,
    pub lead_decision_artifact_id: Option<String>,
    pub lead_decision_artifact_sha256: Option<String>,
    pub continuation_instruction_sha256: Option<String>,
    pub budget_json: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ContinuationCandidate {
    pub agent_execution_id: String,
    pub run_id: String,
    pub stage_execution_id: String,
    pub agent_role: String,
    pub provider_session_id: Option<String>,
    pub status: String,
    pub eligible: bool,
    pub disabled_reason: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_roundtrip<T: std::str::FromStr<Err = String> + ToString>(pairs: &[(T, &str)]) {
        for (_, s) in pairs {
            assert_eq!(s.parse::<T>().expect("parse").to_string(), *s);
        }
    }

    #[test]
    fn continuation_status_roundtrip() {
        assert_roundtrip(ContinuationStatus::ALL);
    }

    #[test]
    fn continuation_status_terminal() {
        use ContinuationStatus as S;
        for s in [S::Succeeded, S::NoProgress, S::Failed, S::Cancelled] {
            assert!(s.is_terminal());
        }
        for s in [S::Accepted, S::PromptSent, S::Cancelling] {
            assert!(!s.is_terminal());
        }
    }

    #[test]
    fn continuation_mode_roundtrip() {
        assert_roundtrip(ContinuationMode::ALL);
    }

    #[test]
    fn continuation_trigger_kind_roundtrip() {
        assert_roundtrip(ContinuationTriggerKind::ALL);
    }

    #[test]
    fn resurrection_phase_roundtrip() {
        assert_roundtrip(ResurrectionPhase::ALL);
    }

    #[test]
    fn resurrection_phase_terminal() {
        assert!(ResurrectionPhase::Completed.is_terminal());
        assert!(ResurrectionPhase::FailedClosed.is_terminal());
        assert!(!ResurrectionPhase::Cancelling.is_terminal());
        assert!(!ResurrectionPhase::AttachedUnprompted.is_terminal());
    }
}
