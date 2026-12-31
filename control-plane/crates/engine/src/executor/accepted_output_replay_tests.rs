use super::*;
use db::repos::workflow_outputs::{self, CommitOutputs};
use domain::ids::{AgentExecutionId, IdeaId, StageExecutionId};
use std::sync::atomic::{AtomicUsize, Ordering};

#[path = "settlement_outage_tests.rs"]
mod settlement_outage;

struct UnexpectedProvider(Arc<AtomicUsize>);

struct ProviderWithQueuedSubmissionFailure {
    pool: PgPool,
    run: RunId,
    stage: String,
    calls: Arc<AtomicUsize>,
}

#[async_trait::async_trait]
impl acp::adapters::AcpAdapter for ProviderWithQueuedSubmissionFailure {
    fn provider_name(&self) -> &str { "codex" }

    async fn execute(&self, request: acp::ExecutionRequest) -> Result<acp::ExecutionResult> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let execution = request.agent_execution_id.expect("native invocation must carry its claimed execution").to_string();
        let writer = db::writer::shared_writer_for(&self.pool).await.unwrap();
        let mut op = db::writer::class_a_operation("fixture.hold", db::write_class::WriteLane::CriticalBarrier, "hold-provider-result");
        op.deadline = Duration::from_secs(5);
        let hold = writer.begin_immediate_transaction(op, "fixture.hold").await?;
        let outputs = BTreeMap::from([("proposal_review_alpha".to_owned(), "provider already performed its work".to_owned())]);
        // Provider finishes external work before submit RPC fails to enter the writer.
        let result = workflow_outputs::submit(&self.pool, &CommitOutputs {
            run_id: self.run, stage_execution_id: &self.stage, agent_execution_id: Some(&execution),
            expected_generation: 0, idempotency_key: "provider-original-intent", inputs: &[], outputs: &outputs,
        }).await;
        hold.rollback().await?;
        let error = result.unwrap_err();
        assert!(matches!(error.downcast_ref::<db::review_storage::StorageError>(), Some(db::review_storage::StorageError::Unavailable)), "{error:#}");
        assert_eq!(error.to_string(), "workflow_outputs.submit");
        Err(error)
    }
}

#[async_trait::async_trait]
impl acp::adapters::AcpAdapter for UnexpectedProvider {
    fn provider_name(&self) -> &str { "codex" }

    async fn execute(&self, _: acp::ExecutionRequest) -> Result<acp::ExecutionResult> {
        self.0.fetch_add(1, Ordering::SeqCst);
        anyhow::bail!("accepted invocation must never dispatch the provider again")
    }
}

struct Fixture {
    _root: tempfile::TempDir,
    pool: PgPool,
    executor: BackgroundExecutor,
    queue: crate::work_queue::WorkQueue,
    calls: Arc<AtomicUsize>,
    run: RunId,
    stage: String,
    execution: AgentExecutionId,
    execution_key: String,
    item: String,
    outputs: BTreeMap<String, String>,
    generation: i64,
    inputs: Vec<String>,
}

impl Fixture {
    fn claim_key(&self, stage: StageExecutionId) -> ArtifactSourceGenerationClaimKey {
        ArtifactSourceGenerationClaimKey {
            run_id: self.run,
            owner_kind: domain::mediation::OwnerKind::StageExecution,
            owner_id: self.stage.clone(),
            stage_execution_id: Some(stage),
            agent_execution_id: self.execution,
            source_work_item_id: self.item.clone(),
        }
    }

    fn advance_id(&self) -> String { format!("advance-after-invoke:{}", self.item) }

    async fn item_row(&self) -> db::work_item::WorkItem {
        work_items::find_by_id(&self.pool, &self.item).await.unwrap().unwrap()
    }

    async fn advance_row(&self) -> Option<db::work_item::WorkItem> {
        work_items::find_by_id(&self.pool, &self.advance_id()).await.unwrap()
    }

    async fn receipt_json(&self) -> Option<String> {
        sqlx::query_scalar("SELECT receipt_json FROM review_storage_acceptances WHERE run_id=$1 AND generation=1")
            .bind(self.run.to_string()).fetch_optional(&self.pool).await.unwrap()
    }

    async fn execution_count(&self) -> i64 {
        sqlx::query_scalar("SELECT COUNT(*) FROM agent_executions WHERE stage_execution_id=$1")
            .bind(&self.stage).fetch_one(&self.pool).await.unwrap()
    }

    async fn restore_running_unaccepted_attempt(&self) {
        sqlx::query("UPDATE agent_executions SET status='running',completed_at=NULL WHERE id=$1")
            .bind(self.execution.to_string()).execute(&self.pool).await.unwrap();
        sqlx::query("UPDATE artifact_source_generation_claims SET claim_state='active',closed_at=NULL WHERE agent_execution_id=$1")
            .bind(self.execution.to_string()).execute(&self.pool).await.unwrap();
        let facts = AgentExecutionRuntimeFacts::defaults_for(self.execution, chrono::Utc::now());
        agent_execution_runtime_facts::upsert(&self.pool, &facts).await.unwrap();
    }

    fn request(&self) -> CommitOutputs<'_> {
        CommitOutputs {
            run_id: self.run, stage_execution_id: &self.stage, agent_execution_id: Some(&self.execution_key),
            expected_generation: self.generation, idempotency_key: &self.item, inputs: &self.inputs, outputs: &self.outputs,
        }
    }

    async fn requeue_after_projection_timeout(&self, active: bool) {
        let requeued = self.queue.requeue_attempt_after_transient_persistence_contention(
            &self.item,
            "DbWriter transaction projections.rebuild_run_summary did not commit: write_timeout",
            Some(self.execution),
        ).await.unwrap();
        assert_eq!(requeued, active);
        if !active {
            // Closed claim cannot be retried, still visible to terminal sweep.
            assert_eq!(self.item_row().await.status, WorkItemStatus::Running);
            return;
        }
        sqlx::query("UPDATE work_items SET scheduled_at='2000-01-01T00:00:00Z' WHERE id=$1")
            .bind(&self.item).execute(&self.pool).await.unwrap();
    }
}

async fn fixture(accept: bool) -> Fixture { fixture_with_input(accept, false).await }
async fn fixture_with_input(accept: bool, with_input: bool) -> Fixture { fixture_with_storage(accept, with_input, false).await }
async fn running_fixture(with_input: bool, on_disk: bool) -> Fixture { running_with_edge(with_input, on_disk, false).await }
async fn running_with_edge(with_input: bool, on_disk: bool, forward: bool) -> Fixture { running_with_outputs(with_input, on_disk, forward, false).await }

