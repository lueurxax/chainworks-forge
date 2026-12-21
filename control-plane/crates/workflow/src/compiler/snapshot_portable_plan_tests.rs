#![cfg(test)]
//! Frozen compiler work and semantics; no engine thread-local totals are inferred.
use super::super::{
    compile_for_new_run_v1, compile_from_snapshot_json, compile_from_snapshot_json_uncached,
    SNAPSHOT_COMPILER_SPAWNS,
};
use super::*;
use serde_json::{json, Value};

struct Fixture {
    root: tempfile::TempDir,
    workflow: String,
    catalog: String,
    source: String,
    target: String,
}

impl Fixture {
    fn new(label: &str) -> Self {
        let root = tempfile::tempdir().unwrap();
        let name = format!(
            "{label}-{}",
            root.path().file_name().unwrap().to_string_lossy()
        );
        let workflow = json!({
            "schema_version":1, "workflow":{"id":name}, "initial_state":"approve",
            "states":{
                "approve":{"type":"manual_gate","label":"Approve","owner":"worker",
                    "approval":"required","transitions":[{"to":"done","when":"approval.granted == true"}]},
                "done":{"type":"end","label":"Done","owner":"worker"}
            }
        });
        let mut catalog = json!({
            "schema_version":1,
            "backend_profiles":{"worker":{"provider":"claude","model":"fixture"}},
            "permission_profiles":{"ORCH":{}},
            "contracts":{"LeadResolutionContract":{"format":"json","required_fields":["resolution_mode"]}},
            "skills":{"portable_core":{"type":"external_skill","path":"skills/portable-skill"}},
            "agents":[{"id":"worker","backend_profile":"worker","system_role":"lead",
                "permission_profile":"ORCH","lead_resolution_contract":"LeadResolutionContract",
                "prompt":"Portable frozen plan","skill_ref":"portable_core","skill_role":"reviewer"}]
        });
        let policy_bytes = include_bytes!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../examples/agents/codex-model-variant-matrix.v1.json"
        ));
        let policy: Value = serde_json::from_slice(policy_bytes).unwrap();
        for profile in policy["production_profiles"].as_array().unwrap() {
            let id = profile["backend_profile_id"].as_str().unwrap();
            catalog["backend_profiles"][id] = json!({
                "provider":domain::codex_model_variant_policy::AUTHORED_CODEX_PROVIDER,
                "model":profile["model_id"],"effort":profile["effort"]
            });
        }
        let skill = root.path().join("skills/portable-skill");
        std::fs::create_dir_all(&skill).unwrap();
        let body = "---\nname: portable-skill\ndescription: Frozen portability fixture\n---\nOriginal authenticated skill body.\n";
        std::fs::write(skill.join("SKILL.md"), body).unwrap();
        let workflow_path = root.path().join("workflow.yaml");
        let catalog_path = root.path().join("agents.yaml");
        std::fs::write(&workflow_path, workflow.to_string()).unwrap();
        std::fs::write(&catalog_path, catalog.to_string()).unwrap();
        std::fs::write(
            root.path()
                .join(domain::codex_model_variant_policy::CODEX_MODEL_VARIANT_POLICY_FILE_V1),
            policy_bytes,
        )
        .unwrap();
        let plan = compile_for_new_run_v1(
            workflow_path.to_str().unwrap(),
            catalog_path.to_str().unwrap(),
        )
        .unwrap()
        .into_plan();
        let frozen: Value = serde_json::from_str(&plan.catalog_snapshot_json).unwrap();
        assert_eq!(frozen["catalog_snapshot_format_version"], 2);
        assert_eq!(
            frozen["chainworks_compiled"]["skill_bundles"]["portable_core"]["skill_md"],
            body
        );
        let resolved = plan.states["approve"]
            .owner
            .resolved_skill
            .as_ref()
            .unwrap();
        assert!(resolved
            .injected_content
            .contains("Original authenticated skill body."));
        assert!(resolved.injected_content.contains("Active Role: reviewer"));
        // These files are deliberately different AFTER successful admission.
        // Both frozen cold compiles must use the authenticated embedded bytes.
        std::fs::write(skill.join("SKILL.md"), "POISON live skill").unwrap();
        std::fs::create_dir(skill.join("roles")).unwrap();
        std::fs::write(skill.join("roles/reviewer.md"), "POISON role file").unwrap();
        let target = root.path().join("missing-target-base/agents.yaml");
        assert!(!target.exists() && target.is_absolute());
        Self {
            source: catalog_path.to_string_lossy().into_owned(),
            target: target.to_string_lossy().into_owned(),
            workflow: plan.workflow_snapshot_json,
            catalog: plan.catalog_snapshot_json,
            root,
        }
    }

    fn cold(&self, path: &str) -> RunPlan {
        compile_from_snapshot_json_uncached(&self.workflow, &self.catalog, path).unwrap()
    }

    fn cached(&self, path: &str) -> RunPlan {
        compile_from_snapshot_json(&self.workflow, &self.catalog, path).unwrap()
    }
}

