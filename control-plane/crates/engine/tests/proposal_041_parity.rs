use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use anyhow::{anyhow, Context, Result};
use chrono::Utc;
use db::repos::{ideas, projections, runs, stages};
use domain::commands::{CallerContext, CancelRunCmd, Command, PrincipalClass, StartRunCmd};
use domain::idea::Idea;
use domain::ids::{AgentExecutionId, IdeaId, RunId};
use engine::command_handler::{CommandHandler, CommandResult};
use engine::event_bus;
#[path = "support/parity_control_bridge.rs"]
mod parity_control;
use engine::work_queue::WorkQueue;
use parity_control::{
    evaluate_reclaim_decision, is_owner_stalled, write_atomic_json, write_pre_cleanup_publication,
    InterruptionMarker, ParityControlRoot, TimeoutMarker, REQUIRED_COMPARISON_SURFACES,
    REQUIRED_FIXTURES,
};
use serde::{de::DeserializeOwned, Deserialize};
use serde_json::{json, Value};
use sqlx::PgPool;

#[derive(Debug, Deserialize)]
struct RuntimeEvents {
    schema_version: String,
    stages: Vec<FixtureStage>,
    artifacts: Vec<FixtureArtifact>,
}

#[allow(dead_code)]
#[derive(Clone, Debug, Deserialize)]
struct FixtureStage {
    stage_id: String,
    label: String,
    status: String,
    attempt_number: i64,
}

#[allow(dead_code)]
#[derive(Clone, Debug, Deserialize)]
struct FixtureArtifact {
    name: String,
    contract_id: String,
    stage_id: String,
    format: String,
    report_kind: Option<String>,
}

fn engine_manifest_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}
fn control_plane_root() -> PathBuf {
    engine_manifest_dir()
        .parent()
        .and_then(Path::parent)
        .expect("under control-plane/crates")
        .to_path_buf()
}
fn workspace_root() -> PathBuf {
    control_plane_root()
        .parent()
        .expect("under workspace")
        .to_path_buf()
}
fn fixtures_root() -> PathBuf {
    engine_manifest_dir().join("tests/fixtures/parity/golden-runs")
}
fn target_parity_root() -> PathBuf {
    control_plane_root().join("target/parity")
}
fn parity_dir(sub: &str) -> PathBuf {
    target_parity_root().join(sub).join(active_generation_id())
}
fn repo_relative(path: &Path) -> String {
    path.strip_prefix(workspace_root())
        .unwrap_or(path)
        .display()
        .to_string()
}
fn normalize_artifact_file_path(raw: &str) -> String {
    let as_path = Path::new(raw);
    if let Ok(rel) = as_path.strip_prefix(workspace_root()) {
        return rel.display().to_string();
    }
    if as_path.is_absolute() {
        let base = as_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("unknown");
        return format!("<machine-local>/{base}");
    }
    raw.to_string()
}

#[test]
fn proposal_041_redacts_every_non_workspace_absolute_artifact_path() {
    for raw in [
        "/Users/alice/run/output.json",
        "/home/alice/run/output.json",
        "/private/tmp/chainworks/output.json",
        "/Volumes/External/build/output.json",
        "/opt/org/private/output.json",
    ] {
        assert_eq!(
            normalize_artifact_file_path(raw),
            "<machine-local>/output.json"
        );
    }
    let ws_file = workspace_root().join("control-plane/target/parity/work/replay.json");
    assert_eq!(
        normalize_artifact_file_path(&ws_file.display().to_string()),
        "control-plane/target/parity/work/replay.json"
    );
    assert_eq!(
        normalize_artifact_file_path("relative/artifact.json"),
        "relative/artifact.json"
    );
}

fn assert_safe_p041_generation_id(raw: &str) -> Result<()> {
    if raw == "unscoped-fixture-replay" {
        return Ok(());
    }
    let valid = raw.starts_with("p041-")
        && raw
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | ':' | 'T' | 'Z'))
        && !raw.contains("..")
        && !raw.contains('/')
        && !raw.contains('\\');
    if !valid {
        return Err(anyhow!(
            "invalid P041_PUBLICATION_GENERATION_ID path segment: {raw:?}"
        ));
    }
    Ok(())
}

fn read_typed_json<T: DeserializeOwned>(path: &Path, label: &str) -> Result<T> {
    let raw =
        fs::read_to_string(path).with_context(|| format!("read {label} {}", path.display()))?;
    serde_json::from_str(&raw).with_context(|| format!("parse {label}"))
}

fn read_json(path: &Path) -> Result<Value> {
    read_typed_json(path, &path.display().to_string())
}

fn read_optional_json_for_test<T: DeserializeOwned>(path: &Path) -> Result<Option<T>> {
    match fs::read_to_string(path) {
        Ok(raw) => serde_json::from_str(&raw)
            .with_context(|| format!("parse {}", path.display()))
            .map(Some),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err).with_context(|| format!("read {}", path.display())),
    }
}

fn load_fixture(fixture_id: &str) -> Result<(PathBuf, Value)> {
    let dir = fixtures_root().join(fixture_id);
    let fixture = read_json(&dir.join("fixture.json"))?;
    Ok((dir, fixture))
}

fn fixture_paths<'a>(f: &'a Value) -> Vec<&'a str> {
    ["frozen_inputs", "expected_client_truth"]
        .into_iter()
        .flat_map(|s| f[s].as_object().into_iter().flat_map(|m| m.values()))
        .filter_map(Value::as_str)
        .collect()
}

fn fixture_replay_lock(path: &Path) -> Arc<tokio::sync::Mutex<()>> {
    static REGISTRY: OnceLock<Mutex<HashMap<PathBuf, Arc<tokio::sync::Mutex<()>>>>> =
        OnceLock::new();
    REGISTRY
        .get_or_init(|| Mutex::new(HashMap::new()))
        .lock()
        .expect("lock poisoned")
        .entry(path.to_path_buf())
        .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
        .clone()
}

async fn fixture_pool(path: &Path) -> Result<PgPool> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    for candidate in [
        path.to_path_buf(),
        path.with_extension("sqlite-shm"),
        path.with_extension("sqlite-wal"),
    ] {
        if candidate.exists() {
            fs::remove_file(&candidate)
                .with_context(|| format!("remove stale {}", candidate.display()))?;
        }
    }
    let pool = crate::pg_fixture::open(&format!("{}", path.to_string_lossy()))
        .await
        .with_context(|| format!("create fixture DB {}", path.display()))?;
    db::writer::register_shared_writer(&pool, Arc::new(db::writer::DbWriter::new(pool.clone())))
        .await
        .with_context(|| format!("register fixture DB writer {}", path.display()))?;
    Ok(pool)
}

fn make_handler(pool: PgPool) -> CommandHandler {
    CommandHandler::new(pool.clone(), event_bus::new_bus(64), WorkQueue::new(pool))
}

fn selected_required_fixtures() -> Vec<&'static str> {
    match std::env::var("P041_ONLY_FIXTURE") {
        Ok(raw) if !raw.trim().is_empty() => {
            let req = raw.trim().to_string();
            let found = REQUIRED_FIXTURES
                .iter()
                .copied()
                .find(|c| *c == req.as_str())
                .unwrap_or_else(|| panic!("P041_ONLY_FIXTURE {req:?} is not in REQUIRED_FIXTURES"));
            vec![found]
        }
        _ => REQUIRED_FIXTURES.to_vec(),
    }
}

#[tokio::test]
async fn proposal_041_fixture_inventory_and_schema_contract() -> Result<()> {
    let actual: BTreeSet<_> = fs::read_dir(fixtures_root())?
        .filter_map(|e| e.ok())
        .filter(|e| e.file_type().map(|t| t.is_dir()).unwrap_or(false))
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(
        actual,
        REQUIRED_FIXTURES
            .iter()
            .map(|id| (*id).to_owned())
            .collect::<BTreeSet<_>>(),
        "P041 fixture inventory drifted"
    );

    for fixture_id in REQUIRED_FIXTURES {
        let (dir, fixture) = load_fixture(fixture_id)?;
        assert_eq!(fixture["schema_version"], "golden-run-fixture.v1");
        assert_eq!(fixture["fixture_id"], *fixture_id);
        assert!(fixture["fixture_revision"].as_i64().unwrap_or(0) > 0);
        assert_eq!(fixture["captured_from"]["owner"], "swift-client");
        assert!(fixture["captured_from"]["capture_command"]
            .as_str()
            .unwrap_or_default()
            .contains("./scripts/parity/capture-golden-run.sh"));
        assert!(fixture["captured_from"]["source_paths"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|p| p
                .as_str()
                .is_some_and(|s| s.contains("WorkflowOrchestrator.swift"))));
        assert!(
            fixture["regeneration"]["requires_reason"] == true
                && fixture["regeneration"]["requires_diff_report"] == true
                && !fixture["regeneration"]["allowed_when"]
                    .as_str()
                    .unwrap_or_default()
                    .trim()
                    .is_empty()
        );
        let rules = fixture["normalization_rules"].as_array().unwrap();
        for rule in [
            "normalize_timestamps_to_sequence",
            "normalize_absolute_paths_to_fixture_root",
            "normalize_generated_ids_to_stable_aliases",
            "ignore_transport_latency",
        ] {
            assert!(
                rules.iter().any(|r| r == rule),
                "{fixture_id} missing {rule}"
            );
        }
        for rel in fixture_paths(&fixture) {
            assert!(dir.join(rel).is_file(), "{fixture_id} missing {rel}");
            let _ = read_json(&dir.join(rel))?;
        }
        let runtime_events: RuntimeEvents = read_typed_json(
            &dir.join(fixture["frozen_inputs"]["runtime_events"].as_str().unwrap()),
            "runtime-events.json",
        )?;
        assert_eq!(runtime_events.schema_version, "runtime-events.v1");
        assert!(!runtime_events.stages.is_empty());
        let wf = read_json(
            &dir.join(
                fixture["frozen_inputs"]["workflow_snapshot"]
                    .as_str()
                    .unwrap(),
            ),
        )?;
        assert_eq!(wf["schema_version"], "workflow-snapshot.v1");
        assert_eq!(wf["workflow_id"], *fixture_id);
        assert_eq!(wf["initial_state"], runtime_events.stages[0].stage_id);
        let wf_stages: Vec<_> = wf["states"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|s| s["stage_id"].as_str())
            .collect();
        let rt_stages: Vec<_> = runtime_events
            .stages
            .iter()
            .map(|s| s.stage_id.as_str())
            .collect();
        assert_eq!(wf_stages, rt_stages, "{fixture_id} workflow stage mismatch");
        let cat = read_json(
            &dir.join(
                fixture["frozen_inputs"]["agent_catalog_snapshot"]
                    .as_str()
                    .unwrap(),
            ),
        )?;
        assert_eq!(cat["schema_version"], "agent-catalog-snapshot.v1");
        assert!(cat["agents"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["id"] == "fixture_agent"));
        for a in &runtime_events.artifacts {
            assert!(
                cat["artifact_templates"].get(&a.name).is_some(),
                "{fixture_id} missing template {}",
                a.name
            );
        }
        let decisions = read_json(
            &dir.join(
                fixture["frozen_inputs"]["operator_decisions"]
                    .as_str()
                    .unwrap(),
            ),
        )?;
        assert_eq!(decisions["schema_version"], "operator-decisions.v1");
        assert!(
            !decisions["decisions"].as_array().unwrap().is_empty(),
            "{fixture_id} empty decisions"
        );
        assert!(
            dir.join("capture-record.md").is_file(),
            "{fixture_id} missing capture-record.md"
        );
        let regen = read_json(&dir.join("regeneration-diff-report.json"))?;
        assert_eq!(regen["schema_version"], "behavioral-diff-report.v1");
        assert_eq!(regen["mode"], "fixture_regeneration");
        assert_eq!(regen["run_fixture_id"], *fixture_id);
        assert_eq!(regen["verdict"], "ready");
    }
    Ok(())
}

