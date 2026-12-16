use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::agent::{AgentOutputSettlement, ArtifactSourceClaimState};
use crate::ids::{AgentExecutionId, ArtifactId, RunId, StageExecutionId};
use crate::mediation::OwnerKind;

pub const PROPOSAL_REVIEW_SUMMARY_V2_CONTRACT_ID: &str = "proposal_review_summary_v2";

crate::enum_text::shared_items! {
    [#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]];
    pub struct NormalizedContractStatus {
        pub contract_id: String, pub raw_status: String, pub canonical_status: String,
        pub valid: bool, pub validation_errors: Vec<String>, pub warnings: Vec<String>,
    }
    #[serde(rename_all = "snake_case")]
    pub enum DegradedOutputPolicyMode { Deny, AllowValidContractOutputs }
    #[derive(Copy)]
    #[serde(rename_all = "snake_case")]
    pub enum FailedExecutionSettlement { ValidOutputsFromFailedExecution }
    pub struct DegradedOutputPolicy {
        pub mode: DegradedOutputPolicyMode, pub contracts: Vec<String>,
        pub failure_kinds: Vec<String>, pub max_settlement: Option<FailedExecutionSettlement>,
    }
    pub struct ArtifactSourceGenerationClaimKey {
        pub run_id: RunId, pub owner_kind: OwnerKind, pub owner_id: String,
        pub stage_execution_id: Option<StageExecutionId>, pub agent_execution_id: AgentExecutionId,
        pub source_work_item_id: String,
    }
    pub struct ArtifactSourceGenerationClaim {
        pub key: ArtifactSourceGenerationClaimKey, pub current_session_generation_id: Option<String>,
        pub claim_state: ArtifactSourceClaimState, pub superseding_work_item_id: Option<String>,
        pub superseded_by_agent_execution_id: Option<String>, pub supersession_journal_id: Option<String>,
        pub superseded_at: Option<DateTime<Utc>>, pub closed_at: Option<DateTime<Utc>>,
        pub created_at: DateTime<Utc>, pub updated_at: DateTime<Utc>,
    }
    #[derive(Copy)]
    #[serde(rename_all = "snake_case")]
    pub enum SourceGenerationImportDecision { Activated, InvalidRejected, IgnoredLateOutputs }
}

crate::enum_text::shared_items! {
    [#[derive(Clone, Debug, Serialize, Deserialize)]];
    #[derive(Default)]
    pub struct ActiveArtifactGenerationInput {
        pub run_id: RunId, pub artifact_id: ArtifactId, pub contract_id: String,
        pub canonical_path: String, pub raw_path: String, pub raw_status: String,
        pub generation_id: String, pub source_agent_execution_id: Option<String>,
        pub source_stage_execution_id: Option<String>, pub source_session_generation_id: Option<String>,
        pub source_work_item_id: Option<String>, pub supersedes_generation_id: Option<String>,
        pub output_settlement: AgentOutputSettlement, pub partial: bool, pub warnings: Vec<String>,
    }
    pub struct ArtifactContractOverrideInput {
        pub run_id: RunId, pub contract_id: String, pub override_type: String,
        pub from_status: String, pub to_status: String, pub reason: String, pub owner: String,
        pub source_artifacts: Vec<String>, pub expires_at_stage: String, pub journal_id: String,
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ArtifactContractOverride {
    pub override_id: String,
    pub run_id: RunId,
    pub contract_id: String,
    pub override_type: String,
    pub from_status: String,
    pub to_status: String,
    pub reason: String,
    pub owner: String,
    pub source_artifacts: Vec<String>,
    pub expires_at_stage: String,
    pub journal_id: String,
    pub created_at: DateTime<Utc>,
    pub expired_at: Option<DateTime<Utc>>,
    pub active: bool,
}

pub fn contract_status_allowed_values(contract_id: &str) -> Option<&'static [&'static str]> {
    Some(match contract_id {
        "prepush_review_v1" | "security_report_v1" => &["pass", "block", "invalid", "unknown"],
        "docs_report_v1" => &["pass", "not_needed", "block", "invalid", "unknown"],
        "audit_report_v1" => &["implemented", "needs_code_fixes", "invalid", "unknown"],
        "implementation_review_summary_v1" => &[
            "code_complete",
            "needs_code_fixes",
            "release_evidence_blocked",
            "invalid",
        ],
        "implementation_self_assessment_v2" => &[
            "complete",
            "needs_code_fixes",
            "blocked",
            "handoff_required",
            "unknown",
            "invalid",
        ],
        "tests_result_v1" => &["green", "red", "blocked", "unknown"],
        "proposal_decomposition_plan_v1" => &[
            "ready_with_declared_boundaries",
            "split_required",
            "invalid",
            "unknown",
        ],
        "quality_gate_blocker_assessment_v1" => {
            &["candidate", "accepted", "rejected", "invalid", "unknown"]
        }
        "blocker_boundary_status_v1" => &[
            "output_settlement_required",
            "side_effect_reconciliation_required",
            "runtime_recovery_required",
            "review_refresh_required",
            "local_code_tail_present",
            "invalid_claim",
            "blocked_no_progress",
            "awaiting_human_boundary_approval",
            "pass",
            "invalid",
            "unknown",
        ],
        "blocker_boundary_approval_request_v1" => &["requested", "invalid", "unknown"],
        "blocker_boundary_human_decision_v1" => &["granted", "rejected", "invalid", "unknown"],
        "followup_proposal_seed_v1" => &["created", "invalid", "unknown"],
        _ => return None,
    })
}

pub fn normalize_contract_status(
    contract_id: &str,
    raw_status: &str,
) -> Result<NormalizedContractStatus, String> {
    let raw = raw_status.trim();
    let allowed = contract_status_allowed_values(contract_id)
        .unwrap_or(&["pass", "block", "invalid", "unknown"]);
    let normalized = if allowed.contains(&raw) {
        Some(raw)
    } else {
        match (contract_id, raw) {
            ("prepush_review_v1", "PASS" | "PASS_WITH_NOTES" | "conditional_pass")
            | ("docs_report_v1", "success" | "synced" | "aligned")
            | ("security_report_v1", "PASS" | "pass_with_notes") => Some("pass"),
            (
                "prepush_review_v1",
                "BLOCK" | "needs_fixes" | "changes_required" | "fail" | "failed",
            )
            | ("docs_report_v1", "blocked")
            | ("security_report_v1", "BLOCK" | "fail" | "failed") => Some("block"),
            ("audit_report_v1", "Implemented") => Some("implemented"),
            ("audit_report_v1", "Partially Implemented" | "Partially implemented")
            | ("implementation_review_summary_v1", "changes_required" | "blocked" | "block")
            | ("implementation_self_assessment_v2", "incomplete") => Some("needs_code_fixes"),
            ("implementation_review_summary_v1", "implemented") => Some("code_complete"),
            ("implementation_self_assessment_v2", "implemented" | "implementation_complete") => {
                Some("complete")
            }
            ("blocker_boundary_human_decision_v1", "accept") => Some("granted"),
            ("blocker_boundary_human_decision_v1", "reject") => Some("rejected"),
            _ => None,
        }
    };
    let mut warnings = Vec::new();
    let (canonical, valid, validation_errors) = match normalized {
        Some(c) => {
            if c != raw {
                warnings.push(format!("normalized {raw} to {c}"));
            }
            (c, c != "invalid", Vec::new())
        }
        None => (
            "invalid",
            false,
            vec![format!("unknown status value: {raw}")],
        ),
    };
    Ok(NormalizedContractStatus {
        contract_id: contract_id.to_string(),
        raw_status: raw.to_string(),
        canonical_status: canonical.to_string(),
        valid,
        validation_errors,
        warnings,
    })
}

pub fn known_contract_id(contract_id: &str) -> bool {
    contract_status_allowed_values(contract_id).is_some()
        || matches!(
            contract_id,
            "proposal_review_summary_v2" | "run_state_projection_v1"
        )
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProposalReviewSummaryTransitionTruth {
    pub contract_id: String,
    pub pass: Option<bool>,
    pub blocker_count: Option<u64>,
    pub has_blocking_issues: bool,
    pub has_required_changes: bool,
    pub decision: Option<String>,
}

impl ProposalReviewSummaryTransitionTruth {
    pub fn has_blocking_evidence(&self) -> bool {
        self.blocker_count.is_some_and(|c| c > 0)
            || self.has_blocking_issues
            || self.has_required_changes
    }
}

pub fn proposal_review_summary_v2_validation_error(raw_json: &Value) -> Option<String> {
    let obj = raw_json.as_object()?;
    let checks: &[(&[&str], fn(&Value) -> bool, &str)] = &[
        (&["pass"], Value::is_boolean, "a boolean"),
        (
            &["average_score", "aggregate_score", "min_individual_score"],
            |v| v.as_f64().is_some(),
            "a number",
        ),
        (
            &["blocker_count"],
            |v| v.as_u64().is_some(),
            "a non-negative integer",
        ),
        (
            &[
                "blocking_issues",
                "blocking_required_changes",
                "advisory_follow_ups",
                "recurring_themes",
            ],
            Value::is_array,
            "an array",
        ),
        (&["summary", "decision"], Value::is_string, "a string"),
    ];
    for (fields, pred, kind) in checks {
        for f in *fields {
            if !obj.get(*f).is_some_and(pred) {
                return Some(format!(
                    "proposal_review_summary_v2 field '{f}' must be {kind}"
                ));
            }
        }
    }
    if proposal_review_summary_transition_truth(raw_json).contract_id
        != PROPOSAL_REVIEW_SUMMARY_V2_CONTRACT_ID
    {
        return Some("proposal_review_summary_v2 payload could not be interpreted as a v2 proposal review summary".into());
    }
    proposal_review_summary_transition_truth_conflict(raw_json)
}

pub fn proposal_review_summary_transition_truth(
    raw_json: &Value,
) -> ProposalReviewSummaryTransitionTruth {
    let is_v2 = raw_json.get("blocking_required_changes").is_some()
        || raw_json.get("advisory_follow_ups").is_some();
    let required_key = if is_v2 {
        "blocking_required_changes"
    } else {
        "required_changes"
    };
    ProposalReviewSummaryTransitionTruth {
        contract_id: if is_v2 {
            PROPOSAL_REVIEW_SUMMARY_V2_CONTRACT_ID
        } else {
            "proposal_review_summary_v1"
        }
        .to_string(),
        pass: raw_json.get("pass").and_then(Value::as_bool),
        blocker_count: raw_json.get("blocker_count").and_then(Value::as_u64),
        has_blocking_issues: json_value_has_entries(raw_json.get("blocking_issues")),
        has_required_changes: json_value_has_entries(raw_json.get(required_key)),
        decision: raw_json
            .get("decision")
            .and_then(Value::as_str)
            .map(str::to_string),
    }
}

pub fn proposal_review_summary_transition_truth_conflict(raw_json: &Value) -> Option<String> {
    let truth = proposal_review_summary_transition_truth(raw_json);
    let label = truth.contract_id.as_str();
    let has_blocking = truth.has_blocking_evidence();
    if truth.pass == Some(true) && has_blocking {
        return Some(format!(
            "{label} has pass=true while blocker evidence is non-empty"
        ));
    }
    let req_key = if label == PROPOSAL_REVIEW_SUMMARY_V2_CONTRACT_ID {
        "blocking_required_changes"
    } else {
        "required_changes"
    };
    if truth.pass == Some(false)
        && truth.blocker_count == Some(0)
        && raw_json
            .get("blocking_issues")
            .is_some_and(json_value_is_empty_collection)
        && raw_json
            .get(req_key)
            .is_some_and(json_value_is_empty_collection)
    {
        return Some(format!(
            "{label} has pass=false while blocker evidence is explicitly empty"
        ));
    }
    if let Some(decision) = truth.decision.as_deref() {
        let d = decision.to_ascii_lowercase();
        let passes = d.contains("pass") || d.contains("approve") || d.contains("approved");
        let blocks = d.contains("fail")
            || d.contains("block")
            || d.contains("revise")
            || d.contains("changes_required");
        if passes && (truth.pass == Some(false) || has_blocking) {
            return Some(format!(
                "{label} decision indicates pass while authoritative fields block"
            ));
        }
        if blocks && truth.pass == Some(true) && !has_blocking {
            return Some(format!(
                "{label} decision indicates blocking while authoritative fields pass"
            ));
        }
    }
    None
}

fn json_value_has_entries(value: Option<&Value>) -> bool {
    match value {
        Some(Value::Array(items)) => !items.is_empty(),
        Some(Value::Object(entries)) => !entries.is_empty(),
        Some(Value::String(s)) => !s.trim().is_empty(),
        Some(Value::Bool(true)) => true,
        Some(Value::Number(n)) => n.as_u64().is_some_and(|c| c > 0),
        _ => false,
    }
}

fn json_value_is_empty_collection(value: &Value) -> bool {
    matches!(value, Value::Array(v) if v.is_empty())
        || matches!(value, Value::Object(m) if m.is_empty())
}

impl Default for DegradedOutputPolicy {
    fn default() -> Self {
        Self {
            mode: DegradedOutputPolicyMode::Deny,
            contracts: Vec::new(),
            failure_kinds: Vec::new(),
            max_settlement: Some(FailedExecutionSettlement::ValidOutputsFromFailedExecution),
        }
    }
}

impl DegradedOutputPolicy {
    pub fn allow_valid_contract_outputs(
        contracts: Vec<String>,
        failure_kinds: Vec<String>,
    ) -> Result<Self, String> {
        if contracts.is_empty() {
            return Err("allow_valid_contract_outputs requires at least one contract".into());
        }
        Ok(Self {
            mode: DegradedOutputPolicyMode::AllowValidContractOutputs,
            contracts,
            failure_kinds,
            max_settlement: Some(FailedExecutionSettlement::ValidOutputsFromFailedExecution),
        })
    }

    pub fn allows(
        &self,
        contract_id: &str,
        failure_kind: &str,
        settlement: FailedExecutionSettlement,
    ) -> bool {
        self.mode == DegradedOutputPolicyMode::AllowValidContractOutputs
            && self.max_settlement == Some(settlement)
            && self.contracts.iter().any(|i| i == contract_id)
            && (self.failure_kinds.is_empty()
                || self.failure_kinds.iter().any(|i| i == failure_kind))
    }
}

include!("implementation_self_assessment_contract.rs");
