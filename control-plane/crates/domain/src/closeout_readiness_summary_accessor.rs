use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::closeout_readiness::{
    CloseoutReadiness, CloseoutReadinessDecision, CloseoutReadinessStatus,
};
use crate::closeout_readiness_mode::CloseoutReadinessModeResult;
use crate::proposal_gate_result::{ProposalGateResult, ProposalGateStatus};
use crate::risk_lineage::RiskAcceptanceLineage;

/// Summary view returned by the accessor to all consumers.
/// This is the canonical shape for transitions, GraphQL, MCP, and macOS readback.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct CloseoutReadinessSummary {
    pub run_id: String,
    pub stage_id: String,
    pub readiness_status: CloseoutReadinessStatus,
    pub readiness_decision: CloseoutReadinessDecision,
    pub readiness_generation_id: String,
    pub readiness_mode: String,
    pub gate_status: ProposalGateStatus,
    pub gate_generation_id: String,
    pub audit_status: Option<String>,
    pub diagnostic_reason: Option<String>,
    pub primary_unblock: Option<String>,
    pub code_blocker_count: u32,
    pub handoff_count: u32,
    pub handoff_owner: Option<String>,
    pub risk_settlement_required: bool,
    pub accepted_risk_count: u32,
    pub fingerprint_hash: Option<String>,
    pub summary: Option<String>,
    pub synthesized_at: DateTime<Utc>,
    /// True iff the run is P077-applicable (state_9 closeout with an active accessor generation).
    pub is_applicable: bool,
}

impl CloseoutReadinessSummary {
    pub fn generation_hash_display(&self) -> String {
        let h = &self.readiness_generation_id;
        h[..h.len().min(8)].to_string()
    }
}

pub struct CloseoutReadinessAccessorInputs<'a> {
    pub readiness: &'a CloseoutReadiness,
    pub gate_result: &'a ProposalGateResult,
    pub mode_result: &'a CloseoutReadinessModeResult,
    pub accepted_risks: &'a [RiskAcceptanceLineage],
    pub audit_status: Option<&'a str>,
}

pub struct CloseoutReadinessSummaryAccessor;

impl CloseoutReadinessSummaryAccessor {
    pub fn build_summary(inputs: CloseoutReadinessAccessorInputs<'_>) -> CloseoutReadinessSummary {
        let CloseoutReadinessAccessorInputs {
            readiness,
            gate_result,
            mode_result,
            accepted_risks,
            audit_status,
        } = inputs;

        let fingerprint_hash = readiness.fingerprint.as_ref().map(|fp| fp.short_hash());
        let summary = readiness
            .primary_unblock
            .clone()
            .or_else(|| readiness.diagnostic_reason.clone())
            .or_else(|| Some(readiness.status.as_str().to_string()));

        CloseoutReadinessSummary {
            run_id: readiness.run_id.clone(),
            stage_id: readiness.stage_id.clone(),
            readiness_status: readiness.status.clone(),
            readiness_decision: readiness.decision.clone(),
            readiness_generation_id: readiness.generation_id.clone(),
            readiness_mode: mode_result.effective_mode().as_str().to_string(),
            gate_status: gate_result.status.clone(),
            gate_generation_id: gate_result.generation_id.clone(),
            audit_status: audit_status.map(str::to_string),
            diagnostic_reason: readiness.diagnostic_reason.clone(),
            primary_unblock: readiness.primary_unblock.clone(),
            code_blocker_count: readiness.code_blocker_count,
            handoff_count: u32::from(readiness.handoff_owner.is_some()),
            handoff_owner: readiness.handoff_owner.clone(),
            risk_settlement_required: readiness.risk_settlement_required,
            accepted_risk_count: accepted_risks.len() as u32,
            fingerprint_hash,
            summary,
            synthesized_at: readiness.synthesized_at,
            is_applicable: true,
        }
    }

