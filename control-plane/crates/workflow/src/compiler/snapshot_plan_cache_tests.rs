use super::*;

pub(super) fn snapshots(name: &str) -> (String, String) {
    let workflow = serde_json::json!({
        "schema_version": 1,
        "workflow": {"id": name, "execution": {"artifact_transport": "versioned_api"}},
        "initial_state": "approve",
        "states": {
            "approve": {"type":"manual_gate", "label":"Approve", "owner":"worker", "approval":"required",
                "transitions":[{"to":"done", "when":"approval.granted == true"}]},
            "done": {"type":"end", "label":"Done", "owner":"worker"}
        }
    });
    let catalog = serde_json::json!({
        "schema_version":1,
        "backend_profiles":{"worker":{"provider":"claude", "model":"fixture"}},
        "permission_profiles":{"TEST":{}},
        "contracts":{"LeadResolutionContract":{"format":"json", "required_fields":["resolution_mode"]}},
        "agents":[{"id":"worker", "backend_profile":"worker", "system_role":"lead", "permission_profile":"TEST",
            "lead_resolution_contract":"LeadResolutionContract", "prompt":"original prompt"}]
    });
    (workflow.to_string(), catalog.to_string())
}

#[test]
fn repeated_frozen_plan_reuses_compilation_and_returns_independent_values() {
    let (workflow, catalog) = snapshots("repeat-frozen-plan-cache");
    SNAPSHOT_COMPILER_SPAWNS.with(|count| count.set(0));
    let mut first = compile_from_snapshot_json(&workflow, &catalog, "/missing/cache-repeat/agents.yaml").unwrap();
    let before = serde_json::to_value(&first).unwrap();
    first.states.get_mut("approve").unwrap().label = "caller mutation".into();
    let replay = compile_from_snapshot_json(&workflow, &catalog, "/missing/cache-repeat/agents.yaml").unwrap();
    assert_eq!(serde_json::to_value(replay).unwrap(), before);
    SNAPSHOT_COMPILER_SPAWNS.with(|count| assert_eq!(count.get(), 1,
        "an identical immutable plan must not spawn another compiler thread"));
}

#[test]
fn changed_frozen_workflow_and_catalog_keep_their_own_compiled_behavior() {
    let (workflow, catalog) = snapshots("changed-frozen-plan-cache");
    let original = compile_from_snapshot_json(&workflow, &catalog, "/missing/cache-change/agents.yaml").unwrap();
    let mut changed_workflow: serde_json::Value = serde_json::from_str(&workflow).unwrap();
    changed_workflow["states"]["done"]["label"] = "Changed done".into();
    let amended = compile_from_snapshot_json(&changed_workflow.to_string(), &catalog, "/missing/cache-change/agents.yaml").unwrap();
    assert_eq!(amended.states["done"].label, "Changed done");
    assert_ne!(original.workflow_snapshot_hash, amended.workflow_snapshot_hash);
    let mut changed_catalog: serde_json::Value = serde_json::from_str(&catalog).unwrap();
    changed_catalog["agents"][0]["prompt"] = "changed prompt".into();
    let updated = compile_from_snapshot_json(&workflow, &changed_catalog.to_string(), "/missing/cache-change/agents.yaml").unwrap();
    assert_ne!(original.catalog_snapshot_hash, updated.catalog_snapshot_hash);
    assert_eq!(updated.states["done"].owner.prompt.as_deref(), Some("changed prompt"));
    assert_eq!(serde_json::to_value(compile_from_snapshot_json(&workflow, &catalog, "/missing/cache-change/agents.yaml").unwrap()).unwrap(),
        serde_json::to_value(original).unwrap());
}

#[test]
fn invalid_frozen_contract_still_fails_after_a_valid_plan_was_compiled() {
    let (workflow, catalog) = snapshots("invalid-frozen-plan-cache");
    compile_from_snapshot_json(&workflow, &catalog, "/missing/cache-invalid/agents.yaml").unwrap();
    let mut invalid: serde_json::Value = serde_json::from_str(&catalog).unwrap();
    invalid["catalog_snapshot_format_version"] = 999.into();
    for _ in 0..2 {
        let error = compile_from_snapshot_json(&workflow, &invalid.to_string(), "/missing/cache-invalid/agents.yaml").unwrap_err();
        assert!(format!("{error:#}").contains("frozen_snapshot_contract_incompatible"));
    }
    let restored = compile_from_snapshot_json(&workflow, &catalog, "/missing/cache-invalid/agents.yaml").unwrap();
    assert_eq!(restored.states["approve"].label, "Approve");
}

