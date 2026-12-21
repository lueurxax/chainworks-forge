//! Measured candidate settlement on two fresh fixture runs. The real executor
//! owns file capture, draft checks, acceptance, and publication. This adapter
//! only supplies already recorded bytes, and never invokes an inference API.
use super::*;
use anyhow::ensure;
use db::evidence_spool::sha256_hex;
use serde::Deserialize;
use std::time::Instant;

#[derive(Clone, Deserialize)]
struct Trial {
    file_control: bool,
    compiled_source_sha256: String,
    inputs: BTreeMap<String, String>,
    input_sha256: BTreeMap<String, String>,
    starting_draft_sha256: BTreeMap<String, String>,
    candidate: Option<BTreeMap<String, String>>,
    candidate_sha256: BTreeMap<String, String>,
    original_completion: Option<String>,
    completion_sha256: Option<String>,
    rollout_fixtures: BTreeMap<String, String>,
}

fn hashes(records: &BTreeMap<String, String>) -> BTreeMap<String, String> {
    records
        .iter()
        .map(|(name, body)| (name.clone(), sha256_hex(body.as_bytes())))
        .collect()
}

#[derive(Default)]
struct AdapterLedger {
    invocations: usize,
    suppressed_repair_turns: usize,
    first_return_at: Option<chrono::DateTime<chrono::Utc>>,
    first_seconds: Option<f64>,
    file_ref_count: usize,
}

struct ArchivedAdapter {
    trial: Trial,
    ledger: Mutex<AdapterLedger>,
}

#[async_trait::async_trait]
impl acp::adapters::AcpAdapter for ArchivedAdapter {
    fn provider_name(&self) -> &str {
        "fixture"
    }
    fn is_in_process_fixture(&self) -> bool {
        true
    }

    async fn execute(&self, req: ExecutionRequest) -> Result<ExecutionResult> {
        let began = Instant::now();
        let execution = req.agent_execution_id.context("missing execution")?;
        let mut result = ExecutionResult::from_durable_submission(execution);
        let mut ledger = self.ledger.lock().unwrap();
        ledger.invocations += 1;
        if ledger.invocations > 1 {
            ledger.suppressed_repair_turns += 1;
            // Deliberate, known fixture failure. No synthetic amendment is
            // allowed when the current checker asks for a fresh revision.
            result.status = AgentStatus::Failed;
            return Ok(result);
        }
        let manifest = req
            .input_manifest
            .as_ref()
            .and_then(|manifest| manifest.workflow_records())
            .context("missing pinned task inputs")?;
        let observed: BTreeMap<_, _> = manifest
            .iter()
            .map(|input| (input.name.clone(), input.sha256.clone()))
            .collect();
        ensure!(
            observed == self.trial.input_sha256,
            "executor read a different input set"
        );
        ensure!(!req.worktree_write_enabled, "fixture must be read-only");
        ensure!(
            (req.expected_outputs.len() == OUTPUTS.len()) == self.trial.file_control,
            "executor selected a different transport"
        );
        if let Some(text) = &self.trial.original_completion {
            result.completion_text_capture = acp::AcpCompletionTextCaptureMetadata {
                capture_status: acp::AcpCompletionCaptureStatus::Captured,
                capture_source: Some(acp::AcpCompletionCaptureSource::TerminalFinalResponse),
                captured_text: Some(text.clone()),
                raw_byte_limit: text.len() as u64,
                captured_byte_count: text.len() as u64,
                extraction_input_sha256: self.trial.completion_sha256.clone(),
                absence_reason: None,
                ..Default::default()
            };
        }
        if self.trial.file_control {
            let context = domain::discovery::PrePromptExpectedOutputContext {
                agent_execution_id: execution.to_string(),
                stage_execution_id: req.stage_execution_id.context("missing stage")?,
                attempt_number: req.attempt_number,
                session_generation_id: req.session_generation_id.unwrap_or_default(),
                prompt_turn_id: "p114-archived-candidate".into(),
                discovery_generation_id: uuid::Uuid::new_v4().to_string(),
            };
            result.pre_prompt_expected_outputs = req
                .expected_outputs
                .iter()
                .map(|spec| {
                    domain::discovery::StdDiscoveryFilesystem::capture_pre_prompt_expected_output_metadata(
                        spec, &context,
                    )
                })
                .collect();
        }
        if let Some(candidate) = &self.trial.candidate {
            for (name, body) in candidate {
                let content = if self.trial.file_control {
                    let spec = req
                        .expected_outputs
                        .iter()
                        .find(|spec| &spec.output_name == name)
                        .context("missing private output reservation")?;
                    let mut file = std::fs::OpenOptions::new()
                        .write(true)
                        .truncate(true)
                        .open(&spec.target_path)?;
                    file.write_all(body.as_bytes())?;
                    file.sync_all()?;
                    ledger.file_ref_count += 1;
                    serde_json::to_vec(&json!({
                        "mode":"direct_file_ref","output_name":name,"path":spec.target_path,
                        "sha256":self.trial.candidate_sha256[name],"size_bytes":body.len(),
                    }))?
                } else {
                    body.as_bytes().to_vec()
                };
                result.discovered_artifacts.push(acp::DiscoveredArtifact {
                    name: name.clone(),
                    content,
                    source_path: None,
                    source_kind: acp::DiscoveredArtifactSourceKind::ProviderEnvelope,
                });
            }
        }
        ledger.first_return_at = Some(chrono::Utc::now());
        ledger.first_seconds = Some(began.elapsed().as_secs_f64());
        Ok(result)
    }
}

