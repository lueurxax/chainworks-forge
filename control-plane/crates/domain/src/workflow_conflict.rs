use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

crate::enum_text::text_enums! {
    [#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)] #[serde(rename_all = "snake_case")]]
    [parse_error_auto("Unknown ");];
    #[derive(Default)]
    pub enum WorkflowConflictReason {
        InvalidNextStageHint => "invalid_next_stage_hint",
        #[default] NoDeclarativeTransitionMatched => "no_declarative_transition_matched",
        MultipleDeclarativeTransitionsMatchedWithoutTieBreak => "multiple_declarative_transitions_matched_without_tie_break",
        RequiredArtifactOrFieldMissingForTransition => "required_artifact_or_field_missing_for_transition",
        AggregateTransitionTruthConflicted => "aggregate_transition_truth_conflicted",
        WorkflowConflictUnverifiable => "workflow_conflict_unverifiable",
        ImplementationHandoffUnavailable => "implementation_handoff_unavailable",
    }
    #[derive(Default)]
    pub enum WorkflowConflictStatus {
        #[default] Unresolved => "unresolved", LeadMediationPending => "lead_mediation_pending",
        OperatorConfirmationRequired => "operator_confirmation_required", Resolved => "resolved",
        Superseded => "superseded", TerminalUnverifiable => "terminal_unverifiable",
    }
    #[derive(Default)]
    pub enum CandidateTransitionResult {
        Matched => "matched", #[default] NotMatched => "not_matched", MissingInput => "missing_input",
        InvalidExpression => "invalid_expression", EvaluationError => "evaluation_error",
    }
    pub enum AggregateFieldAuthority {
        TransitionAuthoritative => "transition_authoritative", AdvisoryOnly => "advisory_only",
        ContradictionBearing => "contradiction_bearing", NonAuthoritative => "non_authoritative",
    }
}

macro_rules! impl_graphql_name {
    ($($ty:ident { $($variant:ident => $name:literal),+ $(,)? })+) => {
        $(impl $ty {
            pub fn graphql_name(&self) -> &'static str {
                match self { $(Self::$variant => $name),+ }
            }
        })+
    };
}

impl_graphql_name! {
    WorkflowConflictReason {
        InvalidNextStageHint => "INVALID_NEXT_STAGE_HINT",
        NoDeclarativeTransitionMatched => "NO_DECLARATIVE_TRANSITION_MATCHED",
        MultipleDeclarativeTransitionsMatchedWithoutTieBreak => "MULTIPLE_DECLARATIVE_TRANSITIONS_MATCHED_WITHOUT_TIE_BREAK",
        RequiredArtifactOrFieldMissingForTransition => "REQUIRED_ARTIFACT_OR_FIELD_MISSING_FOR_TRANSITION",
        AggregateTransitionTruthConflicted => "AGGREGATE_TRANSITION_TRUTH_CONFLICTED",
        WorkflowConflictUnverifiable => "WORKFLOW_CONFLICT_UNVERIFIABLE",
        ImplementationHandoffUnavailable => "IMPLEMENTATION_HANDOFF_UNAVAILABLE",
    }
    WorkflowConflictStatus {
        Unresolved => "UNRESOLVED", LeadMediationPending => "LEAD_MEDIATION_PENDING",
        OperatorConfirmationRequired => "OPERATOR_CONFIRMATION_REQUIRED", Resolved => "RESOLVED",
        Superseded => "SUPERSEDED", TerminalUnverifiable => "TERMINAL_UNVERIFIABLE",
    }
    CandidateTransitionResult {
        Matched => "MATCHED", NotMatched => "NOT_MATCHED", MissingInput => "MISSING_INPUT",
        InvalidExpression => "INVALID_EXPRESSION", EvaluationError => "EVALUATION_ERROR",
    }
}

impl WorkflowConflictStatus {
    pub fn is_current_blocking(&self) -> bool {
        matches!(
            self,
            Self::Unresolved | Self::LeadMediationPending | Self::OperatorConfirmationRequired
        )
    }
    pub fn is_terminal_or_operator(&self) -> bool {
        !matches!(self, Self::Unresolved)
    }
}

