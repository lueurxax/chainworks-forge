use serde::{Deserialize, Serialize};

pub const TOOLCHAIN_DIAGNOSTICS_SCHEMA_VERSION: i64 = 1;
pub const TOOLCHAIN_SETUP_DEADLINE_MS: i64 = 2_000;
pub const TOOLCHAIN_XCODE_QUEUE_DEADLINE_MS: i64 = 300_000;

const CLEANUP_SURFACES: &[&str] = &[
    "startupRecoverySummary.toolchainCache",
    "toolchainCacheHousekeepingSummary",
];

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ToolchainMappingDiagnosticsV1 {
    pub version: i64,
    pub mapping_state: DiagMappingState,
    pub mapping_enabled: bool,
    #[serde(default)]
    pub mapping_families: Vec<String>,
    pub inactive_reason: Option<DiagInactiveReason>,
    pub policy_source: DiagPolicySource,
    pub policy_version: Option<i64>,
    pub provider_family: String,
    pub redaction_mode: DiagRedactionMode,
    pub setup: DiagSetupState,
    pub concurrency: DiagConcurrencyState,
    pub cleanup: DiagCleanupState,
    #[serde(default)]
    pub family_results: Vec<DiagFamilyResult>,
}

impl ToolchainMappingDiagnosticsV1 {
    fn base(
        mapping_state: DiagMappingState,
        mapping_enabled: bool,
        inactive_reason: Option<DiagInactiveReason>,
        policy_source: DiagPolicySource,
        policy_version: Option<i64>,
        provider_family: impl Into<String>,
    ) -> Self {
        Self {
            version: TOOLCHAIN_DIAGNOSTICS_SCHEMA_VERSION,
            mapping_state,
            mapping_enabled,
            mapping_families: vec![],
            inactive_reason,
            policy_source,
            policy_version,
            provider_family: provider_family.into(),
            redaction_mode: DiagRedactionMode::ToolchainHomeRelative,
            setup: DiagSetupState::not_evaluated(),
            concurrency: DiagConcurrencyState::not_applicable(),
            cleanup: DiagCleanupState::none(),
            family_results: vec![],
        }
    }

    pub fn legacy_row_unavailable() -> Self {
        Self {
            concurrency: DiagConcurrencyState::not_applicable_legacy(),
            ..Self::base(
                DiagMappingState::LegacyRowUnavailable,
                false,
                Some(DiagInactiveReason::LegacyRow),
                DiagPolicySource::SynthesizedLegacy,
                None,
                "unknown",
            )
        }
    }

    pub fn disabled_by_policy(provider_family: impl Into<String>, policy_version: i64) -> Self {
        Self::base(
            DiagMappingState::DisabledByPolicy,
            false,
            Some(DiagInactiveReason::PolicyDisabled),
            DiagPolicySource::RunplanSnapshot,
            Some(policy_version),
            provider_family,
        )
    }

    pub fn policy_absent(provider_family: impl Into<String>) -> Self {
        Self::base(
            DiagMappingState::PolicyAbsent,
            false,
            Some(DiagInactiveReason::PolicyAbsent),
            DiagPolicySource::RunplanSnapshot,
            None,
            provider_family,
        )
    }

    pub fn unsupported_family(provider_family: impl Into<String>) -> Self {
        Self::base(
            DiagMappingState::UnsupportedFamily,
            false,
            Some(DiagInactiveReason::UnsupportedFamily),
            DiagPolicySource::RunplanSnapshot,
            None,
            provider_family,
        )
    }

    pub fn setup_failed(
        provider_family: impl Into<String>,
        policy_version: i64,
        failure_kind: impl Into<String>,
        failure_reason: impl Into<String>,
    ) -> Self {
        Self {
            setup: DiagSetupState::failed(failure_kind, failure_reason),
            ..Self::base(
                DiagMappingState::SetupFailed,
                true,
                None,
                DiagPolicySource::RunplanSnapshot,
                Some(policy_version),
                provider_family,
            )
        }
    }

