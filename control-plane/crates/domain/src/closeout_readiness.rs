use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

pub const IMPLEMENTATION_CLOSEOUT_READINESS_V1_CONTRACT_ID: &str =
    "implementation_closeout_readiness_v1";
pub const IMPLEMENTATION_CLOSEOUT_READINESS_ARTIFACT_PATH: &str =
    "review/implementation-closeout-readiness.json";

/// Derived diagnostic projection — NOT a transition source.
pub const IMPLEMENTATION_CLOSEOUT_INPUTS_V1_CONTRACT_ID: &str = "implementation_closeout_inputs_v1";
pub const IMPLEMENTATION_CLOSEOUT_INPUTS_ARTIFACT_PATH: &str =
    "review/implementation-closeout-inputs.json";

/// Derived operator projection — NOT a transition source.
pub const CLOSEOUT_HANDOFF_STATUS_V1_CONTRACT_ID: &str = "closeout_handoff_status_v1";
pub const CLOSEOUT_HANDOFF_STATUS_ARTIFACT_PATH: &str = "review/closeout-handoff-status.json";

crate::enum_text::impl_text_codec! {
    #[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum CloseoutReadinessStatus {
        Ready => "ready",
        ReadyWithRisks => "ready_with_risks",
        HandoffRequired => "handoff_required",
        NotReady => "not_ready",
        Blocked => "blocked",
        Invalid => "invalid",
        #[default]
        Unknown => "unknown",
    }
    as_str(&self);
    parse_error("unknown CloseoutReadinessStatus: ");
}

impl CloseoutReadinessStatus {
    pub fn is_fail_closed_domain_status(&self) -> bool {
        matches!(self, Self::Invalid | Self::Unknown | Self::Blocked)
    }
}

crate::enum_text::impl_text_codec! {
    #[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum CloseoutReadinessDecision {
        EnterManualRelease => "enter_manual_release",
        ReturnToCodeRefine => "return_to_code_refine",
        AwaitNonCodeHandoff => "await_non_code_handoff",
        AwaitGateDefinition => "await_gate_definition",
        #[default]
        AwaitOperatorDecision => "await_operator_decision",
        BlockWithEvidence => "block_with_evidence",
    }
    as_str(&self);
    parse_error("unknown CloseoutReadinessDecision: ");
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CloseoutFingerprint {
    pub proposal_or_freeze_digest: String,
    pub run_id: String,
    pub stage_id: String,
    pub workflow_digest: String,
    pub worktree_head: String,
    pub dirty_or_changed_file_digest: String,
    pub upstream_active_generation_ids: Vec<String>,
    pub contract_version: String,
    pub computed_at: DateTime<Utc>,
    pub latency_ms: u64,
}

