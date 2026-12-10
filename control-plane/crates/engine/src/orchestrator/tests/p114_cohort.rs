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
    (
        "proposal_current",
        r#"{"state":"old","output":"proposal_current"}"#,
        "05237ec0e2abf91d9a99ed15f1072e249b1a5054af1425d6136e96e76eae1d35",
    ),
    (
        "proposal_revision_summary",
        r#"{"state":"old","output":"proposal_revision_summary"}"#,
        "0eb04b4edf094b28319730eb6230472fea75a8515455d8fa9110e9b943532174",
    ),
    (
        "proposal_feedback_coverage",
        r#"{"state":"old","output":"proposal_feedback_coverage"}"#,
        "22faf09d744aeed6978608ea8015d569ab807802b178686ab45732cf098d4fbd",
    ),
];
const NEW_COHORT: [(&str, &str, &str); 3] = [
    (
        "proposal_current",
        r#"{"state":"new","output":"proposal_current"}"#,
        "b419e9a1276e3b75aab9d8c66c8af309816cc3a77864b48b56c83f9148f08f2f",
    ),
    (
        "proposal_revision_summary",
        r#"{"state":"new","output":"proposal_revision_summary"}"#,
        "36dc7f2bb001cfa6e3be0c3832f6d4db7e890bf380e2fdc8c2b88a2213350fa5",
    ),
    (
        "proposal_feedback_coverage",
        r#"{"state":"new","output":"proposal_feedback_coverage"}"#,
        "5bcd94c24607f32348e3559aa72852f849cbf19fa85101bb10365e98e8fd3e2f",
    ),
];

struct ReaderFixture {
    _directory: tempfile::TempDir,
    pool: SqlitePool,
    run: Run,
    stage: StageExecution,
    native: bool,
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
        sqlx::query("INSERT INTO stage_executions(id,run_id,stage_id,label,status,started_at) VALUES (?,?,'refine','Actual reader handoff','running',?)")
            .bind(id.to_string()).bind(run.id.to_string()).bind(Utc::now()).execute(&pool).await?;
        let stage = stages::find_by_id(&pool, id)
            .await?
            .context("reader stage missing")?;
        let fixture = Self {
            _directory: directory,
            pool,
            run,
            stage,
            native,
        };
        assert_eq!(fixture.publish("old").await?, 1);
        Ok(fixture)
    }

    async fn publish(&self, state: &str) -> anyhow::Result<i64> {
        let base = workflow_outputs::current_generation(&self.pool, self.run.id).await?;
        if self.native {
            let (catalog, generation, _) =
                accept_native_cohort(&self.pool, &self.run, base, state).await?;
            crate::workflow_bundle::publish_prepared(&self.pool, &catalog, generation).await?;
            Ok(generation)
        } else {
            let values = COHORT_NAMES
                .iter()
                .map(|name| {
                    (
                        (*name).to_owned(),
                        format!(r#"{{"state":"{state}","output":"{name}"}}"#),
                    )
                })
                .collect();
            workflow_outputs::commit(
                &self.pool,
                &CommitOutputs {
                    run_id: self.run.id,
                    stage_execution_id: &self.stage.id.to_string(),
                    agent_execution_id: None,
                    expected_generation: base,
                    idempotency_key: state,
                    inputs: &[],
                    outputs: &values,
                },
            )
            .await
        }
    }
}

fn assert_cohort(
    records: &[acp::input_context::WorkflowInput],
    generation: i64,
    expected: &[(&str, &str, &str); 3],
) {
    assert_eq!(records.len(), 3);
    for (name, body, digest) in expected {
        let record = records.iter().find(|record| record.name == *name).unwrap();
        assert_eq!(record.generation, generation, "{name} cohort generation");
        assert_eq!(record.content, *body, "{name} cohort bytes");
        assert_eq!(record.sha256, *digest, "{name} cohort SHA-256");
    }
}

/// Removing the operation's generation pin, or re-resolving a native pointer
/// between reads, must yield mixed hashes or an error and fail this proof.
#[tokio::test]
async fn p114_actual_review_inputs_keep_three_outputs_across_api_and_file_publication(
) -> anyhow::Result<()> {
    for native in [false, true] {
        let f = ReaderFixture::new(native).await?;
        let inputs = COHORT_NAMES.map(str::to_owned);
        let first = std::sync::Arc::new(tokio::sync::Notify::new());
        let published = std::sync::Arc::new(tokio::sync::Notify::new());
        let (read, generation) = tokio::time::timeout(std::time::Duration::from_secs(8), async {
            let read = crate::workflow_records::PAUSE_AFTER_COHORT_READ.scope(
                ("proposal_current", first.clone(), published.clone()),
                crate::workflow_records::inputs(
                    &f.pool,
                    f.run.id,
                    1,
                    &inputs,
                    "dynamic_review_rust_reliability_reviewer",
                ),
            );
            let publish = async {
                first.notified().await;
                let result = f.publish("new").await;
                published.notify_one();
                result
            };
            tokio::join!(read, publish)
        })
        .await
        .context("actual review input reader never reached its first-output checkpoint")?;
        assert_eq!(generation?, 2);
        assert_cohort(&read?, 1, &OLD_COHORT);
        let next = crate::workflow_records::inputs(
            &f.pool,
            f.run.id,
            2,
            &inputs,
            "dynamic_review_rust_reliability_reviewer",
        )
        .await?;
        assert_cohort(&next, 2, &NEW_COHORT);
    }
    Ok(())
}

