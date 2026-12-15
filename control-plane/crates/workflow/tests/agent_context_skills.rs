use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use workflow::{compiler, plan::RunPlan};

static FIXTURE_COUNTER: AtomicUsize = AtomicUsize::new(0);

const EXISTING_BUNDLES: [(&str, &str); 3] = [
    (
        "proposal-review-router",
        "examples/agents/skills/proposal-review-router/SKILL.md",
    ),
    (
        "code-implementation",
        "examples/agents/skills/code-implementation/SKILL.md",
    ),
    (
        "implementation-audit",
        "examples/agents/skills/implementation-audit/SKILL.md",
    ),
];

fn repository_root() -> PathBuf {
    std::env::current_dir()
        .unwrap()
        .ancestors()
        .find(|c| {
            c.join("examples/workflows/full-mvp-live.yaml").is_file()
                && c.join("control-plane/Cargo.toml").is_file()
        })
        .map(Path::to_path_buf)
        .expect("inside Chainworks repo")
}

struct FixtureDir(PathBuf);

impl FixtureDir {
    fn new() -> Self {
        let id = FIXTURE_COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "chainworks_agent_context_skills_{}_{}",
            std::process::id(),
            id
        ));
        fs::create_dir_all(&path).unwrap();
        Self(fs::canonicalize(path).unwrap())
    }

    fn write(&self, relative: &str, content: &str) -> PathBuf {
        let path = self.0.join(relative);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(&path, content).unwrap();
        path
    }
}

impl Drop for FixtureDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn workflow_yaml() -> &'static str {
    "workflow: {id: agent-context-skills-test, family: agent_context_skills_test}\ninitial_state: only_state\nstates:\n  only_state: {label: Only State, type: end, owner: lead}\n"
}

fn catalog_yaml(skill_ref: &str, extra_top_level: &str) -> String {
    format!(
        "schema_version: 1\n{extra_top_level}permission_profiles:\n  ORCH: {{}}\ncontracts:\n  LeadResolutionContract: {{format: json, required_fields: [resolution_mode]}}\nbackend_profiles:\n  test: {{provider: codex, model: test-model}}\nskills:\n  test_skill: {{type: external_skill, path: skills/test-skill}}\nagents:\n  - {{id: lead, system_role: lead, backend_profile: test, permission_profile: ORCH, lead_resolution_contract: LeadResolutionContract, skill_ref: {skill_ref}, prompt: Lead the run.}}\n"
    )
}

fn path_string(path: &Path) -> &str {
    path.to_str().expect("utf-8 fixture path")
}