    pub fn queue_timeout(
        provider_family: impl Into<String>,
        policy_version: i64,
        wait_ms: i64,
        deadline_ms: i64,
    ) -> Self {
        Self {
            mapping_families: vec!["xcode".to_string()],
            concurrency: DiagConcurrencyState::queue_timeout(wait_ms, deadline_ms),
            ..Self::base(
                DiagMappingState::QueueTimeout,
                true,
                None,
                DiagPolicySource::RunplanSnapshot,
                Some(policy_version),
                provider_family,
            )
        }
    }

    pub fn to_json_string(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string(self)
    }

    pub fn from_json_or_legacy(json: Option<&str>) -> Self {
        json.and_then(|s| serde_json::from_str(s).ok())
            .unwrap_or_else(Self::legacy_row_unavailable)
    }

    pub fn has_valid_policy_source(&self) -> bool {
        matches!(
            self.policy_source,
            DiagPolicySource::RunplanSnapshot | DiagPolicySource::SynthesizedLegacy
        )
    }
}

crate::enum_text::impl_text_codec! {
    #[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum DiagMappingState {
        Active => "active",
        DisabledByPolicy => "disabled_by_policy",
        PolicyAbsent => "policy_absent",
        UnsupportedFamily => "unsupported_family",
        SetupFailed => "setup_failed",
        QueueTimeout => "queue_timeout",
        LegacyRowUnavailable => "legacy_row_unavailable",
    }
    as_str(self);
}

crate::enum_text::impl_text_codec! {
    #[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum DiagInactiveReason {
        PolicyDisabled => "policy_disabled",
        PolicyAbsent => "policy_absent",
        UnsupportedFamily => "unsupported_family",
        LegacyRow => "legacy_row",
    }
    as_str(self);
}