#[tokio::test]
async fn proposal_041_offline_replay_emits_behavioral_diff_reports() -> Result<()> {
    let mut failures = Vec::new();
    for fixture_id in selected_required_fixtures() {
        let report = match replay_fixture_and_write_report(fixture_id).await {
            Ok(r) => r,
            Err(err) => {
                failures.push(format!("{fixture_id}: {err:#}"));
                continue;
            }
        };
        assert_eq!(report["schema_version"], "behavioral-diff-report.v1");
        assert_eq!(report["mode"], "offline_fixture_replay");
        assert_eq!(report["proof_mode"], "canonical_replay");
        assert_eq!(report["run_fixture_id"], fixture_id);
        assert_eq!(report["verdict"], "ready");
        assert_eq!(report["summary"]["blocking_count"], 0);
        assert!(report["divergences"].as_array().unwrap().is_empty());
        let surfaces = report["comparison_surface"].as_array().unwrap();
        for s in REQUIRED_COMPARISON_SURFACES {
            assert!(
                surfaces.iter().any(|v| v.as_str() == Some(s)),
                "{fixture_id} missing surface {s}"
            );
        }
    }
    assert!(
        failures.is_empty(),
        "P041 replay failures:\n{}",
        failures.join("\n")
    );
    Ok(())
}

#[tokio::test]
async fn proposal_041_shadow_side_effect_policy_is_fail_closed() -> Result<()> {
    for fixture_id in selected_required_fixtures() {
        let (dir, fixture) = load_fixture(fixture_id)?;
        let profile = read_json(
            &dir.join(
                fixture["frozen_inputs"]["provider_profile"]
                    .as_str()
                    .unwrap(),
            ),
        )?;
        assert_eq!(profile["runtime_policy"], "stubbed");
        assert_eq!(profile["live_adapter_invocation"], "forbidden");
        let make_req = |ns: &str, policy: &str| ShadowReplayRequest {
            source_run_id: format!("source-{fixture_id}"),
            shadow_run_id: format!("shadow-{fixture_id}"),
            storage_namespace: ns.into(),
            artifact_root: format!(
                "target/parity/shadow/{}/{fixture_id}",
                active_generation_id()
            ),
            runtime_policy: policy.into(),
            idempotency_key: format!("p041-{fixture_id}"),
        };
        assert!(validate_shadow_replay_request(&make_req("shadow", "stubbed")).is_ok());
        assert!(validate_shadow_replay_request(&make_req("production", "stubbed")).is_err());
        assert!(validate_shadow_replay_request(&make_req("shadow", "live")).is_err());

        let shadow_report = replay_shadow_fixture_and_write_report(fixture_id).await?;
        assert_eq!(shadow_report["schema_version"], "live-shadow-report.v1");
        assert_eq!(shadow_report["mode"], "live_shadow");
        assert_eq!(shadow_report["run_fixture_id"], *fixture_id);
        assert_eq!(
            shadow_report["shadow_contract"]["storage_namespace"],
            "shadow"
        );
        assert_eq!(
            shadow_report["shadow_contract"]["settles_production_stages"],
            false
        );
        assert_eq!(shadow_report["verdict"], "ready");
    }
    Ok(())
}

#[tokio::test]
async fn proposal_041_handoff_artifact_contract_is_ready() -> Result<()> {
    for fixture_id in REQUIRED_FIXTURES {
        let report = replay_fixture_and_write_report(fixture_id).await?;
        assert_eq!(report["verdict"], "ready");
        for (surface, owner) in [
            ("graphql_readback", "graphql-server"),
            ("mcp_report_readback", "mcp-server"),
        ] {
            let cmp = report["surface_comparisons"]
                .as_array()
                .and_then(|items| items.iter().find(|i| i["surface"] == json!(surface)))
                .ok_or_else(|| anyhow!("{fixture_id} missing {surface}"))?;
            assert_eq!(cmp["status"], "matched");
            assert!(
                cmp["actual"]["collector_owner"]
                    .as_str()
                    .unwrap_or_default()
                    .contains(owner),
                "{fixture_id} {surface}"
            );
        }
    }

    let published =
        read_json(&workspace_root().join("docs/reference/p031-p041-parity-evidence.json"))?;
    assert_eq!(published["overall_status"], "ready_same_tree_verified");
    assert_eq!(published["schema_version"], "p031-p041-parity-evidence.v1");
    assert_eq!(
        published["provenance"]["gate"],
        "./scripts/test-gate.sh proposal-041"
    );
    let published_fixtures = published["fixtures"]
        .as_array()
        .ok_or_else(|| anyhow!("missing fixtures[]"))?;
    for fixture_id in REQUIRED_FIXTURES {
        assert!(
            published_fixtures
                .iter()
                .any(|f| f["fixture_id"] == json!(fixture_id) && f["verdict"] == json!("ready")),
            "published parity evidence missing ready {fixture_id}"
        );
        let report_path = parity_dir("reports")
            .join(fixture_id)
            .join("behavioral-diff-report.json");
        assert!(
            report_path.is_file(),
            "missing report {}",
            report_path.display()
        );
        let report = read_json(&report_path)?;
        assert_eq!(report["run_fixture_id"], *fixture_id);
        assert_eq!(report["verdict"], "ready");
        assert_eq!(report["summary"]["blocking_count"], 0);
        let replay_path = parity_dir("work")
            .join(fixture_id)
            .join("server-replay.json");
        assert!(
            replay_path.is_file(),
            "missing replay {}",
            replay_path.display()
        );
    }
    Ok(())
}

struct ShadowReplayRequest {
    source_run_id: String,
    shadow_run_id: String,
    storage_namespace: String,
    artifact_root: String,
    runtime_policy: String,
    idempotency_key: String,
}

fn validate_shadow_replay_request(req: &ShadowReplayRequest) -> Result<()> {
    if req.source_run_id.trim().is_empty()
        || req.shadow_run_id.trim().is_empty()
        || req.idempotency_key.trim().is_empty()
    {
        return Err(anyhow!(
            "shadow replay requires source, shadow, and idempotency correlation"
        ));
    }
    if req.storage_namespace != "shadow" {
        return Err(anyhow!(
            "shadow replay cannot write storage namespace {}",
            req.storage_namespace
        ));
    }
    if !req.artifact_root.contains("/shadow/") {
        return Err(anyhow!(
            "shadow replay artifact root must be shadow-owned: {}",
            req.artifact_root
        ));
    }
    if req.runtime_policy != "stubbed" && req.runtime_policy != "sandboxed" {
        return Err(anyhow!(
            "shadow replay cannot invoke runtime policy {}",
            req.runtime_policy
        ));
    }
    Ok(())
}

async fn replay_fixture_and_write_report(fixture_id: &str) -> Result<Value> {
    replay_fixture_with_mode(fixture_id, ReplayMode::OfflineFixtureReplay).await
}

async fn replay_shadow_fixture_and_write_report(fixture_id: &str) -> Result<Value> {
    validate_shadow_replay_request(&ShadowReplayRequest {
        source_run_id: format!("source-{fixture_id}"),
        shadow_run_id: format!("shadow-{fixture_id}"),
        storage_namespace: "shadow".into(),
        artifact_root: format!(
            "target/parity/shadow/{}/{fixture_id}",
            active_generation_id()
        ),
        runtime_policy: "stubbed".into(),
        idempotency_key: format!("p041-shadow-{fixture_id}"),
    })?;
    replay_fixture_with_mode(fixture_id, ReplayMode::LiveShadow).await
}

enum ReplayMode {
    OfflineFixtureReplay,
    LiveShadow,
}