fn sha256_hex(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn compile_fixture(root: &FixtureDir, catalog: &str) -> anyhow::Result<RunPlan> {
    let wf = root.write("workflow.yaml", workflow_yaml());
    let cat = root.write("catalog.yaml", catalog);
    compiler::compile(path_string(&wf), path_string(&cat))
}

fn fixture_v2_plan(skill_md: &str) -> (FixtureDir, RunPlan, Value) {
    let root = FixtureDir::new();
    root.write("skills/test-skill/SKILL.md", skill_md);
    let plan = compile_fixture(&root, &catalog_yaml("test_skill", "")).expect("v2 compile");
    let catalog: Value = serde_json::from_str(&plan.catalog_snapshot_json).unwrap();
    (root, plan, catalog)
}

fn recompile_snapshot(plan: &RunPlan, catalog: &Value, cat_path: &str) -> anyhow::Result<RunPlan> {
    compiler::compile_from_snapshot_json(
        &plan.workflow_snapshot_json,
        &serde_json::to_string(catalog).unwrap(),
        cat_path,
    )
}

#[derive(Debug, Deserialize)]
struct CatalogParitySource {
    skills: BTreeMap<String, serde_yaml::Value>,
    agents: Vec<CatalogParityAgentSource>,
}

#[derive(Debug, Deserialize)]
struct CatalogParityAgentSource {
    id: String,
    #[serde(default)]
    skill_ref: Option<String>,
    #[serde(default)]
    permission_profile: Option<String>,
    #[serde(default)]
    outputs: Vec<String>,
    #[serde(default)]
    output_contract: Option<String>,
    #[serde(default)]
    worktree_policy: Option<CatalogParityWorktreePolicy>,
}

#[derive(Debug, Deserialize)]
struct CatalogParityWorktreePolicy {
    #[serde(default)]
    write_enabled: bool,
}

#[derive(Debug, Deserialize)]
struct CatalogParityFixture {
    unrelated_skills_sha256: String,
    affected_agents: Vec<CatalogParityExpectedAgent>,
}

#[derive(Debug, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
struct CatalogParityExpectedAgent {
    agent_id: String,
    skill_ref: String,
    permission_profile: String,
    outputs: Vec<String>,
    output_contract: String,
    worktree_write_enabled: bool,
}

#[test]
fn active_catalog_preserves_affected_contracts_and_unrelated_skill_bytes() {
    let root = repository_root();
    let source: CatalogParitySource =
        serde_yaml::from_slice(&fs::read(root.join("examples/agents/agents.yaml")).unwrap())
            .unwrap();
    let fixture: CatalogParityFixture = serde_json::from_slice(
        &fs::read(root.join(
            "control-plane/crates/workflow/tests/fixtures/agent_context/catalog_parity.json",
        ))
        .unwrap(),
    )
    .unwrap();
    let affected = [
        (
            "proposal_review_router_skill",
            "skills/proposal-review-router",
        ),
        ("code_writer_core", "skills/code-implementation"),
        (
            "proposal_implementation_audit",
            "skills/implementation-audit",
        ),
        ("security_checker_core", "skills/security-review"),
        ("prepush_review_core", "skills/prepush-review"),
    ];
    let affected_ids: Vec<&str> = affected.iter().map(|(id, _)| *id).collect();

    let mut actual: Vec<_> = source
        .agents
        .iter()
        .filter_map(|a| {
            let sr = a.skill_ref.as_deref()?;
            affected_ids
                .contains(&sr)
                .then(|| CatalogParityExpectedAgent {
                    agent_id: a.id.clone(),
                    skill_ref: sr.to_string(),
                    permission_profile: a.permission_profile.clone().unwrap_or_default(),
                    outputs: a.outputs.clone(),
                    output_contract: a.output_contract.clone().unwrap_or_default(),
                    worktree_write_enabled: a
                        .worktree_policy
                        .as_ref()
                        .is_some_and(|p| p.write_enabled),
                })
        })
        .collect();
    let mut expected = fixture.affected_agents;
    actual.sort();
    expected.sort();
    assert_eq!(actual, expected, "affected agent contracts drifted");

    for (skill_id, expected_path) in affected {
        let skill = serde_json::to_value(&source.skills[skill_id]).unwrap();
        assert_eq!(skill["type"], "external_skill");
        assert_eq!(skill["path"], expected_path);
    }

    let unrelated: BTreeMap<_, _> = source
        .skills
        .iter()
        .filter(|(id, _)| !affected_ids.contains(&id.as_str()))
        .map(|(id, def)| (id.clone(), serde_json::to_value(def).unwrap()))
        .collect();
    assert_eq!(
        sha256_hex(&serde_json::to_vec(&unrelated).unwrap()),
        fixture.unrelated_skills_sha256,
        "unrelated skill definitions changed"
    );
}

fn yaml_json(path: &Path) -> Value {
    serde_json::to_value(
        serde_yaml::from_slice::<serde_yaml::Value>(&fs::read(path).unwrap()).unwrap(),
    )
    .unwrap()
}

fn selected_object_entries(source: &Value, field: &str, keys: &[&str]) -> Value {
    let obj = source[field].as_object().unwrap();
    Value::Object(
        keys.iter()
            .map(|k| ((*k).to_string(), obj[*k].clone()))
            .collect(),
    )
}

fn selected_agents(source: &Value, ids: &[&str]) -> Value {
    let agents = source["agents"].as_array().unwrap();
    Value::Object(
        ids.iter()
            .map(|id| {
                let agent = agents.iter().find(|a| a["id"] == **id).unwrap();
                ((*id).to_string(), agent.clone())
            })
            .collect(),
    )
}

fn selected_workflow_task(workflow: &Value, state_id: &str, task_name: &str) -> Value {
    let run = &workflow["states"][state_id]["run"];
    ["parallel", "sequence", "then"]
        .iter()
        .filter_map(|lane| run[*lane].as_array())
        .flatten()
        .find(|t| t["task"] == task_name)
        .cloned()
        .unwrap_or_else(|| panic!("task {task_name} must exist in {state_id}"))
}

fn current_review_skill_surface(root: &Path) -> Value {
    let catalog_path = root.join("examples/agents/agents.yaml");
    let catalog = yaml_json(&catalog_path);
    let mut workflow_tasks = serde_json::Map::new();

    for (wf_file, task_names) in [
        (
            "full-mvp-live.yaml",
            ["check_implementation_security", "prepush_review"],
        ),
        ("workflow.yaml", ["review_security", "review_before_push"]),
    ] {
        let wf_path = root.join("examples/workflows").join(wf_file);
        let wf = yaml_json(&wf_path);
        let plan = compiler::compile(path_string(&wf_path), path_string(&catalog_path)).unwrap();
        let state = &plan.states["state_9_implementation_reviewed"];
        for task_name in task_names {
            let mut src = selected_workflow_task(&wf, "state_9_implementation_reviewed", task_name);
            let ct = state
                .tasks
                .iter()
                .chain(&state.post_approval_tasks)
                .find(|t| t.task_name == task_name)
                .unwrap();
            let obj = src.as_object_mut().unwrap();
            obj.insert("compiled_phase".into(), json!(ct.phase));
            obj.insert("compiled_parallel".into(), json!(ct.parallel));
            workflow_tasks.insert(
                format!("{wf_file}:state_9_implementation_reviewed:{task_name}"),
                src,
            );
        }
    }

    let existing_bundle_sha256: serde_json::Map<_, _> = EXISTING_BUNDLES
        .into_iter()
        .map(|(id, rel)| {
            (
                id.to_string(),
                json!(sha256_hex(&fs::read(root.join(rel)).unwrap())),
            )
        })
        .collect();

    json!({
        "inline_skill_definitions": selected_object_entries(&catalog, "skills", &["security_checker_core", "prepush_review_core"]),
        "agents": selected_agents(&catalog, &["security_checker", "prepush_code_reviewer"]),
        "backend_profiles": selected_object_entries(&catalog, "backend_profiles", &["claude_security_high", "claude_prepush_medium", "antigravity_prepush"]),
        "permission_profiles": selected_object_entries(&catalog, "permission_profiles", &["RO_VERIFY", "RO_PREPUSH_VERIFY"]),
        "workflow_tasks": workflow_tasks,
        "existing_bundle_sha256": existing_bundle_sha256,
    })
}

fn expected_migrated_review_surface(mut surface: Value) -> Value {
    surface["inline_skill_definitions"]["security_checker_core"] =
        json!({"type": "external_skill", "path": "skills/security-review"});
    surface["inline_skill_definitions"]["prepush_review_core"] =
        json!({"type": "external_skill", "path": "skills/prepush-review"});
    surface["agents"]["security_checker"]["prompt"] = json!(
        "Review the current implementation using the frozen security-review procedure and declared evidence.\nApply only the authority and outputs declared by the assignment.\nOutput only the declared security report contract."
    );
    surface["agents"]["prepush_code_reviewer"]["prompt"] = json!(
        "Perform the final code review using the frozen prepush-review procedure and declared evidence.\nApply only the authority and outputs declared by the assignment.\nOutput only the declared pre-push review contract."
    );
    for pid in ["claude_security_high", "claude_prepush_medium"] {
        let p = surface["backend_profiles"][pid].as_object_mut().unwrap();
        assert_eq!(p["model"], "opus");
        p.insert("model".into(), json!("claude-opus-5-5"));
        p.remove("effort");
        p.remove("temperature");
    }
    surface["agents"]["prepush_code_reviewer"]["backend_profile"] = json!("antigravity_prepush");
    surface["backend_profiles"]["antigravity_prepush"] = json!({
        "provider": "antigravity_acp", "model": "gemini-4-hydrogen", "effort": "high",
        "max_turns": 12, "structured_output": "required", "mcp": [], "runtime_profile": "antigravity_cli_acp",
    });
    let ro = &mut surface["permission_profiles"]["RO_VERIFY"];
    let cmds = ro["shell"]["allow"].as_array_mut().unwrap();
    for (action, gate) in [("build", "build"), ("test", "fast")] {
        let prev = json!(format!(
            "xcodebuild -project \"Chainworks Forge.xcodeproj\" -scheme \"Chainworks Forge\" -destination \"platform=macOS\" {action}"
        ));
        *cmds.iter_mut().find(|c| **c == prev).unwrap() =
            json!(format!("./scripts/test-gate.sh {gate}"));
    }
    ro["xcode_headless"] =
        json!({"read": true, "gates": ["build", "fast", "full", "guardrails", "list"]});
    surface["workflow_tasks"]
        ["full-mvp-live.yaml:state_9_implementation_reviewed:check_implementation_security"]
        ["inputs"] = json!([
        "approved_proposal",
        "implementation_progress",
        "changed_files_manifest",
        "tests_result"
    ]);
    surface["workflow_tasks"]
        ["full-mvp-live.yaml:state_9_implementation_reviewed:prepush_review"]["inputs"] = json!([
        "approved_proposal",
        "implementation_progress",
        "changed_files_manifest",
        "tests_result",
        "audit_report",
        "security_report"
    ]);
    surface
}

fn assert_review_surface_matches(expected: &Value, actual: &Value) -> Result<(), String> {
    (expected == actual)
        .then_some(())
        .ok_or_else(|| "security/prepush migration surface drifted".to_string())
}

#[test]
fn security_and_prepush_migration_preserves_complete_before_state() {
    let root = repository_root();
    let before: Value = serde_json::from_slice(
        &fs::read(root.join(
            "control-plane/crates/workflow/tests/fixtures/agent_context/security_prepush_before_state.json",
        ))
        .unwrap(),
    )
    .unwrap();
    let expected = expected_migrated_review_surface(before);
    assert_review_surface_matches(&expected, &current_review_skill_surface(&root)).unwrap();

    let mut pointers: Vec<String> = Vec::new();
    for agent in ["security_checker", "prepush_code_reviewer"] {
        for field in [
            "backend_profile",
            "permission_profile",
            "required_tools/0",
            "inputs/0",
            "outputs/0",
            "output_contract",
            "requires_human_approval",
        ] {
            pointers.push(format!("/agents/{agent}/{field}"));
        }
    }
    for p in [
        "/backend_profiles/claude_security_high/provider",
        "/backend_profiles/claude_security_high/model",
        "/backend_profiles/claude_security_high/mcp/0",
        "/backend_profiles/claude_prepush_medium/provider",
        "/backend_profiles/claude_prepush_medium/model",
        "/backend_profiles/claude_prepush_medium/mcp",
        "/backend_profiles/antigravity_prepush/provider",
        "/backend_profiles/antigravity_prepush/model",
        "/backend_profiles/antigravity_prepush/effort",
        "/backend_profiles/antigravity_prepush/mcp",
        "/permission_profiles/RO_VERIFY/git/status",
        "/permission_profiles/RO_VERIFY/filesystem/write/0",
        "/permission_profiles/RO_VERIFY/xcode_headless/read",
        "/permission_profiles/RO_VERIFY/xcode_headless/gates/0",
        "/permission_profiles/RO_PREPUSH_VERIFY/git/status",
        "/permission_profiles/RO_PREPUSH_VERIFY/filesystem/write/0",
    ] {
        pointers.push(p.to_string());
    }
    for task_key in [
        "full-mvp-live.yaml:state_9_implementation_reviewed:check_implementation_security",
        "full-mvp-live.yaml:state_9_implementation_reviewed:prepush_review",
        "workflow.yaml:state_9_implementation_reviewed:review_security",
        "workflow.yaml:state_9_implementation_reviewed:review_before_push",
    ] {
        for field in ["task", "inputs/0", "compiled_phase", "compiled_parallel"] {
            pointers.push(format!("/workflow_tasks/{task_key}/{field}"));
        }
    }
    for ptr in &pointers {
        let mut mutated = expected.clone();
        *mutated
            .pointer_mut(ptr)
            .unwrap_or_else(|| panic!("missing {ptr}")) = json!("mutated");
        assert!(
            assert_review_surface_matches(&expected, &mutated).is_err(),
            "{ptr}"
        );
    }
    for pid in ["claude_security_high", "claude_prepush_medium"] {
        for field in ["effort", "temperature"] {
            let mut mutated = expected.clone();
            mutated["backend_profiles"][pid][field] = json!("unsupported");
            assert!(assert_review_surface_matches(&expected, &mutated).is_err());
        }
    }
    for agent_id in ["security_checker", "prepush_code_reviewer"] {
        let mut mutated = expected.clone();
        mutated["agents"][agent_id]
            .as_object_mut()
            .unwrap()
            .insert("worktree_policy".into(), json!({"write_enabled": true}));
        assert!(assert_review_surface_matches(&expected, &mutated).is_err());
    }
    for (bundle, rel) in EXISTING_BUNDLES {
        let mut bytes = fs::read(root.join(rel)).unwrap();
        let expected_digest = expected["existing_bundle_sha256"][bundle].as_str().unwrap();
        assert_eq!(sha256_hex(&bytes), expected_digest);
        bytes[0] ^= 1;
        assert_ne!(sha256_hex(&bytes), expected_digest);
    }
}

#[test]
fn active_security_and_prepush_bundles_are_strict_single_file_documents() {
    let root = repository_root();
    for (rel, expected_name) in [
        ("examples/agents/skills/security-review", "security-review"),
        ("examples/agents/skills/prepush-review", "prepush-review"),
    ] {
        let dir = root.join(rel);
        let entries: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(entries, ["SKILL.md"]);
        let skill_path = dir.join("SKILL.md");
        let meta = fs::symlink_metadata(&skill_path).unwrap();
        assert!(meta.file_type().is_file() && !meta.file_type().is_symlink());
        let bytes = fs::read(&skill_path).unwrap();
        assert!(bytes.len() <= 65_536);
        let text = std::str::from_utf8(&bytes).unwrap();
        assert!(
            text.lines().count() <= 500
                && text.contains(&format!("name: {expected_name}"))
                && !text.contains("allowed-tools")
        );
    }
    compiler::compile(
        path_string(&root.join("examples/workflows/full-mvp-live.yaml")),
        path_string(&root.join("examples/agents/agents.yaml")),
    )
    .expect("strict bundles compile");
}

#[test]
fn security_and_prepush_frozen_bundles_ignore_live_source_drift() {
    let root = repository_root();
    let initial = compiler::compile(
        path_string(&root.join("examples/workflows/full-mvp-live.yaml")),
        path_string(&root.join("examples/agents/agents.yaml")),
    )
    .unwrap();
    let catalog: Value = serde_json::from_str(&initial.catalog_snapshot_json).unwrap();
    for (skill_id, rel) in [
        (
            "security_checker_core",
            "examples/agents/skills/security-review/SKILL.md",
        ),
        (
            "prepush_review_core",
            "examples/agents/skills/prepush-review/SKILL.md",
        ),
    ] {
        let expected_bytes = fs::read(root.join(rel)).unwrap();
        let bundle = &catalog["chainworks_compiled"]["skill_bundles"][skill_id];
        assert_eq!(
            bundle["skill_md"].as_str().unwrap().as_bytes(),
            expected_bytes
        );
        assert_eq!(bundle["skill_bundle_sha256"], sha256_hex(&expected_bytes));
    }

    let missing_cat = std::env::temp_dir()
        .join("chainworks-agent-context-missing-security-prepush")
        .join("catalog.yaml");
    let frozen = compiler::compile_from_snapshot_json(
        &initial.workflow_snapshot_json,
        &initial.catalog_snapshot_json,
        path_string(&missing_cat),
    )
    .unwrap();
    fn task_agent<'a>(p: &'a RunPlan, task_name: &str) -> &'a workflow::plan::ResolvedAgent {
        &p.states["state_9_implementation_reviewed"]
            .tasks
            .iter()
            .find(|t| t.task_name == task_name)
            .unwrap()
            .agent
    }
    for task_name in ["check_implementation_security", "prepush_review"] {
        let (ia, fa) = (
            task_agent(&initial, task_name),
            task_agent(&frozen, task_name),
        );
        assert_eq!(fa.skill_snapshot_hash, ia.skill_snapshot_hash);
        assert_eq!(
            fa.resolved_skill.as_ref().map(|s| &s.injected_content),
            ia.resolved_skill.as_ref().map(|s| &s.injected_content)
        );
    }

    for skill_id in ["security_checker_core", "prepush_review_core"] {
        for (field, mutate) in [
            ("skill_md", |v: &Value| {
                json!(format!("{}\nmutation", v.as_str().unwrap()))
            }),
            ("skill_bundle_sha256", |_: &Value| json!("0".repeat(64))),
        ] as [(&str, fn(&Value) -> Value); 2]
        {
            let mut mutated = catalog.clone();
            let cur = mutated["chainworks_compiled"]["skill_bundles"][skill_id][field].clone();
            mutated["chainworks_compiled"]["skill_bundles"][skill_id][field] = mutate(&cur);
            let err =
                recompile_snapshot(&initial, &mutated, path_string(&missing_cat)).unwrap_err();
            assert!(format!("{err:#}").contains("digest mismatch"));
        }
    }
}

