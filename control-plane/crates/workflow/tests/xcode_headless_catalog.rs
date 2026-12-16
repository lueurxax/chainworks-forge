use serde_json::{json, Value};
use std::path::PathBuf;

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../..")
}

fn catalog() -> Value {
    let p = root().join("examples/agents/agents.yaml");
    serde_json::to_value(workflow::catalog::load(p.to_str().unwrap()).unwrap()).unwrap()
}

fn assert_gate_commands(items: &[Value]) {
    assert!(items.contains(&json!("./scripts/test-gate.sh build")));
    assert!(items.contains(&json!("./scripts/test-gate.sh fast")));
    assert!(!items
        .iter()
        .any(|v| v.as_str().unwrap_or("").contains("xcodebuild")));
}

#[test]
fn current_catalog_has_explicit_headless_capabilities_only_for_selected_profiles() {
    let cat = catalog();
    for name in ["RO_VERIFY", "CODE_WRITE"] {
        assert_eq!(
            cat["permission_profiles"][name]["xcode_headless"],
            json!({"read": true, "gates": ["build", "fast", "full", "guardrails", "list"]}),
            "{name}"
        );
        assert_gate_commands(
            cat["permission_profiles"][name]["shell"]["allow"]
                .as_array()
                .unwrap(),
        );
    }
    for name in ["RO_REVIEW", "PROPOSAL_WRITE", "DOC_WRITE"] {
        assert_eq!(
            cat["permission_profiles"][name]["xcode_headless"],
            json!({"read": true, "gates": []}),
            "{name}"
        );
    }
    for name in [
        "ORCH",
        "RO_PREPUSH_VERIFY",
        "RELEASE_GIT",
        "RELEASE_PUBLISH",
    ] {
        assert!(
            cat["permission_profiles"][name]
                .get("xcode_headless")
                .is_none(),
            "{name}"
        );
    }
    for id in ["code_writer", "proposal_implementation_auditor"] {
        let a = cat["agents"]
            .as_array()
            .unwrap()
            .iter()
            .find(|a| a["id"] == id)
            .unwrap();
        assert_gate_commands(a["required_tools"].as_array().unwrap());
    }
}

#[test]
fn canonical_gate_profile_and_required_tools_keep_the_host_signal() {
    let cat = workflow::catalog::load(root().join("examples/agents/agents.yaml").to_str().unwrap())
        .unwrap();
    let raw = serde_yaml::to_value(&cat).unwrap();
    let wf_raw: serde_yaml::Value =
        serde_yaml::from_str("initial_state: start\nstates: {}\n").unwrap();
    let def = serde_yaml::from_value(wf_raw.clone()).unwrap();
    let scan = workflow::direct_command::scan_catalog(&cat, &def, &wf_raw, &raw);
    scan.ensure_no_errors().unwrap();
    for (id, profile) in [
        ("code_writer", "CODE_WRITE"),
        ("proposal_implementation_auditor", "RO_VERIFY"),
    ] {
        let sig = scan.signals_for_agent(id, Some(profile));
        assert!(sig.xcode_shim_injection_signal && sig.requires_xcode_host_execution);
        assert!(scan.declarations.iter().any(|d| {
            d.source_path
                .starts_with(&format!("agents.{id}.required_tools"))
                && d.matched_xcode_tool.as_deref() == Some("chainworks-test-gate")
        }));
    }
}

#[test]
fn new_run_snapshot_freezes_explicit_capabilities_without_changing_historical_snapshots() {
    let r = root();
    let plan = workflow::compiler::compile(
        r.join("examples/workflows/full-mvp-live.yaml")
            .to_str()
            .unwrap(),
        r.join("examples/agents/agents.yaml").to_str().unwrap(),
    )
    .unwrap();
    let frozen: Value = serde_json::from_str(&plan.catalog_snapshot_json).unwrap();
    assert_eq!(
        frozen["permission_profiles"]["CODE_WRITE"]["xcode_headless"],
        json!({"read": true, "gates": ["build", "fast", "full", "guardrails", "list"]})
    );
    let old: Value = serde_json::from_str(include_str!(
        "fixtures/agent_context/security_prepush_catalog_v2.json"
    ))
    .unwrap();
    let p = &old["catalog_snapshot"]["permission_profiles"]["RO_VERIFY"];
    assert!(p.is_object() && p.get("xcode_headless").is_none());
}
