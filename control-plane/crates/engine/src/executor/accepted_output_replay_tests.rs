use super::*;
use db::repos::workflow_outputs::{self, CommitOutputs};
use domain::ids::{AgentExecutionId, IdeaId, StageExecutionId};
use std::sync::atomic::{AtomicUsize, Ordering};

struct UnexpectedProvider(Arc<AtomicUsize>);

struct ProviderWithQueuedSubmissionFailure {
    pool: SqlitePool,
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
        let mut op = db::writer::class_a_operation("fixture.hold",db::write_class::WriteLane::CriticalBarrier,"hold-provider-result");
        op.deadline = Duration::from_secs(5);
        let hold = writer.begin_immediate_transaction(op,"fixture.hold").await?;
        let outputs = BTreeMap::from([("proposal_review_alpha".to_owned(),"provider already performed its work".to_owned())]);
        // A provider can finish external work before its submit RPC fails to
        // enter the writer. There is deliberately no durable draft to replay.
        let result = workflow_outputs::submit(&self.pool, &CommitOutputs {
            run_id:self.run,stage_execution_id:&self.stage,agent_execution_id:Some(&execution),
            expected_generation:0,idempotency_key:"provider-original-intent",inputs:&[],outputs:&outputs,
        }).await;
        hold.rollback().await?;
        let error = result.unwrap_err();
        assert!(error.is::<db::writer::QueuedTransactionDeadline>(), "{error:#}");
        Err(error)
    }
}

#[async_trait::async_trait]
impl acp::adapters::AcpAdapter for UnexpectedProvider {
    fn provider_name(&self) -> &str {
        "codex"
    }

    async fn execute(&self, _: acp::ExecutionRequest) -> Result<acp::ExecutionResult> {
        self.0.fetch_add(1, Ordering::SeqCst);
        anyhow::bail!("accepted invocation must never dispatch the provider again")
    }
}

struct Fixture {
    _root: tempfile::TempDir,
    pool: SqlitePool,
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
    async fn restore_running_unaccepted_attempt(&self) {
        sqlx::query("UPDATE agent_executions SET status='running',completed_at=NULL WHERE id=?")
            .bind(self.execution.to_string()).execute(&self.pool).await.unwrap();
        sqlx::query("UPDATE artifact_source_generation_claims SET claim_state='active',closed_at=NULL WHERE agent_execution_id=?")
            .bind(self.execution.to_string()).execute(&self.pool).await.unwrap();
        let facts = AgentExecutionRuntimeFacts::defaults_for(self.execution, chrono::Utc::now());
        agent_execution_runtime_facts::upsert(&self.pool, &facts).await.unwrap();
    }

    fn request(&self) -> CommitOutputs<'_> {
        CommitOutputs {
            run_id: self.run,
            stage_execution_id: &self.stage,
            agent_execution_id: Some(&self.execution_key),
            expected_generation: self.generation,
            idempotency_key: &self.item,
            inputs: &self.inputs,
            outputs: &self.outputs,
        }
    }

    async fn requeue_after_projection_timeout(&self) {
        assert!(self
            .queue
            .requeue_attempt_after_transient_persistence_contention(
                &self.item,
                "DbWriter transaction projections.rebuild_run_summary did not commit: write_timeout",
                Some(self.execution),
            )
            .await
            .unwrap());
        sqlx::query("UPDATE work_items SET scheduled_at='2000-01-01T00:00:00Z' WHERE id=?")
            .bind(&self.item)
            .execute(&self.pool)
            .await
            .unwrap();
    }
}

async fn fixture(accept: bool) -> Fixture {
    fixture_with_input(accept, false).await
}

async fn fixture_with_input(accept: bool, with_input: bool) -> Fixture {
    fixture_with_storage(accept, with_input, false).await
}