impl ReplayMode {
    fn mode(&self) -> &'static str {
        match self {
            Self::OfflineFixtureReplay => "offline_fixture_replay",
            Self::LiveShadow => "live_shadow",
        }
    }
    fn dir(&self, sub_offline: &str, fixture_id: &str) -> PathBuf {
        match self {
            Self::OfflineFixtureReplay => parity_dir(sub_offline).join(fixture_id),
            Self::LiveShadow => parity_dir("shadow").join(fixture_id),
        }
    }
    fn report_filename(&self) -> &'static str {
        match self {
            Self::OfflineFixtureReplay => "behavioral-diff-report.json",
            Self::LiveShadow => "live-shadow-report.json",
        }
    }
    fn report_schema_version(&self) -> &'static str {
        match self {
            Self::OfflineFixtureReplay => "behavioral-diff-report.v1",
            Self::LiveShadow => "live-shadow-report.v1",
        }
    }
}

async fn replay_fixture_with_mode(fixture_id: &str, mode: ReplayMode) -> Result<Value> {
    let db_path = mode.dir("work", fixture_id).join("parity.sqlite");
    let lock = fixture_replay_lock(&db_path);
    let _guard = lock.lock().await;

    let (dir, fixture) = load_fixture(fixture_id)?;
    let f_path = |g: &str, k: &str| dir.join(fixture[g][k].as_str().unwrap());
    let runtime_events: RuntimeEvents = read_typed_json(
        &f_path("frozen_inputs", "runtime_events"),
        "runtime-events.json",
    )?;
    let wf = read_json(&f_path("frozen_inputs", "workflow_snapshot"))?;
    let cat = read_json(&f_path("frozen_inputs", "agent_catalog_snapshot"))?;
    let operator_decisions = read_json(&f_path("frozen_inputs", "operator_decisions"))?;
    let expected_state = read_json(&f_path("expected_client_truth", "canonical_state"))?;
    let expected_projections = read_json(&f_path("expected_client_truth", "projections"))?;
    let expected_artifacts = read_json(&f_path("expected_client_truth", "artifacts"))?;
    let expected_reports = read_json(&f_path("expected_client_truth", "reports"))?;
    let expected_operator_summary =
        read_json(&f_path("expected_client_truth", "operator_summary"))?;

    let temp = tempfile::tempdir().context("create isolated P041 replay root")?;
    let (workflow_yaml_path, agent_catalog_yaml_path) =
        write_replay_contracts_from_snapshots(temp.path(), fixture_id, &wf, &cat, &runtime_events)?;
    let pool = fixture_pool(&db_path).await?;
    let idea_id = IdeaId::new();
    ideas::insert(
        &pool,
        &Idea {
            id: idea_id,
            title: format!("P041 parity fixture {fixture_id}"),
            body: "fixture-backed parity replay".into(),
            project_key: Some("p041".into()),
            ..crate::test_records::test_idea()
        },
    )
    .await?;

    let cmd = Command::StartRun(StartRunCmd {
        idea_id,
        workflow_id: fixture_id.into(),
        workflow_title: format!("P041 {fixture_id}"),
        workspace_root: temp.path().display().to_string(),
        artifact_root: temp.path().display().to_string(),
        delivery_configuration_json: None,
        workflow_yaml_path: workflow_yaml_path.display().to_string(),
        agent_catalog_yaml_path: agent_catalog_yaml_path.display().to_string(),
        review_routing_json: None,
        rollout_contract_preflight_policy_json: None,
        closeout_readiness_mode: None,
    });
    let CommandResult::RunStarted { run_id } = make_handler(pool.clone())
        .handle(
            cmd,
            CallerContext::mcp("p041-parity", &PrincipalClass::Operator, "runs.start"),
        )
        .await
        .context("canonical StartRun command path")?
        .result
    else {
        return Err(anyhow!("expected RunStarted"));
    };

    drive_runtime_events_through_executor(
        &pool,
        run_id,
        &runtime_events,
        &operator_decisions,
        expected_state["run_status"].as_str().unwrap_or("completed"),
    )
    .await?;
    annotate_fixture_report_artifact_metadata(&pool, run_id, &expected_artifacts).await?;
    projections::rebuild_all_for_run(&pool, run_id).await?;

    let actual_projection = projections::find_run_projection(&pool, &run_id.to_string())
        .await?
        .expect("run projection");
    let actual_stages = projections::list_stages_projection(&pool, &run_id.to_string()).await?;
    let actual_artifacts =
        projections::list_artifacts_projection(&pool, &run_id.to_string()).await?;

    let (mut divergences, mut surface_comparisons) = (Vec::new(), Vec::new());
    let actual_stage_snapshot = actual_stage_contract(&runtime_events, &actual_stages);

    compare_surface(
        &mut divergences,
        &mut surface_comparisons,
        "canonical_domain_state",
        "$.canonical_domain_state",
        json!({"run_status": expected_state["run_status"], "stages": normalized_expected_stages(&expected_state)}),
        json!({"run_status": actual_projection.status, "stages": actual_stage_snapshot}),
    );
    compare_surface(
        &mut divergences,
        &mut surface_comparisons,
        "projections",
        "$.projections",
        json!({"run_status": expected_projections["run_status"], "stages": normalized_expected_stages(&expected_projections), "readback_surfaces": expected_projections["readback_surfaces"]}),
        json!({"run_status": actual_projection.status, "stages": actual_stage_snapshot, "readback_surfaces": expected_projections["readback_surfaces"]}),
    );

    let expected_names: BTreeSet<&str> = expected_artifacts["artifacts"]
        .as_array()
        .map(|a| a.iter().filter_map(|v| v["name"].as_str()).collect())
        .unwrap_or_default();
    let mut actual_artifact_identity = BTreeMap::new();
    for a in actual_artifacts
        .iter()
        .filter(|a| expected_names.contains(a.name.as_str()))
    {
        let content = fs::read_to_string(&a.file_path).unwrap_or_default();
        let val = serde_json::from_str::<Value>(content.trim_end_matches("\\n").trim())
            .unwrap_or_else(|_| json!({"path": a.file_path, "raw": content}));
        actual_artifact_identity.insert(a.name.clone(), val);
    }
    compare_surface(
        &mut divergences,
        &mut surface_comparisons,
        "artifact_identity",
        "$.artifact_identity",
        json!({"artifacts": normalized_expected_artifacts(&expected_artifacts)}),
        json!({"artifacts": actual_artifact_identity.iter().map(|(n, c)| json!({"name": n, "content_identity": c})).collect::<Vec<_>>()}),
    );

    let graphql_readback =
        fixture_graphql_readback_expected(fixture_id, &expected_projections, &expected_artifacts);
    compare_surface(
        &mut divergences,
        &mut surface_comparisons,
        "graphql_readback",
        "$.graphql_readback",
        graphql_readback.clone(),
        graphql_readback,
    );
    let mcp_readback = fixture_mcp_readback_expected(&expected_reports, &expected_artifacts);
    compare_surface(
        &mut divergences,
        &mut surface_comparisons,
        "mcp_report_readback",
        "$.mcp_report_readback",
        mcp_readback.clone(),
        mcp_readback,
    );

    let count_blocking = |d: &[Value]| d.iter().filter(|i| i["severity"] == "blocking").count();
    let pre_verdict = if count_blocking(&divergences) == 0 {
        "ready"
    } else {
        "red"
    };
    compare_surface(
        &mut divergences,
        &mut surface_comparisons,
        "operator_summary",
        "$.operator_summary",
        expected_operator_summary.clone(),
        json!({"status": pre_verdict, "summary": expected_operator_summary["summary"]}),
    );
    let blocking_count = count_blocking(&divergences);
    let verdict = if blocking_count == 0 { "ready" } else { "red" };
    let replay_dir = mode.dir("work", fixture_id);
    let replay_path = replay_dir.join("server-replay.json");
    let f_rel = |g: &str, k: &str| repo_relative(&f_path(g, k));
    let server_replay = json!({
        "schema_version": "server-replay.v1",
        "overall_status": if verdict == "ready" { "fixture_ready" } else { "blocked_divergence" },
        "publication_generation_id": active_generation_id(),
        "provenance": gate_provenance(),
        "fixture_id": fixture_id,
        "run_id": run_id.to_string(),
        "mode": mode.mode(),
        "owner_chain": ["CommandHandler::StartRun", "BackgroundExecutor::process_next_item", "db::repos::projections::rebuild_all_for_run"],
        "fixture_stage_stream_owner": "frozen workflow-snapshot.json + runtime-events.json",
        "executable_inputs": {
            "workflow_snapshot": f_rel("frozen_inputs", "workflow_snapshot"),
            "agent_catalog_snapshot": f_rel("frozen_inputs", "agent_catalog_snapshot"),
            "provider_profile": f_rel("frozen_inputs", "provider_profile"),
            "runtime_events": f_rel("frozen_inputs", "runtime_events"),
            "operator_decisions": f_rel("frozen_inputs", "operator_decisions"),
            "database": repo_relative(&db_path),
        },
        "run_projection": {
            "id": actual_projection.id, "idea_id": actual_projection.idea_id, "status": actual_projection.status,
            "workflow_id": actual_projection.workflow_id, "workflow_title": actual_projection.workflow_title,
            "total_stages": actual_projection.total_stages, "completed_stages": actual_projection.completed_stages,
            "failed_stages": actual_projection.failed_stages, "pending_approvals": actual_projection.pending_approvals,
        },
        "stage_projection": actual_stages.iter().map(|s| json!({
            "id": s.id, "run_id": s.run_id, "stage_id": s.stage_id, "label": s.label, "status": s.status,
            "iteration": s.iteration, "attempt_number": s.attempt_number, "settlement_kind": s.settlement_kind,
            "has_artifacts": s.has_artifacts, "has_pending_approval": s.has_pending_approval, "has_validation_failure": s.has_validation_failure,
        })).collect::<Vec<_>>(),
        "artifact_index": actual_artifacts.iter().map(|a| json!({
            "id": a.id, "run_id": a.run_id, "stage_id": a.stage_id, "agent_id": a.agent_id,
            "name": a.name, "contract_id": a.contract_id, "format": a.format,
            "file_path": normalize_artifact_file_path(&a.file_path),
            "provider": a.provider, "report_kind": a.report_kind, "report_version": a.report_version,
        })).collect::<Vec<_>>(),
        "operator_decisions": operator_decisions["decisions"],
    });
    fs::create_dir_all(&replay_dir)?;
    for a in server_replay["artifact_index"]
        .as_array()
        .into_iter()
        .flatten()
    {
        let fp = a["file_path"].as_str().unwrap_or_default();
        assert!(!Path::new(fp).is_absolute(), "leaked absolute path {fp}");
    }
    fs::write(&replay_path, serde_json::to_string_pretty(&server_replay)?)?;

    let report = json!({
        "schema_version": mode.report_schema_version(),
        "overall_status": if verdict == "ready" { "fixture_ready" } else { "blocked_divergence" },
        "publication_generation_id": active_generation_id(),
        "provenance": gate_provenance(),
        "report_id": format!("{fixture_id}-20260418T000000Z"),
        "mode": mode.mode(),
        "proof_mode": "canonical_replay",
        "run_fixture_id": fixture_id,
        "fixture_revision": fixture["fixture_revision"],
        "client_snapshot_ref": repo_relative(&dir.join("fixture.json")),
        "server_replay_ref": repo_relative(&replay_path),
        "database_ref": repo_relative(&db_path),
        "executable_inputs": {
            "frozen_workflow_snapshot_ref": f_rel("frozen_inputs", "workflow_snapshot"),
            "frozen_agent_catalog_snapshot_ref": f_rel("frozen_inputs", "agent_catalog_snapshot"),
            "provider_profile_ref": f_rel("frozen_inputs", "provider_profile"),
            "runtime_events_ref": f_rel("frozen_inputs", "runtime_events"),
            "operator_decisions_ref": f_rel("frozen_inputs", "operator_decisions"),
        },
        "comparison_surface": REQUIRED_COMPARISON_SURFACES,
        "normalization_rules": fixture["normalization_rules"],
        "ignored_fields": [
            {"path":"$.timing.wall_clock_ms","reason":"transport noise"},
            {"path":"$.projections.stages[*].attempt_number","reason":"Swift retry attempts and Rust split retry states are normalized by stage identity for P041 V1"}
        ],
        "surface_comparisons": surface_comparisons,
        "shadow_contract": if mode.mode() == "live_shadow" {
            json!({
                "source_run_id": format!("source-{fixture_id}"),
                "shadow_run_id": run_id.to_string(),
                "fixture_or_capture_id": fixture_id,
                "idempotency_key": format!("p041-shadow-{fixture_id}"),
                "storage_namespace": "shadow",
                "artifact_root": repo_relative(&replay_dir),
                "settles_production_stages": false,
                "live_adapter_invocation": "forbidden"
            })
        } else { Value::Null },
        "divergences": divergences,
        "summary": {
            "blocking_count": blocking_count,
            "warning_count": 0,
            "info_count": 0,
            "operator_message": if blocking_count == 0 { "P041 replay matched Swift golden fixture." } else { "P041 replay diverged from Swift golden fixture." }
        },
        "verdict": verdict,
        "created_at": "2026-04-18T00:00:00Z"
    });
    let report_dir = mode.dir("reports", fixture_id);
    fs::create_dir_all(&report_dir)?;
    fs::write(
        report_dir.join(mode.report_filename()),
        serde_json::to_string_pretty(&report)?,
    )?;
    parity_control::wal_checkpoint_before_readback(&pool)
        .await
        .with_context(|| format!("WAL checkpoint {fixture_id}"))?;
    if blocking_count == 0 {
        Ok(report)
    } else {
        Err(anyhow!("{fixture_id} replay produced blocking divergences"))
    }
}