/// A lost ReadSnapshot scope in the real implementation-handoff decision
/// would read the first old version and then the newly published versions.
#[tokio::test]
async fn p114_actual_implementation_handoff_keeps_three_outputs_across_api_and_file_publication(
) -> anyhow::Result<()> {
    for native in [false, true] {
        let f = ReaderFixture::new(native).await?;
        let orchestrator = Orchestrator::new(
            f.pool.clone(),
            crate::event_bus::new_bus(8),
            crate::work_queue::WorkQueue::new(f.pool.clone()),
        );
        let mut plan = test_plan();
        plan.versioned_outputs = true;
        // This is a legal task declaration consuming the three canonical
        // refinement names, passed through the production handoff entrypoint.
        let task: workflow::plan::CompiledTask = serde_json::from_value(serde_json::json!({
            "agent":{"agent_id":"code_writer","provider":"fixture"},
            "task_name":"start_implementation","inputs":COHORT_NAMES,"outputs":[],"parallel":false,
        }))?;
        let first = std::sync::Arc::new(tokio::sync::Notify::new());
        let published = std::sync::Arc::new(tokio::sync::Notify::new());
        let observed = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let (held, generation) = tokio::time::timeout(std::time::Duration::from_secs(8), async {
            let handoff = crate::workflow_records::COHORT_READ_TRACE.scope(
                observed.clone(),
                crate::workflow_records::PAUSE_AFTER_COHORT_READ.scope(
                    ("proposal_current", first.clone(), published.clone()),
                    orchestrator.block_code_writer_handoff_if_unavailable(
                        f.run.id, "refine", &f.stage, &task, &plan, &f.run,
                    ),
                ),
            );
            let publish = async {
                first.notified().await;
                let result = f.publish("new").await;
                published.notify_one();
                result
            };
            tokio::join!(handoff, publish)
        })
        .await
        .context("actual implementation handoff never reached its first-output checkpoint")?;
        assert_eq!(generation?, 2);
        assert!(!held?, "the complete pinned handoff remains ready");
        assert_cohort(&observed.lock().unwrap(), 1, &OLD_COHORT);
        let next = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        assert!(
            !crate::workflow_records::COHORT_READ_TRACE
                .scope(
                    next.clone(),
                    orchestrator.block_code_writer_handoff_if_unavailable(
                        f.run.id, "refine", &f.stage, &task, &plan, &f.run
                    ),
                )
                .await?
        );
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
    sqlx::query("INSERT INTO stage_executions(id,run_id,stage_id,label,status,started_at) VALUES (?,?,'review','review','running',?)")
        .bind(&stage).bind(run.id.to_string()).bind(Utc::now()).execute(&pool).await?;
    let bundle = |value: &str| {
        BTreeMap::from([
            (
                "proposal_revision_summary".to_owned(),
                serde_json::json!({"state":value}).to_string(),
            ),
            (
                "proposal_feedback_coverage".to_owned(),
                serde_json::json!({"state":value}).to_string(),
            ),
        ])
    };
    let first = bundle("old");
    let second = bundle("new");
    workflow_outputs::commit(
        &pool,
        &CommitOutputs {
            run_id: run.id,
            stage_execution_id: &stage,
            agent_execution_id: None,
            expected_generation: 0,
            idempotency_key: "old",
            inputs: &[],
            outputs: &first,
        },
    )
    .await?;
    let mut plan = test_plan();
    plan.versioned_outputs = true;
    let orchestrator = Orchestrator::new(
        pool.clone(),
        crate::event_bus::new_bus(8),
        crate::work_queue::WorkQueue::new(pool.clone()),
    );
    let got_first = std::sync::Arc::new(tokio::sync::Notify::new());
    let next_generation = std::sync::Arc::new(tokio::sync::Notify::new());
    let condition =
        "proposal_revision_summary.state == 'old' and proposal_feedback_coverage.state == 'old'";
    let result = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        let read = crate::workflow_records::PAUSE_AFTER_COHORT_READ.scope(
            (
                "proposal_revision_summary",
                got_first.clone(),
                next_generation.clone(),
            ),
            orchestrator.evaluate_condition_classified(condition, &run, &plan, "review"),
        );
        let publish = async {
            got_first.notified().await;
            let result = workflow_outputs::commit(
                &pool,
                &CommitOutputs {
                    run_id: run.id,
                    stage_execution_id: &stage,
                    agent_execution_id: None,
                    expected_generation: 1,
                    idempotency_key: "new",
                    inputs: &[],
                    outputs: &second,
                },
            )
            .await;
            next_generation.notify_one();
            result
        };
        tokio::join!(read, publish)
    })
    .await?;
    assert_eq!(result.1?, 2);
    assert_eq!(result.0.result, CandidateTransitionResult::Matched);
    let next = orchestrator
        .evaluate_condition_classified(condition, &run, &plan, "review")
        .await;
    assert_eq!(next.result, CandidateTransitionResult::NotMatched);
    Ok(())
}

