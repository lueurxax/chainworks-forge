//! Stored output diagnostics of an agent execution. Older rows describe
//! outputs that were looked up as files; those fields are only read.
use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExpectedOutputRole {
    #[default]
    Machine, Companion, ControlPlane,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutputReusePolicy {
    #[default]
    MustProduce, AllowUnchangedExisting,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutputRootClass {
    Worktree,
    #[default]
    Workspace, ChainworksMetaRoot, ControlPlaneGenerated,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExpectedPathBaselineStatus {
    #[default]
    Absent,
    #[serde(rename = "regular_digest_captured", alias = "regular_content_captured")]
    RegularContentCaptured, DirectoryManifestCaptured, Oversized, Unreadable, NotRegularFile, SymlinkEscape, UnauthorizedRoot, MetadataTimeout, Uncertain,
}

macro_rules! opt_serde_struct {
    (
        $(#[$meta:meta])*
        pub struct $name:ident { $($req_head: tt)* }
        opt { $($opt_field: ident: $opt_ty: ty), *$(,)? }
    ) => {
        $(#[$meta])*
        pub struct $name {
            $($req_head)*
            $(
                #[serde(default, skip_serializing_if = "Option::is_none")]
                pub $opt_field: Option<$opt_ty>,
            )*
        }
    };
}

opt_serde_struct! {
    #[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
    pub struct PrePromptExpectedOutputMetadata {
        pub output_name: String,
        pub target_path: String,
        pub root_class: OutputRootClass,
        pub existed: bool,
        pub file_type: String,
        pub baseline_status: ExpectedPathBaselineStatus,
        pub agent_execution_id: String,
        pub stage_execution_id: String,
        pub attempt_number: u32,
        pub session_generation_id: String,
        pub prompt_turn_id: String,
        pub discovery_generation_id: String, }
    opt { canonical_path: String, size_bytes: u64, file_count: u64, content_digest: String, mtime_ns: i128, }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutputDiscoveryStatus {
    #[default]
    Accepted, Missing, Rejected,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutputDiscoveryReason {
    ProviderEnvelope, ProviderEnvelopeOversized, ChainworksOutputOversized, ExactPathNew, ExactPathChanged, DeclaredReusePolicy, ControlPlaneGenerated,
    MissingAfterPrompt,
    #[default]
    StaleExpectedOutput, BaselineUncertain, BaselineUnreadable, MetadataTimeout, Oversized, AggregateExactOutputCap, ProviderEnvelopeParseError,
    SymlinkEscape, UnauthorizedRoot, WrongRunMetaRoot, NotRegularFile, ContractInvalid, ReadError,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutputDiscoveryProvenance { ProviderEnvelope, ExactPath, DeclaredReusePolicy, ControlPlaneGenerated, BoundedMetaRoot, LegacyBroadDiscovery, }

opt_serde_struct! {
    #[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
    pub struct OutputDiscoveryDecision {
        pub output_name: String,
        pub output_role: ExpectedOutputRole,
        pub target_path: String,
        pub status: OutputDiscoveryStatus,
        pub reason: OutputDiscoveryReason,
        #[serde(default)]
        pub diagnostics: BTreeMap<String, String>,
        pub decision_at: DateTime<Utc>, }
    opt { companion_of: String, provenance: OutputDiscoveryProvenance,
        canonical_path: String, root_class: OutputRootClass, baseline_status: ExpectedPathBaselineStatus,
        size_bytes: u64, content_digest: String, max_bytes_applied: u64, aggregate_bytes_after_acceptance: u64, accepted_payload_ref: String,
        accepted_bytes_sha256: String, generated_by: String, }
}

impl OutputDiscoveryDecision { pub fn is_accepted(&self) -> bool {self.status == OutputDiscoveryStatus::Accepted} }

pub const DISCOVERY_DIAGNOSTICS_V1_SCHEMA_VERSION: &str = "discovery_diagnostics_v1";

opt_serde_struct! {
    #[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
    pub struct DiscoveryDiagnosticsV1 {
        pub schema_version: String,
        pub agent_execution_id: String,
        #[serde(default)]
        pub decisions: Vec<OutputDiscoveryDecision>,
        #[serde(default)]
        pub pre_prompt_expected_outputs: Vec<PrePromptExpectedOutputMetadata>,
        pub legacy_broad_discovery_used: bool,
        #[serde(default)]
        pub resume_warnings: Vec<String>,
        #[serde(default)]
        pub warnings: Vec<String>,
        pub generated_at: DateTime<Utc>, }
    opt { bounded_meta_root_discovery: BoundedMetaRootDiscovery, git_manifest_status: String,
        acp_pre_initialize_local_latency_ms: u64, acp_initialize_latency_ms: u64, acp_session_new_latency_ms: u64, acp_prompt_duration_ms: u64,
        acp_pre_prompt_metadata_latency_ms: u64, acp_pre_prompt_metadata_timeout: bool,
        acp_pre_prompt_metadata_digest_bytes: u64, acp_expected_output_spec_count: u64,
        acp_control_plane_manifest_latency_ms: u64, acp_exact_output_acceptance_latency_ms: u64,
        acp_meta_root_discovery_latency_ms: u64, acp_git_changed_files_latency_ms: u64,
        acp_expected_outputs_found_count: i64, acp_expected_outputs_missing_count: i64,
        acp_expected_outputs_stale_count: i64, acp_expected_outputs_rejected_count: i64,
        acp_meta_discovery_truncated: bool, acp_meta_discovery_truncation_reason: String,
        acp_legacy_broad_discovery_policy: String, acp_legacy_broad_discovery_used: bool, acp_git_manifest_status: String, acp_resume_discovery_warning: String,
        acp_discovery_schema_version: String, acp_discovery_override_status: String, acp_missing_required_output_count: i64, acp_rejected_output_count: i64,
        acp_stale_output_count: i64, acp_exact_output_acceptance_timeout: bool, acp_exact_output_aggregate_bytes: u64, acp_exact_output_aggregate_cap_hit: bool,
        acp_cap_validation_sample_size: u64, acp_cap_validation_p90_output_bytes: u64,
        acp_cap_validation_p90_aggregate_bytes: u64, acp_legacy_broad_discovery_timeout_ms: u64,
        acp_legacy_broad_discovery_truncation_reason: String, acp_reconciliation_pending: bool, }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentExecutionDiscoveryDiagnostics {
    pub agent_execution_id: String,
    pub payload: DiscoveryDiagnosticsV1,
    pub discovery_schema_version: String,
    pub legacy_broad_discovery_used: bool,
    pub missing_required_output_count: i64,
    pub rejected_output_count: i64,
    pub stale_output_count: i64,
    pub meta_discovery_truncated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_manifest_status: Option<String>,
    pub resume_warning_count: i64,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl AgentExecutionDiscoveryDiagnostics {
    pub fn from_payload(mut p: DiscoveryDiagnosticsV1, now: DateTime<Utc>) -> Self {
        use OutputDiscoveryStatus as S;
        let count = |f: fn(&OutputDiscoveryDecision) -> bool| { p.decisions.iter().filter(|d| f(d)).count() as i64 };
        let (missing, rejected, stale) = (count(|d| d.status == S::Missing), count(|d| d.status == S::Rejected),
            count(|d| d.reason == OutputDiscoveryReason::StaleExpectedOutput),);
        let meta_trunc = p.bounded_meta_root_discovery.as_ref().is_some_and(|d| {
            d.truncated_by_file_cap || d.truncated_by_file_size || d.truncated_by_total_bytes});
        p.acp_expected_output_spec_count.get_or_insert(p.pre_prompt_expected_outputs.len() as u64);
        p.acp_expected_outputs_found_count.get_or_insert_with(|| count(|d| d.status == S::Accepted));
        p.acp_expected_outputs_missing_count.get_or_insert(missing);
        p.acp_expected_outputs_rejected_count.get_or_insert(rejected);
        p.acp_expected_outputs_stale_count.get_or_insert(stale);
        p.acp_meta_discovery_truncated.get_or_insert(meta_trunc);
        p.acp_meta_discovery_truncation_reason = p.acp_meta_discovery_truncation_reason.or_else(|| {
                let d = p.bounded_meta_root_discovery.as_ref()?;
                if d.truncated_by_file_cap { Some("file_cap".into()) } else if d.truncated_by_file_size {
                    Some("per_file_bytes".into())
                } else if d.truncated_by_total_bytes { Some("total_bytes".into()) } else { None }});
        p.acp_legacy_broad_discovery_used.get_or_insert(p.legacy_broad_discovery_used);
        p.acp_git_manifest_status = p.acp_git_manifest_status.or_else(|| p.git_manifest_status.clone());
        p.acp_resume_discovery_warning = p.acp_resume_discovery_warning.or_else(|| p.resume_warnings.first().cloned());
        p.acp_discovery_schema_version.get_or_insert_with(|| p.schema_version.clone());
        p.acp_missing_required_output_count.get_or_insert(missing);
        p.acp_rejected_output_count.get_or_insert(rejected);
        p.acp_stale_output_count.get_or_insert(stale);
        p.acp_exact_output_acceptance_timeout.get_or_insert(false);
        p.acp_exact_output_aggregate_bytes = p.acp_exact_output_aggregate_bytes.or_else(|| {
            p.decisions.iter().filter_map(|d| d.aggregate_bytes_after_acceptance).max()});
        p.acp_exact_output_aggregate_cap_hit.get_or_insert_with(|| {p.decisions.iter().any(|d| d.reason == OutputDiscoveryReason::AggregateExactOutputCap)});
        Self { agent_execution_id: p.agent_execution_id.clone(), discovery_schema_version: p.schema_version.clone(),
            legacy_broad_discovery_used: p.legacy_broad_discovery_used, missing_required_output_count: missing, rejected_output_count: rejected,
            stale_output_count: stale, meta_discovery_truncated: meta_trunc,
            git_manifest_status: p.git_manifest_status.clone(), resume_warning_count: p.resume_warnings.len() as i64,
            payload: p, created_at: now, updated_at: now, }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BoundedMetaRootDiscovery {
    pub root_path: String,
    pub artifact_paths: Vec<String>,
    pub files_visited: usize,
    pub total_bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latency_ms: Option<u64>,
    pub truncated_by_file_cap: bool,
    pub truncated_by_file_size: bool,
    pub truncated_by_total_bytes: bool,
    #[serde(default)]
    pub warnings: Vec<String>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use ExpectedPathBaselineStatus as BS;

    #[test]
    fn baseline_status_uses_regular_digest_captured_wire_value() {
        assert_eq!(serde_json::to_string(&BS::RegularContentCaptured).unwrap(), "\"regular_digest_captured\"");
        assert_eq!(serde_json::from_str::<BS> ("\"regular_content_captured\"").unwrap(), BS::RegularContentCaptured);
    }

    #[test]
    fn diagnostics_of_a_run_that_searched_for_files_still_decode() {
        let stored = serde_json::json!({
            "schema_version": "discovery_diagnostics_v1", "agent_execution_id": "execution-1",
            "decisions": [{"output_name": "proposal_review", "output_role": "machine", "target_path": "/tmp/run/review.json", "status": "rejected",
                "reason": "metadata_timeout", "provenance": "legacy_broad_discovery", "root_class": "chainworks_meta_root",
                "baseline_status": "metadata_timeout", "diagnostics": {}, "decision_at": "2026-05-16T00:00:00Z"}],
            "pre_prompt_expected_outputs": [{"output_name": "proposal_review", "target_path": "/tmp/run/review.json", "root_class": "worktree",
                "existed": true, "file_type": "regular_file", "baseline_status": "regular_content_captured", "agent_execution_id": "execution-1",
                "stage_execution_id": "stage-1", "attempt_number": 2, "session_generation_id": "generation-1", "prompt_turn_id": "prompt-3",
                "discovery_generation_id": "discovery-1", "size_bytes": 18, "content_digest": "sha256:before", "mtime_ns": 1_700_000_000_000_000_000_i64}],
            "legacy_broad_discovery_used": true, "generated_at": "2026-05-16T00:05:00Z",
            "bounded_meta_root_discovery": {"root_path": "/tmp/run", "artifact_paths": ["/tmp/run/review.json"], "files_visited": 500,
                "total_bytes": 4096, "truncated_by_file_cap": true, "truncated_by_file_size": false, "truncated_by_total_bytes": false},
            "acp_legacy_broad_discovery_policy": "workflow_opt_in", "acp_legacy_broad_discovery_used": true,
            "acp_legacy_broad_discovery_timeout_ms": 5000, "acp_legacy_broad_discovery_truncation_reason": "file_cap",
            "acp_discovery_override_status": "consumed"
        });
        let payload: DiscoveryDiagnosticsV1 = serde_json::from_value(stored).unwrap();
        assert_eq!(payload.pre_prompt_expected_outputs[0].baseline_status, BS::RegularContentCaptured);
        assert!(payload.bounded_meta_root_discovery.as_ref().is_some_and(|d| d.truncated_by_file_cap && d.files_visited == 500));
        assert_eq!(payload.decisions[0].provenance, Some(OutputDiscoveryProvenance::LegacyBroadDiscovery));
        assert_eq!(payload.acp_legacy_broad_discovery_policy.as_deref(), Some("workflow_opt_in"));
        assert_eq!(serde_json::from_value::<DiscoveryDiagnosticsV1>(serde_json::to_value(&payload).unwrap()).unwrap(), payload);
    }

    #[test]
    fn output_discovery_decision_names_rejection_reasons() {
        let decision = OutputDiscoveryDecision { target_path: "/tmp/proposal_review.json".into(), status: OutputDiscoveryStatus::Rejected,
            provenance: Some(OutputDiscoveryProvenance::ExactPath), canonical_path: Some("/tmp/proposal_review.json".into()),
            root_class: Some(OutputRootClass::ChainworksMetaRoot), baseline_status: Some(BS::RegularContentCaptured),
            size_bytes: Some(18), content_digest: Some("sha256:before".into()), max_bytes_applied: Some(10 * 1024 * 1024),
            diagnostics: [("freshness".into(), "digest_unchanged".into())].into(),..crate::test_records::test_discovery_decision()
        };
        assert!(!decision.is_accepted());
        let j = serde_json::to_value(&decision).unwrap();
        assert_eq!(j["status"], "rejected");
        assert_eq!(j["reason"], "stale_expected_output");
        assert_eq!(j["provenance"], "exact_path");
        assert!(j.get("accepted_payload_ref").is_none());
    }
}
