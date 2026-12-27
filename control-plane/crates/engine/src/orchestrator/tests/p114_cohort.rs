use super::*;
use crate::workflow_bundle;
use db::repos::workflow_outputs::{self, CommitOutputs};
use domain::run::Run;
use std::collections::BTreeMap;

const COHORT_NAMES: [&str; 3] = [
    "proposal_current",
    "proposal_revision_summary",
    "proposal_feedback_coverage",
];

// Digests were computed independently with Python hashlib, not the output-store helper.
const OLD_COHORT: [(&str, &str, &str); 3] = [
    ("proposal_current", r#"{"state":"old","output":"proposal_current"}"#, "05237ec0e2abf91d9a99ed15f1072e249b1a5054af1425d6136e96e76eae1d35"),
    ("proposal_revision_summary", r#"{"state":"old","output":"proposal_revision_summary"}"#, "0eb04b4edf094b28319730eb6230472fea75a8515455d8fa9110e9b943532174"),
    ("proposal_feedback_coverage", r#"{"state":"old","output":"proposal_feedback_coverage"}"#, "22faf09d744aeed6978608ea8015d569ab807802b178686ab45732cf098d4fbd"),
];
const NEW_COHORT: [(&str, &str, &str); 3] = [
    ("proposal_current", r#"{"state":"new","output":"proposal_current"}"#, "b419e9a1276e3b75aab9d8c66c8af309816cc3a77864b48b56c83f9148f08f2f"),
    ("proposal_revision_summary", r#"{"state":"new","output":"proposal_revision_summary"}"#, "36dc7f2bb001cfa6e3be0c3832f6d4db7e890bf380e2fdc8c2b88a2213350fa5"),
    ("proposal_feedback_coverage", r#"{"state":"new","output":"proposal_feedback_coverage"}"#, "5bcd94c24607f32348e3559aa72852f849cbf19fa85101bb10365e98e8fd3e2f"),
];

struct ReaderFixture {
    _directory: tempfile::TempDir,
    pool: PgPool,
    run: Run,
    stage: StageExecution,
    native: bool,
}

async fn commit_outputs(
    pool: &sqlx::PgPool,
    run_id: RunId,
    stage_execution_id: &str,
    expected_generation: i64,
    idempotency_key: &str,
    outputs: &BTreeMap<String, String>,
) -> anyhow::Result<i64> {
    workflow_outputs::commit(pool, &CommitOutputs {
        run_id, stage_execution_id, agent_execution_id: None,
        expected_generation, idempotency_key, inputs: &[], outputs,
    }).await
}

fn full_mvp_plan() -> anyhow::Result<workflow::plan::RunPlan> {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
    workflow::compiler::compile(
        root.join("examples/workflows/full-mvp-live.yaml").to_str().unwrap(),
        root.join("examples/agents/agents.yaml").to_str().unwrap(),
    )
}

async fn run_paused_read<R, P, FR, FP>(
    timeout_secs: u64,
    pause_on: &'static str,
    read_fut: FR,
    pub_fn: impl FnOnce() -> FP,
) -> anyhow::Result<(R, P)>
where
    FR: std::future::Future<Output = R>,
    FP: std::future::Future<Output = P>,
{
    let first = std::sync::Arc::new(tokio::sync::Notify::new());
    let done = std::sync::Arc::new(tokio::sync::Notify::new());
    let (r, p) = tokio::time::timeout(std::time::Duration::from_secs(timeout_secs), async {
        let r = crate::workflow_records::PAUSE_AFTER_COHORT_READ.scope((pause_on, first.clone(), done.clone()), read_fut);
        let p = async {
            first.notified().await;
            let res = pub_fn().await;
            done.notify_one();
            res
        };
        tokio::join!(r, p)
    }).await?;
    Ok((r, p))
}

impl ReaderFixture {
    async fn new(native: bool) -> anyhow::Result<Self> {
        let pool = test_pool().await;
        let directory = tempfile::tempdir()?;
        let root = directory.path().canonicalize()?;
        let mut run = test_run(RunId::new());
        run.workspace_root = root.join("source").display().to_string();
        std::fs::create_dir(&run.workspace_root)?;
        run.chainworks_meta_root = Some(root.display().to_string());
        run.current_state = Some("refine".into());
        ideas::insert(&pool, &test_idea(run.idea_id)).await?;
        runs::insert(&pool, &run).await?;
        let id = StageExecutionId::new();
        sqlx::query("INSERT INTO stage_executions(id,run_id,stage_id,label,status,started_at) VALUES ($1,$2,'refine','Actual reader handoff','running',$3)")
            .bind(id.to_string()).bind(run.id.to_string()).bind(Utc::now().to_rfc3339()).execute(&pool).await?;
        let stage = stages::find_by_id(&pool, id).await?.context("reader stage missing")?;
        let fixture = Self { _directory: directory, pool, run, stage, native };
        assert_eq!(fixture.publish("old").await?, 1);
        Ok(fixture)
    }

    async fn publish(&self, state: &str) -> anyhow::Result<i64> {
        let base = workflow_outputs::current_generation(&self.pool, self.run.id).await?;
        if self.native {
            let (catalog, generation, _) = accept_native_cohort(&self.pool, &self.run, base, state).await?;
            crate::workflow_bundle::publish_prepared(&self.pool, &catalog, generation).await?;
            Ok(generation)
        } else {
            let values = COHORT_NAMES.iter().map(|n| ((*n).to_owned(), format!(r#"{{"state":"{state}","output":"{n}"}}"#))).collect();
            commit_outputs(&self.pool, self.run.id, &self.stage.id.to_string(), base, state, &values).await
        }
    }
}

fn assert_cohort(records: &[acp::input_context::WorkflowInput], generation: i64, expected: &[(&str, &str, &str); 3]) {
    assert_eq!(records.len(), 3);
    for (name, body, digest) in expected {
        let record = records.iter().find(|r| r.name == *name).unwrap();
        assert_eq!(record.generation, generation, "{name} cohort generation");
        assert_eq!(record.content, *body, "{name} cohort bytes");
        assert_eq!(record.sha256, *digest, "{name} cohort SHA-256");
    }
}

fn test_orchestrator(pool: &sqlx::PgPool) -> Orchestrator {
    Orchestrator::new(pool.clone(), crate::event_bus::new_bus(8), crate::work_queue::WorkQueue::new(pool.clone()))
}

#[tokio::test]
async fn p114_actual_review_inputs_keep_three_outputs_across_api_and_file_publication() -> anyhow::Result<()> {
    for native in [false, true] {
        let f = ReaderFixture::new(native).await?;
        let inputs = COHORT_NAMES.map(str::to_owned);
        let (read, generation) = run_paused_read(
            8, "proposal_current",
            crate::workflow_records::inputs(&f.pool, f.run.id, 1, &inputs, "dynamic_review_rust_reliability_reviewer"),
            || f.publish("new"),
        ).await.context("actual review input reader never reached its first-output checkpoint")?;
        assert_eq!(generation?, 2);
        assert_cohort(&read?, 1, &OLD_COHORT);
        let next = crate::workflow_records::inputs(&f.pool, f.run.id, 2, &inputs, "dynamic_review_rust_reliability_reviewer").await?;
        assert_cohort(&next, 2, &NEW_COHORT);
    }
    Ok(())
}

#[tokio::test]
async fn p114_actual_implementation_handoff_keeps_three_outputs_across_api_and_file_publication() -> anyhow::Result<()> {
    for native in [false, true] {
        let f = ReaderFixture::new(native).await?;
        let orchestrator = test_orchestrator(&f.pool);
        let mut plan = test_plan();
        plan.versioned_outputs = true;
        let task: workflow::plan::CompiledTask = serde_json::from_value(serde_json::json!({
            "agent": {"agent_id": "code_writer", "provider": "fixture"},
            "task_name": "start_implementation", "inputs": COHORT_NAMES, "outputs": [], "parallel": false,
        }))?;
        let observed = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let (held, generation) = run_paused_read(
            8, "proposal_current",
            crate::workflow_records::COHORT_READ_TRACE.scope(
                observed.clone(),
                orchestrator.block_code_writer_handoff_if_unavailable(f.run.id, "refine", &f.stage, &task, &plan, &f.run),
            ),
            || f.publish("new"),
        ).await.context("actual implementation handoff never reached its first-output checkpoint")?;
        assert_eq!(generation?, 2);
        assert!(!held?, "the complete pinned handoff remains ready");
        assert_cohort(&observed.lock().unwrap(), 1, &OLD_COHORT);
        let next = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        assert!(!crate::workflow_records::COHORT_READ_TRACE.scope(
            next.clone(),
            orchestrator.block_code_writer_handoff_if_unavailable(f.run.id, "refine", &f.stage, &task, &plan, &f.run),
        ).await?);
        assert_cohort(&next.lock().unwrap(), 2, &NEW_COHORT);
    }
    Ok(())
}

#[tokio::test]
async fn p114_condition_keeps_one_generation_across_concurrent_publication() -> anyhow::Result<()> {
    let pool = test_pool().await;
    let run = test_run(RunId::new());
    ideas::insert(&pool, &test_idea(run.idea_id)).await?;
    runs::insert(&pool, &run).await?;
    let stage = StageExecutionId::new().to_string();
    sqlx::query("INSERT INTO stage_executions(id,run_id,stage_id,label,status,started_at) VALUES ($1,$2,'review','review','running',$3)")
        .bind(&stage).bind(run.id.to_string()).bind(Utc::now().to_rfc3339()).execute(&pool).await?;
    let bundle = |v: &str| BTreeMap::from([
        ("proposal_revision_summary".to_owned(), serde_json::json!({"state": v}).to_string()),
        ("proposal_feedback_coverage".to_owned(), serde_json::json!({"state": v}).to_string()),
    ]);
    let (first, second) = (bundle("old"), bundle("new"));
    commit_outputs(&pool, run.id, &stage, 0, "old", &first).await?;
    let mut plan = test_plan();
    plan.versioned_outputs = true;
    let orchestrator = test_orchestrator(&pool);
    let condition = "proposal_revision_summary.state == 'old' and proposal_feedback_coverage.state == 'old'";
    let (res, gen) = run_paused_read(
        5, "proposal_revision_summary",
        orchestrator.evaluate_condition_classified(condition, &run, &plan, "review"),
        || commit_outputs(&pool, run.id, &stage, 1, "new", &second),
    ).await?;
    assert_eq!(gen?, 2);
    assert_eq!(res.result, CandidateTransitionResult::Matched);
    assert_eq!(orchestrator.evaluate_condition_classified(condition, &run, &plan, "review").await.result, CandidateTransitionResult::NotMatched);
    Ok(())
}

#[tokio::test]
async fn p114_native_cohort_reads_hold_until_pointer_recovery_and_preserve_pinned_bytes() -> anyhow::Result<()> {
    use crate::{workflow_bundle, workflow_records::ReadSnapshot};
    let pool = test_pool().await;
    let temp = tempfile::tempdir()?;
    let root = temp.path().canonicalize()?;
    let mut run = test_run(RunId::new());
    run.workspace_root = root.join("source").display().to_string();
    std::fs::create_dir(&run.workspace_root)?;
    run.chainworks_meta_root = Some(root.display().to_string());
    run.current_state = Some("refine".into());
    ideas::insert(&pool, &test_idea(run.idea_id)).await?;
    runs::insert(&pool, &run).await?;
    sqlx::query("INSERT INTO p114_run_admissions(run_id,enable_revision,mode,status,reasons_json,workflow_sha256,catalog_sha256) VALUES ($1,0,'targeted_v1','pass','[]',$2,$3)")
        .bind(run.id.to_string()).bind("1".repeat(64)).bind("2".repeat(64)).execute(&pool).await?;

    let (catalog, generation, first_producer) = accept_native_cohort(&pool, &run, 0, "old").await?;
    assert!(ReadSnapshot::pin_latest(&pool, run.id).await.is_err());
    workflow_bundle::publish_prepared(&pool, &catalog, generation).await?;
    let pinned = ReadSnapshot::pin_latest(&pool, run.id).await?;
    let old = pinned.read(&pool, "proposal_revision_summary").await?.unwrap();
    assert_eq!(old.agent_execution_id.as_deref(), Some(first_producer.as_str()));

    let mut plan = test_plan();
    plan.versioned_outputs = true;
    let orchestrator = test_orchestrator(&pool);
    let condition = "proposal_revision_summary.state == 'old' and proposal_feedback_coverage.state == 'old'";
    let (observed, next_bundle) = run_paused_read(
        5, "proposal_revision_summary",
        orchestrator.evaluate_condition_classified(condition, &run, &plan, "review"),
        || accept_native_cohort(&pool, &run, generation, "new"),
    ).await?;
    assert_eq!(observed.result, CandidateTransitionResult::Matched);
    let (_, generation, second_producer) = next_bundle?;
    assert_eq!(orchestrator.evaluate_condition_classified(condition, &run, &plan, "review").await.result, CandidateTransitionResult::MissingInput);
    let uri = format!("chainworks://runs/{}/workflow-outputs/{generation}/proposal_current", run.id);
    let metrics = || db::repos::p114_rollout::metrics(&pool, Some(run.id));
    assert_eq!(metrics().await?.p114_bundle_publications_total, 1);
    assert!(artifacts::list_by_run(&pool, run.id).await?.iter().any(|a| a.file_path == uri));
    assert!(workflow_bundle::read_artifact_uri(&pool, run.id, &uri).await.is_err());
    let old_coverage = pinned.read(&pool, "proposal_feedback_coverage").await?.unwrap();
    assert_eq!((old_coverage.generation, old_coverage.agent_execution_id), (old.generation, old.agent_execution_id));
    assert_eq!(serde_json::from_str::<serde_json::Value>(&old_coverage.content)?["state"], "old");
    workflow_bundle::recover_runtime_exports(&pool).await?;
    let after_recovery = metrics().await?;
    assert_eq!(after_recovery.p114_bundle_publications_total, 2);
    workflow_bundle::recover_runtime_exports(&pool).await?;
    assert_eq!(metrics().await?, after_recovery);
    sqlx::query("UPDATE workflow_output_objects SET inline_body=NULL WHERE sha256 IN (SELECT sha256 FROM workflow_output_versions WHERE run_id=$1 AND generation=$2)")
        .bind(run.id.to_string()).bind(generation).execute(&pool).await?;
    let new = workflow_bundle::read_artifact_uri(&pool, run.id, &uri).await?;
    assert_eq!((new.generation, new.agent_execution_id.as_deref()), (generation, Some(second_producer.as_str())));
    assert_eq!(serde_json::from_str::<serde_json::Value>(&new.content)?["state"], "new");
    assert_eq!(orchestrator.evaluate_condition_classified(condition, &run, &plan, "review").await.result, CandidateTransitionResult::NotMatched);
    assert_eq!(ReadSnapshot::pin_latest(&pool, run.id).await?.read(&pool, "proposal_feedback_coverage").await?.unwrap().generation, new.generation);
    Ok(())
}

async fn accept_native_cohort(
    pool: &sqlx::PgPool,
    run: &domain::run::Run,
    base: i64,
    text: &str,
) -> anyhow::Result<(workflow_bundle::PreparedFileBundle, i64, String)> {
    let stage = StageExecutionId::new().to_string();
    let agent = domain::ids::AgentExecutionId::new().to_string();
    sqlx::query("INSERT INTO stage_executions(id,run_id,stage_id,label,status,started_at) VALUES ($1,$2,'refine','refine','running',$3)")
        .bind(&stage).bind(run.id.to_string()).bind(Utc::now().to_rfc3339()).execute(pool).await?;
    sqlx::query("INSERT INTO agent_executions(id,stage_execution_id,owner_id,agent_id,provider,status,started_at) VALUES ($1,$2,$3,'proposal_writer','fixture','running',$4)")
        .bind(&agent).bind(&stage).bind(&stage).bind(Utc::now().to_rfc3339()).execute(pool).await?;
    let payload = serde_json::json!({
        "task_name": "refine_proposal", "agent_id": "proposal_writer", "stage_execution_id": stage,
        "task_inputs": [], "task_outputs": workflow_bundle::NAMES,
        "workflow_output_generation": base, "workflow_output_execution": agent,
        "workflow_data_plane": "forge_api_v1", "p058_claimed": {"agent_execution_id": agent},
    });
    sqlx::query("INSERT INTO work_items(id,kind,payload_json,status,run_id,stage_id,created_at,scheduled_at) VALUES ($1,'invoke_agent',$2,'running',$3,'refine',$4,$4)")
        .bind(&agent).bind(payload.to_string()).bind(run.id.to_string()).bind(Utc::now().to_rfc3339()).execute(pool).await?;
    sqlx::query("INSERT INTO artifact_source_generation_claims(run_id,owner_id,stage_execution_id,agent_execution_id,source_work_item_id,created_at,updated_at) VALUES ($1,$2,$2,$3,$3,$4,$4)")
        .bind(run.id.to_string()).bind(&stage).bind(&agent).bind(Utc::now().to_rfc3339()).execute(pool).await?;
    let paths = workflow_bundle::private_attempt_outputs(run, agent.parse()?)?;
    for (name, path) in &paths {
        assert!(!path.starts_with(&run.workspace_root));
        std::fs::write(path, format!(r#"{{"state":"{text}","output":"{name}"}}"#))?;
    }
    let outputs = workflow_bundle::capture_private_attempt(&paths)?;
    let export_root = workflow_bundle::runtime_export_root(run)?;
    let req = CommitOutputs {
        run_id: run.id, stage_execution_id: &stage, agent_execution_id: Some(&agent),
        expected_generation: base, idempotency_key: text, inputs: &[], outputs: &outputs,
    };
    workflow_outputs::submit(pool, &req).await?;
    let catalog = workflow_bundle::prepare_candidate(pool, run, &stage, &agent, base, &outputs, &export_root).await?;
    assert_eq!(workflow_outputs::current_generation(pool, run.id).await?, base);
    let prepared = workflow_outputs::prepare(pool, &req).await?;
    let mut tx = db::writer::begin_repository_transaction(pool, "workflow_outputs.commit").await?;
    let generation = workflow_outputs::commit_prepared_tx(&mut tx, &prepared).await?;
    let declarations: Vec<_> = paths.into_iter().map(|(name, path)| crate::contracts::DeclaredOutput {
        output_name: name, target_path: path.display().to_string(),
        schema: None, reuse_policy: None, companion_output_name: None, companion_path: None,
    }).collect();
    crate::workflow_records::index_accepted(&mut tx, &req, generation, &declarations).await?;
    workflow_bundle::accept_prepared_tx(&mut tx, &catalog, generation).await?;
    tx.commit().await?;
    Ok((catalog, generation, agent))
}

#[tokio::test]
async fn p117_right_operand_requires_readable_record_and_field() -> anyhow::Result<()> {
    let fixture = ReaderFixture::new(false).await?;
    let (run, pool) = (&fixture.run, &fixture.pool);
    let orchestrator = test_orchestrator(pool);
    let mut plan = test_plan();
    plan.versioned_outputs = true;
    let candidate = workflow::plan::CompiledTransition { to: "release".into(), condition: "1 != summary.blocker_count".into() };
    plan.artifact_paths.insert("summary".into(), "summary.json".into());
    for available in [false, true, false] {
        let result = orchestrator.evaluate_transition_candidate(0, "review", &candidate, run, &plan).await;
        if available {
            assert_eq!(result.result, CandidateTransitionResult::Matched, "a stored null is a value");
            sqlx::query("UPDATE workflow_output_objects SET inline_body=NULL WHERE sha256=(SELECT sha256 FROM workflow_output_versions WHERE run_id=$1 AND name='summary')")
                .bind(run.id.to_string()).execute(pool).await?;
        } else {
            assert_eq!(result.result, CandidateTransitionResult::MissingInput);
            assert!(result.missing_fields.contains(&"summary.blocker_count".into()));
            if workflow_outputs::current_generation(pool, run.id).await? == 1 {
                let outputs = BTreeMap::from([("summary".into(), r#"{"blocker_count":null}"#.into())]);
                commit_outputs(pool, run.id, &fixture.stage.id.to_string(), 1, "summary-null", &outputs).await?;
            }
        }
    }
    Ok(())
}

#[tokio::test]
async fn p117_branch_uses_one_frontier_for_operator_override_and_accepted_records() -> anyhow::Result<()> {
    let f = ReaderFixture::new(false).await?;
    let (pool, run) = (&f.pool, f.run.id);
    let mut plan = full_mvp_plan()?;
    let (stage_id, to, no) = ("state_2_proposal_drafted", "state_3_initial_proposal_approval", "state_4_proposal_reviewed");
    plan.states.get_mut(stage_id).unwrap().transitions = vec![
        workflow::plan::CompiledTransition { to: to.into(), condition: "proposal_revision_summary.state == 'old' and blocker_boundary_status.status == 'first'".into() },
        workflow::plan::CompiledTransition { to: no.into(), condition: "blocker_boundary_status.status == 'second'".into() },
    ];
    sqlx::query("INSERT INTO artifact_contract_overrides(override_id,run_id,contract_id,override_type,from_status,to_status,reason,owner,expires_at_stage,journal_id,created_at) VALUES ('frontier',$1,'blocker_boundary_status_v1','status','prior','first','test','operator','done','journal',$2)")
        .bind(run.to_string()).bind(Utc::now().to_rfc3339()).execute(pool).await?;
    let orchestrator = test_orchestrator(pool);
    let (observed, write) = run_paused_read(
        8, "proposal_revision_summary",
        orchestrator.evaluate_and_transition(run, stage_id, &plan, &[]),
        || sqlx::query("UPDATE artifact_contract_overrides SET to_status='second' WHERE override_id='frontier'").execute(pool),
    ).await?;
    observed?;
    write?;
    assert_eq!(runs::find_by_id(pool, run).await?.unwrap().current_state.as_deref(), Some(to));
    assert_eq!(orchestrator.evaluate_condition_classified("blocker_boundary_status.status == 'second'", &f.run, &plan, stage_id).await.result, CandidateTransitionResult::Matched);
    Ok(())
}

#[tokio::test]
async fn p117_approval_rejection_and_new_grant_follow_their_own_gate_attempts() -> anyhow::Result<()> {
    let f = ReaderFixture::new(false).await?;
    let (pool, run, plan, gate) = (&f.pool, f.run.id, full_mvp_plan()?, "state_6_implementation_approval");
    let orchestrator = test_orchestrator(pool);
    let mut ids = Vec::new();
    for (attempt, decision) in [(1, "rejected"), (2, "granted")] {
        sqlx::query("UPDATE runs SET current_state=$1, workflow_snapshot_json=$2 WHERE id=$3")
            .bind(gate).bind(&plan.workflow_snapshot_json).bind(run.to_string()).execute(pool).await?;
        let (stage, id) = (StageExecutionId::new(), domain::ids::ApprovalId::new());
        ids.push(id);
        sqlx::query("INSERT INTO stage_executions(id,run_id,stage_id,label,stage_type,status,attempt_number,started_at) VALUES ($1,$2,$3,'Approval','manual_gate','waiting_approval',$4,$5)")
            .bind(stage.to_string()).bind(run.to_string()).bind(gate).bind(i64::from(attempt)).bind(Utc::now().to_rfc3339()).execute(pool).await?;
        sqlx::query("INSERT INTO approvals(id,run_id,stage_id,decision,requested_at,decided_at) VALUES ($1,$2,$3,$4,$5,$6)")
            .bind(id.to_string()).bind(run.to_string()).bind(gate).bind(decision).bind(Utc::now().to_rfc3339()).bind(Utc::now().to_rfc3339()).execute(pool).await?;
        let stages = stages::list_by_run(pool, run).await?;
        orchestrator.evaluate_and_transition(run, gate, &plan, &stages).await?;
        let next = runs::find_by_id(pool, run).await?.unwrap().current_state.unwrap();
        assert_eq!(next, if attempt == 1 { "state_5_proposal_refined" } else { "state_7_implementation_started" });
    }
    assert_ne!(ids[0], ids[1]);
    Ok(())
}

/// A proposal pin sends gate entry past the claimed writer. The run image read
/// before the stage insert must still hold when the request is published.
#[tokio::test]
async fn p117_gate_entry_never_undoes_a_cancel_or_repeats_an_open_request() -> anyhow::Result<()> {
    let (gate, plan) = ("state_6_implementation_approval", full_mvp_plan()?);
    for cancelled in [true, false] {
        let f = ReaderFixture::new(false).await?;
        let (pool, orchestrator) = (&f.pool, test_orchestrator(&f.pool));
        runs::update_current_state(pool, f.run.id, gate).await?;
        let seen = runs::find_by_id(pool, f.run.id).await?.unwrap();
        let id = StageExecutionId::new();
        sqlx::query("INSERT INTO stage_executions(id,run_id,stage_id,label,stage_type,status,started_at) VALUES ($1,$2,$3,'Approval','manual_gate','pending',$4)")
            .bind(id.to_string()).bind(seen.id.to_string()).bind(gate).bind(Utc::now().to_rfc3339()).execute(pool).await?;
        let stage = stages::find_by_id(pool, id).await?.unwrap();
        if cancelled {
            crate::cancellation::begin_settlement(pool, seen.id, Utc::now()).await?;
        } else {
            orchestrator.enter_manual_gate(&seen, &stage, &plan).await?;
        }
        let refused = orchestrator.enter_manual_gate(&seen, &stage, &plan).await;
        let expected = if cancelled {
            (RunStatus::Cancelling, StageStatus::Pending, 0)
        } else {
            (RunStatus::WaitingApproval, StageStatus::WaitingApproval, 1)
        };
        let run = runs::find_by_id(pool, seen.id).await?.unwrap();
        let entered = stages::find_by_id(pool, id).await?.unwrap();
        assert_eq!((run.status, entered.status, approvals::list_by_run(pool, seen.id).await?.len()), expected);
        assert!(refused.is_err(), "a stale gate entry reported success");
    }
    Ok(())
}

#[tokio::test]
async fn p117_legacy_file_gate_requires_the_decision_of_its_own_attempt() -> anyhow::Result<()> {
    let f = ReaderFixture::new(false).await?;
    let (gate, stale, current, now) = ("ship", StageExecutionId::new(), StageExecutionId::new(), Utc::now());
    for (id, started, completed) in [(stale, now - chrono::Duration::minutes(10), Some(now - chrono::Duration::minutes(5))), (current, now - chrono::Duration::minutes(1), None)] {
        sqlx::query("INSERT INTO stage_executions(id,run_id,stage_id,label,stage_type,status,started_at,completed_at) VALUES ($1,$2,$3,'Approval','manual_gate','running',$4,$5)")
            .bind(id.to_string()).bind(f.run.id.to_string()).bind(gate).bind(started.to_rfc3339()).bind(completed.map(|t| t.to_rfc3339())).execute(&f.pool).await?;
    }
    sqlx::query("INSERT INTO approvals(id,run_id,stage_id,decision,requested_at,decided_at) VALUES ($1,$2,$3,'granted',$4,$5)")
        .bind(domain::ids::ApprovalId::new().to_string()).bind(f.run.id.to_string()).bind(gate)
        .bind((now - chrono::Duration::minutes(9)).to_rfc3339()).bind((now - chrono::Duration::minutes(8)).to_rfc3339()).execute(&f.pool).await?;
    let orchestrator = test_orchestrator(&f.pool);
    let mut plan = test_plan();
    plan.versioned_outputs = false;
    assert_eq!(orchestrator.evaluate_condition_classified("approval.granted == true", &f.run, &plan, gate).await.result, CandidateTransitionResult::NotMatched);
    let stage = stages::find_by_id(&f.pool, current).await?.unwrap();
    orchestrator.enter_manual_gate(&f.run, &stage, &plan).await?;
    let linked: String = sqlx::query_scalar("SELECT approval_id FROM workflow_gate_approval_attempts WHERE stage_execution_id=$1")
        .bind(current.to_string()).fetch_one(&f.pool).await?;
    sqlx::query("UPDATE approvals SET decision='granted',decided_at=$1 WHERE id=$2").bind(now).bind(linked).execute(&f.pool).await?;
    assert_eq!(orchestrator.evaluate_condition_classified("approval.granted == true", &f.run, &plan, gate).await.result, CandidateTransitionResult::Matched);
    Ok(())
}
