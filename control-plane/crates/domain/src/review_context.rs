//! P113 exact provenance and independent review decisions. Author coverage is
//! deliberately separate from a reviewer's verification of an item.
use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::ids::RunId;

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SourceReference {
    pub run_id: RunId,
    pub name: String,
    pub producing_generation: i64,
    pub source_sha256: String,
}

impl SourceReference {
    pub fn validate(&self) -> Result<(), ReviewContextError> {
        if self.name.trim().is_empty()
            || self.producing_generation < 1
            || self.source_sha256.len() != 64
            || !self
                .source_sha256
                .bytes()
                .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
        {
            return Err(ReviewContextError::Invalid("source reference"));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum EvidenceSelector {
    Bytes { start: u64, end: u64 },
    JsonPointer { pointer: String },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EvidenceReference {
    pub source: SourceReference,
    pub selector: EvidenceSelector,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewCriterion {
    pub criterion_id: String,
    pub required: bool,
    pub sources: Vec<EvidenceReference>,
    #[serde(default)]
    pub source_issue_ids: Vec<SourceIssueReference>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceIssueReference {
    pub source: SourceReference,
    pub issue_id: String,
}

/// State asserted by the aggregator. Independent reviewer decisions are stored separately.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewObligation {
    pub required: bool,
    pub owner_class: String,
    pub status: String,
    pub status_basis: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resume_when: Option<String>,
}

pub const REVIEW_OBLIGATION_SCHEMA_VERSION: u32 = 1;

impl ReviewObligation {
    /// Match the frozen external-wait vocabulary used by coverage and writer delivery.
    pub fn is_external_wait(item: &serde_json::Value) -> bool {
        use serde_json::Value;
        let external_evidence = |value: &Value| match value {
            Value::Null => false,
            Value::String(text) => !text.trim().is_empty(),
            Value::Array(values) => !values.is_empty(),
            Value::Object(values) => !values.is_empty(),
            _ => true,
        };
        item["status"].as_str().map(str::trim) == Some("external_hold")
            || item["owner_class"].as_str().map(str::trim) == Some("external_prerequisite_owner")
            || ["external_wait", "external_hold"].iter().any(|key| item.get(key).is_some_and(external_evidence))
    }

    pub fn from_backlog_item(item: &serde_json::Value) -> Result<Self, ReviewContextError> {
        let text = |key: &'static str| {
            item[key]
                .as_str()
                .filter(|s| !s.trim().is_empty())
                .ok_or(ReviewContextError::Invalid(key))
        };
        let status = text("status")?;
        let owner_class = text("owner_class")?;
        for (key, value) in [("status", status), ("owner_class", owner_class)] {
            if value != value.trim() {
                return Err(ReviewContextError::Invalid(key));
            }
        }
        let resume_when = if Self::is_external_wait(item) || item.get("resume_when").is_some() {
            Some(text("resume_when")?.to_owned())
        } else {
            None
        };
        Ok(Self {
            required: item["required"]
                .as_bool()
                .ok_or(ReviewContextError::Invalid("required"))?,
            owner_class: owner_class.to_owned(),
            status: status.to_owned(),
            status_basis: text("status_basis")?.to_owned(),
            resume_when,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewItemRevision {
    pub run_id: RunId,
    pub source_review_pass_id: String,
    pub item_id: String,
    pub item_revision: i64,
    pub previous_item_revision: Option<i64>,
    #[serde(flatten)]
    pub obligation: Option<ReviewObligation>,
    pub criteria: Vec<ReviewCriterion>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum DecisionIssuer {
    Reviewer {
        agent_execution_id: String,
    },
    Policy {
        policy_id: String,
        policy_version: String,
        result_receipt: SourceReference,
    },
}

impl DecisionIssuer {
    /// Stable owner identity. Policy receipt versions are evidence, not a way
    /// to evade the compare-and-swap chain of the same policy owner.
    pub fn owner_key(&self) -> String {
        match self {
            Self::Reviewer { agent_execution_id } => format!("reviewer:{agent_execution_id}"),
            Self::Policy {
                policy_id,
                policy_version,
                ..
            } => {
                serde_json::to_string(&("policy", policy_id, policy_version)).expect("string tuple")
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CriterionAssignment {
    pub item_id: String,
    pub item_revision: i64,
    pub criterion_id: String,
    pub owners: Vec<DecisionIssuer>,
}

/// A server-accepted assignment, never authority supplied by a decision writer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewerScopePlan {
    pub run_id: RunId,
    pub source_review_pass_id: String,
    pub review_pass_id: String,
    pub reviewed_proposal: SourceReference,
    pub items: Vec<ReviewItemRevision>,
    pub assignments: Vec<CriterionAssignment>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CriterionStatus {
    Verified,
    Open,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CriterionResult {
    pub criterion_id: String,
    pub status: CriterionStatus,
    pub basis: String,
    pub evidence: Vec<EvidenceReference>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewItemDecisionV1 {
    pub schema_version: u32,
    pub run_id: RunId,
    pub source_review_pass_id: String,
    pub item_id: String,
    pub item_revision: i64,
    pub reviewed_proposal: SourceReference,
    pub issuer: DecisionIssuer,
    pub review_pass_id: String,
    pub decision_id: String,
    pub expected_previous_decision_id: Option<String>,
    pub criterion_results: Vec<CriterionResult>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewItemStatus {
    Verified,
    Open,
    Unverified,
}

/// All assigned owners must positively verify every required criterion.
/// Missing assignments and omitted results cannot imply success.
pub fn item_status(
    item: &ReviewItemRevision,
    assignments: &[CriterionAssignment],
    decisions: &[ReviewItemDecisionV1],
) -> ReviewItemStatus {
    for decision in decisions {
        if decision.item_id != item.item_id || decision.item_revision != item.item_revision {
            continue;
        }
        if decision.criterion_results.iter().any(|result| {
            result.status == CriterionStatus::Open
                && assignments.iter().any(|assignment| {
                    assignment.item_id == item.item_id
                        && assignment.item_revision == item.item_revision
                        && assignment.criterion_id == result.criterion_id
                        && assignment
                            .owners
                            .iter()
                            .any(|owner| owner.owner_key() == decision.issuer.owner_key())
                })
        }) {
            return ReviewItemStatus::Open;
        }
    }
    let required: Vec<_> = item.criteria.iter().filter(|c| c.required).collect();
    let mut missing = required.is_empty();
    for criterion in required {
        let owners: BTreeSet<_> = assignments
            .iter()
            .filter(|a| {
                a.item_id == item.item_id
                    && a.item_revision == item.item_revision
                    && a.criterion_id == criterion.criterion_id
            })
            .flat_map(|a| a.owners.iter().map(DecisionIssuer::owner_key))
            .collect();
        missing |= owners.is_empty();
        let mut results = BTreeMap::new();
        for decision in decisions {
            if decision.item_id == item.item_id && decision.item_revision == item.item_revision {
                for result in &decision.criterion_results {
                    if result.criterion_id == criterion.criterion_id {
                        results.insert(decision.issuer.owner_key(), result.status);
                    }
                }
            }
        }
        for owner in owners {
            match results.get(&owner) {
                Some(CriterionStatus::Open) => return ReviewItemStatus::Open,
                Some(CriterionStatus::Verified) => {}
                None => missing = true,
            }
        }
    }
    if missing {
        ReviewItemStatus::Unverified
    } else {
        ReviewItemStatus::Verified
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewItemReadback {
    pub item_id: String,
    pub item_revision: i64,
    pub status: ReviewItemStatus,
    /// The selected scope that owns independent decisions for this exact
    /// proposal and item revision. Aggregate publication cannot mint authority.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision_authority: Option<ReviewItemAuthority>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewItemAuthority {
    pub review_pass_id: String,
    pub assignments: Vec<CriterionAssignment>,
    pub current_decisions: Vec<ReviewDecisionRef>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewDecisionRef {
    pub issuer_key: String,
    pub decision_id: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DecisionReceipt {
    pub decision_id: String,
    pub status: ReviewItemStatus,
    pub is_current_revision: bool,
    pub reopened: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewItemEvent {
    pub event_id: i64,
    pub review_pass_id: String,
    pub item_id: String,
    pub item_revision: i64,
    pub reviewed_proposal: SourceReference,
    pub decision_id: String,
    pub previous_status: ReviewItemStatus,
    pub status: ReviewItemStatus,
    pub reopened: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewPassReadback {
    pub source_review_pass_id: String,
    pub review_pass_id: String,
    pub reviewed_proposal: SourceReference,
    pub is_current_revision: bool,
    pub scope_plan: ReviewerScopePlan,
    pub decisions: Vec<ReviewDecisionReadback>,
    pub answered_item_count: u64,
    pub verified_item_count: u64,
    pub reopened_item_count: u64,
    pub items: Vec<ReviewItemReadback>,
    pub history: Vec<ReviewItemEvent>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewDecisionReadback {
    pub decision: ReviewItemDecisionV1,
    pub publication: SourceReference,
    pub receipt: DecisionReceipt,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewContextReadback {
    pub schema_version: u32,
    pub run_id: RunId,
    pub passes: Vec<ReviewPassReadback>,
}

#[derive(Debug, thiserror::Error)]
pub enum ReviewContextError {
    #[error("invalid review context: {0}")]
    Invalid(&'static str),
    #[error("review context record not found")]
    NotFound,
    #[error("review context source integrity mismatch")]
    IntegrityMismatch,
    #[error("review context issuer is not assigned or its execution is not accepted")]
    UnauthorizedIssuer,
    #[error("review context revision conflict")]
    RevisionConflict,
    #[error("review context previous decision conflict")]
    PreviousDecisionConflict,
    #[error("review context delivery payload conflict")]
    ReplayConflict,
}
