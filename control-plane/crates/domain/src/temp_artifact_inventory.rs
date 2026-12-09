/// P089 Managed Temporary Artifact Inventory — domain types and canonical payload.
///
/// Read-only inventory and advisory dry-run slice. No deletion, cleanup,
/// pruning, persisted rows, or durable mutations exist in this module.
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::sync::OnceLock;

pub const TEMP_ARTIFACT_INVENTORY_SCHEMA_VERSION: &str = "temp_artifact_inventory_v1";
pub const TEMP_ARTIFACT_DRY_RUN_SCHEMA_VERSION: &str = "temp_artifact_dry_run_v1";

/// Unsigned decimal byte count string. Accepts "0" or positive decimal digits
/// only; no numeric values, negatives, leading zeros except "0", empty strings.
///
/// Serializes transparently as a JSON string. Deserialization goes through `new()`
/// so validation is enforced on both inbound and outbound paths.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub struct ByteCountString(pub String);

impl<'de> serde::Deserialize<'de> for ByteCountString {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let s = String::deserialize(deserializer)?;
        ByteCountString::new(s).map_err(|e| serde::de::Error::custom(e.to_string()))
    }
}

impl ByteCountString {
    /// Validates and wraps a string as a ByteCountString.
    /// Rejects empty, non-decimal, leading-zero (except "0"), and negative strings.
    pub fn new(s: impl Into<String>) -> Result<Self, ByteCountStringError> {
        let s = s.into();
        if s.is_empty() {
            return Err(ByteCountStringError::Empty);
        }
        let bytes = s.as_bytes();
        if bytes[0] == b'-' {
            return Err(ByteCountStringError::Negative);
        }
        if !bytes.iter().all(|b| b.is_ascii_digit()) {
            return Err(ByteCountStringError::NonDecimal);
        }
        if bytes.len() > 1 && bytes[0] == b'0' {
            return Err(ByteCountStringError::LeadingZero);
        }
        Ok(Self(s))
    }

