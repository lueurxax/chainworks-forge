//! A decision settles only on the exact material its author opened.
#[path = "support/p116.rs"]
mod fixture;
use anyhow::Result;
use db::{repos::human_presentations::approvals as presentation, test_postgres::WriteProbe};
use domain::commands::{ApprovalResolutionDecision, CallerContext, Command, ResolveApprovalCmd};
use domain::human_presentations::{sha256, PresentationError};
use engine::{
    command_handler::CommandHandler, event_bus, orchestrator::Orchestrator, work_queue::WorkQueue,
};
use fixture::*;
use serde_json::json;
use sqlx::PgPool;
use std::collections::BTreeMap;

const STAGE: &str = "state_6_implementation_approval";

fn handler(pool: &PgPool) -> CommandHandler {
    CommandHandler::new(pool.clone(), event_bus::new_bus(16), WorkQueue::new(pool.clone()))
}

fn orchestrator(pool: &PgPool) -> Orchestrator {
    Orchestrator::new(pool.clone(), event_bus::new_bus(8), WorkQueue::new(pool.clone()))
}

fn new_key() -> String {
    uuid::Uuid::new_v4().to_string()
}

fn command(ctx: Option<&presentation::ContextReadback>, key: &str, rationale: &str) -> Command {
    Command::ResolveApproval(
        serde_json::from_value::<ResolveApprovalCmd>(json!({
            "approval_id":APPROVAL,"run_id":RUN,"stage_id":STAGE,"decision":"approved",
            "rationale":rationale,"request_id":key,
            "request_version":ctx.map(|c| c.request_version),
            "bundle_sha256":ctx.and_then(|c| c.bundle_sha256.clone())
        }))
        .unwrap(),
    )
}

fn rejected(mut decision: Command) -> Command {
    if let Command::ResolveApproval(c) = &mut decision {
        c.decision = ApprovalResolutionDecision::Rejected;
    }
    decision
}

async fn decide(pool: &PgPool, decision: Command) -> Result<String> {
    Ok(handler(pool).handle(decision, CallerContext::test_fixture()).await?.journal_id)
}

async fn ready(pool: &PgPool) -> Result<presentation::ContextReadback> {
    let context = presentation::refresh_approval(pool, APPROVAL).await?.unwrap();
    assert_eq!(context.state, "ready");
    Ok(context)
}

/// Rows that a settlement adds: the command, its follow-up work and the decision.
async fn counts(pool: &PgPool) -> Result<[i64; 3]> {
    let count = |sql: &'static str| sqlx::query_scalar::<_, i64>(sql).fetch_one(pool);
    Ok([
        count("SELECT COUNT(*) FROM command_journal").await?,
        count("SELECT COUNT(*) FROM work_items").await?,
        count("SELECT COUNT(*) FROM approval_presentation_decisions").await?,
    ])
}

async fn saved_decision(pool: &PgPool, approval: &str) -> Result<String> {
    Ok(sqlx::query_scalar("SELECT decision FROM approvals WHERE id=$1")
        .bind(approval)
        .fetch_one(pool)
        .await?)
}

async fn assert_denied(pool: &PgPool, decision: Command, reason: &str) -> Result<()> {
    let before = counts(pool).await?;
    let error = decide(pool, decision).await.expect_err(reason);
    assert!(format!("{error:#}").to_uppercase().contains(reason), "{reason}: {error:#}");
    assert_eq!(counts(pool).await?, before, "{reason}: a denied decision must write nothing");
    assert_eq!(saved_decision(pool, APPROVAL).await?, "requested");
    Ok(())
}

#[tokio::test]
async fn p116_legacy_and_strict_share_the_caller_request_namespace() -> Result<()> {
    for strict_first in [false, true] {
        let pool = fixture().await?;
        add_legacy_request(&pool).await?;
        let ctx = ready(&pool).await?;
        let key = new_key();
        let strict = command(Some(&ctx), &key, "reviewed");
        let legacy = Command::ResolveApproval(serde_json::from_value(json!({
            "approval_id":LEGACY_APPROVAL,"run_id":LEGACY_RUN,"stage_id":"legacy_gate",
            "decision":"approved","rationale":"legacy","request_id":key
        }))?);
        let (first, second) = if strict_first { (strict, legacy) } else { (legacy, strict) };
        decide(&pool, first).await?;
        let before = counts(&pool).await?;
        let error = decide(&pool, second)
            .await
            .expect_err("one key cannot settle two approvals by switching contracts");
        assert!(error.to_string().contains("IDEMPOTENCY_CONFLICT"), "{error:#}");
        assert_eq!(counts(&pool).await?, before);
    }
    Ok(())
}

