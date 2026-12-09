/// P080 GraphQL types — read-only diagnostics projection.
///
/// Mirrors the MCP p080_readback_v1 shape on the GraphQL surface, delegating
/// wire-string parsing to `domain::p080`.
use async_graphql::*;
use chrono::{DateTime, Utc};
use tracing::warn;

macro_rules! gql_p080_enum {
    // Forward-compatible enum: unrecognised DB strings warn and decode to `Unknown`.
    (forward_compat $name:ident, graphql = $gql_name:literal, field = $field:literal, domain = $dom:ty {
        $($variant:ident),+ $(,)?
    }) => {
        #[derive(Enum, Copy, Clone, Eq, PartialEq, Debug)]
        #[graphql(name = $gql_name)]
        pub enum $name {
            $($variant,)+
            Unknown,
        }

        impl From<&str> for $name {
            fn from(s: &str) -> Self {
                match s.parse::<$dom>() {
                    $(Ok(<$dom>::$variant) => Self::$variant,)+
                    Ok(<$dom>::Unknown) => Self::Unknown,
                    Err(_) => {
                        warn!(
                            db_value = s,
                            concat!("p080: unrecognised DB ", $field, "; using Unknown forward-compat sentinel")
                        );
                        Self::Unknown
                    }
                }
            }
        }
    };
    // Strict enum: unrecognised DB strings return `Err(())`.
    (strict $name:ident, graphql = $gql_name:literal, domain = $dom:ty {
        $($variant:ident),+ $(,)?
    }) => {
        #[derive(Enum, Copy, Clone, Eq, PartialEq, Debug)]
        #[graphql(name = $gql_name)]
        pub enum $name {
            $($variant,)+
        }

        impl TryFrom<&str> for $name {
            type Error = ();
            fn try_from(s: &str) -> std::result::Result<Self, ()> {
                match s.parse::<$dom>() {
                    $(Ok(<$dom>::$variant) => Ok(Self::$variant),)+
                    Err(_) => Err(()),
                }
            }
        }
    };
}

// ── GraphQL Enums ─────────────────────────────────────────────────────────────

gql_p080_enum!(forward_compat GqlP080StaleClass, graphql = "P080StaleClass", field = "stale_class", domain = domain::p080::P080StaleClass {
    Useful, WarmupPending, AcpStartupStale, AcpPromptStale,
    SchedulerOwnershipDrift, HelperOrphanDrift, ReleaseSideEffectDrift, AmbiguousOwner,
});

gql_p080_enum!(forward_compat GqlP080RunningTruth, graphql = "P080RunningTruth", field = "running_truth", domain = domain::p080::P080RunningTruth {
    Useful, WarmupPending, StaleSuspected, NeedsOperator, NeedsEffectReconciliation, StaleRepaired,
});

gql_p080_enum!(strict GqlP080RepairAction, graphql = "P080RepairAction", domain = domain::p080::P080RepairAction {
    None, DiagnoseOnly, AcpSessionReset, SchedulerLeaseReclaim,
    HelperReap, DelegatedToP037, DelegatedToP076, Hold, ClearPermanentHold,
});

gql_p080_enum!(forward_compat GqlP080HoldReason, graphql = "P080HoldReason", field = "hold_reason", domain = domain::p080::P080HoldReason {
    None, CooldownActive, PermanentHoldActive, AmbiguousOwner, SideEffectDriftUnsafe,
    DependencyReadFailure, GatewaySaturated, LiveDisable, WarmupPending, RolloutDisabled,
});

gql_p080_enum!(forward_compat GqlP080SideEffectStatus, graphql = "P080SideEffectStatus", field = "side_effect_status", domain = domain::p080::P080SideEffectStatus {
    NotApplicable, RetrySafe, Unsafe,
});

gql_p080_enum!(strict GqlP080RolloutDisablement, graphql = "P080RolloutDisablement", domain = domain::p080::P080RolloutDisablement {
    None, PhaseNotReached, ClassDisabled, LiveDisabled,
});

gql_p080_enum!(strict GqlP080ProjectionIntegrity, graphql = "P080ProjectionIntegrity", domain = domain::p080::P080ProjectionIntegrity {
    Valid, Stale, TamperDetected,
});