async fn fixture_with_storage(accept: bool, with_input: bool, on_disk: bool) -> Fixture {
    let root = tempfile::tempdir().unwrap();
    let database = if on_disk { format!("sqlite://{}?mode=rwc",root.path().join("control-plane.db").display()) } else { "sqlite::memory:".to_owned() };
    let pool = db::pool::create_pool(&database).await.unwrap();
    db::writer::register_shared_writer(&pool, Arc::new(DbWriter::new(pool.clone())))
        .await
        .unwrap();
    let run = RunId::new();
    let stage = StageExecutionId::new().to_string();
    let execution = AgentExecutionId::new();
    let item = format!("accepted-output:{execution}");
    let idea = IdeaId::new().to_string();
    let now = chrono::Utc::now().to_rfc3339();
    let examples = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../examples");
    let catalog_path = examples.join("agents/agents.yaml");
    let base = workflow::compiler::compile(
        examples.join("workflows/workflow.yaml").to_str().unwrap(),
        catalog_path.to_str().unwrap(),
    )
    .unwrap();
    let mut catalog: serde_json::Value = serde_json::from_str(&base.catalog_snapshot_json).unwrap();
    catalog
        .as_object_mut()
        .unwrap()
        .remove("escalation_policies");
    let catalog = catalog.to_string();
    let task_inputs = if with_input { vec!["review_source".to_owned()] } else { Vec::new() };
    let workflow = serde_json::json!({
        "workflow":{"id":"accepted-output-replay","execution":{"artifact_transport":"versioned_api"}},
        "initial_state":"review",
        "states":{"review":{"label":"Review","owner":"code_writer",
            "run":{"sequence":[{"agent":"code_writer","task":"review","inputs":task_inputs,
                "outputs":["proposal_review_alpha"]}]},"transitions":[]}}
    })
    .to_string();
    let plan = workflow::compiler::compile_from_snapshot_json(
        &workflow,
        &catalog,
        catalog_path.to_str().unwrap(),
    )
    .unwrap();
    assert!(plan.versioned_outputs);
    sqlx::query("INSERT INTO ideas(id,title,body,created_at) VALUES (?,'Replay','Replay',?)")
        .bind(&idea)
        .bind(&now)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO runs(id,idea_id,status,workflow_id,workflow_title,workspace_root,artifact_root,started_at,current_state,workflow_snapshot_json,workflow_snapshot_hash,catalog_snapshot_json,catalog_snapshot_hash) VALUES (?,?,'running','replay','Replay',?,?,?,'review',?,?,?,?)")
        .bind(run.to_string()).bind(idea).bind(root.path().to_str().unwrap())
        .bind(root.path().join("artifacts").to_str().unwrap()).bind(&now)
        .bind(&workflow).bind(db::evidence_spool::sha256_hex(workflow.as_bytes()))
        .bind(&catalog).bind(db::evidence_spool::sha256_hex(catalog.as_bytes()))
        .execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO stage_executions(id,run_id,stage_id,label,status,started_at) VALUES (?,?,'review','Review','running',?)")
        .bind(&stage).bind(run.to_string()).bind(&now).execute(&pool).await.unwrap();
    let generation = if with_input {
        let seed = BTreeMap::from([("review_source".to_owned(), "frozen source".to_owned())]);
        workflow_outputs::commit(&pool, &CommitOutputs {
            run_id:run, stage_execution_id:&stage, agent_execution_id:None,
            expected_generation:0, idempotency_key:"seed-original-input", inputs:&[], outputs:&seed,
        }).await.unwrap()
    } else { 0 };
    sqlx::query("INSERT INTO agent_executions(id,stage_execution_id,agent_id,provider,status,started_at,owner_kind,owner_id) VALUES (?,?,'code_writer','codex','running',?,'stage_execution',?)")
        .bind(execution.to_string()).bind(&stage).bind(&now).bind(&stage).execute(&pool).await.unwrap();
    let payload = serde_json::json!({
        "run_id":run,"stage_id":"review","stage_execution_id":stage,
        "agent_id":"code_writer","provider":"codex","model":"gpt-6.1-sol",
        "backend_profile_id":"codex_writer_high","permission_profile":"LOCAL",
        "task_name":"review","task_inputs":task_inputs,"task_outputs":["proposal_review_alpha"],
        "workflow_data_plane":"forge_api_v1","workflow_output_generation":generation,
        "workflow_output_execution":execution,"worktree_write_enabled":false,"total_tasks":2,
        "session_reuse_scope":null,"session_family_id":null,
        "declared_outputs":[{"output_name":"proposal_review_alpha","target_path":"proposal_review_alpha",
            "companion_output_name":null,"companion_path":null,"schema":null}],
        "p058_claimed":{"agent_execution_id":execution,"artifact_claim_key":{
            "run_id":run,"owner_kind":"stage_execution","owner_id":stage,
            "stage_execution_id":stage,"agent_execution_id":execution,"source_work_item_id":item}}
    });
    sqlx::query("INSERT INTO work_items(id,kind,payload_json,status,run_id,stage_id,created_at,scheduled_at,attempt_count) VALUES (?,'invoke_agent',?,'running',?,'review',?,?,1)")
        .bind(&item).bind(payload.to_string()).bind(run.to_string()).bind(&now).bind(&now).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO artifact_source_generation_claims(run_id,owner_kind,owner_id,stage_execution_id,agent_execution_id,source_work_item_id,claim_state,created_at,updated_at) VALUES (?,'stage_execution',?,?,?,?,'active',?,?)")
        .bind(run.to_string()).bind(&stage).bind(&stage).bind(execution.to_string()).bind(&item).bind(&now).bind(&now).execute(&pool).await.unwrap();
    let events = crate::event_bus::new_bus(64);
    let queue = crate::work_queue::WorkQueue::new(pool.clone());
    let orchestrator = Arc::new(crate::orchestrator::Orchestrator::new(
        pool.clone(),
        events.clone(),
        queue.clone(),
    ));
    let calls = Arc::new(AtomicUsize::new(0));
    let manager = Arc::new(AcpRuntimeManager::new_with_adapters(vec![Arc::new(
        UnexpectedProvider(calls.clone()),
    )]));
    let fixture = Fixture {
        _root: root,
        pool: pool.clone(),
        executor: BackgroundExecutor::new(pool, queue.clone(), orchestrator, manager, events),
        queue,
        calls,
        run,
        stage,
        execution,
        execution_key: execution.to_string(),
        item,
        outputs: BTreeMap::from([("proposal_review_alpha".into(), "проверенная история".into())]),
        generation,
        inputs: task_inputs,
    };
    workflow_outputs::submit(&fixture.pool, &fixture.request())
        .await
        .unwrap();
    if accept {
        assert_eq!(
            workflow_outputs::commit(&fixture.pool, &fixture.request())
                .await
                .unwrap(),
            1
        );
    }
    let mut facts = AgentExecutionRuntimeFacts::defaults_for(execution, chrono::Utc::now());
    facts.valid_required_outputs = true;
    facts.output_settlement = AgentOutputSettlement::ValidOutputsFromCompletedExecution;
    agent_execution_runtime_facts::upsert(&fixture.pool, &facts)
        .await
        .unwrap();
    sqlx::query("UPDATE agent_executions SET status='completed',completed_at=? WHERE id=?")
        .bind(&now)
        .bind(execution.to_string())
        .execute(&fixture.pool)
        .await
        .unwrap();
    sqlx::query("UPDATE artifact_source_generation_claims SET claim_state='closed',closed_at=? WHERE agent_execution_id=?")
        .bind(&now).bind(execution.to_string()).execute(&fixture.pool).await.unwrap();
    fixture
}

