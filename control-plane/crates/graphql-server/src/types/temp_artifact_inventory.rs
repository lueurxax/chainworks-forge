use std::sync::{Arc, OnceLock};

use async_graphql::{
    Enum, InputObject, InputValueError, InputValueResult, Scalar, ScalarType, SimpleObject, Value,
};
use domain::temp_artifact_inventory::{
    current_inventory_mode, ByteCountString, DryRunRecommendation, EnabledState,
    InventoryErrorCode, InventoryMode, InventoryStatus, LifecycleClassification,
    MutationGuardStatus, RootKind, TempArtifactDryRun, TempArtifactDryRunMutationGuard,
    TempArtifactError, TempArtifactInventoryPayload, TempArtifactMutationGuard, TempArtifactRow,
    TempArtifactSummary, TEMP_ARTIFACT_INVENTORY_SCHEMA_VERSION,
};

// ── Backend parity wiring ──────────────────────────────────────────────────────

/// Implemented by the MCP-side inventory preview so the GraphQL resolver can
/// reuse the identical mode-check/validation/scan/redaction/mutation-guard path
/// without a circular crate dependency.
#[async_trait::async_trait]
pub trait TempArtifactInventoryBackend: Send + Sync {
    async fn inventory_preview(
        &self,
        params: serde_json::Value,
        principal: &auth::Principal,
    ) -> anyhow::Result<serde_json::Value>;
}

static BACKEND: OnceLock<Arc<dyn TempArtifactInventoryBackend>> = OnceLock::new();

/// Installs the live inventory backend once at daemon startup.
pub fn install_backend(backend: Arc<dyn TempArtifactInventoryBackend>) {
    let _ = BACKEND.set(backend);
}

/// Returns the installed backend, if any (`None` in bare unit-test schemas).
pub fn backend() -> Option<Arc<dyn TempArtifactInventoryBackend>> {
    BACKEND.get().cloned()
}

/// Converts typed GraphQL input into the snake_case params map expected by MCP.
pub fn to_backend_params(input: &GqlTempArtifactInventoryInput) -> serde_json::Value {
    serde_json::json!({
        "run_id": input.run_id.as_ref().map(|id| id.to_string()),
        "workspace_context": input.workspace_context.as_ref().map(|w| {
            serde_json::json!({ "workspace_root": w.workspace_root })
        }),
        "limit": input.limit,
        "timeout_ms": input.timeout_ms,
        "include_dry_run": input.include_dry_run,
        "test_root_override": input.test_root_override,
    })
}

/// Parses the canonical `temp_artifact_inventory_v1` JSON DTO into the camelCase
/// GraphQL projection, failing closed to `build_integrity_error_inventory()` on
/// any structural, scalar, or timestamp failure.
pub fn from_canonical_json(raw: &serde_json::Value) -> GqlTempArtifactInventory {
    serde_json::from_value::<TempArtifactInventoryPayload>(raw.clone())
        .ok()
        .and_then(|payload| GqlTempArtifactInventory::try_from(payload).ok())
        .unwrap_or_else(build_integrity_error_inventory)
}

impl TryFrom<TempArtifactInventoryPayload> for GqlTempArtifactInventory {
    type Error = ();

    fn try_from(p: TempArtifactInventoryPayload) -> Result<Self, ()> {
        if p.schema_version != TEMP_ARTIFACT_INVENTORY_SCHEMA_VERSION {
            return Err(());
        }
        let limits_applied = GqlTempArtifactLimitsApplied {
            limit: p.limits_applied.limit,
            timeout_ms: p.limits_applied.timeout_ms,
            scan_deadline_at: p
                .limits_applied
                .scan_deadline_at
                .as_deref()
                .map(parse_output_datetime)
                .transpose()?,
            queue_wait_ms: i32::try_from(p.limits_applied.queue_wait_ms).map_err(|_| ())?,
        };
        let summary = GqlTempArtifactSummary::try_from(p.summary)?;
        let rows = p
            .rows
            .into_iter()
            .map(GqlTempArtifactRow::try_from)
            .collect::<Result<Vec<_>, ()>>()?;
        let errors = p
            .errors
            .into_iter()
            .map(GqlTempArtifactError::from)
            .collect();
        let dry_run = p.dry_run.map(GqlTempArtifactDryRun::try_from).transpose()?;
        let mutation_guard = GqlTempArtifactMutationGuard::try_from(p.mutation_guard)?;

        Ok(Self {
            schema_version: p.schema_version,
            status: p.status.into(),
            enabled_state: p.enabled_state.into(),
            mode: p.mode.into(),
            disabled_reason_code: p.disabled_reason_code,
            generated_at: parse_output_datetime(&p.generated_at)?,
            limits_applied,
            summary,
            rows,
            errors,
            dry_run,
            mutation_guard,
        })
    }
}

