pub mod adapters;
pub mod input_context;
pub mod manager;
pub mod prompt_observation;
mod provider_process;
pub mod session;
pub mod storage_credentials;
pub mod source_confinement;
pub use source_confinement::{ObservedSourceConfinement, PreparedSourceConfinedLaunch,
    SourceBrokerAttachment, SourceConfinementObserver, SourceRuntime};
pub mod toolchain_lease;
pub mod toolchain_mapper;
pub mod transport;
pub mod p114_lifetime;
pub mod xcode_broker;
pub mod xcode_coordinator;
pub mod xcode_effect_journal;
pub mod xcode_filesystem_identity;
pub mod xcode_headless;
pub mod xcode_headless_host;
pub mod xcode_headless_runtime;
pub mod xcode_headless_transport;
pub mod xcode_project_trust;
pub mod xcode_shim;
pub mod xcode_target;

pub use manager::{
    AcpLiveSessionProcessBinding, AcpRuntimeManager, BrokeredXcodeLeaseAttachment,
    ProviderSessionResurrectionAttachResult, XcodeBrokerLeaseAttacher,
};
pub use session::{AcpSession, AcpSessionHandle};
pub use xcode_broker::{
    BrokerMcpPolicy, BrokerMcpPolicyDecision, XcodeBrokerHealthSnapshot, XcodeBrokerHealthState,
    XcodeBrokerHttpRouteState, XcodeMcpBackend, XcodeMcpBackendRequestContext, XcodeMcpBridgePool,
    XcodeMcpBridgePoolConfig, XcodeMcpLeaseState,
};
pub use xcode_effect_journal::{
    XcodeDispatchDecision, XcodeEffectJournal, XcodeJournalError, XcodeJournalResult,
};
#[cfg(unix)]
pub use xcode_shim::{
    current_process_uid, dispatch_headless_canonical_gate, handle_xcode_shim_unix_stream,
    handle_xcode_shim_unix_stream_with_grant_resolver,
    handle_xcode_shim_unix_stream_with_peer_credentials, inspect_xcode_shim_process_binding,
    pin_headless_canonical_gate, xcode_shim_peer_credentials, DefaultXcodeShimProcessInspector,
    XcodeCanonicalGateIdentity, XcodeShimGrantResolver, XcodeShimPeerCredentials,
    XcodeShimProcessInspector, XcodeShimResolvedDispatch,
};
pub use xcode_shim::{
    dispatch_xcode_shim_request, dispatch_xcode_shim_socket_request, XcodeHostExecutorPlan,
    XcodeHostExecutorPlanError, XcodeHostExecutorPlanInput, XcodeHostExecutorProcessConfig,
    XcodeHostExecutorProcessOutput, XcodeHostExecutorSimulatorCandidate, XcodeShimCommandPolicy,
    XcodeShimDispatchAttempt, XcodeShimDispatchAuthority, XcodeShimDispatchAuthorization,
    XcodeShimDispatchGrant, XcodeShimDispatchOutcome, XcodeShimDispatchRequest,
    XcodeShimGrantRecord, XcodeShimGrantStore, XcodeShimProcessBinding, XcodeShimRouteDecision,
    XcodeShimSocketDispatchRequest,
};
pub use xcode_target::{
    HostProbeContext, XcodeProcessCandidate, XcodeTargetSelectionConfidence,
    XcodeTargetSelectionInput, XcodeTargetSnapshot,
};

pub mod execution_root;

use std::collections::BTreeMap;

use anyhow::Result;
use domain::agent::AgentStatus;
use domain::discovery::{
    ExpectedOutputSpec, LegacyBroadDiscoveryPolicy, LegacyBroadDiscoverySnapshot,
    PrePromptExpectedOutputMetadata,
};
use domain::ids::{AgentExecutionId, RunId};
use domain::xcode_runtime::{XcodeRuntimeObservationUpdate, XcodeShimWarningEvent};
use serde::{Deserialize, Serialize};