crate::enum_text::shared_items! {
    [#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]];
    #[derive(Default)]
    pub struct CandidateTransitionEvaluation {
        pub transition_id: String, pub from_state_id: String, pub to_state_id: String,
        pub condition_expression_id: Option<String>, pub result: CandidateTransitionResult,
        pub required_artifacts: Vec<String>, pub missing_artifacts: Vec<String>,
        pub missing_fields: Vec<String>, pub source_artifact_ids: Vec<String>,
        pub source_agent_execution_id: Option<String>, pub sanitized_diagnostic: Option<String>,
    }
    #[derive(Default)]
    pub struct WorkflowConflictRecord {
        pub conflict_id: String, pub conflict_fingerprint: String, pub run_id: String,
        pub stage_execution_id: Option<String>, pub lineage_id: Option<String>,
        pub current_state_id: String, pub reason: WorkflowConflictReason, pub operator_label: String,
        pub status: WorkflowConflictStatus, pub candidate_transitions: Vec<CandidateTransitionEvaluation>,
        pub candidate_transition_hash: String, pub advisory_evidence_refs: Vec<String>,
        pub lead_agent_id: Option<String>, pub mediation_record_id: Option<String>,
        pub created_at: DateTime<Utc>, pub updated_at: DateTime<Utc>,
        pub resolved_at: Option<DateTime<Utc>>, pub superseded_by_conflict_id: Option<String>,
        pub resolution_record_json: Option<serde_json::Value>, pub terminal_failure_reason: Option<String>,
        pub diagnostic_redaction_tier: String,
    }
    pub struct WorkflowAdvisoryRejectionRecord {
        pub rejection_id: String, pub run_id: String, pub stage_execution_id: Option<String>,
        pub lineage_id: Option<String>, pub current_state_id: String, pub selected_transition_id: String,
        pub selected_next_state_id: String, pub advisory_next_stage_hint: Option<String>,
        pub advisory_next_action: Option<String>, pub advisory_hint_hash: String,
        pub advisory_hint_provenance: Vec<AdvisoryHintExtraction>, pub graph_membership_result: String,
        pub created_at: DateTime<Utc>,
    }
    pub struct ImplementationHandoffStatus {
        pub schema_version: String, pub run_id: String, pub current_state_id: String,
        pub task_name: String, pub required_input_artifacts: Vec<String>,
        pub available_input_artifacts: Vec<String>, pub missing_input_artifacts: Vec<String>,
        pub approved_proposal_present: bool,
        #[serde(default)] pub approved_proposal_artifact_id: Option<String>,
        #[serde(default)] pub approved_proposal_digest: Option<String>,
        pub worktree_root: Option<String>, pub workspace_root: String, pub artifact_root: String,
        pub code_writer_start_status: String, pub status: String,
        #[serde(default)] pub missing_handoff_outputs: Vec<String>,
        #[serde(default)] pub last_handoff_agent_execution_id: Option<String>,
        #[serde(default)] pub retryable_from: Option<String>,
        #[serde(default)] pub blocked_before_code_reason: Option<String>,
        pub updated_at: DateTime<Utc>,
    }
    pub struct WorkflowTransitionCursorRecord {
        pub schema_version: String, pub run_id: String, pub current_state_id: String,
        pub cursor_status: String, pub resume_policy: String, pub selected_transition_id: Option<String>,
        pub selected_next_state_id: Option<String>, pub conflict_id: Option<String>,
        pub conflict_fingerprint: Option<String>, pub candidate_transition_hash: Option<String>,
        pub terminal_failure_reason: Option<String>, pub updated_at: DateTime<Utc>,
    }
    pub struct AdvisoryHintExtraction {
        pub source_artifact_id: String, pub source_agent_execution_id: Option<String>,
        pub advisory_path: String, pub raw_value_hash: String, pub redacted_value: Option<String>,
        pub graph_membership_result: String, pub superseded_by_projection: bool,
        pub included_in_candidate_transition_hash: bool,
    }
    pub struct AggregateFieldAuthorityEntry {
        pub contract_id: String, pub field: String, pub authority: AggregateFieldAuthority,
        pub use_description: String,
    }
}

impl ImplementationHandoffStatus {
    pub const SCHEMA_VERSION: &'static str = "p017_implementation_handoff_status_v1";
}
pub fn transition_id_for(current_state_id: &str, to_state_id: &str, transition_index: usize) -> String {
    format!("{current_state_id}__to__{to_state_id}__{transition_index}")
}

impl WorkflowTransitionCursorRecord {
    pub fn selected(
        run_id: String,
        from: &str,
        transition: &str,
        to: &str,
        candidates: &[CandidateTransitionEvaluation],
    ) -> Self {
        Self {
            schema_version: Self::SCHEMA_VERSION.to_string(),
            run_id,
            current_state_id: from.to_string(),
            cursor_status: "graph_transition_selected".to_string(),
            resume_policy: "continue_from_selected_transition".to_string(),
            selected_transition_id: Some(transition.to_string()),
            selected_next_state_id: Some(to.to_string()),
            conflict_id: None,
            conflict_fingerprint: None,
            candidate_transition_hash: Some(candidate_transition_hash(candidates)),
            terminal_failure_reason: None,
            updated_at: Utc::now(),
        }
    }
    pub const SCHEMA_VERSION: &'static str = "p017_workflow_transition_cursor_v1";
}

pub fn classify_workflow_conflict_reason(
    candidates: &[CandidateTransitionEvaluation],
) -> Option<WorkflowConflictReason> {
    let matched = candidates
        .iter()
        .filter(|c| c.result == CandidateTransitionResult::Matched)
        .count();
    if matched == 1 {
        None
    } else if matched > 1 {
        Some(WorkflowConflictReason::MultipleDeclarativeTransitionsMatchedWithoutTieBreak)
    } else if candidates.iter().any(|c| {
        matches!(
            c.result,
            CandidateTransitionResult::InvalidExpression
                | CandidateTransitionResult::EvaluationError
        )
    }) {
        Some(WorkflowConflictReason::WorkflowConflictUnverifiable)
    } else if candidates
        .iter()
        .any(|c| c.result == CandidateTransitionResult::MissingInput)
    {
        Some(WorkflowConflictReason::RequiredArtifactOrFieldMissingForTransition)
    } else {
        Some(WorkflowConflictReason::NoDeclarativeTransitionMatched)
    }
}

pub fn candidate_transition_hash(candidates: &[CandidateTransitionEvaluation]) -> String {
    sha256_prefixed_json(candidates)
}

pub fn workflow_conflict_fingerprint(
    run_id: &str,
    current_state_id: &str,
    reason: &WorkflowConflictReason,
    candidate_transition_hash: &str,
    advisory_evidence_refs: &[String],
) -> String {
    #[derive(Serialize)]
    struct FingerprintInput<'a> {
        schema: &'static str,
        run_id: &'a str,
        current_state_id: &'a str,
        reason: &'a WorkflowConflictReason,
        candidate_transition_hash: &'a str,
        advisory_evidence_refs: Vec<&'a str>,
    }
    let mut advisory_refs: Vec<&str> = advisory_evidence_refs.iter().map(String::as_str).collect();
    advisory_refs.sort_unstable();
    sha256_prefixed_json(&FingerprintInput {
        schema: "workflow_conflict_fingerprint_v1",
        run_id,
        current_state_id,
        reason,
        candidate_transition_hash,
        advisory_evidence_refs: advisory_refs,
    })
}