impl TryFrom<TempArtifactSummary> for GqlTempArtifactSummary {
    type Error = ();

    fn try_from(s: TempArtifactSummary) -> Result<Self, ()> {
        Ok(Self {
            artifact_tree_count: i32::try_from(s.artifact_tree_count).map_err(|_| ())?,
            estimated_bytes: GqlByteCountString(s.estimated_bytes.0),
            active_or_recent_count: i32::try_from(s.active_or_recent_count).map_err(|_| ())?,
            terminal_candidate_count: i32::try_from(s.terminal_candidate_count).map_err(|_| ())?,
            orphan_candidate_count: i32::try_from(s.orphan_candidate_count).map_err(|_| ())?,
            legacy_unmanaged_count: i32::try_from(s.legacy_unmanaged_count).map_err(|_| ())?,
            scan_error_count: i32::try_from(s.scan_error_count).map_err(|_| ())?,
            dry_run_candidate_count: i32::try_from(s.dry_run_candidate_count).map_err(|_| ())?,
            truncated: s.truncated,
            queue_wait_ms: i32::try_from(s.queue_wait_ms).map_err(|_| ())?,
        })
    }
}

impl TryFrom<TempArtifactRow> for GqlTempArtifactRow {
    type Error = ();

    fn try_from(r: TempArtifactRow) -> Result<Self, ()> {
        Ok(Self {
            path_display: r.path_display,
            path_hash: r.path_hash,
            path_hash_short: r.path_hash_short,
            correlation_key: r.correlation_key,
            root_kind: r.root_kind.into(),
            artifact_kind: r.artifact_kind,
            manifest_state: r.manifest_state,
            lifecycle_classification: r.lifecycle_classification.into(),
            dry_run_recommendation: r.dry_run_recommendation.map(Into::into),
            estimated_size_bytes: GqlByteCountString(r.estimated_size_bytes.0),
            last_touched_at: r
                .last_touched_at
                .as_deref()
                .map(parse_output_datetime)
                .transpose()?,
            active_process_evidence: r.active_process_evidence,
            owner: r.owner,
            owner_inference: r.owner_inference,
            status_token: r.status_token,
            generated_at: parse_output_datetime(&r.generated_at)?,
            partial_errors: r.partial_errors,
        })
    }
}

impl From<TempArtifactError> for GqlTempArtifactError {
    fn from(e: TempArtifactError) -> Self {
        Self {
            code: e.code.into(),
            message: e.message,
            root_kind: e.root_kind.map(Into::into),
            phase: e.phase,
        }
    }
}

impl TryFrom<TempArtifactDryRun> for GqlTempArtifactDryRun {
    type Error = ();

    fn try_from(d: TempArtifactDryRun) -> Result<Self, ()> {
        let TempArtifactDryRunMutationGuard { status, checked_at } = d.mutation_guard;
        Ok(Self {
            schema_version: d.schema_version,
            generated_at: d
                .generated_at
                .as_deref()
                .map(parse_output_datetime)
                .transpose()?,
            recommendation_counts: async_graphql::Json(serde_json::Value::Object(
                d.recommendation_counts,
            )),
            mutation_guard: GqlTempArtifactDryRunMutationGuard {
                status: status.into(),
                checked_at: parse_output_datetime(&checked_at)?,
            },
        })
    }
}

impl TryFrom<TempArtifactMutationGuard> for GqlTempArtifactMutationGuard {
    type Error = ();