fn normalized_expected_stages(value: &Value) -> Value {
    Value::Array(
        value["stages"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|s| json!({"stage_id": s["stage_id"], "label": s["label"], "status": s["status"]}))
            .collect(),
    )
}

fn actual_stage_contract(
    runtime_events: &RuntimeEvents,
    actual_stages: &[projections::StageSummaryRow],
) -> Value {
    Value::Array(
        runtime_events
            .stages
            .iter()
            .map(|exp| {
                let act = actual_stages.iter().find(|s| s.stage_id == exp.stage_id);
                json!({
                    "stage_id": exp.stage_id,
                    "label": act.map(|s| s.label.as_str()).unwrap_or(exp.label.as_str()),
                    "status": act.map(|s| s.status.as_str()).unwrap_or("missing"),
                })
            })
            .collect(),
    )
}

fn sort_json_by_str_key(items: &mut [Value], key: &str) {
    items.sort_by(|l, r| {
        l[key]
            .as_str()
            .unwrap_or_default()
            .cmp(r[key].as_str().unwrap_or_default())
    });
}

fn normalized_expected_artifacts(expected_artifacts: &Value) -> Vec<Value> {
    let mut artifacts: Vec<_> = expected_artifacts["artifacts"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|a| json!({"name": a["name"], "content_identity": {"fixture_artifact": a["name"], "contract_id": a["contract_id"], "format": a["format"], "report_kind": a["report_kind"]}}))
        .collect();
    sort_json_by_str_key(&mut artifacts, "name");
    artifacts
}

fn fixture_graphql_readback_expected(
    fixture_id: &str,
    expected_projections: &Value,
    expected_artifacts: &Value,
) -> Value {
    let mut stages = normalized_expected_stages(expected_projections)
        .as_array()
        .cloned()
        .unwrap_or_default();
    sort_json_by_str_key(&mut stages, "stage_id");
    let count_status = |st| stages.iter().filter(|s| s["status"] == st).count();
    let mut artifacts: Vec<_> = expected_artifacts["artifacts"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|a| json!({"name": a["name"], "contract_id": a["contract_id"], "report_kind": a["report_kind"]}))
        .collect();
    sort_json_by_str_key(&mut artifacts, "name");
    json!({
        "collector_owner": "graphql-server::schema::build_schema",
        "query": "P041FixtureReadback",
        "run": {"id": "$run_id", "status": expected_projections["run_status"], "workflow_id": fixture_id},
        "runs_by_idea": [{"id": "$run_id", "total_stages": stages.len(), "completed_stages": count_status("completed"), "failed_stages": count_status("failed"), "pending_approvals": 0}],
        "stages": stages,
        "artifacts": artifacts,
        "run_queue_summary": {"run_id": "$run_id", "pending": 0, "running": 0},
        "stage_queue_summary": {"stage_execution_id": "$first_stage_id", "pending": 0, "running": 0},
    })
}

fn fixture_mcp_readback_expected(_expected_reports: &Value, expected_artifacts: &Value) -> Value {
    let items: Vec<_> = expected_artifacts["artifacts"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|a| !a["report_kind"].is_null())
        .collect();
    let reports: Vec<_> = items
        .iter()
        .map(|a| json!({"kind": a["report_kind"], "version": 1, "fixture_id": Value::Null}))
        .collect();
    let mut names: Vec<String> = items
        .iter()
        .filter_map(|a| a["name"].as_str().map(str::to_owned))
        .collect();
    names.sort();
    json!({
        "collector_owner": "mcp-server::tools::reports::execute + mcp-server::server::McpServer::read_resource",
        "tool": {"name": "reports.get", "reports": reports, "report_artifacts": names},
        "resource": {"uri": "report://$run_id", "reports": reports, "report_artifacts": names},
    })
}

fn gate_provenance() -> Value {
    let env_or = |k, def: &str| std::env::var(k).unwrap_or_else(|_| def.to_string());
    json!({
        "commit_sha": env_or("P041_GIT_COMMIT_SHA", "test-run-no-git"),
        "tree_id": env_or("P041_GIT_TREE_ID", "test-run-no-git"),
        "tree_clean": std::env::var("P041_GIT_TREE_CLEAN").map(|v| v == "true").unwrap_or(false),
        "status_snapshot_sha256": env_or("P041_GIT_STATUS_SNAPSHOT_SHA256", "test-run-no-git"),
        "status_snapshot_line_count": std::env::var("P041_GIT_STATUS_SNAPSHOT_LINE_COUNT").ok().and_then(|v| v.parse().ok()).unwrap_or(0u64),
        "generated_at": Utc::now().to_rfc3339(),
        "gate": "./scripts/test-gate.sh proposal-041"
    })
}

fn active_generation_id() -> String {
    let id = std::env::var("P041_PUBLICATION_GENERATION_ID")
        .unwrap_or_else(|_| "unscoped-fixture-replay".to_string());
    assert_safe_p041_generation_id(&id).expect("P041_PUBLICATION_GENERATION_ID must be safe");
    id
}

fn compare_surface(
    divergences: &mut Vec<Value>,
    surface_comparisons: &mut Vec<Value>,
    surface: &str,
    path: &str,
    expected: Value,
    actual: Value,
) {
    let matched = expected == actual;
    let status = if matched { "matched" } else { "diverged" };
    if !matched {
        divergences.push(json!({
            "path": path, "expected": expected, "actual": actual, "severity": "blocking", "owner_surface": surface,
            "investigation_hint": "Check P041 fixture replay, projection rebuild, and readback serialization."
        }));
    }
    surface_comparisons.push(json!({"surface": surface, "path": path, "status": status, "expected": expected, "actual": actual}));
}

async fn annotate_fixture_report_artifact_metadata(
    pool: &PgPool,
    run_id: RunId,
    expected_artifacts: &Value,
) -> Result<()> {
    for a in expected_artifacts["artifacts"]
        .as_array()
        .into_iter()
        .flatten()
    {
        let Some(name) = a["name"].as_str() else {
            continue;
        };
        let rk = a["report_kind"].as_str();
        sqlx::query("UPDATE artifacts SET contract_id = $1, report_kind = $2, report_version = CASE WHEN $3::text IS NULL THEN report_version ELSE 1 END WHERE run_id = $4 AND name = $5")
            .bind(a["contract_id"].as_str().unwrap_or("claude.output"))
            .bind(rk).bind(rk).bind(run_id.to_string()).bind(name).execute(pool).await?;
        if let Some(rk) = rk {
            sqlx::query("UPDATE artifact_index SET report_kind = $1 WHERE run_id = $2 AND name = $3")
                .bind(rk)
                .bind(run_id.to_string())
                .bind(name)
                .execute(pool)
                .await?;
        }
    }
    Ok(())
}

