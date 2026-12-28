use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::ids::{AgentExecutionId, RunId, StageExecutionId};

macro_rules! string_id {
    ($name:ident $(; $($extra:item)*)?) => {
        #[derive(Clone, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
        pub struct $name(String);
        impl $name {
            pub fn new() -> Self { Self(uuid::Uuid::new_v4().to_string()) }
            $($($extra)*)?
        }
        impl Default for $name { fn default() -> Self { Self::new() } }
        impl std::fmt::Display for $name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.write_str(&self.0) }
        }
        impl AsRef<str> for $name { fn as_ref(&self) -> &str { &self.0 } }
    };
}

string_id! { SideEffectId; pub fn from_str(s: &str) -> Self { Self(s.to_owned()) } }
string_id! {
    SideEffectAttemptId;
    pub fn from_string(s: String) -> Self { Self(s) }
    pub fn from_str(s: &str) -> Self { Self(s.to_owned()) }
}
string_id!(SideEffectSettlementId);

crate::enum_text::text_enums! {
    [#[derive(Clone, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)] #[serde(rename_all = "snake_case")]]
    [test_pairs(ALL); parse_error_auto("unknown ");];
    pub enum EffectKind {
        GitCommit => "git_commit", GitPush => "git_push", BuildArchive => "build_archive",
        ConnectUpload => "connect_upload", TagCreate => "tag_create", ArtifactPublish => "artifact_publish",
    }
    pub enum SideEffectStatus {
        Prepared => "prepared", Executing => "executing", ExternallyObserved => "externally_observed",
        NeedsReconciliation => "needs_reconciliation", Settled => "settled", Reconciled => "reconciled",
        Conflict => "conflict", Unrecoverable => "unrecoverable",
    }
}

impl EffectKind {
    pub fn is_wired(&self) -> bool {
        matches!(
            self,
            Self::GitCommit | Self::GitPush | Self::BuildArchive | Self::ConnectUpload
        )
    }
    pub fn lease_ttl_seconds(&self) -> i64 {
        match self {
            Self::BuildArchive | Self::ConnectUpload => 60,
            Self::GitCommit | Self::TagCreate | Self::GitPush | Self::ArtifactPublish => 30,
        }
    }
    pub fn deadline_seconds(&self) -> i64 {
        match self {
            Self::GitCommit | Self::TagCreate => 60,
            Self::GitPush | Self::ArtifactPublish => 120,
            Self::BuildArchive => 7200,
            Self::ConnectUpload => 3600,
        }
    }
}

impl SideEffectStatus {
    pub fn is_terminal(&self) -> bool {
        matches!(
            self,
            Self::Settled | Self::Reconciled | Self::Conflict | Self::Unrecoverable
        )
    }
    pub fn is_unresolved(&self) -> bool {
        !matches!(self, Self::Settled | Self::Reconciled)
    }
    pub fn can_transition_to(&self, next: &SideEffectStatus) -> bool {
        use SideEffectStatus::*;
        matches!(
            (self, next),
            (Prepared, Executing | NeedsReconciliation)
                | (
                    Executing,
                    ExternallyObserved | NeedsReconciliation | Settled | Conflict | Unrecoverable
                )
                | (ExternallyObserved, Settled | NeedsReconciliation)
                | (
                    NeedsReconciliation,
                    Reconciled | Conflict | Unrecoverable | Settled
                )
                | (Conflict, Reconciled | Unrecoverable)
                | (Unrecoverable, Reconciled)
        )
    }
}

crate::enum_text::shared_items! {
    [#[derive(Clone, Debug)]];
    pub struct SideEffect {
        pub id: SideEffectId, pub run_id: RunId, pub stage_execution_id: StageExecutionId,
        pub agent_execution_id: Option<AgentExecutionId>, pub effect_kind: EffectKind,
        pub target_key: String, pub idempotency_key: String, pub idempotency_key_version: i64,
        pub request_fingerprint: String, pub request_fingerprint_version: i64,
        pub status: SideEffectStatus, pub owner_instance_id: Option<String>,
        pub lease_acquired_at: Option<DateTime<Utc>>, pub lease_renewed_at: Option<DateTime<Utc>>,
        pub lease_expires_at: Option<DateTime<Utc>>, pub deadline_at: Option<DateTime<Utc>>,
        pub external_write_started_at: Option<DateTime<Utc>>, pub external_write_attempted: bool,
        pub attempt_budget_remaining: i64, pub expected_evidence_json: Option<String>,
        pub observed_evidence_summary_json: Option<String>, pub evidence_root: Option<String>,
        pub last_error_kind: Option<String>, pub last_error: Option<String>,
        pub settlement_txn_id: Option<String>, pub created_at: DateTime<Utc>, pub updated_at: DateTime<Utc>,
    }
    pub struct SideEffectAttempt {
        pub id: SideEffectAttemptId, pub side_effect_id: SideEffectId, pub attempt_number: i64,
        pub attempt_kind: String, pub owner_instance_id: String, pub started_at: DateTime<Utc>,
        pub completed_at: Option<DateTime<Utc>>, pub deadline_at: Option<DateTime<Utc>>,
        pub exit_status: Option<String>, pub stdout_path: Option<String>, pub stderr_path: Option<String>,
        pub trace_path: Option<String>, pub observed_evidence_summary_json: Option<String>,
        pub error_kind: Option<String>, pub error: Option<String>,
    }
    pub struct SideEffectSettlement {
        pub id: SideEffectSettlementId, pub side_effect_id: SideEffectId,
        pub settlement_status: SideEffectStatus, pub settlement_source: String,
        pub receipt_artifact_id: Option<String>, pub reconciliation_report_artifact_id: Option<String>,
        pub applied_at: DateTime<Utc>, pub applied_by: Option<String>, pub disposition_id: Option<String>,
        pub settlement_attempt_id: Option<SideEffectAttemptId>, pub decision_json: Option<String>,
        pub decision_json_hash: Option<String>,
    }
    pub struct PrepareEffectIntent {
        pub run_id: RunId, pub stage_execution_id: StageExecutionId,
        pub agent_execution_id: Option<AgentExecutionId>, pub effect_kind: EffectKind,
        pub target_key: String, pub idempotency_key: String, pub idempotency_key_version: i64,
        pub request_fingerprint: String, pub request_fingerprint_version: i64,
        pub expected_evidence_json: Option<String>, pub evidence_root: Option<String>,
        pub deadline_at: Option<DateTime<Utc>>,
    }
    #[derive(Serialize, Deserialize)]
    pub struct RequiresEffectReconciliationEnvelope {
        pub schema_version: String, pub error: String, pub run_id: String,
        pub stage_execution_id: String, pub agent_execution_id: Option<String>,
        pub effect_ids: Vec<String>, pub reason: ReconciliationBlockReason,
        pub retry_forbidden: bool, pub recommended_mcp_tool: String,
        pub projection_updated_at: Option<String>,
    }
}

pub fn derive_idempotency_key(
    effect_kind: &EffectKind,
    run_id: &RunId,
    stage_execution_id: &StageExecutionId,
    agent_execution_id: Option<&AgentExecutionId>,
    target_key: &str,
    intent_version: u32,
) -> String {
    use sha2::{Digest, Sha256};
    let agent = agent_execution_id
        .map(ToString::to_string)
        .unwrap_or_default();
    let input = format!(
        "p078:v1:{effect_kind}:{run_id}:{stage_execution_id}:{agent}:{target_key}:{intent_version}"
    );
    format!(
        "p078:v{intent_version}:{:x}",
        Sha256::digest(input.as_bytes())
    )
}

impl RequiresEffectReconciliationEnvelope {
    pub fn new(
        run_id: &RunId,
        stage_execution_id: &StageExecutionId,
        agent_execution_id: Option<&AgentExecutionId>,
        effect_ids: Vec<String>,
        reason: ReconciliationBlockReason,
    ) -> Self {
        Self {
            schema_version: "requires_effect_reconciliation_v1".into(),
            error: "requires_effect_reconciliation".into(),
            run_id: run_id.to_string(),
            stage_execution_id: stage_execution_id.to_string(),
            agent_execution_id: agent_execution_id.map(|a| a.to_string()),
            effect_ids,
            reason,
            retry_forbidden: true,
            recommended_mcp_tool: "effects.inspect or effects.reconcile".into(),
            projection_updated_at: None,
        }
    }
}

crate::enum_text::impl_text_codec! {
    #[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum ReconciliationBlockReason {
        UnresolvedPrepared => "unresolved_prepared", UnresolvedExecuting => "unresolved_executing",
        ExternallyObservedPending => "externally_observed_pending",
        NeedsReconciliation => "needs_reconciliation", Conflict => "conflict",
        Unrecoverable => "unrecoverable", LedgerReadbackError => "ledger_readback_error",
    }
}

/// Every logical step of a versioned release owns one key with this prefix.
pub const NATIVE_RELEASE_KEY_PREFIX: &str = "forge-release-v1:";
/// The operator checked that the operation never happened.
pub const DECISION_NOT_PERFORMED: &str = "not_performed";
/// The `decision` values of `side_effect_decision_v1`.
pub const OPERATOR_DECISIONS: &[&str] = &[
    "reconciled",
    "unrecoverable",
    "conflict",
    "cleared",
    "manual_verified",
    DECISION_NOT_PERFORMED,
];

/// Why a command that resolves an effect refuses this decision, with the tool
/// that records it. `conflict` and `unrecoverable` keep the effect unresolved.
pub fn unresolving_decision(decision_json: &str) -> Option<(&'static str, String)> {
    let decision: serde_json::Value = serde_json::from_str(decision_json).ok()?;
    let decision = decision["decision"].as_str()?;
    let tool = match decision {
        "conflict" => "effects.mark_conflict",
        "unrecoverable" => "effects.mark_unrecoverable",
        _ => return None,
    };
    Some((tool, format!("{decision} does not resolve an effect")))
}

impl SideEffect {
    /// Whether this decision lets the step run again, as only `not_performed` does.
    ///
    /// No receiver can show whether a commit or an archive happened, so the
    /// operator's word decides. A push or an upload has a receiver to check, and
    /// a file run records a new key for every attempt.
    pub fn decision_frees_key(
        &self,
        new_status: &SideEffectStatus,
        decision_json: &str,
    ) -> Result<bool, String> {
        let decision: Option<serde_json::Value> = serde_json::from_str(decision_json).ok();
        if decision.is_none_or(|d| d["decision"] != DECISION_NOT_PERFORMED) {
            return Ok(false);
        }
        if *new_status != SideEffectStatus::Reconciled {
            return Err(format!(
                "{DECISION_NOT_PERFORMED} resolves an effect, so it cannot mark one as {new_status}"
            ));
        }
        if !matches!(
            self.effect_kind,
            EffectKind::GitCommit | EffectKind::BuildArchive
        ) || !self.idempotency_key.starts_with(NATIVE_RELEASE_KEY_PREFIX)
        {
            return Err(format!(
                "{DECISION_NOT_PERFORMED} applies only to a git_commit or build_archive of a versioned release, not to {} {}",
                self.effect_kind, self.id
            ));
        }
        // Only the executor sets this before a decision, once it has a receipt.
        if self.settlement_txn_id.is_some() {
            return Err(format!(
                "{DECISION_NOT_PERFORMED} contradicts the ledger: {} {} was settled as performed",
                self.effect_kind, self.id
            ));
        }
        Ok(true)
    }
}

/// Why the ledger refuses an operator command, and which tool to call next.
///
/// `detail` is for the journal and the log. A transport reports the other fields
/// only, because `detail` is internal error text.
#[derive(Clone, Debug, thiserror::Error)]
#[error("{detail}")]
pub struct EffectRefusal {
    /// None when the command itself is wrong, whatever the ledger holds.
    pub effect_id: Option<SideEffectId>,
    pub reason: &'static str,
    pub recommended_mcp_tool: &'static str,
    detail: String,
}

impl EffectRefusal {
    fn new(
        effect_id: Option<&SideEffectId>,
        reason: &'static str,
        recommended_mcp_tool: &'static str,
        detail: impl Into<String>,
    ) -> Self {
        Self {
            effect_id: effect_id.cloned(),
            reason,
            recommended_mcp_tool,
            detail: detail.into(),
        }
    }

    /// The effect has no final decision yet.
    pub fn unresolved(effect: &SideEffectId, detail: impl Into<String>) -> Self {
        Self::new(Some(effect), MCP_ERROR_REQUIRES_RECONCILIATION, "effects.reconcile", detail)
    }

    /// The operator's decision keeps the step from running again, so the run
    /// can only stay held or be cancelled.
    pub fn must_not_run_again(effect: &SideEffectId, detail: impl Into<String>) -> Self {
        Self::new(Some(effect), "effect_must_not_run_again", "runs.cancel", detail)
    }

    /// The release stage has one approval, so its agents cannot be retried alone.
    pub fn retry_whole_stage(detail: impl Into<String>) -> Self {
        Self::new(None, "retry_whole_stage", "stages.retry", detail)
    }

    /// The effect is unresolved, but this decision needs another tool or another value.
    pub fn invalid_decision(
        effect: &SideEffectId,
        recommended_mcp_tool: &'static str,
        detail: impl Into<String>,
    ) -> Self {
        Self::new(Some(effect), MCP_ERROR_INVALID_DISPOSITION, recommended_mcp_tool, detail)
    }

    /// The effect's status, or an earlier use of the request ID, rules the decision out.
    pub fn not_applicable(
        effect: &SideEffectId,
        reason: &'static str,
        detail: impl Into<String>,
    ) -> Self {
        Self::new(Some(effect), reason, "effects.inspect", detail)
    }
}

pub const FEATURE_RELEASE_SIDE_EFFECTS_ENABLED: &str = "CHAINWORKS_RELEASE_SIDE_EFFECTS_ENABLED";
pub const FEATURE_P078_HEURISTIC_RETRY_GUARD_ENABLED: &str =
    "CHAINWORKS_P078_HEURISTIC_RETRY_GUARD_ENABLED";
pub const MCP_ERROR_EFFECT_NOT_FOUND: &str = "effect_not_found";
pub const MCP_ERROR_UNAUTHORIZED: &str = "unauthorized";
pub const MCP_ERROR_INVALID_STATUS_TRANSITION: &str = "invalid_status_transition";
pub const MCP_ERROR_INVALID_DISPOSITION: &str = "invalid_disposition";
pub const MCP_ERROR_DISPOSITION_PAYLOAD_MISMATCH: &str = "disposition_payload_mismatch";
pub const MCP_ERROR_REQUIRES_RECONCILIATION: &str = "requires_effect_reconciliation";
pub const MCP_ERROR_INSUFFICIENT_EVIDENCE: &str = "insufficient_evidence";
pub const MCP_ERROR_CONFLICT: &str = "conflict";
pub const MCP_ERROR_READBACK_UNAVAILABLE: &str = "readback_unavailable";
pub const MCP_ERROR_DEADLINE_EXCEEDED: &str = "deadline_exceeded";
pub const MCP_ERROR_ATTEMPT_BUDGET_EXHAUSTED: &str = "attempt_budget_exhausted";
pub const MCP_ERROR_LEDGER_READBACK_ERROR: &str = "ledger_readback_error";

#[cfg(test)]
mod tests {
    use super::*;
    use EffectKind as K;
    use SideEffectStatus as S;

    fn key(k: &K, r: &RunId, s: &StageExecutionId, target: &str) -> String {
        derive_idempotency_key(k, r, s, None, target, 1)
    }

    #[test]
    fn proposal_078_effect_kind_roundtrip() {
        for (k, s) in K::ALL {
            assert_eq!(
                (s.parse::<K>().unwrap(), k.to_string()),
                (k.clone(), (*s).into())
            );
        }
        assert!("unknown_kind".parse::<K>().is_err());
    }

    #[test]
    fn proposal_078_status_roundtrip() {
        for (st, s) in S::ALL {
            assert_eq!(
                (s.parse::<S>().unwrap(), st.to_string()),
                (st.clone(), (*s).into())
            );
        }
        assert!("unknown_status".parse::<S>().is_err());
    }

    #[test]
    fn proposal_078_terminal_statuses() {
        for (st, _) in S::ALL {
            let exp = matches!(
                st,
                S::Settled | S::Reconciled | S::Conflict | S::Unrecoverable
            );
            assert_eq!(st.is_terminal(), exp);
        }
    }

    #[test]
    fn proposal_078_unresolved_statuses() {
        for (st, _) in S::ALL {
            assert_eq!(
                st.is_unresolved(),
                !matches!(st, S::Settled | S::Reconciled)
            );
        }
    }

    #[test]
    fn proposal_078_legal_transitions() {
        for (a, b, ok) in [
            (S::Prepared, S::Executing, true),
            (S::Prepared, S::NeedsReconciliation, true),
            (S::Prepared, S::Settled, false),
            (S::Executing, S::Settled, true),
            (S::Executing, S::NeedsReconciliation, true),
            (S::Settled, S::Executing, false),
            (S::Conflict, S::Reconciled, true),
            (S::Unrecoverable, S::Reconciled, true),
            (S::Unrecoverable, S::Conflict, false),
            (S::Reconciled, S::Conflict, false),
        ] {
            assert_eq!(a.can_transition_to(&b), ok);
        }
    }

    #[test]
    fn proposal_078_wired_kinds() {
        for (k, _) in K::ALL {
            assert_eq!(
                k.is_wired(),
                !matches!(k, K::TagCreate | K::ArtifactPublish)
            );
        }
    }

    #[test]
    fn proposal_078_idempotency_key_is_stable() {
        let (r, s) = (RunId::new(), StageExecutionId::new());
        assert_eq!(
            key(&K::GitPush, &r, &s, "refs/heads/main"),
            key(&K::GitPush, &r, &s, "refs/heads/main")
        );
    }

    #[test]
    fn proposal_078_idempotency_key_uses_sha256_format() {
        let k = key(
            &K::GitCommit,
            &RunId::new(),
            &StageExecutionId::new(),
            "refs/heads/main",
        );
        let p: Vec<_> = k.splitn(3, ':').collect();
        assert_eq!(&p[..2], &["p078", "v1"]);
        assert!(p[2].len() == 64 && p[2].chars().all(|c| c.is_ascii_hexdigit()));
    }

    #[test]
    fn proposal_078_idempotency_key_differs_by_kind() {
        let (r, s) = (RunId::new(), StageExecutionId::new());
        assert_ne!(
            key(&K::GitCommit, &r, &s, "target"),
            key(&K::GitPush, &r, &s, "target")
        );
    }

    #[test]
    fn proposal_078_reconciliation_envelope_schema_version() {
        let env = RequiresEffectReconciliationEnvelope::new(
            &RunId::new(),
            &StageExecutionId::new(),
            None,
            vec!["eff-1".into()],
            ReconciliationBlockReason::UnresolvedExecuting,
        );
        assert_eq!(env.schema_version, "requires_effect_reconciliation_v1");
        assert!(env.retry_forbidden);
    }
}