pub fn workflow_conflict_suggested_operator_action(
    record: &WorkflowConflictRecord,
) -> Option<&'static str> {
    (record.reason == WorkflowConflictReason::NoDeclarativeTransitionMatched
        && record.candidate_transitions.iter().any(|c| {
            c.result == CandidateTransitionResult::NotMatched
                && c.sanitized_diagnostic
                    .as_deref()
                    .is_some_and(|d| d.contains("Loop budget exhausted"))
        }))
    .then_some("choose_transition_or_provide_refine_instruction")
}

fn sha256_prefixed_json<T: Serialize + ?Sized>(value: &T) -> String {
    let json = serde_json::to_vec(value).expect("workflow conflict hash payload should serialize");
    format!("sha256:{:x}", Sha256::digest(json))
}

fn authority_table(
    contract_id: &str,
    entries: &[(&str, AggregateFieldAuthority, &str)],
) -> Vec<AggregateFieldAuthorityEntry> {
    entries
        .iter()
        .map(|(field, authority, desc)| AggregateFieldAuthorityEntry {
            contract_id: contract_id.to_string(),
            field: (*field).to_string(),
            authority: authority.clone(),
            use_description: (*desc).to_string(),
        })
        .collect()
}

fn shared_review_authority_prefix(
    remediation_field: &'static str,
) -> Vec<(&'static str, AggregateFieldAuthority, &'static str)> {
    use AggregateFieldAuthority::*;
    vec![
        (
            "pass",
            TransitionAuthoritative,
            "Primary pass/fail branch input for review-loop transitions.",
        ),
        (
            "blocker_count",
            TransitionAuthoritative,
            "Confirms whether failed review must route to refinement.",
        ),
        (
            "blocking_issues",
            TransitionAuthoritative,
            "Provides blocker presence and issue refs for failed-review transition conditions.",
        ),
        (
            remediation_field,
            TransitionAuthoritative,
            "Provides concrete blocker/remediation evidence for failed-review transition conditions.",
        ),
        (
            "decision",
            ContradictionBearing,
            "May indicate internal aggregate inconsistency when it conflicts with pass, blocker_count, or blocking_issues.",
        ),
    ]
}