async fn running_with_outputs(with_input: bool, on_disk: bool, forward: bool, empty: bool) -> Fixture {
    let root = tempfile::tempdir().unwrap();
    let database = if on_disk { root.path().join("control-plane.db").display().to_string() } else { String::new() };
    let pool = crate::pg_fixture::open(&database).await.unwrap();
    db::writer::register_shared_writer(&pool, Arc::new(DbWriter::new(pool.clone()))).await.unwrap();
    let (run, stage, execution) = (RunId::new(), StageExecutionId::new().to_string(), AgentExecutionId::new());
    let (item, idea, now) = (format!("accepted-output:{execution}"), IdeaId::new().to_string(), chrono::Utc::now().to_rfc3339());
    let examples = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../examples");
    let catalog_path = examples.join("agents/agents.yaml");
    let base = workflow::compiler::compile(examples.join("workflows/workflow.yaml").to_str().unwrap(), catalog_path.to_str().unwrap()).unwrap();
    let mut catalog: serde_json::Value = serde_json::from_str(&base.catalog_snapshot_json).unwrap();
    catalog.as_object_mut().unwrap().remove("escalation_policies");
    let artifacts = catalog["artifacts"].as_object_mut().unwrap();
    artifacts.insert("proposal_review_alpha".into(), serde_json::json!("reviews/alpha.json"));
    artifacts.insert("review_source".into(), serde_json::json!("reviews/source.md"));
    let catalog = catalog.to_string();
    let task_inputs = if with_input { vec!["review_source".to_owned()] } else { Vec::new() };
    let mut workflow = serde_json::json!({
        "workflow": {"id": "accepted-output-replay", "execution": {"artifact_transport": "versioned_api"}},
        "initial_state": "review",
        "states": {"review": {"label": "Review", "owner": "code_writer",
            "run": {"sequence": [{"agent": "code_writer", "task": "review", "inputs": task_inputs, "outputs": ["proposal_review_alpha"]}]},
            "transitions": []}},
    });
    if empty { workflow["states"]["review"]["run"]["sequence"][0]["outputs"] = serde_json::json!([]); }
    if forward {
        workflow["states"]["review"]["transitions"] = serde_json::json!([{"to": "end", "when": "true"}]);
        workflow["states"]["end"] = serde_json::json!({"type": "end", "label": "Complete", "owner": "code_writer"});
    }
    let workflow = workflow.to_string();
    let plan = workflow::compiler::compile_from_snapshot_json(&workflow, &catalog, catalog_path.to_str().unwrap()).unwrap();
    assert!(plan.versioned_outputs);
    sqlx::query("INSERT INTO ideas(id,title,body,created_at) VALUES ($1,'Replay','Replay',$2)")
        .bind(&idea).bind(&now).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO runs(id,idea_id,status,workflow_id,workflow_title,workspace_root,artifact_root,started_at,current_state,workflow_snapshot_json,workflow_snapshot_hash,catalog_snapshot_json,catalog_snapshot_hash) VALUES ($1,$2,'running','replay','Replay',$3,$4,$5,'review',$6,$7,$8,$9)")
        .bind(run.to_string()).bind(idea).bind(root.path().to_str().unwrap())
        .bind(root.path().join("artifacts").to_str().unwrap()).bind(&now)
        .bind(&workflow).bind(db::evidence_spool::sha256_hex(workflow.as_bytes()))
        .bind(&catalog).bind(db::evidence_spool::sha256_hex(catalog.as_bytes()))
        .execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO stage_executions(id,run_id,stage_id,label,status,started_at) VALUES ($1,$2,'review','Review','running',$3)")
        .bind(&stage).bind(run.to_string()).bind(&now).execute(&pool).await.unwrap();
    let generation = if with_input {
        let seed = BTreeMap::from([("review_source".to_owned(), "frozen source".to_owned())]);
        workflow_outputs::commit(&pool, &CommitOutputs {
            run_id: run, stage_execution_id: &stage, agent_execution_id: None,
            expected_generation: 0, idempotency_key: "seed-original-input", inputs: &[], outputs: &seed,
        }).await.unwrap()
    } else {
        0
    };
    sqlx::query("INSERT INTO agent_executions(id,stage_execution_id,agent_id,provider,status,started_at,owner_kind,owner_id) VALUES ($1,$2,'code_writer','codex','running',$3,'stage_execution',$4)")
        .bind(execution.to_string()).bind(&stage).bind(&now).bind(&stage).execute(&pool).await.unwrap();
    let mut payload = serde_json::json!({
        "run_id": run, "stage_id": "review", "stage_execution_id": stage,
        "agent_id": "code_writer", "provider": "codex", "model": "gpt-6.1-sol",
        "backend_profile_id": "codex_writer_high", "permission_profile": "LOCAL",
        "task_name": "review", "task_inputs": task_inputs, "task_outputs": ["proposal_review_alpha"],
        "workflow_data_plane": "forge_api_v1", "workflow_output_generation": generation,
        "workflow_output_execution": execution, "worktree_write_enabled": false, "total_tasks": 2,
        "session_reuse_scope": null, "session_family_id": null,
        "declared_outputs": [{"output_name": "proposal_review_alpha", "target_path": "proposal_review_alpha", "companion_output_name": null, "companion_path": null, "schema": null}],
        "p058_claimed": {"agent_execution_id": execution, "artifact_claim_key": {
            "run_id": run, "owner_kind": "stage_execution", "owner_id": stage,
            "stage_execution_id": stage, "agent_execution_id": execution, "source_work_item_id": item,
        }},
    });
    if empty {
        payload["task_outputs"] = serde_json::json!([]);
        payload["declared_outputs"] = serde_json::json!([]);
    }
    sqlx::query("INSERT INTO work_items(id,kind,payload_json,status,run_id,stage_id,created_at,scheduled_at,attempt_count) VALUES ($1,'invoke_agent',$2,'running',$3,'review',$4,$5,1)")
        .bind(&item).bind(payload.to_string()).bind(run.to_string()).bind(&now).bind(&now).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO artifact_source_generation_claims(run_id,owner_kind,owner_id,stage_execution_id,agent_execution_id,source_work_item_id,claim_state,created_at,updated_at) VALUES ($1,'stage_execution',$2,$3,$4,$5,'active',$6,$7)")
        .bind(run.to_string()).bind(&stage).bind(&stage).bind(execution.to_string()).bind(&item).bind(&now).bind(&now).execute(&pool).await.unwrap();
    let events = crate::event_bus::new_bus(64);
    let queue = crate::work_queue::WorkQueue::new(pool.clone());
    let orchestrator = Arc::new(crate::orchestrator::Orchestrator::new(pool.clone(), events.clone(), queue.clone()));
    let calls = Arc::new(AtomicUsize::new(0));
    let manager = Arc::new(AcpRuntimeManager::new_with_adapters(vec![Arc::new(UnexpectedProvider(calls.clone()))]));
    Fixture {
        _root: root, pool: pool.clone(),
        executor: BackgroundExecutor::new(pool, queue.clone(), orchestrator, manager, events),
        queue, calls, run, stage, execution, execution_key: execution.to_string(), item,
        outputs: BTreeMap::from([("proposal_review_alpha".into(), "проверенная история".into())]),
        generation, inputs: task_inputs,
    }
}

async fn fixture_with_storage(accept: bool, with_input: bool, on_disk: bool) -> Fixture {
    let f = running_fixture(with_input, on_disk).await;
    let now = chrono::Utc::now().to_rfc3339();
    workflow_outputs::submit(&f.pool, &f.request()).await.unwrap();
    if accept {
        assert_eq!(workflow_outputs::commit(&f.pool, &f.request()).await.unwrap(), 1);
    }
    let mut facts = AgentExecutionRuntimeFacts::defaults_for(f.execution, chrono::Utc::now());
    facts.valid_required_outputs = true;
    facts.output_settlement = AgentOutputSettlement::ValidOutputsFromCompletedExecution;
    agent_execution_runtime_facts::upsert(&f.pool, &facts).await.unwrap();
    sqlx::query("UPDATE agent_executions SET status='completed',completed_at=$1 WHERE id=$2")
        .bind(&now).bind(f.execution.to_string()).execute(&f.pool).await.unwrap();
    sqlx::query("UPDATE artifact_source_generation_claims SET claim_state='closed',closed_at=$1 WHERE agent_execution_id=$2")
        .bind(&now).bind(f.execution.to_string()).execute(&f.pool).await.unwrap();
    f
}