async fn settle(trial: Trial, wire: &Path) -> Result<Value> {
    let source = engine::p114_rollout::compiled_source_sha256();
    ensure!(
        source == trial.compiled_source_sha256,
        "wrong executable source"
    );
    ensure!(hashes(&trial.inputs) == trial.input_sha256, "input changed");
    ensure!(
        trial
            .original_completion
            .as_ref()
            .map(|text| sha256_hex(text.as_bytes()))
            == trial.completion_sha256,
        "recorded completion changed"
    );
    if let Some(candidate) = &trial.candidate {
        ensure!(
            candidate.len() == OUTPUTS.len()
                && OUTPUTS.iter().all(|name| candidate.contains_key(*name))
                && hashes(candidate) == trial.candidate_sha256,
            "candidate bytes or declared cohort changed"
        );
    } else {
        ensure!(
            trial.candidate_sha256.is_empty(),
            "non-delivery cannot carry an invented bundle"
        );
    }
    let setup = Instant::now();
    let directory = tempfile::Builder::new()
        .prefix("pair-db-")
        .keep(true)
        .tempdir_in(wire)?;
    for (name, body) in &trial.rollout_fixtures {
        let path = Path::new(name);
        ensure!(
            path.starts_with("docs/evidence/rollout-contract")
                && path
                    .components()
                    .all(|c| matches!(c, std::path::Component::Normal(_))),
            "rollout fixture outside measuring workspace"
        );
        let target = directory.path().join(path);
        std::fs::create_dir_all(target.parent().context("missing fixture parent")?)?;
        std::fs::write(target, body)?;
    }
    let h = Harness::new_with_directory(directory, REFINE, "fixture", 9, false, 1, true).await?;
    ensure!(
        h.task.inputs.len() == trial.inputs.len()
            && h.task
                .inputs
                .iter()
                .all(|name| trial.inputs.contains_key(name)),
        "input names differ from frozen task"
    );
    if trial.file_control {
        h.enable_file_control().await?;
    }
    let input_generation = outputs::commit(
        &h.pool,
        &CommitOutputs {
            run_id: h.run,
            stage_execution_id: &h.stage.to_string(),
            agent_execution_id: None,
            expected_generation: 1,
            idempotency_key: "p114-transport-cost-frozen-source",
            inputs: &[],
            outputs: &trial.inputs,
        },
    )
    .await?;
    let events = event_bus::new_bus(64);
    let queue = WorkQueue::new(h.pool.clone());
    let orchestrator = Arc::new(Orchestrator::new(
        h.pool.clone(),
        events.clone(),
        queue.clone(),
    ));
    let adapter = Arc::new(ArchivedAdapter {
        trial,
        ledger: Mutex::new(AdapterLedger::default()),
    });
    let manager = Arc::new(AcpRuntimeManager::new_with_adapters(vec![adapter.clone()]));
    let executor = BackgroundExecutor::new(h.pool.clone(), queue, orchestrator, manager, events);
    let setup_seconds = setup.elapsed().as_secs_f64();
    let begin = Instant::now();
    let processed = Box::pin(executor.process_next_item()).await;
    let executor_seconds = begin.elapsed().as_secs_f64();
    ensure!(
        !matches!(processed, Ok(false)),
        "no native queue work was invoked"
    );
    let reading = Instant::now();
    let (work_status, work_error, work_completed): (String, Option<String>, Option<String>) =
        sqlx::query_as("SELECT status,last_error,completed_at FROM work_items WHERE id=$1")
            .bind(&h.invoke_id)
            .fetch_one(&h.pool)
            .await?;
    let (execution, execution_status): (String, String) =
        sqlx::query_as("SELECT id,status FROM agent_executions WHERE stage_execution_id=$1")
            .bind(h.stage.to_string())
            .fetch_one(&h.pool)
            .await?;
    let rejection: Option<(String, String)> =
        sqlx::query_as("SELECT timestamp,record_json FROM validation_failure_records WHERE agent_execution_id=$1 ORDER BY timestamp DESC LIMIT 1")
            .bind(&execution).fetch_optional(&h.pool).await?;
    let submission_at: Option<String> = sqlx::query_scalar(
        "SELECT created_at FROM workflow_output_submissions WHERE run_id=$1 AND agent_execution_id=$2"
    ).bind(h.run.to_string()).bind(&execution).fetch_optional(&h.pool).await?;
    let validation_checks: Vec<(String, String)> =
        sqlx::query_as("SELECT created_at,checks_json FROM workflow_proposal_draft_checks WHERE run_id=$1 ORDER BY created_at,checks_hash")
            .bind(h.run.to_string()).fetch_all(&h.pool).await?;
    let validation_checks: Vec<Value> = validation_checks
        .into_iter()
        .map(|(at, record)| {
            serde_json::from_str::<Value>(&record).map(|check| json!({"at":at,"check":check}))
        })
        .collect::<serde_json::Result<_>>()?;
    let frontier = outputs::current_generation(&h.pool, h.run).await?;
    let manifest: Option<(String, Option<String>)> = sqlx::query_as(
        "SELECT manifest_sha256,published_at FROM p114_native_file_bundles WHERE run_id=$1 AND generation=$2"
    ).bind(h.run.to_string()).bind(frontier).fetch_optional(&h.pool).await?;
    let cohort = Instant::now();
    let mut output_read_times = BTreeMap::new();
    let publication = if frontier == input_generation {
        ensure!(
            manifest.is_none() && work_status != "completed",
            "held candidate falsely published"
        );
        ensure!(
            work_status == "failed"
                && (rejection.is_some() || work_error.is_some() || processed.is_err()),
            "hold lacks a native terminal reason"
        );
        Value::Null
    } else {
        ensure!(
            processed.is_ok() && frontier == input_generation + 1 && work_status == "completed",
            "publication and completion disagree"
        );
        let (producer, created_at): (String, String) = sqlx::query_as(
            "SELECT agent_execution_id,created_at FROM workflow_output_generations WHERE run_id=$1 AND generation=$2"
        ).bind(h.run.to_string()).bind(frontier).fetch_one(&h.pool).await?;
        ensure!(producer == execution, "published cohort has wrong producer");
        let manifest_sha = manifest.as_ref().map(|m| m.0.as_str());
        let published_at = if adapter.trial.file_control {
            manifest
                .as_ref()
                .and_then(|m| m.1.as_deref())
                .context("file pointer not durably published")?
        } else {
            ensure!(manifest.is_none(), "API path emitted a file manifest");
            &created_at
        };
        let (pinned, pin_seconds) = {
            let t = Instant::now();
            let pin = engine::workflow_bundle::pin_runtime_at(&h.pool, h.run, frontier).await?;
            (pin, t.elapsed().as_secs_f64())
        };
        ensure!(
            pinned.is_some() == adapter.trial.file_control,
            "readback used another transport"
        );
        if let Some(pin) = &pinned {
            ensure!(
                pin.generation == frontier && pin.hashes() == &adapter.trial.candidate_sha256,
                "pinned native manifest does not describe the same cohort"
            );
        }
        let index = db::repos::artifacts::list_by_agent_execution(&h.pool, &producer).await?;
        let mut members = BTreeMap::new();
        for name in OUTPUTS {
            let t = Instant::now();
            let uri = format!(
                "chainworks://runs/{}/workflow-outputs/{frontier}/{name}",
                h.run
            );
            let record = engine::workflow_bundle::read_artifact_uri(&h.pool, h.run, &uri).await?;
            if let Some(pin) = &pinned {
                ensure!(
                    pin.read(name)? == record.content,
                    "pinned reader and URI diverge"
                );
            }
            let artifact = index
                .iter()
                .find(|row| row.name == name && row.file_path == uri)
                .context("missing cohort artifact index entry")?;
            ensure!(
                record.generation == frontier
                    && artifact.checksum_sha256.as_deref() == Some(&record.sha256)
                    && record.sha256 == sha256_hex(record.content.as_bytes())
                    && adapter.trial.candidate_sha256.get(name) == Some(&record.sha256),
                "publication changed the frozen candidate"
            );
            output_read_times.insert(name, t.elapsed().as_secs_f64());
            members.insert(
                name,
                json!({"sha256":record.sha256,"artifact_id":artifact.id,"uri":uri}),
            );
        }
        json!({"generation":frontier,"generation_record_at":created_at,"published_record_at":published_at,
               "file_manifest_sha256":manifest_sha,"pin_seconds":pin_seconds,"outputs":members})
    };
    let cohort_read_seconds = publication
        .is_object()
        .then(|| cohort.elapsed().as_secs_f64());
    let runtime_draft = drafts::summary(&h.pool, h.run).await?;
    let ledger = adapter.ledger.lock().unwrap();
    ensure!(ledger.invocations > 0, "work skipped the fixture adapter");
    let rejection = rejection
        .map(|(at, value)| -> Result<Value> {
            Ok(json!({"at":at,"record":serde_json::from_str::<Value>(&value)?}))
        })
        .transpose()?;
    Ok(json!({
        "compiled_source_sha256":source,"database":h.database_url,"run_id":h.run,
        "file_control":adapter.trial.file_control,"input_generation":input_generation,"frontier":frontier,
        "input_sha256":adapter.trial.input_sha256,"starting_draft_sha256":adapter.trial.starting_draft_sha256,
        "candidate_sha256":adapter.trial.candidate_sha256,"completion_sha256":adapter.trial.completion_sha256,
        "work_status":work_status,"work_error":work_error,"work_completed_at":work_completed,
        "execution_status":execution_status,"execution_error":processed.err().map(|error| error.to_string()),
        "native_rejection":rejection,"submission_record_at":submission_at,"validation_checks":validation_checks,
        "draft_ledger":runtime_draft,"publication":publication,"output_read_times_s":output_read_times,
        "fixture_invocations":ledger.invocations,"suppressed_repair_turns":ledger.suppressed_repair_turns,
        "inference_calls":0,"direct_file_refs":ledger.file_ref_count,
        "timing":{"setup_s":setup_seconds,"first_fixture_transfer_s":ledger.first_seconds,
                  "first_fixture_return_at":ledger.first_return_at,"executor_s":executor_seconds,
                  "native_readback_s":reading.elapsed().as_secs_f64(),"cohort_readback_s":cohort_read_seconds}
    }))
}

#[tokio::test]
#[ignore = "requires a preregistered private archived candidate; zero inference"]
async fn p114_transport_cost_candidate_settlement() -> Result<()> {
    let input = PathBuf::from(
        std::env::var_os("CHAINWORKS_P114_TRANSPORT_COST_REQUEST")
            .context("missing transport test request")?,
    );
    let output = PathBuf::from(
        std::env::var_os("CHAINWORKS_P114_TRANSPORT_COST_RECEIPT")
            .context("missing transport test receipt")?,
    );
    let before_read = Instant::now();
    let request = serde_json::from_slice::<Trial>(&std::fs::read(input)?)?;
    let request_read_seconds = before_read.elapsed().as_secs_f64();
    let mut result = settle(request, output.parent().context("missing trial directory")?).await?;
    result["timing"]["request_read_s"] = request_read_seconds.into();
    engine::parity_control::write_atomic_json(&output, &result)?;
    Ok(())
}