#[test]
fn a_snapshot_of_a_file_run_is_refused_and_never_cached() {
    let (workflow, catalog) = snapshots("file-run-frozen-plan-cache");
    let path = "/missing/cache-file-run/agents.yaml";
    let mut unnamed: serde_json::Value = serde_json::from_str(&workflow).unwrap();
    unnamed["workflow"].as_object_mut().unwrap().remove("execution").unwrap();
    let files = workflow.replace("versioned_api", "files");
    assert_ne!(files, workflow);
    compile_from_snapshot_json(&workflow, &catalog, path).unwrap();
    SNAPSHOT_COMPILER_SPAWNS.with(|count| count.set(0));
    for (calls, old) in [unnamed.to_string(), files].iter().flat_map(|old| [old, old]).enumerate() {
        let error = compile_from_snapshot_json(old, &catalog, path).unwrap_err();
        assert!(format!("{error:#}").contains(FILE_TRANSPORT_REMOVED), "{error:#}");
        SNAPSHOT_COMPILER_SPAWNS.with(|count| assert_eq!(count.get(), calls + 1, "a refused snapshot is compiled again"));
    }
    // The accepted plan of the same workflow stays cached.
    compile_from_snapshot_json(&workflow, &catalog, path).unwrap();
    SNAPSHOT_COMPILER_SPAWNS.with(|count| assert_eq!(count.get(), 4));
}

#[test]
fn catalog_path_context_is_part_of_frozen_compilation_identity() {
    let (workflow, catalog) = snapshots("context-frozen-plan-cache");
    SNAPSHOT_COMPILER_SPAWNS.with(|count| count.set(0));
    let first = compile_from_snapshot_json(&workflow, &catalog, "/missing/cache-context-a/agents.yaml").unwrap();
    let second = compile_from_snapshot_json(&workflow, &catalog, "/missing/cache-context-b/agents.yaml").unwrap();
    let replay = compile_from_snapshot_json(&workflow, &catalog, "/missing/cache-context-a/agents.yaml").unwrap();
    assert_eq!(serde_json::to_value(first).unwrap(), serde_json::to_value(second).unwrap());
    assert_eq!(replay.states["approve"].label, "Approve");
    SNAPSHOT_COMPILER_SPAWNS.with(|count| assert_eq!(count.get(), 2));
}

#[test]
fn concurrent_frozen_replays_return_equal_independent_plans() {
    let (workflow, catalog) = snapshots("concurrent-frozen-plan-cache");
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(8));
    let workers: Vec<_> = (0..8).map(|_| {
        let (workflow, catalog, barrier) = (workflow.clone(), catalog.clone(), barrier.clone());
        std::thread::spawn(move || {
            barrier.wait();
            let mut plan = compile_from_snapshot_json(&workflow, &catalog, "/missing/cache-concurrent/agents.yaml").unwrap();
            let original = serde_json::to_value(&plan).unwrap();
            plan.states.get_mut("approve").unwrap().label = "private caller mutation".into();
            original
        })
    }).collect();
    let results: Vec<_> = workers.into_iter().map(|worker| worker.join().unwrap()).collect();
    assert!(results.iter().all(|result| result == &results[0]));
    SNAPSHOT_COMPILER_SPAWNS.with(|count| count.set(0));
    let replay = compile_from_snapshot_json(&workflow, &catalog, "/missing/cache-concurrent/agents.yaml").unwrap();
    assert_eq!(serde_json::to_value(replay).unwrap(), results[0]);
    SNAPSHOT_COMPILER_SPAWNS.with(|count| assert_eq!(count.get(), 0));
}

#[test]
fn oversized_successful_plan_keeps_uncached_behavior() {
    let (workflow, catalog) = snapshots("oversized-frozen-plan-cache");
    let mut catalog: serde_json::Value = serde_json::from_str(&catalog).unwrap();
    catalog["agents"][0]["prompt"] = "x".repeat(2 * 1024 * 1024).into();
    let catalog = catalog.to_string();
    // Inputs fit the key budget; the compiled plan duplicates owner data and
    // exceeds the independent encoded retention budget for one entry.
    assert!(workflow.len() + catalog.len() < 4 * 1024 * 1024);
    SNAPSHOT_COMPILER_SPAWNS.with(|count| count.set(0));
    let first = compile_from_snapshot_json(&workflow, &catalog, "/missing/cache-oversized/agents.yaml").unwrap();
    assert!(serde_json::to_vec(&first).unwrap().len() > 4 * 1024 * 1024);
    let second = compile_from_snapshot_json(&workflow, &catalog, "/missing/cache-oversized/agents.yaml").unwrap();
    assert_eq!(second.states["done"].owner.prompt.as_ref().unwrap().len(), 2 * 1024 * 1024);
    assert_eq!(second.catalog_snapshot_hash, first.catalog_snapshot_hash);
    SNAPSHOT_COMPILER_SPAWNS.with(|count| assert_eq!(count.get(), 2));
}