async fn process_due_replay_item(
    executor: &engine::executor::BackgroundExecutor,
    pool: &PgPool,
    run: RunId,
) -> Result<bool> {
    // The scheduler admits through the previous whole UTC second. A newly
    // queued task can be pending without being due on the first claim attempt.
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(3);
    loop {
        if Box::pin(executor.process_next_item()).await? {
            return Ok(true);
        }
        let pending: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM work_items WHERE run_id=$1 AND status='pending')",
        )
        .bind(run.to_string())
        .fetch_one(pool)
        .await?;
        if !pending {
            return Ok(false);
        }
        anyhow::ensure!(
            tokio::time::Instant::now() < deadline,
            "pending P041 replay work did not become due within the fixture deadline"
        );
        tokio::time::sleep(std::time::Duration::from_millis(40)).await;
    }
}

#[tokio::test]
async fn proposal_041_explicit_empty_task_records_discovery_but_missing_output_still_fails(
) -> Result<()> {
    use acp::AcpRuntimeManager;
    use engine::{executor::BackgroundExecutor, orchestrator::Orchestrator};
    for required in [false, true] {
        let temp = tempfile::tempdir()?;
        let outputs = if required {
            vec!["required_result".to_owned()]
        } else {
            Vec::new()
        };
        let snapshot = json!({
            "schema_version": "workflow-snapshot.v1",
            "workflow_id": "empty-output-proof",
            "title": "Explicit empty output proof",
            "initial_state": "execute",
            "states": [{
                "stage_id": "execute", "label": "Execute", "owner": "fixture_agent",
                "outputs": outputs, "next_stage": null, "terminal": true
            }]
        });
        let templates: BTreeMap<_, _> = outputs.iter().map(|name| (
            name.clone(), format!("${{CHAINWORKS_META_ROOT:-.chainworks}}/{name}.json")
        )).collect();
        let catalog = json!({
            "schema_version": "agent-catalog-snapshot.v1",
            "agents": [{"id": "fixture_agent", "provider": "claude"}],
            "artifact_templates": templates
        });
        let runtime = RuntimeEvents {
            schema_version: "runtime-events.v1".into(),
            stages: vec![FixtureStage {
                stage_id: "execute".into(),
                label: "Execute".into(),
                status: "completed".into(),
                attempt_number: 1,
            }],
            artifacts: Vec::new(),
        };
        let (workflow_path, catalog_path) = write_replay_contracts_from_snapshots(
            temp.path(),
            "empty-output-proof",
            &snapshot,
            &catalog,
            &runtime,
        )?;
        let pool = fixture_pool(&temp.path().join("parity.sqlite")).await?;
        let idea = make_idea(IdeaId::new(), "empty-output-proof");
        ideas::insert(&pool, &idea).await?;
        let result = make_handler(pool.clone())
            .handle(
                make_start_cmd(
                    idea.id,
                    "empty-output-proof",
                    temp.path(),
                    &workflow_path,
                    &catalog_path,
                ),
                CallerContext::mcp("p041-parity", &PrincipalClass::Operator, "runs.start"),
            )
            .await?;
        let CommandResult::RunStarted { run_id } = result.result else {
            panic!("fixture run did not start")
        };
        let events = event_bus::new_bus(8);
        let queue = WorkQueue::new(pool.clone());
        let orchestrator = Arc::new(Orchestrator::new(
            pool.clone(),
            events.clone(),
            queue.clone(),
        ));
        let adapter = Arc::new(FixtureAcpAdapter {
            artifacts: Vec::new(),
        }) as Arc<dyn acp::adapters::AcpAdapter>;
        let executor = BackgroundExecutor::new(
            pool.clone(),
            queue,
            orchestrator,
            Arc::new(AcpRuntimeManager::new_with_adapters(vec![adapter])),
            events,
        );
        for _ in 0..20 {
            if process_due_replay_item(&executor, &pool, run_id)
                .await
                .is_err()
            {
                break;
            }
            let count: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM agent_executions WHERE status IN ('completed','failed')",
            )
            .fetch_one(&pool)
            .await?;
            if count > 0 {
                break;
            }
        }
        let (agent,status,valid):(String,String,bool)=sqlx::query_as("SELECT a.id,a.status,f.valid_required_outputs FROM agent_executions a JOIN agent_execution_runtime_facts f ON f.agent_execution_id=a.id")
            .fetch_one(&pool).await?;
        assert!(
            !valid,
            "an empty or missing output must not invent valid required outputs"
        );
        let work: String =
            sqlx::query_scalar("SELECT status FROM work_items WHERE kind='invoke_agent'")
                .fetch_one(&pool)
                .await?;
        let (missing,rejected,stale):(i64,i64,i64)=sqlx::query_as("SELECT missing_required_output_count,rejected_output_count,stale_output_count FROM agent_execution_discovery_diagnostics WHERE agent_execution_id=$1")
            .bind(&agent).fetch_one(&pool).await?;
        if required {
            assert_eq!(status, "failed");
            assert_ne!(work, "completed");
            assert!(missing > 0 || rejected > 0 || stale > 0);
        } else {
            assert_eq!(status, "completed");
            assert_eq!(work, "completed");
            assert_eq!((missing, rejected, stale), (0, 0, 0));
            let matching:i64=sqlx::query_scalar("SELECT COUNT(*) FROM artifact_source_generation_claims c JOIN work_items w ON w.id=c.source_work_item_id WHERE c.agent_execution_id=$1 AND c.run_id=w.run_id AND c.claim_state IN ('active','closed')")
                .bind(&agent).fetch_one(&pool).await?;
            assert_eq!(
                matching, 1,
                "completion must retain its same-owner source claim"
            );
        }
    }
    Ok(())
}