#[tokio::test]
async fn p114_native_cohort_reads_hold_until_pointer_recovery_and_preserve_pinned_bytes(
) -> anyhow::Result<()> {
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
    sqlx::query("INSERT INTO p114_run_admissions(run_id,enable_revision,mode,status,reasons_json,workflow_sha256,catalog_sha256) VALUES (?,0,'targeted_v1','pass','[]',?,?)")
        .bind(run.id.to_string()).bind("1".repeat(64)).bind("2".repeat(64)).execute(&pool).await?;

    let (catalog, generation, first_producer) = accept_native_cohort(&pool, &run, 0, "old").await?;
    assert!(ReadSnapshot::pin_latest(&pool, run.id).await.is_err());
    workflow_bundle::publish_prepared(&pool, &catalog, generation).await?;
    let pinned = ReadSnapshot::pin_latest(&pool, run.id).await?;
    let old = pinned
        .read(&pool, "proposal_revision_summary")
        .await?
        .unwrap();
    assert_eq!(
        old.agent_execution_id.as_deref(),
        Some(first_producer.as_str())
    );

    let mut plan = test_plan();
    plan.versioned_outputs = true;
    let orchestrator = Orchestrator::new(
        pool.clone(),
        crate::event_bus::new_bus(8),
        crate::work_queue::WorkQueue::new(pool.clone()),
    );
    let condition =
        "proposal_revision_summary.state == 'old' and proposal_feedback_coverage.state == 'old'";
    let read = std::sync::Arc::new(tokio::sync::Notify::new());
    let committed = std::sync::Arc::new(tokio::sync::Notify::new());
    let (observed, next_bundle) = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        let condition_read = crate::workflow_records::PAUSE_AFTER_COHORT_READ.scope(
            ("proposal_revision_summary", read.clone(), committed.clone()),
            orchestrator.evaluate_condition_classified(condition, &run, &plan, "review"),
        );
        let publish = async {
            read.notified().await;
            let bundle = accept_native_cohort(&pool, &run, generation, "new").await;
            committed.notify_one();
            bundle
        };
        tokio::join!(condition_read, publish)
    })
    .await?;
    assert_eq!(observed.result, CandidateTransitionResult::Matched);
    let (_, generation, second_producer) = next_bundle?;
    let pending = orchestrator
        .evaluate_condition_classified(condition, &run, &plan, "review")
        .await;
    assert_eq!(pending.result, CandidateTransitionResult::MissingInput);
    let uri = format!(
        "chainworks://runs/{}/workflow-outputs/{generation}/proposal_current",
        run.id
    );
    let metrics = || db::repos::p114_rollout::metrics(&pool, Some(run.id));
    assert_eq!(metrics().await?.p114_bundle_publications_total, 1);
    let index = artifacts::list_by_run(&pool, run.id).await?;
    assert!(index.iter().any(|artifact| artifact.file_path == uri));
    assert!(workflow_bundle::read_artifact_uri(&pool, run.id, &uri)
        .await
        .is_err());
    let old_coverage = pinned
        .read(&pool, "proposal_feedback_coverage")
        .await?
        .unwrap();
    assert_eq!(old_coverage.generation, old.generation);
    assert_eq!(old_coverage.agent_execution_id, old.agent_execution_id);
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&old_coverage.content)?["state"],
        "old"
    );
    workflow_bundle::recover_runtime_exports(&pool).await?;
    let after_recovery = metrics().await?;
    assert_eq!(after_recovery.p114_bundle_publications_total, 2);
    workflow_bundle::recover_runtime_exports(&pool).await?;
    assert_eq!(metrics().await?, after_recovery);
    // The pinned file reader exercises its catalog bytes even when no API
    // object content can be opened. SQLite still supplies exact index truth.
    sqlx::query(
        "UPDATE workflow_output_objects SET inline_body=NULL WHERE sha256 IN (
        SELECT sha256 FROM workflow_output_versions WHERE run_id=? AND generation=?
    )",
    )
    .bind(run.id.to_string())
    .bind(generation)
    .execute(&pool)
    .await?;
    let new = workflow_bundle::read_artifact_uri(&pool, run.id, &uri).await?;
    assert_eq!(new.generation, generation);
    assert_eq!(
        new.agent_execution_id.as_deref(),
        Some(second_producer.as_str())
    );
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&new.content)?["state"],
        "new"
    );
    let refreshed = orchestrator
        .evaluate_condition_classified(condition, &run, &plan, "review")
        .await;
    assert_eq!(refreshed.result, CandidateTransitionResult::NotMatched);
    let next = ReadSnapshot::pin_latest(&pool, run.id).await?;
    assert_eq!(
        next.read(&pool, "proposal_feedback_coverage")
            .await?
            .unwrap()
            .generation,
        new.generation
    );
    Ok(())
}