#[test]
fn initial_compile_embeds_valid_external_skill_in_catalog_v2() {
    let skill_md = "---\nname: test-skill\ndescription: Applies the test procedure when compiling a run.\n---\nPerform the exact test procedure.\n";
    let (_root, plan, catalog) = fixture_v2_plan(skill_md);
    assert_eq!(catalog["catalog_snapshot_format_version"], 2);
    assert_eq!(
        catalog["chainworks_compiled"]["mission_context_version"],
        "agent_mission_context_v1"
    );
    assert_eq!(
        catalog["chainworks_compiled"]["skill_bundles"]["test_skill"]["skill_md"],
        skill_md
    );
    assert_eq!(
        catalog["chainworks_compiled"]["skill_bundles"]["test_skill"]["skill_bundle_sha256"],
        sha256_hex(skill_md.as_bytes())
    );
    let owner = &plan.states["only_state"].owner;
    let content = &owner.resolved_skill.as_ref().unwrap().injected_content;
    assert!(
        content.contains("Perform the exact test procedure.") && !content.contains("description:")
    );
    assert_eq!(owner.skill_snapshot_hash.as_deref().map(str::len), Some(64));
}

#[test]
fn bundle_and_role_specialization_mutations_change_declared_hashes() {
    let (root, base, base_cat) = fixture_v2_plan(
        "---\nname: test-skill\ndescription: Mutable test procedure.\n---\nProcedure revision one.\n",
    );
    let base_hash = base.states["only_state"]
        .owner
        .skill_snapshot_hash
        .clone()
        .unwrap();
    let base_bundle_hash = base_cat["chainworks_compiled"]["skill_bundles"]["test_skill"]
        ["skill_bundle_sha256"]
        .as_str()
        .unwrap()
        .to_string();

    root.write(
        "skills/test-skill/SKILL.md",
        "---\nname: test-skill\ndescription: Mutable test procedure.\n---\nProcedure revision two.\n",
    );
    let mutated = compile_fixture(&root, &catalog_yaml("test_skill", "")).unwrap();
    let mutated_cat: Value = serde_json::from_str(&mutated.catalog_snapshot_json).unwrap();
    assert_ne!(
        mutated.states["only_state"]
            .owner
            .skill_snapshot_hash
            .as_deref(),
        Some(base_hash.as_str())
    );
    assert_ne!(
        mutated_cat["chainworks_compiled"]["skill_bundles"]["test_skill"]["skill_bundle_sha256"]
            .as_str(),
        Some(base_bundle_hash.as_str())
    );

    let role_cat = |role: &str| {
        format!(
            "schema_version: 1\npermission_profiles:\n  ORCH: {{}}\ncontracts:\n  LeadResolutionContract: {{format: json, required_fields: [resolution_mode]}}\nbackend_profiles:\n  test: {{provider: codex, model: test-model}}\nskills:\n  proposal_review_router_skill: {{type: inline_skill, description: Review the proposal.}}\nagents:\n  - {{id: lead, system_role: lead, backend_profile: test, permission_profile: ORCH, lead_resolution_contract: LeadResolutionContract, skill_ref: proposal_review_router_skill, skill_role: {role}, prompt: Lead the run.}}\n"
        )
    };
    let arch = compile_fixture(&root, &role_cat("architect")).unwrap();
    let po = compile_fixture(&root, &role_cat("product_owner")).unwrap();
    assert_ne!(
        arch.states["only_state"].owner.skill_snapshot_hash,
        po.states["only_state"].owner.skill_snapshot_hash
    );
}

