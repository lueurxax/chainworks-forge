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
        let name = format!(
            "chainworks_agent_context_skills_{}_{id}",
            std::process::id()
        );
        let p = std::env::temp_dir().join(name);
        fs::create_dir_all(&p).unwrap();
        Self(fs::canonicalize(p).unwrap())
    }

    fn write(&self, rel: &str, content: &str) -> PathBuf {
        let path = self.0.join(rel);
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

fn catalog_yaml(skill_ref: &str, extra: &str) -> String {
    format!("schema_version: 1\n{extra}permission_profiles:\n  ORCH: {{}}\ncontracts:\n  LeadResolutionContract: {{format: json, required_fields: [resolution_mode]}}\nbackend_profiles:\n  test: {{provider: codex, model: test-model}}\nskills:\n  test_skill: {{type: external_skill, path: skills/test-skill}}\nagents:\n  - {{id: lead, system_role: lead, backend_profile: test, permission_profile: ORCH, lead_resolution_contract: LeadResolutionContract, skill_ref: {skill_ref}, prompt: Lead the run.}}\n")
}

fn path_str(p: &Path) -> &str {
    p.to_str().expect("utf-8 fixture path")
}

fn sha256_hex(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn compile_full_mvp(root: &Path) -> RunPlan {
    let wf = root.join("examples/workflows/full-mvp-live.yaml");
    let cat = root.join("examples/agents/agents.yaml");
    compiler::compile(path_str(&wf), path_str(&cat)).expect("strict bundles compile")
}

fn compile_fixture(root: &FixtureDir, catalog: &str) -> anyhow::Result<RunPlan> {
    let wf = root.write("workflow.yaml", workflow_yaml());
    let cat = root.write("catalog.yaml", catalog);
    compiler::compile(path_str(&wf), path_str(&cat))
}

fn fixture_err(root: &FixtureDir, catalog: &str) -> String {
    format!("{:#}", compile_fixture(root, catalog).unwrap_err())
}

fn skill_doc(desc: &str, body: &str) -> String {
    format!("---\nname: test-skill\ndescription: {desc}\n---\n{body}\n")
}

fn fixture_v2_plan(skill_md: &str) -> (FixtureDir, RunPlan, Value) {
    let root = FixtureDir::new();
    root.write("skills/test-skill/SKILL.md", skill_md);
    let plan = compile_fixture(&root, &catalog_yaml("test_skill", "")).expect("v2 compile");
    let catalog: Value = serde_json::from_str(&plan.catalog_snapshot_json).unwrap();
    (root, plan, catalog)
}

fn recompile_snapshot(plan: &RunPlan, catalog: &Value, cat_path: &str) -> anyhow::Result<RunPlan> {
    let cat = serde_json::to_string(catalog).unwrap();
    compiler::compile_from_snapshot_json(&plan.workflow_snapshot_json, &cat, cat_path)
}

fn owner_injected(plan: &RunPlan) -> Option<&str> {
    plan.states["only_state"]
        .owner
        .resolved_skill
        .as_ref()
        .map(|s| s.injected_content.as_str())
}

fn bundle_val<'a>(cat: &'a Value, id: &str) -> &'a Value {
    &cat["chainworks_compiled"]["skill_bundles"][id]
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
    let src_bytes = fs::read(root.join("examples/agents/agents.yaml")).unwrap();
    let src: CatalogParitySource = serde_yaml::from_slice(&src_bytes).unwrap();
    let fix_p =
        root.join("control-plane/crates/workflow/tests/fixtures/agent_context/catalog_parity.json");
    let fix: CatalogParityFixture = serde_json::from_slice(&fs::read(fix_p).unwrap()).unwrap();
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
    let ids: Vec<&str> = affected.iter().map(|(id, _)| *id).collect();
    let mut actual: Vec<_> = src
        .agents
        .iter()
        .filter_map(|a| {
            let sr = a.skill_ref.as_deref()?;
            ids.contains(&sr).then(|| CatalogParityExpectedAgent {
                agent_id: a.id.clone(),
                skill_ref: sr.to_string(),
                permission_profile: a.permission_profile.clone().unwrap_or_default(),
                outputs: a.outputs.clone(),
                output_contract: a.output_contract.clone().unwrap_or_default(),
                worktree_write_enabled: a.worktree_policy.as_ref().is_some_and(|p| p.write_enabled),
            })
        })
        .collect();
    let mut expected = fix.affected_agents;
    actual.sort();
    expected.sort();
    assert_eq!(actual, expected, "affected agent contracts drifted");

    for (sid, path) in affected {
        let skill = serde_json::to_value(&src.skills[sid]).unwrap();
        assert_eq!(skill["type"], "external_skill");
        assert_eq!(skill["path"], path);
    }
    let unrelated: BTreeMap<_, _> = src
        .skills
        .iter()
        .filter(|(id, _)| !ids.contains(&id.as_str()))
        .map(|(id, def)| (id.clone(), serde_json::to_value(def).unwrap()))
        .collect();
    assert_eq!(
        sha256_hex(&serde_json::to_vec(&unrelated).unwrap()),
        fix.unrelated_skills_sha256
    );
}

