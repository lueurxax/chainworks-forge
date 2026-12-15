use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::ids::{AgentExecutionId, StageExecutionId};

crate::enum_text::impl_text_codec! {
    #[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum AgentStatus {
        #[default]
        Running => "running",
        Completed => "completed",
        Failed => "failed",
        Cancelled => "cancelled",
    }
    parse_error("Unknown AgentStatus: ");
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct AgentExecution {
    pub id: AgentExecutionId,
    pub stage_execution_id: Option<StageExecutionId>,
    pub agent_id: String,
    pub provider: String,
    pub model: Option<String>,
    pub started_at: DateTime<Utc>,
    pub completed_at: Option<DateTime<Utc>>,
    pub status: AgentStatus,
    pub owner_execution_lineage_id: Option<String>,
    pub session_lineage_id: Option<String>,
    pub session_generation_id: Option<String>,
    pub rehydrated_from_checkpoint_artifact_id: Option<String>,
    pub invocation_owner_key: Option<String>,
    pub session_reuse_scope: Option<String>,
    pub session_family_id: Option<String>,
    pub session_reuse_disposition: Option<String>,
    pub session_reset_reason: Option<String>,
    pub backend_profile_id: Option<String>,
    pub requested_mcp_extensions_json: Option<String>,
    pub predicted_mcp_extensions_json: Option<String>,
    pub predicted_mcp_runtime_ids_json: Option<String>,
    pub actual_mcp_extensions_json: Option<String>,
    pub actual_mcp_runtime_ids_json: Option<String>,
    pub denied_mcp_extensions_json: Option<String>,
    pub mcp_blocking_issues_json: Option<String>,
    pub actual_mcp_observation_json: Option<String>,
    pub actual_xcode_runtime_observation_json: Option<String>,
    pub mcp_session_startup_latency_ms: Option<i64>,
    pub owner_kind: Option<String>,
    pub owner_id: Option<String>,
    pub lead_mediation_record_id: Option<String>,
    pub origin_stage_execution_id: Option<String>,
    #[serde(default)]
    pub total_cost_cents: Option<i64>,
    #[serde(default)]
    pub input_tokens: Option<i64>,
    #[serde(default)]
    pub output_tokens: Option<i64>,
    #[serde(default)]
    pub cached_input_tokens: Option<i64>,
    #[serde(default)]
    pub transcript_artifact_id: Option<String>,
    #[serde(default)]
    pub actual_toolchain_mapping_diagnostics_json: Option<String>,
    #[serde(default)]
    pub escalation_policy_id: Option<String>,
    #[serde(default)]
    pub escalation_policy_hash: Option<String>,
    #[serde(default)]
    pub escalation_tier_id: Option<String>,
    #[serde(default)]
    pub escalation_tier_kind_raw: Option<String>,
    #[serde(default)]
    pub escalation_trigger_raw: Option<String>,
    #[serde(default)]
    pub escalation_digest_version: Option<String>,
    #[serde(default)]
    pub escalation_ledger_id: Option<String>,
}

crate::enum_text::impl_text_codec! {
    #[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum AgentFailureKind {
        ProviderQuota => "provider_quota",
        ProviderPermissionRequired => "provider_permission_required",
        ProviderPermissionRejected => "provider_permission_rejected",
        ProviderTimeout => "provider_timeout",
        ProviderInternalError => "provider_internal_error",
        ToolOutputBudgetPreflightDenied => "tool_output_budget_preflight_denied",
        ToolOutputBudgetExceeded => "tool_output_budget_exceeded",
        TransportEpipe => "transport_epipe",
        TransportProtocolError => "transport_protocol_error",
        TransportClosed => "transport_closed",
        McpStartupTimeout => "mcp_startup_timeout",
        McpPermissionModalStall => "mcp_permission_modal_stall",
        XcodeHostEnvironmentError => "xcode_host_environment_error",
        HostInterruption => "host_interruption",
        MissingRequiredOutputs => "missing_required_outputs",
        InvalidOutputContract => "invalid_output_contract",
        CancelledByOperator => "cancelled_by_operator",
        SupersededByRetry => "superseded_by_retry",
        Unknown => "unknown",
    }
    parse_error("Unknown AgentFailureKind: ");
}

