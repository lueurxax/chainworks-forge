/// P080 Continuous Stale Execution Reconciliation — domain types.
///
/// All enums are closed vocabularies matching the SQL CHECK constraints in
/// migration 086_p080_stale_execution_reconciliation.sql and the MCP/GraphQL
/// wire schemas defined in the P080 proposal.
use serde::{Deserialize, Serialize};

// ── Closed-vocabulary enums ───────────────────────────────────────────────────

crate::enum_text::impl_text_codec! {
    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum P080StaleClass {
        Useful => "useful",
        WarmupPending => "warmup_pending",
        AcpStartupStale => "acp_startup_stale",
        AcpPromptStale => "acp_prompt_stale",
        SchedulerOwnershipDrift => "scheduler_ownership_drift",
        HelperOrphanDrift => "helper_orphan_drift",
        ReleaseSideEffectDrift => "release_side_effect_drift",
        AmbiguousOwner => "ambiguous_owner",
        Unknown => "unknown",
    }
    as_str(&self);
    parse_error("unknown P080StaleClass: ");
}

crate::enum_text::impl_text_codec! {
    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum P080RunningTruth {
        Useful => "useful",
        WarmupPending => "warmup_pending",
        StaleSuspected => "stale_suspected",
        NeedsOperator => "needs_operator",
        NeedsEffectReconciliation => "needs_effect_reconciliation",
        StaleRepaired => "stale_repaired",
        Unknown => "unknown",
    }
    as_str(&self);
}

crate::enum_text::impl_text_codec! {
    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum P080RepairAction {
        None => "none",
        DiagnoseOnly => "diagnose_only",
        AcpSessionReset => "acp_session_reset",
        SchedulerLeaseReclaim => "scheduler_lease_reclaim",
        HelperReap => "helper_reap",
        DelegatedToP037 => "delegated_to_p037",
        DelegatedToP076 => "delegated_to_p076",
        Hold => "hold",
        ClearPermanentHold => "clear_permanent_hold",
    }
    as_str(&self);
}

crate::enum_text::impl_text_codec! {
    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum P080HoldReason {
        None => "none",
        CooldownActive => "cooldown_active",
        PermanentHoldActive => "permanent_hold_active",
        AmbiguousOwner => "ambiguous_owner",
        SideEffectDriftUnsafe => "side_effect_drift_unsafe",
        DependencyReadFailure => "dependency_read_failure",
        GatewaySaturated => "gateway_saturated",
        LiveDisable => "live_disable",
        WarmupPending => "warmup_pending",
        RolloutDisabled => "rollout_disabled",
        Unknown => "unknown",
    }
    as_str(&self);
}

crate::enum_text::impl_text_codec! {
    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum P080Decision {
        Diagnosed => "diagnosed",
        Repaired => "repaired",
        Held => "held",
        RaceAborted => "race_aborted",
        Delegated => "delegated",
        Cleared => "cleared",
        AlreadyCleared => "already_cleared",
        Rejected => "rejected",
    }
    as_str(&self);
}

crate::enum_text::impl_text_codec! {
    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum P080SideEffectStatus {
        NotApplicable => "not_applicable",
        RetrySafe => "retry_safe",
        Unsafe => "unsafe",
        Unknown => "unknown",
    }
    as_str(&self);
}

crate::enum_text::impl_text_codec! {
    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum P080RolloutDisablement {
        None => "none",
        PhaseNotReached => "phase_not_reached",
        ClassDisabled => "class_disabled",
        LiveDisabled => "live_disabled",
    }
    as_str(&self);
}

crate::enum_text::impl_text_codec! {
    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum P080ProjectionIntegrity {
        Valid => "valid",
        Stale => "stale",
        TamperDetected => "tamper_detected",
    }
    as_str(&self);
}

crate::enum_text::impl_text_codec! {
    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum P080ExecutorReregistrationState {
        Expected => "expected",
        Seen => "seen",
        Missing => "missing",
        Stale => "stale",
        Recovered => "recovered",
    }
    as_str(&self);
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum P080RequestedAction {
    DiagnoseOnly,
    RepairIfSafe,
    Hold,
}

impl P080RequestedAction {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::DiagnoseOnly => "diagnose_only",
            Self::RepairIfSafe => "repair_if_safe",
            Self::Hold => "hold",
        }
    }
}

