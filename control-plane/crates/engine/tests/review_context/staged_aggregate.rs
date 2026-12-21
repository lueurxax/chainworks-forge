use super::*;
use acp::adapters::AcpAdapter;
use std::collections::BTreeMap;

struct InterruptedAggregate {
    provider: Provider,
    staged: Arc<tokio::sync::Notify>,
    body: Arc<Mutex<Option<String>>>,
}

#[async_trait]
impl AcpAdapter for InterruptedAggregate {
    fn provider_name(&self) -> &str {
        "claude"
    }

    async fn execute(&self, req: ExecutionRequest) -> Result<ExecutionResult> {
        let mut result = self.provider.execute(req.clone()).await?;
        if req
            .prompt
            .lines()
            .any(|line| line.starts_with("## Task: dynamic_review_"))
        {
            for part in &mut result.discovered_artifacts {
                let mut review: Value = serde_json::from_slice(&part.content)?;
                review["issues"][0]["issue_id"] = json!(format!("{}-issue", req.agent_id));
                part.content = serde_json::to_vec(&review)?;
            }
        }
        if !req
            .prompt
            .lines()
            .any(|line| line == "## Task: aggregate_proposal_reviews")
        {
            return Ok(result);
        }
        let mut outputs = BTreeMap::new();
        for part in result.discovered_artifacts {
            let mut body = String::from_utf8(part.content)?;
            if part.name == "score_lift_backlog" {
                let mut backlog: Value = serde_json::from_str(&body)?;
                for item in backlog["items"].as_array_mut().unwrap() {
                    for link in item["source_issue_ids"].as_array_mut().unwrap() {
                        *link = link["issue_id"].clone();
                    }
                    for key in ["required", "owner_class", "status", "status_basis"] {
                        item.as_object_mut().unwrap().remove(key);
                    }
                }
                body = serde_json::to_string_pretty(&backlog)?;
                *self.body.lock().unwrap() = Some(body.clone());
            }
            outputs.insert(part.name, body);
        }
        let execution = req
            .agent_execution_id
            .context("missing execution")?
            .to_string();
        let generation: i64 = sqlx::query_scalar("SELECT forge.field(payload_json,'$.workflow_output_generation')::bigint FROM work_items WHERE run_id=$1 AND forge.field(payload_json,'$.workflow_output_execution')=$2")
            .bind(req.run_id.to_string()).bind(&execution).fetch_one(&self.provider.pool).await?;
        let inputs = req
            .input_manifest
            .as_ref()
            .and_then(|m| m.workflow_records())
            .unwrap()
            .iter()
            .map(|r| r.name.clone())
            .collect::<Vec<_>>();
        workflow_outputs::submit(
            &self.provider.pool,
            &workflow_outputs::CommitOutputs {
                run_id: req.run_id,
                stage_execution_id: req.stage_execution_id.as_deref().unwrap(),
                agent_execution_id: Some(&execution),
                expected_generation: generation,
                idempotency_key: "old-aggregate",
                inputs: &inputs,
                outputs: &outputs,
            },
        )
        .await?;
        self.staged.notify_one();
        std::future::pending().await
    }
}

fn executor(
    pool: &sqlx::PgPool,
    adapter: Arc<dyn AcpAdapter>,
) -> (Arc<Orchestrator>, BackgroundExecutor) {
    let events = engine::event_bus::new_bus(64);
    let queue = WorkQueue::new(pool.clone());
    let orchestrator = Arc::new(Orchestrator::new(
        pool.clone(),
        events.clone(),
        queue.clone(),
    ));
    let runtime = Arc::new(acp::AcpRuntimeManager::new_with_adapters(vec![adapter]));
    (
        orchestrator.clone(),
        BackgroundExecutor::new(pool.clone(), queue, orchestrator, runtime, events),
    )
}