#[test]
fn initial_compile_rejects_author_supplied_compiler_extension() {
    let root = FixtureDir::new();
    root.write(
        "skills/test-skill/SKILL.md",
        "---\nname: test-skill\ndescription: Test procedure.\n---\nDo the test.\n",
    );
    let injected = "chainworks_compiled:\n  schema_version: 1\n  mission_context_version: agent_mission_context_v1\n  skill_bundles: {}\n";
    let err = compile_fixture(&root, &catalog_yaml("test_skill", injected))
        .unwrap_err()
        .to_string();
    assert!(err.contains("chainworks_compiled"), "{err}");
}

#[test]
fn declared_unknown_skill_fails_compilation() {
    let root = FixtureDir::new();
    let err = compile_fixture(&root, &catalog_yaml("missing_skill", ""))
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("missing_skill") && err.contains("not found"),
        "{err}"
    );
}

#[test]
fn frozen_v2_recompile_uses_embedded_skill_after_source_is_removed() {
    let (root, initial, _) = fixture_v2_plan(
        "---\nname: test-skill\ndescription: Stable frozen procedure.\n---\nUse frozen bytes only.\n",
    );
    let cat_path = root.0.join("catalog.yaml");
    let injected = |p: &RunPlan| {
        p.states["only_state"]
            .owner
            .resolved_skill
            .as_ref()
            .map(|s| s.injected_content.clone())
    };

    root.write("skills/test-skill/SKILL.md", "---\nname: test-skill\ndescription: Mutated live procedure.\n---\nDo not use these changed bytes.\n");
    let changed = compiler::compile_from_snapshot_json(
        &initial.workflow_snapshot_json,
        &initial.catalog_snapshot_json,
        path_string(&cat_path),
    )
    .unwrap();
    assert_eq!(injected(&changed), injected(&initial));

    fs::remove_dir_all(root.0.join("skills")).unwrap();
    let frozen = compiler::compile_from_snapshot_json(
        &initial.workflow_snapshot_json,
        &initial.catalog_snapshot_json,
        path_string(&cat_path),
    )
    .unwrap();
    assert_eq!(
        frozen.mission_context_version.as_deref(),
        Some("agent_mission_context_v1")
    );
    assert_eq!(
        frozen.states["only_state"].owner.skill_snapshot_hash,
        initial.states["only_state"].owner.skill_snapshot_hash
    );
    assert_eq!(injected(&frozen), injected(&initial));
}