fn calls() -> usize {
    SNAPSHOT_COMPILER_SPAWNS.with(|value| value.get())
}
fn reset_calls() {
    SNAPSHOT_COMPILER_SPAWNS.with(|value| value.set(0));
}
fn value(plan: &RunPlan) -> Value {
    serde_json::to_value(plan).unwrap()
}

#[test]
fn portable_format2_full_plan_reuses_total_work_across_bases() {
    let fixture = Fixture::new("portable-total-work");
    let expected = value(&fixture.cold(&fixture.source));
    assert_eq!(value(&fixture.cold(&fixture.target)), expected);
    reset_calls();
    let mut source = fixture.cached(&fixture.source);
    source.states.get_mut("approve").unwrap().label = "caller-only mutation".into();
    source
        .states
        .get_mut("approve")
        .unwrap()
        .owner
        .resolved_skill
        .as_mut()
        .unwrap()
        .injected_content = "caller-only skill mutation".into();
    let target = fixture.cached(&fixture.target);
    let subsequent_target = fixture.cached(&fixture.target);
    let subsequent_source = fixture.cached(&fixture.source);
    let total = calls();
    assert_eq!(value(&target), expected);
    assert_eq!(value(&subsequent_target), expected);
    assert_eq!(value(&subsequent_source), expected);
    let resolved = target.states["approve"]
        .owner
        .resolved_skill
        .as_ref()
        .unwrap();
    assert!(resolved.injected_content.contains("Active Role: reviewer"));
    assert!(!resolved.injected_content.contains("POISON"));
    drop(fixture);
    // All calls above are synchronous on this one caller thread. This is the
    // source-base -> target-base -> subsequent same-target full-cache sequence,
    // not a sum of engine prepare/Advance counters from different threads.
    assert_eq!(
        total, 1,
        "portable_format2_cross_base_recompiled_total_work"
    );
}

#[test]
fn portable_invalid_changed_and_unknown_snapshots_keep_canonical_results() {
    let fixture = Fixture::new("portable-invalid");
    let initial = fixture.cached(&fixture.source);
    let mut workflow: Value = serde_json::from_str(&fixture.workflow).unwrap();
    workflow["states"]["done"]["label"] = "Changed done".into();
    let changed =
        compile_from_snapshot_json(&workflow.to_string(), &fixture.catalog, &fixture.target)
            .unwrap();
    assert_eq!(changed.states["done"].label, "Changed done");
    assert_ne!(
        changed.workflow_snapshot_hash,
        initial.workflow_snapshot_hash
    );
    assert!(matches!(
        crate::snapshot_integrity::verify_complete_pair_v1(
            Some(&workflow.to_string()),
            Some(&fixture.catalog),
            Some(&initial.workflow_snapshot_hash),
            Some(&initial.catalog_snapshot_hash)
        ),
        crate::snapshot_integrity::SnapshotIntegrityV1::Invalid(
            crate::snapshot_integrity::SnapshotIntegrityInvalidReasonV1::DigestMismatch
        )
    ));
    let mut catalog: Value = serde_json::from_str(&fixture.catalog).unwrap();
    catalog["agents"][0]["prompt"] = "Changed prompt".into();
    let changed =
        compile_from_snapshot_json(&fixture.workflow, &catalog.to_string(), &fixture.target)
            .unwrap();
    assert_eq!(
        changed.states["approve"].owner.prompt.as_deref(),
        Some("Changed prompt")
    );
    assert_ne!(changed.catalog_snapshot_hash, initial.catalog_snapshot_hash);
    for invalid in [
        "{malformed".to_string(),
        {
            let mut v: Value = serde_json::from_str(&fixture.catalog).unwrap();
            v["catalog_snapshot_format_version"] = 999.into();
            v.to_string()
        },
        {
            let mut v: Value = serde_json::from_str(&fixture.catalog).unwrap();
            v["chainworks_compiled"]["skill_bundles"]["portable_core"]["skill_md"] =
                "corrupt".into();
            v.to_string()
        },
    ] {
        let expected = format!(
            "{:#}",
            compile_from_snapshot_json_uncached(&fixture.workflow, &invalid, &fixture.target)
                .unwrap_err()
        );
        for _ in 0..2 {
            let actual = format!(
                "{:#}",
                compile_from_snapshot_json(&fixture.workflow, &invalid, &fixture.target)
                    .unwrap_err()
            );
            assert_eq!(actual, expected);
        }
    }
    assert_eq!(value(&fixture.cached(&fixture.source)), value(&initial));
}