#[tokio::test]
async fn p116_queued_refresh_reaches_a_waiting_gate_and_both_decisions_continue() -> Result<()> {
    for approved in [true, false] {
        let pool = fixture().await?;
        let root = tempfile::tempdir()?;
        let source: (String, String) = sqlx::query_as(
            "SELECT workflow_snapshot_json,catalog_snapshot_json FROM runs WHERE id=$1",
        )
        .bind(RUN)
        .fetch_one(&pool)
        .await?;
        let (workflow, catalog) = (root.path().join("workflow.yaml"), root.path().join("catalog.yaml"));
        std::fs::write(&workflow, &source.0)?;
        std::fs::write(&catalog, &source.1)?;
        let (workflow, catalog) = (workflow.to_str().unwrap(), catalog.to_str().unwrap());
        let plan = workflow::compiler::compile(workflow, catalog)?;
        sqlx::query("UPDATE runs SET workflow_yaml_path=$1,agent_catalog_yaml_path=$2,workflow_snapshot_json=$3,workflow_snapshot_hash=$4,catalog_snapshot_json=$5,catalog_snapshot_hash=$6 WHERE id=$7")
            .bind(workflow).bind(catalog)
            .bind(&plan.workflow_snapshot_json).bind(sha256(plan.workflow_snapshot_json.as_bytes()))
            .bind(&plan.catalog_snapshot_json).bind(sha256(plan.catalog_snapshot_json.as_bytes()))
            .bind(RUN).execute(&pool).await?;
        ready(&pool).await?;
        let risk = BTreeMap::from([("score_lift_backlog".into(), "New accepted risk".into())]);
        publish(&pool, 1, "new-risk", &risk).await?;
        let coordinator = orchestrator(&pool);
        coordinator.advance_run(RUN.parse()?).await?;
        let context = presentation::readback(&pool, APPROVAL).await?.unwrap();
        assert_eq!(context.state, "ready", "a waiting stage must still prepare changed material");
        assert_eq!(context.request_version, 2);
        coordinator.advance_run(RUN.parse()?).await?;
        assert_eq!(presentation::readback(&pool, APPROVAL).await?.unwrap(), context);

        let decision = command(Some(&context), &new_key(), "reviewed");
        decide(&pool, if approved { decision } else { rejected(decision) }).await?;
        coordinator.advance_run(RUN.parse()?).await?;
        let state: String = sqlx::query_scalar("SELECT current_state FROM runs WHERE id=$1")
            .bind(RUN)
            .fetch_one(&pool)
            .await?;
        assert_eq!(state, if approved { "done" } else { "revise" });
    }
    Ok(())
}

/// Runs the one configured task without a provider process.
#[derive(Default)]
struct Recorder(std::sync::atomic::AtomicUsize);