#[tokio::test]
async fn review_storage_pre_accept_recovery_requires_exact_retry_basis() {
    let fixture = fixture_with_input(false,true).await;
    fixture.restore_running_unaccepted_attempt().await;
    let mut captured = work_items::find_by_id(&fixture.pool,&fixture.item).await.unwrap().unwrap();
    let mut before_pin:serde_json::Value=serde_json::from_str(&captured.payload_json).unwrap();
    for field in ["workflow_data_plane","workflow_output_generation","workflow_output_execution"] {
        before_pin.as_object_mut().unwrap().remove(field);
    }
    captured.payload_json=before_pin.to_string();
    let retry = fixture.executor.reconcile_processing_result(&captured,Some(fixture.execution),
        Err(anyhow::Error::new(db::review_storage::StorageError::Unavailable))).await.unwrap_err();
    assert!(is_transient_persistence_contention_error(&retry),
        "first native delivery is captured before pin adds the exact execution's binding");
    for mode in ["stale_delivery","changed_input_basis","replaced_claim","host_enabled"] {
        let mut stale=captured.clone();
        let mut payload:serde_json::Value=serde_json::from_str(&stale.payload_json).unwrap();
        match mode {
            "stale_delivery"=>stale.attempt_count-=1,
            "changed_input_basis"=>payload["task_inputs"]=serde_json::json!(["other_source"]),
            "replaced_claim"=>payload["p058_claimed"]["agent_execution_id"]=serde_json::json!(AgentExecutionId::new()),
            "host_enabled"=>payload["requires_xcode_host_execution"]=serde_json::json!(true),
            _=>unreachable!(),
        }
        stale.payload_json=payload.to_string();
        let held = fixture.executor.reconcile_processing_result(&stale,Some(fixture.execution),
            Err(anyhow::Error::new(db::review_storage::StorageError::Unavailable))).await.unwrap_err();
        assert!(held.is::<accepted_output_result::ProviderReconciliationRequired>(),"{mode}: {held:#}");
        assert!(!is_transient_persistence_contention_error(&held),"{mode}");
    }
}