async fn advance_after_invoke_count(f: &Fixture) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM work_items WHERE id=$1")
        .bind(f.advance_id()).fetch_one(&f.pool).await.unwrap()
}

#[tokio::test]
#[ignore = "isolated PostgreSQL"]
async fn empty_task_closes_its_claim_before_terminal_sweep() -> Result<()> {
    let pg = crate::pg_fixture::server().await?;
    db::review_storage::verify_backend(&pg).await?;
    let f = running_with_outputs(false, true, true, true).await;
    db::review_storage::install_backend(&f.pool, pg.clone()).await?;
    crate::pg_fixture::require_owner(&f.pool, pg.clone()).await?;
    let stage = f.stage.parse()?;
    let claim = f.claim_key(stage);
    let now = chrono::Utc::now();
    let diag = discovery_diagnostics_for_execution_result(f.execution, &[], &[], None, ExecutionDiscoveryMetrics::default(), now);
    let item = f.item_row().await;
    let mut stale = item.clone();
    stale.attempt_count += 1;
    let altered: Vec<_> = ["session_generation_id", "session_policy_decision", "artifact_claim_key"].into_iter().map(|field| {
        let mut changed = item.clone();
        let mut bytes: serde_json::Value = serde_json::from_str(&changed.payload_json).unwrap();
        bytes["p058_claimed"][field] = serde_json::json!("unrelated");
        changed.payload_json = bytes.to_string();
        changed
    }).collect();
    let policy = Default::default();
    let settle = |attempt, generation| f.executor.import_declared_contract_outputs(
        &[], &[], &[], &[], stage, f.execution, &f.item, &claim, None,
        AgentStatus::Completed, None, None, None, None, Some(&diag),
        Some((attempt, generation)), &policy, None, false, None, None, now,
    );
    assert!(settle(&stale, 0).await.unwrap_err().to_string().contains("empty_output_attempt_changed"));
    for changed in &altered {
        assert!(settle(changed, 0).await.unwrap_err().to_string().contains("empty_output_source_changed"));
    }
    assert!(settle(&item, 1).await.unwrap_err().to_string().contains("empty_output_source_changed"));
    assert_eq!(f.item_row().await.status, WorkItemStatus::Running);
    let result = settle(&item, 0).await?;
    // Sweep is free to run before the worker calls complete_attempt.
    assert_eq!(f.executor.recover_terminal_invoke_work_items_once("race_after_empty_result").await?, 0);
    assert_eq!(f.item_row().await.status, WorkItemStatus::Completed);
    assert_eq!(workflow_outputs::current_generation(&f.pool, f.run).await?, 0);
    let read = || async {
        sqlx::query_as::<_, (String, String)>(
            "SELECT c.receipt_id,w.id FROM public.work_item_completions c JOIN public.work_items w USING(store_id,run_id)
             WHERE c.store_id=current_setting('chainworks.store_id') AND c.work_item_id=$1
               AND c.attempt_count=1 AND c.agent_execution_id=$2 AND w.kind='advance_run'",
        ).bind(&f.item).bind(&f.execution_key).fetch_all(&f.pool).await
    };
    let receipts = read().await?;
    assert_eq!(receipts.len(), 1);
    assert_eq!(receipts[0].1, f.advance_id());
    f.executor.finish_imported_invoke(&result, f.run, stage, 2, now).await?;
    f.queue.complete_attempt(&f.item, Some(f.execution)).await?;
    assert_eq!(read().await?, receipts);
    Ok(())
}

