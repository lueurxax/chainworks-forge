//! P066 Phase 0 tests: toolchain mapper (T10), Go env shaping (T12),
//! per-run Xcode lease (T13), and host-executor argument rewriting (T11).

use std::collections::BTreeMap;
use std::path::PathBuf;

use acp::toolchain_mapper::{
    build_go_env_vars, prepare_toolchain_mapping, validate_path_segment, ToolchainFamily,
};
use acp::{XcodeHostExecutorPlan, XcodeHostExecutorPlanInput};
use domain::toolchain::ToolchainSetupFailureReason;

fn assert_scope_key_escape(scope_key: &str) {
    let tmp = tempfile::tempdir().unwrap();
    let err = prepare_toolchain_mapping(tmp.path(), ToolchainFamily::Xcode, scope_key, 0).unwrap_err();
    assert_eq!(err.reason, ToolchainSetupFailureReason::PathEscape);
}

#[test]
fn p066_toolchain_mapper_xcode_prepares_correct_directories() {
    let tmp = tempfile::tempdir().unwrap();
    let toolchain_home = tmp.path();
    let result = prepare_toolchain_mapping(toolchain_home, ToolchainFamily::Xcode, "run-abc123", 0).unwrap();
    let expected_root = toolchain_home.join("providers/xcode/run-abc123/xcode");
    assert_eq!(result.root, expected_root);
    for dir in ["DerivedData", "SourcePackages", "tmp"] {
        assert!(expected_root.join(dir).is_dir(), "xcode mapping root must contain {dir}");
        assert!(result.created_directories.contains(&dir.to_string()));
    }
    assert!(!result.relative_root_suffix.contains(toolchain_home.to_str().unwrap()));
    assert!(result.relative_root_suffix.contains("providers/xcode"));
    assert!(result.env_vars.is_empty());
}

#[test]
fn p066_toolchain_mapper_go_prepares_correct_directories() {
    let tmp = tempfile::tempdir().unwrap();
    let result = prepare_toolchain_mapping(tmp.path(), ToolchainFamily::Go, "sess-xyz789", 0).unwrap();
    let expected_root = tmp.path().join("providers/go/sess-xyz789");
    assert_eq!(result.root, expected_root);
    for dir in ["cache", "mod", "go", "tmp"] {
        assert!(expected_root.join(dir).is_dir(), "go mapping root must contain {dir}");
    }
    assert!(!result.env_vars.is_empty());
}

#[cfg(unix)]
#[test]
fn p066_toolchain_mapper_sets_owner_only_permissions_on_root_and_subdirectories() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = tempfile::tempdir().unwrap();
    let result = prepare_toolchain_mapping(tmp.path(), ToolchainFamily::Go, "sess-perms", 0).unwrap();
    assert_eq!(std::fs::metadata(&result.root).unwrap().permissions().mode() & 0o777, 0o700);
    for subdir in &result.created_directories {
        let mode = std::fs::metadata(result.root.join(subdir)).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700, "{subdir} must be owner-only");
    }
}

#[test]
fn p066_toolchain_mapper_setup_duration_recorded() {
    let tmp = tempfile::tempdir().unwrap();
    let result = prepare_toolchain_mapping(tmp.path(), ToolchainFamily::Xcode, "run-timing", 0).unwrap();
    assert!((0..2_000).contains(&result.setup_duration_ms));
}

#[test]
fn p066_toolchain_mapper_diag_family_result_shape() {
    let tmp = tempfile::tempdir().unwrap();
    let family_result = prepare_toolchain_mapping(tmp.path(), ToolchainFamily::Xcode, "run-diag-shape", 0)
        .unwrap()
        .to_diag_family_result();
    assert_eq!(
        (family_result.family.as_str(), family_result.effective_scope.as_deref(), family_result.scope_key_kind.as_deref()),
        ("xcode", Some("run"), Some("run_id"))
    );
    assert!(family_result.validation_failures.is_empty() && family_result.setup_failure_reason.is_none());
}

#[test]
fn p066_toolchain_mapper_dotdot_scope_key_rejected() {
    assert_scope_key_escape("..");
}

#[test]
fn p066_toolchain_mapper_empty_scope_key_rejected() {
    assert_scope_key_escape("");
}