#[tokio::test]
async fn review_storage_pre_accept_recovery_fences_unstaged_external_work_across_reclaim() {
    let mut fixture = fixture_with_storage(false, false, true).await;
    fixture.restore_running_unaccepted_attempt().await;
    sqlx::query("DELETE FROM workflow_output_submission_origins WHERE agent_execution_id=?")
        .bind(fixture.execution.to_string()).execute(&fixture.pool).await.unwrap();
    sqlx::query("DELETE FROM workflow_output_submissions WHERE agent_execution_id=?")
        .bind(fixture.execution.to_string()).execute(&fixture.pool).await.unwrap();
    sqlx::query("UPDATE work_items SET payload_json=json_set(payload_json,'$.worktree_write_enabled',json('true')) WHERE id=?")
        .bind(&fixture.item).execute(&fixture.pool).await.unwrap();
    fixture.executor.acp = Arc::new(AcpRuntimeManager::new_with_adapters(vec![Arc::new(
        ProviderWithQueuedSubmissionFailure {pool:fixture.pool.clone(),run:fixture.run,stage:fixture.stage.clone(),calls:fixture.calls.clone()},
    )]));
    fixture.requeue_after_projection_timeout().await;
    let outcome = fixture.executor.process_next_item().await;
    let item = work_items::find_by_id(&fixture.pool, &fixture.item).await.unwrap().unwrap();
    assert_eq!(fixture.calls.load(Ordering::SeqCst),1);
    assert_eq!(item.status, WorkItemStatus::Failed, "unaccepted external work needs a durable reconciliation fence: {outcome:?}, {:?}",item.last_error);
    let error = outcome.unwrap_err();
    assert!(error.to_string().contains("restore_requires_provider_reconciliation"));
    assert!(!is_transient_persistence_contention_error(&error));
    assert!(item.last_error.unwrap().contains("workflow_outputs.submit"));
    let drafts:i64=sqlx::query_scalar("SELECT COUNT(*) FROM workflow_output_submissions WHERE agent_execution_id=?")
        .bind(fixture.execution.to_string()).fetch_one(&fixture.pool).await.unwrap();
    assert_eq!(drafts,0);
    sqlx::query("UPDATE work_items SET started_at='2000-01-01T00:00:00Z',scheduled_at='2000-01-01T00:00:00Z' WHERE id=?")
        .bind(&fixture.item).execute(&fixture.pool).await.unwrap();
    assert_eq!(work_items::requeue_running_invoke_agent_on_startup(
        &fixture.pool, chrono::Utc::now(), "fixture_restart",
    ).await.unwrap(),0);
    assert!(claim_next_invoke_agent_with_start(&fixture.pool).await.unwrap().is_none(),"native restart/reclaim must not redispatch a failed reconciliation attempt");
    assert_eq!(fixture.calls.load(Ordering::SeqCst),1);
}

#[tokio::test]
async fn review_storage_pre_accept_recovery_preserves_original_intent() {
    let fixture = fixture_with_input(false, true).await;
    fixture.restore_running_unaccepted_attempt().await;
    let request = fixture.request();
    workflow_outputs::prepare(&fixture.pool, &request).await.unwrap();
    let original: (String, String, String) = sqlx::query_as(
        "SELECT candidate_id,request_hash,manifest_hash FROM review_storage_candidates WHERE run_id=? AND idempotency_key=? AND state='prepared'",
    ).bind(fixture.run.to_string()).bind(&fixture.item).fetch_one(&fixture.pool).await.unwrap();
    let sibling = BTreeMap::from([("independent_sibling".to_owned(), "later unrelated head".to_owned())]);
    assert_eq!(workflow_outputs::commit(&fixture.pool, &CommitOutputs {
        run_id:fixture.run, stage_execution_id:&fixture.stage, agent_execution_id:None,
        expected_generation:1, idempotency_key:"unrelated-sibling", inputs:&[], outputs:&sibling,
    }).await.unwrap(), 2);

    // The failed settlement left the provider's submission durable but unaccepted.
    // Native requeue retains this exact p058 claim and its frozen input binding.
    fixture.requeue_after_projection_timeout().await;
    let outcome = fixture.executor.process_next_item().await;
    assert!(outcome.is_ok(), "original durable intent must settle without another provider result: {outcome:?}");
    assert_eq!(fixture.calls.load(Ordering::SeqCst), 0);
    let item = work_items::find_by_id(&fixture.pool, &fixture.item).await.unwrap().unwrap();
    assert_eq!(item.status, WorkItemStatus::Completed, "{:?}", item.last_error);
    assert_eq!(claimed_agent_execution_id_from_invoke_item(&item), Some(fixture.execution));
    let accepted: (String, String, String) = sqlx::query_as(
        "SELECT c.candidate_id,c.request_hash,c.manifest_hash FROM review_storage_candidates c JOIN review_storage_acceptances a ON a.candidate_id=c.candidate_id WHERE c.run_id=? AND c.idempotency_key=? AND c.state='accepted' AND a.generation=3",
    ).bind(fixture.run.to_string()).bind(&fixture.item).fetch_one(&fixture.pool).await.unwrap();
    assert_eq!(accepted, original, "recovery must reuse the original prepared intent");
    let version = workflow_outputs::read_at(&fixture.pool, fixture.run, "proposal_review_alpha", 3).await.unwrap().unwrap();
    assert_eq!(version.agent_execution_id.as_deref(), Some(fixture.execution_key.as_str()));
    assert_eq!(version.content, "проверенная история");
    assert_eq!(version.base_generation, 1);
    assert_eq!(version.inputs, vec!["review_source".to_owned()]);
    let counts: (i64, i64, i64) = sqlx::query_as(
        "SELECT (SELECT COUNT(*) FROM agent_executions WHERE stage_execution_id=?), (SELECT COUNT(*) FROM review_storage_acceptances WHERE run_id=? AND generation=3), (SELECT COUNT(*) FROM work_items WHERE id=?)",
    ).bind(&fixture.stage).bind(fixture.run.to_string()).bind(format!("advance-after-invoke:{}",fixture.item)).fetch_one(&fixture.pool).await.unwrap();
    assert_eq!(counts, (1, 1, 1));
}