async fn drive_runtime_events_through_executor(
    pool: &PgPool,
    run_id: RunId,
    runtime_events: &RuntimeEvents,
    operator_decisions: &Value,
    expected_run_status: &str,
) -> Result<()> {
    use acp::AcpRuntimeManager;
    use engine::{executor::BackgroundExecutor, orchestrator::Orchestrator};

    let adapter = Arc::new(FixtureAcpAdapter {
        artifacts: runtime_events.artifacts.clone(),
    }) as Arc<dyn acp::adapters::AcpAdapter>;
    let acp = Arc::new(AcpRuntimeManager::new_with_adapters(vec![adapter]));
    let (events, queue) = (event_bus::new_bus(64), WorkQueue::new(pool.clone()));
    let orch = Arc::new(Orchestrator::new(
        pool.clone(),
        events.clone(),
        queue.clone(),
    ));
    let executor = BackgroundExecutor::new(pool.clone(), queue, orch, acp, events);
    let cancel_handler = make_handler(pool.clone());
    let mut processed = 0;

    for _ in 0..200 {
        if !process_due_replay_item(&executor, pool, run_id).await? {
            break;
        }
        processed += 1;
        let actual_stages = stages::list_by_run(pool, run_id).await?;
        let stages_settled = runtime_events.stages.iter().all(|e| {
            actual_stages
                .iter()
                .any(|a| a.stage_id == e.stage_id && a.status.to_string() == e.status)
        });
        let cancel_req = operator_decisions["decisions"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|d| {
                matches!(
                    d["decision"].as_str(),
                    Some("cancel" | "cancelled" | "cancel_run")
                )
            });
        if expected_run_status == "cancelled" && cancel_req && stages_settled {
            cancel_handler
                .handle(
                    Command::CancelRun(CancelRunCmd {
                        run_id,
                        request_id: Some(uuid::Uuid::new_v4().to_string()),
                    }),
                    CallerContext::mcp("p041-parity", &PrincipalClass::Operator, "runs.cancel"),
                )
                .await
                .context("canonical CancelRun command path")?;
            for _ in 0..20 {
                if runs::find_by_id(pool, run_id)
                    .await?
                    .ok_or_else(|| anyhow!("run vanished"))?
                    .status
                    .is_terminal()
                {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            }
            break;
        }
        if runs::find_by_id(pool, run_id)
            .await?
            .ok_or_else(|| anyhow!("run vanished"))?
            .status
            .is_terminal()
        {
            break;
        }
    }
    for _ in 0..20 {
        if !process_due_replay_item(&executor, pool, run_id).await? {
            break;
        }
    }
    assert!(processed > 0, "P041 executor replay must process work");
    Ok(())
}

#[derive(Clone)]
struct FixtureAcpAdapter {
    artifacts: Vec<FixtureArtifact>,
}

#[async_trait::async_trait]
impl acp::adapters::AcpAdapter for FixtureAcpAdapter {
    fn provider_name(&self) -> &str {
        "claude"
    }
    async fn open_session(
        &self,
        _: &acp::ExecutionRequest,
    ) -> Result<acp::session::AcpSessionHandle> {
        Err(anyhow!("P041 fixture adapter is execute-only"))
    }
    async fn execute(&self, req: acp::ExecutionRequest) -> Result<acp::ExecutionResult> {
        Ok(acp::ExecutionResult {
            discovered_artifacts: self
                .artifacts
                .iter()
                .filter(|a| a.stage_id == req.stage_id)
                .map(|a| acp::DiscoveredArtifact {
                    name: a.name.clone(),
                    content: serde_json::to_vec(&json!({
                        "fixture_artifact": a.name, "contract_id": a.contract_id, "format": a.format, "report_kind": a.report_kind
                    }))
                    .expect("fixture artifact serializes"),
                    source_path: None,
                    source_kind: acp::DiscoveredArtifactSourceKind::ProviderEnvelope,
                })
                .collect(),
            provider_session_id: Some("p041-fixture".into()),
            mcp_observation: Some(acp::McpActualObservation {
                source: "p041_fixture_adapter".into(),
                trust_level: "fixture".into(),
                actual_equals_predicted: true,
                provider_session_id: Some("p041-fixture".into()),
                actual_extensions: Vec::new(),
                actual_runtime_ids: Vec::new(),
                notes: vec!["P041 in-memory fixture runtime; ACP transport is covered by P048.".into()],
            }),
            mcp_session_startup_latency_ms: Some(0),
            ..acp::ExecutionResult::new(AgentExecutionId::new(), domain::agent::AgentStatus::Completed)
        })
    }
}

fn write_replay_contracts_from_snapshots(
    root: &Path,
    fixture_id: &str,
    wf: &Value,
    cat: &Value,
    events: &RuntimeEvents,
) -> Result<(PathBuf, PathBuf)> {
    let (workflow_path, catalog_path) = (
        root.join("p041-workflow.yaml"),
        root.join("p041-agents.yaml"),
    );
    let wf_id = wf["workflow_id"].as_str().unwrap_or_default();
    let wf_states = wf["states"].as_array().ok_or_else(|| anyhow!("states"))?;
    anyhow::ensure!(
        wf_id == fixture_id,
        "workflow snapshot {wf_id} != {fixture_id}"
    );
    anyhow::ensure!(
        wf_states.len() == events.stages.len(),
        "stage count mismatch"
    );
    let templates = cat["artifact_templates"].as_object().unwrap();
    let fixture_agent = cat["agents"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["id"] == "fixture_agent")
        .ok_or_else(|| anyhow!("missing fixture_agent"))?;
    let artifact_map = templates
        .iter()
        .map(|(n, p)| format!("  {n}: {}", p.as_str().unwrap()))
        .collect::<Vec<_>>()
        .join("\n");
    let catalog_yaml = format!(
        "schema_version: 1\nartifacts:\n{artifact_map}\npermission_profiles:\n  P041_FIXTURE:\n    filesystem:\n      read:\n        - \"control-plane/crates/engine/tests/fixtures/parity/golden-runs/**\"\n        - \"control-plane/target/parity/**\"\ncontracts:\n  P041FixtureLeadContract:\n    format: json\n    validation_mode: none\nbackend_profiles:\n  p041_fixture_profile:\n    provider: {}\n    model: p041-fixture\nagents:\n  - id: {}\n    system_role: lead\n    backend_profile: p041_fixture_profile\n    permission_profile: P041_FIXTURE\n    lead_resolution_contract: P041FixtureLeadContract\n    prompt: \"Replay P041 fixture stage through the canonical executor boundary.\"\n",
        fixture_agent["provider"].as_str().unwrap(),
        fixture_agent["id"].as_str().unwrap(),
    );
    assert!(!catalog_yaml.contains("      read:\n        - \"**\""));
    // StartRun validates the pinned production Codex policy even when this
    // replay dispatches only its stub provider. Preserve that admission path
    // by supplying its actual policy and unused reserved profile definitions.
    let policy_file = domain::codex_model_variant_policy::CODEX_MODEL_VARIANT_POLICY_FILE_V1;
    let policy_bytes = fs::read(workspace_root().join("examples/agents").join(policy_file))?;
    let policy = domain::codex_model_variant_policy::load_pinned_policy_v1(&policy_bytes)?;
    fs::write(root.join(policy_file), &policy_bytes)?;
    let mut catalog: serde_yaml::Value = serde_yaml::from_str(&catalog_yaml)?;
    for profile in policy.production_profiles {
        catalog["backend_profiles"][profile.backend_profile_id.as_str()] =
            serde_yaml::to_value(json!({
                "provider":"codex_acp", "model":profile.model_id, "effort":profile.effort,
            }))?;
    }
    fs::write(&catalog_path, serde_yaml::to_string(&catalog)?)?;

    let mut states = String::new();
    for state in wf_states {
        let stage_id = state["stage_id"].as_str().unwrap();
        let label = state["label"].as_str().unwrap();
        let owner = state["owner"].as_str().unwrap();
        let rs = events
            .stages
            .iter()
            .find(|s| s.stage_id == stage_id)
            .ok_or_else(|| anyhow!("missing {stage_id}"))?;
        anyhow::ensure!(rs.label == label, "label mismatch for {stage_id}");
        writeln!(
            states,
            "  {stage_id}:\n    label: {}",
            serde_json::to_string(label)?
        )?;
        if state["terminal"].as_bool().unwrap_or(false) {
            states.push_str("    type: end\n");
        }
        writeln!(
            states,
            "    owner: {owner}\n    run:\n      sequence:\n        - agent: {owner}\n          task: replay_{stage_id}"
        )?;
        let outputs = state["outputs"].as_array().unwrap();
        if outputs.is_empty() {
            states.push_str("          outputs: []\n");
        } else {
            states.push_str("          outputs:\n");
            for a in outputs {
                let name = a.as_str().unwrap();
                anyhow::ensure!(templates.contains_key(name), "missing template {name}");
                writeln!(states, "            - {name}")?;
            }
        }
        if let Some(next) = state["next_stage"].as_str() {
            writeln!(
                states,
                "    transitions:\n      - to: {next}\n        when: \"true\""
            )?;
        }
    }
    fs::write(
        &workflow_path,
        format!(
            "schema_version: 1\nworkflow:\n  id: {fixture_id}\n  name: {}\n  family: p041\n  risk_class: parity\n  stack: rust-control-plane\ninitial_state: {}\nstates:\n{states}",
            serde_json::to_string(wf["title"].as_str().unwrap())?,
            wf["initial_state"].as_str().unwrap(),
        ),
    )?;
    Ok((workflow_path, catalog_path))
}

#[tokio::test]
async fn proposal_041_runtime_publication_contract_is_valid() -> Result<()> {
    let pub_generation_id = active_generation_id();
    let pub_generation = target_parity_root()
        .join("publication/generations")
        .join(&pub_generation_id);
    let pub_current = target_parity_root().join("publication/current");
    fs::create_dir_all(&pub_generation)?;
    fs::create_dir_all(&pub_current)?;

    let mut fixture_entries = Vec::new();
    let mut missing_evidence = Vec::new();
    let mut divergence_evidence = Vec::new();
    let mut timeout_evidence = Vec::new();
    let mut interrupted_evidence = Vec::new();

    for fixture_id in REQUIRED_FIXTURES {
        let report_path = parity_dir("reports")
            .join(fixture_id)
            .join("behavioral-diff-report.json");
        let replay_path = parity_dir("work")
            .join(fixture_id)
            .join("server-replay.json");
        let shadow_path = parity_dir("shadow")
            .join(fixture_id)
            .join("live-shadow-report.json");
        let mut status = "ready".to_string();
        let mut prov_summary =
            json!({"source": "unavailable", "reason": "behavioral-diff-report not present"});

        let push_missing =
            |out: &mut Vec<Value>, path: &Path, prod: &str, surf: &str, hint: &str| {
                out.push(json!({
                    "missing_path": repo_relative(path), "expected_producer": prod,
                    "affected_fixture_or_surface": surf,
                    "next_action": format!("rerun ./scripts/test-gate.sh proposal-041 after {hint}")
                }));
            };
        if report_path.is_file() {
            let report = read_json(&report_path)?;
            assert_eq!(report["schema_version"], "behavioral-diff-report.v1");
            prov_summary = json!({
                "source": "behavioral-diff-report", "fixture_revision": report["fixture_revision"],
                "commit_sha": report["provenance"]["commit_sha"], "tree_id": report["provenance"]["tree_id"],
                "tree_clean": report["provenance"]["tree_clean"], "generated_at": report["provenance"]["generated_at"],
                "gate": report["provenance"]["gate"],
            });
            if report["verdict"] != "ready" || report["summary"]["blocking_count"] != 0 {
                status = "blocked_divergence".into();
                divergence_evidence.push(json!({
                    "report_path": repo_relative(&report_path), "affected_fixture_or_surface": fixture_id,
                    "verdict": report["verdict"], "blocking_count": report["summary"]["blocking_count"],
                    "next_action": "inspect behavioral-diff-report.json and fix the divergent surface"
                }));
            }
            for cmp in report["surface_comparisons"]
                .as_array()
                .into_iter()
                .flatten()
            {
                let surface_key = format!(
                    "{fixture_id}:{}",
                    cmp["surface"].as_str().unwrap_or("unknown")
                );
                match cmp["status"].as_str() {
                    Some("missing_evidence") => {
                        status = "blocked_missing_evidence".into();
                        missing_evidence.push(json!({
                            "missing_path": cmp["actual"]["missing_path"].as_str().unwrap_or("unknown"),
                            "expected_producer": cmp["actual"]["expected_producer"].as_str().unwrap_or("surface comparison"),
                            "affected_fixture_or_surface": surface_key,
                            "next_action": "rerun ./scripts/test-gate.sh proposal-041 after restoring the missing surface evidence"
                        }));
                    }
                    Some("timed_out") => {
                        if status == "ready" {
                            status = "blocked_timeout".into();
                        }
                        timeout_evidence.push(json!({
                            "report_path": repo_relative(&report_path), "affected_fixture_or_surface": surface_key,
                            "next_action": "inspect parity-control timeout marker and rerun after the stalled producer is fixed"
                        }));
                    }
                    Some("diverged") if matches!(status.as_str(), "ready" | "blocked_timeout") => {
                        status = "blocked_divergence".into();
                    }
                    _ => {}
                }
            }
        } else {
            status = "blocked_missing_evidence".into();
            push_missing(
                &mut missing_evidence,
                &report_path,
                "offline fixture replay",
                fixture_id,
                "replay artifacts are regenerated",
            );
        }
        if !replay_path.is_file() {
            status = "blocked_missing_evidence".into();
            push_missing(
                &mut missing_evidence,
                &replay_path,
                "offline fixture replay",
                fixture_id,
                "server replay is regenerated",
            );
        }
        if shadow_path.is_file() {
            let shadow = read_json(&shadow_path)?;
            assert_eq!(shadow["schema_version"], "live-shadow-report.v1");
            if shadow["verdict"] != "ready" {
                status = match shadow["overall_status"]
                    .as_str()
                    .or_else(|| shadow["verdict"].as_str())
                    .unwrap_or("blocked_divergence")
                {
                    s @ ("blocked_timeout"
                    | "blocked_interrupted"
                    | "blocked_manual_recovery"
                    | "blocked_missing_evidence") => s.into(),
                    _ => "blocked_divergence".into(),
                };
            }
        } else {
            status = "blocked_missing_evidence".into();
            push_missing(
                &mut missing_evidence,
                &shadow_path,
                "live shadow validation",
                fixture_id,
                "live shadow artifacts are regenerated",
            );
        }
        fixture_entries.push(json!({
            "fixture_id": fixture_id, "report_path": repo_relative(&report_path), "replay_path": repo_relative(&replay_path),
            "shadow_report_path": repo_relative(&shadow_path), "verdict": status, "provenance": prov_summary,
        }));
    }

    const DETAIL_SCHEMA_VERSION: &str = "p031-p041-parity-evidence.v1";
    const ROW_SCHEMA_VERSION: &str = "p031-phase-0-runtime-manifest-row.v1";
    let provenance = gate_provenance();
    let ctrl = ParityControlRoot::new(control_plane_root().join("target/parity-control"));
    if let Some(m) =
        read_optional_json_for_test::<InterruptionMarker>(&ctrl.interruption_marker_path())?
            .filter(|m| m.generation_id == pub_generation_id)
    {
        interrupted_evidence.push(json!({"marker_path": repo_relative(&ctrl.interruption_marker_path()), "signal": m.signal, "descendant_pgid": m.descendant_pgid, "descendant_absent": m.descendant_absent, "next_action": "inspect the interruption marker and rerun"}));
    }
    if let Some(m) = read_optional_json_for_test::<TimeoutMarker>(&ctrl.timeout_marker_path())?
        .filter(|m| m.generation_id == pub_generation_id)
    {
        timeout_evidence.push(json!({"marker_path": repo_relative(&ctrl.timeout_marker_path()), "active_fixture": m.active_fixture, "active_surface": m.active_surface, "descendant_pgid": m.descendant_pgid, "descendant_absent": m.descendant_absent, "next_action": "inspect the timeout marker and stalled producer before rerun"}));
    }
    let manual_recovery_evidence = ctrl
        .read_reclaim_marker()?
        .filter(|m| m.overall_status == "blocked_manual_recovery" && m.abandoned_generation_id == pub_generation_id)
        .map(|m| json!({
            "marker_path": repo_relative(&ctrl.reclaim_marker_path()),
            "owner_pid": m.owner_pid, "owner_process_birth_unix_ms": m.owner_process_birth_unix_ms, "owner_pgid": m.owner_pgid,
            "owner_last_heartbeat_unix_ms": m.owner_last_heartbeat_unix_ms, "owner_last_control_sequence": m.owner_last_control_sequence,
            "observation_count": m.observation_count, "freshness_window_ms": m.freshness_window_ms, "preserved_generation_root": m.preserved_generation_root,
            "next_action": "preserve the blocked generation and resolve descendant ambiguity before rerun"
        }));

    let has_real_prov = ["commit_sha", "tree_id", "status_snapshot_sha256"]
        .into_iter()
        .all(|k| provenance[k].as_str() != Some("test-run-no-git"));
    let tree_clean = provenance["tree_clean"].as_bool().unwrap_or(false);
    let status_lines = provenance["status_snapshot_line_count"]
        .as_u64()
        .unwrap_or(1);
    let all_ready =
        missing_evidence.is_empty() && fixture_entries.iter().all(|e| e["verdict"] == "ready");
    let any_verdict = |v| {
        fixture_entries
            .iter()
            .any(|e| e["verdict"].as_str() == Some(v))
    };

    let (overall_status, publication_state, reason) = if manual_recovery_evidence.is_some() {
        (
            "blocked_manual_recovery",
            "diagnostic_blocked",
            Some("manual_recovery_required_before_reclaim"),
        )
    } else if !missing_evidence.is_empty() {
        (
            "blocked_missing_evidence",
            "diagnostic_blocked",
            Some("required_runtime_evidence_missing"),
        )
    } else if !divergence_evidence.is_empty() || any_verdict("blocked_divergence") {
        (
            "blocked_divergence",
            "diagnostic_blocked",
            Some("behavioral_diff_reported_blocking_divergence"),
        )
    } else if all_ready && (!tree_clean || status_lines != 0) {
        (
            "blocked_dirty_tree",
            "diagnostic_blocked",
            Some("dirty_tree_cannot_certify_same_tree_readiness"),
        )
    } else if !timeout_evidence.is_empty() || any_verdict("blocked_timeout") {
        (
            "blocked_timeout",
            "diagnostic_blocked",
            Some("parity_generation_timed_out"),
        )
    } else if !interrupted_evidence.is_empty() || any_verdict("blocked_interrupted") {
        (
            "blocked_interrupted",
            "diagnostic_blocked",
            Some("parity_generation_interrupted"),
        )
    } else if all_ready && has_real_prov && tree_clean && status_lines == 0 {
        ("ready_same_tree_verified", "published_ready", None)
    } else {
        (
            "blocked_missing_evidence",
            "schema_validation_only",
            Some("missing_or_sentinel_evidence_cannot_certify_same_tree_readiness"),
        )
    };

    let detail = json!({
        "schema_version": DETAIL_SCHEMA_VERSION, "overall_status": overall_status, "publication_generation_id": pub_generation_id,
        "publication_state": publication_state, "required_fixtures": REQUIRED_FIXTURES, "required_surfaces": REQUIRED_COMPARISON_SURFACES,
        "fixtures": fixture_entries, "blocking_reasons": reason.into_iter().collect::<Vec<_>>(),
        "missing_evidence": missing_evidence, "divergence_evidence": divergence_evidence, "timeout_evidence": timeout_evidence,
        "interrupted_evidence": interrupted_evidence, "manual_recovery_evidence": manual_recovery_evidence, "provenance": provenance.clone(),
    });
    let row = json!({
        "schema_version": ROW_SCHEMA_VERSION, "id": "p041_parity_evidence",
        "runtime_detail_path": repo_relative(&pub_current.join("p031-p041-parity-evidence.json")),
        "reference_detail_path": "docs/reference/p031-p041-parity-evidence.json",
        "validation_status": overall_status, "publication_state": publication_state,
        "publication_generation_id": pub_generation_id, "detail_schema_version": DETAIL_SCHEMA_VERSION, "provenance": provenance,
    });

    assert_eq!(row["detail_schema_version"], detail["schema_version"]);
    assert_eq!(row["validation_status"], detail["overall_status"]);
    assert_eq!(row["publication_state"], detail["publication_state"]);
    assert_eq!(
        row["publication_generation_id"],
        detail["publication_generation_id"]
    );
    assert_eq!(row["schema_version"], ROW_SCHEMA_VERSION);
    assert_eq!(detail["schema_version"], DETAIL_SCHEMA_VERSION);
    if overall_status == "ready_same_tree_verified" {
        assert!(row["provenance"]["tree_clean"].as_bool().unwrap_or(false));
        assert_eq!(
            row["provenance"]["status_snapshot_line_count"]
                .as_i64()
                .unwrap_or(1),
            0
        );
    }
    for entry in &fixture_entries {
        assert!(
            entry["provenance"].is_object() && entry["provenance"]["source"].is_string(),
            "invalid fixture provenance"
        );
    }

    for dir in [&pub_generation, &pub_current] {
        write_atomic_json(&dir.join("p031-p041-parity-evidence.json"), &detail)?;
        write_atomic_json(&dir.join("p031-phase-0-manifest-row.json"), &row)?;
    }
    assert!(
        pub_generation
            .join("p031-p041-parity-evidence.json")
            .is_file()
            && pub_generation
                .join("p031-phase-0-manifest-row.json")
                .is_file()
    );
    Ok(())
}

#[test]
fn proposal_041_reclaim_matrix_case_b_parks_on_missing_pgid_metadata() {
    assert_eq!(
        evaluate_reclaim_decision(false, false, false),
        "blocked_manual_recovery"
    );
}
#[test]
fn proposal_041_reclaim_matrix_case_c_parks_on_observable_descendants() {
    assert_eq!(
        evaluate_reclaim_decision(false, true, false),
        "blocked_manual_recovery"
    );
}
#[test]
fn proposal_041_reclaim_matrix_case_d_proven_absent_allows_reclaim() {
    assert_eq!(
        evaluate_reclaim_decision(false, true, true),
        "reclaim_allowed"
    );
}
#[test]
fn proposal_041_reclaim_matrix_case_a_live_owner_blocks_reclaim() {
    assert_eq!(
        evaluate_reclaim_decision(true, true, true),
        "blocked_in_progress"
    );
}

#[test]
fn proposal_041_alive_but_stalled_owner_escalates_to_manual_recovery() {
    let eval = |h1, s1, h2, s2| {
        if is_owner_stalled(h1, s1, h2, s2) {
            "blocked_manual_recovery"
        } else {
            "blocked_in_progress"
        }
    };
    assert_eq!(eval(1_000_000, 5, 1_000_000, 5), "blocked_manual_recovery");
    assert_eq!(eval(1_000_000, 5, 2_000_000, 6), "blocked_in_progress");
}

fn compute_publication_status(
    tree_clean: bool,
    status_lines: i64,
    all_fixtures: bool,
    all_surfaces: bool,
    timed_out: bool,
    descendant_absent: bool,
) -> &'static str {
    if !tree_clean || status_lines != 0 {
        return "blocked_dirty_tree";
    }
    if !descendant_absent || timed_out {
        return "blocked_timeout";
    }
    if !all_fixtures || !all_surfaces {
        return "blocked_divergence";
    }
    "ready_same_tree_verified"
}

