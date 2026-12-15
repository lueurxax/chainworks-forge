use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::ids::{DynamicMaterializationId, RoutingReceiptId, RunId, SystemExecutionId};

crate::enum_text::impl_text_codec! {
    #[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum SystemExecutionStatus {
        Queued => "queued",
        Running => "running",
        Succeeded => "succeeded",
        Blocked => "blocked",
        Failed => "failed",
    }
    parse_error("Unknown SystemExecutionStatus: ");
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SystemExecution {
    pub id: SystemExecutionId,
    pub run_id: RunId,
    pub stage_id: String,
    pub attempt_id: i64,
    pub task_id: String,
    pub task_type: String,
    pub status: SystemExecutionStatus,
    pub started_at: DateTime<Utc>,
    pub completed_at: Option<DateTime<Utc>>,
    pub receipt_id: Option<RoutingReceiptId>,
    pub plan_hash: Option<String>,
    pub failure_kind: Option<String>,
}

crate::enum_text::impl_text_codec! {
    #[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum RoutingReceiptStatus {
        Succeeded => "succeeded",
        Failed => "failed",
        Blocked => "blocked",
    }
    parse_error("Unknown RoutingReceiptStatus: ");
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RoutingReceipt {
    pub receipt_id: RoutingReceiptId,
    pub run_id: RunId,
    pub stage_id: String,
    pub attempt_id: i64,
    pub system_execution_id: SystemExecutionId,
    pub status: RoutingReceiptStatus,
    pub failure_kind: Option<String>,
    pub plan_hash: Option<String>,
    pub input_snapshot_hashes_json: Option<String>,
    pub operator_actions_json: Option<String>,
    pub created_at: DateTime<Utc>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AgentSelectionPlanV1 {
    pub schema_version: String,
    pub routing_rules_version: String,
    pub proposal_md5: String,
    pub plan_hash: String,
    pub mode: ReviewRoutingMode,
    pub fingerprint: Vec<String>,
    pub selected_agents: Vec<SelectedAgent>,
    pub rejected_alternatives: Vec<RejectedAlternative>,
    pub ineligible_candidates: Vec<IneligibleCandidate>,
    pub warnings: Vec<String>,
    pub input_snapshot_hashes: InputSnapshotHashes,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct ScoreWeights {
    pub force_include: i64,
    pub stack_matches: i64,
    pub surface_matches: i64,
    pub risk_matches: i64,
    pub strong_keyword_matches: i64,
    pub repo_signal_matches: i64,
    pub cross_stack_dependency_matches: i64,
    pub baseline_gap_matches: i64,
    pub overlap_penalty: i64,
}

impl Default for ScoreWeights {
    fn default() -> Self {
        Self {
            force_include: 5,
            stack_matches: 4,
            surface_matches: 3,
            risk_matches: 3,
            strong_keyword_matches: 2,
            repo_signal_matches: 2,
            cross_stack_dependency_matches: 2,
            baseline_gap_matches: 1,
            overlap_penalty: 3,
        }
    }
}

/// A reviewer selected by the routing algorithm.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SelectedAgent {
    pub agent_id: String,
    pub routing_id: String,
    pub score: i64,
    pub mandatory: bool,
    pub override_source: Option<String>,
    pub score_terms: ScoreTerms,
    pub rationale: String,
    pub evidence_refs: Vec<RoutingEvidenceRef>,
    pub materialization_binding_id: String,
}

/// Score breakdown for a selected or rejected candidate.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ScoreTerms {
    pub force_include: i64,
    pub stack_matches: i64,
    pub surface_matches: i64,
    pub risk_matches: i64,
    pub strong_keyword_matches: i64,
    pub repo_signal_matches: i64,
    pub cross_stack_dependency_matches: i64,
    pub baseline_gap_matches: i64,
    pub overlap_penalty: i64,
}