    fn try_from(g: TempArtifactMutationGuard) -> Result<Self, ()> {
        Ok(Self {
            status: g.status.into(),
            checked_at: parse_output_datetime(&g.checked_at)?,
            no_delete: g.no_delete,
            no_prune: g.no_prune,
            no_chmod: g.no_chmod,
            no_persist: g.no_persist,
            no_retry: g.no_retry,
        })
    }
}

fn parse_output_datetime(value: &str) -> Result<GqlDateTime, ()> {
    let parsed = chrono::DateTime::parse_from_rfc3339(value).map_err(|_| ())?;
    Ok(GqlDateTime(
        parsed
            .with_timezone(&chrono::Utc)
            .to_rfc3339_opts(chrono::SecondsFormat::AutoSi, true),
    ))
}

/// Explicit "backend not wired" signal for bare unit-test schemas without an
/// installed backend.
pub fn build_not_wired_inventory(include_dry_run: bool) -> GqlTempArtifactInventory {
    GqlTempArtifactInventory::try_from(TempArtifactInventoryPayload::not_wired(include_dry_run))
        .expect("canonical not_wired envelope must convert")
}

/// Fail-closed integrity-error DTO returned when a canonical DTO fails schema,
/// scalar, or timestamp validation.
pub fn build_integrity_error_inventory() -> GqlTempArtifactInventory {
    GqlTempArtifactInventory::try_from(TempArtifactInventoryPayload::integrity_error(
        current_inventory_mode(),
    ))
    .expect("canonical integrity_error envelope must convert")
}

/// Builds a disabled-mode GraphQL inventory envelope.
pub fn build_disabled_inventory(include_dry_run: bool) -> GqlTempArtifactInventory {
    GqlTempArtifactInventory::try_from(TempArtifactInventoryPayload::disabled(
        InventoryMode::Disabled,
        include_dry_run,
    ))
    .expect("canonical disabled envelope must convert")
}

// ── Scalars ───────────────────────────────────────────────────────────────────

/// P089 ByteCountString scalar: unsigned decimal string only.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GqlByteCountString(pub String);

#[Scalar(name = "ByteCountString")]
impl ScalarType for GqlByteCountString {
    fn parse(value: Value) -> InputValueResult<Self> {
        match &value {
            Value::String(s) => {
                validate_byte_count_string(s).map_err(InputValueError::custom)?;
                Ok(Self(s.clone()))
            }
            _ => Err(InputValueError::expected_type(value)),
        }
    }

    fn to_value(&self) -> Value {
        Value::String(self.0.clone())
    }
}

fn validate_byte_count_string(s: &str) -> Result<(), String> {
    ByteCountString::new(s)
        .map(|_| ())
        .map_err(|e| e.to_string())
}

/// P089 DateTime scalar: ISO-8601/RFC3339 UTC timestamps.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GqlDateTime(pub String);

#[Scalar(name = "DateTime")]
impl ScalarType for GqlDateTime {
    fn parse(value: Value) -> InputValueResult<Self> {
        match &value {
            Value::String(s) => {
                chrono::DateTime::parse_from_rfc3339(s)
                    .map_err(|e| InputValueError::custom(format!("invalid DateTime: {e}")))?;
                Ok(Self(s.clone()))
            }
            _ => Err(InputValueError::expected_type(value)),
        }
    }

    fn to_value(&self) -> Value {
        Value::String(self.0.clone())
    }
}

// ── Enums ─────────────────────────────────────────────────────────────────────

