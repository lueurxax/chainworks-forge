// boundary-no-op: carry-forward tests retain the original Git inputs and workspace setup.
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::Arc,
};

use super::preview_types::{InputReference, PreviewInput, PreviewSelection, PreviewTarget};
use domain::{ids::RunId, run::DeliveryConfiguration, run_carry_forward::ContentDigest};
use serde_json::{json, Value};
use sqlx::PgPool;
use uuid::Uuid;

pub(crate) fn git_output(root: &Path, args: &[&str]) -> Vec<u8> {
    let out = Command::new("/usr/bin/git")
        .current_dir(root)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .args([
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    out.stdout
}

pub(crate) fn git(root: &Path, args: &[&str]) {
    git_output(root, args);
}

pub(crate) fn git_commit(root: &Path, msg: &str) {
    git(
        root,
        &[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "commit",
            "-qm",
            msg,
        ],
    );
}

pub(crate) fn git_head(root: &Path) -> String {
    String::from_utf8(git_output(root, &["rev-parse", "HEAD"]))
        .unwrap()
        .trim()
        .to_owned()
}

pub(crate) fn write_mk(path: &Path, bytes: &[u8]) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, bytes).unwrap();
}

pub(crate) fn copy_tree(source: &Path, target: &Path) {
    fs::create_dir_all(target).unwrap();
    for item in fs::read_dir(source).unwrap() {
        let item = item.unwrap();
        if item.file_type().unwrap().is_dir() {
            copy_tree(&item.path(), &target.join(item.file_name()));
        } else {
            fs::copy(item.path(), target.join(item.file_name())).unwrap();
        }
    }
}

pub(crate) fn commit_fixture_base(root: &Path, message: &str) {
    git(root, &["init", "-q"]);
    git(root, &["add", "."]);
    git_commit(root, message);
}

pub(crate) async fn open_pool(path: &Path) -> (PgPool, Arc<db::writer::DbWriter>) {
    let url = format!("{}", path.display());
    // Startup recovery may publish progress before the test regains control.
    let pool = pg_fixture::registered(&url).await.unwrap();
    let writer = db::writer::shared_writer_for_sync(&pool).unwrap();
    (pool, writer)
}