#[test]
fn frozen_v2_rejects_corrupted_bundle_digest() {
    let (root, plan, mut catalog) = fixture_v2_plan(
        "---\nname: test-skill\ndescription: Stable frozen procedure.\n---\nUse frozen bytes only.\n",
    );
    catalog["chainworks_compiled"]["skill_bundles"]["test_skill"]["skill_bundle_sha256"] =
        json!("0".repeat(64));
    let err = format!(
        "{:#}",
        recompile_snapshot(&plan, &catalog, path_string(&root.0.join("catalog.yaml"))).unwrap_err()
    );
    assert!(err.contains("digest mismatch"), "{err}");
}

#[test]
fn frozen_catalog_preserves_inline_legacy_and_rejects_external_without_embedded_bytes() {
    let (root, plan, original) = fixture_v2_plan(
        "---\nname: test-skill\ndescription: Legacy procedure source.\n---\nLegacy prompt bytes.\n",
    );
    for version in [None, Some(1)] {
        let mut legacy = original.clone();
        let obj = legacy.as_object_mut().unwrap();
        obj.remove("chainworks_compiled");
        match version {
            Some(v) => {
                obj.insert("catalog_snapshot_format_version".into(), v.into());
            }
            None => {
                obj.remove("catalog_snapshot_format_version");
            }
        }
        let err = format!(
            "{:#}",
            recompile_snapshot(&plan, &legacy, path_string(&root.0.join("catalog.yaml")))
                .unwrap_err()
        );
        assert!(
            err.contains("legacy frozen catalog cannot reference external skill"),
            "{err}"
        );

        legacy["skills"]["test_skill"] =
            json!({"type": "inline_skill", "description": "Historical inline procedure bytes."});
        let compiled = recompile_snapshot(&plan, &legacy, "/must/not/read/catalog.yaml").unwrap();
        assert_eq!(compiled.mission_context_version, None);
        assert!(compiled.states["only_state"]
            .owner
            .resolved_skill
            .as_ref()
            .unwrap()
            .injected_content
            .contains("Historical inline procedure bytes."));
    }
}