macro_rules! gql_enum_bridge {
    (
        $(#[$meta:meta])*
        $gql_name:literal => $gql:ident from $domain:ty {
            $($variant:ident),+ $(,)?
        }
    ) => {
        $(#[$meta])*
        #[derive(Enum, Copy, Clone, Eq, PartialEq, Debug)]
        #[graphql(name = $gql_name, rename_items = "SCREAMING_SNAKE_CASE")]
        pub enum $gql {
            $($variant,)+
        }

        impl From<$domain> for $gql {
            fn from(value: $domain) -> Self {
                match value {
                    $(<$domain>::$variant => Self::$variant,)+
                }
            }
        }
    };
}

gql_enum_bridge! {
    "InventoryStatus" => GqlInventoryStatus from InventoryStatus {
        Complete, Partial, Timeout, Cancelled, Error, Disabled, ResourceExhausted, Unknown,
    }
}

gql_enum_bridge! {
    "InventoryEnabledState" => GqlEnabledState from EnabledState {
        Enabled, Disabled, Unknown,
    }
}

gql_enum_bridge! {
    /// Daemon process-start backend mode (`CHAINWORKS_TEMP_ARTIFACT_INVENTORY_MODE`).
    "InventoryMode" => GqlInventoryMode from InventoryMode {
        Disabled, HiddenReadback, OperatorVisible,
    }
}

gql_enum_bridge! {
    "MutationGuardStatus" => GqlMutationGuardStatus from MutationGuardStatus {
        Pass, Fail, Skipped, Unknown,
    }
}

gql_enum_bridge! {
    /// Externally evolvable GraphQL enums include UNKNOWN for unrecognized values.
    "RootKind" => GqlRootKind from RootKind {
        RunMetaRoot, ControlPlaneCache, ProviderHomeCopy, LegacyChainworksTmp, DiagnosticTestRoot, Unknown,
    }
}

gql_enum_bridge! {
    "LifecycleClassification" => GqlLifecycleClassification from LifecycleClassification {
        ActiveOrRecent, TerminalCandidate, OrphanCandidate, LegacyUnmanaged, ScanError, Unknown,
    }
}

gql_enum_bridge! {
    "DryRunRecommendation" => GqlDryRunRecommendation from DryRunRecommendation {
        WouldKeepActive,
        WouldKeepRecent,
        WouldPreserveFailureEvidence,
        WouldDeleteAfterFutureApproval,
        WouldMigrateLegacyManifestAfterFutureMigrationEnabled,
        NeedsOperatorReview,
        NoRecommendation,
        Unknown,
    }
}

gql_enum_bridge! {
    "InventoryErrorCode" => GqlInventoryErrorCode from InventoryErrorCode {
        InvalidRootOverride,
        RootUnreadable,
        ManifestParseFailed,
        SizeEstimationFailed,
        DeadlineExceeded,
        Cancelled,
        InternalError,
        MutationGuardFailed,
        ResourceExhausted,
        Unknown,
    }
}

// ── Input & Output types ──────────────────────────────────────────────────────

#[derive(InputObject, Debug)]
#[graphql(name = "TempArtifactWorkspaceContextInput")]
pub struct GqlTempArtifactWorkspaceContextInput {
    pub workspace_root: String,
}

#[derive(InputObject, Debug)]
#[graphql(name = "TempArtifactInventoryInput")]
pub struct GqlTempArtifactInventoryInput {
    pub run_id: Option<async_graphql::ID>,
    pub workspace_context: Option<GqlTempArtifactWorkspaceContextInput>,
    #[graphql(default = 500)]
    pub limit: i32,
    #[graphql(default = 5000)]
    pub timeout_ms: i32,
    #[graphql(default = true)]
    pub include_dry_run: bool,
    pub test_root_override: Option<String>,
}

#[derive(SimpleObject, Debug, Clone)]
#[graphql(
    name = "TempArtifactInventoryLimitsApplied",
    rename_fields = "camelCase"
)]
pub struct GqlTempArtifactLimitsApplied {
    pub limit: i32,
    pub timeout_ms: i32,
    pub scan_deadline_at: Option<GqlDateTime>,
    pub queue_wait_ms: i32,
}

#[derive(SimpleObject, Debug, Clone)]
#[graphql(name = "TempArtifactInventorySummary", rename_fields = "camelCase")]
pub struct GqlTempArtifactSummary {
    pub artifact_tree_count: i32,
    pub estimated_bytes: GqlByteCountString,
    pub active_or_recent_count: i32,
    pub terminal_candidate_count: i32,
    pub orphan_candidate_count: i32,
    pub legacy_unmanaged_count: i32,
    pub scan_error_count: i32,
    pub dry_run_candidate_count: i32,
    pub truncated: bool,
    pub queue_wait_ms: i32,
}