#[tokio::test]
#[ignore = "isolated PostgreSQL"]
async fn native_publication_alone_owns_stage_followthrough() -> Result<()> {
    let pg = crate::pg_fixture::server().await?;
    db::review_storage::verify_backend(&pg).await?;
    for (tasks, forward) in [(1_u64, false), (2, false), (1, true), (2, true)] {
        let f = running_with_edge(false, true, forward).await;
        sqlx::query("UPDATE work_items SET payload_json=(payload_json::jsonb||jsonb_build_object('total_tasks',$1::bigint))::text WHERE id=$2")
            .bind(tasks as i64).bind(&f.item).execute(&f.pool).await?;
        db::review_storage::install_backend(&f.pool, pg.clone()).await?;
        crate::pg_fixture::require_owner(&f.pool, pg.clone()).await?;
        let store: String = sqlx::query_scalar("SELECT store_id FROM public.session_stores WHERE store_id=current_setting('chainworks.store_id')")
            .fetch_one(&f.pool).await?;
        let req = f.request();
        workflow_outputs::submit(&f.pool, &req).await?;
        let stage = f.stage.parse()?;
        let claim = f.claim_key(stage);
        let declared = DeclaredOutput {
            output_name: "proposal_review_alpha".into(), target_path: "proposal_review_alpha".into(),
            schema: None, reuse_policy: None, companion_output_name: None, companion_path: None,
        };
        let captured = CapturedOutput {
            declared: declared.clone(), machine_bytes: Some(f.outputs[&declared.output_name].as_bytes().to_vec()), companion_bytes: None,
        };
        let now = chrono::Utc::now();
        let result = f.executor.import_declared_contract_outputs(
            &[declared], &[captured], &[], &[], stage, f.execution, &f.item, &claim, None,
            AgentStatus::Completed, None, None, None, None, None, None, &Default::default(),
            None, false, Some(&req), None, now,
        ).await?;
        let advance = f.advance_id();
        let receipt: String = sqlx::query_scalar(
            "SELECT c.receipt_id FROM public.work_item_completions c JOIN public.work_items w USING(store_id,run_id)
             WHERE c.store_id=$1 AND c.work_item_id=$2 AND c.agent_execution_id=$3 AND c.attempt_count=1
               AND w.id=$4 AND w.kind='advance_run' AND w.status='pending'",
        ).bind(&store).bind(&f.item).bind(&f.execution_key).bind(&advance).fetch_one(&pg).await.context("missing original PostgreSQL continuation")?;
        for _ in 0..2 {
            f.executor.finish_imported_invoke(&result, f.run, stage, tasks, now).await?;
            let queued: Vec<String> = sqlx::query_scalar("SELECT id FROM public.work_items WHERE store_id=$1 AND run_id=$2 AND kind='advance_run'")
                .bind(&store).bind(f.run.to_string()).fetch_all(&pg).await?;
            assert_eq!(queued, [advance.clone()], "duplicate unbound continuation after publication");
            let status: (String, bool) = sqlx::query_as(
                "SELECT facts->>'status',facts->'completed_at'='null'::jsonb FROM public.publication_guards
                 WHERE store_id=$1 AND relation='control_stage_executions' AND identity=$2",
            ).bind(&store).bind(&f.stage).fetch_one(&pg).await?;
            assert_eq!(status, ("running".into(), true), "InvokeAgent raced its own AdvanceRun");
        }
        f.queue.complete_attempt(&f.item, Some(f.execution)).await?;
        let receipts: Vec<String> = sqlx::query_scalar("SELECT receipt_id FROM public.work_item_completions WHERE store_id=$1 AND work_item_id=$2")
            .bind(&store).bind(&f.item).fetch_all(&pg).await?;
        assert_eq!(receipts, [receipt]);
        if tasks == 1 {
            let mut held = Vec::new();
            for _ in 0..f.pool.options().get_max_connections() {
                held.push(f.pool.acquire().await?);
            }
            assert_eq!(tokio::time::timeout(Duration::from_secs(2), f.executor.recover_terminal_invoke_work_items_once("verified_native_settlement")).await.context("sweep read local projection")??, 0);
            let sweep = async {
                let reason = "startup_test_after_native_settlement";
                assert_eq!(work_items::requeue_running_steward_analysis_on_startup(&f.pool, now, reason).await?, 0);
                assert_eq!(work_items::fail_running_invoke_agents_with_terminal_failed_outputs_on_startup(&f.pool, reason).await?, 0);
                assert_eq!(work_items::requeue_running_invoke_agent_on_startup(&f.pool, now, reason).await?, 0);
                Ok::<_, anyhow::Error>(())
            };
            tokio::time::timeout(Duration::from_secs(2), sweep).await.context("startup sweep waited on the local projection")??;
            let mut work = Box::pin(f.executor.process_next_item());
            match tokio::time::timeout(Duration::from_secs(5), &mut work).await {
                Ok(res) => assert!(res?),
                Err(_) => {
                    let states: (String, String, String) = sqlx::query_as(
                        "SELECT w.status,st.facts->>'status',r.facts->>'status'
                          FROM public.work_items w
                          JOIN public.publication_guards st ON st.store_id=w.store_id AND st.relation='control_stage_executions' AND st.identity=$3
                          JOIN public.publication_guards r ON r.store_id=w.store_id AND r.relation='control_runs' AND r.identity=w.run_id
                          WHERE w.store_id=$1 AND w.id=$2",
                    ).bind(&store).bind(&advance).bind(&f.stage).fetch_one(&pg).await?;
                    anyhow::bail!("publication continuation waited for a local connection, work/stage/run {states:?}");
                }
            }
            drop(work);
            drop(held);
            let settled: (String, i64, String, String) = sqlx::query_as(
                "SELECT w.status,w.attempt_count,g.facts->>'status',g.facts->>'completed_at'
                 FROM public.work_items w JOIN public.publication_guards g ON g.store_id=w.store_id
                 JOIN public.work_item_completions c ON c.store_id=w.store_id AND c.work_item_id=w.id
                   AND c.run_id=w.run_id AND c.attempt_count=w.attempt_count
                 WHERE w.store_id=$1 AND w.id=$2 AND g.relation='control_stage_executions' AND g.identity=$3",
            ).bind(&store).bind(&advance).bind(&f.stage).fetch_one(&pg).await?;
            assert_eq!((settled.0.as_str(), settled.1, settled.2.as_str()), ("completed", 1, "completed"));
            if forward {
                let one: bool = sqlx::query_scalar(
                    "SELECT s.xmin=r.xmin AND s.xmin=c.xmin AND s.xmin=w.xmin
                        AND r.facts->>'status'='running' AND r.facts->>'current_state'='end'
                        AND w.payload_json::jsonb->>'to'='end'
                     FROM public.publication_guards s
                     JOIN public.publication_guards r ON r.store_id=s.store_id AND r.identity=s.facts->>'run_id'
                        AND r.relation='control_runs'
                     JOIN public.publication_guards c ON c.store_id=s.store_id AND c.identity=r.identity
                        AND c.relation='control_workflow_transition_cursors'
                     JOIN public.work_items w ON w.store_id=s.store_id AND w.run_id=r.identity
                        AND w.payload_json::jsonb->>'parent'=$3 AND w.kind='advance_run'
                     WHERE s.store_id=$1 AND s.relation='control_stage_executions' AND s.identity=$2",
                ).bind(&store).bind(&f.stage).bind(&advance).fetch_one(&pg).await?;
                assert!(one, "stage settled before the transition, cursor or successor");
            } else {
                let atomic: bool = sqlx::query_scalar(
                    "SELECT s.xmin=r.xmin AND s.xmin=p.xmin AND r.facts->>'status'='completed'
                       AND r.facts->>'completed_at'=s.facts->>'completed_at' AND p.revision=p.applied_revision
                       AND p.run_status='completed'
                     FROM public.publication_guards s
                     JOIN public.publication_guards r ON r.store_id=s.store_id AND r.identity=s.facts->>'run_id' AND r.relation='control_runs'
                     JOIN public.run_progress p ON p.store_id=s.store_id AND p.run_id=r.identity
                     WHERE s.store_id=$1 AND s.relation='control_stage_executions' AND s.identity=$2",
                ).bind(&store).bind(&f.stage).fetch_one(&pg).await?;
                assert!(atomic, "terminal stage and progress were visible separately");
            }
            f.executor.finish_imported_invoke(&result, f.run, stage, tasks, now).await?;
            let after: String = sqlx::query_scalar("SELECT facts->>'completed_at' FROM public.publication_guards WHERE store_id=$1 AND relation='control_stage_executions' AND identity=$2")
                .bind(&store).bind(&f.stage).fetch_one(&pg).await?;
            assert_eq!(after, settled.3);
        } else {
            assert!(f.executor.process_next_item().await?);
            let failure: (String, Option<String>) = sqlx::query_as("SELECT status, last_error FROM public.work_items WHERE store_id=$1 AND id=$2")
                .bind(&store).bind(&advance).fetch_one(&pg).await?;
            assert_eq!(failure, ("failed".into(), Some("terminal_task_binding_changed".into())));
            let states: (String, String) = sqlx::query_as(
                "SELECT s.facts->>'status', r.facts->>'status' FROM public.publication_guards s
                 JOIN public.publication_guards r ON r.store_id=s.store_id AND r.relation='control_runs'
                     AND r.identity=s.facts->>'run_id'
                 WHERE s.store_id=$1 AND s.relation='control_stage_executions' AND s.identity=$2",
            ).bind(&store).bind(&f.stage).fetch_one(&pg).await?;
            assert_eq!(states, ("running".into(), "running".into()));
        }
        assert_eq!(f.calls.load(Ordering::SeqCst), 0);
        f.executor.db_writer.shutdown().await;
        f.pool.close().await;
    }
    Ok(())
}

#[tokio::test]
async fn review_storage_pre_accept_recovery_requires_exact_retry_basis() {
    let f = fixture_with_input(false, true).await;
    f.restore_running_unaccepted_attempt().await;
    let mut captured = f.item_row().await;
    let mut before_pin: serde_json::Value = serde_json::from_str(&captured.payload_json).unwrap();
    for field in ["workflow_data_plane", "workflow_output_generation", "workflow_output_execution"] {
        before_pin.as_object_mut().unwrap().remove(field);
    }
    captured.payload_json = before_pin.to_string();
    let unavailable = || Err(anyhow::Error::new(db::review_storage::StorageError::Unavailable));
    let retry = f.executor.reconcile_processing_result(&captured, Some(f.execution), unavailable(), Patience::Once).await.unwrap_err();
    assert!(is_transient_persistence_contention_error(&retry), "first native delivery is captured before pin adds the exact execution's binding");
    for mode in ["stale_delivery", "changed_input_basis", "replaced_claim", "host_enabled"] {
        let mut stale = captured.clone();
        let mut payload: serde_json::Value = serde_json::from_str(&stale.payload_json).unwrap();
        match mode {
            "stale_delivery" => stale.attempt_count -= 1,
            "changed_input_basis" => payload["task_inputs"] = serde_json::json!(["other_source"]),
            "replaced_claim" => payload["p058_claimed"]["agent_execution_id"] = serde_json::json!(AgentExecutionId::new()),
            "host_enabled" => payload["requires_xcode_host_execution"] = serde_json::json!(true),
            _ => unreachable!(),
        }
        stale.payload_json = payload.to_string();
        let held = f.executor.reconcile_processing_result(&stale, Some(f.execution), unavailable(), Patience::Once).await.unwrap_err();
        assert!(held.is::<accepted_output_result::ProviderReconciliationRequired>(), "{mode}: {held:#}");
        assert!(!is_transient_persistence_contention_error(&held), "{mode}");
    }
}