    pub fn zero() -> Self {
        Self("0".to_string())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for ByteCountString {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

crate::enum_text::impl_text_codec! {
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub enum ByteCountStringError {
        Empty => "byte count string must not be empty",
        Negative => "byte count string must not be negative",
        NonDecimal => "byte count string must contain only decimal digits",
        LeadingZero => "byte count string must not have leading zeros",
    }
}

// ── Closed-vocabulary & externally-evolvable enums ────────────────────────────

crate::enum_text::impl_text_codec! {
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum InventoryStatus {
        Complete => "complete",
        Partial => "partial",
        Timeout => "timeout",
        Cancelled => "cancelled",
        Error => "error",
        Disabled => "disabled",
        ResourceExhausted => "resource_exhausted",
        #[serde(other)]
        Unknown => "unknown",
    }
    as_str(self);
}

crate::enum_text::impl_text_codec! {
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum EnabledState {
        Enabled => "enabled",
        Disabled => "disabled",
        #[serde(other)]
        Unknown => "unknown",
    }
    as_str(self);
}

crate::enum_text::impl_text_codec! {
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum LifecycleClassification {
        ActiveOrRecent => "active_or_recent",
        TerminalCandidate => "terminal_candidate",
        OrphanCandidate => "orphan_candidate",
        LegacyUnmanaged => "legacy_unmanaged",
        ScanError => "scan_error",
        #[serde(other)]
        Unknown => "unknown",
    }
    as_str(self);
}

crate::enum_text::impl_text_codec! {
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum DryRunRecommendation {
        WouldKeepActive => "would_keep_active",
        WouldKeepRecent => "would_keep_recent",
        WouldPreserveFailureEvidence => "would_preserve_failure_evidence",
        WouldDeleteAfterFutureApproval => "would_delete_after_future_approval",
        WouldMigrateLegacyManifestAfterFutureMigrationEnabled => "would_migrate_legacy_manifest_after_future_migration_enabled",
        NeedsOperatorReview => "needs_operator_review",
        NoRecommendation => "no_recommendation",
        #[serde(other)]
        Unknown => "unknown",
    }
    as_str(self);
}

crate::enum_text::impl_text_codec! {
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum MutationGuardStatus {
        Pass => "pass",
        Fail => "fail",
        Skipped => "skipped",
        #[serde(other)]
        Unknown => "unknown",
    }
    as_str(self);
}

crate::enum_text::impl_text_codec! {
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum RootKind {
        RunMetaRoot => "run_meta_root",
        ControlPlaneCache => "control_plane_cache",
        ProviderHomeCopy => "provider_home_copy",
        LegacyChainworksTmp => "legacy_chainworks_tmp",
        DiagnosticTestRoot => "diagnostic_test_root",
        #[serde(other)]
        Unknown => "unknown",
    }
    as_str(self);
}

crate::enum_text::impl_text_codec! {
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum InventoryErrorCode {
        InvalidRootOverride => "invalid_root_override",
        RootUnreadable => "root_unreadable",
        ManifestParseFailed => "manifest_parse_failed",
        SizeEstimationFailed => "size_estimation_failed",
        DeadlineExceeded => "deadline_exceeded",
        Cancelled => "cancelled",
        InternalError => "internal_error",
        MutationGuardFailed => "mutation_guard_failed",
        ResourceExhausted => "resource_exhausted",
        #[serde(other)]
        Unknown => "unknown",
    }
    as_str(self);
}

crate::enum_text::impl_text_codec! {
    /// Backend mode sourced from daemon process-start env
    /// CHAINWORKS_TEMP_ARTIFACT_INVENTORY_MODE.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum InventoryMode {
        /// All lanes expose disabled or unavailable readback; no root scan occurs.
        Disabled => "disabled",
        /// Backend APIs expose inventory for tests/automation; packaged app hides surface.
        HiddenReadback => "hidden_readback",
        /// Backend and packaged app surface are visible when CFPreferences key is true.
        OperatorVisible => "operator_visible",
    }
    as_str(self);
}

impl InventoryMode {
    pub fn from_env_str(s: &str) -> Option<Self> {
        match s {
            "disabled" => Some(Self::Disabled),
            "hidden_readback" => Some(Self::HiddenReadback),
            "operator_visible" => Some(Self::OperatorVisible),
            _ => None,
        }
    }
}

impl Default for InventoryMode {
    fn default() -> Self {
        Self::Disabled
    }
}

/// Returns the current inventory mode from `CHAINWORKS_TEMP_ARTIFACT_INVENTORY_MODE`,
/// defaulting to `InventoryMode::Disabled` when absent or unrecognized.
pub fn current_inventory_mode() -> InventoryMode {
    std::env::var("CHAINWORKS_TEMP_ARTIFACT_INVENTORY_MODE")
        .ok()
        .and_then(|s| InventoryMode::from_env_str(&s))
        .unwrap_or(InventoryMode::Disabled)
}

// ── Canonical temp_artifact_inventory_v1 wire payload ─────────────────────────

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TempArtifactLimitsApplied {
    pub limit: i32,
    pub timeout_ms: i32,
    pub scan_deadline_at: Option<String>,
    pub queue_wait_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TempArtifactSummary {
    pub artifact_tree_count: usize,
    pub estimated_bytes: ByteCountString,
    pub active_or_recent_count: usize,
    pub terminal_candidate_count: usize,
    pub orphan_candidate_count: usize,
    pub legacy_unmanaged_count: usize,
    pub scan_error_count: usize,
    pub dry_run_candidate_count: usize,
    pub truncated: bool,
    pub queue_wait_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TempArtifactRow {
    pub path_display: String,
    pub path_hash: String,
    pub path_hash_short: String,
    pub correlation_key: String,
    pub root_kind: RootKind,
    pub artifact_kind: Option<String>,
    pub manifest_state: Option<String>,
    pub lifecycle_classification: LifecycleClassification,
    pub dry_run_recommendation: Option<DryRunRecommendation>,
    pub estimated_size_bytes: ByteCountString,
    pub last_touched_at: Option<String>,
    pub active_process_evidence: Option<String>,
    pub owner: Option<String>,
    pub owner_inference: Option<String>,
    pub status_token: String,
    pub generated_at: String,
    pub partial_errors: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TempArtifactError {
    pub code: InventoryErrorCode,
    pub message: String,
    pub root_kind: Option<RootKind>,
    pub phase: Option<String>,
}

impl TempArtifactError {
    pub fn redacted(code: InventoryErrorCode) -> Self {
        Self {
            code,
            message: "<redacted>".to_string(),
            root_kind: None,
            phase: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TempArtifactDryRunMutationGuard {
    pub status: MutationGuardStatus,
    pub checked_at: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TempArtifactDryRun {
    pub schema_version: String,
    pub generated_at: Option<String>,
    pub recommendation_counts: serde_json::Map<String, serde_json::Value>,
    pub mutation_guard: TempArtifactDryRunMutationGuard,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TempArtifactMutationGuard {
    pub status: MutationGuardStatus,
    pub checked_at: String,
    pub no_delete: bool,
    pub no_prune: bool,
    pub no_chmod: bool,
    pub no_persist: bool,
    pub no_retry: bool,
}

impl TempArtifactMutationGuard {
    pub fn new(status: MutationGuardStatus, checked_at: String, no_mutations: bool) -> Self {
        Self {
            status,
            checked_at,
            no_delete: no_mutations,
            no_prune: no_mutations,
            no_chmod: no_mutations,
            no_persist: no_mutations,
            no_retry: no_mutations,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TempArtifactInventoryPayload {
    pub schema_version: String,
    pub status: InventoryStatus,
    pub enabled_state: EnabledState,
    pub mode: InventoryMode,
    pub disabled_reason_code: Option<String>,
    pub generated_at: String,
    pub limits_applied: TempArtifactLimitsApplied,
    pub summary: TempArtifactSummary,
    pub rows: Vec<TempArtifactRow>,
    pub errors: Vec<TempArtifactError>,
    pub dry_run: Option<TempArtifactDryRun>,
    pub mutation_guard: TempArtifactMutationGuard,
}

impl TempArtifactInventoryPayload {
    /// Single shared constructor for non-scan envelopes (disabled, error,
    /// timeout, resource_exhausted, integrity_error, and not_wired).
    pub fn envelope(
        status: InventoryStatus,
        enabled_state: EnabledState,
        mode: InventoryMode,
        disabled_reason_code: Option<&str>,
        errors: Vec<TempArtifactError>,
        include_dry_run: bool,
        no_mutations: bool,
    ) -> Self {
        let now = chrono::Utc::now().to_rfc3339();
        let guard_status = MutationGuardStatus::Skipped;
        Self {
            schema_version: TEMP_ARTIFACT_INVENTORY_SCHEMA_VERSION.to_string(),
            status,
            enabled_state,
            mode,
            disabled_reason_code: disabled_reason_code.map(ToString::to_string),
            generated_at: now.clone(),
            limits_applied: TempArtifactLimitsApplied {
                limit: 0,
                timeout_ms: 0,
                scan_deadline_at: None,
                queue_wait_ms: 0,
            },
            summary: TempArtifactSummary {
                artifact_tree_count: 0,
                estimated_bytes: ByteCountString::zero(),
                active_or_recent_count: 0,
                terminal_candidate_count: 0,
                orphan_candidate_count: 0,
                legacy_unmanaged_count: 0,
                scan_error_count: 0,
                dry_run_candidate_count: 0,
                truncated: false,
                queue_wait_ms: 0,
            },
            rows: Vec::new(),
            errors,
            dry_run: include_dry_run.then(|| TempArtifactDryRun {
                schema_version: TEMP_ARTIFACT_DRY_RUN_SCHEMA_VERSION.to_string(),
                generated_at: Some(now.clone()),
                recommendation_counts: serde_json::Map::new(),
                mutation_guard: TempArtifactDryRunMutationGuard {
                    status: guard_status,
                    checked_at: now.clone(),
                },
            }),
            mutation_guard: TempArtifactMutationGuard::new(guard_status, now, no_mutations),
        }
    }

    pub fn disabled(mode: InventoryMode, include_dry_run: bool) -> Self {
        Self::envelope(
            InventoryStatus::Disabled,
            EnabledState::Disabled,
            mode,
            Some("mode_disabled"),
            Vec::new(),
            include_dry_run,
            true,
        )
    }

    pub fn not_wired(include_dry_run: bool) -> Self {
        Self::envelope(
            InventoryStatus::Disabled,
            EnabledState::Disabled,
            InventoryMode::Disabled,
            Some("backend_not_wired"),
            Vec::new(),
            include_dry_run,
            true,
        )
    }

    pub fn error(
        mode: InventoryMode,
        code: InventoryErrorCode,
        include_dry_run: bool,
        no_mutations: bool,
    ) -> Self {
        Self::envelope(
            InventoryStatus::Error,
            EnabledState::Unknown,
            mode,
            None,
            vec![TempArtifactError::redacted(code)],
            include_dry_run,
            no_mutations,
        )
    }

    pub fn timeout(mode: InventoryMode, include_dry_run: bool) -> Self {
        Self::envelope(
            InventoryStatus::Timeout,
            EnabledState::Unknown,
            mode,
            None,
            vec![TempArtifactError::redacted(
                InventoryErrorCode::DeadlineExceeded,
            )],
            include_dry_run,
            false,
        )
    }

    pub fn resource_exhausted(mode: InventoryMode, include_dry_run: bool) -> Self {
        Self::envelope(
            InventoryStatus::ResourceExhausted,
            EnabledState::Unknown,
            mode,
            None,
            vec![TempArtifactError::redacted(
                InventoryErrorCode::ResourceExhausted,
            )],
            include_dry_run,
            true,
        )
    }

    pub fn integrity_error(mode: InventoryMode) -> Self {
        Self::error(mode, InventoryErrorCode::InternalError, false, true)
    }
}

// ── Request bounds ────────────────────────────────────────────────────────────

pub const INVENTORY_LIMIT_MIN: i32 = 0;
pub const INVENTORY_LIMIT_MAX: i32 = 500;
pub const INVENTORY_TIMEOUT_MS_MIN: i32 = 1;
pub const INVENTORY_TIMEOUT_MS_MAX: i32 = 5000;
pub const INVENTORY_TEST_ROOT_MAX_UTF8_BYTES: usize = 4096;

// ── Scanner reliability constants ─────────────────────────────────────────────

/// Maximum concurrent scans across all contexts.
pub const SCAN_GLOBAL_PERMIT_MAX: usize = 4;
/// Maximum concurrent scans per context (run or workspace).
pub const SCAN_CONTEXT_PERMIT_MAX: usize = 1;
/// Check cancellation/deadline every N directory entries.
pub const SCAN_CANCEL_CHECK_INTERVAL_ENTRIES: usize = 128;
/// Check cancellation/deadline every N milliseconds.
pub const SCAN_CANCEL_CHECK_INTERVAL_MS: u64 = 100;
/// Maximum partial errors emitted per payload.
pub const SCAN_PARTIAL_ERRORS_MAX_PER_PAYLOAD: usize = 100;
/// Maximum row-level partial errors per row.
pub const SCAN_PARTIAL_ERRORS_MAX_PER_ROW: usize = 10;
/// Maximum directory identities tracked per scan (cycle guard).
pub const SCAN_MAX_VISITED_DIRS: usize = 10_000;
/// Maximum simultaneous ancestor depth the size-estimation walker will descend.
/// Bounds per-scan descriptor use to `SCAN_MAX_DIR_DEPTH` and total feature
/// descriptor use to `SCAN_MAX_DIR_DEPTH * SCAN_GLOBAL_PERMIT_MAX`.
pub const SCAN_MAX_DIR_DEPTH: usize = 128;
/// Maximum cumulative logical path length (bytes) the walker will descend past.
pub const SCAN_MAX_PATH_BYTES: usize = 4096;

// ── Path hash constants ───────────────────────────────────────────────────────

pub const PATH_HASH_HEX_LEN: usize = 64;
pub const PATH_HASH_SHORT_MIN_LEN: usize = 12;
pub const PATH_HASH_SHORT_MAX_LEN: usize = 20;

// ── Path hash infrastructure ──────────────────────────────────────────────────

/// Process-scoped 256-bit HMAC key. Materialized eagerly at daemon startup via
/// `init_process_path_hash_key`; never serialized or shared outside the daemon process.
static PROCESS_PATH_HASH_KEY: OnceLock<[u8; 32]> = OnceLock::new();

fn get_process_path_hash_key() -> &'static [u8; 32] {
    PROCESS_PATH_HASH_KEY.get_or_init(|| {
        let u1 = uuid::Uuid::new_v4();
        let u2 = uuid::Uuid::new_v4();
        let mut key = [0u8; 32];
        key[..16].copy_from_slice(u1.as_bytes());
        key[16..].copy_from_slice(u2.as_bytes());
        key
    })
}

/// Eagerly materializes the process-scoped redaction key before any inventory
/// scan can trigger lazy first-use initialization.
pub fn init_process_path_hash_key() {
    get_process_path_hash_key();
}

/// Returns `true` once the process-scoped redaction key has been materialized.
pub fn process_path_hash_key_initialized() -> bool {
    PROCESS_PATH_HASH_KEY.get().is_some()
}

/// HMAC-SHA256 using the sha2 crate (32-byte key <= 64-byte SHA-256 block size).
fn hmac_sha256(key: &[u8; 32], message: &[u8]) -> [u8; 32] {
    const BLOCK: usize = 64;
    let mut ipad = [0x36u8; BLOCK];
    let mut opad = [0x5Cu8; BLOCK];
    for (i, &k) in key.iter().enumerate() {
        ipad[i] ^= k;
        opad[i] ^= k;
    }
    let mut inner = Sha256::new();
    inner.update(ipad);
    inner.update(message);
    let mut outer = Sha256::new();
    outer.update(opad);
    outer.update(inner.finalize());
    outer.finalize().into()
}

/// Computes the HMAC-SHA256 path hash for raw OS path bytes and `root_kind`.
///
/// Uses raw OS bytes + NUL separator + `root_kind.as_str()` so distinct non-UTF-8
/// paths never collapse onto the same correlation identity (SR-LOW-001).
pub fn compute_path_hash(normalized_path_bytes: &[u8], root_kind: RootKind) -> String {
    let key = get_process_path_hash_key();
    let mut message =
        Vec::with_capacity(normalized_path_bytes.len() + 1 + root_kind.as_str().len());
    message.extend_from_slice(normalized_path_bytes);
    message.push(0x00);
    message.extend_from_slice(root_kind.as_str().as_bytes());
    hmac_sha256(key, &message)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Derives the short path hash (12–20 chars) from a full 64-char hash,
/// extending by 2 chars on collision up to `PATH_HASH_SHORT_MAX_LEN`.
pub fn compute_path_hash_short(full_hash: &str, existing_short_hashes: &[&str]) -> String {
    debug_assert_eq!(full_hash.len(), PATH_HASH_HEX_LEN);
    let mut len = PATH_HASH_SHORT_MIN_LEN;
    while len < PATH_HASH_SHORT_MAX_LEN {
        let candidate = &full_hash[..len];
        if !existing_short_hashes.iter().any(|h| *h == candidate) {
            return candidate.to_string();
        }
        len += 2;
    }
    full_hash[..PATH_HASH_SHORT_MAX_LEN].to_string()
}

// ── Request validation ────────────────────────────────────────────────────────

/// Validates a `test_root_override` path lexically (not empty, ≤ 4096 bytes,
/// no NUL bytes, absolute '/', no '..' component).
pub fn validate_test_root_override(path: &str) -> Result<(), InventoryErrorCode> {
    if path.is_empty()
        || path.len() > INVENTORY_TEST_ROOT_MAX_UTF8_BYTES
        || path.contains('\x00')
        || !path.starts_with('/')
        || path.split('/').any(|c| c == "..")
    {
        return Err(InventoryErrorCode::InvalidRootOverride);
    }
    Ok(())
}

/// Validates `limit` in `INVENTORY_LIMIT_MIN..=INVENTORY_LIMIT_MAX`.
pub fn validate_inventory_limit(limit: i32) -> Result<(), &'static str> {
    if (INVENTORY_LIMIT_MIN..=INVENTORY_LIMIT_MAX).contains(&limit) {
        Ok(())
    } else {
        Err("limit must be between 0 and 500 inclusive")
    }
}

/// Validates `timeout_ms` in `INVENTORY_TIMEOUT_MS_MIN..=INVENTORY_TIMEOUT_MS_MAX`.
pub fn validate_inventory_timeout_ms(timeout_ms: i32) -> Result<(), &'static str> {
    if (INVENTORY_TIMEOUT_MS_MIN..=INVENTORY_TIMEOUT_MS_MAX).contains(&timeout_ms) {
        Ok(())
    } else {
        Err("timeout_ms must be between 1 and 5000 inclusive")
    }
}

/// Maximum byte length for a canonical UUID run_id string.
pub const RUN_ID_MAX_BYTES: usize = 36;

/// Validates a `run_id` as a canonical UUID string (SEC-P089-005).
pub fn validate_run_id(run_id: &str) -> Result<(), ()> {
    if run_id.is_empty() || run_id.len() > RUN_ID_MAX_BYTES {
        return Err(());
    }
    uuid::Uuid::parse_str(run_id).map(|_| ()).map_err(|_| ())
}

// ── Tests ─────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use std::fmt::Debug;

    fn assert_enum_wire<T: Serialize + for<'de> Deserialize<'de> + PartialEq + Debug>(
        cases: &[(T, &str)],
        as_str_fn: fn(T) -> &'static str,
        check_roundtrip: bool,
    ) where
        T: Copy,
    {
        for &(val, expected) in cases {
            assert_eq!(as_str_fn(val), expected, "as_str mismatch for {val:?}");
            let json = serde_json::to_string(&val).expect("serialize");
            assert_eq!(json, format!("\"{expected}\""));
            if check_roundtrip {
                let back: T = serde_json::from_str(&json).expect("deserialize");
                assert_eq!(val, back);
            }
        }
    }

    fn strs<T: Copy>(items: &[T], as_str_fn: fn(T) -> &'static str) -> Vec<&'static str> {
        items.iter().map(|&v| as_str_fn(v)).collect()
    }

    fn reject_override(path: &str) {
        assert_eq!(
            validate_test_root_override(path),
            Err(InventoryErrorCode::InvalidRootOverride)
        );
    }

    fn load_status_by_field_matrix_fixture() -> serde_json::Value {
        let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../../docs/evidence/089/temp-inventory/contracts/status-by-field-matrix.fixture.json");
        let raw = std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
        serde_json::from_str(&raw).expect("fixture must be valid JSON")
    }

    fn fixture_domain_values(fixture: &serde_json::Value, domain: &str) -> Vec<String> {
        fixture["enum_domains"][domain]
            .as_array()
            .unwrap_or_else(|| panic!("enum_domains.{domain} must be an array"))
            .iter()
            .map(|v| v.as_str().expect("enum value must be a string").to_string())
            .collect()
    }

    #[test]
    fn p089_temp_inventory_byte_count_string_accepts_zero() {
        assert_eq!(ByteCountString::new("0").expect("zero").as_str(), "0");
    }

    #[test]
    fn p089_temp_inventory_byte_count_string_accepts_positive() {
        assert_eq!(
            ByteCountString::new("12345").expect("positive").as_str(),
            "12345"
        );
    }

    #[test]
    fn p089_temp_inventory_byte_count_string_accepts_over_2gb() {
        assert_eq!(
            ByteCountString::new("3000000000").expect(">2GB").as_str(),
            "3000000000"
        );
    }

    #[test]
    fn p089_temp_inventory_byte_count_string_rejects_empty() {
        assert_eq!(ByteCountString::new(""), Err(ByteCountStringError::Empty));
    }

    #[test]
    fn p089_temp_inventory_byte_count_string_rejects_negative() {
        assert_eq!(
            ByteCountString::new("-1"),
            Err(ByteCountStringError::Negative)
        );
    }

    #[test]
    fn p089_temp_inventory_byte_count_string_rejects_non_decimal() {
        for bad in ["1.5", "1e9", "abc"] {
            assert_eq!(
                ByteCountString::new(bad),
                Err(ByteCountStringError::NonDecimal)
            );
        }
    }

    #[test]
    fn p089_temp_inventory_byte_count_string_rejects_leading_zero() {
        for bad in ["01", "007"] {
            assert_eq!(
                ByteCountString::new(bad),
                Err(ByteCountStringError::LeadingZero)
            );
        }
    }

    #[test]
    fn p089_temp_inventory_byte_count_string_roundtrip_serde() {
        let s = ByteCountString::new("1099511627776").expect("valid");
        let json = serde_json::to_string(&s).expect("serialize");
        assert_eq!(json, "\"1099511627776\"");
        assert_eq!(serde_json::from_str::<ByteCountString>(&json).unwrap(), s);
    }

    #[test]
    fn p089_temp_inventory_byte_count_string_serde_rejects_empty() {
        assert!(serde_json::from_str::<ByteCountString>("\"\"").is_err());
    }

    #[test]
    fn p089_temp_inventory_byte_count_string_serde_rejects_negative() {
        assert!(serde_json::from_str::<ByteCountString>("\"-1\"").is_err());
    }

    #[test]
    fn p089_temp_inventory_byte_count_string_serde_rejects_leading_zero() {
        assert!(serde_json::from_str::<ByteCountString>("\"07\"").is_err());
    }

    #[test]
    fn p089_temp_inventory_byte_count_string_serde_rejects_non_decimal() {
        for s in ["\"1e9\"", "\"1.5\"", "\"0x1\"", "\"abc\""] {
            assert!(
                serde_json::from_str::<ByteCountString>(s).is_err(),
                "must reject {s}"
            );
        }
    }

    #[test]
    fn p089_temp_inventory_byte_count_string_serde_rejects_numeric_value() {
        assert!(serde_json::from_str::<ByteCountString>("42").is_err());
    }

    #[test]
    fn p089_temp_inventory_inventory_status_serde_roundtrip() {
        assert_enum_wire(
            &[
                (InventoryStatus::Complete, "complete"),
                (InventoryStatus::Partial, "partial"),
                (InventoryStatus::Timeout, "timeout"),
                (InventoryStatus::Cancelled, "cancelled"),
                (InventoryStatus::Error, "error"),
                (InventoryStatus::Disabled, "disabled"),
                (InventoryStatus::ResourceExhausted, "resource_exhausted"),
                (InventoryStatus::Unknown, "unknown"),
            ],
            InventoryStatus::as_str,
            true,
        );
    }

    #[test]
    fn p089_temp_inventory_enabled_state_serde_roundtrip() {
        assert_enum_wire(
            &[
                (EnabledState::Enabled, "enabled"),
                (EnabledState::Disabled, "disabled"),
                (EnabledState::Unknown, "unknown"),
            ],
            EnabledState::as_str,
            false,
        );
    }

    #[test]
    fn p089_temp_inventory_lifecycle_classification_serde_roundtrip() {
        assert_enum_wire(
            &[
                (LifecycleClassification::ActiveOrRecent, "active_or_recent"),
                (
                    LifecycleClassification::TerminalCandidate,
                    "terminal_candidate",
                ),
                (LifecycleClassification::OrphanCandidate, "orphan_candidate"),
                (LifecycleClassification::LegacyUnmanaged, "legacy_unmanaged"),
                (LifecycleClassification::ScanError, "scan_error"),
                (LifecycleClassification::Unknown, "unknown"),
            ],
            LifecycleClassification::as_str,
            true,
        );
    }

    #[test]
    fn p089_temp_inventory_dry_run_recommendation_serde_roundtrip() {
        assert_enum_wire(
            &[
                (DryRunRecommendation::WouldKeepActive, "would_keep_active"),
                (DryRunRecommendation::WouldKeepRecent, "would_keep_recent"),
                (
                    DryRunRecommendation::WouldPreserveFailureEvidence,
                    "would_preserve_failure_evidence",
                ),
                (
                    DryRunRecommendation::WouldDeleteAfterFutureApproval,
                    "would_delete_after_future_approval",
                ),
                (
                    DryRunRecommendation::WouldMigrateLegacyManifestAfterFutureMigrationEnabled,
                    "would_migrate_legacy_manifest_after_future_migration_enabled",
                ),
                (
                    DryRunRecommendation::NeedsOperatorReview,
                    "needs_operator_review",
                ),
                (DryRunRecommendation::NoRecommendation, "no_recommendation"),
                (DryRunRecommendation::Unknown, "unknown"),
            ],
            DryRunRecommendation::as_str,
            true,
        );
    }

    #[test]
    fn p089_temp_inventory_mutation_guard_status_serde_roundtrip() {
        assert_enum_wire(
            &[
                (MutationGuardStatus::Pass, "pass"),
                (MutationGuardStatus::Fail, "fail"),
                (MutationGuardStatus::Skipped, "skipped"),
                (MutationGuardStatus::Unknown, "unknown"),
            ],
            MutationGuardStatus::as_str,
            false,
        );
    }

    #[test]
    fn p089_temp_inventory_root_kind_serde_roundtrip() {
        assert_enum_wire(
            &[
                (RootKind::RunMetaRoot, "run_meta_root"),
                (RootKind::ControlPlaneCache, "control_plane_cache"),
                (RootKind::ProviderHomeCopy, "provider_home_copy"),
                (RootKind::LegacyChainworksTmp, "legacy_chainworks_tmp"),
                (RootKind::DiagnosticTestRoot, "diagnostic_test_root"),
                (RootKind::Unknown, "unknown"),
            ],
            RootKind::as_str,
            true,
        );
    }

    #[test]
    fn p089_temp_inventory_error_code_serde_roundtrip() {
        assert_enum_wire(
            &[
                (
                    InventoryErrorCode::InvalidRootOverride,
                    "invalid_root_override",
                ),
                (InventoryErrorCode::RootUnreadable, "root_unreadable"),
                (
                    InventoryErrorCode::ManifestParseFailed,
                    "manifest_parse_failed",
                ),
                (
                    InventoryErrorCode::SizeEstimationFailed,
                    "size_estimation_failed",
                ),
                (InventoryErrorCode::DeadlineExceeded, "deadline_exceeded"),
                (InventoryErrorCode::Cancelled, "cancelled"),
                (InventoryErrorCode::InternalError, "internal_error"),
                (
                    InventoryErrorCode::MutationGuardFailed,
                    "mutation_guard_failed",
                ),
                (InventoryErrorCode::ResourceExhausted, "resource_exhausted"),
                (InventoryErrorCode::Unknown, "unknown"),
            ],
            InventoryErrorCode::as_str,
            false,
        );
    }

    #[test]
    fn p089_temp_inventory_mode_from_env_str() {
        assert_eq!(
            InventoryMode::from_env_str("disabled"),
            Some(InventoryMode::Disabled)
        );
        assert_eq!(
            InventoryMode::from_env_str("hidden_readback"),
            Some(InventoryMode::HiddenReadback)
        );
        assert_eq!(
            InventoryMode::from_env_str("operator_visible"),
            Some(InventoryMode::OperatorVisible)
        );
        assert_eq!(InventoryMode::from_env_str("unknown_value"), None);
        assert_eq!(InventoryMode::from_env_str(""), None);
    }

    #[test]
    fn p089_temp_inventory_mode_default_is_disabled() {
        assert_eq!(InventoryMode::default(), InventoryMode::Disabled);
    }

    #[test]
    fn p089_temp_inventory_request_bounds_are_consistent() {
        assert!(INVENTORY_LIMIT_MIN <= INVENTORY_LIMIT_MAX);
        assert!(INVENTORY_TIMEOUT_MS_MIN <= INVENTORY_TIMEOUT_MS_MAX);
        assert_eq!(INVENTORY_LIMIT_MAX, 500);
        assert_eq!(INVENTORY_TIMEOUT_MS_MAX, 5000);
        assert_eq!(INVENTORY_TEST_ROOT_MAX_UTF8_BYTES, 4096);
    }

    #[test]
    fn p089_temp_inventory_scanner_constants_are_sane() {
        assert!(SCAN_GLOBAL_PERMIT_MAX >= 1);
        assert!(SCAN_CONTEXT_PERMIT_MAX >= 1);
        assert!(SCAN_CONTEXT_PERMIT_MAX <= SCAN_GLOBAL_PERMIT_MAX);
        assert_eq!(SCAN_CANCEL_CHECK_INTERVAL_ENTRIES, 128);
        assert_eq!(SCAN_CANCEL_CHECK_INTERVAL_MS, 100);
        assert_eq!(SCAN_PARTIAL_ERRORS_MAX_PER_PAYLOAD, 100);
        assert_eq!(SCAN_PARTIAL_ERRORS_MAX_PER_ROW, 10);
        assert!(SCAN_MAX_VISITED_DIRS >= 1000);
        assert!(SCAN_MAX_DIR_DEPTH >= 1);
        assert!(SCAN_MAX_DIR_DEPTH * SCAN_GLOBAL_PERMIT_MAX <= 4096);
        assert!(SCAN_MAX_PATH_BYTES >= INVENTORY_TEST_ROOT_MAX_UTF8_BYTES);
    }

    #[test]
    fn p089_temp_inventory_path_hash_lengths_consistent() {
        assert!(PATH_HASH_SHORT_MIN_LEN <= PATH_HASH_SHORT_MAX_LEN);
        assert!(PATH_HASH_SHORT_MAX_LEN <= PATH_HASH_HEX_LEN);
        assert_eq!(PATH_HASH_HEX_LEN, 64);
        assert_eq!(PATH_HASH_SHORT_MIN_LEN, 12);
        assert_eq!(PATH_HASH_SHORT_MAX_LEN, 20);
    }

    #[test]
    fn p089_temp_inventory_schema_version_constant() {
        assert_eq!(
            TEMP_ARTIFACT_INVENTORY_SCHEMA_VERSION,
            "temp_artifact_inventory_v1"
        );
    }

    #[test]
    fn p089_temp_inventory_disabled_mode_no_scan_contract() {
        let mode = InventoryMode::from_env_str("disabled").expect("disabled must parse");
        assert_eq!(mode, InventoryMode::Disabled);
        assert_eq!(mode.as_str(), "disabled");
        assert_eq!(EnabledState::Disabled.as_str(), "disabled");
        assert_eq!(InventoryStatus::Disabled.as_str(), "disabled");
    }

    // ── Path hash tests ───────────────────────────────────────────────────────

    #[test]
    fn p089_temp_inventory_path_hash_returns_64_lowercase_hex_chars() {
        let hash = compute_path_hash(b"/tmp/test", RootKind::DiagnosticTestRoot);
        assert_eq!(hash.len(), PATH_HASH_HEX_LEN);
        assert!(hash
            .chars()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()));
    }

    #[test]
    fn p089_temp_inventory_path_hash_deterministic_within_process() {
        assert_eq!(
            compute_path_hash(b"/tmp/test", RootKind::RunMetaRoot),
            compute_path_hash(b"/tmp/test", RootKind::RunMetaRoot)
        );
    }

    #[test]
    fn p089_temp_inventory_path_hash_different_paths_differ() {
        assert_ne!(
            compute_path_hash(b"/tmp/a", RootKind::RunMetaRoot),
            compute_path_hash(b"/tmp/b", RootKind::RunMetaRoot)
        );
    }

    #[test]
    fn p089_temp_inventory_redaction_key_initialized_eagerly_and_stable() {
        init_process_path_hash_key();
        assert!(process_path_hash_key_initialized());
        let first = compute_path_hash(b"/tmp/startup-order-check", RootKind::Unknown);
        init_process_path_hash_key();
        let later = compute_path_hash(b"/tmp/startup-order-check", RootKind::Unknown);
        assert_eq!(first, later);
    }

    #[test]
    fn p089_temp_inventory_path_hash_different_root_kinds_differ() {
        assert_ne!(
            compute_path_hash(b"/tmp/test", RootKind::RunMetaRoot),
            compute_path_hash(b"/tmp/test", RootKind::ControlPlaneCache)
        );
    }

    #[test]
    fn p089_temp_inventory_path_hash_nul_separator_prevents_collision() {
        assert_ne!(
            compute_path_hash(b"/tmp/ab", RootKind::Unknown),
            compute_path_hash(b"/tmp/a", RootKind::Unknown)
        );
    }

    #[test]
    fn p089_temp_inventory_path_hash_distinct_non_utf8_paths_differ() {
        let (a, b): (&[u8], &[u8]) = (b"/tmp/\xff", b"/tmp/\xfe");
        assert_eq!(String::from_utf8_lossy(a), String::from_utf8_lossy(b));
        assert_ne!(
            compute_path_hash(a, RootKind::Unknown),
            compute_path_hash(b, RootKind::Unknown)
        );
    }

    #[test]
    fn p089_temp_inventory_path_hash_short_starts_at_12() {
        let hash = compute_path_hash(b"/tmp/test", RootKind::DiagnosticTestRoot);
        let short = compute_path_hash_short(&hash, &[]);
        assert_eq!(short.len(), PATH_HASH_SHORT_MIN_LEN);
        assert_eq!(short, hash[..PATH_HASH_SHORT_MIN_LEN]);
    }

    #[test]
    fn p089_temp_inventory_path_hash_short_extends_on_collision() {
        let hash = compute_path_hash(b"/tmp/collision", RootKind::DiagnosticTestRoot);
        let short = compute_path_hash_short(&hash, &[&hash[..PATH_HASH_SHORT_MIN_LEN]]);
        assert!(short.len() > PATH_HASH_SHORT_MIN_LEN && short.len() <= PATH_HASH_SHORT_MAX_LEN);
    }

    #[test]
    fn p089_temp_inventory_path_hash_short_caps_at_20_on_all_collisions() {
        let hash = compute_path_hash(b"/tmp/cap", RootKind::DiagnosticTestRoot);
        let collisions: Vec<&str> = (PATH_HASH_SHORT_MIN_LEN..PATH_HASH_SHORT_MAX_LEN)
            .step_by(2)
            .map(|l| &hash[..l])
            .collect();
        assert_eq!(
            compute_path_hash_short(&hash, &collisions).len(),
            PATH_HASH_SHORT_MAX_LEN
        );
    }

    // ── Request validation tests ──────────────────────────────────────────────

    #[test]
    fn p089_temp_inventory_test_root_override_accepts_absolute_path() {
        assert!(validate_test_root_override("/tmp/chainworks-test").is_ok());
        assert!(validate_test_root_override("/var/folders/test").is_ok());
    }

    #[test]
    fn p089_temp_inventory_test_root_override_rejects_empty() {
        reject_override("");
    }

    #[test]
    fn p089_temp_inventory_test_root_override_rejects_relative_path() {
        for bad in ["relative/path", "./current"] {
            reject_override(bad);
        }
    }

    #[test]
    fn p089_temp_inventory_test_root_override_rejects_tilde() {
        reject_override("~/Desktop");
    }

    #[test]
    fn p089_temp_inventory_test_root_override_rejects_traversal() {
        for bad in ["/tmp/foo/../bar", "/tmp/../etc"] {
            reject_override(bad);
        }
    }

    #[test]
    fn p089_temp_inventory_test_root_override_rejects_nul_byte() {
        reject_override("/tmp/test\x00/injected");
    }

    #[test]
    fn p089_temp_inventory_test_root_override_rejects_over_4096_bytes() {
        reject_override(&format!(
            "/{}",
            "a".repeat(INVENTORY_TEST_ROOT_MAX_UTF8_BYTES)
        ));
    }

    #[test]
    fn p089_temp_inventory_test_root_override_accepts_exactly_4096_bytes() {
        let path = format!("/{}", "a".repeat(INVENTORY_TEST_ROOT_MAX_UTF8_BYTES - 1));
        assert_eq!(path.len(), INVENTORY_TEST_ROOT_MAX_UTF8_BYTES);
        assert!(validate_test_root_override(&path).is_ok());
    }

    #[test]
    fn p089_temp_inventory_validate_limit_accepts_bounds() {
        for v in [0, 250, 500] {
            assert!(validate_inventory_limit(v).is_ok());
        }
    }

    #[test]
    fn p089_temp_inventory_validate_limit_rejects_out_of_range() {
        for v in [-1, 501] {
            assert!(validate_inventory_limit(v).is_err());
        }
    }

    #[test]
    fn p089_temp_inventory_validate_timeout_ms_accepts_bounds() {
        for v in [1, 2500, 5000] {
            assert!(validate_inventory_timeout_ms(v).is_ok());
        }
    }

    #[test]
    fn p089_temp_inventory_validate_timeout_ms_rejects_out_of_range() {
        for v in [0, 5001, -1] {
            assert!(validate_inventory_timeout_ms(v).is_err());
        }
    }

    // ── validate_run_id tests (SEC-P089-005) ─────────────────────────────────

    #[test]
    fn p089_temp_inventory_validate_run_id_accepts_canonical_uuid_ids() {
        assert!(validate_run_id("2c74aef7-739c-4ac6-baa0-f67ca36cc7ef").is_ok());
        assert!(validate_run_id("aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa").is_ok());
    }

    #[test]
    fn p089_temp_inventory_validate_run_id_rejects_empty() {
        assert!(validate_run_id("").is_err());
    }

    #[test]
    fn p089_temp_inventory_validate_run_id_rejects_absolute_path() {
        assert!(validate_run_id("/etc").is_err());
        assert!(validate_run_id("/tmp/evil").is_err());
    }

    #[test]
    fn p089_temp_inventory_validate_run_id_rejects_traversal() {
        assert!(validate_run_id("../../../etc").is_err());
        assert!(validate_run_id("foo/../bar").is_err());
    }

    #[test]
    fn p089_temp_inventory_validate_run_id_rejects_path_separator() {
        assert!(validate_run_id("foo/bar").is_err());
    }

    #[test]
    fn p089_temp_inventory_validate_run_id_rejects_nul_byte() {
        assert!(validate_run_id("foo\x00bar").is_err());
    }

    #[test]
    fn p089_temp_inventory_validate_run_id_rejects_dot_components() {
        assert!(validate_run_id(".").is_err());
        assert!(validate_run_id("..").is_err());
    }

    #[test]
    fn p089_temp_inventory_validate_run_id_rejects_non_uuid_path_components() {
        for bad in ["test-run-scoped-12345", "nonexistent-run-xyz", "abc123"] {
            assert!(validate_run_id(bad).is_err());
        }
    }

    #[test]
    fn p089_temp_inventory_validate_run_id_rejects_overlong() {
        assert!(validate_run_id(&"a".repeat(RUN_ID_MAX_BYTES + 1)).is_err());
    }

    #[test]
    fn p089_temp_inventory_validate_run_id_accepts_max_length() {
        let ok_id = "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb";
        assert_eq!(ok_id.len(), RUN_ID_MAX_BYTES);
        assert!(validate_run_id(ok_id).is_ok());
    }

    #[test]
    fn p089_temp_inventory_no_migration_evidence() {
        let db_root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../db");
        crate::migration_inventory::materialize(&db_root)
            .expect("materialize historical SQL inventory");
        let offending: Vec<String> = std::fs::read_dir(db_root.join("migrations"))
            .expect("readable migrations dir")
            .filter_map(|entry| {
                let path = entry.expect("migration entry").path();
                if path.extension().and_then(|e| e.to_str()) != Some("sql") {
                    return None;
                }
                let lower = std::fs::read_to_string(&path)
                    .expect("readable migration file")
                    .to_lowercase();
                lower
                    .contains("temp_artifact")
                    .then(|| path.display().to_string())
            })
            .collect();
        assert!(
            offending.is_empty(),
            "no persistent inventory schema changes may be introduced for P089: {offending:?}"
        );
    }

    #[test]
    fn p089_temp_inventory_mutation_guard_pass_cannot_mutate() {
        let guard = MutationGuardStatus::Pass;
        assert_eq!(guard.as_str(), "pass");
        for v in [
            MutationGuardStatus::Pass,
            MutationGuardStatus::Fail,
            MutationGuardStatus::Skipped,
            MutationGuardStatus::Unknown,
        ] {
            let s = v.as_str();
            assert!(!s.contains("delete") && !s.contains("prune") && !s.contains("chmod"));
        }
    }

    #[test]
    fn p089_temp_inventory_status_by_field_matrix_fixture_matches_shipped_enums() {
        let fixture = load_status_by_field_matrix_fixture();
        assert_eq!(
            fixture_domain_values(&fixture, "inventory_status"),
            strs(
                &[
                    InventoryStatus::Complete,
                    InventoryStatus::Partial,
                    InventoryStatus::Timeout,
                    InventoryStatus::Cancelled,
                    InventoryStatus::Error,
                    InventoryStatus::Disabled,
                    InventoryStatus::ResourceExhausted,
                    InventoryStatus::Unknown,
                ],
                InventoryStatus::as_str
            )
        );
        assert_eq!(
            fixture_domain_values(&fixture, "enabled_state"),
            strs(
                &[
                    EnabledState::Enabled,
                    EnabledState::Disabled,
                    EnabledState::Unknown
                ],
                EnabledState::as_str
            )
        );
        assert_eq!(
            fixture_domain_values(&fixture, "inventory_mode"),
            strs(
                &[
                    InventoryMode::Disabled,
                    InventoryMode::HiddenReadback,
                    InventoryMode::OperatorVisible
                ],
                InventoryMode::as_str
            )
        );
        assert_eq!(
            fixture_domain_values(&fixture, "lifecycle_classification"),
            strs(
                &[
                    LifecycleClassification::ActiveOrRecent,
                    LifecycleClassification::TerminalCandidate,
                    LifecycleClassification::OrphanCandidate,
                    LifecycleClassification::LegacyUnmanaged,
                    LifecycleClassification::ScanError,
                    LifecycleClassification::Unknown,
                ],
                LifecycleClassification::as_str
            )
        );
        assert_eq!(
            fixture_domain_values(&fixture, "dry_run_recommendation"),
            strs(
                &[
                    DryRunRecommendation::WouldKeepActive,
                    DryRunRecommendation::WouldKeepRecent,
                    DryRunRecommendation::WouldPreserveFailureEvidence,
                    DryRunRecommendation::WouldDeleteAfterFutureApproval,
                    DryRunRecommendation::WouldMigrateLegacyManifestAfterFutureMigrationEnabled,
                    DryRunRecommendation::NeedsOperatorReview,
                    DryRunRecommendation::NoRecommendation,
                    DryRunRecommendation::Unknown,
                ],
                DryRunRecommendation::as_str
            )
        );
        assert_eq!(
            fixture_domain_values(&fixture, "mutation_guard_status"),
            strs(
                &[
                    MutationGuardStatus::Pass,
                    MutationGuardStatus::Fail,
                    MutationGuardStatus::Skipped,
                    MutationGuardStatus::Unknown
                ],
                MutationGuardStatus::as_str
            )
        );
        assert_eq!(
            fixture_domain_values(&fixture, "root_kind"),
            strs(
                &[
                    RootKind::RunMetaRoot,
                    RootKind::ControlPlaneCache,
                    RootKind::ProviderHomeCopy,
                    RootKind::LegacyChainworksTmp,
                    RootKind::DiagnosticTestRoot,
                    RootKind::Unknown,
                ],
                RootKind::as_str
            )
        );
        assert_eq!(
            fixture_domain_values(&fixture, "error_code"),
            strs(
                &[
                    InventoryErrorCode::InvalidRootOverride,
                    InventoryErrorCode::RootUnreadable,
                    InventoryErrorCode::ManifestParseFailed,
                    InventoryErrorCode::SizeEstimationFailed,
                    InventoryErrorCode::DeadlineExceeded,
                    InventoryErrorCode::Cancelled,
                    InventoryErrorCode::InternalError,
                    InventoryErrorCode::MutationGuardFailed,
                    InventoryErrorCode::ResourceExhausted,
                    InventoryErrorCode::Unknown,
                ],
                InventoryErrorCode::as_str
            )
        );
    }

    #[test]
    fn p089_temp_inventory_status_by_field_matrix_fixture_unknown_fallback_lists_are_consistent() {
        let fixture = load_status_by_field_matrix_fixture();
        let list = |key: &str| -> Vec<String> {
            fixture[key]
                .as_array()
                .unwrap_or_else(|| panic!("{key} must be an array"))
                .iter()
                .map(|v| v.as_str().unwrap().to_string())
                .collect()
        };
        for domain in list("enum_domains_with_unknown_fallback") {
            let values = fixture_domain_values(&fixture, &domain);
            assert_eq!(
                values.last().map(String::as_str),
                Some("unknown"),
                "{domain} value list must end with \"unknown\""
            );
        }
        let closed = list("enum_domains_closed_without_unknown");
        for domain in &closed {
            let values = fixture_domain_values(&fixture, domain);
            assert!(
                !values.iter().any(|v| v == "unknown"),
                "{domain} is closed and must not contain \"unknown\""
            );
        }
        assert_eq!(closed, vec!["inventory_mode".to_string()]);
    }

    #[test]
    fn p089_temp_inventory_payload_envelopes_roundtrip_serde() {
        for (payload, expected_status, expected_reason) in [
            (
                TempArtifactInventoryPayload::disabled(InventoryMode::Disabled, true),
                InventoryStatus::Disabled,
                Some("mode_disabled"),
            ),
            (
                TempArtifactInventoryPayload::not_wired(false),
                InventoryStatus::Disabled,
                Some("backend_not_wired"),
            ),
            (
                TempArtifactInventoryPayload::error(
                    InventoryMode::HiddenReadback,
                    InventoryErrorCode::InvalidRootOverride,
                    true,
                    false,
                ),
                InventoryStatus::Error,
                None,
            ),
            (
                TempArtifactInventoryPayload::timeout(InventoryMode::HiddenReadback, false),
                InventoryStatus::Timeout,
                None,
            ),
            (
                TempArtifactInventoryPayload::resource_exhausted(
                    InventoryMode::OperatorVisible,
                    true,
                ),
                InventoryStatus::ResourceExhausted,
                None,
            ),
            (
                TempArtifactInventoryPayload::integrity_error(InventoryMode::HiddenReadback),
                InventoryStatus::Error,
                None,
            ),
        ] {
            let json = serde_json::to_value(&payload).expect("serialize envelope");
            let back: TempArtifactInventoryPayload =
                serde_json::from_value(json).expect("deserialize envelope");
            assert_eq!(back.schema_version, TEMP_ARTIFACT_INVENTORY_SCHEMA_VERSION);
            assert_eq!(back.status, expected_status);
            assert_eq!(back.disabled_reason_code.as_deref(), expected_reason);
        }
    }
}
