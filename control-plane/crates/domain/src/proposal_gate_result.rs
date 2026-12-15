use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

pub const PROPOSAL_GATE_RESULT_V1_CONTRACT_ID: &str = "proposal_gate_result_v1";
pub const PROPOSAL_GATE_RESULT_ARTIFACT_PATH: &str = "review/proposal-gate-result.json";

crate::enum_text::impl_text_codec! {
    #[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum ProposalGateStatus {
        Passed => "passed",
        Failed => "failed",
        Waived => "waived",
        #[default]
        MissingDefinition => "missing_definition",
        Stale => "stale",
        Invalid => "invalid",
        Unauthorized => "unauthorized",
        Superseded => "superseded",
    }
    as_str(&self);
    parse_error("unknown ProposalGateStatus: ");
}

impl ProposalGateStatus {
    pub fn is_fail_closed_domain_status(&self) -> bool {
        matches!(
            self,
            Self::Failed | Self::MissingDefinition | Self::Stale | Self::Unauthorized
        )
    }

    pub fn allows_entry(&self) -> bool {
        matches!(self, Self::Passed | Self::Waived)
    }
}

crate::enum_text::impl_text_codec! {
    #[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum ProposalGateFailureClassification {
        CodeOwnedBudgetRemaining => "code_owned_budget_remaining",
        UnclearOrNonCodeOwned => "unclear_or_non_code_owned",
        BudgetExhausted => "budget_exhausted",
    }
    as_str(&self);
    parse_error("unknown ProposalGateFailureClassification: ");
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProposalGateLineage {
    pub principal: String,
    pub capability: String,
    pub journal_id: String,
    pub authority: String,
    pub reason: String,
    pub source_artifacts: Vec<String>,
    pub run_id: String,
    pub proposal_id: String,
    pub stage_id: String,
    pub workflow_digest: String,
    pub worktree_head: String,
    pub dirty_or_changed_file_digest: String,
    pub source_generation_ids: Vec<String>,
    pub current_fingerprint: String,
}

/// Active generation record for proposal_gate_result_v1.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ProposalGateResult {
    pub gate_id: String,
    pub proposal_id: String,
    pub run_id: String,
    pub stage_id: String,
    pub status: ProposalGateStatus,
    pub generation_id: String,
    pub diagnostic_reason: Option<String>,
    pub executor_version: Option<String>,
    pub evidence_digest: Option<String>,
    pub exit_code: Option<i32>,
    pub elapsed_ms: Option<u64>,
    pub settled_at: DateTime<Utc>,
    pub authorization_lineage: Option<ProposalGateLineage>,
    /// Present on Failed results; drives routing between return_to_code_refine
    /// and await_operator_decision per R14 §architecture.gate_cause_routing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure_classification: Option<ProposalGateFailureClassification>,
}

impl ProposalGateResult {
    /// Construct a fail-closed missing-definition result — valid active generation.
    pub fn missing_definition(
        generation_id: impl Into<String>,
        run_id: impl Into<String>,
        proposal_id: impl Into<String>,
        stage_id: impl Into<String>,
        reason: impl Into<String>,
    ) -> Self {
        let proposal_id = proposal_id.into();
        ProposalGateResult {
            gate_id: format!("p{proposal_id}:{proposal_id}"),
            proposal_id,
            run_id: run_id.into(),
            stage_id: stage_id.into(),
            generation_id: generation_id.into(),
            diagnostic_reason: Some(reason.into()),
            settled_at: Utc::now(),
            ..Self::default()
        }
    }

    /// True iff this result was produced by a valid schema parse (even if the
    /// domain status itself is fail-closed).
    pub fn is_schema_valid(&self) -> bool {
        !matches!(self.status, ProposalGateStatus::Invalid)
    }
}