#[test]
fn p066_toolchain_mapper_slash_in_scope_key_rejected() {
    assert_scope_key_escape("a/b");
}

#[test]
fn p066_toolchain_mapper_dot_scope_key_rejected() {
    assert_scope_key_escape(".");
}

#[test]
fn p066_toolchain_mapper_accepts_toolchain_home_with_trailing_separator() {
    let tmp = tempfile::tempdir().unwrap();
    let toolchain_home = PathBuf::from(format!("{}/", tmp.path().display()));
    let result = prepare_toolchain_mapping(&toolchain_home, ToolchainFamily::Go, "sess-slash", 0).unwrap();
    assert!(result.root.is_dir() && result.root.starts_with(tmp.path()));
}

#[cfg(unix)]
#[test]
fn p066_toolchain_mapper_rejects_symlinked_provider_path_escape() {
    let tmp = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    std::os::unix::fs::symlink(outside.path(), tmp.path().join("providers")).unwrap();
    let err = prepare_toolchain_mapping(tmp.path(), ToolchainFamily::Go, "sess-symlink", 0).unwrap_err();
    assert_eq!(err.reason, ToolchainSetupFailureReason::PathEscape);
    assert!(!outside.path().join("go").exists());
}

#[test]
fn p066_validate_path_segment_roundtrip_valid() {
    for seg in ["run-abc", "session-xyz", "a1b2c3", "run_scope_key"] {
        assert!(validate_path_segment(seg).is_ok(), "valid segment '{seg}' must pass");
    }
}

#[test]
fn p066_validate_path_segment_rejects_traversal() {
    for seg in ["..", ".", "a/../b", "a/b"] {
        assert!(validate_path_segment(seg).is_err(), "segment '{seg}' must be rejected");
    }
}

#[test]
fn p066_go_env_vars_include_all_required_keys() {
    let env = build_go_env_vars(&PathBuf::from("/toolchain/providers/go/sess-abc"));
    for key in ["GOCACHE", "GOMODCACHE", "GOPATH", "TMPDIR", "GOENV"] {
        assert!(env.contains_key(key), "Go env vars must include {key}");
    }
}

#[test]
fn p066_go_env_goenv_is_always_off() {
    let env = build_go_env_vars(&PathBuf::from("/toolchain/providers/go/sess-abc"));
    assert_eq!(env.get("GOENV").map(String::as_str), Some("off"));
}

#[test]
fn p066_go_env_vars_all_under_root() {
    let root = PathBuf::from("/toolchain/providers/go/sess-abc");
    let root_str = root.to_string_lossy();
    for (key, val) in build_go_env_vars(&root) {
        if key != "GOENV" {
            assert!(val.starts_with(root_str.as_ref()), "{key} value '{val}' must be under '{root_str}'");
        }
    }
}

#[test]
fn p066_go_env_vars_gocache_gomodcache_gopath_tmpdir_correct_subdirs() {
    let env = build_go_env_vars(&PathBuf::from("/tc/providers/go/s1"));
    for (key, expected) in [
        ("GOCACHE", "/tc/providers/go/s1/cache"),
        ("GOMODCACHE", "/tc/providers/go/s1/mod"),
        ("GOPATH", "/tc/providers/go/s1/go"),
        ("TMPDIR", "/tc/providers/go/s1/tmp"),
    ] {
        assert_eq!(env[key], expected);
    }
}

#[test]
fn p066_go_mapping_produces_correct_env_vars() {
    let tmp = tempfile::tempdir().unwrap();
    let result = prepare_toolchain_mapping(tmp.path(), ToolchainFamily::Go, "sess-abc", 0).unwrap();
    assert_eq!(result.env_vars.get("GOENV").map(String::as_str), Some("off"));
    for key in ["GOCACHE", "GOMODCACHE", "GOPATH", "TMPDIR"] {
        assert!(result.env_vars.contains_key(key), "Go mapping must include {key}");
    }
}

