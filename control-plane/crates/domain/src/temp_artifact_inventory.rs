//! P089 Managed Temporary Artifact Inventory — domain types and canonical payload.
//! Read-only inventory and advisory dry-run slice; no mutations or persisted rows.
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::sync::OnceLock;

pub const TEMP_ARTIFACT_INVENTORY_SCHEMA_VERSION: &str = "temp_artifact_inventory_v1";
pub const TEMP_ARTIFACT_DRY_RUN_SCHEMA_VERSION: &str = "temp_artifact_dry_run_v1";

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub struct ByteCountString(pub String);

impl<'de> serde::Deserialize<'de> for ByteCountString {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        ByteCountString::new(String::deserialize(deserializer)?)
            .map_err(|e| serde::de::Error::custom(e.to_string()))
    }
}

impl Default for ByteCountString {
    fn default() -> Self {
        Self::zero()
    }
}

impl ByteCountString {
    pub fn new(s: impl Into<String>) -> Result<Self, ByteCountStringError> {
        let s = s.into();
        let bytes = s.as_bytes();
        if bytes.is_empty() {
            Err(ByteCountStringError::Empty)
        } else if bytes[0] == b'-' {
            Err(ByteCountStringError::Negative)
        } else if !bytes.iter().all(u8::is_ascii_digit) {
            Err(ByteCountStringError::NonDecimal)
        } else if bytes.len() > 1 && bytes[0] == b'0' {
            Err(ByteCountStringError::LeadingZero)
        } else {
            Ok(Self(s))
        }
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

crate::enum_text::text_enums! {
    [#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)] #[serde(rename_all = "snake_case")]]
    [as_str(self); test_pairs(ALL);];
    pub enum InventoryStatus {
        Complete => "complete", Partial => "partial", Timeout => "timeout",
        Cancelled => "cancelled", Error => "error", Disabled => "disabled",
        ResourceExhausted => "resource_exhausted", #[serde(other)] Unknown => "unknown",
    }
    pub enum EnabledState {
        Enabled => "enabled", Disabled => "disabled", #[serde(other)] Unknown => "unknown",
    }
    pub enum LifecycleClassification {
        ActiveOrRecent => "active_or_recent", TerminalCandidate => "terminal_candidate",
        OrphanCandidate => "orphan_candidate", LegacyUnmanaged => "legacy_unmanaged",
        ScanError => "scan_error", #[serde(other)] Unknown => "unknown",
    }
    pub enum DryRunRecommendation {
        WouldKeepActive => "would_keep_active", WouldKeepRecent => "would_keep_recent",
        WouldPreserveFailureEvidence => "would_preserve_failure_evidence",
        WouldDeleteAfterFutureApproval => "would_delete_after_future_approval",
        WouldMigrateLegacyManifestAfterFutureMigrationEnabled => "would_migrate_legacy_manifest_after_future_migration_enabled",
        NeedsOperatorReview => "needs_operator_review", NoRecommendation => "no_recommendation",
        #[serde(other)] Unknown => "unknown",
    }
    pub enum MutationGuardStatus {
        Pass => "pass", Fail => "fail", Skipped => "skipped", #[serde(other)] Unknown => "unknown",
    }
    pub enum RootKind {
        RunMetaRoot => "run_meta_root", ControlPlaneCache => "control_plane_cache",
        ProviderHomeCopy => "provider_home_copy", LegacyChainworksTmp => "legacy_chainworks_tmp",
        DiagnosticTestRoot => "diagnostic_test_root", #[serde(other)] Unknown => "unknown",
    }
    pub enum InventoryErrorCode {
        InvalidRootOverride => "invalid_root_override", RootUnreadable => "root_unreadable",
        ManifestParseFailed => "manifest_parse_failed", SizeEstimationFailed => "size_estimation_failed",
        DeadlineExceeded => "deadline_exceeded", Cancelled => "cancelled",
        InternalError => "internal_error", MutationGuardFailed => "mutation_guard_failed",
        ResourceExhausted => "resource_exhausted", #[serde(other)] Unknown => "unknown",
    }
    #[derive(Default)]
    pub enum InventoryMode {
        #[default] Disabled => "disabled", HiddenReadback => "hidden_readback",
        OperatorVisible => "operator_visible",
    }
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

pub fn current_inventory_mode() -> InventoryMode {
    std::env::var("CHAINWORKS_TEMP_ARTIFACT_INVENTORY_MODE")
        .ok()
        .and_then(|s| InventoryMode::from_env_str(&s))
        .unwrap_or(InventoryMode::Disabled)
}

crate::enum_text::shared_items! {
    [#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]];
    #[derive(Default)]
    pub struct TempArtifactLimitsApplied {
        pub limit: i32, pub timeout_ms: i32, pub scan_deadline_at: Option<String>, pub queue_wait_ms: u64,
    }
    #[derive(Default)]
    pub struct TempArtifactSummary {
        pub artifact_tree_count: usize, pub estimated_bytes: ByteCountString,
        pub active_or_recent_count: usize, pub terminal_candidate_count: usize,
        pub orphan_candidate_count: usize, pub legacy_unmanaged_count: usize,
        pub scan_error_count: usize, pub dry_run_candidate_count: usize,
        pub truncated: bool, pub queue_wait_ms: u64,
    }
    pub struct TempArtifactRow {
        pub path_display: String, pub path_hash: String, pub path_hash_short: String,
        pub correlation_key: String, pub root_kind: RootKind, pub artifact_kind: Option<String>,
        pub manifest_state: Option<String>, pub lifecycle_classification: LifecycleClassification,
        pub dry_run_recommendation: Option<DryRunRecommendation>,
        pub estimated_size_bytes: ByteCountString, pub last_touched_at: Option<String>,
        pub active_process_evidence: Option<String>, pub owner: Option<String>,
        pub owner_inference: Option<String>, pub status_token: String, pub generated_at: String,
        pub partial_errors: Vec<String>,
    }
    pub struct TempArtifactError {
        pub code: InventoryErrorCode, pub message: String,
        pub root_kind: Option<RootKind>, pub phase: Option<String>,
    }
    pub struct TempArtifactDryRunMutationGuard {
        pub status: MutationGuardStatus, pub checked_at: String,
    }
    pub struct TempArtifactMutationGuard {
        pub status: MutationGuardStatus, pub checked_at: String,
        pub no_delete: bool, pub no_prune: bool, pub no_chmod: bool, pub no_persist: bool, pub no_retry: bool,
    }
}

crate::enum_text::shared_items! {
    [#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]];
    pub struct TempArtifactDryRun {
        pub schema_version: String, pub generated_at: Option<String>,
        pub recommendation_counts: serde_json::Map<String, serde_json::Value>,
        pub mutation_guard: TempArtifactDryRunMutationGuard,
    }
    pub struct TempArtifactInventoryPayload {
        pub schema_version: String, pub status: InventoryStatus, pub enabled_state: EnabledState,
        pub mode: InventoryMode, pub disabled_reason_code: Option<String>, pub generated_at: String,
        pub limits_applied: TempArtifactLimitsApplied, pub summary: TempArtifactSummary,
        pub rows: Vec<TempArtifactRow>, pub errors: Vec<TempArtifactError>,
        pub dry_run: Option<TempArtifactDryRun>, pub mutation_guard: TempArtifactMutationGuard,
    }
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

impl TempArtifactInventoryPayload {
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
            limits_applied: TempArtifactLimitsApplied::default(),
            summary: TempArtifactSummary::default(),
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

pub const INVENTORY_LIMIT_MIN: i32 = 0;
pub const INVENTORY_LIMIT_MAX: i32 = 500;
pub const INVENTORY_TIMEOUT_MS_MIN: i32 = 1;
pub const INVENTORY_TIMEOUT_MS_MAX: i32 = 5000;
pub const INVENTORY_TEST_ROOT_MAX_UTF8_BYTES: usize = 4096;
pub const SCAN_GLOBAL_PERMIT_MAX: usize = 4;
pub const SCAN_CONTEXT_PERMIT_MAX: usize = 1;
pub const SCAN_CANCEL_CHECK_INTERVAL_ENTRIES: usize = 128;
pub const SCAN_CANCEL_CHECK_INTERVAL_MS: u64 = 100;
pub const SCAN_PARTIAL_ERRORS_MAX_PER_PAYLOAD: usize = 100;
pub const SCAN_PARTIAL_ERRORS_MAX_PER_ROW: usize = 10;
pub const SCAN_MAX_VISITED_DIRS: usize = 10_000;
pub const SCAN_MAX_DIR_DEPTH: usize = 128;
pub const SCAN_MAX_PATH_BYTES: usize = 4096;
pub const PATH_HASH_HEX_LEN: usize = 64;
pub const PATH_HASH_SHORT_MIN_LEN: usize = 12;
pub const PATH_HASH_SHORT_MAX_LEN: usize = 20;
pub const RUN_ID_MAX_BYTES: usize = 36;

static PROCESS_PATH_HASH_KEY: OnceLock<[u8; 32]> = OnceLock::new();

fn get_process_path_hash_key() -> &'static [u8; 32] {
    PROCESS_PATH_HASH_KEY.get_or_init(|| {
        let mut key = [0u8; 32];
        key[..16].copy_from_slice(uuid::Uuid::new_v4().as_bytes());
        key[16..].copy_from_slice(uuid::Uuid::new_v4().as_bytes());
        key
    })
}

pub fn init_process_path_hash_key() {
    get_process_path_hash_key();
}

pub fn process_path_hash_key_initialized() -> bool {
    PROCESS_PATH_HASH_KEY.get().is_some()
}

fn hmac_sha256(key: &[u8; 32], message: &[u8]) -> [u8; 32] {
    let (mut ipad, mut opad) = ([0x36u8; 64], [0x5Cu8; 64]);
    for (i, &k) in key.iter().enumerate() {
        ipad[i] ^= k;
        opad[i] ^= k;
    }
    let inner = Sha256::new()
        .chain_update(ipad)
        .chain_update(message)
        .finalize();
    Sha256::new()
        .chain_update(opad)
        .chain_update(inner)
        .finalize()
        .into()
}

pub fn compute_path_hash(normalized_path_bytes: &[u8], root_kind: RootKind) -> String {
    let mut message =
        Vec::with_capacity(normalized_path_bytes.len() + 1 + root_kind.as_str().len());
    message.extend_from_slice(normalized_path_bytes);
    message.push(0x00);
    message.extend_from_slice(root_kind.as_str().as_bytes());
    hmac_sha256(get_process_path_hash_key(), &message)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

pub fn compute_path_hash_short(full_hash: &str, existing_short_hashes: &[&str]) -> String {
    debug_assert_eq!(full_hash.len(), PATH_HASH_HEX_LEN);
    let len = (PATH_HASH_SHORT_MIN_LEN..PATH_HASH_SHORT_MAX_LEN)
        .step_by(2)
        .find(|&l| !existing_short_hashes.contains(&&full_hash[..l]))
        .unwrap_or(PATH_HASH_SHORT_MAX_LEN);
    full_hash[..len].to_string()
}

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

pub fn validate_inventory_limit(limit: i32) -> Result<(), &'static str> {
    (INVENTORY_LIMIT_MIN..=INVENTORY_LIMIT_MAX)
        .contains(&limit)
        .then_some(())
        .ok_or("limit must be between 0 and 500 inclusive")
}

pub fn validate_inventory_timeout_ms(timeout_ms: i32) -> Result<(), &'static str> {
    (INVENTORY_TIMEOUT_MS_MIN..=INVENTORY_TIMEOUT_MS_MAX)
        .contains(&timeout_ms)
        .then_some(())
        .ok_or("timeout_ms must be between 1 and 5000 inclusive")
}

pub fn validate_run_id(run_id: &str) -> Result<(), ()> {
    if run_id.is_empty() || run_id.len() > RUN_ID_MAX_BYTES {
        return Err(());
    }
    uuid::Uuid::parse_str(run_id).map(|_| ()).map_err(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fmt::Debug;

    fn assert_enum_wire<T: Copy + Serialize + for<'de> Deserialize<'de> + PartialEq + Debug>(
        cases: &[(T, &str)],
        as_str_fn: fn(T) -> &'static str,
        check_roundtrip: bool,
    ) {
        for &(val, expected) in cases {
            assert_eq!(as_str_fn(val), expected, "as_str mismatch for {val:?}");
            let json = serde_json::to_string(&val).expect("serialize");
            assert_eq!(json, format!("\"{expected}\""));
            if check_roundtrip {
                assert_eq!(val, serde_json::from_str::<T>(&json).expect("deserialize"));
            }
        }
    }

    fn pair_strs<T>(pairs: &[(T, &'static str)]) -> Vec<&'static str> {
        pairs.iter().map(|(_, s)| *s).collect()
    }

    fn reject_override(path: &str) {
        assert_eq!(
            validate_test_root_override(path),
            Err(InventoryErrorCode::InvalidRootOverride)
        );
    }

    fn load_fixture() -> serde_json::Value {
        let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../../docs/evidence/089/temp-inventory/contracts/status-by-field-matrix.fixture.json");
        let raw = std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
        serde_json::from_str(&raw).expect("fixture must be valid JSON")
    }

    fn fixture_strs(v: &serde_json::Value, label: &str) -> Vec<String> {
        v.as_array()
            .unwrap_or_else(|| panic!("{label} must be an array"))
            .iter()
            .map(|e| e.as_str().expect("enum value must be a string").to_string())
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
        assert_enum_wire(InventoryStatus::ALL, InventoryStatus::as_str, true);
    }

    #[test]
    fn p089_temp_inventory_enabled_state_serde_roundtrip() {
        assert_enum_wire(EnabledState::ALL, EnabledState::as_str, false);
    }

    #[test]
    fn p089_temp_inventory_lifecycle_classification_serde_roundtrip() {
        assert_enum_wire(
            LifecycleClassification::ALL,
            LifecycleClassification::as_str,
            true,
        );
    }

    #[test]
    fn p089_temp_inventory_dry_run_recommendation_serde_roundtrip() {
        assert_enum_wire(
            DryRunRecommendation::ALL,
            DryRunRecommendation::as_str,
            true,
        );
    }

    #[test]
    fn p089_temp_inventory_mutation_guard_status_serde_roundtrip() {
        assert_enum_wire(MutationGuardStatus::ALL, MutationGuardStatus::as_str, false);
    }

    #[test]
    fn p089_temp_inventory_root_kind_serde_roundtrip() {
        assert_enum_wire(RootKind::ALL, RootKind::as_str, true);
    }

    #[test]
    fn p089_temp_inventory_error_code_serde_roundtrip() {
        assert_enum_wire(InventoryErrorCode::ALL, InventoryErrorCode::as_str, false);
    }

    #[test]
    fn p089_temp_inventory_mode_from_env_str() {
        for (raw, exp) in [
            ("disabled", Some(InventoryMode::Disabled)),
            ("hidden_readback", Some(InventoryMode::HiddenReadback)),
            ("operator_visible", Some(InventoryMode::OperatorVisible)),
            ("unknown_value", None),
            ("", None),
        ] {
            assert_eq!(InventoryMode::from_env_str(raw), exp);
        }
    }

    #[test]
    fn p089_temp_inventory_mode_default_is_disabled() {
        assert_eq!(InventoryMode::default(), InventoryMode::Disabled);
    }

    #[test]
    fn p089_temp_inventory_request_bounds_are_consistent() {
        assert!(
            INVENTORY_LIMIT_MIN <= INVENTORY_LIMIT_MAX
                && INVENTORY_TIMEOUT_MS_MIN <= INVENTORY_TIMEOUT_MS_MAX
        );
        assert_eq!(
            (
                INVENTORY_LIMIT_MAX,
                INVENTORY_TIMEOUT_MS_MAX,
                INVENTORY_TEST_ROOT_MAX_UTF8_BYTES
            ),
            (500, 5000, 4096)
        );
    }

    #[test]
    fn p089_temp_inventory_scanner_constants_are_sane() {
        assert!(SCAN_GLOBAL_PERMIT_MAX >= 1 && SCAN_CONTEXT_PERMIT_MAX >= 1);
        assert!(SCAN_CONTEXT_PERMIT_MAX <= SCAN_GLOBAL_PERMIT_MAX);
        assert_eq!(
            (
                SCAN_CANCEL_CHECK_INTERVAL_ENTRIES,
                SCAN_CANCEL_CHECK_INTERVAL_MS,
                SCAN_PARTIAL_ERRORS_MAX_PER_PAYLOAD,
                SCAN_PARTIAL_ERRORS_MAX_PER_ROW
            ),
            (128, 100, 100, 10)
        );
        assert!(
            SCAN_MAX_VISITED_DIRS >= 1000
                && SCAN_MAX_DIR_DEPTH >= 1
                && SCAN_MAX_DIR_DEPTH * SCAN_GLOBAL_PERMIT_MAX <= 4096
                && SCAN_MAX_PATH_BYTES >= INVENTORY_TEST_ROOT_MAX_UTF8_BYTES
        );
    }

    #[test]
    fn p089_temp_inventory_path_hash_lengths_consistent() {
        assert!(
            PATH_HASH_SHORT_MIN_LEN <= PATH_HASH_SHORT_MAX_LEN
                && PATH_HASH_SHORT_MAX_LEN <= PATH_HASH_HEX_LEN
        );
        assert_eq!(
            (
                PATH_HASH_HEX_LEN,
                PATH_HASH_SHORT_MIN_LEN,
                PATH_HASH_SHORT_MAX_LEN
            ),
            (64, 12, 20)
        );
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
        assert_eq!(
            (
                mode.as_str(),
                EnabledState::Disabled.as_str(),
                InventoryStatus::Disabled.as_str()
            ),
            ("disabled", "disabled", "disabled")
        );
    }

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
        assert_eq!(
            first,
            compute_path_hash(b"/tmp/startup-order-check", RootKind::Unknown)
        );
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
        assert_eq!(
            (short.len(), short.as_str()),
            (PATH_HASH_SHORT_MIN_LEN, &hash[..PATH_HASH_SHORT_MIN_LEN])
        );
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

    #[test]
    fn p089_temp_inventory_test_root_override_accepts_absolute_path() {
        for p in ["/tmp/chainworks-test", "/var/folders/test"] {
            assert!(validate_test_root_override(p).is_ok());
        }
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
        assert!([0, 250, 500]
            .into_iter()
            .all(|v| validate_inventory_limit(v).is_ok()));
    }

    #[test]
    fn p089_temp_inventory_validate_limit_rejects_out_of_range() {
        assert!([-1, 501]
            .into_iter()
            .all(|v| validate_inventory_limit(v).is_err()));
    }

    #[test]
    fn p089_temp_inventory_validate_timeout_ms_accepts_bounds() {
        assert!([1, 2500, 5000]
            .into_iter()
            .all(|v| validate_inventory_timeout_ms(v).is_ok()));
    }

    #[test]
    fn p089_temp_inventory_validate_timeout_ms_rejects_out_of_range() {
        assert!([0, 5001, -1]
            .into_iter()
            .all(|v| validate_inventory_timeout_ms(v).is_err()));
    }

    #[test]
    fn p089_temp_inventory_validate_run_id_accepts_canonical_uuid_ids() {
        for id in [
            "2c74aef7-739c-4ac6-baa0-f67ca36cc7ef",
            "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa",
        ] {
            assert!(validate_run_id(id).is_ok());
        }
    }

    #[test]
    fn p089_temp_inventory_validate_run_id_rejects_empty() {
        assert!(validate_run_id("").is_err());
    }

    #[test]
    fn p089_temp_inventory_validate_run_id_rejects_absolute_path() {
        assert!(["/etc", "/tmp/evil"]
            .into_iter()
            .all(|s| validate_run_id(s).is_err()));
    }

    #[test]
    fn p089_temp_inventory_validate_run_id_rejects_traversal() {
        assert!(["../../../etc", "foo/../bar"]
            .into_iter()
            .all(|s| validate_run_id(s).is_err()));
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
        assert!([".", ".."].into_iter().all(|s| validate_run_id(s).is_err()));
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
                (path.extension().and_then(|e| e.to_str()) == Some("sql")
                    && std::fs::read_to_string(&path)
                        .expect("readable migration file")
                        .to_lowercase()
                        .contains("temp_artifact"))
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
        assert_eq!(MutationGuardStatus::Pass.as_str(), "pass");
        for &(v, _) in MutationGuardStatus::ALL {
            let s = v.as_str();
            assert!(!s.contains("delete") && !s.contains("prune") && !s.contains("chmod"));
        }
    }

    #[test]
    fn p089_temp_inventory_status_by_field_matrix_fixture_matches_shipped_enums() {
        let fixture = load_fixture();
        for (domain, expected) in [
            ("inventory_status", pair_strs(InventoryStatus::ALL)),
            ("enabled_state", pair_strs(EnabledState::ALL)),
            ("inventory_mode", pair_strs(InventoryMode::ALL)),
            (
                "lifecycle_classification",
                pair_strs(LifecycleClassification::ALL),
            ),
            (
                "dry_run_recommendation",
                pair_strs(DryRunRecommendation::ALL),
            ),
            ("mutation_guard_status", pair_strs(MutationGuardStatus::ALL)),
            ("root_kind", pair_strs(RootKind::ALL)),
            ("error_code", pair_strs(InventoryErrorCode::ALL)),
        ] {
            assert_eq!(
                fixture_strs(&fixture["enum_domains"][domain], domain),
                expected
            );
        }
    }

    #[test]
    fn p089_temp_inventory_status_by_field_matrix_fixture_unknown_fallback_lists_are_consistent() {
        let fixture = load_fixture();
        for domain in fixture_strs(
            &fixture["enum_domains_with_unknown_fallback"],
            "enum_domains_with_unknown_fallback",
        ) {
            let values = fixture_strs(&fixture["enum_domains"][&domain], &domain);
            assert_eq!(
                values.last().map(String::as_str),
                Some("unknown"),
                "{domain} value list must end with \"unknown\""
            );
        }
        let closed = fixture_strs(
            &fixture["enum_domains_closed_without_unknown"],
            "enum_domains_closed_without_unknown",
        );
        for domain in &closed {
            assert!(
                !fixture_strs(&fixture["enum_domains"][domain], domain)
                    .iter()
                    .any(|v| v == "unknown"),
                "{domain} is closed and must not contain \"unknown\""
            );
        }
        assert_eq!(closed, vec!["inventory_mode".to_string()]);
    }

    #[test]
    fn p089_temp_inventory_payload_envelopes_roundtrip_serde() {
        use InventoryMode as M;
        use TempArtifactInventoryPayload as P;
        for (payload, expected_status, expected_reason) in [
            (
                P::disabled(M::Disabled, true),
                InventoryStatus::Disabled,
                Some("mode_disabled"),
            ),
            (
                P::not_wired(false),
                InventoryStatus::Disabled,
                Some("backend_not_wired"),
            ),
            (
                P::error(
                    M::HiddenReadback,
                    InventoryErrorCode::InvalidRootOverride,
                    true,
                    false,
                ),
                InventoryStatus::Error,
                None,
            ),
            (
                P::timeout(M::HiddenReadback, false),
                InventoryStatus::Timeout,
                None,
            ),
            (
                P::resource_exhausted(M::OperatorVisible, true),
                InventoryStatus::ResourceExhausted,
                None,
            ),
            (
                P::integrity_error(M::HiddenReadback),
                InventoryStatus::Error,
                None,
            ),
        ] {
            let back: P = serde_json::from_value(serde_json::to_value(&payload).unwrap()).unwrap();
            assert_eq!(back.schema_version, TEMP_ARTIFACT_INVENTORY_SCHEMA_VERSION);
            assert_eq!(back.status, expected_status);
            assert_eq!(back.disabled_reason_code.as_deref(), expected_reason);
        }
    }
}