impl ScoreTerms {
    /// Compute the total score from the formula in P060 §5.
    pub fn total(&self) -> i64 {
        self.total_with_weights(&ScoreWeights::default())
    }

    pub fn total_with_weights(&self, weights: &ScoreWeights) -> i64 {
        self.force_include * weights.force_include
            + self.stack_matches * weights.stack_matches
            + self.surface_matches * weights.surface_matches
            + self.risk_matches * weights.risk_matches
            + self.strong_keyword_matches * weights.strong_keyword_matches
            + self.repo_signal_matches * weights.repo_signal_matches
            + self.cross_stack_dependency_matches * weights.cross_stack_dependency_matches
            + self.baseline_gap_matches * weights.baseline_gap_matches
            - self.overlap_penalty * weights.overlap_penalty
    }
}

/// A candidate that scored but was not selected.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RejectedAlternative {
    pub agent_id: String,
    pub routing_id: String,
    pub score: i64,
    pub reason: String,
    pub score_terms: ScoreTerms,
}

/// A candidate that was ineligible (disabled, wrong rollout wave, etc.).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct IneligibleCandidate {
    pub agent_id: String,
    pub routing_id: String,
    pub reason: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RoutingEvidenceRef {
    pub evidence_id: String,
    pub evidence_type: String,
    pub hash: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub normalized_value: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub symbol: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub span: Option<String>,
}