fn yaml_json(path: &Path) -> Value {
    let raw: serde_yaml::Value = serde_yaml::from_slice(&fs::read(path).unwrap()).unwrap();
    serde_json::to_value(raw).unwrap()
}

fn pick_obj(src: &Value, field: &str, keys: &[&str]) -> Value {
    let obj = src[field].as_object().unwrap();
    Value::Object(
        keys.iter()
            .map(|k| ((*k).into(), obj[*k].clone()))
            .collect(),
    )
}

fn pick_agents(src: &Value, ids: &[&str]) -> Value {
    let arr = src["agents"].as_array().unwrap();
    let pairs = ids.iter().map(|id| {
        (
            (*id).into(),
            arr.iter().find(|a| a["id"] == **id).unwrap().clone(),
        )
    });
    Value::Object(pairs.collect())
}

fn selected_workflow_task(wf: &Value, state_id: &str, task_name: &str) -> Value {
    let run = &wf["states"][state_id]["run"];
    ["parallel", "sequence", "then"]
        .iter()
        .filter_map(|lane| run[*lane].as_array())
        .flatten()
        .find(|t| t["task"] == task_name)
        .cloned()
        .unwrap_or_else(|| panic!("task {task_name} must exist in {state_id}"))
}

fn current_review_skill_surface(root: &Path) -> Value {
    let cat_path = root.join("examples/agents/agents.yaml");
    let catalog = yaml_json(&cat_path);
    let mut workflow_tasks = serde_json::Map::new();
    for (wf_file, tasks) in [
        (
            "full-mvp-live.yaml",
            ["check_implementation_security", "prepush_review"],
        ),
        ("workflow.yaml", ["review_security", "review_before_push"]),
    ] {
        let wf_path = root.join("examples/workflows").join(wf_file);
        let wf = yaml_json(&wf_path);
        let plan = compiler::compile(path_str(&wf_path), path_str(&cat_path)).unwrap();
        let state = &plan.states["state_9_implementation_reviewed"];
        for task_name in tasks {
            let mut src = selected_workflow_task(&wf, "state_9_implementation_reviewed", task_name);
            let mut iter = state.tasks.iter().chain(&state.post_approval_tasks);
            let ct = iter.find(|t| t.task_name == task_name).unwrap();
            let obj = src.as_object_mut().unwrap();
            obj.insert("compiled_phase".into(), json!(ct.phase));
            obj.insert("compiled_parallel".into(), json!(ct.parallel));
            workflow_tasks.insert(
                format!("{wf_file}:state_9_implementation_reviewed:{task_name}"),
                src,
            );
        }
    }
    let bundles: serde_json::Map<_, _> = EXISTING_BUNDLES
        .into_iter()
        .map(|(id, rel)| {
            (
                id.into(),
                json!(sha256_hex(&fs::read(root.join(rel)).unwrap())),
            )
        })
        .collect();
    json!({
        "inline_skill_definitions": pick_obj(&catalog, "skills", &["security_checker_core", "prepush_review_core"]),
        "agents": pick_agents(&catalog, &["security_checker", "prepush_code_reviewer"]),
        "backend_profiles": pick_obj(&catalog, "backend_profiles", &["claude_security_high", "claude_prepush_medium", "antigravity_prepush"]),
        "permission_profiles": pick_obj(&catalog, "permission_profiles", &["RO_VERIFY", "RO_PREPUSH_VERIFY"]),
        "workflow_tasks": workflow_tasks,
        "existing_bundle_sha256": bundles,
    })
}