crate::enum_text::impl_text_codec! {
    #[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum AgentOutputSettlement {
        #[default]
        None => "none",
        MissingRequiredOutputs => "missing_required_outputs",
        InvalidRequiredOutputs => "invalid_required_outputs",
        ValidOutputsFromCompletedExecution => "valid_outputs_from_completed_execution",
        ValidOutputsFromFailedExecution => "valid_outputs_from_failed_execution",
        IgnoredLateOutputs => "ignored_late_outputs",
        ValidOutputsFromRepair => "valid_outputs_from_repair",
    }
    parse_error("Unknown AgentOutputSettlement: ");
}

crate::enum_text::impl_text_codec! {
    #[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum OperatorActionHint {
        Retry => "retry",
        WaitUntilRetryAfter => "wait_until_retry_after",
        SwitchProvider => "switch_provider",
        AuthorizeXcode => "authorize_xcode",
        RecoveringFromSystemSleep => "recovering_from_system_sleep",
        ResumingAfterNetworkChange => "resuming_after_network_change",
        IgnoreStaleOutput => "ignore_stale_output",
        InspectLogs => "inspect_logs",
    }
    parse_error("Unknown OperatorActionHint: ");
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentExecutionRuntimeFacts {
    pub agent_execution_id: AgentExecutionId,
    pub failure_kind: Option<AgentFailureKind>,
    pub failure_kind_raw_debug: Option<String>,
    pub failure_kind_version: i64,
    pub failure_message_redacted: Option<String>,
    pub failure_message_redaction_version: i64,
    pub retry_after: Option<DateTime<Utc>>,
    pub operator_action_hint: Option<OperatorActionHint>,
    pub provider_exit_status: Option<i64>,
    pub transport_error_code: Option<String>,
    pub supervision_classification: Option<String>,
    pub output_settlement: AgentOutputSettlement,
    pub valid_required_outputs: bool,
    pub late_output_count: i64,
    pub ignored_late_output_count: i64,
    pub session_reuse_reason: Option<String>,
    pub quota_ledger_id: Option<String>,
    pub runtime_preflight_phase: Option<String>,
    pub runtime_preflight_attempt_count: Option<i64>,
    pub runtime_preflight_remediation: Option<String>,
    pub runtime_preflight_provider_launched: Option<bool>,
    pub runtime_preflight_json: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl AgentExecutionRuntimeFacts {
    pub fn defaults_for(agent_execution_id: AgentExecutionId, now: DateTime<Utc>) -> Self {
        Self {
            agent_execution_id,
            failure_kind_version: 1,
            failure_message_redaction_version: 1,
            created_at: now,
            updated_at: now,
            ..Self::default()
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentExecutionRuntimeReceiptRecord {
    pub agent_execution_id: AgentExecutionId,
    pub provider: String,
    pub transport_family: String,
    pub status: String,
    pub failure_phase: Option<String>,
    pub event_count: i64,
    pub last_event_kind: Option<String>,
    pub last_event_at_ms: Option<i64>,
    pub receipt_json: String,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentExecutionRuntimePromptReceiptRecord {
    pub runtime_receipt_id: String,
    pub agent_execution_id: AgentExecutionId,
    pub prompt_kind: String,
    pub turn_index: i64,
    pub prompt_template_id: Option<String>,
    pub prompt_template_version: Option<i64>,
    pub prompt_sha256: Option<String>,
    pub redacted_prompt_artifact_path: Option<String>,
    pub expected_output_contract_snapshot_sha256: Option<String>,
    pub expected_output_contract_snapshot_path: Option<String>,
    pub repair_or_settlement_reason: Option<String>,
    pub runtime_receipt: AgentExecutionRuntimeReceiptRecord,
}

crate::enum_text::impl_text_codec! {
    #[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum ArtifactSourceClaimState {
        Active => "active",
        SupersededPendingRetry => "superseded_pending_retry",
        Superseded => "superseded",
        Closed => "closed",
        LegacyUnowned => "legacy_unowned",
    }
    parse_error("Unknown ArtifactSourceClaimState: ");
}