pub(crate) fn delivery_json(repo_id: &str, repo_root: &Path, wt_base: &Path) -> String {
    serde_json::to_string(&DeliveryConfiguration {
        repo_identifier: repo_id.into(),
        repo_root: repo_root.to_str().unwrap().into(),
        base_branch: "HEAD".into(),
        worktree_base_path: wt_base.to_str().unwrap().into(),
        target_branch: "fixture-delivery".into(),
        release_target_id: Some("fixture".into()),
        release_mode: Some("sandbox".into()),
    })
    .unwrap()
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn seed_blocked_run(
    pool: &PgPool,
    idea: &str,
    run: RunId,
    ws_root: &Path,
    wt_root: &Path,
    meta_dir: &Path,
    meta_val: &str,
    plan: &workflow::plan::RunPlan,
    catalog: &Path,
    delivery: &str,
    head: &str,
) {
    let (ws, wt, md, cat) = (
        ws_root.to_str().unwrap(),
        wt_root.to_str().unwrap(),
        meta_dir.to_str().unwrap(),
        catalog.to_str().unwrap(),
    );
    let rid = run.to_string();
    sqlx::query("INSERT INTO ideas(id,title,body,workspace_root_path,created_at) VALUES ($1,'Source','Body',$2,'2026-09-20T00:00:00Z')")
        .bind(idea).bind(ws).execute(pool).await.unwrap();
    sqlx::query("INSERT INTO runs(id,idea_id,status,workflow_id,workflow_title,workspace_root,artifact_root,started_at,current_state,worktree_root,chainworks_meta_root,workflow_snapshot_json,catalog_snapshot_json,workflow_snapshot_hash,catalog_snapshot_hash,delivery_configuration_json,agent_catalog_yaml_path,base_branch,base_revision) VALUES ($1,$2,'blocked','proposal_to_release','Workflow',$3,$4,'2026-09-20T00:00:00Z','state_7_implementation_started',$5,$6,$7,$8,$9,$10,$11,$12,'HEAD',$13)")
        .bind(&rid).bind(idea).bind(ws).bind(md).bind(wt).bind(meta_val)
        .bind(&plan.workflow_snapshot_json).bind(&plan.catalog_snapshot_json)
        .bind(&plan.workflow_snapshot_hash).bind(&plan.catalog_snapshot_hash)
        .bind(delivery).bind(cat).bind(head).execute(pool).await.unwrap();
    sqlx::query("INSERT INTO stage_executions(id,run_id,stage_id,label,status,iteration,attempt_number,started_at) VALUES ($1,$2,'state_7_implementation_started','Implementation','blocked',0,1,'2026-09-20T00:00:00Z')")
        .bind(Uuid::new_v4().to_string()).bind(&rid).execute(pool).await.unwrap();
    sqlx::query("INSERT INTO approvals(id,run_id,stage_id,decision,requested_at,decided_at) VALUES ($1,$2,'state_6_implementation_approval','granted','2026-09-19T00:00:00Z','2026-09-19T01:00:00Z')")
        .bind(Uuid::new_v4().to_string()).bind(&rid).execute(pool).await.unwrap();
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn insert_artifact(
    pool: &PgPool,
    id: Uuid,
    run: RunId,
    stage: &str,
    agent: &str,
    name: &str,
    contract: &str,
    path: &Path,
    bytes: &[u8],
) {
    let sha = ContentDigest::of(bytes);
    sqlx::query("INSERT INTO artifacts(id,run_id,stage_id,agent_id,name,contract_id,format,file_path,checksum_sha256,size_bytes,provider,created_at) VALUES ($1,$2,$3,$4,$5,$6,'markdown',$7,$8,$9,'fixture','2026-09-20T00:00:00Z')")
        .bind(id.to_string()).bind(run.to_string()).bind(stage).bind(agent)
        .bind(name).bind(contract).bind(path.to_str().unwrap())
        .bind(sha.as_str().strip_prefix("sha256:").unwrap()).bind(bytes.len() as i64)
        .execute(pool).await.unwrap();
}

/// Accept documents of a stopped run the way its earlier stages did.
pub(crate) async fn accept_records(
    pool: &PgPool,
    run: RunId,
    outputs: &[(&str, &str, &str)],
) -> Vec<Uuid> {
    use db::repos::workflow_outputs;
    let stage = Uuid::new_v4().to_string();
    sqlx::query("INSERT INTO stage_executions(id,run_id,stage_id,label,status,iteration,attempt_number,started_at) SELECT $1,$2,'state_5_proposal_refined','Earlier work','running',0,1+COUNT(*),'2026-09-19T00:00:00Z' FROM stage_executions WHERE run_id=$2 AND stage_id='state_5_proposal_refined'")
        .bind(&stage).bind(run.to_string()).execute(pool).await.unwrap();
    let bodies = outputs
        .iter()
        .map(|(name, _, body)| (name.to_string(), body.to_string()))
        .collect();
    let schemas: serde_json::Map<_, _> = outputs
        .iter()
        .map(|(name, contract, _)| (name.to_string(), json!([contract, "json"])))
        .collect();
    let request = workflow_outputs::CommitOutputs {
        run_id: run,
        stage_execution_id: &stage,
        agent_execution_id: None,
        expected_generation: workflow_outputs::current_generation(pool, run)
            .await
            .unwrap(),
        idempotency_key: &stage,
        inputs: &[],
        outputs: &bodies,
    };
    let prepared = workflow_outputs::prepare(pool, &request).await.unwrap();
    let mut tx = db::writer::begin_repository_transaction(pool, "workflow_outputs.commit")
        .await
        .unwrap();
    let generation = workflow_outputs::commit_prepared_tx(&mut tx, &prepared)
        .await
        .unwrap();
    workflow_outputs::native::index_artifacts(
        &mut tx,
        &run.to_string(),
        generation,
        &Value::Object(schemas),
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    sqlx::query("UPDATE stage_executions SET status='completed',completed_at='2026-09-19T00:30:00Z' WHERE id=$1")
        .bind(&stage).execute(pool).await.unwrap();
    let listed = db::repos::artifacts::list_by_run(pool, run).await.unwrap();
    let find = |name: &str| {
        let uri = format!("chainworks://runs/{run}/workflow-outputs/{generation}/{name}");
        listed.iter().find(|a| a.file_path == uri).unwrap().id.0
    };
    outputs.iter().map(|(name, ..)| find(name)).collect()
}

// Freeze the historical plan before adding the continuation profile to the live workflow.
pub(crate) fn install_restart_workflow(root: &Path) -> (workflow::plan::RunPlan, PathBuf) {
    let repo = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../..");
    copy_tree(&repo.join("examples/agents"), &root.join("examples/agents"));
    fs::create_dir_all(root.join("examples/workflows")).unwrap();
    let original = fs::read_to_string(repo.join("examples/workflows/workflow.yaml")).unwrap();
    let workflow = root.join("examples/workflows/current.yaml");
    fs::write(&workflow, &original).unwrap();
    let catalog = root.join("examples/agents/agents.yaml");
    let old = workflow::compiler::compile_for_new_run_v1(
        workflow.to_str().unwrap(),
        catalog.to_str().unwrap(),
    )
    .unwrap()
    .into_plan();
    let mut current: Value = serde_yaml::from_str(&original).unwrap();
    current["blocked_run_continuation"] = json!({
        "schema_version":"blocked_run_continuation_profile_v1", "profile":"implementation_restart_v1",
        "review_state":"state_4_proposal_reviewed", "approval_state":"state_6_implementation_approval",
        "preparation_state":"state_7_implementation_started", "proposal_input":"proposal_current",
        "preparation_task":"freeze_approved_proposal_and_prepare_worktree"
    });
    fs::write(&workflow, serde_yaml::to_string(&current).unwrap()).unwrap();
    (old, catalog)
}

pub(crate) fn preview_input(
    run: RunId,
    delivery_configuration_json: String,
    proposal_input: InputReference,
    limit: Option<u16>,
) -> PreviewInput {
    PreviewInput {
        source_run_id: run,
        target: PreviewTarget {
            workflow_yaml_path: "examples/workflows/current.yaml".into(),
            agent_catalog_yaml_path: "examples/agents/agents.yaml".into(),
            expected_workflow_snapshot_hash: None,
            expected_catalog_snapshot_hash: None,
            delivery_configuration_json,
        },
        selection: PreviewSelection {
            proposal_input,
            reference_inputs: vec![],
            include_dirty_work: true,
            excluded_workspace_paths: BTreeMap::new(),
        },
        profile: "implementation_restart_v1".into(),
        cursor: None,
        limit,
    }
}

#[cfg(test)]
pub(crate) use db::test_postgres as pg_fixture;