fn expected_migrated_review_surface(mut s: Value) -> Value {
    s["inline_skill_definitions"]["security_checker_core"] =
        json!({"type": "external_skill", "path": "skills/security-review"});
    s["inline_skill_definitions"]["prepush_review_core"] =
        json!({"type": "external_skill", "path": "skills/prepush-review"});
    s["agents"]["security_checker"]["prompt"] = json!("Review the current implementation using the frozen security-review procedure and declared evidence.\nApply only the authority and outputs declared by the assignment.\nOutput only the declared security report contract.");
    s["agents"]["prepush_code_reviewer"]["prompt"] = json!("Perform the final code review using the frozen prepush-review procedure and declared evidence.\nApply only the authority and outputs declared by the assignment.\nOutput only the declared pre-push review contract.");
    for pid in ["claude_security_high", "claude_prepush_medium"] {
        let p = s["backend_profiles"][pid].as_object_mut().unwrap();
        assert_eq!(p["model"], "opus");
        p.insert("model".into(), json!("claude-opus-5-5"));
        p.remove("effort");
        p.remove("temperature");
    }
    s["agents"]["prepush_code_reviewer"]["backend_profile"] = json!("antigravity_prepush");
    s["backend_profiles"]["antigravity_prepush"] = json!({
        "provider": "antigravity_acp", "model": "gemini-4-hydrogen", "effort": "high",
        "max_turns": 12, "structured_output": "required", "mcp": [], "runtime_profile": "antigravity_cli_acp",
    });
    let ro = &mut s["permission_profiles"]["RO_VERIFY"];
    let cmds = ro["shell"]["allow"].as_array_mut().unwrap();
    for (action, gate) in [("build", "build"), ("test", "fast")] {
        let prev = json!(format!("xcodebuild -project \"Chainworks Forge.xcodeproj\" -scheme \"Chainworks Forge\" -destination \"platform=macOS\" {action}"));
        *cmds.iter_mut().find(|c| **c == prev).unwrap() =
            json!(format!("./scripts/test-gate.sh {gate}"));
    }
    ro["xcode_headless"] =
        json!({"read": true, "gates": ["build", "fast", "full", "guardrails", "list"]});
    let sec_k = "full-mvp-live.yaml:state_9_implementation_reviewed:check_implementation_security";
    let pre_k = "full-mvp-live.yaml:state_9_implementation_reviewed:prepush_review";
    s["workflow_tasks"][sec_k]["inputs"] = json!([
        "approved_proposal",
        "implementation_progress",
        "changed_files_manifest",
        "tests_result"
    ]);
    s["workflow_tasks"][pre_k]["inputs"] = json!([
        "approved_proposal",
        "implementation_progress",
        "changed_files_manifest",
        "tests_result",
        "audit_report",
        "security_report"
    ]);
    s
}

fn assert_surface_eq(expected: &Value, actual: &Value) -> Result<(), String> {
    (expected == actual)
        .then_some(())
        .ok_or_else(|| "security/prepush migration surface drifted".into())
}