impl std::str::FromStr for P080RequestedAction {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "diagnose_only" => Ok(Self::DiagnoseOnly),
            "repair_if_safe" => Ok(Self::RepairIfSafe),
            "hold" => Ok(Self::Hold),
            other => Err(format!("unknown P080RequestedAction: {other}")),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum P080EventSource {
    LiveLoop,
    StartupRepair,
    OperatorRequest,
}

impl P080EventSource {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::LiveLoop => "live_loop",
            Self::StartupRepair => "startup_repair",
            Self::OperatorRequest => "operator_request",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum P080CursorInvalidReason {
    Expired,
    VersionMismatch,
    Malformed,
    FilterChanged,
    ProjectionGenerationMismatch,
}

impl P080CursorInvalidReason {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Expired => "expired",
            Self::VersionMismatch => "version_mismatch",
            Self::Malformed => "malformed",
            Self::FilterChanged => "filter_changed",
            Self::ProjectionGenerationMismatch => "projection_generation_mismatch",
        }
    }
}

// ── DTOs ─────────────────────────────────────────────────────────────────────

/// Canonical readback payload (p080_readback_v1).
/// Appears on all output lanes: MCP, GraphQL, run-report, release-receipt.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct P080Readback {
    pub schema_version: String,
    pub run_id: String,
    pub stage_id: String,
    pub work_item_id: String,
    pub stale_class: P080StaleClass,
    pub running_truth: P080RunningTruth,
    pub repair_action: P080RepairAction,
    pub hold_reason: P080HoldReason,
    pub hold_age_seconds: Option<i64>,
    pub next_retry_or_backoff_time: Option<String>,
    pub projection_updated_at: String,
    pub projection_integrity: P080ProjectionIntegrity,
    pub executor_reregistration_state: P080ExecutorReregistrationState,
    pub rollout_disablement: P080RolloutDisablement,
    pub side_effect_status: P080SideEffectStatus,
    pub operator_message: String,
    pub evidence_marker_hash: Option<String>,
    pub repair_idempotency_key: Option<String>,
}

impl P080Readback {
    pub fn rollout_disabled_stub(
        run_id: String,
        stage_id: String,
        work_item_id: String,
        stale_class: P080StaleClass,
        now_rfc3339: String,
    ) -> Self {
        Self {
            schema_version: "p080_readback_v1".to_string(),
            run_id,
            stage_id,
            work_item_id,
            stale_class,
            running_truth: P080RunningTruth::Unknown,
            repair_action: P080RepairAction::None,
            hold_reason: P080HoldReason::RolloutDisabled,
            hold_age_seconds: None,
            next_retry_or_backoff_time: None,
            projection_updated_at: now_rfc3339,
            projection_integrity: P080ProjectionIntegrity::Stale,
            executor_reregistration_state: P080ExecutorReregistrationState::Expected,
            rollout_disablement: P080RolloutDisablement::PhaseNotReached,
            side_effect_status: P080SideEffectStatus::Unknown,
            operator_message: String::new(),
            evidence_marker_hash: None,
            repair_idempotency_key: None,
        }
    }
}

/// Per-item wrapper returned by p080.diagnostics.get.v1 (p080_item_v1).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct P080Item {
    pub readback: P080Readback,
    pub last_repair_event_id: Option<String>,
    pub last_event_at: Option<String>,
    pub recurrence_epoch: i64,
}

/// Pagination info (p080_page_info_v1).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct P080PageInfo {
    pub next_cursor: Option<String>,
    pub cursor_version: i64,
    pub cursor_expires_at: Option<String>,
    pub has_next_page: bool,
    pub total_count_exact: Option<i64>,
}

/// Filter for p080.diagnostics.get.v1 requests.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct P080DiagnosticsFilter {
    pub run_id: Option<String>,
    pub stage_id: Option<String>,
    pub work_item_id: Option<String>,
    pub stale_class: Option<P080StaleClass>,
    pub hold_reason: Option<P080HoldReason>,
    pub include_recent_repaired: bool,
}

/// Rollout control row (one per feature class).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct P080RolloutControl {
    pub class: String,
    pub enabled: bool,
    pub phase: String,
    pub generation: i64,
    pub updated_at: String,
}

/// P080 error code vocabulary (closed set).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum P080ErrorCode {
    RequestTooLarge,
    JsonDepthExceeded,
    DuplicateKey,
    ArrayLengthExceeded,
    StringTooLarge,
    OperatorMessageTooLarge,
    InvalidCursor,
    InvalidDedupKey,
    DetailsJsonTooLarge,
    CanonicalizationBudgetExceeded,
    Unauthenticated,
    UnauthorizedMissingCapability,
    RolloutDisabled,
    ClassDisabled,
    LiveDisabled,
    ActionDisabledInPhase,
    UnknownField,
    InvalidField,
    IdempotencyConflict,
    EnumerationBudgetExceeded,
    PermanentHoldActive,
    PredicateRevalidationFailed,
    SideEffectUnsafe,
    DependencyUnavailable,
    UnsupportedVersion,
    VersionMismatch,
    InternalError,
}