#[derive(SimpleObject, Debug, Clone)]
#[graphql(name = "TempArtifactRow", rename_fields = "camelCase")]
pub struct GqlTempArtifactRow {
    pub path_display: String,
    pub path_hash: String,
    pub path_hash_short: String,
    pub correlation_key: String,
    pub root_kind: GqlRootKind,
    pub artifact_kind: Option<String>,
    pub manifest_state: Option<String>,
    pub lifecycle_classification: GqlLifecycleClassification,
    pub dry_run_recommendation: Option<GqlDryRunRecommendation>,
    pub estimated_size_bytes: GqlByteCountString,
    pub last_touched_at: Option<GqlDateTime>,
    pub active_process_evidence: Option<String>,
    pub owner: Option<String>,
    pub owner_inference: Option<String>,
    pub status_token: String,
    pub generated_at: GqlDateTime,
    pub partial_errors: Vec<String>,
}

#[derive(SimpleObject, Debug, Clone)]
#[graphql(name = "TempArtifactError", rename_fields = "camelCase")]
pub struct GqlTempArtifactError {
    pub code: GqlInventoryErrorCode,
    pub message: String,
    pub root_kind: Option<GqlRootKind>,
    pub phase: Option<String>,
}

#[derive(SimpleObject, Debug, Clone)]
#[graphql(name = "TempArtifactMutationGuard", rename_fields = "camelCase")]
pub struct GqlTempArtifactMutationGuard {
    pub status: GqlMutationGuardStatus,
    pub checked_at: GqlDateTime,
    pub no_delete: bool,
    pub no_prune: bool,
    pub no_chmod: bool,
    pub no_persist: bool,
    pub no_retry: bool,
}

#[derive(SimpleObject, Debug, Clone)]
#[graphql(name = "TempArtifactDryRunMutationGuard", rename_fields = "camelCase")]
pub struct GqlTempArtifactDryRunMutationGuard {
    pub status: GqlMutationGuardStatus,
    pub checked_at: GqlDateTime,
}

#[derive(SimpleObject, Debug, Clone)]
#[graphql(name = "TempArtifactDryRun", rename_fields = "camelCase")]
pub struct GqlTempArtifactDryRun {
    pub schema_version: String,
    pub generated_at: Option<GqlDateTime>,
    pub recommendation_counts: async_graphql::Json<serde_json::Value>,
    pub mutation_guard: GqlTempArtifactDryRunMutationGuard,
}

#[derive(SimpleObject, Debug, Clone)]
#[graphql(name = "TempArtifactInventory", rename_fields = "camelCase")]
pub struct GqlTempArtifactInventory {
    pub schema_version: String,
    pub status: GqlInventoryStatus,
    pub enabled_state: GqlEnabledState,
    pub mode: GqlInventoryMode,
    pub disabled_reason_code: Option<String>,
    pub generated_at: GqlDateTime,
    pub limits_applied: GqlTempArtifactLimitsApplied,
    pub summary: GqlTempArtifactSummary,
    pub rows: Vec<GqlTempArtifactRow>,
    pub errors: Vec<GqlTempArtifactError>,
    pub dry_run: Option<GqlTempArtifactDryRun>,
    pub mutation_guard: GqlTempArtifactMutationGuard,
}