#[test]
fn security_and_prepush_migration_preserves_complete_before_state() {
    let root = repository_root();
    let path = root.join("control-plane/crates/workflow/tests/fixtures/agent_context/security_prepush_before_state.json");
    let before: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
    let expected = expected_migrated_review_surface(before);
    assert_surface_eq(&expected, &current_review_skill_surface(&root)).unwrap();

    let mut ptrs: Vec<String> = Vec::new();
    let a_fields = [
        "backend_profile",
        "permission_profile",
        "required_tools/0",
        "inputs/0",
        "outputs/0",
        "output_contract",
        "requires_human_approval",
    ];
    for a in ["security_checker", "prepush_code_reviewer"] {
        ptrs.extend(a_fields.iter().map(|f| format!("/agents/{a}/{f}")));
    }
    let bp_cases: [(&str, &[&str]); 3] = [
        ("claude_security_high", &["provider", "model", "mcp/0"]),
        ("claude_prepush_medium", &["provider", "model", "mcp"]),
        (
            "antigravity_prepush",
            &["provider", "model", "effort", "mcp"],
        ),
    ];
    for (p, fields) in bp_cases {
        ptrs.extend(fields.iter().map(|f| format!("/backend_profiles/{p}/{f}")));
    }
    let pp_cases: [(&str, &[&str]); 2] = [
        (
            "RO_VERIFY",
            &[
                "git/status",
                "filesystem/write/0",
                "xcode_headless/read",
                "xcode_headless/gates/0",
            ],
        ),
        ("RO_PREPUSH_VERIFY", &["git/status", "filesystem/write/0"]),
    ];
    for (p, fields) in pp_cases {
        ptrs.extend(
            fields
                .iter()
                .map(|f| format!("/permission_profiles/{p}/{f}")),
        );
    }
    for key in [
        "full-mvp-live.yaml:state_9_implementation_reviewed:check_implementation_security",
        "full-mvp-live.yaml:state_9_implementation_reviewed:prepush_review",
        "workflow.yaml:state_9_implementation_reviewed:review_security",
        "workflow.yaml:state_9_implementation_reviewed:review_before_push",
    ] {
        for f in ["task", "inputs/0", "compiled_phase", "compiled_parallel"] {
            ptrs.push(format!("/workflow_tasks/{key}/{f}"));
        }
    }
    for ptr in &ptrs {
        let mut m = expected.clone();
        *m.pointer_mut(ptr)
            .unwrap_or_else(|| panic!("missing {ptr}")) = json!("mutated");
        assert!(assert_surface_eq(&expected, &m).is_err(), "{ptr}");
    }
    for pid in ["claude_security_high", "claude_prepush_medium"] {
        for field in ["effort", "temperature"] {
            let mut m = expected.clone();
            m["backend_profiles"][pid][field] = json!("unsupported");
            assert!(assert_surface_eq(&expected, &m).is_err());
        }
    }
    for id in ["security_checker", "prepush_code_reviewer"] {
        let mut m = expected.clone();
        m["agents"][id]
            .as_object_mut()
            .unwrap()
            .insert("worktree_policy".into(), json!({"write_enabled": true}));
        assert!(assert_surface_eq(&expected, &m).is_err());
    }
    for (bundle, rel) in EXISTING_BUNDLES {
        let mut bytes = fs::read(root.join(rel)).unwrap();
        let digest = expected["existing_bundle_sha256"][bundle].as_str().unwrap();
        assert_eq!(sha256_hex(&bytes), digest);
        bytes[0] ^= 1;
        assert_ne!(sha256_hex(&bytes), digest);
    }
}

#[test]
fn active_security_and_prepush_bundles_are_strict_single_file_documents() {
    let root = repository_root();
    for (rel, name) in [
        ("examples/agents/skills/security-review", "security-review"),
        ("examples/agents/skills/prepush-review", "prepush-review"),
    ] {
        let dir = root.join(rel);
        let entries: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(entries, ["SKILL.md"]);
        let skill = dir.join("SKILL.md");
        let meta = fs::symlink_metadata(&skill).unwrap();
        assert!(meta.file_type().is_file() && !meta.file_type().is_symlink());
        let bytes = fs::read(&skill).unwrap();
        assert!(bytes.len() <= 65_536);
        let text = std::str::from_utf8(&bytes).unwrap();
        assert!(text.lines().count() <= 500 && text.contains(&format!("name: {name}")));
        assert!(!text.contains("allowed-tools"));
    }
    let _ = compile_full_mvp(&root);
}

