//! Tool-free research transport used to measure the real versioned executor.
//! Model responses cross a private per-arm rendezvous; the real executor owns
//! the grants, send fence, amendment, validation and terminal transaction.
use super::*;
use anyhow::ensure;
use std::time::Instant;

struct ExperimentAdapter {
    seed: BTreeMap<String, String>,
    wire: PathBuf,
    input_sha256: BTreeMap<String, String>,
    calls: AtomicUsize,
}

#[async_trait::async_trait]
impl acp::adapters::AcpAdapter for ExperimentAdapter {
    fn provider_name(&self) -> &str {
        "fixture"
    }
    fn is_in_process_fixture(&self) -> bool {
        true
    }

    async fn execute(&self, request: ExecutionRequest) -> Result<ExecutionResult> {
        let sequence = self.calls.fetch_add(1, Ordering::SeqCst);
        let execution = request.agent_execution_id.context("missing execution")?;
        let mut result = ExecutionResult::from_durable_submission(execution);
        let started = chrono::Utc::now();
        let records = request
            .input_manifest
            .as_ref()
            .and_then(|manifest| manifest.workflow_records())
            .context("missing pinned request records")?;
        let inputs_seen: BTreeMap<_, _> = records
            .iter()
            .filter(|record| !record.name.starts_with("retained_draft/"))
            .map(|record| (record.name.clone(), record.sha256.clone()))
            .collect();
        ensure!(
            inputs_seen == self.input_sha256,
            "native provider readset differs from frozen source"
        );
        let values = if sequence == 0 {
            self.seed.clone()
        } else {
            ensure!(
                sequence <= 2 && request.prompt.contains("AMENDMENT_RESPONSE_TEMPLATE\n"),
                "unexpected or over-budget provider retry"
            );
            let send = self.wire.join(format!("send-{sequence}.json"));
            ensure!(!send.exists(), "preserve an earlier send; never resend");
            engine::parity_control::write_atomic_json(
                &send,
                &json!({
                    "prompt": request.prompt, "engine_send_utc": started,
                    "inputs": records.iter().map(|record|
                        json!({"name":record.name,"content":record.content,"sha256":record.sha256})
                    ).collect::<Vec<_>>(),
                }),
            )?;
            let response = self.wire.join(format!("response-{sequence}.json"));
            let body = tokio::time::timeout(Duration::from_secs(1550), async {
                loop {
                    match tokio::fs::read(&response).await {
                        Ok(data) => break Ok(data),
                        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                            tokio::time::sleep(Duration::from_millis(25)).await
                        }
                        Err(error) => break Err(error),
                    }
                }
            })
            .await
            .context("external provider response outcome unknown")??;
            let response: Value = serde_json::from_slice(&body)?;
            ensure!(
                response["outcome"] != "unknown",
                "external provider response outcome unknown"
            );
            if let Some(amendment) = response.get("amendment") {
                BTreeMap::from([(
                    "proposal_draft_amendment".into(),
                    serde_json::to_string(amendment)?,
                )])
            } else {
                BTreeMap::new()
            }
        };
        result.discovered_artifacts = values
            .into_iter()
            .map(|(name, body)| acp::DiscoveredArtifact {
                name,
                content: body.into_bytes(),
                source_path: None,
                source_kind: acp::DiscoveredArtifactSourceKind::ProviderEnvelope,
            })
            .collect();
        engine::parity_control::write_atomic_json(
            &self.wire.join(format!("fixture-return-{sequence}.json")),
            &json!({"engine_adapter_begin_utc":started,"engine_adapter_return_utc":chrono::Utc::now()}),
        )?;
        Ok(result)
    }
}