#[tokio::test]
async fn review_storage_pre_accept_recovery_fences_unstaged_external_work_across_reclaim() {
    let mut f = fixture_with_storage(false, false, true).await;
    f.restore_running_unaccepted_attempt().await;
    sqlx::query("DELETE FROM workflow_output_submission_origins WHERE agent_execution_id=$1")
        .bind(f.execution.to_string()).execute(&f.pool).await.unwrap();
    sqlx::query("DELETE FROM workflow_output_submissions WHERE agent_execution_id=$1")
        .bind(f.execution.to_string()).execute(&f.pool).await.unwrap();
    sqlx::query("UPDATE work_items SET payload_json=(payload_json::jsonb||jsonb_build_object('worktree_write_enabled',json('true')))::text WHERE id=$1")
        .bind(&f.item).execute(&f.pool).await.unwrap();
    f.executor.acp = Arc::new(AcpRuntimeManager::new_with_adapters(vec![Arc::new(
        ProviderWithQueuedSubmissionFailure { pool: f.pool.clone(), run: f.run, stage: f.stage.clone(), calls: f.calls.clone() },
    )]));
    f.requeue_after_projection_timeout(true).await;
    let outcome = f.executor.process_next_item().await;
    let item = f.item_row().await;
    assert_eq!(f.calls.load(Ordering::SeqCst), 1);
    assert_eq!(item.status, WorkItemStatus::Failed, "unaccepted external work needs a durable reconciliation fence: {outcome:?}, {:?}", item.last_error);
    let error = outcome.unwrap_err();
    assert!(error.to_string().contains("restore_requires_provider_reconciliation"));
    assert!(!is_transient_persistence_contention_error(&error));
    assert!(item.last_error.unwrap().contains("workflow_outputs.submit"));
    let drafts: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM workflow_output_submissions WHERE agent_execution_id=$1")
        .bind(f.execution.to_string()).fetch_one(&f.pool).await.unwrap();
    assert_eq!(drafts, 0);
    sqlx::query("UPDATE work_items SET started_at='2000-01-01T00:00:00Z',scheduled_at='2000-01-01T00:00:00Z' WHERE id=$1")
        .bind(&f.item).execute(&f.pool).await.unwrap();
    assert_eq!(work_items::requeue_running_invoke_agent_on_startup(&f.pool, chrono::Utc::now(), "fixture_restart").await.unwrap(), 0);
    assert!(claim_next_invoke_agent_with_start(&f.pool).await.unwrap().is_none(), "native restart/reclaim must not redispatch a failed reconciliation attempt");
    assert_eq!(f.calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn review_storage_pre_accept_recovery_preserves_original_intent() {
    let f = fixture_with_input(false, true).await;
    f.restore_running_unaccepted_attempt().await;
    workflow_outputs::prepare(&f.pool, &f.request()).await.unwrap();
    let original: (String, String, String) = sqlx::query_as(
        "SELECT candidate_id,request_hash,manifest_hash FROM review_storage_candidates WHERE run_id=$1 AND idempotency_key=$2 AND state='prepared'",
    ).bind(f.run.to_string()).bind(&f.item).fetch_one(&f.pool).await.unwrap();
    let sibling = BTreeMap::from([("independent_sibling".to_owned(), "later unrelated head".to_owned())]);
    assert_eq!(workflow_outputs::commit(&f.pool, &CommitOutputs {
        run_id: f.run, stage_execution_id: &f.stage, agent_execution_id: None,
        expected_generation: 1, idempotency_key: "unrelated-sibling", inputs: &[], outputs: &sibling,
    }).await.unwrap(), 2);
    f.requeue_after_projection_timeout(true).await;
    let outcome = f.executor.process_next_item().await;
    assert!(outcome.is_ok(), "original durable intent must settle without another provider result: {outcome:?}");
    assert_eq!(f.calls.load(Ordering::SeqCst), 0);
    let item = f.item_row().await;
    assert_eq!(item.status, WorkItemStatus::Completed, "{:?}", item.last_error);
    assert_eq!(claimed_agent_execution_id_from_invoke_item(&item), Some(f.execution));
    let accepted: (String, String, String) = sqlx::query_as(
        "SELECT c.candidate_id,c.request_hash,c.manifest_hash FROM review_storage_candidates c JOIN review_storage_acceptances a ON a.candidate_id=c.candidate_id WHERE c.run_id=$1 AND c.idempotency_key=$2 AND c.state='accepted' AND a.generation=3",
    ).bind(f.run.to_string()).bind(&f.item).fetch_one(&f.pool).await.unwrap();
    assert_eq!(accepted, original, "recovery must reuse the original prepared intent");
    let version = workflow_outputs::read_at(&f.pool, f.run, "proposal_review_alpha", 3).await.unwrap().unwrap();
    assert_eq!(version.agent_execution_id.as_deref(), Some(f.execution_key.as_str()));
    assert_eq!(version.content, "проверенная история");
    assert_eq!(version.base_generation, 1);
    assert_eq!(version.inputs, vec!["review_source".to_owned()]);
    let counts: (i64, i64, i64) = sqlx::query_as(
        "SELECT (SELECT COUNT(*) FROM agent_executions WHERE stage_execution_id=$1), (SELECT COUNT(*) FROM review_storage_acceptances WHERE run_id=$2 AND generation=3), (SELECT COUNT(*) FROM work_items WHERE id=$3)",
    ).bind(&f.stage).bind(f.run.to_string()).bind(f.advance_id()).fetch_one(&f.pool).await.unwrap();
    assert_eq!(counts, (1, 1, 1));
}

#[test]
fn review_storage_pre_accept_recovery_retryability_is_typed_and_bounded() {
    for error in [
        anyhow::Error::new(db::review_storage::StorageError::Unavailable).context("prepare original intent"),
        anyhow::Error::new(db::writer::QueuedTransactionDeadline::Admission { context: "review_storage.prepared" }),
    ] {
        assert!(is_transient_persistence_contention_error(&error), "{error:#}");
    }
    for error in [
        anyhow::Error::new(db::review_storage::StorageError::Missing),
        anyhow::Error::new(db::review_storage::StorageError::Integrity),
        anyhow::Error::new(db::review_storage::StorageError::RouteChanged),
        anyhow::Error::new(db::review_storage::StorageError::CandidateExpired),
        anyhow::Error::new(db::repos::workflow_outputs::OutputError::Scope),
        anyhow::Error::new(db::repos::workflow_outputs::OutputError::IdempotencyConflict),
        anyhow::Error::new(db::repos::review_source_access::AccessError::NotFound),
        anyhow::Error::new(db::repos::review_source_access::AccessError::StaleAuthorization),
        anyhow::anyhow!("DbWriter queued transaction review_storage.prepared timed out before begin"),
        anyhow::anyhow!("DbWriter queued transaction executor.provider_result_ownership timed out during admission"),
        anyhow::anyhow!("storage_unavailable"),
        anyhow::anyhow!("fixture unclassified error after accepted publication"),
    ] {
        assert!(!is_transient_persistence_contention_error(&error), "{error:#}");
    }
}

#[tokio::test]
async fn review_storage_pre_accept_recovery_recognizes_actual_queued_deadline() {
    let writer = DbWriter::new(crate::pg_fixture::open("").await.unwrap());
    let hold = writer.begin_immediate_transaction(
        db::writer::class_a_operation("fixture.hold", db::write_class::WriteLane::CriticalBarrier, "hold"),
        "fixture.hold",
    ).await.unwrap();
    let mut op = db::writer::class_a_operation("review_storage.prepared", db::write_class::WriteLane::CriticalBarrier, "blocked");
    op.deadline = Duration::from_millis(20);
    let error = match writer.begin_immediate_transaction(op, "review_storage.prepared").await {
        Err(error) => error,
        Ok(_) => panic!("a queued transaction cannot begin while the writer lease is held"),
    };
    assert_eq!(error.to_string(), "DbWriter queued transaction review_storage.prepared timed out before begin");
    assert!(is_transient_persistence_contention_error(&error));
    hold.rollback().await.unwrap();
    writer.shutdown().await;
}

#[tokio::test]
async fn review_storage_pre_accept_recovery_rejects_changed_authority_and_partial_draft() {
    for mode in ["stale_claim", "replaced_claim", "origin_basis", "input_changed", "body_corrupt", "host_owned", "host_enabled", "write_enabled", "partial_draft"] {
        let f = fixture_with_input(false, true).await;
        f.restore_running_unaccepted_attempt().await;
        match mode {
            "stale_claim" => {
                sqlx::query("UPDATE artifact_source_generation_claims SET claim_state='superseded' WHERE agent_execution_id=$1")
                    .bind(f.execution.to_string()).execute(&f.pool).await.unwrap();
            }
            "replaced_claim" => {
                sqlx::query("UPDATE work_items SET payload_json=jsonb_set(payload_json::jsonb,'{p058_claimed,agent_execution_id}',to_jsonb($1::text),false)::text WHERE id=$2")
                    .bind(AgentExecutionId::new().to_string()).bind(&f.item).execute(&f.pool).await.unwrap();
            }
            "origin_basis" => {
                sqlx::query("UPDATE workflow_output_submission_origins SET task_payload_json=(task_payload_json::jsonb||jsonb_build_object('task_inputs',json('[]')))::text WHERE agent_execution_id=$1")
                    .bind(f.execution.to_string()).execute(&f.pool).await.unwrap();
            }
            "input_changed" => {
                let changed = BTreeMap::from([("review_source".to_owned(), "newer source".to_owned())]);
                workflow_outputs::commit(&f.pool, &CommitOutputs {
                    run_id: f.run, stage_execution_id: &f.stage, agent_execution_id: None,
                    expected_generation: 1, idempotency_key: "changed-input", inputs: &[], outputs: &changed,
                }).await.unwrap();
            }
            "body_corrupt" => {
                sqlx::query("UPDATE workflow_output_objects SET inline_body=decode(repeat('00',size_bytes::integer),'hex') WHERE sha256 IN (SELECT value FROM workflow_output_submissions,forge.entries(output_hashes_json) WHERE agent_execution_id=$1)")
                    .bind(f.execution.to_string()).execute(&f.pool).await.unwrap();
            }
            "host_owned" => {
                sqlx::query("INSERT INTO host_interruption_epochs(id,kind,started_at,created_at) VALUES ('held','fixture','2026-12-10T00:00:00Z','2026-12-10T00:00:00Z')").execute(&f.pool).await.unwrap();
                sqlx::query("INSERT INTO host_interruption_affected_executions(epoch_id,agent_execution_id,stage_execution_id,action,created_at) VALUES ('held',$1,$2,'hold','2026-12-10T00:00:00Z')")
                    .bind(f.execution.to_string()).bind(&f.stage).execute(&f.pool).await.unwrap();
            }
            "write_enabled" => {
                sqlx::query("UPDATE work_items SET payload_json=(payload_json::jsonb||jsonb_build_object('worktree_write_enabled',json('true')))::text WHERE id=$1")
                    .bind(&f.item).execute(&f.pool).await.unwrap();
            }
            "host_enabled" => {
                sqlx::query("UPDATE work_items SET payload_json=(payload_json::jsonb||jsonb_build_object('requires_xcode_host_execution',json('true')))::text WHERE id=$1")
                    .bind(&f.item).execute(&f.pool).await.unwrap();
                assert!(crate::workflow_records::current_submission(&f.pool, f.run, &f.stage, &f.item, &f.execution_key, f.generation).await.is_err(),
                    "host-enabled invocation must not adopt a durable current draft");
            }
            "partial_draft" => {
                sqlx::query("UPDATE work_items SET payload_json=jsonb_set(jsonb_set(
                    payload_json::jsonb,'{task_outputs}',(payload_json::jsonb->'task_outputs')||jsonb_build_array('proposal_review_beta')),
                    '{declared_outputs}',(payload_json::jsonb->'declared_outputs')||jsonb_build_array('{\"output_name\":\"proposal_review_beta\",\"target_path\":\"proposal_review_beta\",\"companion_output_name\":null,\"companion_path\":null,\"schema\":null}'::jsonb))::text WHERE id=$1")
                    .bind(&f.item).execute(&f.pool).await.unwrap();
                sqlx::query("UPDATE workflow_output_submission_origins SET task_payload_json=jsonb_set(jsonb_set(
                    task_payload_json::jsonb,'{task_outputs}',(task_payload_json::jsonb->'task_outputs')||jsonb_build_array('proposal_review_beta')),
                    '{declared_outputs}',(task_payload_json::jsonb->'declared_outputs')||jsonb_build_array('{\"output_name\":\"proposal_review_beta\",\"companion_output_name\":null}'::jsonb))::text WHERE agent_execution_id=$1")
                    .bind(f.execution.to_string()).execute(&f.pool).await.unwrap();
            }
            _ => unreachable!(),
        }
        let item = f.item_row().await;
        assert!(f.executor.process_item(item).await.is_err(), "{mode} must not settle or fall through to provider dispatch");
        assert_eq!(f.calls.load(Ordering::SeqCst), 0, "{mode}");
        let accepted: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM workflow_output_generations WHERE run_id=$1 AND agent_execution_id=$2")
            .bind(f.run.to_string()).bind(f.execution.to_string()).fetch_one(&f.pool).await.unwrap();
        assert_eq!(accepted, 0, "{mode}");
    }
}