const OPERATOR_EXPLANATION_DESC: &str = "Operator explanation only; not transition input.";

pub fn proposal_review_summary_v1_field_authority(field: &str) -> Option<AggregateFieldAuthority> {
    Some(match field {
        "pass" | "blocker_count" | "blocking_issues" | "required_changes" => {
            AggregateFieldAuthority::TransitionAuthoritative
        }
        "decision" => AggregateFieldAuthority::ContradictionBearing,
        "next_action" | "next_stage" => AggregateFieldAuthority::AdvisoryOnly,
        "summary" => AggregateFieldAuthority::NonAuthoritative,
        _ => return None,
    })
}

pub fn proposal_review_summary_v1_authority_table() -> Vec<AggregateFieldAuthorityEntry> {
    use AggregateFieldAuthority::*;
    let mut rows = shared_review_authority_prefix("required_changes");
    rows.extend([
        (
            "next_action",
            AdvisoryOnly,
            "Recorded as advisory transition evidence; never selects a graph transition alone.",
        ),
        (
            "next_stage",
            AdvisoryOnly,
            "Graph membership is checked for advisory rejection evidence; absent states never become legal transitions.",
        ),
        ("summary", NonAuthoritative, OPERATOR_EXPLANATION_DESC),
    ]);
    authority_table("proposal_review_summary_v1", &rows)
}

pub fn proposal_review_summary_v2_field_authority(field: &str) -> Option<AggregateFieldAuthority> {
    Some(match field {
        "pass" | "blocker_count" | "blocking_issues" | "blocking_required_changes" => {
            AggregateFieldAuthority::TransitionAuthoritative
        }
        "decision" => AggregateFieldAuthority::ContradictionBearing,
        "advisory_follow_ups" => AggregateFieldAuthority::AdvisoryOnly,
        "summary" | "recurring_themes" => AggregateFieldAuthority::NonAuthoritative,
        _ => return None,
    })
}

pub fn proposal_review_summary_v2_authority_table() -> Vec<AggregateFieldAuthorityEntry> {
    use AggregateFieldAuthority::*;
    let mut rows = shared_review_authority_prefix("blocking_required_changes");
    rows.extend([
        (
            "advisory_follow_ups",
            AdvisoryOnly,
            "Carries non-blocking implementation follow-ups without affecting graph transitions.",
        ),
        ("summary", NonAuthoritative, OPERATOR_EXPLANATION_DESC),
        (
            "recurring_themes",
            NonAuthoritative,
            OPERATOR_EXPLANATION_DESC,
        ),
    ]);
    authority_table("proposal_review_summary_v2", &rows)
}