#[test]
fn review_storage_pre_accept_recovery_retryability_is_typed_and_bounded() {
    for error in [
        anyhow::Error::new(db::review_storage::StorageError::Unavailable).context("prepare original intent"),
        anyhow::Error::new(db::writer::QueuedTransactionDeadline::Admission { context:"review_storage.prepared" }),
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
    let pool = db::pool::create_pool("sqlite::memory:").await.unwrap();
    let writer = DbWriter::new(pool);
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
        let fixture = fixture_with_input(false, true).await;
        fixture.restore_running_unaccepted_attempt().await;
        match mode {
            "stale_claim" => {
                sqlx::query("UPDATE artifact_source_generation_claims SET claim_state='superseded' WHERE agent_execution_id=?")
                    .bind(fixture.execution.to_string()).execute(&fixture.pool).await.unwrap();
            }
            "replaced_claim" => {
                sqlx::query("UPDATE work_items SET payload_json=json_set(payload_json,'$.p058_claimed.agent_execution_id',?) WHERE id=?")
                    .bind(AgentExecutionId::new().to_string()).bind(&fixture.item).execute(&fixture.pool).await.unwrap();
            }
            "origin_basis" => {
                sqlx::query("UPDATE workflow_output_submission_origins SET task_payload_json=json_set(task_payload_json,'$.task_inputs',json('[]')) WHERE agent_execution_id=?")
                    .bind(fixture.execution.to_string()).execute(&fixture.pool).await.unwrap();
            }
            "input_changed" => {
                let changed = BTreeMap::from([("review_source".to_owned(),"newer source".to_owned())]);
                workflow_outputs::commit(&fixture.pool, &CommitOutputs {
                    run_id:fixture.run, stage_execution_id:&fixture.stage, agent_execution_id:None,
                    expected_generation:1, idempotency_key:"changed-input", inputs:&[], outputs:&changed,
                }).await.unwrap();
            }
            "body_corrupt" => {
                sqlx::query("UPDATE workflow_output_objects SET inline_body=zeroblob(size_bytes) WHERE sha256 IN (SELECT value FROM workflow_output_submissions,json_each(output_hashes_json) WHERE agent_execution_id=?)")
                    .bind(fixture.execution.to_string()).execute(&fixture.pool).await.unwrap();
            }
            "host_owned" => {
                sqlx::query("INSERT INTO host_interruption_epochs(id,kind,started_at,created_at) VALUES ('held','fixture','2026-12-10T00:00:00Z','2026-12-10T00:00:00Z')")
                    .execute(&fixture.pool).await.unwrap();
                sqlx::query("INSERT INTO host_interruption_affected_executions(epoch_id,agent_execution_id,stage_execution_id,action,created_at) VALUES ('held',?,?,'hold','2026-12-10T00:00:00Z')")
                    .bind(fixture.execution.to_string()).bind(&fixture.stage).execute(&fixture.pool).await.unwrap();
            }
            "write_enabled" => {
                sqlx::query("UPDATE work_items SET payload_json=json_set(payload_json,'$.worktree_write_enabled',json('true')) WHERE id=?")
                    .bind(&fixture.item).execute(&fixture.pool).await.unwrap();
            }
            "host_enabled" => {
                sqlx::query("UPDATE work_items SET payload_json=json_set(payload_json,'$.requires_xcode_host_execution',json('true')) WHERE id=?")
                    .bind(&fixture.item).execute(&fixture.pool).await.unwrap();
                assert!(crate::workflow_records::current_submission(
                    &fixture.pool, fixture.run, &fixture.stage, &fixture.item,
                    &fixture.execution_key, fixture.generation,
                ).await.is_err(), "host-enabled invocation must not adopt a durable current draft");
            }
            "partial_draft" => {
                sqlx::query("UPDATE work_items SET payload_json=json_insert(payload_json,'$.task_outputs[#]','proposal_review_beta','$.declared_outputs[#]',json('{\"output_name\":\"proposal_review_beta\",\"target_path\":\"proposal_review_beta\",\"companion_output_name\":null,\"companion_path\":null,\"schema\":null}')) WHERE id=?")
                    .bind(&fixture.item).execute(&fixture.pool).await.unwrap();
                sqlx::query("UPDATE workflow_output_submission_origins SET task_payload_json=json_insert(task_payload_json,'$.task_outputs[#]','proposal_review_beta','$.declared_outputs[#]',json('{\"output_name\":\"proposal_review_beta\",\"companion_output_name\":null}')) WHERE agent_execution_id=?")
                    .bind(fixture.execution.to_string()).execute(&fixture.pool).await.unwrap();
            }
            _ => unreachable!(),
        }
        let item = work_items::find_by_id(&fixture.pool, &fixture.item).await.unwrap().unwrap();
        let result = fixture.executor.process_item(item).await;
        assert!(result.is_err(), "{mode} must not settle or fall through to provider dispatch");
        assert_eq!(fixture.calls.load(Ordering::SeqCst), 0, "{mode}");
        let accepted: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM workflow_output_generations WHERE run_id=? AND agent_execution_id=?")
            .bind(fixture.run.to_string()).bind(fixture.execution.to_string()).fetch_one(&fixture.pool).await.unwrap();
        assert_eq!(accepted, 0, "{mode}");
    }
}