#[tokio::test]
async fn review_storage_post_accept_recovery_preserves_outcome_before_error_classification() {
    for mode in ["accepted", "unaccepted", "replaced_delivery", "missing_captured_claim", "completion_write_unavailable"] {
        let f = fixture(mode != "unaccepted").await;
        let mut captured = f.item_row().await;
        let original_receipt = f.receipt_json().await;
        let mut probe_fault = None;
        if mode == "replaced_delivery" {
            sqlx::query("UPDATE work_items SET payload_json=jsonb_set(payload_json::jsonb,'{p058_claimed,agent_execution_id}',to_jsonb($1::text))::text WHERE id=$2")
                .bind(AgentExecutionId::new().to_string()).bind(&f.item).execute(&f.pool).await.unwrap();
        } else if mode == "missing_captured_claim" {
            let mut payload: serde_json::Value = serde_json::from_str(&captured.payload_json).unwrap();
            payload.as_object_mut().unwrap().remove("p058_claimed");
            captured.payload_json = payload.to_string();
        } else if mode == "completion_write_unavailable" {
            probe_fault = Some(crate::pg_fixture::WriteProbe::install(
                &f.pool, "work_items", "UPDATE", "NEW.kind='invoke_agent' AND NEW.status='completed'",
                "RAISE EXCEPTION 'fixture queue completion unavailable'",
            ).await.unwrap());
        }
        let expected = claimed_agent_execution_id_from_invoke_item(&captured);
        let error = anyhow::anyhow!("fixture unclassified error after accepted publication");
        assert!(!is_transient_persistence_contention_error(&error), "this regression must bypass the transient-error classifier");
        let outcome = f.executor.reconcile_accepted_processing_result(&f.item, expected, Err(error), Patience::Once).await;
        if mode == "completion_write_unavailable" {
            assert!(outcome.unwrap_err().is::<accepted_output_result::AcceptedOutputCompletionPending>());
            assert_eq!(f.item_row().await.status, WorkItemStatus::Running, "failed bookkeeping must retain accepted ownership for terminal recovery");
            assert!(f.advance_row().await.is_none());
            probe_fault.take().unwrap().remove().await.unwrap();
            assert_eq!(f.executor.recover_terminal_invoke_work_items_once("fixture_completion_available").await.unwrap(), 1);
            assert_eq!(f.item_row().await.status, WorkItemStatus::Completed);
            assert_eq!(advance_after_invoke_count(&f).await, 1);
        } else if mode == "accepted" {
            if let Err(error) = outcome {
                f.queue.fail_attempt(&f.item, &error.to_string(), expected).await.unwrap();
            } else {
                f.queue.complete_attempt(&f.item, expected).await.unwrap();
            }
            assert_eq!(f.item_row().await.status, WorkItemStatus::Completed, "an unclassified post-commit error must preserve the accepted terminal result");
            let advance = f.advance_row().await.unwrap();
            let payload: serde_json::Value = serde_json::from_str(&advance.payload_json).unwrap();
            assert_eq!(payload["reason"], "invoke_agent_completed");
            assert_eq!(advance_after_invoke_count(&f).await, 1);
        } else {
            assert!(outcome.is_err(), "{mode} must preserve the original error");
            assert_eq!(f.item_row().await.status, WorkItemStatus::Running, "{mode}");
            assert!(f.advance_row().await.is_none());
        }
        assert_eq!(f.calls.load(Ordering::SeqCst), 0);
        assert_eq!(f.receipt_json().await, original_receipt);
        let generations: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM workflow_output_generations WHERE run_id=$1")
            .bind(f.run.to_string()).fetch_one(&f.pool).await.unwrap();
        assert_eq!(generations, if mode == "unaccepted" { 0 } else { 1 });
        assert_eq!(f.execution_count().await, 1, "{mode} must retain the original execution identity");
    }
}

