//! P066 Phase 0 workflow crate tests.
use workflow::catalog::{
    validate_catalog_snapshot_format_version, validate_toolchain_cache_policies, AgentCatalogFile,
    AgentEntry, ToolchainCachePolicyYaml, ToolchainCacheScope,
};
use workflow::plan::{ToolchainCachePolicySnapshot, ToolchainCacheScopeSnapshot};

fn catalog_with(
    version: Option<u32>,
    policy: Option<ToolchainCachePolicyYaml>,
) -> AgentCatalogFile {
    let mut entry: AgentEntry =
        serde_yaml::from_str("id: a1\nbackend_profile: test_backend\n").unwrap();
    entry.toolchain_cache_policy = policy;
    let mut cat: AgentCatalogFile = serde_yaml::from_str("{}").unwrap();
    cat.catalog_snapshot_format_version = version;
    cat.agents = Some(vec![entry]);
    cat
}

fn policy(version: u32, enabled: bool) -> ToolchainCachePolicyYaml {
    ToolchainCachePolicyYaml {
        version,
        enabled,
        xcode_scope: None,
        go_scope: None,
    }
}

#[test]
fn p066_unknown_key_in_toolchain_cache_policy_fails_deserialization() {
    assert!(serde_yaml::from_str::<ToolchainCachePolicyYaml>(
        "version: 1\nenabled: false\nunknown_key: should_fail\n"
    )
    .is_err());
}

#[test]
fn p066_valid_disabled_policy_parses_correctly() {
    let p: ToolchainCachePolicyYaml = serde_yaml::from_str("version: 1\nenabled: false\n").unwrap();
    assert_eq!(
        (p.version, p.enabled, p.xcode_scope, p.go_scope),
        (1, false, None, None)
    );
    p.validate().unwrap();
}

#[test]
fn p066_valid_enabled_policy_with_scopes_parses_correctly() {
    let p: ToolchainCachePolicyYaml =
        serde_yaml::from_str("version: 1\nenabled: true\nxcode_scope: run\ngo_scope: session\n")
            .unwrap();
    assert!(p.enabled);
    assert_eq!(p.xcode_scope, Some(ToolchainCacheScope::Run));
    assert_eq!(p.go_scope, Some(ToolchainCacheScope::Session));
    p.validate().unwrap();
}

#[test]
fn p066_unsupported_version_fails_validate() {
    let p: ToolchainCachePolicyYaml =
        serde_yaml::from_str("version: 99\nenabled: false\n").unwrap();
    assert!(p.validate().unwrap_err().to_string().contains("99"));
}

#[test]
fn p066_unknown_xcode_scope_enum_fails_deserialization() {
    assert!(serde_yaml::from_str::<ToolchainCachePolicyYaml>(
        "version: 1\nenabled: true\nxcode_scope: global\n"
    )
    .is_err());
}

#[test]
fn p066_catalog_without_version_or_policy_is_legacy_v0() {
    assert!(!validate_catalog_snapshot_format_version(&catalog_with(None, None)).unwrap());
}

#[test]
fn p066_catalog_with_policy_but_no_version_fails() {
    assert!(
        validate_catalog_snapshot_format_version(&catalog_with(None, Some(policy(1, false))))
            .is_err()
    );
}

#[test]
fn p066_catalog_with_version_1_is_valid() {
    assert!(validate_catalog_snapshot_format_version(&catalog_with(Some(1), None)).unwrap());
}

#[test]
fn p066_catalog_with_unsupported_version_fails() {
    let err = validate_catalog_snapshot_format_version(&catalog_with(Some(99), None))
        .unwrap_err()
        .to_string();
    assert!(err.contains("frozen_snapshot_contract_incompatible"));
}

#[test]
fn p066_catalog_with_zero_version_fails() {
    let err = validate_catalog_snapshot_format_version(&catalog_with(Some(0), None))
        .unwrap_err()
        .to_string();
    assert!(err.contains("frozen_snapshot_contract_incompatible"));
}

#[test]
fn p066_toolchain_cache_policy_snapshot_scope_defaults() {
    let enabled = ToolchainCachePolicySnapshot {
        version: 1,
        enabled: true,
        xcode_scope: None,
        go_scope: None,
    };
    assert_eq!(
        enabled.effective_xcode_scope(),
        Some(ToolchainCacheScopeSnapshot::Run)
    );
    assert_eq!(
        enabled.effective_go_scope(),
        Some(ToolchainCacheScopeSnapshot::Session)
    );

    let disabled = ToolchainCachePolicySnapshot {
        enabled: false,
        ..enabled
    };
    assert!(disabled.effective_xcode_scope().is_none() && disabled.effective_go_scope().is_none());
}

#[test]
fn p066_validate_policies_rejects_unsupported_version_in_catalog() {
    assert!(
        validate_toolchain_cache_policies(&catalog_with(None, Some(policy(99, false)))).is_err()
    );
}

#[test]
fn p066_validate_policies_accepts_absent_policy() {
    validate_toolchain_cache_policies(&catalog_with(None, None)).unwrap();
}