/// In-process launch authority minted only after the engine verifies activated
/// lineage and its immutable manifest. Never restored from serialized requests.
#[derive(Clone, Debug)]
pub struct ApprovedMetadataRoot {
    run_id: RunId,
    agent_execution_id: AgentExecutionId,
    workspace_root: std::path::PathBuf,
    worktree_root: std::path::PathBuf,
    metadata_root: std::path::PathBuf,
    #[cfg(unix)]
    directories: [std::sync::Arc<std::fs::File>; 3],
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ExecutionRequest {
    /// Engine-persisted execution id for runtime observation sinks.
    #[serde(default)]
    pub agent_execution_id: Option<AgentExecutionId>,
    pub run_id: RunId,
    /// Durable stage execution UUID (legacy requests fall back to `stage_id`).
    #[serde(default)]
    pub stage_execution_id: Option<String>,
    pub stage_id: String,
    /// Stage execution attempt number for P053 pre-prompt discovery baselines.
    #[serde(default = "default_attempt_number")]
    pub attempt_number: u32,
    pub agent_id: String,
    pub provider: String,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub workspace_root: String,
    pub prompt: String,
    /// Lossless input binding retained when repair/continuation replaces prompt text.
    #[serde(default)]
    pub input_manifest: Option<input_context::InputManifest>,
    /// Provisioned worktree root for write-enabled or explicit worktree strategies.
    #[serde(default)]
    pub worktree_root: Option<String>,
    #[serde(default)]
    pub worktree_write_enabled: bool,
    #[serde(default)]
    pub worktree_strategy: Option<String>,
    /// Canonical output paths declared by the compiled workflow task.
    #[serde(default)]
    pub expected_output_paths: Vec<String>,
    /// Typed P053 discovery specs (preferred over `expected_output_paths`).
    #[serde(default)]
    pub expected_outputs: Vec<ExpectedOutputSpec>,
    #[serde(default)]
    pub keep_session_alive: bool,
    #[serde(default)]
    pub reuse_existing_session: bool,
    #[serde(default)]
    pub session_generation_id: Option<String>,
    #[serde(default)]
    pub provider_session_id: Option<String>,
    /// Provider-local runtime home (e.g. CODEX_HOME) for exact session-store monitoring.
    #[serde(default)]
    pub provider_runtime_home: Option<String>,
    /// Executable MCP server payloads resolved before ACP startup.
    #[serde(default)]
    pub mcp_servers: Vec<AcpMcpServerPayload>,
    /// P050: Per-run meta root exported as `CHAINWORKS_META_ROOT`.
    #[serde(default)]
    pub chainworks_meta_root: Option<String>,
    /// Engine-approved external metadata root (never restored from JSON/env).
    #[serde(skip)]
    pub approved_metadata_root: Option<ApprovedMetadataRoot>,
    /// P053 compatibility escape hatch for broad workspace/worktree diffing.
    #[serde(default)]
    pub legacy_broad_discovery_policy: LegacyBroadDiscoveryPolicy,
    /// P051: Inject session-scoped PATH shims and dispatch credentials.
    #[serde(default)]
    pub xcode_shim_injection_signal: bool,
    /// P051: Host execution policy bit included in shim credential & reuse decisions.
    #[serde(default)]
    pub requires_xcode_host_execution: bool,
    /// P017 Phase B: Execution owner discriminator (`stage_execution` or `lead_conflict_mediation`).
    #[serde(default = "default_owner_kind")]
    pub owner_kind: String,
    #[serde(default)]
    pub owner_id: Option<String>,
    #[serde(default)]
    pub origin_stage_id: Option<String>,
    #[serde(default)]
    pub origin_stage_execution_id: Option<String>,
    #[serde(default)]
    pub mediation_record_id: Option<String>,
    /// P066 T20: TOOLCHAIN_HOME path for session-scoped Go isolation cleanup.
    #[serde(default)]
    pub toolchain_home: Option<String>,
    #[serde(default)]
    pub toolchain_go_scope_enabled: bool,
    /// P079: Contract-repair canonical paths; grants only exact `fs.write` matches and denies all else.
    #[serde(default)]
    pub p079_repair_canonical_paths: Option<Vec<String>>,
}

fn default_owner_kind() -> String {
    "stage_execution".to_string()
}

fn default_attempt_number() -> u32 {
    1
}

impl ExecutionRequest {
    pub(crate) fn uses_workflow_records(&self) -> bool {
        self.input_manifest
            .as_ref()
            .and_then(input_context::InputManifest::workflow_records)
            .is_some()
    }