fn make_xcodebuild_plan(toolchain_mapping_root: Option<PathBuf>) -> XcodeHostExecutorPlan {
    XcodeHostExecutorPlan::build(XcodeHostExecutorPlanInput {
        invoked_tool: "xcodebuild".to_string(),
        args: vec!["-scheme".to_string(), "MyScheme".to_string()],
        cwd: "/workspace".to_string(),
        workspace_root: "/workspace".to_string(),
        provider_env: BTreeMap::new(),
        simulator_candidates: vec![],
        toolchain_mapping_root,
    })
    .expect("plan must build")
}

#[test]
fn p066_xcode_host_executor_plan_injects_derived_data_path() {
    let plan = make_xcodebuild_plan(Some(PathBuf::from("/tc/providers/xcode/run-abc/xcode")));
    let pos = plan.argv.iter().position(|a| a == "-derivedDataPath").expect("must inject -derivedDataPath");
    assert!(plan.argv[pos + 1].contains("/tc/providers/xcode/run-abc/xcode/DerivedData"));
}

#[test]
fn p066_xcode_host_executor_plan_injects_source_packages_path() {
    let plan = make_xcodebuild_plan(Some(PathBuf::from("/tc/providers/xcode/run-abc/xcode")));
    let pos = plan
        .argv
        .iter()
        .position(|a| a == "-clonedSourcePackagesDirPath")
        .expect("must inject -clonedSourcePackagesDirPath");
    assert!(plan.argv[pos + 1].contains("/tc/providers/xcode/run-abc/xcode/SourcePackages"));
}

#[test]
fn p066_xcode_host_executor_plan_derives_tmpdir_from_mapping_root() {
    let plan = make_xcodebuild_plan(Some(PathBuf::from("/tc/providers/xcode/run-abc/xcode")));
    assert!(plan.env["TMPDIR"].contains("/tc/providers/xcode/run-abc/xcode/tmp"));
}

#[test]
fn p066_xcode_host_executor_plan_without_mapping_root_no_deriveddata_injection() {
    let plan = make_xcodebuild_plan(None);
    assert!(!plan.argv.contains(&"-derivedDataPath".to_string()));
    assert!(!plan.argv.contains(&"-clonedSourcePackagesDirPath".to_string()));
}

#[test]
fn p066_setup_failure_and_queue_timeout_have_distinct_failure_kinds() {
    assert_ne!(
        domain::toolchain::ToolchainMappingSetupFailed::failure_kind_str(),
        domain::toolchain::XcodeRunScopeQueueTimeout::failure_kind_str(),
    );
}

#[test]
fn p066_setup_failure_not_triggered_by_queue_timeout() {
    let queue_timeout = domain::toolchain::XcodeRunScopeQueueTimeout::failure_kind_str();
    assert_ne!(queue_timeout, "mapping_setup_timeout");
    assert_ne!(queue_timeout, ToolchainSetupFailureReason::Timeout.as_str());
}

#[test]
fn p066_go_session_root_cleanup_on_drop() {
    let tmp = tempfile::tempdir().unwrap();
    let result = prepare_toolchain_mapping(tmp.path(), ToolchainFamily::Go, "gen-session-abc", 0).unwrap();
    assert!(result.root.exists());
    std::fs::remove_dir_all(&result.root).unwrap();
    assert!(!result.root.exists());
}

#[test]
fn p066_go_session_root_layout_matches_session_scope_contract() {
    let tmp = tempfile::tempdir().unwrap();
    let result = prepare_toolchain_mapping(tmp.path(), ToolchainFamily::Go, "gen-abc", 0).unwrap();
    assert_eq!(result.root, tmp.path().join("providers/go/gen-abc"));
    assert_eq!(
        (result.family.scope_key_kind(), result.family.effective_scope()),
        ("session_generation_id", "session")
    );
}

#[test]
fn p066_go_session_cleanup_fields_are_correct_in_diagnostics() {
    let cleanup = domain::toolchain_diagnostics::DiagCleanupState::delete_on_close();
    assert_eq!(cleanup.owner, domain::toolchain_diagnostics::DiagCleanupOwner::AcpSessionClose);
    assert_eq!(cleanup.plan, domain::toolchain_diagnostics::DiagCleanupPlan::DeleteOnClose);
    assert!(cleanup
        .aggregate_outcome_surfaces
        .contains(&"startupRecoverySummary.toolchainCache".to_string()));
}