#[tokio::test]
async fn review_storage_post_accept_recovery_preserves_outcome_before_error_classification() {
    for mode in [
        "accepted",
        "unaccepted",
        "replaced_delivery",
        "missing_captured_claim",
        "completion_write_unavailable",
    ] {
        let fixture = fixture(mode != "unaccepted").await;
        let mut captured = work_items::find_by_id(&fixture.pool, &fixture.item)
            .await
            .unwrap()
            .unwrap();
        let original_receipt: Option<String> = sqlx::query_scalar(
            "SELECT receipt_json FROM review_storage_acceptances WHERE run_id=? AND generation=1",
        )
        .bind(fixture.run.to_string())
        .fetch_optional(&fixture.pool)
        .await
        .unwrap();
        if mode == "replaced_delivery" {
            sqlx::query("UPDATE work_items SET payload_json=json_set(payload_json,'$.p058_claimed.agent_execution_id',?) WHERE id=?")
                .bind(AgentExecutionId::new().to_string()).bind(&fixture.item)
                .execute(&fixture.pool).await.unwrap();
        } else if mode == "missing_captured_claim" {
            let mut payload: serde_json::Value =
                serde_json::from_str(&captured.payload_json).unwrap();
            payload.as_object_mut().unwrap().remove("p058_claimed");
            captured.payload_json = payload.to_string();
        } else if mode == "completion_write_unavailable" {
            sqlx::query("CREATE TRIGGER fixture_completion_unavailable BEFORE UPDATE OF status ON work_items WHEN NEW.kind='invoke_agent' AND NEW.status='completed' BEGIN SELECT RAISE(ABORT,'fixture queue completion unavailable'); END")
                .execute(&fixture.pool).await.unwrap();
        }
        let expected = claimed_agent_execution_id_from_invoke_item(&captured);
        let error=anyhow::anyhow!("fixture unclassified error after accepted publication");
        assert!(
            !is_transient_persistence_contention_error(&error),
            "this regression must bypass the transient-error classifier"
        );
        let outcome = fixture
            .executor
            .reconcile_accepted_processing_result(&fixture.item, expected, Err(error))
            .await;
        if mode == "completion_write_unavailable" {
            let error = outcome.unwrap_err();
            assert!(error.is::<accepted_output_result::AcceptedOutputCompletionPending>());
            let item = work_items::find_by_id(&fixture.pool, &fixture.item)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(
                item.status,
                WorkItemStatus::Running,
                "failed bookkeeping must retain accepted ownership for terminal recovery"
            );
            assert!(work_items::find_by_id(
                &fixture.pool,
                &format!("advance-after-invoke:{}", fixture.item)
            )
            .await
            .unwrap()
            .is_none());
            sqlx::query("DROP TRIGGER fixture_completion_unavailable")
                .execute(&fixture.pool)
                .await
                .unwrap();
            assert_eq!(
                fixture
                    .executor
                    .recover_terminal_invoke_work_items_once("fixture_completion_available")
                    .await
                    .unwrap(),
                1
            );
            let item = work_items::find_by_id(&fixture.pool, &fixture.item)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(item.status, WorkItemStatus::Completed);
            let advances: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM work_items WHERE id=?")
                .bind(format!("advance-after-invoke:{}", fixture.item))
                .fetch_one(&fixture.pool)
                .await
                .unwrap();
            assert_eq!(advances, 1);
        } else if mode == "accepted" {
            // These are the existing caller branches after the shared result
            // boundary. A missing reconciliation would mark accepted work failed.
            if let Err(error) = outcome {
                fixture
                    .queue
                    .fail_attempt(&fixture.item, &error.to_string(), expected)
                    .await
                    .unwrap();
            } else {
                fixture
                    .queue
                    .complete_attempt(&fixture.item, expected)
                    .await
                    .unwrap();
            }
            let item = work_items::find_by_id(&fixture.pool, &fixture.item)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(
                item.status,
                WorkItemStatus::Completed,
                "an unclassified post-commit error must preserve the accepted terminal result"
            );
            let advance = work_items::find_by_id(
                &fixture.pool,
                &format!("advance-after-invoke:{}", fixture.item),
            )
            .await
            .unwrap()
            .unwrap();
            let payload: serde_json::Value = serde_json::from_str(&advance.payload_json).unwrap();
            assert_eq!(payload["reason"], "invoke_agent_completed");
            let advances: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM work_items WHERE id=?")
                .bind(format!("advance-after-invoke:{}", fixture.item))
                .fetch_one(&fixture.pool)
                .await
                .unwrap();
            assert_eq!(advances, 1);
        } else {
            assert!(outcome.is_err(), "{mode} must preserve the original error");
            let item = work_items::find_by_id(&fixture.pool, &fixture.item)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(item.status, WorkItemStatus::Running, "{mode}");
            assert!(work_items::find_by_id(
                &fixture.pool,
                &format!("advance-after-invoke:{}", fixture.item)
            )
            .await
            .unwrap()
            .is_none());
        }
        assert_eq!(fixture.calls.load(Ordering::SeqCst), 0);
        let receipt: Option<String> = sqlx::query_scalar(
            "SELECT receipt_json FROM review_storage_acceptances WHERE run_id=? AND generation=1",
        )
        .bind(fixture.run.to_string())
        .fetch_optional(&fixture.pool)
        .await
        .unwrap();
        assert_eq!(receipt, original_receipt);
        let generations: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM workflow_output_generations WHERE run_id=?")
                .bind(fixture.run.to_string())
                .fetch_one(&fixture.pool)
                .await
                .unwrap();
        assert_eq!(generations, if mode == "unaccepted" { 0 } else { 1 });
        let executions: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM agent_executions WHERE stage_execution_id=?")
                .bind(&fixture.stage)
                .fetch_one(&fixture.pool)
                .await
                .unwrap();
        assert_eq!(
            executions, 1,
            "{mode} must retain the original execution identity"
        );
    }
}