#[tokio::test]
async fn review_storage_post_accept_recovery_after_projection_timeout() {
    let f = fixture(true).await;
    let original_receipt = f.receipt_json().await.unwrap();
    let sibling = BTreeMap::from([("proposal_review_beta".into(), "later independent acceptance".into())]);
    assert_eq!(workflow_outputs::commit(&f.pool, &CommitOutputs {
        run_id: f.run, stage_execution_id: &f.stage, agent_execution_id: None,
        expected_generation: 0, idempotency_key: "later-sibling", inputs: &[], outputs: &sibling,
    }).await.unwrap(), 2);
    f.requeue_after_projection_timeout(false).await;
    f.executor.process_next_item().await.expect("an accepted terminal attempt must reconcile without re-entering active-task recovery");
    assert_eq!(f.calls.load(Ordering::SeqCst), 0);
    let item = f.item_row().await;
    assert_eq!(item.status, WorkItemStatus::Completed, "post-accept requeue lost the terminal result: {:?}", item.last_error);
    assert_eq!(workflow_outputs::current_generation(&f.pool, f.run).await.unwrap(), 2);
    assert_eq!(workflow_outputs::commit(&f.pool, &f.request()).await.unwrap(), 1);
    assert_eq!(f.receipt_json().await.unwrap(), original_receipt);
    assert_eq!(advance_after_invoke_count(&f).await, 1);
    assert_eq!(f.execution_count().await, 1);
}

#[tokio::test]
async fn review_storage_post_accept_recovery_is_noop_after_terminal_sweep_wins() {
    let f = fixture(true).await;
    let claimed = f.item_row().await;
    f.queue.complete_attempt(&f.item, Some(f.execution)).await.unwrap();
    let query = "SELECT valid_required_outputs,output_settlement,updated_at FROM agent_execution_runtime_facts WHERE agent_execution_id=$1";
    let before: (i64, String, String) = sqlx::query_as(query).bind(f.execution.to_string()).fetch_one(&f.pool).await.unwrap();
    f.executor.process_item(claimed).await.expect("a worker whose accepted attempt was already completed must be an idempotent no-op");
    assert_eq!(f.calls.load(Ordering::SeqCst), 0);
    let after: (i64, String, String) = sqlx::query_as(query).bind(f.execution.to_string()).fetch_one(&f.pool).await.unwrap();
    assert_eq!(before, after, "a stale worker must not overwrite accepted runtime facts");
    assert_eq!(f.item_row().await.status, WorkItemStatus::Completed);
    assert_eq!(workflow_outputs::current_generation(&f.pool, f.run).await.unwrap(), 1);
    assert_eq!(advance_after_invoke_count(&f).await, 1);
}

#[tokio::test]
async fn review_storage_post_accept_recovery_rejects_unaccepted_terminal_facts() {
    let f = fixture(false).await;
    f.requeue_after_projection_timeout(false).await;
    let error = f.executor.process_next_item().await.unwrap_err();
    assert!(matches!(error.downcast_ref::<workflow_outputs::OutputError>(), Some(workflow_outputs::OutputError::Scope)));
    assert!(error.to_string().contains("out of scope"), "{error:#}");
    assert_eq!(f.calls.load(Ordering::SeqCst), 0);
    assert_eq!(f.item_row().await.status, WorkItemStatus::Failed);
    assert_eq!(workflow_outputs::current_generation(&f.pool, f.run).await.unwrap(), 0);
    let advance = f.advance_row().await.unwrap();
    let payload: serde_json::Value = serde_json::from_str(&advance.payload_json).unwrap();
    assert_eq!(payload["reason"], "invoke_agent_failed");
}

#[tokio::test]
async fn review_storage_post_accept_recovery_rejects_replaced_attempt_and_changed_source() {
    for changed in ["stale_expected", "replaced_claim", "source_hash", "input_basis", "superseded_claim"] {
        let f = fixture(true).await;
        match changed {
            "replaced_claim" => {
                sqlx::query("UPDATE work_items SET payload_json=jsonb_set(payload_json::jsonb,'{p058_claimed,agent_execution_id}',to_jsonb($1::text),false)::text WHERE id=$2")
                    .bind(AgentExecutionId::new().to_string()).bind(&f.item).execute(&f.pool).await.unwrap();
            }
            "source_hash" => {
                sqlx::query("UPDATE review_storage_candidates SET manifest_json=jsonb_set(manifest_json::jsonb,'{outputs,proposal_review_alpha,sha256}',to_jsonb($1::text),false)::text WHERE run_id=$2")
                    .bind("f".repeat(64)).bind(f.run.to_string()).execute(&f.pool).await.unwrap();
            }
            "input_basis" => {
                sqlx::query("UPDATE work_items SET payload_json=(payload_json::jsonb||jsonb_build_object('task_inputs',json('[\"foreign\"]')))::text WHERE id=$1")
                    .bind(&f.item).execute(&f.pool).await.unwrap();
            }
            "superseded_claim" => {
                sqlx::query("UPDATE artifact_source_generation_claims SET superseded_by_agent_execution_id=$1 WHERE agent_execution_id=$2")
                    .bind(AgentExecutionId::new().to_string()).bind(f.execution.to_string()).execute(&f.pool).await.unwrap();
            }
            _ => {}
        }
        let expected = if changed == "stale_expected" { AgentExecutionId::new() } else { f.execution };
        assert!(
            db::repos::work_items::complete_accepted_workflow_output_attempt(&f.pool, &f.item, expected, &f.queue.invoke_agent_capacity_config()).await.unwrap().is_none(),
            "{changed} must not authorize completion",
        );
        assert_eq!(f.item_row().await.status, WorkItemStatus::Running, "{changed}");
        assert!(f.advance_row().await.is_none(), "{changed}");
        assert_eq!(workflow_outputs::current_generation(&f.pool, f.run).await.unwrap(), 1);
        assert_eq!(f.calls.load(Ordering::SeqCst), 0);
    }
}