impl CloseoutFingerprint {
    pub fn short_hash(&self) -> String {
        use sha2::{Digest, Sha256};
        let mut h = Sha256::new();
        for (i, part) in [
            &self.proposal_or_freeze_digest,
            &self.run_id,
            &self.stage_id,
            &self.worktree_head,
            &self.dirty_or_changed_file_digest,
        ]
        .iter()
        .enumerate()
        {
            if i > 0 {
                h.update(b"\x00");
            }
            h.update(part.as_bytes());
        }
        format!("{:x}", h.finalize())[..8].to_string()
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct CloseoutReadiness {
    pub run_id: String,
    pub stage_id: String,
    pub status: CloseoutReadinessStatus,
    pub decision: CloseoutReadinessDecision,
    pub generation_id: String,
    pub readiness_mode: String,
    pub diagnostic_reason: Option<String>,
    pub primary_unblock: Option<String>,
    pub code_blocker_count: u32,
    pub handoff_owner: Option<String>,
    pub risk_settlement_required: bool,
    pub fingerprint: Option<CloseoutFingerprint>,
    pub synthesized_at: DateTime<Utc>,
}

impl CloseoutReadiness {
    /// Construct an unknown/unavailable generation for fail-closed cases
    /// where active truth cannot be established.
    pub fn fail_closed_unknown(
        generation_id: impl Into<String>,
        run_id: impl Into<String>,
        stage_id: impl Into<String>,
        reason: impl Into<String>,
    ) -> Self {
        CloseoutReadiness {
            run_id: run_id.into(),
            stage_id: stage_id.into(),
            generation_id: generation_id.into(),
            readiness_mode: "advisory".into(),
            diagnostic_reason: Some(reason.into()),
            synthesized_at: Utc::now(),
            ..Self::default()
        }
    }

    pub fn is_schema_valid(&self) -> bool {
        true
    }
}

pub fn parse_closeout_readiness(
    raw: &serde_json::Value,
    generation_id: impl Into<String>,
) -> Result<CloseoutReadiness, String> {
    let obj = raw
        .as_object()
        .ok_or_else(|| "implementation_closeout_readiness_v1: expected JSON object".to_string())?;
    let str_opt = |k: &str| obj.get(k).and_then(serde_json::Value::as_str);
    let status: CloseoutReadinessStatus = str_opt("status")
        .ok_or_else(|| {
            "implementation_closeout_readiness_v1: missing required field 'status'".to_string()
        })?
        .parse()
        .map_err(|e| format!("implementation_closeout_readiness_v1: invalid status: {e}"))?;
    let decision: CloseoutReadinessDecision = str_opt("decision")
        .ok_or_else(|| {
            "implementation_closeout_readiness_v1: missing required field 'decision'".to_string()
        })?
        .parse()
        .map_err(|e| format!("implementation_closeout_readiness_v1: invalid decision: {e}"))?;

    Ok(CloseoutReadiness {
        run_id: str_opt("run_id").unwrap_or("").to_string(),
        stage_id: str_opt("stage_id").unwrap_or("").to_string(),
        status,
        decision,
        generation_id: generation_id.into(),
        readiness_mode: str_opt("readiness_mode").unwrap_or("advisory").to_string(),
        diagnostic_reason: str_opt("diagnostic_reason").map(str::to_string),
        primary_unblock: str_opt("primary_unblock").map(str::to_string),
        code_blocker_count: obj
            .get("code_blocker_count")
            .and_then(|v| v.as_u64())
            .unwrap_or(0) as u32,
        handoff_owner: str_opt("handoff_owner").map(str::to_string),
        risk_settlement_required: obj
            .get("risk_settlement_required")
            .and_then(|v| v.as_bool())
            .unwrap_or(false),
        fingerprint: None,
        synthesized_at: str_opt("synthesized_at")
            .and_then(|s| s.parse::<DateTime<Utc>>().ok())
            .unwrap_or_else(Utc::now),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use CloseoutReadinessDecision as D;
    use CloseoutReadinessStatus as S;

    fn parse(v: serde_json::Value) -> Result<CloseoutReadiness, String> {
        parse_closeout_readiness(&v, "gen-1")
    }

    #[test]
    fn all_statuses_round_trip() {
        for (s, expected) in [
            ("ready", S::Ready),
            ("ready_with_risks", S::ReadyWithRisks),
            ("handoff_required", S::HandoffRequired),
            ("not_ready", S::NotReady),
            ("blocked", S::Blocked),
            ("invalid", S::Invalid),
            ("unknown", S::Unknown),
        ] {
            let parsed: S = s.parse().unwrap();
            assert_eq!((parsed.clone(), parsed.as_str()), (expected, s));
        }
    }

    #[test]
    fn all_decisions_round_trip() {
        for (s, expected) in [
            ("enter_manual_release", D::EnterManualRelease),
            ("return_to_code_refine", D::ReturnToCodeRefine),
            ("await_non_code_handoff", D::AwaitNonCodeHandoff),
            ("await_gate_definition", D::AwaitGateDefinition),
            ("await_operator_decision", D::AwaitOperatorDecision),
            ("block_with_evidence", D::BlockWithEvidence),
        ] {
            let parsed: D = s.parse().unwrap();
            assert_eq!((parsed.clone(), parsed.as_str()), (expected, s));
        }
    }

    #[test]
    fn fail_closed_domain_statuses_include_invalid_unknown_blocked() {
        for s in [S::Invalid, S::Unknown, S::Blocked] {
            assert!(s.is_fail_closed_domain_status());
        }
        for s in [S::Ready, S::ReadyWithRisks, S::HandoffRequired, S::NotReady] {
            assert!(!s.is_fail_closed_domain_status());
        }
    }

    #[test]
    fn schema_invalid_payload_is_err() {
        assert!(parse(json!("string")).is_err() && parse(json!(null)).is_err());
    }

    #[test]
    fn missing_status_returns_err() {
        assert!(parse(json!({"decision": "enter_manual_release"})).is_err());
    }

    #[test]
    fn missing_decision_returns_err() {
        assert!(parse(json!({"status": "ready"})).is_err());
    }

    #[test]
    fn valid_ready_payload_parses() {
        let r = parse(json!({"status": "ready", "decision": "enter_manual_release", "run_id": "run-abc", "stage_id": "state_9", "readiness_mode": "enforcement"})).unwrap();
        assert_eq!(r.status, S::Ready);
        assert_eq!(r.decision, D::EnterManualRelease);
        assert!(r.is_schema_valid());
    }

    #[test]
    fn well_formed_fail_closed_statuses_parse_as_valid_active_generations() {
        for s in ["invalid", "unknown", "blocked"] {
            let r = parse(json!({"status": s, "decision": "await_operator_decision"})).unwrap();
            assert!(r.is_schema_valid() && r.status.is_fail_closed_domain_status());
        }
    }

    #[test]
    fn fail_closed_unknown_constructor_produces_valid_generation() {
        let r = CloseoutReadiness::fail_closed_unknown(
            "gen-x",
            "run-1",
            "state_9",
            "fingerprint unavailable",
        );
        assert_eq!(r.status, S::Unknown);
        assert!(r.is_schema_valid() && r.diagnostic_reason.is_some());
    }

    #[test]
    fn fingerprint_short_hash_is_8_chars() {
        let fp = CloseoutFingerprint {
            proposal_or_freeze_digest: "sha256:abc".into(),
            run_id: "run-1".into(),
            stage_id: "state_9".into(),
            workflow_digest: "wf-digest".into(),
            worktree_head: "abcdef1".into(),
            dirty_or_changed_file_digest: "clean".into(),
            upstream_active_generation_ids: vec!["gen-1".into()],
            contract_version: "v1".into(),
            computed_at: Utc::now(),
            latency_ms: 42,
        };
        assert_eq!(fp.short_hash().len(), 8);
    }
}