pub fn parse_proposal_gate_result(
    raw: &serde_json::Value,
    generation_id: impl Into<String>,
) -> Result<ProposalGateResult, String> {
    let obj = raw
        .as_object()
        .ok_or_else(|| "proposal_gate_result_v1: expected JSON object".to_string())?;
    let str_opt = |k: &str| obj.get(k).and_then(serde_json::Value::as_str);
    let status: ProposalGateStatus = str_opt("status")
        .ok_or_else(|| "proposal_gate_result_v1: missing required field 'status'".to_string())?
        .parse()
        .map_err(|e| format!("proposal_gate_result_v1: invalid status: {e}"))?;

    Ok(ProposalGateResult {
        gate_id: str_opt("gate_id").unwrap_or("").to_string(),
        proposal_id: str_opt("proposal_id").unwrap_or("").to_string(),
        run_id: str_opt("run_id").unwrap_or("").to_string(),
        stage_id: str_opt("stage_id").unwrap_or("").to_string(),
        status,
        generation_id: generation_id.into(),
        diagnostic_reason: str_opt("diagnostic_reason").map(str::to_string),
        executor_version: str_opt("executor_version").map(str::to_string),
        evidence_digest: str_opt("evidence_digest").map(str::to_string),
        exit_code: obj
            .get("exit_code")
            .and_then(|v| v.as_i64())
            .map(|v| v as i32),
        elapsed_ms: obj.get("elapsed_ms").and_then(|v| v.as_u64()),
        settled_at: str_opt("settled_at")
            .and_then(|s| s.parse::<DateTime<Utc>>().ok())
            .unwrap_or_else(Utc::now),
        authorization_lineage: None,
        failure_classification: str_opt("failure_classification").and_then(|s| s.parse().ok()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use ProposalGateFailureClassification as FC;
    use ProposalGateStatus as S;

    fn parse(v: serde_json::Value) -> Result<ProposalGateResult, String> {
        parse_proposal_gate_result(&v, "gen-1")
    }

    #[test]
    fn all_statuses_round_trip_through_str() {
        for (s, expected) in [
            ("passed", S::Passed),
            ("failed", S::Failed),
            ("waived", S::Waived),
            ("missing_definition", S::MissingDefinition),
            ("stale", S::Stale),
            ("invalid", S::Invalid),
            ("unauthorized", S::Unauthorized),
            ("superseded", S::Superseded),
        ] {
            let parsed: S = s.parse().unwrap();
            assert_eq!(parsed, expected);
            assert_eq!(parsed.as_str(), s);
        }
    }

    #[test]
    fn fail_closed_domain_statuses_are_valid_active_generations() {
        for s in [S::Failed, S::MissingDefinition, S::Stale, S::Unauthorized] {
            assert!(s.is_fail_closed_domain_status());
        }
        for s in [S::Passed, S::Waived, S::Invalid] {
            assert!(!s.is_fail_closed_domain_status());
        }
    }

    #[test]
    fn passed_and_waived_allow_entry() {
        assert!(S::Passed.allows_entry() && S::Waived.allows_entry());
        assert!(!S::Failed.allows_entry() && !S::MissingDefinition.allows_entry());
    }

    #[test]
    fn schema_invalid_payload_returns_err_not_active() {
        assert!(parse(json!("not an object")).is_err());
    }

    #[test]
    fn missing_status_field_returns_err() {
        assert!(parse(json!({"gate_id": "p077:077", "run_id": "run-1"})).is_err());
    }

    #[test]
    fn unknown_status_value_returns_err() {
        assert!(parse(json!({"status": "invented_status"})).is_err());
    }

    #[test]
    fn valid_passed_payload_parses() {
        let r = parse(json!({"status": "passed", "gate_id": "p077:077", "proposal_id": "077", "run_id": "run-abc", "stage_id": "state_9"})).unwrap();
        assert_eq!(r.status, S::Passed);
        assert!(r.is_schema_valid());
    }

    #[test]
    fn well_formed_fail_closed_statuses_parse_as_valid_active_generations() {
        for status in ["failed", "missing_definition", "stale", "unauthorized"] {
            let r = parse(json!({"status": status})).unwrap();
            assert!(r.is_schema_valid() && r.status.is_fail_closed_domain_status());
        }
    }

    #[test]
    fn missing_definition_constructor_produces_valid_generation() {
        let r = ProposalGateResult::missing_definition(
            "gen-x",
            "run-1",
            "077",
            "state_9",
            "gate script not registered",
        );
        assert_eq!(r.status, S::MissingDefinition);
        assert!(r.is_schema_valid() && r.diagnostic_reason.is_some());
        assert_eq!(
            (r.gate_id.as_str(), r.proposal_id.as_str()),
            ("p077:077", "077")
        );
    }

    #[test]
    fn missing_definition_constructor_uses_proposal_id_parameter_not_hardcoded() {
        let r = ProposalGateResult::missing_definition(
            "gen-y",
            "run-2",
            "123",
            "state_5",
            "gate not registered",
        );
        assert_eq!(
            (r.gate_id.as_str(), r.proposal_id.as_str(), r.status),
            ("p123:123", "123", S::MissingDefinition)
        );
    }

    #[test]
    fn failure_classification_round_trips_through_parse() {
        let r = parse(
            json!({"status": "failed", "failure_classification": "code_owned_budget_remaining"}),
        )
        .unwrap();
        assert_eq!(r.failure_classification, Some(FC::CodeOwnedBudgetRemaining));
    }

    #[test]
    fn failure_classification_budget_exhausted_parses() {
        let r = parse(json!({"status": "failed", "failure_classification": "budget_exhausted"}))
            .unwrap();
        assert_eq!(r.failure_classification, Some(FC::BudgetExhausted));
    }

    #[test]
    fn missing_failure_classification_parses_as_none() {
        assert!(parse(json!({"status": "failed"}))
            .unwrap()
            .failure_classification
            .is_none());
    }

    #[test]
    fn unknown_failure_classification_value_parses_as_none_not_err() {
        let r =
            parse(json!({"status": "failed", "failure_classification": "invented_value"})).unwrap();
        assert!(r.failure_classification.is_none());
    }
}