#[test]
fn security_and_prepush_frozen_bundles_ignore_live_source_drift() {
    let root = repository_root();
    let initial = compile_full_mvp(&root);
    let catalog: Value = serde_json::from_str(&initial.catalog_snapshot_json).unwrap();
    for (sid, rel) in [
        (
            "security_checker_core",
            "examples/agents/skills/security-review/SKILL.md",
        ),
        (
            "prepush_review_core",
            "examples/agents/skills/prepush-review/SKILL.md",
        ),
    ] {
        let bytes = fs::read(root.join(rel)).unwrap();
        let b = bundle_val(&catalog, sid);
        assert_eq!(b["skill_md"].as_str().unwrap().as_bytes(), bytes.as_slice());
        assert_eq!(b["skill_bundle_sha256"], sha256_hex(&bytes));
    }

    let missing_cat =
        std::env::temp_dir().join("chainworks-agent-context-missing-security-prepush/catalog.yaml");
    let cat_s = path_str(&missing_cat);
    let frozen = compiler::compile_from_snapshot_json(
        &initial.workflow_snapshot_json,
        &initial.catalog_snapshot_json,
        cat_s,
    )
    .unwrap();
    fn task_agent<'a>(p: &'a RunPlan, name: &str) -> &'a workflow::plan::ResolvedAgent {
        &p.states["state_9_implementation_reviewed"]
            .tasks
            .iter()
            .find(|t| t.task_name == name)
            .unwrap()
            .agent
    }
    for name in ["check_implementation_security", "prepush_review"] {
        let (ia, fa) = (task_agent(&initial, name), task_agent(&frozen, name));
        assert_eq!(fa.skill_snapshot_hash, ia.skill_snapshot_hash);
        assert_eq!(
            fa.resolved_skill.as_ref().map(|s| &s.injected_content),
            ia.resolved_skill.as_ref().map(|s| &s.injected_content)
        );
    }

    let muts: [(&str, fn(&Value) -> Value); 2] = [
        ("skill_md", |v| {
            json!(format!("{}\nmutation", v.as_str().unwrap()))
        }),
        ("skill_bundle_sha256", |_| json!("0".repeat(64))),
    ];
    for sid in ["security_checker_core", "prepush_review_core"] {
        for (field, mutate) in muts {
            let mut m = catalog.clone();
            let cur = bundle_val(&m, sid)[field].clone();
            m["chainworks_compiled"]["skill_bundles"][sid][field] = mutate(&cur);
            let err = format!("{:#}", recompile_snapshot(&initial, &m, cat_s).unwrap_err());
            assert!(err.contains("digest mismatch"), "{err}");
        }
    }
}

#[test]
fn initial_compile_embeds_valid_external_skill_in_catalog_v2() {
    let md = skill_doc(
        "Applies the test procedure when compiling a run.",
        "Perform the exact test procedure.",
    );
    let (_root, plan, cat) = fixture_v2_plan(&md);
    assert_eq!(cat["catalog_snapshot_format_version"], 2);
    assert_eq!(
        cat["chainworks_compiled"]["mission_context_version"],
        "agent_mission_context_v1"
    );
    let b = bundle_val(&cat, "test_skill");
    assert_eq!(b["skill_md"], md);
    assert_eq!(b["skill_bundle_sha256"], sha256_hex(md.as_bytes()));
    let content = owner_injected(&plan).unwrap();
    assert!(
        content.contains("Perform the exact test procedure.") && !content.contains("description:")
    );
    assert_eq!(
        plan.states["only_state"]
            .owner
            .skill_snapshot_hash
            .as_deref()
            .map(str::len),
        Some(64)
    );
}

#[test]
fn bundle_and_role_specialization_mutations_change_declared_hashes() {
    let (root, base, base_cat) = fixture_v2_plan(&skill_doc(
        "Mutable test procedure.",
        "Procedure revision one.",
    ));
    let base_hash = base.states["only_state"]
        .owner
        .skill_snapshot_hash
        .clone()
        .unwrap();
    let base_bhash = bundle_val(&base_cat, "test_skill")["skill_bundle_sha256"]
        .as_str()
        .unwrap()
        .to_string();

    root.write(
        "skills/test-skill/SKILL.md",
        &skill_doc("Mutable test procedure.", "Procedure revision two."),
    );
    let mutated = compile_fixture(&root, &catalog_yaml("test_skill", "")).unwrap();
    let mcat: Value = serde_json::from_str(&mutated.catalog_snapshot_json).unwrap();
    assert_ne!(
        mutated.states["only_state"]
            .owner
            .skill_snapshot_hash
            .as_deref(),
        Some(base_hash.as_str())
    );
    assert_ne!(
        bundle_val(&mcat, "test_skill")["skill_bundle_sha256"].as_str(),
        Some(base_bhash.as_str())
    );

    let role_cat = |role: &str| {
        format!("schema_version: 1\npermission_profiles:\n  ORCH: {{}}\ncontracts:\n  LeadResolutionContract: {{format: json, required_fields: [resolution_mode]}}\nbackend_profiles:\n  test: {{provider: codex, model: test-model}}\nskills:\n  proposal_review_router_skill: {{type: inline_skill, description: Review the proposal.}}\nagents:\n  - {{id: lead, system_role: lead, backend_profile: test, permission_profile: ORCH, lead_resolution_contract: LeadResolutionContract, skill_ref: proposal_review_router_skill, skill_role: {role}, prompt: Lead the run.}}\n")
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
        &skill_doc("Test procedure.", "Do the test."),
    );
    let inj = "chainworks_compiled: {schema_version: 1, mission_context_version: agent_mission_context_v1, skill_bundles: {}}\n";
    assert!(fixture_err(&root, &catalog_yaml("test_skill", inj)).contains("chainworks_compiled"));
}

