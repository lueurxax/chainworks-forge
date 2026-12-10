use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, Duration, Utc};
use serde::Deserialize;

use super::{digest, valid_digest, MISSING_EVIDENCE};

const MAX_RECEIPT_BYTES: usize = 64 * 1024;
const MAX_RECEIPT_AGE_DAYS: i64 = 30;

pub fn compiled_source_sha256() -> &'static str {
    // The existing Rust build fingerprint binds the complete native harness
    // and source tree linked into the daemon, including the P114 gate entry.
    env!("CHAINWORKS_REVIEW_STORAGE_COMPILED_SOURCE")
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Receipt {
    pub body: String,
    pub sha256: String,
}

#[derive(Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct Scope {
    build_sha256: String,
    pub workflow_sha256: String,
    pub catalog_sha256: String,
}

impl Scope {
    fn valid(&self) -> bool {
        valid_digest(&self.build_sha256)
            && valid_digest(&self.workflow_sha256)
            && valid_digest(&self.catalog_sha256)
    }
}

#[derive(Debug, thiserror::Error)]
pub(super) enum EvidenceError {
    #[error("p114_receipt_digest_mismatch")]
    Tampered,
    #[error("p114_receipt_stale_or_wrong_build")]
    Stale,
    #[error("p114_receipt_invalid")]
    Invalid,
    #[error("{0}")]
    Hold(&'static str),
}

impl EvidenceError {
    pub fn readback(&self) -> (&'static str, &'static str) {
        match self {
            Self::Tampered => ("tamper_detected", "p114_receipt_digest_mismatch"),
            Self::Stale => ("stale", "p114_receipt_stale_or_wrong_build"),
            Self::Invalid => ("fail", MISSING_EVIDENCE),
            Self::Hold(reason) => ("fail", reason),
        }
    }
}

pub(super) const GATE_CHECKS: [&str; 7] = [
    "p114_stock_writer_restore_unproven",
    "p114_current_coverage_or_write_authority_invalid",
    "p114_draft_base_or_input_generation_stale",
    "p114_accepted_bundle_mixed_or_publication_unproven",
    "p114_provider_repair_mode_unsafe",
    MISSING_EVIDENCE,
    "p114_sensitive_diagnostic_reflection",
];

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Check {
    outcome: String,
    artifact_sha256: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Gate {
    schema_version: String,
    source: Scope,
    completed_at: DateTime<Utc>,
    checks: BTreeMap<String, Check>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Evaluation {
    duration_ms: u32,
    full: bool,
    coverage_valid: bool,
    evidence_sha256: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Arms {
    links: Evaluation,
    retained: Evaluation,
    new_reviewer: Evaluation,
    text_criterion: Evaluation,
    targeted: Evaluation,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Case {
    defect_kind: String,
    input_sha256: String,
    arms: Arms,
}

impl Case {
    fn valid(&self) -> bool {
        !self.defect_kind.trim().is_empty()
            && self.defect_kind.len() <= 80
            && valid_digest(&self.input_sha256)
            && [
                &self.arms.links,
                &self.arms.retained,
                &self.arms.new_reviewer,
                &self.arms.text_criterion,
                &self.arms.targeted,
            ]
            .into_iter()
            .all(|arm| arm.duration_ms > 0 && valid_digest(&arm.evidence_sha256))
    }

    fn preserves_quality(&self) -> bool {
        [&self.arms.links, &self.arms.retained].into_iter().all(|previous| {
            (!previous.full || self.arms.targeted.full)
                && (!previous.coverage_valid || self.arms.targeted.coverage_valid)
        })
            && (!self.arms.targeted.full || self.arms.targeted.coverage_valid)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Trial {
    schema_version: String,
    source: Scope,
    completed_at: DateTime<Utc>,
    protocol_sha256: String,
    blind_grades_sha256: String,
    primary: BTreeMap<String, Case>,
    // P106-R4 is the known failed baseline, separate from the primary cohort.
    failed_baseline: Case,
    held_out: BTreeMap<String, Case>,
}

impl Trial {
    fn authorizes_promotion(&self) -> bool {
        if self.primary.len() != 3
            || ["P070-R14", "P070-R4", "P106-R5"]
                .into_iter()
                .any(|id| !self.primary.contains_key(id))
            || self.held_out.len() < 2
            || self.held_out.len() > 32
            || !self.failed_baseline.valid()
            || !self.failed_baseline.preserves_quality()
            || self.failed_baseline.arms.links.full
            || !valid_digest(&self.protocol_sha256)
            || !valid_digest(&self.blind_grades_sha256)
        {
            return false;
        }
        let primary = self.primary.values();
        let held_out_kinds = self
            .held_out
            .values()
            .map(|case| case.defect_kind.as_str())
            .collect::<BTreeSet<_>>();
        if held_out_kinds.len() < 2 { return false; }
        let mut baseline_ms = 0u64;
        let mut targeted_ms = 0u64;
        let mut improves = false;
        for case in primary.clone() {
            if !case.valid() || !case.preserves_quality() {
                return false;
            }
            baseline_ms += u64::from(case.arms.links.duration_ms);
            targeted_ms += u64::from(case.arms.targeted.duration_ms);
            improves |= !case.arms.links.full && case.arms.targeted.full;
        }
        improves
            && targeted_ms < baseline_ms
            && self
                .held_out
                .values()
                .all(|case| case.valid() && case.preserves_quality())
            && !primary
                .clone()
                .any(|case| held_out_kinds.contains(case.defect_kind.as_str()))
    }
}

fn parse<T: serde::de::DeserializeOwned>(bytes: &str, expected: &str) -> Result<T, EvidenceError> {
    if bytes.len() > MAX_RECEIPT_BYTES || !valid_digest(expected) || digest(bytes) != expected {
        return Err(EvidenceError::Tampered);
    }
    serde_json::from_str(bytes).map_err(|_| EvidenceError::Invalid)
}

fn fresh(date: DateTime<Utc>, now: DateTime<Utc>) -> bool {
    date <= now && now.signed_duration_since(date) <= Duration::days(MAX_RECEIPT_AGE_DAYS)
}

pub(super) fn check_pair(
    gate_json: &str,
    gate_sha: &str,
    trial_json: &str,
    trial_sha: &str,
    now: DateTime<Utc>,
) -> Result<Scope, EvidenceError> {
    let gate: Gate = parse(gate_json, gate_sha)?;
    let trial: Trial = parse(trial_json, trial_sha)?;
    if gate.schema_version != "p114_behavioral_gate_receipt_v1"
        || trial.schema_version != "p114_matched_trial_receipt_v1"
        || !gate.source.valid()
        || !trial.source.valid()
        || gate.checks.len() != GATE_CHECKS.len()
    {
        return Err(EvidenceError::Invalid);
    }
    if gate.source != trial.source
        || gate.source.build_sha256 != compiled_source_sha256()
        || !fresh(gate.completed_at, now)
        || !fresh(trial.completed_at, now)
    {
        return Err(EvidenceError::Stale);
    }
    for condition in GATE_CHECKS {
        let satisfied = gate
            .checks
            .get(condition)
            .is_some_and(|check| check.outcome == "pass" && valid_digest(&check.artifact_sha256));
        if !satisfied {
            return Err(EvidenceError::Hold(condition));
        }
    }
    if !trial.authorizes_promotion() {
        return Err(EvidenceError::Hold(MISSING_EVIDENCE));
    }
    Ok(gate.source)
}