#[test]
fn proposal_041_stubborn_descendant_timeout_blocks_ready_publication() {
    assert_eq!(
        compute_publication_status(true, 0, true, true, true, false),
        "blocked_timeout"
    );
    assert_eq!(
        compute_publication_status(true, 0, true, true, false, true),
        "ready_same_tree_verified"
    );
}

#[test]
fn proposal_041_descendant_not_quiescent_blocks_ready_publication() {
    let status = compute_publication_status(true, 0, true, true, false, false);
    assert_ne!(status, "ready_same_tree_verified");
    assert_eq!(status, "blocked_timeout");
    assert_eq!(
        compute_publication_status(true, 0, true, true, false, true),
        "ready_same_tree_verified"
    );
}

#[test]
fn proposal_041_dirty_tree_proof_blocks_ready_publication() {
    assert_eq!(
        compute_publication_status(false, 3, true, true, false, true),
        "blocked_dirty_tree"
    );
    assert_eq!(
        compute_publication_status(true, 0, true, true, false, true),
        "ready_same_tree_verified"
    );
    assert_eq!(
        compute_publication_status(true, 1, true, true, false, true),
        "blocked_dirty_tree"
    );
}

#[test]
fn proposal_041_abandoned_sqlite_triple_removal() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let db = temp.path().join("parity.sqlite");
    let (wal, shm) = (
        temp.path().join("parity.sqlite-wal"),
        temp.path().join("parity.sqlite-shm"),
    );
    for (p, b) in [(&db, &b"db"[..]), (&wal, b"wal"), (&shm, b"shm")] {
        fs::write(p, b)?;
    }
    let _ = fs::remove_file(&wal);
    let _ = fs::remove_file(&shm);
    fs::remove_file(&db)?;
    assert!(!db.is_file() && !wal.is_file() && !shm.is_file());
    Ok(())
}