#[async_trait::async_trait]
impl acp::adapters::AcpAdapter for Recorder {
    fn provider_name(&self) -> &str {
        "codex"
    }
    fn is_in_process_fixture(&self) -> bool {
        true
    }
    async fn execute(&self, req: acp::ExecutionRequest) -> Result<acp::ExecutionResult> {
        assert_eq!(req.agent_id, "recorder");
        assert_eq!(req.stage_execution_id.as_deref(), Some(GATE));
        self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok(serde_json::from_value(json!({
            "agent_execution_id":req.agent_execution_id, "status":"completed", "artifact_paths":[],
            "discovered_artifacts":[{"name":"review_receipt", "content":br#"{"recorded":true}"#.to_vec(), "source_kind":"provider_envelope"}],
            "transcript_text":r#"<<<CHAINWORKS_OUTPUT:review_receipt>>>{"recorded":true}<<<END_CHAINWORKS_OUTPUT>>>"#,
            "acp_prompt_duration_ms":1
        }))?)
    }
}

#[tokio::test]
async fn p116_strict_continuation_requires_the_verified_frozen_plan_before_settlement() -> Result<()>
{
    let pool = fixture().await?;
    let root = tempfile::tempdir()?;
    set_strict_snapshot(&pool, RUN, true).await?;
    sqlx::query("UPDATE runs SET workspace_root=$1,workflow_yaml_path='workflow.yaml',agent_catalog_yaml_path='catalog.yaml' WHERE id=$2")
        .bind(root.path().to_str().unwrap()).bind(RUN).execute(&pool).await?;
    let context = ready(&pool).await?;
    let decision = command(Some(&context), &new_key(), "reviewed");
    let run_id = RUN.parse()?;
    db::repos::projections::rebuild_approval_inbox(&pool, run_id).await?;
    let before = counts(&pool).await?;
    let original: (String, String) =
        sqlx::query_as("SELECT catalog_snapshot_json, catalog_snapshot_hash FROM runs WHERE id=$1")
            .bind(RUN)
            .fetch_one(&pool)
            .await?;
    let set_catalog = |body: Option<String>, digest: String| {
        let pool = pool.clone();
        async move {
            sqlx::query("UPDATE runs SET catalog_snapshot_json=$1, catalog_snapshot_hash=$2 WHERE id=$3")
                .bind(body)
                .bind(digest)
                .bind(RUN)
                .execute(&pool)
                .await
        }
    };
    let status = || {
        sqlx::query_scalar::<_, String>("SELECT status FROM stage_executions WHERE id=$1")
            .bind(GATE)
            .fetch_one(&pool)
    };
    for (catalog, digest) in [
        (None, original.1.clone()),
        (Some("{}".to_string()), original.1.clone()),
        (Some("{}".to_string()), sha256(b"{}")),
    ] {
        set_catalog(catalog, digest).await?;
        let denial = decide(&pool, decision.clone())
            .await
            .expect_err("a fresh decision requires a provable continuation");
        assert_eq!(denial.downcast_ref(), Some(&PresentationError::Unavailable), "{denial:#}");
        assert_eq!(counts(&pool).await?, before);
        assert_eq!(status().await?, "waiting_approval");
        assert_eq!(saved_decision(&pool, APPROVAL).await?, "requested");
        let inbox: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM approval_inbox WHERE approval_id=$1")
            .bind(APPROVAL)
            .fetch_one(&pool)
            .await?;
        assert_eq!(inbox, 1);
    }
    set_catalog(Some(original.0.clone()), original.1.clone()).await?;
    sqlx::query("UPDATE runs SET workflow_yaml_path=NULL WHERE id=$1").bind(RUN).execute(&pool).await?;
    let unroutable = decide(&pool, decision.clone()).await.unwrap_err();
    assert_eq!(unroutable.downcast_ref(), Some(&PresentationError::Unavailable), "{unroutable:#}");
    assert_eq!(counts(&pool).await?, before);
    sqlx::query("UPDATE runs SET workflow_yaml_path='workflow.yaml' WHERE id=$1")
        .bind(RUN)
        .execute(&pool)
        .await?;

    let accepted = decide(&pool, decision.clone()).await?;
    assert_eq!(status().await?, "running");
    // A replay reads the saved decision, so it survives a plan lost later.
    set_catalog(None, original.1.clone()).await?;
    assert_eq!(decide(&pool, decision).await?, accepted);
    assert_eq!(counts(&pool).await?, before.map(|n| n + 1));
    set_catalog(Some(original.0), original.1).await?;

    let coordinator = orchestrator(&pool);
    coordinator.advance_run(run_id).await?;
    coordinator.advance_run(run_id).await?;
    let jobs: Vec<(String, String)> = sqlx::query_as(
        "SELECT id,payload_json FROM work_items WHERE run_id=$1 AND kind='invoke_agent'",
    )
    .bind(RUN)
    .fetch_all(&pool)
    .await?;
    assert_eq!(jobs.len(), 1);
    let payload: serde_json::Value = serde_json::from_str(&jobs[0].1)?;
    assert_eq!(payload["stage_execution_id"], GATE);
    assert_eq!(payload["agent_id"], "recorder");
    assert_eq!(status().await?, "running");

    let recorder = std::sync::Arc::new(Recorder::default());
    let executor = engine::executor::BackgroundExecutor::new(
        pool.clone(),
        WorkQueue::new(pool.clone()),
        std::sync::Arc::new(coordinator),
        std::sync::Arc::new(acp::AcpRuntimeManager::new_with_adapters(vec![recorder.clone()])),
        event_bus::new_bus(8),
    );
    for _ in 0..12 {
        // Make newly enqueued work eligible at the fixture clock boundary.
        sqlx::query("UPDATE work_items SET scheduled_at='2000-01-01T00:00:00Z' WHERE run_id=$1 AND status='pending'")
            .bind(RUN)
            .execute(&pool)
            .await?;
        if !executor.process_next_item().await? {
            break;
        }
    }
    let work: Vec<(String, String, Option<String>)> =
        sqlx::query_as("SELECT kind,status,last_error FROM work_items WHERE run_id=$1 ORDER BY rowid")
            .bind(RUN)
            .fetch_all(&pool)
            .await?;
    assert_eq!(recorder.0.load(std::sync::atomic::Ordering::SeqCst), 1, "{work:?}");
    let item: String = sqlx::query_scalar("SELECT status FROM work_items WHERE id=$1")
        .bind(&jobs[0].0)
        .fetch_one(&pool)
        .await?;
    assert_eq!(item, "completed");
    assert_eq!(status().await?, "completed");
    let state: String = sqlx::query_scalar("SELECT current_state FROM runs WHERE id=$1")
        .bind(RUN)
        .fetch_one(&pool)
        .await?;
    assert_eq!(state, "done");
    Ok(())
}

#[tokio::test]
async fn p116_context_is_required_and_denial_has_no_settlement_writes() -> Result<()> {
    let pool = fixture().await?;
    ready(&pool).await?;
    let decision = command(None, &new_key(), "reviewed");
    assert_denied(&pool, decision, "PRESENTATION_CONTEXT_REQUIRED").await
}

// matrix_row: p081.ui_operator.graphql_mutation.approval_action
#[tokio::test]
async fn p116_audit_is_atomic_with_the_accepted_decision() -> Result<()> {
    let pool = fixture().await?;
    let ctx = ready(&pool).await?;
    let key = new_key();
    for _ in 0..2 {
        decide(&pool, command(Some(&ctx), &key, "reviewed")).await?;
    }
    let audits: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM audit_log WHERE event_type='approval_resolved'")
            .fetch_one(&pool)
            .await?;
    assert_eq!(audits, 1);

    for relation in [
        "NEW.relation LIKE '%audit_log%'",
        "NEW.relation LIKE '%approval_presentation_decisions%'",
    ] {
        let pool = fixture().await?;
        let ctx = ready(&pool).await?;
        let probe = WriteProbe::install(
            &pool,
            "publication_guards",
            "INSERT",
            relation,
            "RAISE EXCEPTION 'injected settlement failure'",
        )
        .await?;
        let decision = command(Some(&ctx), &new_key(), "reviewed");
        assert_denied(&pool, decision.clone(), "INJECTED SETTLEMENT FAILURE").await?;
        probe.remove().await?;
        decide(&pool, decision).await?;
    }
    Ok(())
}

#[tokio::test]
async fn p116_legacy_stage_commands_cannot_bypass_the_frozen_contract() -> Result<()> {
    let pool = fixture().await?;
    ready(&pool).await?;
    let run_id = RUN.parse()?;
    for stage_command in [
        Command::ApproveStage(domain::commands::ApproveStageCmd {
            run_id,
            stage_id: STAGE.into(),
            comment: None,
        }),
        Command::RejectStage(domain::commands::RejectStageCmd {
            run_id,
            stage_id: STAGE.into(),
            comment: None,
        }),
    ] {
        assert_denied(&pool, stage_command, "PRESENTATION_CONTEXT_REQUIRED").await?;
    }
    Ok(())
}

#[tokio::test]
async fn p116_lost_snapshot_before_preparation_cannot_downgrade_the_request() -> Result<()> {
    let pool = fixture().await?;
    // Simulate recovery after approval creation, before preparing saved bytes.
    sqlx::query("UPDATE runs SET workflow_snapshot_json=NULL WHERE id=$1")
        .bind(RUN)
        .execute(&pool)
        .await?;
    let decision = command(None, &new_key(), "reviewed");
    assert_denied(&pool, decision, "PRESENTATION_CONTEXT_REQUIRED").await
}

#[tokio::test]
async fn p116_exact_retry_survives_restart_and_changed_payload_conflicts() -> Result<()> {
    let root = tempfile::tempdir()?;
    let pool = stored_fixture(root.path(), true).await?;
    let ctx = ready(&pool).await?;
    let before = counts(&pool).await?;
    let key = new_key();
    let first = decide(&pool, command(Some(&ctx), &key, "I reviewed this scope")).await?;
    pool.close().await;
    let pool = reopen(root.path()).await?;
    let second = decide(&pool, command(Some(&ctx), &key, "I reviewed this scope")).await?;
    assert_eq!(first, second);
    assert_eq!(counts(&pool).await?, before.map(|n| n + 1));
    let error = decide(&pool, command(Some(&ctx), &key, "Different rationale"))
        .await
        .expect_err("the same key with a changed intent must conflict");
    assert!(error.to_string().contains("IDEMPOTENCY_CONFLICT"), "{error:#}");
    assert_eq!(counts(&pool).await?, before.map(|n| n + 1));
    Ok(())
}

#[tokio::test]
async fn p116_concurrent_opposite_decisions_settle_once() -> Result<()> {
    let pool = fixture().await?;
    let ctx = ready(&pool).await?;
    let before = counts(&pool).await?;
    let approve = command(Some(&ctx), &new_key(), "reviewed");
    let reject = rejected(command(Some(&ctx), &new_key(), "revise the scope"));
    let (a, b) = tokio::join!(decide(&pool, approve), decide(&pool, reject));
    assert!(a.is_ok() != b.is_ok(), "approve={a:?}, reject={b:?}");
    assert_eq!(counts(&pool).await?, before.map(|n| n + 1));
    let saved = saved_decision(&pool, APPROVAL).await?;
    assert_eq!(saved, if a.is_ok() { "granted" } else { "rejected" });
    Ok(())
}

#[tokio::test]
async fn p116_legacy_request_keeps_its_own_contract() -> Result<()> {
    let pool = fixture_mode(false).await?;
    let witness = presentation::ContextReadback {
        request_version: 1,
        version_id: None,
        bundle_sha256: Some("0".repeat(64)),
        state: "ready".into(),
    };
    let strict = command(Some(&witness), &new_key(), "reviewed");
    assert_denied(&pool, strict, "APPROVAL_CONTRACT_MISMATCH").await?;
    let before = counts(&pool).await?;
    decide(&pool, command(None, &new_key(), "legacy")).await?;
    assert_eq!(counts(&pool).await?, [before[0] + 1, before[1] + 1, before[2]]);
    Ok(())
}

async fn deny_source(conn: &mut sqlx::PgConnection, source: &str) -> Result<()> {
    let rules = json!([{"recipient":{"kind":"principal","run_id":RUN,"principal_id":"test-operator"},
        "source_name":source,"allowed":false}]);
    sqlx::query("INSERT INTO review_source_access_policies(run_id,version,rules_json,updated_at) VALUES ($1,1,$2,'2026-12-10T02:00:00Z')")
        .bind(RUN).bind(rules.to_string()).execute(conn).await?;
    Ok(())
}

#[tokio::test]
async fn p116_revoked_source_authorization_precedes_accepted_replay() -> Result<()> {
    let pool = fixture().await?;
    let ctx = ready(&pool).await?;
    let decision = command(Some(&ctx), &new_key(), "reviewed");
    decide(&pool, decision.clone()).await?;
    let settled = counts(&pool).await?;
    deny_source(&mut *pool.acquire().await?, "proposal_current").await?;
    assert!(decide(&pool, decision).await.is_err());
    assert_eq!(counts(&pool).await?, settled);
    Ok(())
}

#[tokio::test]
async fn p116_changed_pin_and_damaged_material_fail_before_writes() -> Result<()> {
    let pool = fixture().await?;
    let ctx = ready(&pool).await?;
    let blocker = BTreeMap::from([("score_lift_backlog".into(), "New blocker".into())]);
    publish(&pool, 1, "new-backlog", &blocker).await?;
    // The source changed, even though nothing has prepared the new version yet.
    let stale = command(Some(&ctx), &new_key(), "reviewed");
    assert_denied(&pool, stale, "APPROVAL_VERSION_CONFLICT").await?;

    for part in [Some("presentation"), Some("proposal_current"), None] {
        for change in [Damage::Replace, Damage::Remove] {
            let pool = fixture().await?;
            let ctx = ready(&pool).await?;
            damage_saved(&pool, ctx.version_id.as_ref().unwrap(), part, change).await?;
            let decision = command(Some(&ctx), &new_key(), "reviewed");
            assert_denied(&pool, decision, "PRESENTATION_UNAVAILABLE").await?;
        }
    }
    Ok(())
}

#[tokio::test]
async fn p116_accepted_retry_and_intent_conflict_survive_missing_saved_material() -> Result<()> {
    let pool = fixture().await?;
    let ctx = ready(&pool).await?;
    let key = new_key();
    let accepted = command(Some(&ctx), &key, "reviewed");
    let first = decide(&pool, accepted.clone()).await?;
    let settled = counts(&pool).await?;
    damage_saved(&pool, ctx.version_id.as_ref().unwrap(), None, Damage::Remove).await?;
    sqlx::query("UPDATE runs SET workflow_snapshot_json='broken',catalog_snapshot_json=NULL WHERE id=$1")
        .bind(RUN).execute(&pool).await?;
    assert_eq!(decide(&pool, accepted).await?, first);
    let error = decide(&pool, command(Some(&ctx), &key, "different")).await.unwrap_err();
    assert!(error.to_string().contains("IDEMPOTENCY_CONFLICT"), "{error:#}");
    assert_eq!(counts(&pool).await?, settled);
    Ok(())
}

#[tokio::test]
async fn p116_settlement_rechecks_authority_policy_and_pins_after_verification() -> Result<()> {
    for (change, expected) in [
        ("policy", "NOT_FOUND"),
        ("pin", "APPROVAL_VERSION_CONFLICT"),
        ("stage", "APPROVAL_VERSION_CONFLICT"),
        ("stage_attempt", "APPROVAL_VERSION_CONFLICT"),
        ("request_revision", "APPROVAL_VERSION_CONFLICT"),
        ("frozen_catalog", "PRESENTATION_UNAVAILABLE"),
    ] {
        let pool = fixture().await?;
        let ctx = ready(&pool).await?;
        let before = counts(&pool).await?;
        let (mut barrier, owner) = hold_writers(&pool).await?;
        let decision = decide(&pool, command(Some(&ctx), &new_key(), "reviewed"));
        tokio::pin!(decision);
        tokio::select! {
            settled = &mut decision => anyhow::bail!("{change}: settled without the writer: {settled:?}"),
            blocked = wait_for_blocked(&pool, owner) => blocked?,
        }
        let sql = match change {
            "policy" => {
                deny_source(&mut barrier, "score_lift_backlog").await?;
                None
            }
            "pin" => {
                // A later generation without this input leaves the saved one stale.
                sqlx::query("INSERT INTO workflow_output_generations(run_id,generation,stage_execution_id,base_generation,inputs_json,idempotency_key,request_hash,created_at)
                    VALUES ($1,2,$2,1,'[]','later-pin',repeat('f',64),'2026-12-11T00:00:00Z')")
                    .bind(RUN).bind(PRODUCER).execute(&mut *barrier).await?;
                Some("INSERT INTO workflow_output_absences(run_id,generation,name) VALUES ($1,2,'proposal_current')")
            }
            "stage" => Some("UPDATE stage_executions SET status='completed' WHERE run_id=$1 AND status='waiting_approval'"),
            "stage_attempt" => Some("INSERT INTO stage_executions(id,run_id,stage_id,label,status,started_at)
                SELECT 'later-attempt',run_id,stage_id,label,status,'2026-12-11T00:00:00Z'
                FROM stage_executions WHERE run_id=$1 AND status='waiting_approval'"),
            "request_revision" => Some("UPDATE approval_presentation_requests SET request_version=request_version+1 WHERE run_id=$1"),
            _ => Some("UPDATE runs SET catalog_snapshot_json='{}' WHERE id=$1"),
        };
        if let Some(sql) = sql {
            let changed = sqlx::query(sql).bind(RUN).execute(&mut *barrier).await?.rows_affected();
            assert_eq!(changed, 1, "{change}: the fixture changed nothing");
        }
        barrier.commit().await?;
        let error = decision.await.expect_err("changed authority must deny the decision");
        assert!(format!("{error:#}").to_uppercase().contains(expected), "{change}: {error:#}");
        assert_eq!(counts(&pool).await?, before, "{change}");
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn p116_maximum_material_leaves_other_operator_commands_available() -> Result<()> {
    use domain::human_presentations::MAX_COMPONENT_BYTES;
    let pool = fixture().await?;
    let service = std::sync::Arc::new(handler(&pool));
    add_legacy_request(&pool).await?;
    let first = ready(&pool).await?;
    let saved_bytes = |version: String| {
        let pool = pool.clone();
        async move {
            let run = RUN.parse()?;
            let saved = db::repos::human_presentations::read_manifest(&pool, run, &version).await?;
            anyhow::Ok(saved.manifest.parts.iter().map(|p| p.length).sum::<u64>())
        }
    };
    let before = saved_bytes(first.version_id.clone().unwrap()).await?;
    // Each extra source byte is saved once in its own part and once in the
    // rendered text. Both revisions and generations have the same width.
    let mut risk = String::from("Accepted score_lift_backlog\n");
    risk.extend(std::iter::repeat_n('x', ((MAX_COMPONENT_BYTES - before) / 2) as usize));
    publish(&pool, 1, "max", &BTreeMap::from([("score_lift_backlog".into(), risk)])).await?;

    let refresh = tokio::spawn({
        let pool = pool.clone();
        async move { presentation::refresh_approval(&pool, APPROVAL).await }
    });
    let cancel = |run: &str| {
        let cancel = Command::CancelRun(domain::commands::CancelRunCmd {
            run_id: run.parse().unwrap(),
            request_id: Some(new_key()),
        });
        service.handle(cancel, CallerContext::test_fixture())
    };
    let stale = service.handle(command(Some(&first), &new_key(), "old basis"), CallerContext::test_fixture());
    let (cancelled, stale) = tokio::join!(cancel(LEGACY_RUN), stale);
    cancelled?;
    let stale = stale.err().expect("an obsolete version must conflict");
    assert!(format!("{stale:#}").contains("APPROVAL_VERSION_CONFLICT"), "{stale:#}");
    // The conflict prepares the new version itself, so either writer may win.
    let _ = refresh.await?;
    let latest = ready(&pool).await?;
    let admitted = saved_bytes(latest.version_id.clone().unwrap()).await?;
    assert!((MAX_COMPONENT_BYTES - 1..=MAX_COMPONENT_BYTES).contains(&admitted), "{admitted}");

    let other = "00000000-0000-4000-8000-000000000033";
    let ids = RequestIds {
        run: other,
        approval: "00000000-0000-4000-8000-000000000034",
        gate: "00000000-0000-4000-8000-000000000035",
        producer: "00000000-0000-4000-8000-000000000036",
    };
    add_request(&pool, &ids, false).await?;
    let approve = service.handle(command(Some(&latest), &new_key(), "reviewed"), CallerContext::test_fixture());
    let (approved, cancelled) = tokio::join!(approve, cancel(other));
    approved?;
    cancelled?;
    assert_eq!(saved_decision(&pool, APPROVAL).await?, "granted");
    Ok(())
}

#[tokio::test]
async fn p116_old_decision_reopens_the_exact_bytes_after_restart() -> Result<()> {
    use db::repos::human_presentations as human;
    let root = tempfile::tempdir()?;
    let pool = stored_fixture(root.path(), true).await?;
    let ctx = ready(&pool).await?;
    let decision = command(Some(&ctx), &new_key(), "reviewed");
    let journal = decide(&pool, decision.clone()).await?;
    let run = RUN.parse()?;
    let original = human::verify_material(&pool, run, ctx.version_id.as_ref().unwrap()).await?;
    // Later material of the same run must not replace what was decided.
    let risk = BTreeMap::from([("score_lift_backlog".into(), "A later risk".into())]);
    publish(&pool, 1, "later-risk", &risk).await?;
    pool.close().await;

    let pool = reopen(root.path()).await?;
    let version: String = sqlx::query_scalar(
        "SELECT version_id FROM approval_presentation_decisions WHERE approval_id=$1",
    )
    .bind(APPROVAL)
    .fetch_one(&pool)
    .await?;
    let saved = human::verify_material(&pool, run, &version).await?;
    assert_eq!(saved.file.manifest_bytes, original.file.manifest_bytes);
    assert_eq!(saved.bodies, original.bodies);

    // A backup carries the decision, its material and its replay to a new server.
    let archive = root.path().join("archive");
    let point = db::review_storage::recovery::cold::seal_owned(&pool, &archive, None).await?;
    pool.close().await;
    db::test_postgres::with_recovered(&archive, &point, async |cold| {
        let saved = human::verify_material(cold, run, &version).await?;
        assert_eq!(saved.file.manifest_bytes, original.file.manifest_bytes);
        assert_eq!(saved.bodies, original.bodies);
        assert_eq!(decide(cold, decision).await?, journal);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn p116_stock_workflow_creates_a_ready_request_and_a_frozen_legacy_run_keeps_its_contract(
) -> Result<()> {
    use domain::commands::StartRunCmd;
    let pool = fixture_mode(false).await?;
    let root = tempfile::tempdir()?;
    let examples = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../examples");
    let [repo, workspace, worktrees] =
        ["repo", "workspace", "worktrees"].map(|name| root.path().join(name));
    for path in [&repo, &workspace, &worktrees] {
        std::fs::create_dir(path)?;
    }
    let identity = ["-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid"];
    for args in [
        vec!["init", "--initial-branch", "main"],
        [&identity[..], &["commit", "--allow-empty", "-m", "Fixture base"]].concat(),
    ] {
        let git = std::process::Command::new("git").current_dir(&repo).args(args).output()?;
        anyhow::ensure!(git.status.success(), "temporary delivery repository failed");
    }
    let idea = domain::ids::IdeaId::new();
    sqlx::query("INSERT INTO ideas(id,title,body,created_at) VALUES ($1,'Stock run','Fixture','2026-12-10T00:00:00Z')")
        .bind(idea.to_string()).execute(&pool).await?;
    let start = Command::StartRun(StartRunCmd {
        idea_id: idea,
        workflow_id: "full_mvp_live".into(),
        workflow_title: "Full MVP Live".into(),
        workspace_root: workspace.display().to_string(),
        artifact_root: workspace.join("artifacts").display().to_string(),
        workflow_yaml_path: examples.join("workflows/full-mvp-live.yaml").display().to_string(),
        agent_catalog_yaml_path: examples.join("agents/agents.yaml").display().to_string(),
        delivery_configuration_json: Some(
            json!({"repo_identifier":"fixture","repo_root":repo,"base_branch":"main",
                "worktree_base_path":worktrees,"target_branch":"cw/p116",
                "release_target_id":"http://127.0.0.1:9/p116","release_mode":"sandbox"})
            .to_string(),
        ),
        review_routing_json: None,
        rollout_contract_preflight_policy_json: None,
        closeout_readiness_mode: None,
    });
    let started = handler(&pool).handle(start, CallerContext::test_fixture()).await?;
    let engine::command_handler::CommandResult::RunStarted { run_id } = started.result else {
        anyhow::bail!("a stock run was not admitted");
    };
    let run = db::repos::runs::find_by_id(&pool, run_id).await?.unwrap();
    let snapshot: serde_json::Value =
        serde_json::from_str(run.workflow_snapshot_json.as_deref().unwrap())?;
    let gate = &snapshot["states"][STAGE];
    assert_eq!(gate["presentation_contract"], "immutable_v1");
    assert_eq!(gate["inputs"], json!(presentation::REQUIRED_INPUTS));
    // A stock run that was frozen before the marker existed. Its source path
    // names the new YAML, but the run still follows its own snapshot.
    let mut previous = snapshot.clone();
    let previous_gate = previous["states"][STAGE].as_object_mut().unwrap();
    previous_gate.remove("presentation_contract");
    previous_gate.remove("inputs");
    let previous = previous.to_string();
    sqlx::query("UPDATE runs SET workflow_snapshot_json=$1, workflow_snapshot_hash=$2, workflow_yaml_path=$3 WHERE id=$4")
        .bind(&previous).bind(sha256(previous.as_bytes()))
        .bind(&run.workflow_yaml_path).bind(RUN).execute(&pool).await?;

    // Supply accepted upstream outputs without a provider. The coordinator then
    // enters the real gate from the frozen plan of this run.
    let producer = new_key();
    let owner = run_id.to_string();
    sqlx::query("INSERT INTO stage_executions(id,run_id,stage_id,label,status,stage_type,started_at) VALUES ($1,$2,'review','Fixture','running','agent','2026-12-10T00:00:00Z')")
        .bind(&producer).bind(&owner).execute(&pool).await?;
    let accepted = presentation::REQUIRED_INPUTS
        .iter()
        .map(|name| (name.to_string(), format!("Accepted {name}")))
        .collect();
    publish_for(&pool, &owner, &producer, 0, "fixture-basis", &accepted).await?;
    sqlx::query("UPDATE runs SET status='running' WHERE id=$1").bind(&owner).execute(&pool).await?;
    orchestrator(&pool).advance_run(run_id).await?;
    let (approval, contract): (String, String) = sqlx::query_as(
        "SELECT approval_id,presentation_contract FROM approval_presentation_requests WHERE run_id=$1",
    )
    .bind(&owner)
    .fetch_one(&pool)
    .await?;
    assert_eq!(contract, "immutable_v1");
    let context = presentation::readback(&pool, &approval).await?.unwrap();
    assert_eq!(context.state, "ready");
    let version = context.version_id.unwrap();
    let saved = db::repos::human_presentations::read_human_file(&pool, run_id, &version).await?;
    assert_eq!(saved.manifest.inputs.len(), 4);
    assert!(presentation::refresh_approval(&pool, APPROVAL).await?.is_none());
    Ok(())
}