#[test]
fn frozen_catalog_rejects_mixed_and_unknown_versions() {
    let (root, plan, original) =
        fixture_v2_plan("---\nname: test-skill\ndescription: Frozen procedure.\n---\nDo work.\n");
    let cat_path = path_string(&root.0.join("catalog.yaml")).to_string();
    let mut mixed = original.clone();
    mixed
        .as_object_mut()
        .unwrap()
        .remove("catalog_snapshot_format_version");
    assert!(recompile_snapshot(&plan, &mixed, &cat_path)
        .unwrap_err()
        .to_string()
        .contains("frozen_snapshot_contract_incompatible"));

    let mut unknown = original;
    unknown["catalog_snapshot_format_version"] = json!(3);
    assert!(recompile_snapshot(&plan, &unknown, &cat_path)
        .unwrap_err()
        .to_string()
        .contains("unsupported catalog snapshot format version 3"));
}

#[test]
fn frozen_catalog_version_extension_matrix_is_exhaustive() {
    let (root, plan, v2) =
        fixture_v2_plan("---\nname: test-skill\ndescription: Matrix procedure.\n---\nDo work.\n");
    let ext = v2["chainworks_compiled"].clone();
    let cat_path = path_string(&root.0.join("catalog.yaml")).to_string();

    for version in [None, Some(1), Some(2), Some(3)] {
        for has_ext in [false, true] {
            let mut candidate = v2.clone();
            let obj = candidate.as_object_mut().unwrap();
            match version {
                Some(v) => {
                    obj.insert("catalog_snapshot_format_version".into(), v.into());
                }
                None => {
                    obj.remove("catalog_snapshot_format_version");
                }
            }
            if has_ext {
                obj.insert("chainworks_compiled".into(), ext.clone());
            } else {
                obj.remove("chainworks_compiled");
            }
            let res = recompile_snapshot(&plan, &candidate, &cat_path);
            assert_eq!(
                res.is_ok(),
                matches!((version, has_ext), (Some(2), true)),
                "v={version:?}, ext={has_ext}: {res:?}"
            );
        }
    }

    let mut malformed = v2;
    malformed["chainworks_compiled"]["mission_context_version"] = json!("unknown_context_version");
    assert!(recompile_snapshot(&plan, &malformed, &cat_path).is_err());
}