gql_p080_enum!(strict GqlP080ExecutorReregistrationState, graphql = "P080ExecutorReregistrationState", domain = domain::p080::P080ExecutorReregistrationState {
    Expected, Seen, Missing, Stale, Recovered,
});

#[derive(Enum, Copy, Clone, Eq, PartialEq, Debug)]
#[graphql(name = "P080DiagnosticsEventType")]
pub enum GqlP080DiagnosticsEventType {
    InitialSnapshotRow,
    RowUpdated,
    RowRemoved,
    ProjectionRebuilt,
    AuthorizationLost,
}

// ── GraphQL Object Types ──────────────────────────────────────────────────────

/// Canonical p080_readback_v1 shape on the GraphQL surface.
#[derive(SimpleObject, Clone)]
#[graphql(name = "P080Readback")]
pub struct GqlP080Readback {
    pub schema_version: String,
    pub run_id: ID,
    pub stage_id: ID,
    pub work_item_id: ID,
    pub stale_class: GqlP080StaleClass,
    pub running_truth: GqlP080RunningTruth,
    pub repair_action: GqlP080RepairAction,
    pub hold_reason: GqlP080HoldReason,
    pub hold_age_seconds: Option<i32>,
    pub next_retry_or_backoff_time: Option<DateTime<Utc>>,
    pub projection_updated_at: DateTime<Utc>,
    pub projection_integrity: GqlP080ProjectionIntegrity,
    pub executor_reregistration_state: GqlP080ExecutorReregistrationState,
    pub rollout_disablement: GqlP080RolloutDisablement,
    pub side_effect_status: GqlP080SideEffectStatus,
    pub operator_message: String,
    pub evidence_marker_hash: Option<String>,
    pub repair_idempotency_key: Option<String>,
}

/// Per-item wrapper (p080_item_v1) in the diagnostics connection.
#[derive(SimpleObject, Clone)]
#[graphql(name = "P080DiagnosticsItem")]
pub struct GqlP080DiagnosticsItem {
    pub readback: GqlP080Readback,
    pub last_repair_event_id: Option<ID>,
    pub last_event_at: Option<DateTime<Utc>>,
    pub recurrence_epoch: i32,
}

/// Cursor/page info for diagnostics pagination.
#[derive(SimpleObject, Clone)]
#[graphql(name = "P080PageInfo")]
pub struct GqlP080PageInfo {
    pub end_cursor: Option<String>,
    pub cursor_version: i32,
    pub cursor_expires_at: Option<DateTime<Utc>>,
    pub has_next_page: bool,
}

/// Edge wrapping a single diagnostics item with its cursor position.
#[derive(SimpleObject, Clone)]
#[graphql(name = "P080DiagnosticsEdge")]
pub struct GqlP080DiagnosticsEdge {
    pub cursor: String,
    pub node: GqlP080DiagnosticsItem,
}

/// Paginated connection returned by the p080Diagnostics query.
#[derive(SimpleObject, Clone)]
#[graphql(name = "P080DiagnosticsConnection")]
pub struct GqlP080DiagnosticsConnection {
    pub edges: Vec<GqlP080DiagnosticsEdge>,
    pub page_info: GqlP080PageInfo,
    pub projection_integrity: GqlP080ProjectionIntegrity,
    pub schema_version: String,
    pub total_count: Option<i32>,
}

/// Event emitted by the p080DiagnosticsUpdates subscription.
#[derive(SimpleObject, Clone)]
#[graphql(name = "P080DiagnosticsEvent")]
pub struct GqlP080DiagnosticsEvent {
    pub r#type: GqlP080DiagnosticsEventType,
    pub item: Option<GqlP080DiagnosticsItem>,
    pub projection_integrity: GqlP080ProjectionIntegrity,
    pub projection_updated_at: DateTime<Utc>,
    pub projection_generation: i32,
}

/// Input filter for p080Diagnostics query and p080DiagnosticsUpdates subscription.
#[derive(InputObject, Default, Clone)]
#[graphql(name = "P080DiagnosticsFilter")]
pub struct GqlP080DiagnosticsFilter {
    pub run_id: Option<ID>,
    pub stage_id: Option<ID>,
    pub work_item_id: Option<ID>,
    pub stale_class: Option<GqlP080StaleClass>,
    pub hold_reason: Option<GqlP080HoldReason>,
}
