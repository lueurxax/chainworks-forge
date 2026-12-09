use serde::{Deserialize, Serialize};

crate::enum_text::impl_text_codec! {
    /// P086: How the continuation attaches to the provider session.
    #[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum ContinuationMode {
        LiveHandleContinuation => "live_handle_continuation",
        ProviderSessionResurrection => "provider_session_resurrection",
        OutputOnlyRecovery => "output_only_recovery",
    }
    parse_error("unknown ContinuationMode: ");
}

crate::enum_text::impl_text_codec! {
    /// P086: What initiated this continuation turn.
    #[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum ContinuationTriggerKind {
        OperatorMcp => "operator_mcp",
        LeadAuto => "lead_auto",
    }
    parse_error("unknown ContinuationTriggerKind: ");
}

crate::enum_text::impl_text_codec! {
    /// P086: Lifecycle status of a continuation row.
    #[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum ContinuationStatus {
        Accepted => "accepted",
        Queued => "queued",
        Starting => "starting",
        Running => "running",
        PreflightPassed => "preflight_passed",
        PromptSent => "prompt_sent",
        Observing => "observing",
        WorktreeObserved => "worktree_observed",
        NeedsContinuationReconciliation => "needs_continuation_reconciliation",
        Finalizing => "finalizing",
        Cancelling => "cancelling",
        Succeeded => "succeeded",
        NoProgress => "no_progress",
        Failed => "failed",
        Cancelled => "cancelled",
    }
    parse_error("unknown ContinuationStatus: ");
}

impl ContinuationStatus {
    pub fn is_terminal(&self) -> bool {
        matches!(
            self,
            ContinuationStatus::Succeeded
                | ContinuationStatus::NoProgress
                | ContinuationStatus::Failed
                | ContinuationStatus::Cancelled
        )
    }
}

crate::enum_text::impl_text_codec! {
    /// P086: provider-session resurrection substate.
    ///
    /// This is intentionally separate from `ContinuationStatus`: status remains the
    /// generic lifecycle, while resurrection phase tracks the attach/replay boundary.
    #[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum ResurrectionPhase {
        Admitted => "admitted",
        Launching => "launching",
        Launched => "launched",
        Attaching => "attaching",
        AttachedUnprompted => "attached_unprompted",
        Prompting => "prompting",
        Settling => "settling",
        Cancelling => "cancelling",
        Completed => "completed",
        FailedClosed => "failed_closed",
    }
    parse_error("unknown ResurrectionPhase: ");
}

impl ResurrectionPhase {
    pub fn is_terminal(&self) -> bool {
        matches!(
            self,
            ResurrectionPhase::Completed | ResurrectionPhase::FailedClosed
        )
    }
}

/// P086: Projection record for a single continuation turn (read-only).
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

/// P086: Projection record for a continuation candidate (eligibility view).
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

    #[test]
    fn continuation_status_roundtrip() {
        let statuses = [
            "accepted",
            "queued",
            "starting",
            "running",
            "preflight_passed",
            "prompt_sent",
            "observing",
            "worktree_observed",
            "needs_continuation_reconciliation",
            "finalizing",
            "cancelling",
            "succeeded",
            "no_progress",
            "failed",
            "cancelled",
        ];
        for s in &statuses {
            let parsed: ContinuationStatus = s.parse().expect("parse");
            assert_eq!(parsed.to_string(), *s, "roundtrip failed for {s}");
        }
    }

    #[test]
    fn continuation_status_terminal() {
        assert!(ContinuationStatus::Succeeded.is_terminal());
        assert!(ContinuationStatus::NoProgress.is_terminal());
        assert!(ContinuationStatus::Failed.is_terminal());
        assert!(ContinuationStatus::Cancelled.is_terminal());
        assert!(!ContinuationStatus::Accepted.is_terminal());
        assert!(!ContinuationStatus::PromptSent.is_terminal());
        assert!(!ContinuationStatus::Cancelling.is_terminal());
    }

    #[test]
    fn continuation_mode_roundtrip() {
        for s in &[
            "live_handle_continuation",
            "provider_session_resurrection",
            "output_only_recovery",
        ] {
            let m: ContinuationMode = s.parse().expect("parse");
            assert_eq!(m.to_string(), *s);
        }
    }

    #[test]
    fn continuation_trigger_kind_roundtrip() {
        for s in &["operator_mcp", "lead_auto"] {
            let t: ContinuationTriggerKind = s.parse().expect("parse");
            assert_eq!(t.to_string(), *s);
        }
    }

    #[test]
    fn resurrection_phase_roundtrip() {
        for s in &[
            "admitted",
            "launching",
            "launched",
            "attaching",
            "attached_unprompted",
            "prompting",
            "settling",
            "cancelling",
            "completed",
            "failed_closed",
        ] {
            let phase: ResurrectionPhase = s.parse().expect("parse");
            assert_eq!(phase.to_string(), *s);
        }
    }

    #[test]
    fn resurrection_phase_terminal() {
        assert!(ResurrectionPhase::Completed.is_terminal());
        assert!(ResurrectionPhase::FailedClosed.is_terminal());
        assert!(!ResurrectionPhase::Cancelling.is_terminal());
        assert!(!ResurrectionPhase::AttachedUnprompted.is_terminal());
    }
}