#[test]
fn strict_bundle_rejects_auxiliary_entry_and_allowed_tools() {
    let root = FixtureDir::new();
    root.write(
        "skills/test-skill/SKILL.md",
        "---\nname: test-skill\ndescription: Strict procedure.\n---\nDo work.\n",
    );
    root.write("skills/test-skill/extra.md", "not allowed\n");
    assert!(format!(
        "{:#}",
        compile_fixture(&root, &catalog_yaml("test_skill", "")).unwrap_err()
    )
    .contains("exactly one"));

    fs::remove_file(root.0.join("skills/test-skill/extra.md")).unwrap();
    root.write("skills/test-skill/SKILL.md", "---\nname: test-skill\ndescription: Strict procedure.\nallowed-tools: Read\n---\nDo work.\n");
    assert!(format!(
        "{:#}",
        compile_fixture(&root, &catalog_yaml("test_skill", "")).unwrap_err()
    )
    .contains("allowed-tools"));
}

#[test]
fn strict_bundle_rejects_oversized_malformed_and_non_utf8_documents() {
    let root = FixtureDir::new();
    let oversized = format!(
        "---\nname: test-skill\ndescription: Oversized procedure.\n---\n{}",
        "x".repeat(65_536)
    );
    for (bytes, expected) in [
        (oversized.as_bytes(), "exceeds 65536 bytes"),
        (
            b"---\nname: test-skill\ndescription: Unclosed procedure.\nDo work.\n".as_slice(),
            "frontmatter is not closed",
        ),
        (
            b"---\nname: test-skill\ndescription: Invalid UTF-8.\n---\n\xff\n".as_slice(),
            "valid UTF-8",
        ),
    ] {
        let p = root.0.join("skills/test-skill/SKILL.md");
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(&p, bytes).unwrap();
        let err = format!(
            "{:#}",
            compile_fixture(&root, &catalog_yaml("test_skill", "")).unwrap_err()
        );
        assert!(err.contains(expected), "{expected}: {err}");
    }
}

#[cfg(unix)]
#[test]
fn strict_bundle_rejects_symlinked_skill_file_and_parent_escape() {
    use std::os::unix::fs::symlink;

    let root = FixtureDir::new();
    let outside = root.write(
        "outside.md",
        "---\nname: test-skill\ndescription: Outside procedure.\n---\nDo work.\n",
    );
    fs::create_dir_all(root.0.join("skills/test-skill")).unwrap();
    symlink(&outside, root.0.join("skills/test-skill/SKILL.md")).unwrap();
    assert!(compile_fixture(&root, &catalog_yaml("test_skill", "")).is_err());

    let escaping =
        catalog_yaml("test_skill", "").replace("path: skills/test-skill", "path: ../outside-skill");
    assert!(
        format!("{:#}", compile_fixture(&root, &escaping).unwrap_err()).contains("may not contain")
    );
}