#[tokio::test]
async fn review_storage_post_accept_recovery_after_projection_timeout() {
    let fixture = fixture(true).await;
    let original_receipt: String = sqlx::query_scalar(
        "SELECT receipt_json FROM review_storage_acceptances WHERE run_id=? AND generation=1",
    )
    .bind(fixture.run.to_string())
    .fetch_one(&fixture.pool)
    .await
    .unwrap();
    let sibling = BTreeMap::from([(
        "proposal_review_beta".into(),
        "later independent acceptance".into(),
    )]);
    assert_eq!(
        workflow_outputs::commit(
            &fixture.pool,
            &CommitOutputs {
                run_id: fixture.run,
                stage_execution_id: &fixture.stage,
                agent_execution_id: None,
                expected_generation: 0,
                idempotency_key: "later-sibling",
                inputs: &[],
                outputs: &sibling,
            }
        )
        .await
        .unwrap(),
        2
    );
    fixture.requeue_after_projection_timeout().await;
    fixture.executor.process_next_item().await.expect(
        "an accepted terminal attempt must reconcile without re-entering active-task recovery",
    );
    assert_eq!(fixture.calls.load(Ordering::SeqCst), 0);
    let item = work_items::find_by_id(&fixture.pool, &fixture.item)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        item.status,
        WorkItemStatus::Completed,
        "post-accept requeue lost the terminal result: {:?}",
        item.last_error
    );
    assert_eq!(
        workflow_outputs::current_generation(&fixture.pool, fixture.run)
            .await
            .unwrap(),
        2
    );
    assert_eq!(
        workflow_outputs::commit(&fixture.pool, &fixture.request())
            .await
            .unwrap(),
        1
    );
    let receipt: String = sqlx::query_scalar(
        "SELECT receipt_json FROM review_storage_acceptances WHERE run_id=? AND generation=1",
    )
    .bind(fixture.run.to_string())
    .fetch_one(&fixture.pool)
    .await
    .unwrap();
    assert_eq!(receipt, original_receipt);
    let advances: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM work_items WHERE id=?")
        .bind(format!("advance-after-invoke:{}", fixture.item))
        .fetch_one(&fixture.pool)
        .await
        .unwrap();
    assert_eq!(advances, 1);
    let executions: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM agent_executions WHERE stage_execution_id=?")
            .bind(&fixture.stage)
            .fetch_one(&fixture.pool)
            .await
            .unwrap();
    assert_eq!(executions, 1);
}

