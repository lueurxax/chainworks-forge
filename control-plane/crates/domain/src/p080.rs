/// P080 Continuous Stale Execution Reconciliation — canonical domain types & wire vocabularies.
///
/// All enums are closed vocabularies matching the SQL CHECK constraints in
/// migration 086_p080_stale_execution_reconciliation.sql and the MCP/GraphQL
/// wire schemas defined in the P080 proposal.
use serde::{Deserialize, Serialize};

macro_rules! p080_text_enum {
    (
        $(#[$enum_attr:meta])*
        pub enum $name:ident {
            $($variant:ident => $wire:literal,)+
        }
    ) => {
        $crate::enum_text::impl_text_codec! {
            $(#[$enum_attr])*
            #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
            #[serde(rename_all = "snake_case")]
            pub enum $name {
                $($variant => $wire,)+
            }
            as_str(&self);
            parse_error("unknown P080 enum value: ");
        }

        impl $name {
            pub const WIRE: &'static [&'static str] = &[$($wire,)+];
        }
    };
}

// ── Closed-vocabulary enums ───────────────────────────────────────────────────

p080_text_enum! {
    pub enum P080StaleClass {
        WarmupPending => "warmup_pending",
        AcpStartupStale => "acp_startup_stale",
        SchedulerOwnershipDrift => "scheduler_ownership_drift",
        AcpPromptStale => "acp_prompt_stale",
        HelperOrphanDrift => "helper_orphan_drift",
        ReleaseSideEffectDrift => "release_side_effect_drift",
        AmbiguousOwner => "ambiguous_owner",
        Useful => "useful",
        Unknown => "unknown",
    }
}

p080_text_enum! {
    pub enum P080RunningTruth {
        Useful => "useful",
        WarmupPending => "warmup_pending",
        StaleSuspected => "stale_suspected",
        NeedsOperator => "needs_operator",
        NeedsEffectReconciliation => "needs_effect_reconciliation",
        StaleRepaired => "stale_repaired",
        Unknown => "unknown",
    }
}

p080_text_enum! {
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
}

p080_text_enum! {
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
}

p080_text_enum! {
    pub enum P080SideEffectStatus {
        NotApplicable => "not_applicable",
        RetrySafe => "retry_safe",
        Unsafe => "unsafe",
        Unknown => "unknown",
    }
}

p080_text_enum! {
    pub enum P080RolloutDisablement {
        None => "none",
        PhaseNotReached => "phase_not_reached",
        ClassDisabled => "class_disabled",
        LiveDisabled => "live_disabled",
    }
}

p080_text_enum! {
    pub enum P080ProjectionIntegrity {
        Valid => "valid",
        Stale => "stale",
        TamperDetected => "tamper_detected",
    }
}

p080_text_enum! {
    pub enum P080ExecutorReregistrationState {
        Expected => "expected",
        Seen => "seen",
        Missing => "missing",
        Stale => "stale",
        Recovered => "recovered",
    }
}

p080_text_enum! {
    pub enum P080RequestedAction {
        DiagnoseOnly => "diagnose_only",
        RepairIfSafe => "repair_if_safe",
        Hold => "hold",
    }
}

p080_text_enum! {
    pub enum P080EventSource {
        LiveLoop => "live_loop",
        StartupRepair => "startup_repair",
        OperatorRequest => "operator_request",
    }
}

p080_text_enum! {
    pub enum P080CursorInvalidReason {
        Expired => "expired",
        VersionMismatch => "version_mismatch",
        Malformed => "malformed",
        FilterChanged => "filter_changed",
        ProjectionGenerationMismatch => "projection_generation_mismatch",
    }
}

p080_text_enum! {
    pub enum P080ErrorCode {
        ActionDisabledInPhase => "action_disabled_in_phase",
        ArrayLengthExceeded => "array_length_exceeded",
        CanonicalizationBudgetExceeded => "canonicalization_budget_exceeded",
        ClassDisabled => "class_disabled",
        DuplicateKey => "duplicate_key",
        EnumerationBudgetExceeded => "enumeration_budget_exceeded",
        IdempotencyConflict => "idempotency_conflict",
        InternalError => "internal_error",
        InvalidCursor => "invalid_cursor",
        InvalidDedupKey => "invalid_dedup_key",
        InvalidField => "invalid_field",
        JsonDepthExceeded => "json_depth_exceeded",
        LiveDisabled => "live_disabled",
        OperatorMessageTooLarge => "operator_message_too_large",
        PermanentHoldActive => "permanent_hold_active",
        PredicateRevalidationFailed => "predicate_revalidation_failed",
        RequestTooLarge => "request_too_large",
        RolloutDisabled => "rollout_disabled",
        SideEffectUnsafe => "side_effect_unsafe",
        StringTooLarge => "string_too_large",
        Unauthenticated => "unauthenticated",
        UnauthorizedMissingCapability => "unauthorized_missing_capability",
        UnsupportedVersion => "unsupported_version",
        VersionMismatch => "version_mismatch",
    }
}

p080_text_enum! {
    pub enum P080RepairOutcomeStatus {
        Success => "success",
        Failed => "failed",
        Skipped => "skipped",
        NotAttempted => "not_attempted",
        CooldownActive => "cooldown_active",
        HoldActive => "hold_active",
        ClassDisabled => "class_disabled",
        RolloutDisabled => "rollout_disabled",
    }
}

/// Closed allow-list for durable and public `p080_readback_v1` fields.
pub const P080_READBACK_ALLOWED_KEYS: &[&str] = &[
    "schema_version",
    "run_id",
    "stage_id",
    "work_item_id",
    "stale_class",
    "running_truth",
    "repair_action",
    "hold_reason",
    "hold_age_seconds",
    "next_retry_or_backoff_time",
    "projection_updated_at",
    "projection_integrity",
    "executor_reregistration_state",
    "rollout_disablement",
    "side_effect_status",
    "operator_message",
    "evidence_marker_hash",
    "repair_idempotency_key",
];

/// Closed vocabulary for persisted `stale_class` column values (excludes `unknown`).
pub const P080_KNOWN_STALE_CLASSES: &[&str] = &[
    "useful",
    "warmup_pending",
    "acp_startup_stale",
    "scheduler_ownership_drift",
    "helper_orphan_drift",
    "release_side_effect_drift",
    "acp_prompt_stale",
    "ambiguous_owner",
];

/// Validate a readback field against its closed domain vocabulary (if enum-typed).
pub fn is_valid_readback_enum_field(field: &str, value: &str) -> bool {
    match field {
        "stale_class" => value.parse::<P080StaleClass>().is_ok(),
        "running_truth" => value.parse::<P080RunningTruth>().is_ok(),
        "hold_reason" => value.parse::<P080HoldReason>().is_ok(),
        "side_effect_status" => value.parse::<P080SideEffectStatus>().is_ok(),
        "repair_outcome" => value.parse::<P080RepairOutcomeStatus>().is_ok(),
        _ => true,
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

/// Build a canonical `p080_readback_v1` JSON object without duplicating field literals.
#[allow(clippy::too_many_arguments)]
pub fn readback_v1_json(
    run_id: &str,
    stage_id: &str,
    work_item_id: &str,
    stale_class: &str,
    running_truth: &str,
    repair_action: &str,
    hold_reason: &str,
    projection_updated_at: &str,
    projection_integrity: &str,
    rollout_disablement: &str,
    side_effect_status: &str,
    operator_message: &str,
    evidence_marker_hash: Option<&str>,
    repair_idempotency_key: Option<&str>,
) -> serde_json::Value {
    serde_json::json!({
        "schema_version": "p080_readback_v1",
        "run_id": run_id,
        "stage_id": stage_id,
        "work_item_id": work_item_id,
        "stale_class": stale_class,
        "running_truth": running_truth,
        "repair_action": repair_action,
        "hold_reason": hold_reason,
        "hold_age_seconds": null,
        "next_retry_or_backoff_time": null,
        "projection_updated_at": projection_updated_at,
        "projection_integrity": projection_integrity,
        "executor_reregistration_state": "expected",
        "rollout_disablement": rollout_disablement,
        "side_effect_status": side_effect_status,
        "operator_message": operator_message,
        "evidence_marker_hash": evidence_marker_hash,
        "repair_idempotency_key": repair_idempotency_key
    })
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