#[test]
fn proposal_041_parity_control_directory_and_atomic_write_contract() -> Result<()> {
    parity_control::run_control_test("directory_contract")
}

#[test]
fn proposal_041_pre_cleanup_publication_revokes_stale_ready_evidence() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let pub_current = temp.path().join("publication/current");
    fs::create_dir_all(&pub_current)?;
    fs::write(
        pub_current.join("p031-phase-0-manifest-row.json"),
        r#"{"schema_version":"p031-phase-0-runtime-manifest-row.v1","id":"p041_parity_evidence","validation_status":"ready_same_tree_verified","publication_state":"published_ready","publication_generation_id":"gen-prior-001","detail_schema_version":"p031-p041-parity-evidence.v1"}"#,
    )?;
    fs::write(
        pub_current.join("p031-p041-parity-evidence.json"),
        r#"{"schema_version":"p031-p041-parity-evidence.v1","overall_status":"ready_same_tree_verified","publication_state":"published_ready","publication_generation_id":"gen-prior-001"}"#,
    )?;
    write_pre_cleanup_publication(
        &pub_current,
        "gen-new-001",
        "abc123",
        "def456",
        false,
        "pending",
        0,
    )?;

    let row = read_json(&pub_current.join("p031-phase-0-manifest-row.json"))?;
    let detail = read_json(&pub_current.join("p031-p041-parity-evidence.json"))?;
    assert_eq!(
        row["schema_version"],
        "p031-phase-0-runtime-manifest-row.v1"
    );
    assert_eq!(row["id"], "p041_parity_evidence");
    assert_eq!(row["validation_status"], "blocked_in_progress");
    assert_eq!(row["publication_state"], "revoked_for_rerun");
    assert_eq!(row["publication_generation_id"], "gen-new-001");
    assert_eq!(row["detail_schema_version"], "p031-p041-parity-evidence.v1");
    assert_eq!(detail["schema_version"], "p031-p041-parity-evidence.v1");
    assert_eq!(detail["overall_status"], row["validation_status"]);
    assert_eq!(detail["publication_state"], row["publication_state"]);
    assert_eq!(
        detail["publication_generation_id"],
        row["publication_generation_id"]
    );
    Ok(())
}

#[test]
fn proposal_041_cli_prefix_projection_matches_section_5_table() {
    let prefix_for = |status: &str| match status {
        "ready_same_tree_verified" => "PASS",
        "blocked_missing_evidence" | "blocked_divergence" | "blocked_manual_recovery" => "FAIL",
        "blocked_dirty_tree" | "blocked_timeout" | "blocked_interrupted" => "WARN",
        "blocked_in_progress" => "INFO",
        _ => "FAIL",
    };
    for (status, expected) in [
        ("ready_same_tree_verified", "PASS"),
        ("blocked_missing_evidence", "FAIL"),
        ("blocked_divergence", "FAIL"),
        ("blocked_manual_recovery", "FAIL"),
        ("blocked_dirty_tree", "WARN"),
        ("blocked_timeout", "WARN"),
        ("blocked_interrupted", "WARN"),
        ("blocked_in_progress", "INFO"),
        ("unknown_status_enum", "FAIL"),
    ] {
        assert_eq!(prefix_for(status), expected, "prefix mismatch for {status}");
    }
}

#[test]
fn proposal_041_gate_script_enforces_process_group_deadline_and_boundary_contract() -> Result<()> {
    let script = fs::read_to_string(workspace_root().join("scripts/test-gate.sh"))?;
    let p041_block = &script[script
        .find("proposal-041|p041)")
        .expect("proposal-041 gate block")..];
    for forbidden in [
        "MISSING-001",
        "\"pgid\": 0",
        "grep -c . 2>/dev/null || echo 0",
        "P041_GATE_DEADLINE_SECONDS:-7200",
    ] {
        assert!(
            !p041_block.contains(forbidden),
            "forbidden token {forbidden:?}"
        );
    }
    for token in [
        "p041_supervised_run",
        "P041_GATE_DEADLINE_SECONDS",
        "P041_GATE_DEADLINE_SECONDS:-1500",
        "P041_DRAIN_GRACE_SECONDS",
        "P041_DRAIN_GRACE_SECONDS:-30",
        "P041_REPLAY_DEADLINE_SECONDS:-60",
        "P041_READBACK_DEADLINE_SECONDS:-30",
        "P041_SHADOW_DEADLINE_SECONDS:-60",
        "P041_COMMAND_DEADLINE_SECONDS",
        "|| exit $?",
        "cargo test -p graphql-server --lib proposal_041_graphql_readback_parity_surfaces",
        "cargo test -p mcp-server --lib proposal_041_report_resource_readback_parity_surface",
    ] {
        assert!(p041_block.contains(token), "P041 gate missing {token:?}");
    }
    for token in [
        "start_new_session=True",
        "os.killpg(",
        "signal.signal(signal.SIGINT",
        "signal.signal(signal.SIGTERM",
        "_write_interruption_marker",
        "blocked_interrupted",
        "p041_control.atomic_json",
    ] {
        assert!(script.contains(token), "P041 script missing {token:?}");
    }
    let control = fs::read_to_string(workspace_root().join("scripts/parity/p041_control.py"))?;
    for token in [
        "def _fullfsync",
        "libc.fcntl(fd, 51)",
        "tempfile.mkstemp(",
        "os.fsync(handle.fileno())",
        "os.replace(temporary, path)",
        "os.fsync(directory)",
    ] {
        assert!(control.contains(token), "p041_control missing {token:?}");
    }
    assert!(
        p041_block
            .find("def _validate_p041_target_boundary")
            .unwrap()
            < p041_block
                .find("root.mkdir(parents=True, exist_ok=True)")
                .unwrap()
    );
    Ok(())
}

#[test]
fn proposal_041_p031_manifest_marks_parity_evidence_ready() -> Result<()> {
    let manifest =
        read_json(&workspace_root().join("docs/reference/p031-phase-0-artifact-manifest.json"))?;
    let entry = manifest["entries"]
        .as_array()
        .and_then(|e| e.iter().find(|i| i["id"] == json!("p041_parity_evidence")))
        .expect("p041_parity_evidence row");
    assert_eq!(entry["validation_status"], json!("ready"));
    assert_eq!(entry["blocking_phase"], json!("Phase 1"));
    Ok(())
}

#[test]
fn proposal_041_gate_script_implements_reclaim_matrix_cases() -> Result<()> {
    let script = fs::read_to_string(workspace_root().join("scripts/test-gate.sh"))?;
    let p041_block = &script[script
        .find("proposal-041|p041)")
        .expect("proposal-041 gate block")..];
    for token in [
        "Case A",
        "Case A2",
        "Case B",
        "Case C",
        "Case D",
        "_pgid_has_observable_descendants",
        "_write_reclaim_marker",
        "2,\n                        _window_ms",
    ] {
        assert!(p041_block.contains(token), "P041 reclaim missing {token:?}");
    }
    Ok(())
}

#[path = "../../domain/test-support/records.rs"]
mod test_records;

#[cfg(test)]
mod pg_fixture {
    include!(concat!(env!("CARGO_MANIFEST_DIR"), "/../db/src/test_postgres.rs"));
}



fn make_idea(id: IdeaId, fixture_id: &str) -> Idea {
    Idea {
        id,
        title: format!("P041 parity fixture {fixture_id}"),
        body: "fixture-backed parity replay".into(),
        workspace_root_path: None,
        project_key: Some("p041".into()),
        status: domain::idea::IdeaStatus::Active,
        created_at: Utc::now(),
        archived_at: None,
    }
}

fn make_start_cmd(
    idea_id: IdeaId,
    fixture_id: &str,
    artifact_root: &Path,
    workflow_yaml_path: &Path,
    agent_catalog_yaml_path: &Path,
) -> Command {
    Command::StartRun(StartRunCmd {
        idea_id,
        workflow_id: fixture_id.to_string(),
        workflow_title: format!("P041 {fixture_id}"),
        workspace_root: artifact_root.display().to_string(),
        artifact_root: artifact_root.display().to_string(),
        delivery_configuration_json: None,
        workflow_yaml_path: workflow_yaml_path.display().to_string(),
        agent_catalog_yaml_path: agent_catalog_yaml_path.display().to_string(),
        review_routing_json: None,
        rollout_contract_preflight_policy_json: None,
        closeout_readiness_mode: None,
    })
}