async fn accept_native_cohort(
    pool: &sqlx::SqlitePool,
    run: &domain::run::Run,
    base: i64,
    text: &str,
) -> anyhow::Result<(workflow_bundle::PreparedFileBundle, i64, String)> {
    let stage = StageExecutionId::new().to_string();
    let agent = domain::ids::AgentExecutionId::new().to_string();
    sqlx::query("INSERT INTO stage_executions(id,run_id,stage_id,label,status,started_at) VALUES (?,?,'refine','refine','running',?)")
        .bind(&stage).bind(run.id.to_string()).bind(Utc::now()).execute(pool).await?;
    sqlx::query("INSERT INTO agent_executions(id,stage_execution_id,owner_id,agent_id,provider,status,started_at) VALUES (?,?,?,'proposal_writer','fixture','running',?)")
        .bind(&agent).bind(&stage).bind(&stage).bind(Utc::now()).execute(pool).await?;
    let payload = serde_json::json!({
        "task_name":"refine_proposal","agent_id":"proposal_writer","stage_execution_id":stage,
        "task_inputs": [], "task_outputs":workflow_bundle::NAMES,
        "workflow_output_generation":base,"workflow_output_execution":agent,
        "workflow_data_plane":"forge_api_v1","p058_claimed":{"agent_execution_id":agent}
    });
    sqlx::query("INSERT INTO work_items(id,kind,payload_json,status,run_id,stage_id,created_at,scheduled_at) VALUES (?1,'invoke_agent',?2,'running',?3,'refine',?4,?4)")
        .bind(&agent).bind(payload.to_string()).bind(run.id.to_string()).bind(Utc::now()).execute(pool).await?;
    sqlx::query("INSERT INTO artifact_source_generation_claims(run_id,owner_id,stage_execution_id,agent_execution_id,source_work_item_id,created_at,updated_at) VALUES (?1,?2,?2,?3,?3,?4,?4)")
        .bind(run.id.to_string()).bind(&stage).bind(&agent).bind(Utc::now()).execute(pool).await?;
    let paths = workflow_bundle::private_attempt_outputs(run, agent.parse()?)?;
    for (name, path) in &paths {
        assert!(!path.starts_with(&run.workspace_root));
        std::fs::write(path, format!(r#"{{"state":"{text}","output":"{name}"}}"#))?;
    }
    let outputs = workflow_bundle::capture_private_attempt(&paths)?;
    let export_root = workflow_bundle::runtime_export_root(run)?;
    let req = CommitOutputs {
        run_id: run.id,
        stage_execution_id: &stage,
        agent_execution_id: Some(&agent),
        expected_generation: base,
        idempotency_key: text,
        inputs: &[],
        outputs: &outputs,
    };
    workflow_outputs::submit(pool, &req).await?;
    let catalog =
        workflow_bundle::prepare_candidate(pool, run, &stage, &agent, base, &outputs, &export_root)
            .await?;
    assert_eq!(
        workflow_outputs::current_generation(pool, run.id).await?,
        base
    );
    let prepared = workflow_outputs::prepare(pool, &req).await?;
    let mut tx = db::writer::begin_repository_transaction(pool, "workflow_outputs.commit").await?;
    let generation = workflow_outputs::commit_prepared_tx(&mut tx, &prepared).await?;
    let declarations = paths
        .into_iter()
        .map(|(name, path)| crate::contracts::DeclaredOutput {
            output_name: name,
            target_path: path.display().to_string(),
            schema: None,
            reuse_policy: None,
            companion_output_name: None,
            companion_path: None,
        })
        .collect::<Vec<_>>();
    crate::workflow_records::index_accepted(&mut tx, &req, generation, &declarations).await?;
    workflow_bundle::accept_prepared_tx(&mut tx, &catalog, generation).await?;
    tx.commit().await?;
    Ok((catalog, generation, agent))
}
