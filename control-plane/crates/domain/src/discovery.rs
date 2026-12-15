use std::collections::{BTreeMap, HashSet};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::ids::{RunId, StageExecutionId};

const DEFAULT_EXACT_PATH_READ_CAP_BYTES: u64 = 10 * 1024 * 1024;
const DEFAULT_PRE_PROMPT_MAX_EXPECTED_OUTPUT_SPECS: usize = 200;
const DEFAULT_PRE_PROMPT_AGGREGATE_DIGEST_READ_BUDGET_BYTES: u64 = 64 * 1024 * 1024;
const DEFAULT_PRE_PROMPT_METADATA_TIMEOUT: Duration = Duration::from_secs(5);
const BOUNDED_META_ROOT_MAX_FILES: usize = 500;
const BOUNDED_META_ROOT_MAX_BYTES_PER_FILE: u64 = 1024 * 1024;
const BOUNDED_META_ROOT_MAX_TOTAL_BYTES: u64 = 10 * 1024 * 1024;
const LEGACY_BROAD_DISCOVERY_MAX_FILES: usize = 1000;
const LEGACY_BROAD_DISCOVERY_MAX_BYTES_PER_FILE: u64 = 1024 * 1024;
const LEGACY_BROAD_DISCOVERY_MAX_TOTAL_BYTES: u64 = 10 * 1024 * 1024;
const LEGACY_BROAD_DISCOVERY_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiscoveryOperationKind {
    SnapshotFiles,
    LegacyBroadDiscovery,
    CaptureExpectedPathBaseline,
    CapturePrePromptMetadata,
    BoundedPrePromptMetadata,
    BoundedMetaRootDiscovery,
    ReadDir,
    SymlinkMetadata,
    Canonicalize,
    ReadFile,
    GeneratedStateDirSkipped,
    GeneratedStateFileSkipped,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscoveryOperation {
    pub kind: DiscoveryOperationKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_name: Option<String>,
    #[serde(default)]
    pub details: BTreeMap<String, String>,
}

impl DiscoveryOperation {
    pub fn new(kind: DiscoveryOperationKind) -> Self {
        Self {
            kind,
            path: None,
            output_name: None,
            details: BTreeMap::new(),
        }
    }

    pub fn path(kind: DiscoveryOperationKind, path: impl AsRef<Path>) -> Self {
        let mut operation = Self::new(kind);
        operation.path = Some(path.as_ref().to_string_lossy().into_owned());
        operation
    }

    pub fn output(kind: DiscoveryOperationKind, spec: &ExpectedOutputSpec) -> Self {
        let mut operation = Self::path(kind, Path::new(&spec.target_path));
        operation.output_name = Some(spec.output_name.clone());
        operation
    }

    pub fn with_detail(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.details.insert(key.into(), value.into());
        self
    }
}

pub trait DiscoveryOperationRecorder: Send + Sync {
    fn record(&self, operation: DiscoveryOperation);
}

#[derive(Debug, Clone, Copy, Default)]
pub struct NoopDiscoveryOperationRecorder;

impl DiscoveryOperationRecorder for NoopDiscoveryOperationRecorder {
    fn record(&self, _operation: DiscoveryOperation) {}
}

#[derive(Debug, Clone, Default)]
pub struct RecordingDiscoveryOperationRecorder {
    operations: Arc<Mutex<Vec<DiscoveryOperation>>>,
}

impl RecordingDiscoveryOperationRecorder {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn operations(&self) -> Vec<DiscoveryOperation> {
        self.operations
            .lock()
            .map(|ops| ops.clone())
            .unwrap_or_default()
    }
}

impl DiscoveryOperationRecorder for RecordingDiscoveryOperationRecorder {
    fn record(&self, operation: DiscoveryOperation) {
        if let Ok(mut ops) = self.operations.lock() {
            ops.push(operation);
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExpectedOutputRole {
    #[default]
    Machine,
    Companion,
    ControlPlane,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutputReusePolicy {
    #[default]
    MustProduce,
    AllowUnchangedExisting,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutputRootClass {
    Worktree,
    #[default]
    Workspace,
    ChainworksMetaRoot,
    ControlPlaneGenerated,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceGenerationOwner {
    #[default]
    Agent,
    ControlPlane,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LegacyBroadDiscoveryPolicy {
    #[default]
    Disabled,
    WorkflowOptIn,
}

impl LegacyBroadDiscoveryPolicy {
    pub fn allows_broad_discovery(self) -> bool {
        matches!(self, Self::WorkflowOptIn)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LegacyDiscoveryOverrideStatus {
    Pending,
    Consumed,
    Rejected,
    Expired,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LegacyDiscoveryOverrideInput {
    pub run_id: RunId,
    pub stage_id: String,
    pub workflow_id: String,
    pub target_stage_execution_id: StageExecutionId,
    pub target_attempt_number: i64,
    pub actor_id: String,
    pub reason: String,
    pub requested_policy: LegacyBroadDiscoveryPolicy,
    pub from_policy: LegacyBroadDiscoveryPolicy,
    pub approval_source: String,
    pub journal_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LegacyDiscoveryOverride {
    pub override_id: String,
    pub run_id: RunId,
    pub stage_id: String,
    pub workflow_id: String,
    pub target_stage_execution_id: StageExecutionId,
    pub target_attempt_number: i64,
    pub actor_id: String,
    pub reason: String,
    pub created_at: DateTime<Utc>,
    pub expires_at_attempt: i64,
    pub requested_policy: LegacyBroadDiscoveryPolicy,
    pub from_policy: LegacyBroadDiscoveryPolicy,
    pub approval_source: String,
    pub idempotency_key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub consumed_at: Option<DateTime<Utc>>,
    pub status: LegacyDiscoveryOverrideStatus,
    pub journal_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthorizedRoot {
    pub root_class: OutputRootClass,
    pub root_path: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExpectedOutputSpec {
    pub output_name: String,
    pub output_role: ExpectedOutputRole,
    pub target_path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub companion_of: Option<String>,
    pub display_label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub contract_id: Option<String>,
    pub required: bool,
    pub reuse_policy: OutputReusePolicy,
    pub max_bytes: u64,
    pub aggregate_acceptance_cap_bytes: u64,
    pub authorized_roots: Vec<AuthorizedRoot>,
    pub source_generation_owner: SourceGenerationOwner,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExpectedPathBaselineStatus {
    #[default]
    Absent,
    #[serde(rename = "regular_digest_captured", alias = "regular_content_captured")]
    RegularContentCaptured,
    DirectoryManifestCaptured,
    Oversized,
    Unreadable,
    NotRegularFile,
    SymlinkEscape,
    UnauthorizedRoot,
    MetadataTimeout,
    Uncertain,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExpectedPathBaseline {
    pub target_path: String,
    pub status: ExpectedPathBaselineStatus,
    pub content: Option<Vec<u8>>,
}

impl ExpectedPathBaseline {
    pub fn absent(path: impl AsRef<Path>) -> Self {
        Self::with_status(
            path.as_ref().to_string_lossy().into_owned(),
            ExpectedPathBaselineStatus::Absent,
        )
    }

    fn with_status(target_path: String, status: ExpectedPathBaselineStatus) -> Self {
        Self {
            target_path,
            status,
            content: None,
        }
    }
}

macro_rules! opt_serde_struct {
    (
        $(#[$meta:meta])*
        pub struct $name:ident {
            $($req_head:tt)*
        }
        opt {
            $($opt_field:ident : $opt_ty:ty),* $(,)?
        }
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
        pub discovery_generation_id: String,
    }
    opt {
        canonical_path: String,
        size_bytes: u64,
        file_count: u64,
        content_digest: String,
        mtime_ns: i128,
    }
}

impl PrePromptExpectedOutputMetadata {
    pub fn absent(spec: &ExpectedOutputSpec, context: &PrePromptExpectedOutputContext) -> Self {
        Self::empty(spec, context, "absent", ExpectedPathBaselineStatus::Absent)
    }

    fn empty(
        spec: &ExpectedOutputSpec,
        context: &PrePromptExpectedOutputContext,
        file_type: &str,
        baseline_status: ExpectedPathBaselineStatus,
    ) -> Self {
        Self {
            output_name: spec.output_name.clone(),
            target_path: spec.target_path.clone(),
            root_class: spec
                .authorized_roots
                .first()
                .map_or(OutputRootClass::Workspace, |r| r.root_class),
            file_type: file_type.to_string(),
            baseline_status,
            agent_execution_id: context.agent_execution_id.clone(),
            stage_execution_id: context.stage_execution_id.clone(),
            attempt_number: context.attempt_number,
            session_generation_id: context.session_generation_id.clone(),
            prompt_turn_id: context.prompt_turn_id.clone(),
            discovery_generation_id: context.discovery_generation_id.clone(),
            ..Self::default()
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrePromptExpectedOutputContext {
    pub agent_execution_id: String,
    pub stage_execution_id: String,
    pub attempt_number: u32,
    pub session_generation_id: String,
    pub prompt_turn_id: String,
    pub discovery_generation_id: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PrePromptMetadataBounds {
    pub max_expected_output_specs: usize,
    pub aggregate_digest_read_budget_bytes: u64,
    pub timeout: Duration,
}

impl Default for PrePromptMetadataBounds {
    fn default() -> Self {
        Self {
            max_expected_output_specs: DEFAULT_PRE_PROMPT_MAX_EXPECTED_OUTPUT_SPECS,
            aggregate_digest_read_budget_bytes:
                DEFAULT_PRE_PROMPT_AGGREGATE_DIGEST_READ_BUDGET_BYTES,
            timeout: DEFAULT_PRE_PROMPT_METADATA_TIMEOUT,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutputDiscoveryStatus {
    #[default]
    Accepted,
    Missing,
    Rejected,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutputDiscoveryReason {
    ProviderEnvelope,
    ProviderEnvelopeOversized,
    ChainworksOutputOversized,
    ExactPathNew,
    ExactPathChanged,
    DeclaredReusePolicy,
    ControlPlaneGenerated,
    MissingAfterPrompt,
    #[default]
    StaleExpectedOutput,
    BaselineUncertain,
    BaselineUnreadable,
    MetadataTimeout,
    Oversized,
    AggregateExactOutputCap,
    ProviderEnvelopeParseError,
    SymlinkEscape,
    UnauthorizedRoot,
    WrongRunMetaRoot,
    NotRegularFile,
    ContractInvalid,
    ReadError,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutputDiscoveryProvenance {
    ProviderEnvelope,
    ExactPath,
    DeclaredReusePolicy,
    ControlPlaneGenerated,
    BoundedMetaRoot,
    LegacyBroadDiscovery,
}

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
        pub decision_at: DateTime<Utc>,
    }
    opt {
        companion_of: String,
        provenance: OutputDiscoveryProvenance,
        canonical_path: String,
        root_class: OutputRootClass,
        baseline_status: ExpectedPathBaselineStatus,
        size_bytes: u64,
        content_digest: String,
        max_bytes_applied: u64,
        aggregate_bytes_after_acceptance: u64,
        accepted_payload_ref: String,
        accepted_bytes_sha256: String,
        generated_by: String,
    }
}

impl OutputDiscoveryDecision {
    pub fn is_accepted(&self) -> bool {
        self.status == OutputDiscoveryStatus::Accepted
    }
}

pub const DISCOVERY_DIAGNOSTICS_V1_SCHEMA_VERSION: &str = "discovery_diagnostics_v1";

opt_serde_struct! {
    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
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
        pub generated_at: DateTime<Utc>,
    }
    opt {
        bounded_meta_root_discovery: BoundedMetaRootDiscovery,
        git_manifest_status: String,
        acp_pre_initialize_local_latency_ms: u64,
        acp_initialize_latency_ms: u64,
        acp_session_new_latency_ms: u64,
        acp_prompt_duration_ms: u64,
        acp_pre_prompt_metadata_latency_ms: u64,
        acp_pre_prompt_metadata_timeout: bool,
        acp_pre_prompt_metadata_digest_bytes: u64,
        acp_expected_output_spec_count: u64,
        acp_control_plane_manifest_latency_ms: u64,
        acp_exact_output_acceptance_latency_ms: u64,
        acp_meta_root_discovery_latency_ms: u64,
        acp_git_changed_files_latency_ms: u64,
        acp_expected_outputs_found_count: i64,
        acp_expected_outputs_missing_count: i64,
        acp_expected_outputs_stale_count: i64,
        acp_expected_outputs_rejected_count: i64,
        acp_meta_discovery_truncated: bool,
        acp_meta_discovery_truncation_reason: String,
        acp_legacy_broad_discovery_policy: String,
        acp_legacy_broad_discovery_used: bool,
        acp_git_manifest_status: String,
        acp_resume_discovery_warning: String,
        acp_discovery_schema_version: String,
        acp_discovery_override_status: String,
        acp_missing_required_output_count: i64,
        acp_rejected_output_count: i64,
        acp_stale_output_count: i64,
        acp_exact_output_acceptance_timeout: bool,
        acp_exact_output_aggregate_bytes: u64,
        acp_exact_output_aggregate_cap_hit: bool,
        acp_cap_validation_sample_size: u64,
        acp_cap_validation_p90_output_bytes: u64,
        acp_cap_validation_p90_aggregate_bytes: u64,
        acp_legacy_broad_discovery_timeout_ms: u64,
        acp_legacy_broad_discovery_truncation_reason: String,
        acp_reconciliation_pending: bool,
    }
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
        let count = |f: fn(&OutputDiscoveryDecision) -> bool| {
            p.decisions.iter().filter(|d| f(d)).count() as i64
        };
        let (missing, rejected, stale) = (
            count(|d| d.status == S::Missing),
            count(|d| d.status == S::Rejected),
            count(|d| d.reason == OutputDiscoveryReason::StaleExpectedOutput),
        );
        let meta_trunc = p.bounded_meta_root_discovery.as_ref().is_some_and(|d| {
            d.truncated_by_file_cap || d.truncated_by_file_size || d.truncated_by_total_bytes
        });
        p.acp_expected_output_spec_count
            .get_or_insert(p.pre_prompt_expected_outputs.len() as u64);
        p.acp_expected_outputs_found_count
            .get_or_insert_with(|| count(|d| d.status == S::Accepted));
        p.acp_expected_outputs_missing_count.get_or_insert(missing);
        p.acp_expected_outputs_rejected_count
            .get_or_insert(rejected);
        p.acp_expected_outputs_stale_count.get_or_insert(stale);
        p.acp_meta_discovery_truncated.get_or_insert(meta_trunc);
        p.acp_meta_discovery_truncation_reason =
            p.acp_meta_discovery_truncation_reason.or_else(|| {
                let d = p.bounded_meta_root_discovery.as_ref()?;
                if d.truncated_by_file_cap {
                    Some("file_cap".into())
                } else if d.truncated_by_file_size {
                    Some("per_file_bytes".into())
                } else if d.truncated_by_total_bytes {
                    Some("total_bytes".into())
                } else {
                    None
                }
            });
        p.acp_legacy_broad_discovery_used
            .get_or_insert(p.legacy_broad_discovery_used);
        p.acp_git_manifest_status = p
            .acp_git_manifest_status
            .or_else(|| p.git_manifest_status.clone());
        p.acp_resume_discovery_warning = p
            .acp_resume_discovery_warning
            .or_else(|| p.resume_warnings.first().cloned());
        p.acp_discovery_schema_version
            .get_or_insert_with(|| p.schema_version.clone());
        p.acp_missing_required_output_count.get_or_insert(missing);
        p.acp_rejected_output_count.get_or_insert(rejected);
        p.acp_stale_output_count.get_or_insert(stale);
        p.acp_exact_output_acceptance_timeout.get_or_insert(false);
        p.acp_exact_output_aggregate_bytes = p.acp_exact_output_aggregate_bytes.or_else(|| {
            p.decisions
                .iter()
                .filter_map(|d| d.aggregate_bytes_after_acceptance)
                .max()
        });
        p.acp_exact_output_aggregate_cap_hit.get_or_insert_with(|| {
            p.decisions
                .iter()
                .any(|d| d.reason == OutputDiscoveryReason::AggregateExactOutputCap)
        });
        p.acp_legacy_broad_discovery_timeout_ms
            .get_or_insert(LEGACY_BROAD_DISCOVERY_TIMEOUT.as_millis() as u64);
        p.acp_legacy_broad_discovery_truncation_reason =
            p.acp_legacy_broad_discovery_truncation_reason.or_else(|| {
                p.warnings.iter().find_map(|w| {
                    w.strip_prefix("legacy_broad_discovery_truncated:")
                        .map(str::to_string)
                })
            });
        Self {
            agent_execution_id: p.agent_execution_id.clone(),
            discovery_schema_version: p.schema_version.clone(),
            legacy_broad_discovery_used: p.legacy_broad_discovery_used,
            missing_required_output_count: missing,
            rejected_output_count: rejected,
            stale_output_count: stale,
            meta_discovery_truncated: meta_trunc,
            git_manifest_status: p.git_manifest_status.clone(),
            resume_warning_count: p.resume_warnings.len() as i64,
            payload: p,
            created_at: now,
            updated_at: now,
        }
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

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LegacyBroadDiscoverySnapshot {
    pub root_path: String,
    pub files: HashSet<String>,
    pub files_visited: usize,
    pub total_bytes: u64,
    pub truncated_by_file_cap: bool,
    pub truncated_by_file_size: bool,
    pub truncated_by_total_bytes: bool,
    pub timed_out: bool,
    #[serde(default)]
    pub warnings: Vec<String>,
}

impl LegacyBroadDiscoverySnapshot {
    fn skipped(root_path: String, warning: impl Into<String>) -> Self {
        Self {
            root_path,
            warnings: vec![warning.into()],
            ..Self::default()
        }
    }

    pub fn was_truncated(&self) -> bool {
        self.truncated_by_file_cap
            || self.truncated_by_file_size
            || self.truncated_by_total_bytes
            || self.timed_out
    }
}

impl BoundedMetaRootDiscovery {
    fn skipped(root_path: String, warning: impl Into<String>) -> Self {
        Self {
            root_path,
            warnings: vec![warning.into()],
            ..Self::default()
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiscoveryPathKind {
    RegularFile,
    Directory,
    Symlink,
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscoveryPathMetadata {
    pub kind: DiscoveryPathKind,
    pub size_bytes: u64,
}

pub trait DiscoveryFilesystem: Send + Sync {
    fn path_metadata_with_recorder(
        &self,
        path: &Path,
        recorder: &dyn DiscoveryOperationRecorder,
    ) -> Option<DiscoveryPathMetadata>;

    fn canonicalize_path_with_recorder(
        &self,
        path: &Path,
        recorder: &dyn DiscoveryOperationRecorder,
    ) -> Option<PathBuf>;

    fn read_file_with_cap_and_recorder(
        &self,
        path: &Path,
        max_bytes: u64,
        recorder: &dyn DiscoveryOperationRecorder,
    ) -> Option<Vec<u8>>;

    fn capture_expected_path_baseline_with_recorder(
        &self,
        path: &Path,
        recorder: &dyn DiscoveryOperationRecorder,
    ) -> ExpectedPathBaseline;

    fn capture_pre_prompt_expected_output_metadata_with_recorder(
        &self,
        spec: &ExpectedOutputSpec,
        context: &PrePromptExpectedOutputContext,
        recorder: &dyn DiscoveryOperationRecorder,
    ) -> PrePromptExpectedOutputMetadata;

    fn discover_bounded_meta_root_artifacts_with_recorder(
        &self,
        root: &Path,
        recorder: &dyn DiscoveryOperationRecorder,
    ) -> BoundedMetaRootDiscovery;

    fn snapshot_legacy_broad_discovery_with_recorder(
        &self,
        root: &Path,
        recorder: &dyn DiscoveryOperationRecorder,
    ) -> LegacyBroadDiscoverySnapshot;

    fn expected_path_has_current_content_with_recorder(
        &self,
        baseline: &ExpectedPathBaseline,
        recorder: &dyn DiscoveryOperationRecorder,
    ) -> bool;

    fn expected_output_has_current_content_with_recorder(
        &self,
        spec: &ExpectedOutputSpec,
        baseline: &PrePromptExpectedOutputMetadata,
        context: &PrePromptExpectedOutputContext,
        recorder: &dyn DiscoveryOperationRecorder,
    ) -> bool;
}

fn baseline_content_changed(
    baseline: &ExpectedPathBaseline,
    current: &ExpectedPathBaseline,
) -> bool {
    use ExpectedPathBaselineStatus as S;
    match (&baseline.status, &current.status) {
        (S::Absent, S::RegularContentCaptured) => true,
        (S::RegularContentCaptured, S::RegularContentCaptured) => {
            baseline.content != current.content
        }
        _ => false,
    }
}

fn metadata_digest_changed(
    baseline: &PrePromptExpectedOutputMetadata,
    current: &PrePromptExpectedOutputMetadata,
) -> bool {
    use ExpectedPathBaselineStatus as S;
    match (&baseline.baseline_status, &current.baseline_status) {
        (S::Absent, S::RegularContentCaptured) => true,
        (S::RegularContentCaptured, S::RegularContentCaptured)
        | (S::DirectoryManifestCaptured, S::DirectoryManifestCaptured) => {
            baseline.content_digest != current.content_digest
        }
        _ => false,
    }
}

fn rec(recorder: &dyn DiscoveryOperationRecorder, kind: DiscoveryOperationKind, path: &Path) {
    recorder.record(DiscoveryOperation::path(kind, path));
}

#[derive(Debug, Clone, Copy, Default)]
pub struct StdDiscoveryFilesystem;

impl DiscoveryFilesystem for StdDiscoveryFilesystem {
    fn path_metadata_with_recorder(
        &self,
        path: &Path,
        recorder: &dyn DiscoveryOperationRecorder,
    ) -> Option<DiscoveryPathMetadata> {
        rec(recorder, DiscoveryOperationKind::SymlinkMetadata, path);
        let m = std::fs::symlink_metadata(path).ok()?;
        let kind = if m.file_type().is_symlink() {
            DiscoveryPathKind::Symlink
        } else if m.is_file() {
            DiscoveryPathKind::RegularFile
        } else if m.is_dir() {
            DiscoveryPathKind::Directory
        } else {
            DiscoveryPathKind::Other
        };
        Some(DiscoveryPathMetadata {
            kind,
            size_bytes: m.len(),
        })
    }

    fn canonicalize_path_with_recorder(
        &self,
        path: &Path,
        recorder: &dyn DiscoveryOperationRecorder,
    ) -> Option<PathBuf> {
        rec(recorder, DiscoveryOperationKind::Canonicalize, path);
        std::fs::canonicalize(path).ok()
    }

    fn read_file_with_cap_and_recorder(
        &self,
        path: &Path,
        max_bytes: u64,
        recorder: &dyn DiscoveryOperationRecorder,
    ) -> Option<Vec<u8>> {
        let m = self.path_metadata_with_recorder(path, recorder)?;
        if m.kind != DiscoveryPathKind::RegularFile || m.size_bytes > max_bytes {
            return None;
        }
        rec(recorder, DiscoveryOperationKind::ReadFile, path);
        std::fs::read(path).ok()
    }

    fn capture_expected_path_baseline_with_recorder(
        &self,
        path: &Path,
        recorder: &dyn DiscoveryOperationRecorder,
    ) -> ExpectedPathBaseline {
        Self::capture_expected_path_baseline_with_recorder(path, recorder)
    }

    fn capture_pre_prompt_expected_output_metadata_with_recorder(
        &self,
        spec: &ExpectedOutputSpec,
        context: &PrePromptExpectedOutputContext,
        recorder: &dyn DiscoveryOperationRecorder,
    ) -> PrePromptExpectedOutputMetadata {
        Self::capture_pre_prompt_expected_output_metadata_with_recorder(spec, context, recorder)
    }

    fn discover_bounded_meta_root_artifacts_with_recorder(
        &self,
        root: &Path,
        recorder: &dyn DiscoveryOperationRecorder,
    ) -> BoundedMetaRootDiscovery {
        Self::discover_bounded_meta_root_artifacts_with_recorder(root, recorder)
    }

    fn snapshot_legacy_broad_discovery_with_recorder(
        &self,
        root: &Path,
        recorder: &dyn DiscoveryOperationRecorder,
    ) -> LegacyBroadDiscoverySnapshot {
        Self::snapshot_legacy_broad_discovery_with_recorder(root, recorder)
    }

    fn expected_path_has_current_content_with_recorder(
        &self,
        baseline: &ExpectedPathBaseline,
        recorder: &dyn DiscoveryOperationRecorder,
    ) -> bool {
        let current = Self::capture_expected_path_baseline_with_recorder(
            Path::new(&baseline.target_path),
            recorder,
        );
        baseline_content_changed(baseline, &current)
    }

    fn expected_output_has_current_content_with_recorder(
        &self,
        spec: &ExpectedOutputSpec,
        baseline: &PrePromptExpectedOutputMetadata,
        context: &PrePromptExpectedOutputContext,
        recorder: &dyn DiscoveryOperationRecorder,
    ) -> bool {
        if !matches!(
            baseline.baseline_status,
            ExpectedPathBaselineStatus::Absent
                | ExpectedPathBaselineStatus::RegularContentCaptured
                | ExpectedPathBaselineStatus::DirectoryManifestCaptured
        ) {
            return false;
        }
        let current =
            capture_pre_prompt_expected_output_metadata(spec, context, None, None, recorder);
        metadata_digest_changed(baseline, &current)
    }
}

#[derive(Debug, Clone, Default)]
pub struct FakeDiscoveryFilesystem {
    expected_path_baselines: BTreeMap<String, ExpectedPathBaseline>,
    pre_prompt_metadata: BTreeMap<String, PrePromptExpectedOutputMetadata>,
    bounded_meta_root_discoveries: BTreeMap<String, BoundedMetaRootDiscovery>,
    legacy_broad_discoveries: BTreeMap<String, LegacyBroadDiscoverySnapshot>,
    path_metadata: BTreeMap<String, DiscoveryPathMetadata>,
    canonical_paths: BTreeMap<String, PathBuf>,
    file_bytes: BTreeMap<String, Vec<u8>>,
}

macro_rules! fake_with_map {
    ($($fn_name:ident ($field:ident : $ty:ty)),* $(,)?) => {
        $(
            pub fn $fn_name(mut self, key: impl Into<String>, value: $ty) -> Self {
                self.$field.insert(key.into(), value);
                self
            }
        )*
    };
}

impl FakeDiscoveryFilesystem {
    pub fn new() -> Self {
        Self::default()
    }

    fake_with_map!(
        with_expected_path_baseline(expected_path_baselines: ExpectedPathBaseline),
        with_pre_prompt_metadata(pre_prompt_metadata: PrePromptExpectedOutputMetadata),
        with_bounded_meta_root_discovery(bounded_meta_root_discoveries: BoundedMetaRootDiscovery),
        with_path_metadata(path_metadata: DiscoveryPathMetadata),
        with_canonical_path(canonical_paths: PathBuf),
        with_file_bytes(file_bytes: Vec<u8>),
    );
}

impl DiscoveryFilesystem for FakeDiscoveryFilesystem {
    fn path_metadata_with_recorder(
        &self,
        path: &Path,
        recorder: &dyn DiscoveryOperationRecorder,
    ) -> Option<DiscoveryPathMetadata> {
        rec(recorder, DiscoveryOperationKind::SymlinkMetadata, path);
        let key = path.to_string_lossy().into_owned();
        self.path_metadata.get(&key).cloned().or_else(|| {
            self.file_bytes.get(&key).map(|b| DiscoveryPathMetadata {
                kind: DiscoveryPathKind::RegularFile,
                size_bytes: b.len() as u64,
            })
        })
    }

    fn canonicalize_path_with_recorder(
        &self,
        path: &Path,
        recorder: &dyn DiscoveryOperationRecorder,
    ) -> Option<PathBuf> {
        rec(recorder, DiscoveryOperationKind::Canonicalize, path);
        self.canonical_paths
            .get(&path.to_string_lossy().into_owned())
            .cloned()
            .or_else(|| Some(path.to_path_buf()))
    }

    fn read_file_with_cap_and_recorder(
        &self,
        path: &Path,
        max_bytes: u64,
        recorder: &dyn DiscoveryOperationRecorder,
    ) -> Option<Vec<u8>> {
        rec(recorder, DiscoveryOperationKind::ReadFile, path);
        let b = self
            .file_bytes
            .get(&path.to_string_lossy().into_owned())?
            .clone();
        (b.len() as u64 <= max_bytes).then_some(b)
    }

    fn capture_expected_path_baseline_with_recorder(
        &self,
        path: &Path,
        recorder: &dyn DiscoveryOperationRecorder,
    ) -> ExpectedPathBaseline {
        rec(
            recorder,
            DiscoveryOperationKind::CaptureExpectedPathBaseline,
            path,
        );
        self.expected_path_baselines
            .get(&path.to_string_lossy().into_owned())
            .cloned()
            .unwrap_or_else(|| ExpectedPathBaseline::absent(path))
    }

    fn capture_pre_prompt_expected_output_metadata_with_recorder(
        &self,
        spec: &ExpectedOutputSpec,
        context: &PrePromptExpectedOutputContext,
        recorder: &dyn DiscoveryOperationRecorder,
    ) -> PrePromptExpectedOutputMetadata {
        recorder.record(DiscoveryOperation::output(
            DiscoveryOperationKind::CapturePrePromptMetadata,
            spec,
        ));
        self.pre_prompt_metadata
            .get(&spec.output_name)
            .cloned()
            .unwrap_or_else(|| PrePromptExpectedOutputMetadata::absent(spec, context))
    }

    fn discover_bounded_meta_root_artifacts_with_recorder(
        &self,
        root: &Path,
        recorder: &dyn DiscoveryOperationRecorder,
    ) -> BoundedMetaRootDiscovery {
        rec(
            recorder,
            DiscoveryOperationKind::BoundedMetaRootDiscovery,
            root,
        );
        let key = root.to_string_lossy().into_owned();
        self.bounded_meta_root_discoveries
            .get(&key)
            .cloned()
            .unwrap_or_else(|| {
                BoundedMetaRootDiscovery::skipped(key, "fake_discovery_not_configured")
            })
    }

    fn snapshot_legacy_broad_discovery_with_recorder(
        &self,
        root: &Path,
        recorder: &dyn DiscoveryOperationRecorder,
    ) -> LegacyBroadDiscoverySnapshot {
        rec(recorder, DiscoveryOperationKind::LegacyBroadDiscovery, root);
        let key = root.to_string_lossy().into_owned();
        self.legacy_broad_discoveries
            .get(&key)
            .cloned()
            .unwrap_or_else(|| {
                LegacyBroadDiscoverySnapshot::skipped(key, "fake_legacy_discovery_not_configured")
            })
    }

    fn expected_path_has_current_content_with_recorder(
        &self,
        baseline: &ExpectedPathBaseline,
        recorder: &dyn DiscoveryOperationRecorder,
    ) -> bool {
        let cur = self.capture_expected_path_baseline_with_recorder(
            Path::new(&baseline.target_path),
            recorder,
        );
        baseline_content_changed(baseline, &cur)
    }

    fn expected_output_has_current_content_with_recorder(
        &self,
        spec: &ExpectedOutputSpec,
        baseline: &PrePromptExpectedOutputMetadata,
        context: &PrePromptExpectedOutputContext,
        recorder: &dyn DiscoveryOperationRecorder,
    ) -> bool {
        let cur =
            self.capture_pre_prompt_expected_output_metadata_with_recorder(spec, context, recorder);
        metadata_digest_changed(baseline, &cur)
    }
}

impl StdDiscoveryFilesystem {
    pub fn snapshot_legacy_broad_discovery(root: impl AsRef<Path>) -> LegacyBroadDiscoverySnapshot {
        Self::snapshot_legacy_broad_discovery_with_recorder(root, &NoopDiscoveryOperationRecorder)
    }

    pub fn snapshot_legacy_broad_discovery_with_recorder(
        root: impl AsRef<Path>,
        recorder: &dyn DiscoveryOperationRecorder,
    ) -> LegacyBroadDiscoverySnapshot {
        let policy = WalkPolicy {
            op_kind: DiscoveryOperationKind::LegacyBroadDiscovery,
            skip_prefix: "legacy_root",
            max_files: LEGACY_BROAD_DISCOVERY_MAX_FILES,
            max_bytes_per_file: LEGACY_BROAD_DISCOVERY_MAX_BYTES_PER_FILE,
            max_total_bytes: LEGACY_BROAD_DISCOVERY_MAX_TOTAL_BYTES,
            timeout: Some(LEGACY_BROAD_DISCOVERY_TIMEOUT),
            skip_dir: |p| Self::should_skip_generated_state_dir(p),
            skip_file: Some(|p| Self::should_skip_generated_state_file(p)),
        };
        match walk_bounded_directory(root.as_ref(), policy, recorder) {
            Err((root_path, warning)) => LegacyBroadDiscoverySnapshot::skipped(root_path, warning),
            Ok(out) => LegacyBroadDiscoverySnapshot {
                root_path: out.root_path,
                files: out.paths.into_iter().collect(),
                files_visited: out.files_visited,
                total_bytes: out.total_bytes,
                truncated_by_file_cap: out.truncated_by_file_cap,
                truncated_by_file_size: out.truncated_by_file_size,
                truncated_by_total_bytes: out.truncated_by_total_bytes,
                timed_out: out.timed_out,
                warnings: out.warnings,
            },
        }
    }

    pub fn capture_expected_path_baseline(path: impl AsRef<Path>) -> ExpectedPathBaseline {
        Self::capture_expected_path_baseline_with_recorder(path, &NoopDiscoveryOperationRecorder)
    }

    pub fn capture_expected_path_baseline_with_recorder(
        path: impl AsRef<Path>,
        recorder: &dyn DiscoveryOperationRecorder,
    ) -> ExpectedPathBaseline {
        use ExpectedPathBaselineStatus as S;
        let path = path.as_ref();
        let target_path = path.to_string_lossy().into_owned();
        rec(
            recorder,
            DiscoveryOperationKind::CaptureExpectedPathBaseline,
            path,
        );
        let Ok(metadata) = std::fs::metadata(path) else {
            return ExpectedPathBaseline::with_status(target_path, S::Absent);
        };
        if !metadata.is_file() {
            return ExpectedPathBaseline::with_status(target_path, S::NotRegularFile);
        }
        if metadata.len() > DEFAULT_EXACT_PATH_READ_CAP_BYTES {
            return ExpectedPathBaseline::with_status(target_path, S::Oversized);
        }
        rec(recorder, DiscoveryOperationKind::ReadFile, path);
        match std::fs::read(path) {
            Ok(content) => ExpectedPathBaseline {
                target_path,
                status: S::RegularContentCaptured,
                content: Some(content),
            },
            Err(_) => ExpectedPathBaseline::with_status(target_path, S::Unreadable),
        }
    }

    pub fn capture_pre_prompt_expected_output_metadata(
        spec: &ExpectedOutputSpec,
        context: &PrePromptExpectedOutputContext,
    ) -> PrePromptExpectedOutputMetadata {
        Self::capture_pre_prompt_expected_output_metadata_with_recorder(
            spec,
            context,
            &NoopDiscoveryOperationRecorder,
        )
    }

    pub fn capture_pre_prompt_expected_output_metadata_with_recorder(
        spec: &ExpectedOutputSpec,
        context: &PrePromptExpectedOutputContext,
        recorder: &dyn DiscoveryOperationRecorder,
    ) -> PrePromptExpectedOutputMetadata {
        capture_pre_prompt_expected_output_metadata(spec, context, None, None, recorder)
    }

    pub fn capture_bounded_pre_prompt_expected_output_metadata(
        specs: &[ExpectedOutputSpec],
        context: &PrePromptExpectedOutputContext,
    ) -> Vec<PrePromptExpectedOutputMetadata> {
        Self::capture_bounded_pre_prompt_expected_output_metadata_with_bounds(
            specs,
            context,
            PrePromptMetadataBounds::default(),
        )
    }

    pub fn capture_bounded_pre_prompt_expected_output_metadata_with_bounds(
        specs: &[ExpectedOutputSpec],
        context: &PrePromptExpectedOutputContext,
        bounds: PrePromptMetadataBounds,
    ) -> Vec<PrePromptExpectedOutputMetadata> {
        Self::capture_bounded_pre_prompt_expected_output_metadata_with_bounds_and_recorder(
            specs,
            context,
            bounds,
            &NoopDiscoveryOperationRecorder,
        )
    }

    pub fn capture_bounded_pre_prompt_expected_output_metadata_with_bounds_and_recorder(
        specs: &[ExpectedOutputSpec],
        context: &PrePromptExpectedOutputContext,
        bounds: PrePromptMetadataBounds,
        recorder: &dyn DiscoveryOperationRecorder,
    ) -> Vec<PrePromptExpectedOutputMetadata> {
        recorder.record(
            DiscoveryOperation::new(DiscoveryOperationKind::BoundedPrePromptMetadata)
                .with_detail("spec_count", specs.len().to_string())
                .with_detail(
                    "max_expected_output_specs",
                    bounds.max_expected_output_specs.to_string(),
                )
                .with_detail(
                    "aggregate_digest_read_budget_bytes",
                    bounds.aggregate_digest_read_budget_bytes.to_string(),
                ),
        );
        let deadline = Instant::now()
            .checked_add(bounds.timeout)
            .unwrap_or_else(Instant::now);
        let mut rem = bounds.aggregate_digest_read_budget_bytes;
        let mut out = Vec::with_capacity(specs.len());
        for (i, spec) in specs.iter().enumerate() {
            if i >= bounds.max_expected_output_specs || Instant::now() >= deadline {
                out.push(PrePromptExpectedOutputMetadata::empty(
                    spec,
                    context,
                    "unknown",
                    ExpectedPathBaselineStatus::MetadataTimeout,
                ));
                continue;
            }
            let m = capture_pre_prompt_expected_output_metadata(
                spec,
                context,
                Some(rem),
                Some(deadline),
                recorder,
            );
            if m.baseline_status == ExpectedPathBaselineStatus::RegularContentCaptured {
                if let Some(sz) = m.size_bytes {
                    rem = rem.saturating_sub(sz);
                }
            }
            out.push(m);
        }
        out
    }

    pub fn should_skip_generated_state_dir(path: impl AsRef<Path>) -> bool {
        let path = path.as_ref();
        [
            &[".chainworks", "worktrees"][..],
            &[".chainworks", "backups"],
            &[".claude", "worktrees"],
            &[".git", "objects"],
        ]
        .iter()
        .any(|suffix| ends_with_components(path, suffix))
            || path.file_name().and_then(|n| n.to_str()).is_some_and(|n| {
                matches!(
                    n,
                    ".forge-codex-acp" | "target" | "DerivedData" | ".build" | "node_modules"
                )
            })
    }

    pub fn should_skip_generated_state_file(path: impl AsRef<Path>) -> bool {
        let path = path.as_ref();
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            return false;
        };
        let in_cw = path
            .parent()
            .and_then(|p| p.file_name())
            .and_then(|n| n.to_str())
            == Some(".chainworks");
        in_cw && (name.contains(".db.backup-") || name.ends_with(".sqlite"))
    }

    pub fn discover_bounded_meta_root_artifacts(
        root: impl AsRef<Path>,
    ) -> BoundedMetaRootDiscovery {
        Self::discover_bounded_meta_root_artifacts_with_recorder(
            root,
            &NoopDiscoveryOperationRecorder,
        )
    }

    pub fn discover_bounded_meta_root_artifacts_with_recorder(
        root: impl AsRef<Path>,
        recorder: &dyn DiscoveryOperationRecorder,
    ) -> BoundedMetaRootDiscovery {
        let policy = WalkPolicy {
            op_kind: DiscoveryOperationKind::BoundedMetaRootDiscovery,
            skip_prefix: "chainworks_meta_root",
            max_files: BOUNDED_META_ROOT_MAX_FILES,
            max_bytes_per_file: BOUNDED_META_ROOT_MAX_BYTES_PER_FILE,
            max_total_bytes: BOUNDED_META_ROOT_MAX_TOTAL_BYTES,
            timeout: None,
            skip_dir: should_skip_bounded_meta_root_dir,
            skip_file: None,
        };
        match walk_bounded_directory(root.as_ref(), policy, recorder) {
            Err((root_path, warning)) => BoundedMetaRootDiscovery::skipped(root_path, warning),
            Ok(mut out) => {
                if !out.truncated_by_file_cap && !out.truncated_by_total_bytes {
                    out.paths.sort();
                }
                BoundedMetaRootDiscovery {
                    root_path: out.root_path,
                    artifact_paths: out.paths,
                    files_visited: out.files_visited,
                    total_bytes: out.total_bytes,
                    latency_ms: None,
                    truncated_by_file_cap: out.truncated_by_file_cap,
                    truncated_by_file_size: out.truncated_by_file_size,
                    truncated_by_total_bytes: out.truncated_by_total_bytes,
                    warnings: out.warnings,
                }
            }
        }
    }
}

fn expired(deadline: Option<Instant>) -> bool {
    deadline.is_some_and(|d| Instant::now() >= d)
}

fn capture_pre_prompt_expected_output_metadata(
    spec: &ExpectedOutputSpec,
    context: &PrePromptExpectedOutputContext,
    digest_budget_remaining: Option<u64>,
    deadline: Option<Instant>,
    recorder: &dyn DiscoveryOperationRecorder,
) -> PrePromptExpectedOutputMetadata {
    use ExpectedPathBaselineStatus as S;
    let target = Path::new(&spec.target_path);
    recorder.record(DiscoveryOperation::output(
        DiscoveryOperationKind::CapturePrePromptMetadata,
        spec,
    ));
    let mut m = PrePromptExpectedOutputMetadata::absent(spec, context);
    let fail = |mut m: PrePromptExpectedOutputMetadata, s| {
        m.baseline_status = s;
        m
    };

    rec(recorder, DiscoveryOperationKind::SymlinkMetadata, target);
    let Ok(link) = std::fs::symlink_metadata(target) else {
        return m;
    };
    if expired(deadline) {
        return fail(m, S::MetadataTimeout);
    }
    m.existed = true;
    m.file_type = if link.file_type().is_symlink() {
        "symlink"
    } else if link.is_file() {
        "regular"
    } else if link.is_dir() {
        "directory"
    } else {
        "other"
    }
    .into();

    rec(recorder, DiscoveryOperationKind::Canonicalize, target);
    let Ok(canonical) = std::fs::canonicalize(target) else {
        return fail(m, S::Unreadable);
    };
    m.canonical_path = Some(canonical.to_string_lossy().into_owned());

    let Some(root_class) = authorized_root_class_for_canonical_path(spec, &canonical) else {
        let s = if link.file_type().is_symlink() {
            S::SymlinkEscape
        } else {
            S::UnauthorizedRoot
        };
        return fail(m, s);
    };
    m.root_class = root_class;

    let Ok(file_meta) = std::fs::metadata(&canonical) else {
        return fail(m, S::Unreadable);
    };
    m.mtime_ns = metadata_mtime_ns(&file_meta);
    if !file_meta.is_file() {
        if file_meta.is_dir() {
            m.file_type = "directory".into();
            match capture_directory_manifest(&canonical, spec.max_bytes, deadline, recorder) {
                Ok(manifest) => {
                    m.size_bytes = Some(manifest.total_bytes);
                    m.file_count = Some(manifest.file_count);
                    m.content_digest = Some(manifest.digest);
                    m.baseline_status = S::DirectoryManifestCaptured;
                }
                Err(status) => m.baseline_status = status,
            }
            return m;
        }
        m.file_type = "other".into();
        return fail(m, S::NotRegularFile);
    }

    m.file_type = "regular".into();
    m.size_bytes = Some(file_meta.len());
    if file_meta.len() > spec.max_bytes {
        return fail(m, S::Oversized);
    }
    if expired(deadline) {
        return fail(m, S::MetadataTimeout);
    }
    if digest_budget_remaining.is_some_and(|rem| file_meta.len() > rem) {
        return fail(m, S::Uncertain);
    }

    rec(recorder, DiscoveryOperationKind::ReadFile, &canonical);
    match std::fs::read(&canonical) {
        Ok(_) if expired(deadline) => m.baseline_status = S::MetadataTimeout,
        Ok(content) => {
            m.content_digest = Some(sha256_digest(&content));
            m.baseline_status = S::RegularContentCaptured;
        }
        Err(_) => m.baseline_status = S::Unreadable,
    }
    m
}

fn authorized_root_class_for_canonical_path(
    spec: &ExpectedOutputSpec,
    canonical_path: &Path,
) -> Option<OutputRootClass> {
    spec.authorized_roots.iter().find_map(|root| {
        let root_path = Path::new(&root.root_path);
        let canonical_root = std::fs::canonicalize(root_path).unwrap_or_else(|_| {
            if root_path.is_absolute() {
                root_path.to_path_buf()
            } else {
                std::env::current_dir()
                    .map(|cwd| cwd.join(root_path))
                    .unwrap_or_else(|_| root_path.to_path_buf())
            }
        });
        canonical_path
            .starts_with(&canonical_root)
            .then_some(root.root_class)
    })
}

fn metadata_mtime_ns(metadata: &std::fs::Metadata) -> Option<i128> {
    metadata
        .modified()
        .ok()
        .and_then(|m| m.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_nanos() as i128)
}

fn sha256_digest(bytes: &[u8]) -> String {
    format!("sha256:{:x}", Sha256::digest(bytes))
}

struct DirectoryManifestCapture {
    file_count: u64,
    total_bytes: u64,
    digest: String,
}

fn capture_directory_manifest(
    root: &Path,
    max_bytes: u64,
    deadline: Option<Instant>,
    recorder: &dyn DiscoveryOperationRecorder,
) -> Result<DirectoryManifestCapture, ExpectedPathBaselineStatus> {
    use DiscoveryOperationKind as Op;
    use ExpectedPathBaselineStatus as S;
    let (mut stack, mut files, mut total_bytes) = (vec![root.to_path_buf()], Vec::new(), 0u64);
    while let Some(dir) = stack.pop() {
        if expired(deadline) {
            return Err(S::MetadataTimeout);
        }
        rec(recorder, Op::ReadDir, &dir);
        let mut entries: Vec<PathBuf> = std::fs::read_dir(&dir)
            .map_err(|_| S::Unreadable)?
            .flatten()
            .map(|e| e.path())
            .collect();
        entries.sort();
        for path in entries {
            if expired(deadline) {
                return Err(S::MetadataTimeout);
            }
            rec(recorder, Op::SymlinkMetadata, &path);
            let meta = std::fs::symlink_metadata(&path).map_err(|_| S::Unreadable)?;
            if meta.file_type().is_symlink() {
                continue;
            }
            if meta.is_dir() {
                stack.push(path);
                continue;
            }
            if !meta.is_file() {
                continue;
            }
            total_bytes = total_bytes.saturating_add(meta.len());
            if total_bytes > max_bytes {
                return Err(S::Oversized);
            }
            files.push(path);
        }
    }
    files.sort();
    let mut hasher = Sha256::new();
    for path in &files {
        hasher.update(
            path.strip_prefix(root)
                .unwrap_or(path)
                .to_string_lossy()
                .as_bytes(),
        );
        hasher.update([0]);
        rec(recorder, Op::ReadFile, path);
        let bytes = std::fs::read(path).map_err(|_| S::Unreadable)?;
        hasher.update((bytes.len() as u64).to_le_bytes());
        hasher.update([0]);
        hasher.update(Sha256::digest(&bytes));
        hasher.update([0]);
    }
    Ok(DirectoryManifestCapture {
        file_count: files.len() as u64,
        total_bytes,
        digest: format!("sha256:{:x}", hasher.finalize()),
    })
}

#[derive(Default)]
struct WalkOutcome {
    root_path: String,
    paths: Vec<String>,
    files_visited: usize,
    total_bytes: u64,
    truncated_by_file_cap: bool,
    truncated_by_file_size: bool,
    truncated_by_total_bytes: bool,
    timed_out: bool,
    warnings: Vec<String>,
}

struct WalkPolicy {
    op_kind: DiscoveryOperationKind,
    skip_prefix: &'static str,
    max_files: usize,
    max_bytes_per_file: u64,
    max_total_bytes: u64,
    timeout: Option<Duration>,
    skip_dir: fn(&Path) -> bool,
    skip_file: Option<fn(&Path) -> bool>,
}

fn walk_bounded_directory(
    root: &Path,
    policy: WalkPolicy,
    recorder: &dyn DiscoveryOperationRecorder,
) -> Result<WalkOutcome, (String, String)> {
    rec(recorder, policy.op_kind, root);
    let root_path = root.to_string_lossy().into_owned();
    rec(recorder, DiscoveryOperationKind::SymlinkMetadata, root);
    let Ok(root_metadata) = std::fs::symlink_metadata(root) else {
        return Err((root_path, format!("{}_absent", policy.skip_prefix)));
    };
    if !root_metadata.is_dir() || root_metadata.file_type().is_symlink() {
        return Err((root_path, format!("{}_not_directory", policy.skip_prefix)));
    }
    rec(recorder, DiscoveryOperationKind::Canonicalize, root);
    let Ok(canonical_root) = std::fs::canonicalize(root) else {
        return Err((root_path, format!("{}_unreadable", policy.skip_prefix)));
    };

    let mut out = WalkOutcome {
        root_path,
        ..WalkOutcome::default()
    };
    let deadline = policy
        .timeout
        .map(|t| Instant::now().checked_add(t).unwrap_or_else(Instant::now));
    let mut stack = vec![canonical_root.clone()];

    while let Some(dir) = stack.pop() {
        if deadline.is_some_and(|d| Instant::now() >= d) {
            out.timed_out = true;
            return Ok(out);
        }
        rec(recorder, DiscoveryOperationKind::ReadDir, &dir);
        let Ok(entries) = std::fs::read_dir(&dir) else {
            out.warnings
                .push(format!("unreadable_dir:{}", dir.display()));
            continue;
        };
        let mut entries: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
        entries.sort();

        for path in entries {
            if deadline.is_some_and(|d| Instant::now() >= d) {
                out.timed_out = true;
                return Ok(out);
            }
            rec(recorder, DiscoveryOperationKind::SymlinkMetadata, &path);
            let Ok(metadata) = std::fs::symlink_metadata(&path) else {
                out.warnings
                    .push(format!("unreadable_path:{}", path.display()));
                continue;
            };
            if metadata.file_type().is_symlink() {
                continue;
            }
            if metadata.is_dir() {
                if (policy.skip_dir)(&path) {
                    rec(
                        recorder,
                        DiscoveryOperationKind::GeneratedStateDirSkipped,
                        &path,
                    );
                    continue;
                }
                rec(recorder, DiscoveryOperationKind::Canonicalize, &path);
                let Ok(canonical_dir) = std::fs::canonicalize(&path) else {
                    out.warnings
                        .push(format!("unreadable_dir:{}", path.display()));
                    continue;
                };
                if canonical_dir.starts_with(&canonical_root) {
                    stack.push(canonical_dir);
                }
                continue;
            }
            if !metadata.is_file() {
                continue;
            }
            if policy.skip_file.is_some_and(|skip| skip(&path)) {
                rec(
                    recorder,
                    DiscoveryOperationKind::GeneratedStateFileSkipped,
                    &path,
                );
                continue;
            }
            out.files_visited += 1;
            if out.files_visited > policy.max_files {
                out.truncated_by_file_cap = true;
                return Ok(out);
            }
            if metadata.len() > policy.max_bytes_per_file {
                out.truncated_by_file_size = true;
                continue;
            }
            if out.total_bytes.saturating_add(metadata.len()) > policy.max_total_bytes {
                out.truncated_by_total_bytes = true;
                return Ok(out);
            }
            rec(recorder, DiscoveryOperationKind::Canonicalize, &path);
            let Ok(canonical_file) = std::fs::canonicalize(&path) else {
                out.warnings
                    .push(format!("unreadable_file:{}", path.display()));
                continue;
            };
            if canonical_file.starts_with(&canonical_root) {
                out.total_bytes += metadata.len();
                out.paths
                    .push(canonical_file.to_string_lossy().into_owned());
            }
        }
    }
    Ok(out)
}

fn should_skip_bounded_meta_root_dir(path: &Path) -> bool {
    path.file_name().and_then(|n| n.to_str()).is_some_and(|n| {
        matches!(
            n,
            ".git"
                | ".hg"
                | ".svn"
                | ".claude"
                | ".codex"
                | ".gemini"
                | "node_modules"
                | "target"
                | "DerivedData"
                | ".build"
                | "dist"
                | "build"
                | "tmp"
                | "temp"
                | "cache"
        )
    })
}

fn ends_with_components(path: &Path, expected: &[&str]) -> bool {
    let components: Vec<&str> = path
        .components()
        .filter_map(|c| match c {
            Component::Normal(v) => v.to_str(),
            _ => None,
        })
        .collect();
    components.ends_with(expected)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::{Path, PathBuf};
    use std::time::Duration;
    use DiscoveryOperationKind as Op;
    use ExpectedPathBaselineStatus as BS;
    use StdDiscoveryFilesystem as Fs;

    struct TempDir(PathBuf);
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    impl std::ops::Deref for TempDir {
        type Target = Path;
        fn deref(&self) -> &Path {
            &self.0
        }
    }
    impl AsRef<Path> for TempDir {
        fn as_ref(&self) -> &Path {
            &self.0
        }
    }

    fn temp_dir(name: &str) -> TempDir {
        let p =
            std::env::temp_dir().join(format!("chainworks-domain-{name}-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&p).expect("create temp test dir");
        TempDir(p)
    }

    fn write(path: &Path, body: impl AsRef<[u8]>) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(path, body).unwrap();
    }

    fn ctx(attempt_number: u32) -> PrePromptExpectedOutputContext {
        PrePromptExpectedOutputContext {
            agent_execution_id: "agent-exec-1".into(),
            stage_execution_id: "stage-exec-1".into(),
            attempt_number,
            session_generation_id: "session-1".into(),
            prompt_turn_id: "turn-1".into(),
            discovery_generation_id: "discovery-1".into(),
        }
    }

    fn meta_spec(
        root: &Path,
        target: &Path,
        reuse_policy: OutputReusePolicy,
    ) -> ExpectedOutputSpec {
        ExpectedOutputSpec {
            target_path: target.to_string_lossy().into_owned(),
            reuse_policy,
            authorized_roots: vec![AuthorizedRoot {
                root_class: OutputRootClass::ChainworksMetaRoot,
                root_path: root.to_string_lossy().into_owned(),
            }],
            ..crate::test_records::test_expected_output()
        }
    }

    fn cap_bounded(
        specs: &[ExpectedOutputSpec],
        bounds: PrePromptMetadataBounds,
    ) -> Vec<PrePromptExpectedOutputMetadata> {
        Fs::capture_bounded_pre_prompt_expected_output_metadata_with_bounds(specs, &ctx(1), bounds)
    }

    fn has(ops: &[DiscoveryOperation], kind: Op, suffix: Option<&str>) -> bool {
        ops.iter().any(|o| {
            o.kind == kind
                && suffix.is_none_or(|s| o.path.as_deref().is_some_and(|p| p.ends_with(s)))
        })
    }

    #[test]
    fn generated_state_denylist_matches_p053_roots() {
        for p in [
            ".chainworks/worktrees",
            ".chainworks/backups",
            ".forge-codex-acp",
            ".claude/worktrees",
            ".git/objects",
            "control-plane/target",
            "nested/target",
            "DerivedData",
            ".build",
            "node_modules",
        ] {
            assert!(
                Fs::should_skip_generated_state_dir(Path::new(p)),
                "{p} should be denied"
            );
        }
    }

    #[test]
    fn generated_state_file_denylist_matches_db_backups() {
        for (p, exp) in [
            (".chainworks/app.db.backup-20260422", true),
            (".chainworks/app.sqlite", true),
            ("logs/app.sqlite", false),
        ] {
            assert_eq!(Fs::should_skip_generated_state_file(Path::new(p)), exp);
        }
    }

    #[test]
    fn proposal_053_operation_recorder_observes_bounded_discovery_without_generated_state_reads() {
        let root = temp_dir("operation-recorder");
        write(&root.join("logs/report.json"), br#"{"status":"ok"}"#);
        write(&root.join("target/build.log"), b"skip");
        let rec = RecordingDiscoveryOperationRecorder::new();
        let d = Fs::discover_bounded_meta_root_artifacts_with_recorder(&root, &rec);
        assert_eq!(d.artifact_paths.len(), 1);
        let ops = rec.operations();
        assert!(has(&ops, Op::BoundedMetaRootDiscovery, None));
        assert!(has(&ops, Op::GeneratedStateDirSkipped, Some("target")));
        assert!(!has(&ops, Op::ReadDir, Some("target")));
    }

    #[test]
    fn proposal_053_gate_uses_discovery_filesystem_trait_fake() {
        let root = Path::new("/fake/meta-root");
        let rec = RecordingDiscoveryOperationRecorder::new();
        let fake = FakeDiscoveryFilesystem::new()
            .with_expected_path_baseline(
                "/fake/output.json",
                ExpectedPathBaseline {
                    target_path: "/fake/output.json".into(),
                    status: BS::RegularContentCaptured,
                    content: Some(br#"{"ok":true}"#.to_vec()),
                },
            )
            .with_bounded_meta_root_discovery(
                root.to_string_lossy(),
                BoundedMetaRootDiscovery {
                    root_path: root.to_string_lossy().into_owned(),
                    artifact_paths: vec!["/fake/meta-root/report.json".into()],
                    files_visited: 1,
                    total_bytes: 17,
                    latency_ms: Some(0),
                    ..BoundedMetaRootDiscovery::default()
                },
            );
        let fs: &dyn DiscoveryFilesystem = &fake;
        let b =
            fs.capture_expected_path_baseline_with_recorder(Path::new("/fake/output.json"), &rec);
        let d = fs.discover_bounded_meta_root_artifacts_with_recorder(root, &rec);
        assert_eq!(b.status, BS::RegularContentCaptured);
        assert_eq!(d.artifact_paths, vec!["/fake/meta-root/report.json"]);
        let ops = rec.operations();
        assert!(has(
            &ops,
            Op::CaptureExpectedPathBaseline,
            Some("/fake/output.json")
        ));
        assert!(has(&ops, Op::BoundedMetaRootDiscovery, None));
    }

    #[test]
    fn proposal_053_operation_recorder_orders_metadata_before_file_read() {
        let root = temp_dir("operation-recorder-metadata");
        let out = root.join("proposal_review.json");
        write(&out, br#"{"status":"green"}"#);
        let spec = meta_spec(&root, &out, OutputReusePolicy::MustProduce);
        let rec = RecordingDiscoveryOperationRecorder::new();
        let m = Fs::capture_pre_prompt_expected_output_metadata_with_recorder(&spec, &ctx(1), &rec);
        assert_eq!(m.baseline_status, BS::RegularContentCaptured);
        let ops = rec.operations();
        let m_idx = ops
            .iter()
            .position(|o| o.kind == Op::CapturePrePromptMetadata)
            .unwrap();
        let r_idx = ops.iter().position(|o| o.kind == Op::ReadFile).unwrap();
        assert!(m_idx < r_idx);
    }

    #[test]
    fn directory_expected_output_metadata_captures_manifest_without_reading_directory_as_file() {
        let root = temp_dir("directory-output-metadata");
        let articles = root.join("articles");
        write(&articles.join("one.md"), b"# One");
        let spec = ExpectedOutputSpec {
            output_name: "system_articles".into(),
            target_path: articles.to_string_lossy().into_owned(),
            display_label: "System articles".into(),
            authorized_roots: vec![AuthorizedRoot {
                root_class: OutputRootClass::Workspace,
                root_path: root.to_string_lossy().into_owned(),
            }],
            ..crate::test_records::test_expected_output()
        };
        let rec = RecordingDiscoveryOperationRecorder::new();
        let m = Fs::capture_pre_prompt_expected_output_metadata_with_recorder(&spec, &ctx(1), &rec);
        assert_eq!(m.file_type, "directory");
        assert_eq!(m.baseline_status, BS::DirectoryManifestCaptured);
        assert_eq!(m.file_count, Some(1));
        assert!(m.content_digest.is_some() && has(&rec.operations(), Op::ReadDir, None));
    }

    #[test]
    fn baseline_status_uses_regular_digest_captured_wire_value() {
        assert_eq!(
            serde_json::to_string(&BS::RegularContentCaptured).unwrap(),
            "\"regular_digest_captured\""
        );
        assert_eq!(
            serde_json::from_str::<BS>("\"regular_content_captured\"").unwrap(),
            BS::RegularContentCaptured
        );
    }

    #[test]
    fn proposal_053_legacy_broad_discovery_caps_and_skips_generated_state() {
        let root = temp_dir("legacy-broad-discovery-caps");
        write(&root.join("src/result.json"), br#"{"status":"ok"}"#);
        write(&root.join("src/large.json"), vec![b'x'; 1024 * 1024 + 1]);
        write(&root.join("control-plane/target/build.log"), b"skip");
        write(&root.join(".chainworks/run.db.backup-20260422"), b"skip");
        let s = Fs::snapshot_legacy_broad_discovery(&root);
        assert!(s.files.iter().any(|p| p.ends_with("src/result.json")));
        for absent in [
            "src/large.json",
            "control-plane/target/build.log",
            ".chainworks/run.db.backup-20260422",
        ] {
            assert!(!s.files.iter().any(|p| p.ends_with(absent)));
        }
        assert!(s.truncated_by_file_size && s.total_bytes == br#"{"status":"ok"}"#.len() as u64);
    }

    #[test]
    fn proposal_053_bounded_meta_root_discovers_only_small_regular_files() {
        let root = temp_dir("bounded-meta-root");
        write(&root.join("logs/report.json"), br#"{"status":"ok"}"#);
        write(&root.join("target/build.log"), b"skip");
        write(&root.join("large.bin"), vec![b'x'; 1024 * 1024 + 1]);
        let d = Fs::discover_bounded_meta_root_artifacts(&root);
        assert!(d
            .artifact_paths
            .iter()
            .any(|p| p.ends_with("logs/report.json")));
        for absent in ["target/build.log", "large.bin"] {
            assert!(!d.artifact_paths.iter().any(|p| p.ends_with(absent)));
        }
        assert!(d.truncated_by_file_size && d.total_bytes == br#"{"status":"ok"}"#.len() as u64);
    }

    #[cfg(unix)]
    #[test]
    fn proposal_053_bounded_meta_root_never_follows_symlinks() {
        let (root, out) = (
            temp_dir("bounded-meta-root-symlink"),
            temp_dir("bounded-meta-root-outside"),
        );
        let f = out.join("outside.json");
        write(&f, br#"{"outside":true}"#);
        std::os::unix::fs::symlink(&f, root.join("linked.json")).unwrap();
        let d = Fs::discover_bounded_meta_root_artifacts(&root);
        assert!(d.artifact_paths.is_empty() && d.total_bytes == 0);
    }

    #[test]
    fn expected_output_spec_serializes_p053_policy_fields() {
        let spec = ExpectedOutputSpec {
            output_name: "implementation_self_assessment".into(),
            target_path: "/tmp/run/implementation/self-assessment.json".into(),
            display_label: "Implementation self-assessment".into(),
            contract_id: Some("implementation_self_assessment_v2".into()),
            authorized_roots: vec![AuthorizedRoot {
                root_class: OutputRootClass::ChainworksMetaRoot,
                root_path: "/tmp/run".into(),
            }],
            ..crate::test_records::test_expected_output()
        };
        let j = serde_json::to_value(&spec).unwrap();
        assert_eq!(j["output_role"], "machine");
        assert_eq!(j["reuse_policy"], "must_produce");
        assert_eq!(
            j["authorized_roots"][0]["root_class"],
            "chainworks_meta_root"
        );
        assert_eq!(
            serde_json::from_value::<ExpectedOutputSpec>(j).unwrap(),
            spec
        );
    }

    #[test]
    fn pre_prompt_expected_output_metadata_captures_digest_and_root() {
        let root = temp_dir("pre-prompt-metadata");
        let out = root.join("proposal_review.json");
        let body = br#"{"summary":"ok","status":"green"}"#;
        write(&out, body);
        let spec = meta_spec(&root, &out, OutputReusePolicy::AllowUnchangedExisting);
        let m = Fs::capture_pre_prompt_expected_output_metadata(&spec, &ctx(2));
        assert!(m.existed);
        assert_eq!(m.baseline_status, BS::RegularContentCaptured);
        assert_eq!(m.root_class, OutputRootClass::ChainworksMetaRoot);
        assert_eq!(m.file_type, "regular");
        assert_eq!(m.size_bytes, Some(body.len() as u64));
        assert!(m
            .content_digest
            .as_deref()
            .is_some_and(|d| d.starts_with("sha256:") && d.len() == 71));
    }

    #[test]
    fn bounded_pre_prompt_metadata_enforces_spec_count_limit() {
        let root = temp_dir("pre-prompt-metadata-spec-count");
        let specs: Vec<_> = (0..3)
            .map(|i| {
                let out = root.join(format!("output-{i}.json"));
                write(&out, br#"{"status":"green"}"#);
                ExpectedOutputSpec {
                    output_name: format!("output_{i}"),
                    display_label: format!("Output {i}"),
                    ..meta_spec(&root, &out, OutputReusePolicy::AllowUnchangedExisting)
                }
            })
            .collect();
        let m = cap_bounded(
            &specs,
            PrePromptMetadataBounds {
                max_expected_output_specs: 2,
                ..Default::default()
            },
        );
        assert_eq!(m.len(), 3);
        assert_eq!(m[0].baseline_status, BS::RegularContentCaptured);
        assert_eq!(m[1].baseline_status, BS::RegularContentCaptured);
        assert_eq!(m[2].baseline_status, BS::MetadataTimeout);
        assert_eq!(m[2].content_digest, None);
    }

    #[test]
    fn bounded_pre_prompt_metadata_enforces_aggregate_digest_budget() {
        let root = temp_dir("pre-prompt-metadata-aggregate-budget");
        let specs: Vec<_> = [("first", b"1234"), ("second", b"5678")]
            .into_iter()
            .map(|(n, b)| {
                let out = root.join(format!("{n}.json"));
                write(&out, b);
                ExpectedOutputSpec {
                    output_name: n.into(),
                    display_label: n.into(),
                    ..meta_spec(&root, &out, OutputReusePolicy::AllowUnchangedExisting)
                }
            })
            .collect();
        let m = cap_bounded(
            &specs,
            PrePromptMetadataBounds {
                aggregate_digest_read_budget_bytes: 4,
                ..Default::default()
            },
        );
        assert_eq!(m[0].baseline_status, BS::RegularContentCaptured);
        assert_eq!(m[1].baseline_status, BS::Uncertain);
        assert_eq!(m[1].size_bytes, Some(4));
        assert!(m[0].content_digest.is_some() && m[1].content_digest.is_none());
    }

    #[test]
    fn bounded_pre_prompt_metadata_marks_remaining_specs_on_timeout() {
        let root = temp_dir("pre-prompt-metadata-timeout");
        let out = root.join("proposal_review.json");
        write(&out, br#"{"status":"green"}"#);
        let spec = meta_spec(&root, &out, OutputReusePolicy::AllowUnchangedExisting);
        let m = cap_bounded(
            &[spec],
            PrePromptMetadataBounds {
                timeout: Duration::ZERO,
                ..Default::default()
            },
        );
        assert_eq!(m[0].baseline_status, BS::MetadataTimeout);
        assert_eq!(m[0].content_digest, None);
    }

    #[test]
    fn pre_prompt_expected_output_metadata_rejects_unauthorized_root() {
        let (root, out) = (
            temp_dir("pre-prompt-metadata-authorized"),
            temp_dir("pre-prompt-metadata-outside"),
        );
        let f = out.join("proposal_review.json");
        write(&f, br#"{"summary":"ok","status":"green"}"#);
        let spec = meta_spec(&root, &f, OutputReusePolicy::AllowUnchangedExisting);
        let m = Fs::capture_pre_prompt_expected_output_metadata(&spec, &ctx(1));
        assert_eq!(m.baseline_status, BS::UnauthorizedRoot);
        assert_eq!(m.content_digest, None);
    }

    #[test]
    fn output_discovery_decision_names_rejection_reasons() {
        let decision = OutputDiscoveryDecision {
            target_path: "/tmp/proposal_review.json".into(),
            status: OutputDiscoveryStatus::Rejected,
            provenance: Some(OutputDiscoveryProvenance::ExactPath),
            canonical_path: Some("/tmp/proposal_review.json".into()),
            root_class: Some(OutputRootClass::ChainworksMetaRoot),
            baseline_status: Some(BS::RegularContentCaptured),
            size_bytes: Some(18),
            content_digest: Some("sha256:before".into()),
            max_bytes_applied: Some(10 * 1024 * 1024),
            diagnostics: [("freshness".into(), "digest_unchanged".into())].into(),
            ..crate::test_records::test_discovery_decision()
        };
        assert!(!decision.is_accepted());
        let j = serde_json::to_value(&decision).unwrap();
        assert_eq!(j["status"], "rejected");
        assert_eq!(j["reason"], "stale_expected_output");
        assert_eq!(j["provenance"], "exact_path");
        assert!(j.get("accepted_payload_ref").is_none());
    }
}