async fn execute_arm(request: &Value, wire: &Path) -> Result<Value> {
    let setup = Instant::now();
    let targeted = request["targeted"]
        .as_bool()
        .context("missing targeted flag")?;
    let inputs: BTreeMap<String, String> = serde_json::from_value(request["task_inputs"].clone())?;
    let seed: BTreeMap<String, String> =
        serde_json::from_value(request["candidate_outputs"].clone())?;
    ensure!(
        seed.len() == OUTPUTS.len() && OUTPUTS.iter().all(|name| seed.contains_key(*name)),
        "bridge requires one candidate for each declared proposal output"
    );
    let directory = tempfile::Builder::new()
        .prefix("native-")
        .keep(true)
        .tempdir_in(wire)?;
    let h =
        Harness::new_with_directory(directory, REFINE, "fixture", 9, false, 1, targeted).await?;
    ensure!(
        h.task.inputs.len() == inputs.len()
            && h.task.inputs.iter().all(|name| inputs.contains_key(name)),
        "fixture input names differ from frozen task: {:?}",
        h.task.inputs
    );
    let fixtures: BTreeMap<String, String> =
        serde_json::from_value(request["rollout_fixtures"].clone())?;
    let fixture_root = Path::new(h.database_url.trim_start_matches("sqlite://"))
        .parent()
        .context("missing isolated fixture workspace")?;
    for (name, body) in fixtures {
        let path = Path::new(&name);
        ensure!(
            path.starts_with("docs/evidence/rollout-contract")
                && path
                    .components()
                    .all(|part| matches!(part, std::path::Component::Normal(_))),
            "rollout fixture must stay inside the isolated workspace"
        );
        let target = fixture_root.join(path);
        std::fs::create_dir_all(target.parent().context("fixture path must have a parent")?)?;
        std::fs::write(target, body)?;
    }
    let input_generation = outputs::commit(
        &h.pool,
        &CommitOutputs {
            run_id: h.run,
            stage_execution_id: &h.stage.to_string(),
            agent_execution_id: None,
            expected_generation: 1,
            idempotency_key: "p114-matched-frozen-archive-inputs",
            inputs: &[],
            outputs: &inputs,
        },
    )
    .await?;
    let input_sha256: BTreeMap<_, _> = inputs
        .iter()
        .map(|(name, body)| {
            (
                name.clone(),
                db::evidence_spool::sha256_hex(body.as_bytes()),
            )
        })
        .collect();
    let adapter = Arc::new(ExperimentAdapter {
        seed,
        wire: wire.to_owned(),
        input_sha256: input_sha256.clone(),
        calls: AtomicUsize::new(0),
    });
    let events = event_bus::new_bus(64);
    let queue = WorkQueue::new(h.pool.clone());
    let orchestrator = Arc::new(Orchestrator::new(
        h.pool.clone(),
        events.clone(),
        queue.clone(),
    ));
    let manager = Arc::new(AcpRuntimeManager::new_with_adapters(vec![adapter.clone()]));
    let executor = BackgroundExecutor::new(h.pool.clone(), queue, orchestrator, manager, events);
    let setup_seconds = setup.elapsed().as_secs_f64();
    let execution_started_at = chrono::Utc::now();
    let execution = Instant::now();
    let processed = Box::pin(executor.process_next_item()).await;
    let execution_seconds = execution.elapsed().as_secs_f64();
    ensure!(
        !matches!(processed, Ok(false)),
        "no native queue item was processed"
    );
    let read = Instant::now();
    let (work_status, work_error): (String, Option<String>) =
        sqlx::query_as("SELECT status,last_error FROM work_items WHERE id=$1")
            .bind(&h.invoke_id)
            .fetch_one(&h.pool)
            .await?;
    let (owner, execution_status): (String, String) =
        sqlx::query_as("SELECT id,status FROM agent_executions WHERE stage_execution_id=$1 ORDER BY started_at DESC LIMIT 1")
            .bind(h.stage.to_string()).fetch_one(&h.pool).await?;
    let runtime: Option<(String, bool)> = sqlx::query_as(
        "SELECT output_settlement,valid_required_outputs FROM agent_execution_runtime_facts WHERE agent_execution_id=$1"
    ).bind(&owner).fetch_optional(&h.pool).await?;
    let generation = outputs::current_generation(&h.pool, h.run).await?;
    let failure_record: Option<String> = sqlx::query_scalar(
        "SELECT record_json FROM validation_failure_records WHERE agent_execution_id=$1 ORDER BY timestamp DESC LIMIT 1"
    ).bind(&owner).fetch_optional(&h.pool).await?;
    if let Err(failure) = &processed {
        ensure!(
            generation == input_generation
                && work_status == "failed"
                && failure_record.is_some()
                && runtime.as_ref().is_some_and(|r| !r.1),
            "native executor invocation failed before a classified rejection: {failure:#}"
        );
    }
    let failure_record = failure_record
        .map(|record| serde_json::from_str::<Value>(&record))
        .transpose()?;

    let publication = if generation == input_generation {
        Value::Null
    } else {
        ensure!(
            generation == input_generation + 1,
            "unexpected accepted generation count"
        );
        ensure!(
            work_status == "completed" && runtime.as_ref().is_some_and(|r| r.1),
            "durable generation lacks completed work and valid output settlement"
        );
        let (created_at, producer): (String, String) = sqlx::query_as(
            "SELECT created_at,agent_execution_id FROM workflow_output_generations WHERE run_id=$1 AND generation=$2"
        ).bind(h.run.to_string()).bind(generation).fetch_one(&h.pool).await?;
        ensure!(owner == producer, "accepted generation has wrong producer");
        let indexed = db::repos::artifacts::list_by_agent_execution(&h.pool, &owner).await?;
        let mut accepted = BTreeMap::new();
        for name in OUTPUTS {
            let uri = format!(
                "chainworks://runs/{}/workflow-outputs/{generation}/{name}",
                h.run
            );
            let record = outputs::read_artifact_uri(&h.pool, h.run, &uri).await?;
            let row = indexed
                .iter()
                .find(|row| row.file_path == uri && row.name == name)
                .context("accepted output is missing from native artifact index")?;
            ensure!(
                row.checksum_sha256.as_deref() == Some(&record.sha256)
                    && record.sha256 == db::evidence_spool::sha256_hex(record.content.as_bytes()),
                "index and accepted output hashes diverge"
            );
            accepted.insert(
                name,
                json!({
                    "sha256":record.sha256,"body":record.content,"uri":uri,
                    "artifact_id":row.id,"generation":record.generation,
                }),
            );
        }
        json!({"generation":generation,"producer_execution_id":producer,"created_at":created_at,"outputs":accepted})
    };
    let checks: Vec<(String, String, String)> =
        sqlx::query_as("SELECT draft_revision_id,created_at,checks_json FROM workflow_proposal_draft_checks WHERE run_id=$1 ORDER BY created_at,checks_hash")
            .bind(h.run.to_string()).fetch_all(&h.pool).await?;
    let checks: Vec<Value> = checks
        .into_iter()
        .map(|(revision, created_at, checks)| {
            serde_json::from_str::<Value>(&checks)
                .map(|checks| json!({"revision":revision,"created_at":created_at,"checks":checks}))
        })
        .collect::<serde_json::Result<_>>()?;
    let draft = drafts::summary(&h.pool, h.run).await?;
    let tip: Option<String> = sqlx::query_scalar(
        "SELECT tip_revision_id FROM workflow_proposal_draft_heads WHERE run_id=$1",
    )
    .bind(h.run.to_string())
    .fetch_optional(&h.pool)
    .await?;
    let private_tip = match tip {
        Some(id) => drafts::read_revision(&h.pool, h.run, &id).await?,
        None => None,
    };
    let amendment_receipts: Vec<(String, String)> = sqlx::query_as(
        "SELECT receipt_json,created_at FROM workflow_proposal_draft_receipts WHERE run_id=$1 ORDER BY created_at"
    ).bind(h.run.to_string()).fetch_all(&h.pool).await?;
    let amendment_receipts: Vec<Value> = amendment_receipts
        .into_iter()
        .map(|(body, created_at)| {
            serde_json::from_str::<Value>(&body)
                .map(|receipt| json!({"created_at":created_at,"receipt":receipt}))
        })
        .collect::<serde_json::Result<_>>()?;
    let work_completion_utc: Option<String> =
        sqlx::query_scalar("SELECT completed_at FROM work_items WHERE id=$1")
            .bind(&h.invoke_id)
            .fetch_one(&h.pool)
            .await?;
    Ok(json!({
        "fixture_scope":"real BackgroundExecutor versioned_api pipeline; local model traffic via private test adapter and experiment runner",
        "run_id":h.run, "stage_execution_id":h.stage, "agent_execution_id":owner,
        "work_item_id":h.invoke_id,"input_generation":input_generation,"input_sha256":input_sha256,
        "work_status":work_status,"work_error":work_error,"execution_status":execution_status,
        "runtime_facts":runtime,"adapter_calls":adapter.calls.load(Ordering::SeqCst),
        "publication":publication,"draft":draft,"private_checks":checks,"database":h.database_url,
        "native_execution_started_at":execution_started_at,"native_validation_rejection":failure_record,
        "work_completion_utc":work_completion_utc,"private_tip":private_tip,"amendment_receipts":amendment_receipts,
        "queue_error":processed.err().map(|error| error.to_string()),"setup_seconds":setup_seconds,
        "execution_seconds":execution_seconds,"readback_seconds":read.elapsed().as_secs_f64(),
    }))
}

#[tokio::test]
#[ignore = "requires a registered private research packet"]
async fn p114_matched_native_bridge() -> Result<()> {
    let Some(path) = std::env::var_os("CHAINWORKS_P114_MATCHED_REQUEST") else {
        return Ok(());
    };
    let response_path = PathBuf::from(
        std::env::var_os("CHAINWORKS_P114_MATCHED_RESPONSE").context("missing response path")?,
    );
    let wire = response_path
        .parent()
        .context("missing private exchange directory")?;
    ensure!(
        !response_path.exists(),
        "preserve the existing bridge receipt"
    );
    let request: Value = serde_json::from_slice(&std::fs::read(path)?)?;
    let response = match execute_arm(&request, wire).await {
        Ok(receipt) => json!({"ok":true,"receipt":receipt}),
        Err(error) => json!({"ok":false,"error":format!("{error:#}")}),
    };
    engine::parity_control::write_atomic_json(&response_path, &response)?;
    ensure!(response["ok"] == true, "{}", response["error"]);
    Ok(())
}