crate::enum_text::impl_text_codec! {
    /// DEC-003: policy_source is always runplan_snapshot or synthesized_legacy.
    /// Live agent_catalog is never an authoritative policy source.
    #[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum DiagPolicySource {
        RunplanSnapshot => "runplan_snapshot",
        SynthesizedLegacy => "synthesized_legacy",
    }
    as_str(self);
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiagRedactionMode {
    #[default]
    ToolchainHomeRelative,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DiagSetupState {
    pub deadline_ms: i64,
    pub duration_ms: Option<i64>,
    pub status: DiagSetupStatus,
    pub failure_kind: Option<String>,
    pub failure_reason: Option<String>,
}

impl DiagSetupState {
    fn new(
        status: DiagSetupStatus,
        duration_ms: Option<i64>,
        failure_kind: Option<String>,
        failure_reason: Option<String>,
    ) -> Self {
        Self {
            deadline_ms: TOOLCHAIN_SETUP_DEADLINE_MS,
            duration_ms,
            status,
            failure_kind,
            failure_reason,
        }
    }

    pub fn not_evaluated() -> Self {
        Self::new(DiagSetupStatus::NotEvaluated, None, None, None)
    }

    pub fn prepared(duration_ms: i64) -> Self {
        Self::new(DiagSetupStatus::Prepared, Some(duration_ms), None, None)
    }

    pub fn failed(failure_kind: impl Into<String>, failure_reason: impl Into<String>) -> Self {
        Self::new(
            DiagSetupStatus::Failed,
            None,
            Some(failure_kind.into()),
            Some(failure_reason.into()),
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiagSetupStatus {
    NotEvaluated,
    Prepared,
    Failed,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DiagConcurrencyState {
    pub mode: DiagConcurrencyMode,
    pub status: DiagConcurrencyStatus,
    pub wait_ms: Option<i64>,
    pub wait_deadline_ms: Option<i64>,
    pub lease_key_kind: Option<String>,
    pub diagnostic_note: Option<String>,
}

impl DiagConcurrencyState {
    fn not_applicable_with_note(note: Option<&str>) -> Self {
        Self {
            mode: DiagConcurrencyMode::None,
            status: DiagConcurrencyStatus::NotApplicable,
            wait_ms: None,
            wait_deadline_ms: None,
            lease_key_kind: None,
            diagnostic_note: note.map(str::to_string),
        }
    }

    fn serialized(
        status: DiagConcurrencyStatus,
        wait_ms: Option<i64>,
        wait_deadline_ms: i64,
        note: Option<&str>,
    ) -> Self {
        Self {
            mode: DiagConcurrencyMode::SerializedPerRun,
            status,
            wait_ms,
            wait_deadline_ms: Some(wait_deadline_ms),
            lease_key_kind: Some("run_id".to_string()),
            diagnostic_note: note.map(str::to_string),
        }
    }

    /// No concurrency context — used for non-Xcode families.
    pub fn not_applicable() -> Self {
        Self::not_applicable_with_note(None)
    }

    /// Legacy sentinel — historical row predates the diagnostics column.
    pub fn not_applicable_legacy() -> Self {
        Self::not_applicable_with_note(Some(
            "Historical row predates actual_toolchain_mapping_diagnostics_json.",
        ))
    }

    pub fn acquired_immediately(wait_ms: i64) -> Self {
        Self::serialized(
            DiagConcurrencyStatus::AcquiredImmediately,
            Some(wait_ms),
            TOOLCHAIN_XCODE_QUEUE_DEADLINE_MS,
            None,
        )
    }

    pub fn queued(wait_ms: i64, wait_deadline_ms: i64) -> Self {
        Self::serialized(
            DiagConcurrencyStatus::Queued,
            Some(wait_ms),
            wait_deadline_ms,
            Some("Queued behind same-run Xcode work; build time is reported separately."),
        )
    }

    pub fn queue_timeout(wait_ms: i64, deadline_ms: i64) -> Self {
        Self::serialized(
            DiagConcurrencyStatus::QueueTimeout,
            Some(wait_ms),
            deadline_ms,
            None,
        )
    }

    pub fn cancelled_before_acquire() -> Self {
        Self::serialized(
            DiagConcurrencyStatus::CancelledBeforeAcquire,
            None,
            TOOLCHAIN_XCODE_QUEUE_DEADLINE_MS,
            None,
        )
    }

    pub fn root_quarantined_before_reuse() -> Self {
        Self::serialized(
            DiagConcurrencyStatus::RootQuarantinedBeforeReuse,
            None,
            TOOLCHAIN_XCODE_QUEUE_DEADLINE_MS,
            Some(
                "Crash restart: existing root quarantined; fresh root created for this execution.",
            ),
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiagConcurrencyMode {
    None,
    SerializedPerRun,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiagConcurrencyStatus {
    NotApplicable,
    AcquiredImmediately,
    Queued,
    QueueTimeout,
    CancelledBeforeAcquire,
    RootQuarantinedBeforeReuse,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DiagCleanupState {
    pub owner: DiagCleanupOwner,
    pub plan: DiagCleanupPlan,
    #[serde(default)]
    pub aggregate_outcome_surfaces: Vec<String>,
}

impl DiagCleanupState {
    fn with_surfaces(owner: DiagCleanupOwner, plan: DiagCleanupPlan) -> Self {
        Self {
            owner,
            plan,
            aggregate_outcome_surfaces: CLEANUP_SURFACES.iter().map(|s| s.to_string()).collect(),
        }
    }

    pub fn none() -> Self {
        Self {
            owner: DiagCleanupOwner::None,
            plan: DiagCleanupPlan::None,
            aggregate_outcome_surfaces: vec![],
        }
    }

    pub fn delete_on_close() -> Self {
        Self::with_surfaces(
            DiagCleanupOwner::AcpSessionClose,
            DiagCleanupPlan::DeleteOnClose,
        )
    }

    pub fn defer_until_terminal_prune() -> Self {
        Self::with_surfaces(
            DiagCleanupOwner::GeneratedStateHousekeeping,
            DiagCleanupPlan::DeferUntilTerminalPrune,
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiagCleanupOwner {
    None,
    AcpSessionClose,
    StartupRecoverySweep,
    GeneratedStateHousekeeping,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiagCleanupPlan {
    None,
    DeleteOnClose,
    ReclaimAfterRestart,
    QuarantineThenRecreate,
    DeferUntilTerminalPrune,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DiagFamilyResult {
    pub family: String,
    pub effective_scope: Option<String>,
    pub requested_scope: Option<String>,
    pub scope_key_kind: Option<String>,
    pub path_mode: DiagPathMode,
    pub relative_root_suffix: String,
    #[serde(default)]
    pub created_directories: Vec<String>,
    #[serde(default)]
    pub unsupported_mappings: Vec<String>,
    #[serde(default)]
    pub validation_failures: Vec<String>,
    pub setup_failure_reason: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiagPathMode {
    Disabled,
    ArgumentsAndEnv,
    EnvironmentOnly,
    BestEffort,
}

#[cfg(test)]
mod tests {
    use super::*;
    use DiagInactiveReason as R;
    use DiagMappingState as S;
    use DiagPolicySource as P;
    use ToolchainMappingDiagnosticsV1 as D;

    const RP: P = P::RunplanSnapshot;

    fn sample_sentinels(reason: &str, wait: i64) -> Vec<D> {
        vec![
            D::legacy_row_unavailable(),
            D::disabled_by_policy("claude", 1),
            D::policy_absent("go"),
            D::unsupported_family("auggie"),
            D::setup_failed("xcode", 1, "toolchain_mapping_setup_failed", reason),
            D::queue_timeout("xcode", 1, wait, 300_000),
        ]
    }

    fn chk(d: &D, state: S, enabled: bool, reason: Option<R>, src: P) {
        assert_eq!((d.mapping_state, d.mapping_enabled), (state, enabled));
        assert_eq!((d.inactive_reason, d.policy_source), (reason, src));
        assert!(d.has_valid_policy_source());
    }

    #[test]
    fn p066_diag_legacy_row_unavailable_sentinel_fields() {
        let d = D::legacy_row_unavailable();
        assert_eq!(
            (d.version, d.policy_version, d.provider_family.as_str()),
            (1, None, "unknown")
        );
        chk(
            &d,
            S::LegacyRowUnavailable,
            false,
            Some(R::LegacyRow),
            P::SynthesizedLegacy,
        );
        assert!(d.mapping_families.is_empty() && d.family_results.is_empty());
    }

    #[test]
    fn p066_diag_disabled_by_policy_sentinel_fields() {
        let d = D::disabled_by_policy("claude", 1);
        chk(&d, S::DisabledByPolicy, false, Some(R::PolicyDisabled), RP);
        assert_eq!(
            (d.policy_version, d.provider_family.as_str()),
            (Some(1), "claude")
        );
    }

    #[test]
    fn p066_diag_policy_absent_sentinel_fields() {
        let d = D::policy_absent("gemini");
        chk(&d, S::PolicyAbsent, false, Some(R::PolicyAbsent), RP);
        assert_eq!(
            (d.policy_version, d.provider_family.as_str()),
            (None, "gemini")
        );
    }

    #[test]
    fn p066_diag_unsupported_family_sentinel_fields() {
        chk(
            &D::unsupported_family("auggie"),
            S::UnsupportedFamily,
            false,
            Some(R::UnsupportedFamily),
            RP,
        );
    }

    #[test]
    fn p066_diag_setup_failed_sentinel_fields() {
        let d = D::setup_failed(
            "xcode",
            1,
            "toolchain_mapping_setup_failed",
            "mapping_setup_disk_full",
        );
        chk(&d, S::SetupFailed, true, None, RP);
        assert_eq!(d.setup.status, DiagSetupStatus::Failed);
        assert_eq!(
            d.setup.failure_kind.as_deref(),
            Some("toolchain_mapping_setup_failed")
        );
        assert_eq!(
            d.setup.failure_reason.as_deref(),
            Some("mapping_setup_disk_full")
        );
    }

    #[test]
    fn p066_diag_queue_timeout_sentinel_fields() {
        let d = D::queue_timeout("xcode", 1, 300_001, 300_000);
        chk(&d, S::QueueTimeout, true, None, RP);
        assert_eq!(d.concurrency.status, DiagConcurrencyStatus::QueueTimeout);
        assert_eq!(
            (d.concurrency.wait_ms, d.concurrency.wait_deadline_ms),
            (Some(300_001), Some(300_000))
        );
        assert_eq!(d.setup.status, DiagSetupStatus::NotEvaluated);
    }

    #[test]
    fn p066_diag_all_states_have_valid_policy_source() {
        for c in sample_sentinels("mapping_setup_path_escape", 50_000) {
            assert!(c.has_valid_policy_source(), "state {:?}", c.mapping_state);
        }
    }

    #[test]
    fn p066_diag_setup_and_queue_timeout_are_distinct_states() {
        let s = D::setup_failed(
            "xcode",
            1,
            "toolchain_mapping_setup_failed",
            "mapping_setup_timeout",
        );
        assert_ne!(
            s.mapping_state,
            D::queue_timeout("xcode", 1, 300_000, 300_000).mapping_state
        );
    }

    #[test]
    fn p066_diag_roundtrip_all_sentinels() {
        for orig in sample_sentinels("mapping_setup_invalid_root", 12_000) {
            let parsed: D = serde_json::from_str(&orig.to_json_string().unwrap()).unwrap();
            assert_eq!(orig, parsed, "state {:?}", orig.mapping_state);
        }
    }

    #[test]
    fn p066_diag_from_json_or_legacy_null_returns_legacy_sentinel() {
        let d = D::from_json_or_legacy(None);
        assert_eq!(
            (d.mapping_state, d.policy_source),
            (S::LegacyRowUnavailable, P::SynthesizedLegacy)
        );
    }

    #[test]
    fn p066_diag_from_json_or_legacy_malformed_returns_legacy_sentinel() {
        assert_eq!(
            D::from_json_or_legacy(Some("{not valid json}")).mapping_state,
            S::LegacyRowUnavailable
        );
    }

    #[test]
    fn p066_diag_from_json_or_legacy_valid_json_decoded_correctly() {
        let json = D::disabled_by_policy("claude", 1).to_json_string().unwrap();
        let d = D::from_json_or_legacy(Some(&json));
        assert_eq!(
            (d.mapping_state, d.policy_source),
            (S::DisabledByPolicy, RP)
        );
        assert_eq!(d.provider_family, "claude");
    }

    #[test]
    fn p066_diag_mapping_state_as_str_matches_serde() {
        for (st, exp) in [
            (S::Active, "active"),
            (S::DisabledByPolicy, "disabled_by_policy"),
            (S::PolicyAbsent, "policy_absent"),
            (S::UnsupportedFamily, "unsupported_family"),
            (S::SetupFailed, "setup_failed"),
            (S::QueueTimeout, "queue_timeout"),
            (S::LegacyRowUnavailable, "legacy_row_unavailable"),
        ] {
            assert_eq!(st.as_str(), exp);
            assert_eq!(serde_json::to_string(&st).unwrap(), format!("\"{exp}\""));
        }
    }

    #[test]
    fn p066_diag_concurrency_constructors_cover_all_statuses() {
        use DiagConcurrencyState as C;
        use DiagConcurrencyStatus as CS;
        let acq = C::acquired_immediately(5);
        assert_eq!(acq.status, CS::AcquiredImmediately);
        assert_eq!(acq.mode, DiagConcurrencyMode::SerializedPerRun);
        let q = C::queued(1800, 300_000);
        assert_eq!((q.status, q.wait_ms), (CS::Queued, Some(1800)));
        assert_eq!(C::queue_timeout(300_001, 300_000).status, CS::QueueTimeout);
        assert_eq!(
            C::cancelled_before_acquire().status,
            CS::CancelledBeforeAcquire
        );
        assert_eq!(
            C::root_quarantined_before_reuse().status,
            CS::RootQuarantinedBeforeReuse
        );
    }

    #[test]
    fn p066_diag_cleanup_constructors() {
        use DiagCleanupOwner as O;
        use DiagCleanupPlan as Pl;
        let n = DiagCleanupState::none();
        assert_eq!((n.owner, n.plan), (O::None, Pl::None));
        assert!(n.aggregate_outcome_surfaces.is_empty());
        let c = DiagCleanupState::delete_on_close();
        assert_eq!((c.owner, c.plan), (O::AcpSessionClose, Pl::DeleteOnClose));
        assert!(c
            .aggregate_outcome_surfaces
            .iter()
            .any(|s| s == "startupRecoverySummary.toolchainCache"));
        let p = DiagCleanupState::defer_until_terminal_prune();
        assert_eq!(
            (p.owner, p.plan),
            (O::GeneratedStateHousekeeping, Pl::DeferUntilTerminalPrune)
        );
    }
}