#[tokio::test]
async fn review_context_restart_accepts_original_staged_aggregate_under_its_frozen_schema(
) -> Result<()> {
    let FrozenRun {
        pool,
        run_id,
        database_url,
        _dir,
    } = frozen_run("versioned_api", false).await?;
    let run = runs::find_by_id(&pool, run_id).await?.unwrap();
    let mut snapshot: Value = serde_json::from_str(run.workflow_snapshot_json.as_deref().unwrap())?;
    snapshot["workflow"]
        .as_object_mut()
        .unwrap()
        .remove("review_obligation_schema_version");
    let snapshot = snapshot.to_string();
    let catalog = run.catalog_snapshot_json.unwrap();
    let mut old_catalog: Value = serde_json::from_str(&catalog)?;
    for agent in old_catalog["agents"].as_array_mut().unwrap() {
        if let Some(prompt) = agent["prompt"].as_str() {
            if let Some((before, after)) =
                prompt.split_once(" Each backlog item must state required")
            {
                agent["prompt"] = json!(format!(
                    "{before}{}",
                    after.split_once('\n').map_or("", |(_, rest)| rest)
                ));
            }
        }
    }
    let old_catalog = old_catalog.to_string();
    sqlx::query("UPDATE runs SET workflow_snapshot_json=$1,workflow_snapshot_hash=$2,catalog_snapshot_json=$3,catalog_snapshot_hash=$4 WHERE id=$5")
        .bind(&snapshot).bind(db::evidence_spool::sha256_hex(snapshot.as_bytes()))
        .bind(&old_catalog).bind(db::evidence_spool::sha256_hex(old_catalog.as_bytes())).bind(run_id.to_string()).execute(&pool).await?;
    let state = Arc::new(Mutex::new(FlowState::default()));
    let staged = Arc::new(tokio::sync::Notify::new());
    let body = Arc::new(Mutex::new(None));
    let interrupted = Arc::new(InterruptedAggregate {
        provider: Provider {
            pool: pool.clone(),
            state: state.clone(),
            repair_aggregate: false,
        },
        staged: staged.clone(),
        body: body.clone(),
    });
    let (orchestrator, worker) = executor(&pool, interrupted);
    let mut task = tokio::spawn(async move {
        loop {
            if !Box::pin(worker.process_next_item()).await? {
                orchestrator.advance_run(run_id).await?;
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        }
        #[allow(unreachable_code)]
        Ok::<(), anyhow::Error>(())
    });
    tokio::select! {
        result = &mut task => anyhow::bail!("executor ended before old-format candidate was staged: {result:?}"),
        result = tokio::time::timeout(std::time::Duration::from_secs(60),staged.notified()) => {result?;}
    }
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    pool.close().await;
    let pool = crate::pg_fixture::open(&database_url).await?;
    db::writer::register_shared_writer(&pool, Arc::new(db::writer::DbWriter::new(pool.clone())))
        .await?;
    let (orchestrator, worker) = executor(
        &pool,
        Arc::new(Provider {
            pool: pool.clone(),
            state: state.clone(),
            repair_aggregate: false,
        }),
    );
    let recovery = engine::recovery::RecoveryService::new(
        pool.clone(), WorkQueue::new(pool.clone()), engine::event_bus::new_bus(64),
    );
    // Preserve the original restart observation. Always join its actual jobs
    // before returning its error or resuming its original assertion panic.
    let mut observation_future = Box::pin(async {
        Box::pin(recovery.run_startup_repair()).await?;
    for _ in 0..30 {
        sqlx::query("UPDATE work_items SET scheduled_at='2025-01-01T00:00:00Z' WHERE run_id=$1 AND status='pending'").bind(run_id.to_string()).execute(&pool).await?;
        if !Box::pin(worker.process_next_item()).await? {
            orchestrator.advance_run(run_id).await?;
        }
        let head = workflow_outputs::current_generation(&pool, run_id).await?;
        if let Some(record) =
            workflow_outputs::read_at(&pool, run_id, "score_lift_backlog", head).await?
        {
            assert_eq!(record.content, *body.lock().unwrap().as_ref().unwrap());
            assert_eq!(
                record.sha256,
                db::evidence_spool::sha256_hex(record.content.as_bytes())
            );
            let view = db::repos::review_context::readback(&pool, run_id).await?;
            let items = &view.passes.last().unwrap().scope_plan.items;
            assert_eq!(items.len(), 3);
            assert!(items.iter().all(|i| i.obligation.is_none()));
            assert_eq!(state.lock().unwrap().aggregates, 1);
            return Ok(());
        }
        let run = runs::find_by_id(&pool, run_id).await?.unwrap();
        anyhow::ensure!(
            run.status != RunStatus::Blocked,
            "historical staged aggregate blocked: {:?}",
            stages::list_by_run(&pool, run_id).await?
        );
    }
    anyhow::bail!("historical staged backlog never settled")
    });
    let observation = std::future::poll_fn(|cx| {
        match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            std::future::Future::poll(observation_future.as_mut(), cx)
        })) {
            Ok(std::task::Poll::Pending) => std::task::Poll::Pending,
            Ok(std::task::Poll::Ready(result)) => std::task::Poll::Ready(Ok(result)),
            Err(panic) => std::task::Poll::Ready(Err(panic)),
        }
    }).await;
    // Release the completed/panicked future before joining its actual jobs.
    drop(observation_future);
    let drained = recovery.drain_startup_read_projections().await;
    match observation {
        Err(panic) => std::panic::resume_unwind(panic),
        Ok(result) => { result?; drained?; Ok(()) }
    }

}