#[test]
fn declared_unknown_skill_fails_compilation() {
    let err = fixture_err(&FixtureDir::new(), &catalog_yaml("missing_skill", ""));
    assert!(
        err.contains("missing_skill") && err.contains("not found"),
        "{err}"
    );
}

#[test]
fn frozen_v2_recompile_uses_embedded_skill_after_source_is_removed() {
    let (root, init, _) = fixture_v2_plan(&skill_doc(
        "Stable frozen procedure.",
        "Use frozen bytes only.",
    ));
    let cat_p = root.0.join("catalog.yaml");
    let cat_s = path_str(&cat_p);
    root.write(
        "skills/test-skill/SKILL.md",
        &skill_doc("Mutated live procedure.", "Do not use these changed bytes."),
    );
    let changed = compiler::compile_from_snapshot_json(
        &init.workflow_snapshot_json,
        &init.catalog_snapshot_json,
        cat_s,
    )
    .unwrap();
    assert_eq!(owner_injected(&changed), owner_injected(&init));

    fs::remove_dir_all(root.0.join("skills")).unwrap();
    let frozen = compiler::compile_from_snapshot_json(
        &init.workflow_snapshot_json,
        &init.catalog_snapshot_json,
        cat_s,
    )
    .unwrap();
    assert_eq!(
        frozen.mission_context_version.as_deref(),
        Some("agent_mission_context_v1")
    );
    assert_eq!(
        frozen.states["only_state"].owner.skill_snapshot_hash,
        init.states["only_state"].owner.skill_snapshot_hash
    );
    assert_eq!(owner_injected(&frozen), owner_injected(&init));
}

#[test]
fn frozen_v2_rejects_corrupted_bundle_digest() {
    let (root, plan, mut cat) = fixture_v2_plan(&skill_doc(
        "Stable frozen procedure.",
        "Use frozen bytes only.",
    ));
    cat["chainworks_compiled"]["skill_bundles"]["test_skill"]["skill_bundle_sha256"] =
        json!("0".repeat(64));
    let cat_p = root.0.join("catalog.yaml");
    let err = format!(
        "{:#}",
        recompile_snapshot(&plan, &cat, path_str(&cat_p)).unwrap_err()
    );
    assert!(err.contains("digest mismatch"), "{err}");
}

#[test]
fn frozen_catalog_preserves_inline_legacy_and_rejects_external_without_embedded_bytes() {
    let (root, plan, orig) = fixture_v2_plan(&skill_doc(
        "Legacy procedure source.",
        "Legacy prompt bytes.",
    ));
    let cat_p = root.0.join("catalog.yaml");
    for version in [None, Some(1)] {
        let mut legacy = orig.clone();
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
            recompile_snapshot(&plan, &legacy, path_str(&cat_p)).unwrap_err()
        );
        assert!(
            err.contains("legacy frozen catalog cannot reference external skill"),
            "{err}"
        );

        legacy["skills"]["test_skill"] =
            json!({"type": "inline_skill", "description": "Historical inline procedure bytes."});
        let compiled = recompile_snapshot(&plan, &legacy, "/must/not/read/catalog.yaml").unwrap();
        assert_eq!(compiled.mission_context_version, None);
        assert!(owner_injected(&compiled)
            .unwrap()
            .contains("Historical inline procedure bytes."));
    }
}