async fn access_state(f: &Fixture) -> (String, String, String, i64) {
    sqlx::query_as(
        "SELECT s.status,r.status,COALESCE(s.validation_failure_json,''),
            (SELECT COUNT(*) FROM review_source_release_admissions WHERE run_id=r.id)
         FROM stage_executions s JOIN runs r ON r.id=s.run_id WHERE s.id=$1",
    ).bind(&f.stage).fetch_one(&f.pool).await.unwrap()
}

/// PostgreSQL closes the connection that is carrying the access check. Nothing
/// was decided and nothing was sent, whatever the task was allowed to write.
#[tokio::test]
async fn source_access_outage_requeues_the_attempt_before_provider_dispatch() {
    for write_enabled in [false, true] {
        let f = running_fixture(false, true).await;
        if write_enabled {
            sqlx::query("UPDATE work_items SET payload_json=(payload_json::jsonb||jsonb_build_object('worktree_write_enabled',true))::text WHERE id=$1")
                .bind(&f.item).execute(&f.pool).await.unwrap();
        }
        f.requeue_after_projection_timeout(true).await;
        let outage = crate::pg_fixture::WriteProbe::install(
            &f.pool, "publication_guards", "INSERT",
            "NEW.relation='control_review_unconfined_provider_owners'",
            "PERFORM pg_terminate_backend(pg_backend_pid())",
        ).await.unwrap();
        let outcome = f.executor.process_next_item().await;
        let item = f.item_row().await;
        let last_error = item.last_error.clone().unwrap_or_default();
        assert_eq!(f.calls.load(Ordering::SeqCst), 0, "an undecided check must never start the agent");
        assert_eq!(item.status, WorkItemStatus::Pending, "write={write_enabled} {outcome:?} {last_error}");
        assert!(outcome.unwrap());
        assert_eq!(last_error, "transient_persistence_contention: input_context_review_source_check_unavailable");
        assert!(item.scheduled_at > chrono::Utc::now(), "the retry keeps the ordinary backoff");
        let (stage, run, observed, admitted) = access_state(&f).await;
        assert_eq!((stage.as_str(), run.as_str(), admitted), ("running", "running", 0));
        assert!(!observed.contains("required_source_access_denied"), "{observed}");
        assert_eq!(f.execution_count().await, 1);

        outage.remove().await.unwrap();
        sqlx::query("UPDATE work_items SET scheduled_at='2000-01-01T00:00:00Z' WHERE id=$1")
            .bind(&f.item).execute(&f.pool).await.unwrap();
        let _ = f.executor.process_next_item().await;
        assert_eq!(f.calls.load(Ordering::SeqCst), 1, "the same attempt dispatches once PostgreSQL answers");
        assert_eq!(f.execution_count().await, 1);
        assert_eq!(access_state(&f).await.3, 1);
    }
}

#[tokio::test]
async fn source_access_denial_still_fails_the_attempt_and_holds_the_stage() {
    use db::repos::review_source_access::{configure, PolicyRule, Recipient};
    let f = running_fixture(false, true).await;
    configure(&f.pool, f.run, 0, &[PolicyRule {
        recipient: Recipient::Agent {
            run_id: f.run, stage_execution_id: f.stage.clone(), role_id: "code_writer".into(),
            agent_execution_id: f.execution_key.clone(),
        },
        source_name: "restricted_review".into(), allowed: false,
    }]).await.unwrap();
    f.requeue_after_projection_timeout(true).await;
    let error = f.executor.process_next_item().await.unwrap_err();
    assert_eq!(error.to_string(), "input_context_review_source_access_denied");
    let item = f.item_row().await;
    assert_eq!(item.status, WorkItemStatus::Failed);
    assert_eq!(item.last_error.as_deref(), Some("input_context_review_source_access_denied"));
    let (stage, run, observed, admitted) = access_state(&f).await;
    assert_eq!((stage.as_str(), run.as_str(), admitted), ("blocked", "blocked", 0));
    assert!(observed.contains("required_source_access_denied"), "{observed}");
    assert_eq!(f.calls.load(Ordering::SeqCst), 0);
}

/// A continuation keeps the existing terminal settlement: its provider has
/// already worked. Only the recorded reason and the stage hold differ.
#[tokio::test]
async fn unanswered_continuation_check_is_not_recorded_as_denial() {
    use db::repos::{agent_work_continuations, review_source_access::{configure, PolicyRule, Recipient}, runs};
    for denied in [false, true] {
        let f = running_fixture(false, true).await;
        let now = chrono::Utc::now().to_rfc3339();
        sqlx::query("INSERT INTO command_journal(id,command_type,payload_json,created_at) VALUES ('held-command','ContinueAgentWork','{}',$1)")
            .bind(&now).execute(&f.pool).await.unwrap();
        sqlx::query("INSERT INTO agent_work_continuations(id,run_id,stage_execution_id,agent_execution_id,command_journal_id,mode,trigger_kind,status,idempotency_scope,idempotency_key,request_fingerprint_sha256,budget_json,created_at,updated_at) VALUES ('held-continuation',$1,$2,$3,'held-command','provider_session_resurrection','operator_mcp','queued','scope','key',$4,'{}',$5,$5)")
            .bind(f.run.to_string()).bind(&f.stage).bind(&f.execution_key).bind("a".repeat(64)).bind(&now)
            .execute(&f.pool).await.unwrap();
        let continuation = agent_work_continuations::find_by_id(&f.pool, "held-continuation").await.unwrap().unwrap();
        let run = runs::find_by_id(&f.pool, f.run).await.unwrap().unwrap();
        let outage = if denied {
            configure(&f.pool, f.run, 0, &[PolicyRule {
                recipient: Recipient::Agent {
                    run_id: f.run, stage_execution_id: f.stage.clone(), role_id: "code_writer".into(),
                    agent_execution_id: f.execution_key.clone(),
                },
                source_name: "restricted_review".into(), allowed: false,
            }]).await.unwrap();
            None
        } else {
            Some(crate::pg_fixture::WriteProbe::install(
                &f.pool, "publication_guards", "INSERT",
                "NEW.relation='control_review_unconfined_provider_owners'",
                "PERFORM pg_terminate_backend(pg_backend_pid())",
            ).await.unwrap())
        };
        let held = f.executor.hold_continuation_for_source_access(&run, &continuation, "review", "codex", None, None).await;
        if let Some(outage) = outage { outage.remove().await.unwrap(); }
        assert!(held.unwrap(), "either way the provider must not be reattached");
        let settled = agent_work_continuations::find_by_id(&f.pool, "held-continuation").await.unwrap().unwrap();
        assert_eq!(settled.status, "failed");
        let (stage, _, observed, admitted) = access_state(&f).await;
        let (reason, status) = if denied {
            ("input_context_preflight_failed: required_source_access_denied", "blocked")
        } else {
            ("input_context_preflight_failed: review_source_check_unavailable", "running")
        };
        assert_eq!(settled.failure_reason.as_deref(), Some(reason));
        assert_eq!((stage.as_str(), admitted), (status, 0));
        assert_eq!(observed.contains("required_source_access_denied"), denied, "{observed}");
    }
}