// ── Tests ─────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    fn canonical_empty_json() -> serde_json::Value {
        serde_json::json!({
            "schema_version": TEMP_ARTIFACT_INVENTORY_SCHEMA_VERSION,
            "status": "complete",
            "enabled_state": "enabled",
            "mode": "hidden_readback",
            "disabled_reason_code": null,
            "generated_at": "2026-01-01T00:00:00Z",
            "limits_applied": {"limit": 500, "timeout_ms": 5000, "scan_deadline_at": null, "queue_wait_ms": 0},
            "summary": {
                "artifact_tree_count": 0, "estimated_bytes": "0", "active_or_recent_count": 0,
                "terminal_candidate_count": 0, "orphan_candidate_count": 0, "legacy_unmanaged_count": 0,
                "scan_error_count": 0, "dry_run_candidate_count": 0, "truncated": false, "queue_wait_ms": 0
            },
            "rows": [],
            "errors": [],
            "dry_run": null,
            "mutation_guard": {
                "status": "pass", "checked_at": "2026-01-01T00:00:00Z",
                "no_delete": true, "no_prune": true, "no_chmod": true, "no_persist": true, "no_retry": true
            }
        })
    }

    fn canonical_row_json() -> serde_json::Value {
        serde_json::json!({
            "path_display": "<redacted:aaaaaaaaaaaa>",
            "path_hash": "a".repeat(64),
            "path_hash_short": "a".repeat(12),
            "correlation_key": "a".repeat(64),
            "root_kind": "run_meta_root",
            "artifact_kind": "run_output",
            "manifest_state": "unknown",
            "lifecycle_classification": "active_or_recent",
            "dry_run_recommendation": null,
            "estimated_size_bytes": "0",
            "last_touched_at": null,
            "active_process_evidence": null,
            "owner": null,
            "owner_inference": null,
            "status_token": "complete",
            "generated_at": "2026-01-01T00:00:00Z",
            "partial_errors": []
        })
    }

    #[test]
    fn p089_gql_byte_count_string_accepts_zero() {
        assert!(validate_byte_count_string("0").is_ok());
    }

    #[test]
    fn p089_gql_byte_count_string_accepts_positive() {
        assert!(validate_byte_count_string("12345").is_ok());
    }

    #[test]
    fn p089_gql_byte_count_string_accepts_over_2gb() {
        assert!(validate_byte_count_string("3000000000").is_ok());
    }

    #[test]
    fn p089_gql_byte_count_string_rejects_empty() {
        assert!(validate_byte_count_string("").is_err());
    }

    #[test]
    fn p089_gql_byte_count_string_rejects_negative() {
        assert!(validate_byte_count_string("-1").is_err());
    }

    #[test]
    fn p089_gql_byte_count_string_rejects_non_decimal() {
        assert!(validate_byte_count_string("1.5").is_err());
        assert!(validate_byte_count_string("1e9").is_err());
    }

    #[test]
    fn p089_gql_byte_count_string_rejects_leading_zero() {
        assert!(validate_byte_count_string("01").is_err());
    }

    #[test]
    fn p089_gql_disabled_inventory_has_correct_status() {
        let inv = build_disabled_inventory(true);
        assert_eq!(inv.schema_version, TEMP_ARTIFACT_INVENTORY_SCHEMA_VERSION);
        assert_eq!(inv.status, GqlInventoryStatus::Disabled);
        assert_eq!(inv.enabled_state, GqlEnabledState::Disabled);
        assert_eq!(inv.mode, GqlInventoryMode::Disabled);
        assert!(inv.disabled_reason_code.is_some());
        assert!(inv.rows.is_empty());
        assert!(inv.errors.is_empty());
    }

    #[test]
    fn p089_gql_mode_is_distinct_from_enabled_state_for_hidden_readback() {
        let inv = from_canonical_json(&canonical_empty_json());
        assert_eq!(inv.enabled_state, GqlEnabledState::Enabled);
        assert_eq!(inv.mode, GqlInventoryMode::HiddenReadback);
    }

    #[test]
    fn p089_gql_mode_operator_visible_decodes_distinctly_from_hidden_readback() {
        let mut raw = canonical_empty_json();
        raw["mode"] = serde_json::json!("operator_visible");
        let inv = from_canonical_json(&raw);
        assert_eq!(inv.mode, GqlInventoryMode::OperatorVisible);

        raw["mode"] = serde_json::json!("hidden_readback");
        let inv2 = from_canonical_json(&raw);
        assert_eq!(inv2.mode, GqlInventoryMode::HiddenReadback);
        assert_ne!(inv.mode, inv2.mode);
    }

    #[test]
    fn p089_gql_missing_mode_field_defaults_to_disabled_fail_closed() {
        let mut raw = canonical_empty_json();
        raw.as_object_mut().unwrap().remove("mode");
        let inv = from_canonical_json(&raw);
        assert_eq!(inv.status, GqlInventoryStatus::Error);
        assert_eq!(inv.enabled_state, GqlEnabledState::Unknown);
    }

    #[test]
    fn p089_gql_disabled_inventory_mutation_guard_no_delete() {
        let inv = build_disabled_inventory(true);
        assert!(inv.mutation_guard.no_delete);
        assert!(inv.mutation_guard.no_prune);
        assert!(inv.mutation_guard.no_chmod);
        assert!(inv.mutation_guard.no_persist);
        assert!(inv.mutation_guard.no_retry);
    }

    #[test]
    fn p089_gql_include_dry_run_false_gives_null() {
        assert!(build_disabled_inventory(false).dry_run.is_none());
    }

    #[test]
    fn p089_gql_include_dry_run_true_includes_dry_run() {
        let inv = build_disabled_inventory(true);
        assert_eq!(
            inv.dry_run.unwrap().schema_version,
            "temp_artifact_dry_run_v1"
        );
    }

    #[test]
    fn p089_gql_summary_estimated_bytes_is_zero_string() {
        assert_eq!(
            build_disabled_inventory(false).summary.estimated_bytes.0,
            "0"
        );
    }

    #[test]
    fn p089_gql_mode_defaults_to_disabled() {
        std::env::remove_var("CHAINWORKS_TEMP_ARTIFACT_INVENTORY_MODE");
        assert_eq!(current_inventory_mode(), InventoryMode::Disabled);
    }

    #[test]
    fn p089_gql_canonical_rows_and_errors_are_typed_losslessly() {
        let mut raw = canonical_empty_json();
        raw["status"] = serde_json::json!("partial");
        raw["limits_applied"]["scan_deadline_at"] = serde_json::json!("2026-07-25T10:00:05Z");
        raw["limits_applied"]["queue_wait_ms"] = serde_json::json!(3);
        raw["summary"]["artifact_tree_count"] = serde_json::json!(1);
        raw["summary"]["estimated_bytes"] = serde_json::json!("3000000000");
        raw["summary"]["active_or_recent_count"] = serde_json::json!(1);
        raw["summary"]["scan_error_count"] = serde_json::json!(1);
        raw["summary"]["queue_wait_ms"] = serde_json::json!(3);
        let mut row = canonical_row_json();
        row["manifest_state"] = serde_json::json!("present");
        row["dry_run_recommendation"] = serde_json::json!("would_keep_active");
        row["estimated_size_bytes"] = serde_json::json!("3000000000");
        row["last_touched_at"] = serde_json::json!("2026-07-25T09:59:00Z");
        row["owner"] = serde_json::json!("run");
        row["owner_inference"] = serde_json::json!("manifest");
        row["partial_errors"] = serde_json::json!(["size_estimation_failed"]);
        raw["rows"] = serde_json::json!([row]);
        raw["errors"] = serde_json::json!([{
            "code": "size_estimation_failed", "message": "<redacted>", "root_kind": "run_meta_root", "phase": null
        }]);

        let projected = from_canonical_json(&raw);
        assert_eq!(projected.rows.len(), 1);
        assert_eq!(projected.rows[0].estimated_size_bytes.0, "3000000000");
        assert_eq!(
            projected.rows[0].artifact_kind.as_deref(),
            Some("run_output")
        );
        assert_eq!(
            projected.rows[0].partial_errors,
            vec!["size_estimation_failed"]
        );
        assert_eq!(projected.rows[0].root_kind, GqlRootKind::RunMetaRoot);
        assert_eq!(
            projected.rows[0].lifecycle_classification,
            GqlLifecycleClassification::ActiveOrRecent
        );
        assert_eq!(
            projected.rows[0].dry_run_recommendation,
            Some(GqlDryRunRecommendation::WouldKeepActive)
        );
        assert_eq!(projected.errors.len(), 1);
        assert_eq!(
            projected.errors[0].code,
            GqlInventoryErrorCode::SizeEstimationFailed
        );
        assert_eq!(
            projected.errors[0].root_kind,
            Some(GqlRootKind::RunMetaRoot)
        );
    }

    #[test]
    fn p089_gql_unrecognized_root_kind_falls_back_to_unknown() {
        let mut raw = canonical_empty_json();
        let mut row = canonical_row_json();
        row["root_kind"] = serde_json::json!("some_future_root_kind");
        row["lifecycle_classification"] = serde_json::json!("some_future_classification");
        row["dry_run_recommendation"] = serde_json::json!("some_future_recommendation");
        raw["rows"] = serde_json::json!([row]);
        raw["errors"] = serde_json::json!([{
            "code": "some_future_error_code", "message": "<redacted>", "root_kind": null, "phase": null
        }]);
        let projected = from_canonical_json(&raw);
        assert_eq!(projected.rows[0].root_kind, GqlRootKind::Unknown);
        assert_eq!(
            projected.rows[0].lifecycle_classification,
            GqlLifecycleClassification::Unknown
        );
        assert_eq!(
            projected.rows[0].dry_run_recommendation,
            Some(GqlDryRunRecommendation::Unknown)
        );
        assert_eq!(projected.errors[0].code, GqlInventoryErrorCode::Unknown);
    }

    #[test]
    fn p089_gql_missing_dry_run_recommendation_is_none_not_unknown() {
        let mut raw = canonical_empty_json();
        raw["rows"] = serde_json::json!([canonical_row_json()]);
        assert_eq!(
            from_canonical_json(&raw).rows[0].dry_run_recommendation,
            None
        );
    }

    #[test]
    fn p089_gql_from_canonical_json_fails_closed_on_malformed_summary_byte_count() {
        let mut raw = canonical_empty_json();
        raw["summary"]["estimated_bytes"] = serde_json::json!("-5");
        let projected = from_canonical_json(&raw);
        assert_eq!(projected.status, GqlInventoryStatus::Error);
        assert!(projected.rows.is_empty());
        assert_eq!(projected.errors.len(), 1);
        assert_eq!(
            projected.errors[0].code,
            GqlInventoryErrorCode::InternalError
        );
    }

    #[test]
    fn p089_gql_from_canonical_json_fails_closed_on_malformed_row_byte_count() {
        let mut raw = canonical_empty_json();
        let mut row = canonical_row_json();
        row["estimated_size_bytes"] = serde_json::json!("01");
        raw["rows"] = serde_json::json!([row]);
        let projected = from_canonical_json(&raw);
        assert_eq!(projected.status, GqlInventoryStatus::Error);
        assert!(projected.rows.is_empty());
    }

    #[test]
    fn p089_gql_from_canonical_json_rejects_missing_required_byte_count() {
        let mut raw = canonical_empty_json();
        raw["summary"]
            .as_object_mut()
            .unwrap()
            .remove("estimated_bytes");
        let projected = from_canonical_json(&raw);
        assert_eq!(projected.status, GqlInventoryStatus::Error);
        assert_eq!(projected.summary.estimated_bytes.0, "0");
    }

    #[test]
    fn p089_gql_from_canonical_json_normalizes_output_datetimes_to_utc() {
        let mut raw = canonical_empty_json();
        raw["generated_at"] = serde_json::json!("2026-01-01T02:30:00+02:30");
        raw["limits_applied"]["scan_deadline_at"] = serde_json::json!("2026-01-01T02:30:05+02:30");
        let mut row = canonical_row_json();
        row["generated_at"] = serde_json::json!("2026-01-01T02:30:00+02:30");
        row["last_touched_at"] = serde_json::json!("2026-01-01T02:29:00+02:30");
        raw["rows"] = serde_json::json!([row]);

        let projected = from_canonical_json(&raw);
        assert_eq!(projected.status, GqlInventoryStatus::Complete);
        assert_eq!(projected.generated_at.0, "2026-01-01T00:00:00Z");
        assert_eq!(
            projected.limits_applied.scan_deadline_at.unwrap().0,
            "2026-01-01T00:00:05Z"
        );
        assert_eq!(
            projected.rows[0].last_touched_at.as_ref().unwrap().0,
            "2025-12-31T23:59:00Z"
        );
    }

    #[test]
    fn p089_gql_from_canonical_json_rejects_malformed_required_datetime() {
        let mut raw = canonical_empty_json();
        raw["generated_at"] = serde_json::json!("not-a-timestamp");
        let projected = from_canonical_json(&raw);
        assert_eq!(projected.status, GqlInventoryStatus::Error);
        assert_eq!(
            projected.errors[0].code,
            GqlInventoryErrorCode::InternalError
        );
    }
}
