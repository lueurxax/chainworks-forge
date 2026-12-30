use super::*;
use anyhow::Context;
use std::sync::atomic::{AtomicUsize, Ordering};
#[path = "../../tests/support/p116.rs"]
mod fixture;
use fixture::*;

struct CountDispatch(Arc<AtomicUsize>);
#[async_trait::async_trait]
impl acp::adapters::AcpAdapter for CountDispatch {
    fn provider_name(&self) -> &str {
        "codex"
    }
    fn is_in_process_fixture(&self) -> bool {
        true
    }
    async fn execute(&self, _: acp::ExecutionRequest) -> Result<acp::ExecutionResult> {
        self.0.fetch_add(1, Ordering::SeqCst);
        anyhow::bail!("fixture provider dispatch observed")
    }
}

use db::repos::{human_presentations::approvals as presentation, workflow_outputs};
use domain::commands::{CallerContext, Command, ResolveApprovalCmd};

async fn queue_approved_implementation(
    strict: bool,
    provider: &str,
) -> Result<(
    PgPool,
    tempfile::TempDir,
    crate::event_bus::EventSender,
    Option<String>,
)> {
    let root = tempfile::tempdir()?;
    let pool = stored_fixture(root.path(), strict).await?;
    let git = |args: &[&str]| -> Result<()> {
        let output = std::process::Command::new("git")
            .args([
                "-c",
                "core.hooksPath=/dev/null",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .current_dir(root.path())
            .output()?;
        anyhow::ensure!(
            output.status.success(),
            "fixture git failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(())
    };
    git(&["init", "--template="])?;
    std::fs::write(root.path().join("README.md"), "P116 recovery fixture")?;
    let source = root.path().join("control-plane/src/preexisting.rs");
    std::fs::create_dir_all(source.parent().unwrap())?;
    std::fs::write(&source, "fn source_at_start() {}")?;
    git(&["add", "README.md", "control-plane/src/preexisting.rs"])?;
    git(&[
        "-c",
        "user.name=P116 Fixture",
        "-c",
        "user.email=p116@example.invalid",
        "commit",
        "-m",
        "fixture",
    ])?;
    let worktree = root.path().join("worktree");
    git(&[
        "worktree",
        "add",
        "--detach",
        worktree.to_str().unwrap(),
        "HEAD",
    ])?;
    sqlx::query("UPDATE runs SET worktree_root=$1 WHERE id=$2")
        .bind(worktree.to_str().unwrap())
        .bind(RUN)
        .execute(&pool)
        .await?;
    let examples = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../examples");
    let catalog_path = examples.join("agents/agents.yaml");
    let catalog=serde_json::json!({"schema_version":1,"artifacts":{"approved_proposal":"${CHAINWORKS_META_ROOT:-.chainworks}/proposals/approved.json","proposal_review_alpha":"${CHAINWORKS_META_ROOT:-.chainworks}/reviews/alpha.json"},"permission_profiles":{"LOCAL":{},"ORCH":{}},"contracts":{"LeadResolutionContract":{"format":"json","required_fields":["resolution_mode"]}},"backend_profiles":{"fixture":{"provider":provider,"model":"fixture-model","effort":"medium"}},"agents":[{"id":"lead","system_role":"lead","backend_profile":"fixture","permission_profile":"ORCH","lead_resolution_contract":"LeadResolutionContract","prompt":"Lead the run."},{"id":"code_writer","backend_profile":"fixture","permission_profile":"LOCAL","session_reuse_scope":"same_agent_family_within_run","prompt":"Implement the approved proposal."}]}).to_string();
    let mut workflow = serde_json::json!({"workflow":{"id":"p116-recovery","execution":{"artifact_transport":"versioned_api"}},"initial_state":"state_6_implementation_approval","states":{
        "state_6_implementation_approval":{"label":"Approval","type":"manual_gate","owner":"code_writer","approval":"required","presentation_contract":"immutable_v1","inputs":presentation::REQUIRED_INPUTS,"transitions":[{"to":"state_7_implementation_started","when":"approval.granted == true"}]},
        "state_7_implementation_started":{"label":"Implement","owner":"code_writer","run":{"sequence":[{"agent":"code_writer","task":"initial_implementation","inputs":["approved_proposal"],"outputs":["proposal_review_alpha"]}]},"transitions":[]}}});
    if !strict {
        workflow["states"]["state_6_implementation_approval"]
            .as_object_mut()
            .unwrap()
            .remove("presentation_contract");
        // The gate had no frozen plan when the fixture requested this approval,
        // so the request could not bind itself to the waiting stage.
        sqlx::query("INSERT INTO workflow_gate_approval_attempts(approval_id,stage_execution_id) VALUES ($1,$2)")
            .bind(APPROVAL)
            .bind(GATE)
            .execute(&pool)
            .await?;
    }
    if provider == "claude" {
        workflow["states"]["state_7_implementation_started"]["run"]["sequence"][0]["outputs"] =
            serde_json::json!([]);
    }
    let workflow = workflow.to_string();
    workflow::compiler::compile_from_snapshot_json(
        &workflow,
        &catalog,
        catalog_path.to_str().unwrap(),
    )?;
    let wf = root.path().join("workflow.yaml");
    std::fs::write(&wf, &workflow)?;
    // Settlement writes evidence files, so keep them out of the source tree.
    let artifacts = root.path().join("artifacts");
    std::fs::create_dir_all(&artifacts)?;
    sqlx::query("UPDATE runs SET workspace_root=$1,artifact_root=$9,workflow_yaml_path=$2,agent_catalog_yaml_path=$3,workflow_snapshot_json=$4,workflow_snapshot_hash=$5,catalog_snapshot_json=$6,catalog_snapshot_hash=$7 WHERE id=$8")
        .bind(root.path().to_str().unwrap()).bind(wf.to_str().unwrap()).bind(catalog_path.to_str().unwrap()).bind(&workflow).bind(domain::human_presentations::sha256(workflow.as_bytes())).bind(&catalog).bind(domain::human_presentations::sha256(catalog.as_bytes())).bind(RUN).bind(artifacts.to_str().unwrap()).execute(&pool).await?;
    let context = presentation::refresh_approval(&pool, APPROVAL).await?;
    let command = serde_json::from_value::<ResolveApprovalCmd>(
        serde_json::json!({"approval_id":APPROVAL,"run_id":RUN,"stage_id":"state_6_implementation_approval","decision":"approved","rationale":"reviewed","request_id":uuid::Uuid::new_v4().to_string(),"request_version":context.as_ref().map(|value|value.request_version),"bundle_sha256":context.as_ref().and_then(|value|value.bundle_sha256.clone())}),
    )?;
    let events = crate::event_bus::new_bus(32);
    let queue = crate::work_queue::WorkQueue::new(pool.clone());
    crate::command_handler::CommandHandler::new(pool.clone(), events.clone(), queue.clone())
        .handle(
            Command::ResolveApproval(command),
            CallerContext::test_fixture(),
        )
        .await?;
    let orchestrator =
        crate::orchestrator::Orchestrator::new(pool.clone(), events.clone(), queue.clone());
    for _ in 0..3 {
        orchestrator.advance_run(RUN.parse()?).await?;
    }
    assert_eq!(sqlx::query_scalar::<_,i64>("SELECT COUNT(*) FROM work_items WHERE run_id=$1 AND kind='invoke_agent' AND status='pending'").bind(RUN).fetch_one(&pool).await?,1,"fixture must enqueue actual implementation work");
    assert!(workflow_outputs::read_at(
        &pool,
        RUN.parse()?,
        "approved_proposal",
        workflow_outputs::current_generation(&pool, RUN.parse()?).await?
    )
    .await?
    .is_some());
    let version = context.and_then(|value| value.version_id);
    Ok((pool, root, events, version))
}

/// The tests share one server, and every case opens its own store. Release its
/// connections, or a list of cases uses up the server's limit.
async fn close_fixture(pool: PgPool) -> Result<()> {
    db::writer::shared_writer_for(&pool)
        .await
        .context("fixture writer missing")?
        .shutdown()
        .await;
    pool.close().await;
    Ok(())
}

async fn reopen_fixture_after_startup(
    pool: PgPool,
    root: &Path,
    events: &crate::event_bus::EventSender,
) -> Result<PgPool> {
    close_fixture(pool).await?;

    let pool = reopen(root).await?;
    let queue = crate::work_queue::WorkQueue::new(pool.clone());
    // Startup rebuilds read projections in detached jobs. Join them, so none
    // is left when this test runtime ends.
    crate::recovery::RecoveryService::new(pool.clone(), queue, events.clone())
        .run_startup_repair_and_drain()
        .await?;
    Ok(pool)
}

/// Make the queued invocation due now instead of waiting for its schedule.
async fn release_invocation(pool: &PgPool) -> Result<()> {
    sqlx::query("UPDATE work_items SET scheduled_at='2000-01-01T00:00:00Z' WHERE run_id=$1 AND kind='invoke_agent'")
        .bind(RUN)
        .execute(pool)
        .await?;
    Ok(())
}

#[tokio::test]
async fn p116_recovered_queued_invocation_rechecks_material_before_provider_dispatch() -> Result<()>
{
    for missing in [false, true] {
        let (pool, root, events, version) = queue_approved_implementation(true, "codex").await?;
        if missing {
            let version = version.context("strict approval has no version")?;
            damage_saved(&pool, &version, Some("proposal_current"), Damage::Remove).await?;
        }
        let pool = reopen_fixture_after_startup(pool, root.path(), &events).await?;
        let queue = crate::work_queue::WorkQueue::new(pool.clone());
        release_invocation(&pool).await?;
        let calls = Arc::new(AtomicUsize::new(0));
        let manager = Arc::new(AcpRuntimeManager::new_with_adapters(vec![Arc::new(
            CountDispatch(calls.clone()),
        )]));
        let executor = BackgroundExecutor::new(
            pool.clone(),
            queue.clone(),
            Arc::new(crate::orchestrator::Orchestrator::new(
                pool.clone(),
                events.clone(),
                queue,
            )),
            manager,
            events,
        );
        let item = claim_next_invoke_agent_with_start(&pool)
            .await?
            .context("recovered invocation must be claimable")?;
        let item = work_items::find_by_id(&pool, &item.work_item_id)
            .await?
            .context("claimed invocation missing")?;
        let outcome = executor.process_item(item).await;
        assert!(
            outcome.is_err(),
            "fixture provider intentionally returns an error"
        );
        assert_eq!(
            calls.load(Ordering::SeqCst),
            usize::from(!missing),
            "missing={missing}, outcome={outcome:?}"
        );
        close_fixture(pool).await?;
    }
    Ok(())
}

#[cfg(unix)]
fn continuation_runtime(root: &Path) -> Result<Arc<AcpRuntimeManager>> {
    use std::os::unix::fs::PermissionsExt;
    let executable = root.join("p116-acp.py");
    std::fs::write(
        &executable,
        r##"#!/usr/bin/env python3
import json
import pathlib
import sys

root = pathlib.Path(__file__).parent
session_id = "p116-acp-session"
for line in sys.stdin:
    call = json.loads(line)
    method = call.get("method")
    result = {}
    if method == "initialize":
        result = {"protocolVersion": 1}
    elif method == "session/new":
        result = {"sessionId": session_id}
    elif method == "session/prompt":
        prompt = "\n".join(part["text"] for part in call["params"]["prompt"])
        with (root / "provider-prompts.jsonl").open("a") as log:
            log.write(json.dumps(prompt) + "\n")
        if "# P086 Continuation Mode Reset" in prompt:
            (root / "worktree" / "continuation-result.txt").write_text("Continuing the approved implementation")
        print(json.dumps({"jsonrpc": "2.0", "method": "session/update", "params": {
            "sessionId": session_id, "update": {"sessionUpdate": "agent_message_chunk", "content": prompt}
        }}), flush=True)
        result = {"stopReason": "end_turn", "sessionId": session_id}
    if "id" in call:
        print(json.dumps({"jsonrpc": "2.0", "id": call["id"], "result": result}), flush=True)
    if method == "session/close":
        break
"##,
    )?;
    std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o755))?;
    let adapter = acp::adapters::claude::ClaudeAgentAdapter::new_with_binary(
        executable.to_string_lossy().into_owned(),
    );
    Ok(Arc::new(AcpRuntimeManager::new_with_adapters(vec![
        Arc::new(adapter),
    ])))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ContinuationDamage {
    Intact,
    Legacy,
    DeletedPart,
    CorruptPart,
    ChangedPins,
    NewerApprovedOutput,
    MissingApprovalBinding,
    MissingOriginalGeneration,
    ReservedSendMissingGeneration,
    ActiveSendMissingGeneration,
    MissingDeclaredInputs,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ContinuationRoute {
    Live,
    Resurrection,
    RestartedResurrection,
    OutputOnlyResurrection,
}

#[cfg(unix)]
async fn check_p116_api_continuation(
    route: ContinuationRoute,
    damage: ContinuationDamage,
) -> Result<()> {
    use db::repos::agent_work_continuations::{find_by_id, has_side_effect_ledger_row};
    use ContinuationDamage::*;
    let (mut pool, root, events, version) =
        queue_approved_implementation(damage != Legacy, "claude").await?;
    let mut manager = continuation_runtime(root.path())?;
    let make_executor = |pool: &PgPool, manager: Arc<AcpRuntimeManager>| {
        let queue = crate::work_queue::WorkQueue::new(pool.clone());
        BackgroundExecutor::new(
            pool.clone(),
            queue.clone(),
            Arc::new(crate::orchestrator::Orchestrator::new(
                pool.clone(),
                events.clone(),
                queue,
            )),
            manager,
            events.clone(),
        )
    };
    release_invocation(&pool).await?;
    let claim = claim_next_invoke_agent_with_start(&pool)
        .await?
        .context("primary claim missing")?;
    let item = work_items::find_by_id(&pool, &claim.work_item_id)
        .await?
        .context("primary item missing")?;
    let primary_executor = make_executor(&pool, manager.clone());
    let primary_result = Box::pin(primary_executor.process_item(item)).await;
    let marker = root.path().join("provider-prompts.jsonl");
    let primary_prompts = std::fs::read_to_string(&marker)
        .with_context(|| format!("primary invocation left no ACP marker: {primary_result:?}"))?;
    primary_result.context("original implementation did not complete")?;
    let primary_prompt: String = serde_json::from_str(primary_prompts.trim_end())?;
    let primary_record = primary_prompt
        .lines()
        .find(|line| line.starts_with("{\"forge_workflow_input\":"))
        .context("primary prompt did not receive an immutable Forge record")?;
    let primary_record_json: serde_json::Value = serde_json::from_str(primary_record)?;
    assert_eq!(
        primary_record_json["forge_workflow_input"]["name"],
        "approved_proposal"
    );
    let payload: String = sqlx::query_scalar("SELECT payload_json FROM work_items WHERE id=$1")
        .bind(&claim.work_item_id)
        .fetch_one(&pool)
        .await?;
    let payload: serde_json::Value = serde_json::from_str(&payload)?;
    let generation = payload["workflow_output_generation"]
        .as_i64()
        .context("missing durable generation")?;
    assert_eq!(
        payload["workflow_output_execution"],
        claim.agent_execution_id.to_string()
    );
    assert!(
        acp::input_context::manifest_from_prompt(payload["prompt"].as_str().unwrap())?.is_none()
    );

    let session: String =
        sqlx::query_scalar("SELECT session_generation_id FROM agent_executions WHERE id=$1")
            .bind(claim.agent_execution_id.to_string())
            .fetch_one(&pool)
            .await?;
    assert!(
        manager
            .has_live_session(&session, Some("p116-acp-session"))
            .await
    );
    if route != ContinuationRoute::Live {
        manager.close_session(&session).await?;
    }
    let prompt_sent = db::test_postgres::WriteProbe::install(
        &pool,
        "publication_guards",
        "UPDATE",
        "NEW.relation='control_agent_work_continuations' AND NEW.facts->>'status'='prompt_sent'",
        "INSERT INTO @log@(entry) VALUES (NEW.facts->>'id')",
    )
    .await?;
    if route == ContinuationRoute::OutputOnlyResurrection {
        let path = root
            .path()
            .join("worktree/control-plane/src/preexisting.rs");
        std::fs::create_dir_all(path.parent().unwrap())?;
        std::fs::write(path, "fn pre_existing_dirty_source() {}")?;
    }
    let continuation_id = uuid::Uuid::new_v4().to_string();
    let mode = match route {
        ContinuationRoute::Live => "live_handle_continuation",
        ContinuationRoute::OutputOnlyResurrection => "output_only_recovery",
        _ => "provider_session_resurrection",
    };
    let now = chrono::Utc::now().to_rfc3339();
    // Every admitted continuation names the command that asked for it.
    let journal = uuid::Uuid::new_v4().to_string();
    sqlx::query("INSERT INTO command_journal(id,command_type,payload_json,run_id,created_at) VALUES ($1,'ContinueAgentWork','{}',$2,$3)")
        .bind(&journal).bind(RUN).bind(&now).execute(&pool).await?;
    sqlx::query("INSERT INTO agent_work_continuations (id,run_id,stage_execution_id,agent_execution_id,command_journal_id,mode,trigger_kind,status,idempotency_scope,idempotency_key,request_fingerprint_sha256,budget_json,created_at,updated_at) VALUES ($1,$2,$3,$4,$8,$5,'operator_mcp','queued','scope','key',$6,'{}',$7,$7)")
        .bind(&continuation_id).bind(RUN).bind(claim.stage_execution_id.to_string())
        .bind(claim.agent_execution_id.to_string()).bind(mode).bind("a".repeat(64)).bind(&now)
        .bind(&journal).execute(&pool).await?;
    let queue = crate::work_queue::WorkQueue::new(pool.clone());
    let item_id = format!("p116-continuation:{continuation_id}");
    queue
        .enqueue_with_id(
            item_id.clone(),
            db::work_item::WorkItemKind::ProcessContinuation,
            Some(RUN.parse()?),
            Some("state_7_implementation_started".into()),
            serde_json::json!({"continuation_id": continuation_id}),
        )
        .await?;
    match damage {
        DeletedPart | CorruptPart => {
            let version = version.context("strict approval has no version")?;
            let change = if damage == DeletedPart { Damage::Remove } else { Damage::Replace };
            damage_saved(&pool, &version, Some("proposal_current"), change).await?;
        }
        ChangedPins | NewerApprovedOutput => {
            let (name, value) = if damage == ChangedPins {
                ("score_lift_backlog", "New unapproved risk")
            } else {
                (
                    "approved_proposal",
                    "Unapproved replacement at a later generation",
                )
            };
            publish(
                &pool,
                generation,
                "new-risk",
                &BTreeMap::from([(name.into(), value.into())]),
            )
            .await?;
            sqlx::query("UPDATE runs SET current_state='state_7_implementation_started',status='running' WHERE id=$1")
                .bind(RUN).execute(&pool).await?;
        }
        MissingApprovalBinding => {
            // The command rules keep a decision forever, so lose it in storage.
            let lost = sqlx::query(
                "DELETE FROM public.publication_guards
                 WHERE store_id=current_setting('chainworks.store_id')
                   AND relation='control_approval_presentation_decisions'
                   AND facts->>'approval_id'=$1",
            )
            .bind(APPROVAL)
            .execute(&pool)
            .await?;
            assert_eq!(lost.rows_affected(), 1);
        }
        MissingOriginalGeneration
        | ReservedSendMissingGeneration
        | ActiveSendMissingGeneration
        | MissingDeclaredInputs => {
            if damage == ActiveSendMissingGeneration {
                let worker_pid = std::process::id();
                let claim = db::repos::agent_work_continuations::claim_for_continuation_worker(
                    &pool,
                    &continuation_id,
                    worker_pid.into(),
                    &format!("daemon-{worker_pid}"),
                    &session,
                )
                .await?;
                assert!(matches!(
                    claim,
                    db::repos::agent_work_continuations::ContinuationClaimOutcome::Claimed(_)
                ));
            }
            if matches!(
                damage,
                ReservedSendMissingGeneration | ActiveSendMissingGeneration
            ) {
                sqlx::query("UPDATE agent_work_continuations SET status='running' WHERE id=$1")
                    .bind(&continuation_id)
                    .execute(&pool)
                    .await?;
                db::repos::agent_work_continuations::insert_side_effect_ledger_row(
                    &pool,
                    &continuation_id,
                    "key",
                    "provider_send",
                    3,
                    "committed",
                    Some(&"a".repeat(64)),
                    None,
                )
                .await?;
            }
            let field = match damage {
                MissingDeclaredInputs => "task_inputs",
                _ => "workflow_output_generation",
            };
            let mut source = payload.clone();
            source
                .as_object_mut()
                .and_then(|source| source.remove(field))
                .with_context(|| format!("original invocation has no {field}"))?;
            // The queue rules keep a completed payload, so damage it in storage.
            let damaged = sqlx::query(
                "UPDATE public.work_items SET payload_json=$1
                 WHERE store_id=current_setting('chainworks.store_id') AND id=$2",
            )
            .bind(source.to_string())
            .bind(&claim.work_item_id)
            .execute(&pool)
            .await?;
            assert_eq!(damaged.rows_affected(), 1);
        }
        Intact | Legacy => {}
    }
    if route == ContinuationRoute::RestartedResurrection {
        pool = reopen_fixture_after_startup(pool, root.path(), &events).await?;
        manager = continuation_runtime(root.path())?;
    }

    let item = work_items::find_by_id(&pool, &item_id)
        .await?
        .context("continuation item missing after recovery")?;
    let executor = make_executor(&pool, manager.clone());
    tokio::time::timeout(
        std::time::Duration::from_secs(60),
        Box::pin(executor.process_item(item)),
    )
    .await??;
    if route == ContinuationRoute::Live {
        manager.close_session(&session).await?;
    }
    let row = find_by_id(&pool, &continuation_id)
        .await?
        .context("continuation evidence missing")?;
    let prompts = std::fs::read_to_string(&marker)?;
    let continuation_prompt_count = prompts
        .lines()
        .filter(|line| line.contains("# P086 Continuation Mode Reset"))
        .count();
    let should_send = matches!(damage, Intact | Legacy | NewerApprovedOutput);
    assert_eq!(
        continuation_prompt_count,
        usize::from(should_send),
        "{route:?}/{damage:?}: provider prompts={prompts}, status={}, reason={:?}",
        row.status,
        row.failure_reason
    );
    let send_recorded =
        has_side_effect_ledger_row(&pool, &continuation_id, "provider_send").await?;
    assert_eq!(
        send_recorded,
        should_send
            || matches!(
                damage,
                ReservedSendMissingGeneration | ActiveSendMissingGeneration
            ),
        "{route:?}/{damage:?}: provider send ledger"
    );
    let status_sent = prompt_sent.entries().await?.contains(&continuation_id);
    prompt_sent.remove().await?;
    assert_eq!(
        status_sent, should_send,
        "{route:?}/{damage:?}: prompt_sent status"
    );
    if damage == ActiveSendMissingGeneration {
        assert_eq!(
            row.status, "running",
            "replay must preserve the active send owner"
        );
        assert_eq!(row.failure_reason, None);
        return close_fixture(pool).await;
    }
    if damage == ReservedSendMissingGeneration {
        assert_eq!(
            row.status, "no_progress",
            "existing send reservation must use reconciliation"
        );
        assert_eq!(
            row.failure_reason.as_deref(),
            Some("duplicate_prompt_prevented")
        );
        let reconciled: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM p086_continuation_metric_events
             WHERE continuation_id=$1 AND metric_name='continuation_reconciliation_transcript_evidence_total'",
        ).bind(&continuation_id).fetch_one(&pool).await?;
        assert_eq!(reconciled, 1);
        return close_fixture(pool).await;
    }
    if should_send {
        assert_eq!(
            row.status, "succeeded",
            "{route:?}/{damage:?}: {:?}",
            row.failure_reason
        );
        if damage != Legacy {
            let continuation_prompt: String =
                serde_json::from_str(prompts.lines().last().unwrap())?;
            assert!(
                continuation_prompt
                    .lines()
                    .any(|line| line == primary_record),
                "{route:?}/{damage:?}: continuation must receive the original typed record"
            );
        }
    } else {
        assert_eq!(row.status, "failed");
        assert!(
            row.failure_reason
                .as_deref()
                .is_some_and(|r| r.starts_with("input_context_preflight_failed:")),
            "{route:?}/{damage:?}: {:?}",
            row.failure_reason
        );
        let sent_metrics: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM p086_continuation_metric_events WHERE continuation_id=$1 AND metric_name='provider_session_resurrection_prompt_sent_total'")
            .bind(&continuation_id).fetch_one(&pool).await?;
        assert_eq!(sent_metrics, 0);
        let receipt: Option<String> = sqlx::query_scalar(
            "SELECT raw_receipt_json FROM p086_resurrection_raw_receipts WHERE continuation_id=$1",
        )
        .bind(&continuation_id)
        .fetch_optional(&pool)
        .await?;
        let post_attach_denial = matches!(
            route,
            ContinuationRoute::Resurrection
                | ContinuationRoute::RestartedResurrection
                | ContinuationRoute::OutputOnlyResurrection
        ) && matches!(damage, DeletedPart | CorruptPart | ChangedPins | MissingApprovalBinding);
        if post_attach_denial {
            let receipt: serde_json::Value = serde_json::from_str(
                &receipt.with_context(|| format!("{route:?}/{damage:?}: post-attach denial must retain its receipt"))?,
            )?;
            assert_eq!(receipt["failure_class"], "snapshot_failure");
            assert_eq!(receipt["resurrection_phase"], "failed_closed");
            assert_eq!(
                receipt.get("prompt_sent_at"),
                Some(&serde_json::Value::Null)
            );
            if route == ContinuationRoute::OutputOnlyResurrection {
                assert_eq!(
                    receipt["output_only_source_proof"]["proof_source"],
                    "source_snapshot_pre_post"
                );
            }
        } else {
            assert!(receipt.is_none(), "{route:?}/{damage:?}: pre-attach/live denial has no resurrection receipt");
        }
    }
    close_fixture(pool).await
}

#[cfg(unix)]
#[tokio::test]
async fn p116_live_api_continuation_requires_original_approved_material() -> Result<()> {
    for damage in [
        ContinuationDamage::DeletedPart,
        ContinuationDamage::CorruptPart,
        ContinuationDamage::ChangedPins,
        ContinuationDamage::NewerApprovedOutput,
        ContinuationDamage::MissingApprovalBinding,
        ContinuationDamage::MissingOriginalGeneration,
        ContinuationDamage::MissingDeclaredInputs,
        ContinuationDamage::Intact,
        ContinuationDamage::Legacy,
    ] {
        check_p116_api_continuation(ContinuationRoute::Live, damage).await?;
    }
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn p116_resurrected_api_continuation_requires_original_approved_material() -> Result<()> {
    for route in [
        ContinuationRoute::Resurrection,
        ContinuationRoute::RestartedResurrection,
    ] {
        for damage in [
            ContinuationDamage::DeletedPart,
            ContinuationDamage::CorruptPart,
            ContinuationDamage::ChangedPins,
            ContinuationDamage::NewerApprovedOutput,
            ContinuationDamage::MissingApprovalBinding,
            ContinuationDamage::Intact,
            ContinuationDamage::Legacy,
        ] {
            check_p116_api_continuation(route, damage).await?;
        }
    }
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn p116_replay_reconciles_reserved_send_when_source_is_unavailable() -> Result<()> {
    check_p116_api_continuation(
        ContinuationRoute::Live,
        ContinuationDamage::ReservedSendMissingGeneration,
    )
    .await
}

#[cfg(unix)]
#[tokio::test]
async fn p116_output_only_denial_does_not_attribute_preexisting_source_edits() -> Result<()> {
    check_p116_api_continuation(
        ContinuationRoute::OutputOnlyResurrection,
        ContinuationDamage::DeletedPart,
    )
    .await
}

#[cfg(unix)]
#[tokio::test]
async fn p116_replay_preserves_active_send_owner_when_source_is_unavailable() -> Result<()> {
    check_p116_api_continuation(
        ContinuationRoute::Live,
        ContinuationDamage::ActiveSendMissingGeneration,
    )
    .await
}