#[test]
fn frozen_catalog_rejects_mixed_and_unknown_versions() {
    let (root, plan, orig) = fixture_v2_plan(&skill_doc("Frozen procedure.", "Do work."));
    let cat_p = path_str(&root.0.join("catalog.yaml")).to_string();
    let mut mixed = orig.clone();
    mixed
        .as_object_mut()
        .unwrap()
        .remove("catalog_snapshot_format_version");
    let e1 = recompile_snapshot(&plan, &mixed, &cat_p)
        .unwrap_err()
        .to_string();
    assert!(e1.contains("frozen_snapshot_contract_incompatible"), "{e1}");
    let mut unknown = orig;
    unknown["catalog_snapshot_format_version"] = json!(3);
    let e2 = recompile_snapshot(&plan, &unknown, &cat_p)
        .unwrap_err()
        .to_string();
    assert!(
        e2.contains("unsupported catalog snapshot format version 3"),
        "{e2}"
    );
}

#[test]
fn frozen_catalog_version_extension_matrix_is_exhaustive() {
    let (root, plan, v2) = fixture_v2_plan(&skill_doc("Matrix procedure.", "Do work."));
    let ext = v2["chainworks_compiled"].clone();
    let cat_p = path_str(&root.0.join("catalog.yaml")).to_string();
    for version in [None, Some(1), Some(2), Some(3)] {
        for has_ext in [false, true] {
            let mut cand = v2.clone();
            let obj = cand.as_object_mut().unwrap();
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
            let res = recompile_snapshot(&plan, &cand, &cat_p);
            assert_eq!(
                res.is_ok(),
                matches!((version, has_ext), (Some(2), true)),
                "v={version:?}, ext={has_ext}"
            );
        }
    }
    let mut bad = v2;
    bad["chainworks_compiled"]["mission_context_version"] = json!("unknown_context_version");
    assert!(recompile_snapshot(&plan, &bad, &cat_p).is_err());
}

#[test]
fn strict_bundle_rejects_auxiliary_entry_and_allowed_tools() {
    let root = FixtureDir::new();
    root.write(
        "skills/test-skill/SKILL.md",
        &skill_doc("Strict procedure.", "Do work."),
    );
    root.write("skills/test-skill/extra.md", "not allowed\n");
    assert!(fixture_err(&root, &catalog_yaml("test_skill", "")).contains("exactly one"));

    fs::remove_file(root.0.join("skills/test-skill/extra.md")).unwrap();
    root.write("skills/test-skill/SKILL.md", "---\nname: test-skill\ndescription: Strict procedure.\nallowed-tools: Read\n---\nDo work.\n");
    assert!(fixture_err(&root, &catalog_yaml("test_skill", "")).contains("allowed-tools"));
}

#[test]
fn strict_bundle_rejects_oversized_malformed_and_non_utf8_documents() {
    let root = FixtureDir::new();
    let oversized = skill_doc("Oversized procedure.", &"x".repeat(65_536));
    let cases: [(&[u8], &str); 3] = [
        (oversized.as_bytes(), "exceeds 65536 bytes"),
        (
            b"---\nname: test-skill\ndescription: Unclosed procedure.\nDo work.\n",
            "frontmatter is not closed",
        ),
        (
            b"---\nname: test-skill\ndescription: Invalid UTF-8.\n---\n\xff\n",
            "valid UTF-8",
        ),
    ];
    for (bytes, expected) in cases {
        let p = root.0.join("skills/test-skill/SKILL.md");
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(&p, bytes).unwrap();
        let err = fixture_err(&root, &catalog_yaml("test_skill", ""));
        assert!(err.contains(expected), "{expected}: {err}");
    }
}

#[cfg(unix)]
#[test]
fn strict_bundle_rejects_symlinked_skill_file_and_parent_escape() {
    use std::os::unix::fs::symlink;
    let root = FixtureDir::new();
    let outside = root.write("outside.md", &skill_doc("Outside procedure.", "Do work."));
    fs::create_dir_all(root.0.join("skills/test-skill")).unwrap();
    symlink(&outside, root.0.join("skills/test-skill/SKILL.md")).unwrap();
    assert!(compile_fixture(&root, &catalog_yaml("test_skill", "")).is_err());

    let esc =
        catalog_yaml("test_skill", "").replace("path: skills/test-skill", "path: ../outside-skill");
    assert!(fixture_err(&root, &esc).contains("may not contain"));
}