    pub fn execution_root(&self) -> Result<&str> {
        Ok(domain::execution_root::select_execution_root(
            &self.workspace_root,
            self.worktree_root.as_deref(),
            self.worktree_write_enabled,
            self.worktree_strategy.as_deref(),
        )?)
    }

    pub fn brokered_xcode_intents(&self) -> Vec<&BrokeredXcodeMcpIntent> {
        self.mcp_servers
            .iter()
            .filter_map(|server| match &server.transport {
                ResolvedMcpServerTransport::XcodeBrokerIntent { intent }
                    if intent.provider_http_required =>
                {
                    Some(intent)
                }
                _ => None,
            })
            .collect()
    }
}

#[async_trait::async_trait]
pub trait XcodeRuntimeObservationSink: Send + Sync {
    async fn append_xcode_runtime_observation(
        &self,
        agent_execution_id: AgentExecutionId,
        update: XcodeRuntimeObservationUpdate,
    ) -> Result<()>;
}

pub struct NoopXcodeRuntimeObservationSink;

#[async_trait::async_trait]
impl XcodeRuntimeObservationSink for NoopXcodeRuntimeObservationSink {
    async fn append_xcode_runtime_observation(
        &self,
        _agent_execution_id: AgentExecutionId,
        _update: XcodeRuntimeObservationUpdate,
    ) -> Result<()> {
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum AcpPromptProgressKind {
    PromptSent,
    MessageReceived,
    MeaningfulProgress,
    ProviderLocalActivity,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AcpPromptProgressUpdate {
    pub run_id: RunId,
    /// Durable execution that owns this prompt. Retained on the early prompt
    /// progress event so the engine can persist the provider session before a
    /// terminal response exists.
    #[serde(default)]
    pub agent_execution_id: Option<AgentExecutionId>,
    pub stage_execution_id: Option<String>,
    pub stage_id: String,
    pub agent_id: String,
    pub provider: String,
    pub session_generation_id: Option<String>,
    pub provider_session_id: String,
    pub kind: AcpPromptProgressKind,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub detail: Option<String>,
    #[serde(default)]
    pub surface_label: Option<String>,
}

#[async_trait::async_trait]
pub trait AcpPromptProgressSink: Send + Sync {
    /// Fail before the final source release if the session cannot be bound
    /// to the agent process that serves it.
    async fn prepare_prompt(
        &self,
        _request: &ExecutionRequest,
        _session_id: &str,
        _process_id: Option<u32>,
    ) -> Result<()> {
        Ok(())
    }

    async fn record_acp_prompt_progress(&self, update: AcpPromptProgressUpdate) -> Result<()>;

    /// Called once for every agent process that was sent a prompt, however its
    /// session ended. Repeated after an error.
    async fn record_provider_exit(&self, _exit: AcpProviderExit) -> Result<()> {
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AcpProviderEnd {
    /// The process exited on its own.
    SelfExit,
    /// The process exited after its session was closed.
    Closed,
    /// The process was terminated by signals.
    Killed,
}

/// Nothing is left of an agent process or of its process group.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AcpProviderExit {
    pub run_id: RunId,
    pub provider_session_id: String,
    pub process_id: u32,
    pub end: AcpProviderEnd,
}

pub struct NoopAcpPromptProgressSink;

#[async_trait::async_trait]
impl AcpPromptProgressSink for NoopAcpPromptProgressSink {
    async fn record_acp_prompt_progress(&self, _update: AcpPromptProgressUpdate) -> Result<()> {
        Ok(())
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ExecutionResult {
    pub agent_execution_id: AgentExecutionId,
    pub status: AgentStatus,
    pub artifact_paths: Vec<String>,
    #[serde(default)]
    pub discovered_artifacts: Vec<DiscoveredArtifact>,
    /// P053 pre-prompt expected-output baseline metadata.
    #[serde(default)]
    pub pre_prompt_expected_outputs: Vec<PrePromptExpectedOutputMetadata>,
    #[serde(default)]
    pub transcript_text: Option<String>,
    #[serde(default)]
    pub completion_text_capture: AcpCompletionTextCaptureMetadata,
    pub cost_cents: Option<i64>,
    #[serde(default)]
    pub usage: Option<UsageSnapshot>,
    #[serde(default)]
    pub provider_session_id: Option<String>,
    #[serde(default)]
    pub reused_existing_session: bool,
    #[serde(default)]
    pub session_generation_id: Option<String>,
    #[serde(default)]
    pub mcp_observation: Option<McpActualObservation>,
    #[serde(default)]
    pub actual_mcp_extensions: Vec<String>,
    #[serde(default)]
    pub actual_mcp_runtime_ids: Vec<String>,
    #[serde(default)]
    pub mcp_session_startup_latency_ms: Option<i64>,
    /// P051 residual Xcode path warnings observed during this prompt turn.
    #[serde(default)]
    pub xcode_shim_warning_events: Vec<XcodeShimWarningEvent>,
    #[serde(default)]
    pub close_diagnostic: Option<AcpCloseDiagnostic>,
    #[serde(default)]
    pub provider_session_store_capture: Option<ProviderSessionStoreCapture>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_session_store_recovery: Option<ProviderSessionStoreRecoveryMetadata>,
    #[serde(default)]
    pub acp_pre_initialize_local_latency_ms: Option<u64>,
    #[serde(default)]
    pub acp_initialize_latency_ms: Option<u64>,
    #[serde(default)]
    pub acp_session_new_latency_ms: Option<u64>,
    #[serde(default)]
    pub acp_prompt_duration_ms: Option<u64>,
    #[serde(default)]
    pub acp_pre_prompt_metadata_latency_ms: Option<u64>,
    #[serde(default)]
    pub acp_pre_prompt_metadata_timeout: bool,
    #[serde(default)]
    pub acp_pre_prompt_metadata_digest_bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub legacy_broad_discovery_snapshot: Option<LegacyBroadDiscoverySnapshot>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime_receipt: Option<AcpRuntimeReceipt>,
    /// P090 launch preflight diagnostics for tool-path remediation readback.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime_tool_path_preflight_json: Option<String>,
}

impl ExecutionResult {
    /// Recover a validated durable submission without claiming another provider call.
    pub fn from_durable_submission(agent_execution_id: AgentExecutionId) -> Self {
        Self::completed_without_provider_session(agent_execution_id)
    }

    pub(crate) fn completed_without_provider_session(agent_execution_id: AgentExecutionId) -> Self {
        Self::new(agent_execution_id, AgentStatus::Completed)
    }

    /// Starts a result with an explicit execution identity and status, before attaching evidence.
    pub fn new(agent_execution_id: AgentExecutionId, status: AgentStatus) -> Self {
        Self {
            agent_execution_id,
            status,
            artifact_paths: Vec::new(),
            discovered_artifacts: Vec::new(),
            pre_prompt_expected_outputs: Vec::new(),
            transcript_text: None,
            completion_text_capture: Default::default(),
            cost_cents: None,
            usage: None,
            provider_session_id: None,
            reused_existing_session: false,
            session_generation_id: None,
            mcp_observation: None,
            actual_mcp_extensions: Vec::new(),
            actual_mcp_runtime_ids: Vec::new(),
            mcp_session_startup_latency_ms: None,
            xcode_shim_warning_events: Vec::new(),
            close_diagnostic: None,
            provider_session_store_capture: None,
            provider_session_store_recovery: None,
            acp_pre_initialize_local_latency_ms: None,
            acp_initialize_latency_ms: None,
            acp_session_new_latency_ms: None,
            acp_prompt_duration_ms: None,
            acp_pre_prompt_metadata_latency_ms: None,
            acp_pre_prompt_metadata_timeout: false,
            acp_pre_prompt_metadata_digest_bytes: 0,
            legacy_broad_discovery_snapshot: None,
            runtime_receipt: None,
            runtime_tool_path_preflight_json: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderSessionStoreCapture {
    pub provider: String,
    pub staging_root: String,
    #[serde(default)]
    pub captured_subdirs: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderSessionStoreRecoveryMetadata {
    pub result: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transcript_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transcript_digest: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ownership_source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_turn_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_tool_activity_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read_at: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AcpCompletionCaptureStatus {
    Captured,
    Absent,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AcpCompletionCaptureSource {
    TerminalFinalResponse,
    StreamedUpdateTail,
    CappedStream,
    ProviderSessionStoreTaskComplete,
    ProviderSessionStoreFinalResponse,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AcpCompletionAbsenceReason {
    NoTerminalOrStreamText,
    TerminalResponseWithoutText,
    TerminalResponseCaptureTruncatedBeforeOutput,
    ExtractionInputTruncated,
    EmptyAfterSanitization,
    RawCaptureDisabled,
    RedactionFailed,
    StorageWriteFailed,
    RedactedStorageWriteFailed,
    CaptureDisabled,
    CaptureFailed,
    SessionReuseWithoutTerminalCapture,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcpCompletionTextCaptureMetadata {
    pub capture_status: AcpCompletionCaptureStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capture_source: Option<AcpCompletionCaptureSource>,
    #[serde(default, skip)]
    pub captured_text: Option<String>,
    pub raw_byte_limit: u64,
    pub captured_byte_count: u64,
    pub completion_text_truncated: bool,
    pub extraction_input_truncated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extraction_input_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub absence_reason: Option<AcpCompletionAbsenceReason>,
}

impl Default for AcpCompletionTextCaptureMetadata {
    fn default() -> Self {
        Self {
            capture_status: AcpCompletionCaptureStatus::Absent,
            capture_source: None,
            captured_text: None,
            raw_byte_limit: 0,
            captured_byte_count: 0,
            completion_text_truncated: false,
            extraction_input_truncated: false,
            extraction_input_sha256: None,
            absence_reason: Some(AcpCompletionAbsenceReason::NoTerminalOrStreamText),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcpCloseDiagnostic {
    #[serde(default)]
    pub transport_error_code: Option<String>,
    #[serde(default)]
    pub provider_exit_status: Option<i64>,
    pub message: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcpRuntimeReceipt {
    pub schema_version: i64,
    pub transport_family: String,
    pub provider: String,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub provider_session_id: Option<String>,
    #[serde(default)]
    pub session_generation_id: Option<String>,
    pub status: String,
    #[serde(default)]
    pub failure_phase: Option<String>,
    #[serde(default)]
    pub jsonrpc_error_code: Option<i64>,
    #[serde(default)]
    pub provider_error_message_redacted: Option<String>,
    pub started_at: String,
    #[serde(default)]
    pub completed_at: Option<String>,
    pub xcode_shim_injected: bool,
    pub requires_xcode_host_execution: bool,
    pub handshake: AcpRuntimeReceiptHandshake,
    pub counters: AcpRuntimeReceiptCounters,
    #[serde(default)]
    pub permission_roundtrips: Vec<AcpRuntimeReceiptPermissionRoundtrip>,
    #[serde(default)]
    pub first_events: Vec<AcpRuntimeReceiptEvent>,
    #[serde(default)]
    pub last_events: Vec<AcpRuntimeReceiptEvent>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claude_diagnostics: Option<AcpClaudeRuntimeDiagnostics>,
    /// P079-SEC-HIGH-001: set when the repair turn was terminated because
    /// the transport denied a non-canonical permission request. Any outputs
    /// from this turn must be discarded and the repair settled as
    /// `rejected_invalid` with `initial_failure_subtype = unsafe_continuation`.
    #[serde(default)]
    pub p079_unsafe_continuation: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct AcpClaudeRuntimeDiagnostics {
    #[serde(default)]
    pub raw_sdk_message_count: i64,
    #[serde(default)]
    pub stream_event_count: i64,
    #[serde(default)]
    pub assistant_count: i64,
    #[serde(default)]
    pub result_count: i64,
    #[serde(default)]
    pub session_state_changed_count: i64,
    #[serde(default)]
    pub result_seen: bool,
    #[serde(default)]
    pub idle_seen: bool,
    #[serde(default)]
    pub result_seen_before_cancel: bool,
    #[serde(default)]
    pub idle_seen_before_cancel: bool,
    #[serde(default)]
    pub last_sdk_message_type: Option<String>,
    #[serde(default)]
    pub last_sdk_message_subtype: Option<String>,
    #[serde(default)]
    pub last_stream_event_type: Option<String>,
    #[serde(default)]
    pub cancel_sent_on_watchdog: bool,
    #[serde(default)]
    pub cancel_send_succeeded: bool,
    #[serde(default)]
    pub cancel_flush_observed: bool,
    #[serde(default)]
    pub cancel_drain_message_count: i64,
    #[serde(default)]
    pub cancel_terminal_status: Option<String>,
    #[serde(default)]
    pub debug_file_path: Option<String>,
    #[serde(default)]
    pub sanitized_events: Vec<AcpRuntimeReceiptEvent>,
    #[serde(default)]
    pub sanitized_events_truncated: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct AcpRuntimeReceiptHandshake {
    #[serde(default)]
    pub initialize_sent_at_ms: Option<u64>,
    #[serde(default)]
    pub initialize_received_at_ms: Option<u64>,
    #[serde(default)]
    pub session_new_sent_at_ms: Option<u64>,
    #[serde(default)]
    pub session_new_received_at_ms: Option<u64>,
    #[serde(default)]
    pub prompt_sent_at_ms: Option<u64>,
    #[serde(default)]
    pub terminal_response_at_ms: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct AcpRuntimeReceiptCounters {
    pub total_messages: i64,
    pub session_update_count: i64,
    pub permission_request_count: i64,
    pub permission_grant_sent_count: i64,
    pub permission_grant_failed_count: i64,
    pub agent_message_chunk_count: i64,
    pub agent_thought_chunk_count: i64,
    pub tool_call_count: i64,
    pub tool_call_update_count: i64,
    pub plan_update_count: i64,
    pub meaningful_progress_count: i64,
    pub unknown_notification_count: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcpRuntimeReceiptEvent {
    pub at_ms: u64,
    pub kind: String,
    #[serde(default)]
    pub detail: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcpRuntimeReceiptPermissionRoundtrip {
    pub request_id: String,
    pub requested_at_ms: u64,
    #[serde(default)]
    pub request_summary: Option<String>,
    #[serde(default)]
    pub request_payload: Option<String>,
    #[serde(default)]
    pub grant_sent_at_ms: Option<u64>,
    #[serde(default)]
    pub grant_summary: Option<String>,
    #[serde(default)]
    pub grant_payload: Option<String>,
    #[serde(default)]
    pub first_post_grant_event_at_ms: Option<u64>,
    #[serde(default)]
    pub first_post_grant_event_kind: Option<String>,
    #[serde(default)]
    pub first_post_grant_event_detail: Option<String>,
    #[serde(default)]
    pub outcome: Option<String>,
    /// P079-SEC-MED-001: structured decision fields captured at evaluation time.
    /// Only populated when P079 repair posture is active for this session.
    #[serde(default)]
    pub p079_tool_name: Option<String>,
    #[serde(default)]
    pub p079_normalized_path: Option<String>,
    #[serde(default)]
    pub p079_matched_canonical_path: Option<String>,
    #[serde(default)]
    pub p079_decision_reason: Option<String>,
    #[serde(default)]
    pub p079_resource_kind: Option<String>,
}

#[derive(Debug)]
pub struct AcpExecutionError {
    message: String,
    runtime_receipt: Option<AcpRuntimeReceipt>,
}

impl AcpExecutionError {
    pub fn new(message: impl Into<String>, runtime_receipt: Option<AcpRuntimeReceipt>) -> Self {
        Self {
            message: message.into(),
            runtime_receipt,
        }
    }

    pub fn runtime_receipt(&self) -> Option<&AcpRuntimeReceipt> {
        self.runtime_receipt.as_ref()
    }
}

impl std::fmt::Display for AcpExecutionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for AcpExecutionError {}

pub fn runtime_receipt_from_error(error: &anyhow::Error) -> Option<&AcpRuntimeReceipt> {
    for cause in error.chain() {
        if let Some(error) = cause.downcast_ref::<AcpExecutionError>() {
            return error.runtime_receipt();
        }
    }
    None
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AcpMcpServerPayload {
    pub id: String,
    #[serde(rename = "extensionId")]
    pub extension_id: String,
    pub transport: ResolvedMcpServerTransport,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ResolvedMcpServerTransport {
    Stdio {
        command: String,
        #[serde(default)]
        args: Vec<String>,
        #[serde(default)]
        env: BTreeMap<String, String>,
    },
    Platform {
        provider: String,
    },
    Http {
        url: String,
        #[serde(default)]
        headers: BTreeMap<String, String>,
    },
    XcodeBrokerIntent {
        intent: BrokeredXcodeMcpIntent,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BrokeredXcodeMcpIntent {
    pub extension_id: String,
    pub runtime_id: String,
    pub server_id: String,
    #[serde(default)]
    pub workspace_root: Option<String>,
    #[serde(default)]
    pub xcode_pid_selector: Option<String>,
    #[serde(default)]
    pub runtime_profile_id: Option<String>,
    #[serde(default)]
    pub permission_profile_id: Option<String>,
    #[serde(default)]
    pub resolved_tool_allowlist_hash: Option<String>,
    pub provider_http_required: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct McpActualObservation {
    pub source: String,
    pub trust_level: String,
    pub actual_equals_predicted: bool,
    #[serde(default)]
    pub provider_session_id: Option<String>,
    #[serde(default)]
    pub actual_extensions: Vec<String>,
    #[serde(default)]
    pub actual_runtime_ids: Vec<String>,
    #[serde(default)]
    pub notes: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct UsageSnapshot {
    pub cost_cents: Option<i64>,
    pub input_tokens: Option<i64>,
    pub cached_input_tokens: Option<i64>,
    pub output_tokens: Option<i64>,
    pub model_context_window: Option<i64>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DiscoveredArtifact {
    pub name: String,
    pub content: Vec<u8>,
    #[serde(default)]
    pub source_path: Option<String>,
    #[serde(default)]
    pub source_kind: DiscoveredArtifactSourceKind,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiscoveredArtifactSourceKind {
    #[default]
    ProviderEnvelope,
    ChainworksOutput,
    ExactPath,
}

#[cfg(test)]
#[path = "../test-support/request.rs"]
mod test_requests;

#[cfg(test)]
#[path = "../../domain/test-support/records.rs"]
mod test_records;