#[tokio::test]
async fn review_storage_post_accept_recovery_is_noop_after_terminal_sweep_wins() {
    let fixture = fixture(true).await;
    let claimed = work_items::find_by_id(&fixture.pool, &fixture.item)
        .await
        .unwrap()
        .unwrap();
    fixture
        .queue
        .complete_attempt(&fixture.item, Some(fixture.execution))
        .await
        .unwrap();
    let before:(i64,String,String)=sqlx::query_as("SELECT valid_required_outputs,output_settlement,updated_at FROM agent_execution_runtime_facts WHERE agent_execution_id=?")
        .bind(fixture.execution.to_string()).fetch_one(&fixture.pool).await.unwrap();
    fixture.executor.process_item(claimed).await.expect(
        "a worker whose accepted attempt was already completed must be an idempotent no-op",
    );
    assert_eq!(fixture.calls.load(Ordering::SeqCst), 0);
    let after:(i64,String,String)=sqlx::query_as("SELECT valid_required_outputs,output_settlement,updated_at FROM agent_execution_runtime_facts WHERE agent_execution_id=?")
        .bind(fixture.execution.to_string()).fetch_one(&fixture.pool).await.unwrap();
    assert_eq!(
        before, after,
        "a stale worker must not overwrite accepted runtime facts"
    );
    let item = work_items::find_by_id(&fixture.pool, &fixture.item)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(item.status, WorkItemStatus::Completed);
    assert_eq!(
        workflow_outputs::current_generation(&fixture.pool, fixture.run)
            .await
            .unwrap(),
        1
    );
    let advances: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM work_items WHERE id=?")
        .bind(format!("advance-after-invoke:{}", fixture.item))
        .fetch_one(&fixture.pool)
        .await
        .unwrap();
    assert_eq!(advances, 1);
}

#[tokio::test]
async fn review_storage_post_accept_recovery_rejects_unaccepted_terminal_facts() {
    let fixture = fixture(false).await;
    fixture.requeue_after_projection_timeout().await;
    let error = fixture.executor.process_next_item().await.unwrap_err();
    assert!(error.to_string().contains("out of scope"));
    assert_eq!(fixture.calls.load(Ordering::SeqCst), 0);
    let item = work_items::find_by_id(&fixture.pool, &fixture.item)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(item.status, WorkItemStatus::Failed);
    assert_eq!(
        workflow_outputs::current_generation(&fixture.pool, fixture.run)
            .await
            .unwrap(),
        0
    );
    let advance = work_items::find_by_id(
        &fixture.pool,
        &format!("advance-after-invoke:{}", fixture.item),
    )
    .await
    .unwrap()
    .unwrap();
    let payload: serde_json::Value = serde_json::from_str(&advance.payload_json).unwrap();
    assert_eq!(payload["reason"], "invoke_agent_failed");
}

#[tokio::test]
async fn review_storage_post_accept_recovery_rejects_replaced_attempt_and_changed_source() {
    for changed in [
        "stale_expected",
        "replaced_claim",
        "source_hash",
        "input_basis",
        "superseded_claim",
    ] {
        let fixture = fixture(true).await;
        match changed {
            "replaced_claim" => {
                sqlx::query("UPDATE work_items SET payload_json=json_set(payload_json,'$.p058_claimed.agent_execution_id',?) WHERE id=?")
                    .bind(AgentExecutionId::new().to_string()).bind(&fixture.item).execute(&fixture.pool).await.unwrap();
            }
            "source_hash" => {
                sqlx::query("UPDATE review_storage_candidates SET manifest_json=json_set(manifest_json,'$.outputs.proposal_review_alpha.sha256',?) WHERE run_id=?")
                    .bind("f".repeat(64)).bind(fixture.run.to_string()).execute(&fixture.pool).await.unwrap();
            }
            "input_basis" => {
                sqlx::query("UPDATE work_items SET payload_json=json_set(payload_json,'$.task_inputs',json('[\"foreign\"]')) WHERE id=?")
                    .bind(&fixture.item).execute(&fixture.pool).await.unwrap();
            }
            "superseded_claim" => {
                sqlx::query("UPDATE artifact_source_generation_claims SET superseded_by_agent_execution_id=? WHERE agent_execution_id=?")
                    .bind(AgentExecutionId::new().to_string()).bind(fixture.execution.to_string()).execute(&fixture.pool).await.unwrap();
            }
            _ => {}
        }
        let expected = if changed == "stale_expected" {
            AgentExecutionId::new()
        } else {
            fixture.execution
        };
        assert!(
            db::repos::work_items::complete_accepted_workflow_output_attempt(
                &fixture.pool,
                &fixture.item,
                expected,
                &fixture.queue.invoke_agent_capacity_config(),
            )
            .await
            .unwrap()
            .is_none(),
            "{changed} must not authorize completion"
        );
        let item = work_items::find_by_id(&fixture.pool, &fixture.item)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(item.status, WorkItemStatus::Running, "{changed}");
        assert!(
            work_items::find_by_id(
                &fixture.pool,
                &format!("advance-after-invoke:{}", fixture.item)
            )
            .await
            .unwrap()
            .is_none(),
            "{changed}"
        );
        assert_eq!(
            workflow_outputs::current_generation(&fixture.pool, fixture.run)
                .await
                .unwrap(),
            1
        );
        assert_eq!(fixture.calls.load(Ordering::SeqCst), 0);
    }
}