#[test]
fn portable_legacy_catalogs_preserve_exact_path_identity() {
    let fixture = Fixture::new("portable-legacy");
    let name = format!("legacy-{}", fixture.root.path().display());
    let (workflow, catalog) = super::super::snapshot_plan_cache_tests::snapshots(&name);
    reset_calls();
    let a = compile_from_snapshot_json(&workflow, &catalog, &fixture.source).unwrap();
    let b = compile_from_snapshot_json(&workflow, &catalog, &fixture.target).unwrap();
    let replay = compile_from_snapshot_json(&workflow, &catalog, &fixture.source).unwrap();
    let total = calls();
    assert_eq!(value(&a), value(&b));
    assert_eq!(value(&a), value(&replay));
    assert_eq!(total, 2);
}

#[test]
fn portable_relative_cwd_and_root_only_contexts_remain_exact() {
    let fixture = Fixture::new("portable-contexts");
    let expected = value(&fixture.cached(&fixture.source));
    reset_calls();
    for path in ["portable-relative/agents.yaml", "/"] {
        assert_eq!(value(&fixture.cached(path)), expected);
        assert_eq!(value(&fixture.cached(path)), expected);
    }
    assert_eq!(
        calls(),
        2,
        "ineligible context reused an absolute portable entry"
    );
    let relative = Key::new(&fixture.workflow, &fixture.catalog, "agents.yaml").unwrap();
    assert_eq!(
        relative.relative_root,
        Some(std::env::current_dir().unwrap())
    );
    let mut other_cwd = relative.clone();
    other_cwd.relative_root = Some(fixture.root.path().join("other-cwd"));
    let p = fixture.cold(&fixture.source);
    let weight = weight(&relative, &p).unwrap();
    let mut local = Cache::new(MAX_ENTRIES, MAX_ENCODED_WEIGHT);
    local.insert(Entry {
        key: relative.clone(),
        plan: Arc::new(p),
        weight,
    });
    assert!(local.get(&other_cwd).is_none());
    assert!(local.get(&relative).is_some());
}

#[test]
fn portable_oversized_context_and_input_keep_uncached_fallback() {
    let fixture = Fixture::new("portable-oversized-context");
    fixture.cached(&fixture.source);
    let path = format!("/{}", "x".repeat(MAX_CONTEXT_BYTES));
    reset_calls();
    let a = fixture.cached(&path);
    let b = fixture.cached(&path);
    assert_eq!(value(&a), value(&b));
    assert_eq!(calls(), 2);
    assert!(Key::new(
        &"x".repeat(MAX_ENTRY_WEIGHT + 1),
        &fixture.catalog,
        &fixture.source
    )
    .is_none());
}

#[test]
fn portable_oversized_encoded_plan_is_never_retained() {
    let fixture = Fixture::new("portable-oversized-plan");
    let mut catalog: Value = serde_json::from_str(&fixture.catalog).unwrap();
    catalog["agents"][0]["prompt"] = "x".repeat(2 * 1024 * 1024).into();
    let catalog = catalog.to_string();
    assert!(fixture.workflow.len() + catalog.len() < MAX_ENTRY_WEIGHT);
    reset_calls();
    let a = compile_from_snapshot_json(&fixture.workflow, &catalog, &fixture.source).unwrap();
    assert!(serde_json::to_vec(&a).unwrap().len() > MAX_ENTRY_WEIGHT);
    let b = compile_from_snapshot_json(&fixture.workflow, &catalog, &fixture.source).unwrap();
    assert_eq!(a.catalog_snapshot_hash, b.catalog_snapshot_hash);
    assert_eq!(
        b.states["approve"].owner.prompt.as_ref().unwrap().len(),
        2 * 1024 * 1024
    );
    assert_eq!(calls(), 2);
}