impl RoutingEvidenceRef {
    pub fn redacted(&self) -> Self {
        Self {
            evidence_id: self.evidence_id.clone(),
            evidence_type: self.evidence_type.clone(),
            hash: self.hash.clone(),
            normalized_value: None,
            path: None,
            symbol: None,
            span: None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RoutingEvidenceProjection {
    Full,
    Redacted,
}

#[derive(Clone, Copy, Debug)]
pub struct RoutingEvidenceProjectionAuthorizer {
    projection: RoutingEvidenceProjection,
}

impl RoutingEvidenceProjectionAuthorizer {
    pub const fn redacted_only() -> Self {
        Self {
            projection: RoutingEvidenceProjection::Redacted,
        }
    }

    pub const fn full() -> Self {
        Self {
            projection: RoutingEvidenceProjection::Full,
        }
    }

    pub fn for_principal_class<P: PrincipalClassDebugRoutingHook + ?Sized>(class: &P) -> Self {
        if !class.is_operator_with_full_routing_evidence() {
            return Self::redacted_only();
        }
        let allow = std::env::var("CHAINWORKS_OPERATOR_DEBUG_ROUTING_EVIDENCE")
            .is_ok_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));
        if allow {
            Self::full()
        } else {
            Self::redacted_only()
        }
    }

    pub fn projection(&self) -> RoutingEvidenceProjection {
        self.projection
    }

    pub fn project_ref(&self, evidence: &RoutingEvidenceRef) -> RoutingEvidenceRef {
        match self.projection {
            RoutingEvidenceProjection::Full => evidence.clone(),
            RoutingEvidenceProjection::Redacted => evidence.redacted(),
        }
    }
}

impl Default for RoutingEvidenceProjectionAuthorizer {
    fn default() -> Self {
        Self::redacted_only()
    }
}

pub trait PrincipalClassDebugRoutingHook {
    fn is_operator_with_full_routing_evidence(&self) -> bool;
}

impl PrincipalClassDebugRoutingHook for bool {
    fn is_operator_with_full_routing_evidence(&self) -> bool {
        *self
    }
}

impl PrincipalClassDebugRoutingHook for crate::PrincipalClass {
    fn is_operator_with_full_routing_evidence(&self) -> bool {
        matches!(self, crate::PrincipalClass::Operator)
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct InputSnapshotHashes {
    pub workflow_snapshot_hash: String,
    pub catalog_snapshot_hash: String,
    pub routing_metadata_hash: String,
    pub candidate_binding_hash: String,
    pub evidence_hash: String,
    pub override_hash: Option<String>,
}

crate::enum_text::impl_text_codec! {
    #[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum ReviewRoutingMode {
        #[default]
        Dynamic => "dynamic",
        LegacyFixed => "legacy_fixed",
        ShadowDynamic => "shadow_dynamic",
    }
    parse_error("Unknown ReviewRoutingMode: ");
}

pub const ROUTING_MODE_OVERRIDE_ENV: &str = "CHAINWORKS_P060_ROUTING_MODE_OVERRIDE";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EffectiveRoutingModeResolution {
    UsedPerRunMode(ReviewRoutingMode),
    OverriddenByEnv {
        from: ReviewRoutingMode,
        to: ReviewRoutingMode,
    },
    OverrideUnrecognized {
        raw: String,
        per_run: ReviewRoutingMode,
    },
}

impl EffectiveRoutingModeResolution {
    pub fn effective(&self) -> ReviewRoutingMode {
        match self {
            Self::UsedPerRunMode(mode) | Self::OverriddenByEnv { to: mode, .. } => mode.clone(),
            Self::OverrideUnrecognized { per_run, .. } => per_run.clone(),
        }
    }
}

pub fn resolve_effective_routing_mode(
    per_run_mode: &ReviewRoutingMode,
) -> EffectiveRoutingModeResolution {
    match std::env::var(ROUTING_MODE_OVERRIDE_ENV) {
        Ok(raw) => match raw.parse::<ReviewRoutingMode>() {
            Ok(to) => EffectiveRoutingModeResolution::OverriddenByEnv {
                from: per_run_mode.clone(),
                to,
            },
            Err(_) => EffectiveRoutingModeResolution::OverrideUnrecognized {
                raw,
                per_run: per_run_mode.clone(),
            },
        },
        Err(_) => EffectiveRoutingModeResolution::UsedPerRunMode(per_run_mode.clone()),
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ReviewRoutingOptions {
    #[serde(default)]
    pub mode: ReviewRoutingMode,
    #[serde(default)]
    pub force_include: Vec<String>,
    #[serde(default)]
    pub force_exclude: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub override_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operator_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_at: Option<DateTime<Utc>>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RoutingMetadata {
    pub routing_id: String,
    pub family: String,
    pub capabilities: Vec<String>,
    pub stacks: Vec<String>,
    pub surfaces: Vec<String>,
    pub risks: Vec<String>,
    pub enabled_for_proposal_review: bool,
    pub rollout_wave: String,
    #[serde(default)]
    pub mandatory_when: Vec<String>,
    #[serde(default)]
    pub usually_pair_with: Vec<String>,
    #[serde(default)]
    pub close_alternatives: Vec<String>,
    #[serde(default)]
    pub strong_proposal_keywords: Vec<String>,
    #[serde(default)]
    pub strong_repo_files: Vec<String>,
    #[serde(default)]
    pub strong_repo_symbols: Vec<String>,
    #[serde(default)]
    pub score_weights: ScoreWeights,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CompiledDynamicAgentBinding {
    pub binding_id: String,
    pub agent_id: String,
    pub resolved_agent_snapshot_json: String,
    pub output_contracts: Vec<String>,
    pub permission_hash: String,
    pub worktree_hash: String,
    pub mcp_profile_hash: String,
    pub skill_hash: String,
    pub routing_metadata_hash: String,
    pub enabled_for_proposal_review: bool,
    pub rollout_wave: String,
    pub catalog_snapshot_hash: String,
    pub routing_metadata: RoutingMetadata,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DynamicMaterializationRecord {
    pub id: DynamicMaterializationId,
    pub run_id: RunId,
    pub stage_id: String,
    pub attempt_id: i64,
    pub phase_id: String,
    pub plan_hash: String,
    pub binding_id: String,
    pub agent_execution_id: String,
    pub idempotency_key: String,
    pub created_at: DateTime<Utc>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ReviewCorpusBundleV2 {
    pub selected_review_artifacts: Vec<String>,
    pub selected_reviewer_ids: Vec<String>,
    pub reviewer_count: usize,
    pub selection_plan_hash: String,
    pub selection_plan: AgentSelectionPlanV1,
    pub legacy_fixed_mode: bool,
}

crate::enum_text::impl_text_codec! {
    #[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum RoutingFailureKind {
        OverrideConflict => "override_conflict",
        MandatoryOverflow => "mandatory_overflow",
        DisabledRolloutWave => "disabled_rollout_wave",
        UnknownAgent => "unknown_agent",
        PlaceholderResolvedAgent => "placeholder_resolved_agent",
        MalformedRoutingMetadata => "malformed_routing_metadata",
        MixedVersionSnapshot => "mixed_version_snapshot",
        MissingOutputContract => "missing_output_contract",
    }
    parse_error("Unknown RoutingFailureKind: ");
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::PrincipalClass;
    use ReviewRoutingMode as Mode;
    use RoutingEvidenceProjection as Proj;

    static EVID_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    static MODE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn with_env<T>(
        lock: &std::sync::Mutex<()>,
        k: &str,
        v: Option<&str>,
        f: impl FnOnce() -> T,
    ) -> T {
        let _g = lock.lock().unwrap_or_else(|e| e.into_inner());
        match v {
            Some(val) => std::env::set_var(k, val),
            None => std::env::remove_var(k),
        }
        let out = f();
        std::env::remove_var(k);
        out
    }

    fn auth_proj(env: Option<&str>, cls: PrincipalClass) -> Proj {
        with_env(
            &EVID_LOCK,
            "CHAINWORKS_OPERATOR_DEBUG_ROUTING_EVIDENCE",
            env,
            || RoutingEvidenceProjectionAuthorizer::for_principal_class(&cls).projection(),
        )
    }

    fn resolve_env(env: Option<&str>, mode: Mode) -> EffectiveRoutingModeResolution {
        with_env(&MODE_LOCK, ROUTING_MODE_OVERRIDE_ENV, env, || {
            resolve_effective_routing_mode(&mode)
        })
    }

    fn sample_ref() -> RoutingEvidenceRef {
        RoutingEvidenceRef {
            evidence_id: "e1".into(),
            evidence_type: "keyword".into(),
            hash: "abc123".into(),
            normalized_value: Some("security".into()),
            path: Some("src/auth.rs".into()),
            symbol: Some("validate_token".into()),
            span: Some("10:15".into()),
        }
    }

    fn is_redacted(r: &RoutingEvidenceRef) -> bool {
        r.normalized_value.is_none() && r.path.is_none() && r.symbol.is_none() && r.span.is_none()
    }

    fn sample_plan(
        mode: Mode,
        md5: &str,
        hash: &str,
        fp: Vec<String>,
        agents: Vec<SelectedAgent>,
    ) -> AgentSelectionPlanV1 {
        AgentSelectionPlanV1 {
            schema_version: "1".into(),
            routing_rules_version: "1".into(),
            proposal_md5: md5.into(),
            plan_hash: hash.into(),
            mode,
            fingerprint: fp,
            selected_agents: agents,
            rejected_alternatives: vec![],
            ineligible_candidates: vec![],
            warnings: vec![],
            input_snapshot_hashes: InputSnapshotHashes::default(),
        }
    }

    #[test]
    fn score_terms_formula_matches_proposal() {
        let t = ScoreTerms {
            force_include: 1,
            stack_matches: 2,
            surface_matches: 1,
            risk_matches: 1,
            strong_keyword_matches: 3,
            repo_signal_matches: 1,
            cross_stack_dependency_matches: 0,
            baseline_gap_matches: 1,
            overlap_penalty: 1,
        };
        assert_eq!(t.total(), 25);
    }

    #[test]
    fn routing_evidence_projection_authorizer_default_is_redacted() {
        let ev = sample_ref();
        let auth = RoutingEvidenceProjectionAuthorizer::default();
        assert_eq!(auth.projection(), Proj::Redacted);
        let p = auth.project_ref(&ev);
        assert!(is_redacted(&p));
        assert_eq!((p.evidence_id, p.hash), (ev.evidence_id, ev.hash));
    }

    #[test]
    fn routing_evidence_projection_authorizer_full_preserves_fields() {
        let auth = RoutingEvidenceProjectionAuthorizer::full();
        assert_eq!(auth.projection(), Proj::Full);
        let p = auth.project_ref(&sample_ref());
        assert_eq!(p.normalized_value.as_deref(), Some("security"));
        assert_eq!(p.path.as_deref(), Some("src/auth.rs"));
        assert_eq!(p.symbol.as_deref(), Some("validate_token"));
        assert_eq!(p.span.as_deref(), Some("10:15"));
    }

    #[test]
    fn routing_evidence_projection_authorizer_redacts_for_non_operators() {
        assert_eq!(auth_proj(Some("1"), PrincipalClass::Agent), Proj::Redacted);
    }

    #[test]
    fn routing_evidence_projection_authorizer_requires_env_for_operator() {
        assert_eq!(auth_proj(None, PrincipalClass::Operator), Proj::Redacted);
    }

    #[test]
    fn routing_evidence_projection_authorizer_grants_operator_with_env() {
        assert_eq!(auth_proj(Some("1"), PrincipalClass::Operator), Proj::Full);
    }

    #[test]
    fn routing_evidence_redacted_drops_raw_fields() {
        let r = sample_ref().redacted();
        assert_eq!((r.evidence_id.as_str(), r.hash.as_str()), ("e1", "abc123"));
        assert!(is_redacted(&r));
    }

    #[test]
    fn system_execution_status_roundtrip() {
        use SystemExecutionStatus::*;
        for s in [Queued, Running, Succeeded, Blocked, Failed] {
            assert_eq!(s.to_string().parse::<SystemExecutionStatus>().unwrap(), s);
        }
    }

    #[test]
    fn resolve_effective_routing_mode_no_env_returns_per_run_mode() {
        let res = resolve_env(None, Mode::Dynamic);
        assert_eq!(
            res,
            EffectiveRoutingModeResolution::UsedPerRunMode(Mode::Dynamic)
        );
        assert_eq!(res.effective(), Mode::Dynamic);
    }

    #[test]
    fn resolve_effective_routing_mode_env_legacy_overrides_dynamic() {
        let res = resolve_env(Some("legacy_fixed"), Mode::Dynamic);
        assert_eq!(res.effective(), Mode::LegacyFixed);
        assert_eq!(
            res,
            EffectiveRoutingModeResolution::OverriddenByEnv {
                from: Mode::Dynamic,
                to: Mode::LegacyFixed,
            }
        );
    }

    #[test]
    fn resolve_effective_routing_mode_env_shadow_overrides_legacy() {
        assert_eq!(
            resolve_env(Some("shadow_dynamic"), Mode::LegacyFixed).effective(),
            Mode::ShadowDynamic
        );
    }

    #[test]
    fn resolve_effective_routing_mode_unrecognized_env_falls_back_to_per_run() {
        let res = resolve_env(Some("totally_made_up"), Mode::Dynamic);
        assert_eq!(res.effective(), Mode::Dynamic);
        assert_eq!(
            res,
            EffectiveRoutingModeResolution::OverrideUnrecognized {
                raw: "totally_made_up".into(),
                per_run: Mode::Dynamic,
            }
        );
    }

    #[test]
    fn routing_mode_roundtrip() {
        for m in [Mode::Dynamic, Mode::LegacyFixed, Mode::ShadowDynamic] {
            assert_eq!(m.to_string().parse::<Mode>().unwrap(), m);
        }
    }

    #[test]
    fn routing_failure_kind_roundtrip() {
        use RoutingFailureKind::*;
        for k in [
            OverrideConflict,
            MandatoryOverflow,
            DisabledRolloutWave,
            UnknownAgent,
            PlaceholderResolvedAgent,
            MalformedRoutingMetadata,
            MixedVersionSnapshot,
            MissingOutputContract,
        ] {
            assert_eq!(k.to_string().parse::<RoutingFailureKind>().unwrap(), k);
        }
    }

    #[test]
    fn review_routing_options_defaults() {
        let o = ReviewRoutingOptions::default();
        assert_eq!(o.mode, Mode::Dynamic);
        assert!(o.force_include.is_empty() && o.force_exclude.is_empty());
    }

    #[test]
    fn agent_selection_plan_serializes() {
        let plan = sample_plan(
            Mode::Dynamic,
            "abc",
            "hash",
            vec!["rust".into(), "security".into()],
            vec![SelectedAgent {
                agent_id: "proposal_reviewer_security".into(),
                routing_id: "security".into(),
                score: 15,
                mandatory: false,
                override_source: None,
                score_terms: ScoreTerms::default(),
                rationale: "security risk match".into(),
                evidence_refs: vec![],
                materialization_binding_id: "bind-1".into(),
            }],
        );
        let r: AgentSelectionPlanV1 =
            serde_json::from_str(&serde_json::to_string(&plan).unwrap()).unwrap();
        assert_eq!((r.plan_hash.as_str(), r.selected_agents.len()), ("hash", 1));
    }

    #[test]
    fn review_corpus_bundle_v2_serialization_roundtrip() {
        let plan = sample_plan(
            Mode::Dynamic,
            "abc",
            "abc123hash",
            vec!["rust".into()],
            vec![],
        );
        let bundle = ReviewCorpusBundleV2 {
            selected_review_artifacts: ["a1", "a2", "a3"].map(Into::into).to_vec(),
            selected_reviewer_ids: [
                "proposal_reviewer_security",
                "proposal_reviewer_rust_architect",
                "proposal_reviewer_reliability",
            ]
            .map(Into::into)
            .to_vec(),
            reviewer_count: 3,
            selection_plan_hash: "abc123hash".into(),
            selection_plan: plan.clone(),
            legacy_fixed_mode: false,
        };
        let r: ReviewCorpusBundleV2 =
            serde_json::from_str(&serde_json::to_string(&bundle).unwrap()).unwrap();
        assert_eq!((r.reviewer_count, r.selected_reviewer_ids.len()), (3, 3));
        assert_eq!(r.selection_plan_hash, "abc123hash");
        assert_eq!(r.selection_plan.plan_hash, plan.plan_hash);
        assert!(!r.legacy_fixed_mode && r.selected_review_artifacts.len() == 3);
    }

    #[test]
    fn review_corpus_bundle_v2_legacy_fixed_mode() {
        let bundle = ReviewCorpusBundleV2 {
            selected_review_artifacts: ["a1", "a2", "a3", "a4"].map(Into::into).to_vec(),
            selected_reviewer_ids: [
                "proposal_reviewer_product_owner",
                "proposal_reviewer_ux",
                "proposal_reviewer_ui",
                "proposal_reviewer_architect",
            ]
            .map(Into::into)
            .to_vec(),
            reviewer_count: 4,
            selection_plan_hash: "legacy_hash".into(),
            selection_plan: sample_plan(Mode::LegacyFixed, "legacy", "legacy_hash", vec![], vec![]),
            legacy_fixed_mode: true,
        };
        let r: ReviewCorpusBundleV2 =
            serde_json::from_str(&serde_json::to_string(&bundle).unwrap()).unwrap();
        assert!(r.legacy_fixed_mode);
        assert_eq!(
            (r.reviewer_count, r.selection_plan.mode),
            (4, Mode::LegacyFixed)
        );
    }
}