    /// Build a not-applicable summary for runs where P077 closeout readiness
    /// does not apply (e.g. non-proposal-backed, pre-state_9 runs).
    pub fn not_applicable(
        run_id: impl Into<String>,
        stage_id: impl Into<String>,
    ) -> CloseoutReadinessSummary {
        CloseoutReadinessSummary {
            run_id: run_id.into(),
            stage_id: stage_id.into(),
            readiness_mode: "advisory".into(),
            synthesized_at: Utc::now(),
            ..CloseoutReadinessSummary::default()
        }
    }

    pub fn awaiting_first_generation(
        run_id: impl Into<String>,
        stage_id: impl Into<String>,
    ) -> CloseoutReadinessSummary {
        CloseoutReadinessSummary {
            audit_status: Some("missing_definition".into()),
            diagnostic_reason: Some("awaiting_first_generation".into()),
            primary_unblock: Some("Awaiting first readiness check".into()),
            summary: Some("Awaiting first readiness check".into()),
            is_applicable: true,
            ..Self::not_applicable(run_id, stage_id)
        }
    }
}

pub fn route_transition_decision(summary: &CloseoutReadinessSummary) -> CloseoutReadinessDecision {
    summary.readiness_decision.clone()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::closeout_readiness_mode::{CloseoutReadinessMode as M, CloseoutReadinessModeResult};
    use CloseoutReadinessDecision as D;
    use CloseoutReadinessStatus as S;
    use ProposalGateStatus as G;

    fn sample(
        status: S,
        decision: D,
        gate_status: G,
        mode: M,
        audit: Option<&str>,
    ) -> CloseoutReadinessSummary {
        let readiness = CloseoutReadiness {
            status,
            decision,
            diagnostic_reason: None,
            ..CloseoutReadiness::fail_closed_unknown("gen-abc123def", "run-1", "state_9", "")
        };
        let gate = ProposalGateResult {
            status: gate_status,
            diagnostic_reason: None,
            ..ProposalGateResult::missing_definition("gate-gen-1", "run-1", "077", "state_9", "")
        };
        let mode_result = CloseoutReadinessModeResult::Known(mode);
        CloseoutReadinessSummaryAccessor::build_summary(CloseoutReadinessAccessorInputs {
            readiness: &readiness,
            gate_result: &gate,
            mode_result: &mode_result,
            accepted_risks: &[],
            audit_status: audit,
        })
    }

    #[test]
    fn build_summary_exposes_same_fields_for_graphql_mcp_and_transition() {
        let s = sample(
            S::Ready,
            D::EnterManualRelease,
            G::Passed,
            M::Enforcement,
            Some("implemented"),
        );
        assert_eq!(
            (s.readiness_status.clone(), s.gate_status.clone()),
            (S::Ready, G::Passed)
        );
        assert_eq!((s.handoff_count, s.is_applicable), (0, true));
        assert_eq!(s.readiness_mode, "enforcement");
        assert_eq!(s.audit_status.as_deref(), Some("implemented"));
        assert_eq!(s.summary.as_deref(), Some("ready"));
        assert_eq!(s.generation_hash_display().len(), 8);
    }

    #[test]
    fn not_applicable_summary_is_not_applicable() {
        assert!(
            !CloseoutReadinessSummaryAccessor::not_applicable("run-1", "state_5").is_applicable
        );
    }

    #[test]
    fn awaiting_first_generation_has_awaiting_diagnostic_reason() {
        let s = CloseoutReadinessSummaryAccessor::awaiting_first_generation("run-1", "state_9");
        assert!(s.is_applicable);
        assert_eq!(
            s.diagnostic_reason.as_deref(),
            Some("awaiting_first_generation")
        );
    }

    #[test]
    fn route_transition_decision_reads_from_summary_not_stale_json() {
        let s = sample(
            S::NotReady,
            D::ReturnToCodeRefine,
            G::Failed,
            M::Advisory,
            None,
        );
        assert_eq!(route_transition_decision(&s), D::ReturnToCodeRefine);
    }

    #[test]
    fn generation_hash_display_is_8_chars_for_long_generation_id() {
        let s = sample(
            S::Ready,
            D::EnterManualRelease,
            G::Passed,
            M::Advisory,
            None,
        );
        assert_eq!(s.generation_hash_display().len(), 8);
    }
}