#[test]
fn portable_concurrent_results_remain_independent_and_duplicates_bounded() {
    let fixture = Fixture::new("portable-concurrent");
    let barrier = Arc::new(std::sync::Barrier::new(8));
    let workers: Vec<_> = (0..8)
        .map(|_| {
            let (workflow, catalog, path, barrier) = (
                fixture.workflow.clone(),
                fixture.catalog.clone(),
                fixture.source.clone(),
                Arc::clone(&barrier),
            );
            std::thread::spawn(move || {
                reset_calls();
                barrier.wait();
                let mut plan = compile_from_snapshot_json(&workflow, &catalog, &path).unwrap();
                let original = value(&plan);
                plan.states.get_mut("done").unwrap().label = "private mutation".into();
                (original, calls())
            })
        })
        .collect();
    let results: Vec<_> = workers
        .into_iter()
        .map(|worker| worker.join().unwrap())
        .collect();
    assert!(results
        .iter()
        .all(|(plan, count)| plan == &results[0].0 && *count <= 1));
    assert!((1..=8).contains(&results.iter().map(|(_, count)| count).sum::<usize>()));
    reset_calls();
    assert_eq!(value(&fixture.cached(&fixture.source)), results[0].0);
    assert_eq!(calls(), 0);
    let key = Key::new(&fixture.workflow, &fixture.catalog, &fixture.source).unwrap();
    let matching = CACHE
        .get()
        .unwrap()
        .lock()
        .unwrap()
        .entries
        .iter()
        .filter(|entry| entry.key.workflow == key.workflow && entry.key.catalog == key.catalog)
        .count();
    assert_eq!(matching, 1);
}

fn local_entry(plan: &RunPlan, path: &str) -> Entry {
    let key = Key::new(
        &plan.workflow_snapshot_json,
        &plan.catalog_snapshot_json,
        path,
    )
    .unwrap();
    let weight = weight(&key, plan).unwrap();
    Entry {
        key,
        plan: Arc::new(plan.clone()),
        weight,
    }
}

#[test]
fn portable_local_retention_and_unlearned_entries_obey_limits() {
    let fixture = Fixture::new("portable-local-bounds");
    let plan = fixture.cold(&fixture.source);
    let first = local_entry(&plan, "/local-bound-000/agents.yaml").key;
    let mut cache = Cache::new(MAX_ENTRIES, MAX_ENCODED_WEIGHT);
    for i in 0..=MAX_ENTRIES {
        cache.insert(local_entry(
            &plan,
            &format!("/local-bound-{i:03}/agents.yaml"),
        ));
    }
    assert_eq!(cache.entries.len(), MAX_ENTRIES);
    assert!(cache.get(&first).is_none());
    assert_eq!(
        cache.weight,
        cache.entries.iter().map(|entry| entry.weight).sum::<usize>()
    );
    assert!(cache.weight <= MAX_ENCODED_WEIGHT);
    let unit = local_entry(&plan, "/byte-bound-000/agents.yaml").weight;
    let mut bytes = Cache::new(MAX_ENTRIES, 2 * unit - 1);
    bytes.insert(local_entry(&plan, "/byte-bound-000/agents.yaml"));
    assert_eq!(
        bytes
            .insert(local_entry(&plan, "/byte-bound-001/agents.yaml"))
            .len(),
        1
    );
    assert_eq!(bytes.entries.len(), 1);
    assert!(bytes.weight <= 2 * unit - 1);
    let mut unlearned = Cache::new(MAX_ENTRIES, MAX_ENCODED_WEIGHT);
    unlearned.insert(local_entry(&plan, &fixture.source));
    let other = Key::new(&fixture.workflow, &fixture.catalog, &fixture.target).unwrap();
    assert!(
        unlearned.get(&other).is_none(),
        "raw format flag alone authorized shared lookup"
    );
}
