use super::super::*;
use acp::{
    adapters::codex::CodexAdapter,
    input_context::{InputManifest, WorkflowInput},
    AcpRuntimeManager,
};
use db::{
    repos::{
        review_source_access::{PolicyRule, Recipient},
        workflow_outputs::{self, CommitOutputs},
    },
    writer::{register_shared_writer, DbWriter},
};
use domain::ids::{AgentExecutionId, IdeaId, RunId, StageExecutionId};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

struct Fixture {
    _temp: tempfile::TempDir,
    pool: PgPool,
    req: ExecutionRequest,
    active: Option<ActiveWorkflowExecution>,
    source: SourceReference,
}

impl Fixture {
    async fn create() -> Result<Self> {
        let temp = tempfile::tempdir_in("/private/tmp")?;
        let root = temp.path().canonicalize()?;
        let pool = crate::pg_fixture::open(&format!(
            "{}",
            root.join("owned.db").display()
        ))
        .await?;
        let writer = Arc::new(DbWriter::new(pool.clone()));
        register_shared_writer(&pool, writer).await?;
        let run = RunId::new();
        let stage = StageExecutionId::new();
        let agent = AgentExecutionId::new();
        let item = uuid::Uuid::new_v4().to_string();
        let session = uuid::Uuid::new_v4().to_string();
        let idea = IdeaId::new();
        let wf =
            json!({"initial_state":"review","states":{"review":{"owner":"reader"}}}).to_string();
        let cat = json!({"agents":[{"id":"reader"}]}).to_string();
        sqlx::query(
            "INSERT INTO ideas(id,title,body,created_at) VALUES($1,'test','owned mission','now')",
        )
        .bind(idea.to_string())
        .execute(&pool)
        .await?;
        sqlx::query("INSERT INTO runs(id,idea_id,status,workflow_id,workflow_title,workspace_root,artifact_root,started_at,current_state,
            workflow_snapshot_json,workflow_snapshot_hash,catalog_snapshot_json,catalog_snapshot_hash) VALUES($1,$2,'running','wf','wf',$3,$4,'now','review',$5,$6,$7,$8)")
            .bind(run.to_string()).bind(idea.to_string()).bind(root.to_str()).bind(root.to_str()).bind(&wf)
            .bind(db::evidence_spool::sha256_hex(wf.as_bytes())).bind(&cat).bind(db::evidence_spool::sha256_hex(cat.as_bytes())).execute(&pool).await?;
        sqlx::query("INSERT INTO stage_executions(id,run_id,stage_id,label,status,started_at) VALUES($1,$2,'review','review','running','now')")
            .bind(stage.to_string()).bind(run.to_string()).execute(&pool).await?;
        let body = "owned source body";
        let inputs = BTreeMap::from([("basis".to_owned(), body.to_owned())]);
        workflow_outputs::commit(
            &pool,
            &CommitOutputs {
                run_id: run,
                stage_execution_id: &stage.to_string(),
                agent_execution_id: None,
                expected_generation: 0,
                inputs: &[],
                outputs: &inputs,
                idempotency_key: "seed",
            },
        )
        .await?;
        sqlx::query("INSERT INTO agent_executions(id,stage_execution_id,owner_id,agent_id,provider,status,started_at) VALUES($1,$2,$2,'reader','codex','running','now')")
            .bind(agent.to_string()).bind(stage.to_string()).execute(&pool).await?;
        let payload = json!({"task_name":"review","agent_id":"reader","stage_execution_id":stage,"task_inputs":["basis"],"task_outputs":["out"],
          "workflow_output_generation":1,"workflow_output_execution":agent,"workflow_data_plane":"forge_api_v1","p058_claimed":{"agent_execution_id":agent}});
        sqlx::query("INSERT INTO work_items(id,kind,payload_json,status,run_id,stage_id,created_at,scheduled_at) VALUES($1,'invoke_agent',$2,'running',$3,'review','now','now')")
            .bind(&item).bind(payload.to_string()).bind(run.to_string()).execute(&pool).await?;
        sqlx::query("INSERT INTO artifact_source_generation_claims(run_id,owner_id,stage_execution_id,agent_execution_id,source_work_item_id,current_session_generation_id,created_at,updated_at)
            VALUES($1,$2,$2,$3,$4,$5,'now','now')").bind(run.to_string()).bind(stage.to_string()).bind(agent.to_string()).bind(&item).bind(&session).execute(&pool).await?;
        let active = ActiveWorkflowExecution::for_dispatch(
            &pool,
            run,
            &stage.to_string(),
            &agent.to_string(),
            &item,
            1,
        )
        .await?;
        let source = active.facts().visible_inputs["basis"].clone();
        let mut req: ExecutionRequest = serde_json::from_value(
            json!({"run_id":run,"stage_id":"review","agent_id":"reader",
            "agent_execution_id":agent,"stage_execution_id":stage,"owner_id":stage,"session_generation_id":session,
            "provider":"codex","workspace_root":root,"prompt":"owned test"}),
        )?;
        req.input_manifest = Some(InputManifest::from_workflow_records(
            run,
            vec![WorkflowInput {
                name: "basis".into(),
                generation: 1,
                content: body.into(),
                sha256: source.source_sha256.clone(),
            }],
        ));
        Ok(Self {
            _temp: temp,
            pool,
            req,
            active: Some(active),
            source,
        })
    }
}

fn send(path: &Path, n: usize, tag: u8, req: Value) -> Result<()> {
    let mut buffer = vec![tag];
    buffer.extend(serde_json::to_vec(&req)?);
    let temp = path.join("host.tmp");
    std::fs::write(&temp, &buffer)?;
    std::fs::rename(temp, path.join(format!("request-{n}")))?;
    Ok(())
}
async fn result(path: &Path, n: usize) -> Result<String> {
    let file = path.join(format!("response-{n}"));
    tokio::time::timeout(Duration::from_secs(10), async {
        while !file.exists() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        std::fs::read_to_string(file)
    })
    .await
    .context("owned peer response missing")?
    .map_err(Into::into)
}
fn call(tool: &str, args: Value) -> Value {
    json!({"jsonrpc":"2.0","id":9,"method":"tools/call","params":{"name":tool,"arguments":args}})
}

type NativeRun = tokio::task::JoinHandle<Result<acp::ExecutionResult>>;
async fn start_fixture(
    f: &mut Fixture,
) -> Result<(
    Arc<ExecutionBrokerScope>,
    Arc<SourceRuntime>,
    PathBuf,
    NativeRun,
)> {
    start_fixture_with_pause(f, None).await
}

struct PromptPause {
    admitted: tokio::sync::Notify,
    proceed: tokio::sync::Notify,
}

struct PausedPrompt {
    scope: Arc<ExecutionBrokerScope>,
    pause: Arc<PromptPause>,
}

#[async_trait::async_trait]
impl SourceConfinementObserver for PausedPrompt {
    async fn observed(&self, proof: ObservedSourceConfinement) -> Result<()> {
        self.scope.observed(proof).await
    }
    async fn before_prompt(&self, request: &ExecutionRequest) -> Result<()> {
        self.scope.before_prompt(request).await?;
        self.pause.admitted.notify_one();
        self.pause.proceed.notified().await;
        Ok(())
    }
    async fn handoff_prompt(&self, handoff: acp::source_confinement::PromptHandoff<'_>) -> Result<acp::source_confinement::PromptProgress> {
        self.scope.handoff_prompt(handoff).await
    }
    async fn revoked(&self, reason: &str) {
        self.scope.revoked(reason).await;
    }
}

async fn start_fixture_with_pause(
    f: &mut Fixture,
    pause: Option<Arc<PromptPause>>,
) -> Result<(Arc<ExecutionBrokerScope>, Arc<SourceRuntime>, PathBuf, NativeRun)> {
    let binary = f._temp.path().join("peer");
    let status = std::process::Command::new("/usr/bin/clang")
        .args(["src/execution_broker/tests/peer.c", "-o"])
        .arg(&binary)
        .status()?;
    ensure!(status.success());
    let controller = ScopeController::start(&f.pool, current_controller_identity()?).await?;
    let runtime = crate::execution_source_dispatch::plan_owned_runtime(
        &controller, &uuid::Uuid::new_v4().to_string(),
    ).await?.create().await?;
    let bridge = SourceBridgeInstallation::from_path(&binary)?;
    let (scope, attachment) = ExecutionBrokerScope::prepare(
        &controller,
        f.active.take().unwrap(),
        runtime.clone(),
        &f.req,
        vec![],
        bridge,
    )
    .await?;
    let state: PathBuf = runtime.state_dir().into();
    let mut manager = AcpRuntimeManager::new_with_adapters(vec![Arc::new(
        CodexAdapter::new_with_binary(binary.to_str().unwrap()),
    )]);
    manager.install_broker_only_source_provider(
        "codex",
        &db::evidence_spool::sha256_hex(&std::fs::read(&binary)?),
    )?;
    let req = f.req.clone();
    let controller_scope: Arc<dyn SourceConfinementObserver> = match pause {
        Some(pause) => Arc::new(PausedPrompt { scope: scope.clone(), pause }),
        None => scope.clone(),
    };
    let rt = runtime.clone();
    let run = tokio::spawn(async move {
        manager
            .execute_source_confined(req, rt, attachment, controller_scope)
            .await
    });
    tokio::time::timeout(Duration::from_secs(8), async {
        while scope.proof.get().is_none() && !run.is_finished() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .context("owned native observation missing")?;
    if run.is_finished() {
        run.await??;
        anyhow::bail!("owned dispatch ended before observation");
    }
    Ok((scope, runtime, state, run))
}
#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn actual_confined_peer_stages_reads_and_rechecks_agent_policy_after_fetch() -> Result<()> {
    let mut f = Fixture::create().await?;
    let (scope, runtime, state, run) = start_fixture(&mut f).await?;
    let read = call(protocol::READ, json!({"source":f.source}));
    send(&state, 0, b'R', read.clone())?;
    let reply: Value = serde_json::from_str(&result(&state, 0).await?)?;
    assert_eq!(reply["result"]["content"][0]["text"], "owned source body");

    let early: Value = serde_json::from_slice(&std::fs::read(state.join("early-response"))?)?;
    assert_eq!(
        early["error"]["code"], -32001,
        "session/new staged output before final prompt authorization"
    );
    // Same-UID host is outside the actual confined process ancestry.
    let mut outsider = UnixStream::connect(runtime.socket_path()).await?;
    let _ = write_frame(&mut outsider, b'R', &serde_json::to_vec(&read)?).await;
    assert!(tokio::time::timeout(IDLE, outsider.read_u8())
        .await?
        .is_err());
    let submit = call(
        protocol::SUBMIT,
        json!({"idempotency_key":"peer","outputs":{"out":"same body"}}),
    );
    send(&state, 1, b'S', submit.clone())?;
    let receipt: Value = serde_json::from_str(&result(&state, 1).await?)?;
    assert_eq!(receipt["result"]["structuredContent"]["status"], "staged");
    send(&state, 2, b'S', submit.clone())?;
    assert_eq!(
        serde_json::from_str::<Value>(&result(&state, 2).await?)?,
        receipt
    );
    send(
        &state,
        3,
        b'S',
        call(
            protocol::SUBMIT,
            json!({"idempotency_key":"peer","outputs":{"out":"altered"}}),
        ),
    )?;
    assert_eq!(
        serde_json::from_str::<Value>(&result(&state, 3).await?)?["error"]["code"],
        -32009
    );
    send(
        &state,
        4,
        b'R',
        call(
            protocol::READ,
            json!({"source":{"name":"foreign","run_id":f.req.run_id,"producing_generation":1,"source_sha256":f.source.source_sha256}}),
        ),
    )?;
    assert!(result(&state, 4).await?.contains("operation_unavailable"));

    let recipient = Recipient::Agent {
        run_id: f.req.run_id,
        stage_execution_id: f.req.stage_execution_id.clone().unwrap(),
        role_id: f.req.agent_id.clone(),
        agent_execution_id: f.req.agent_execution_id.unwrap().to_string(),
    };
    // Deny the implicit Idea provenance while leaving the requested source name allowed.
    let rules = [PolicyRule {
        recipient,
        source_name: "input.idea".into(),
        allowed: false,
    }];
    // Ensure the bytes were fetched under the old policy. Change it before
    // the final authorization and assert that no bytes reach the peer.
    scope.hooks.after_fetch.enabled.store(true, std::sync::atomic::Ordering::Release);
    send(&state, 5, b'R', read)?;
    tokio::time::timeout(IDLE, scope.hooks.after_fetch.reached.notified()).await?;
    review_source_access::configure(&f.pool, f.req.run_id, 0, &rules).await?;
    scope.hooks.after_fetch.resume.notify_one();
    assert_eq!(result(&state, 5).await?, "closed");
    send(&state, 6, b'S', submit.clone())?;
    assert!(result(&state, 6).await?.contains("operation_unavailable"));

    // A repeat that passes early authorization must still fail if the final
    // submit writer is queued behind a newly committed deny.
    review_source_access::configure(&f.pool, f.req.run_id, 1, &[]).await?;
    let mut deny = f.pool.begin().await?;
    // Let the shared owner check finish. Hold the exclusive submission
    // at its run lock until we commit the revocation.
    let blocker = sqlx::query_scalar::<_, i32>(
        "SELECT pg_backend_pid() FROM pg_advisory_xact_lock_shared(
             hashtextextended(current_setting('chainworks.store_id') || ':' || $1, 1))",
    )
    .bind(f.req.run_id.to_string())
    .fetch_one(&mut *deny)
    .await?;
    send(&state, 7, b'S', submit.clone())?;
    tokio::time::timeout(Duration::from_secs(2), async {
        while !sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT 1 FROM pg_locks waiter WHERE NOT waiter.granted
             AND waiter.locktype='advisory' AND waiter.mode='ExclusiveLock'
             AND $1=ANY(pg_blocking_pids(waiter.pid)))",
        )
        .bind(blocker)
        .fetch_one(&f.pool)
        .await?
        {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        Ok::<(), sqlx::Error>(())
    })
    .await
    .context("scope replay did not reach the final submit writer")??;
    let changed = sqlx::query("UPDATE review_source_access_policies SET version=3,rules_json=$1 WHERE run_id=$2 AND version=2")
        .bind(serde_json::to_string(&rules)?)
        .bind(f.req.run_id.to_string())
        .execute(&mut *deny)
        .await?;
    assert_eq!(changed.rows_affected(), 1);
    deny.commit().await?;
    assert!(result(&state, 7).await?.contains("operation_unavailable"));
    review_source_access::configure(&f.pool, f.req.run_id, 3, &[]).await?;
    let mut index = 8;
    for (field, value) in [
        ("run_id", json!(RunId::new())),
        ("stage_execution_id", json!(StageExecutionId::new())),
        ("agent_execution_id", json!(AgentExecutionId::new())),
        ("expected_generation", json!(2)),
        ("run_id", Value::Null),
        ("outputs", json!({"undeclared":"body"})),
    ] {
        let mut wrong = submit.clone();
        wrong["params"]["arguments"][field] = value;
        send(&state, index, b'S', wrong)?;
        assert!(
            result(&state, index)
                .await?
                .contains("operation_unavailable"),
            "{field}"
        );
        index += 1;
    }
    for (field, value) in [
        ("run_id", json!(RunId::new())),
        ("producing_generation", json!(2)),
        ("source_sha256", json!("f".repeat(64))),
    ] {
        let mut wrong = json!({"source":f.source});
        wrong["source"][field] = value;
        send(&state, index, b'R', call(protocol::READ, wrong))?;
        assert!(
            result(&state, index)
                .await?
                .contains("operation_unavailable"),
            "{field}"
        );
        index += 1;
    }
    send(&state, index, b'M', call("approvals.list", json!({})))?;
    assert!(result(&state, index)
        .await?
        .contains("operation_unavailable"));
    index += 1;
    std::fs::write(state.join("host.tmp"), "LIMIT")?;
    std::fs::rename(
        state.join("host.tmp"),
        state.join(format!("request-{index}")),
    )?;
    assert_eq!(result(&state, index).await?, "4");
    std::fs::write(state.join("host.tmp"), "END")?;
    std::fs::rename(
        state.join("host.tmp"),
        state.join(format!("request-{}", index + 1)),
    )?;
    run.await??;
    let record = workflow_outputs::read_submission(
        &f.pool,
        f.req.run_id,
        f.req.stage_execution_id.as_deref().unwrap(),
        &f.req.agent_execution_id.unwrap().to_string(),
    )
    .await?
    .unwrap();
    assert_eq!(record.outputs["out"], "same body");
    let owners: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM review_unconfined_provider_owners")
        .fetch_one(&f.pool)
        .await?;
    assert_eq!(owners, 0);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn denial_committed_after_final_admission_prevents_any_response_byte() -> Result<()> {
    let mut f = Fixture::create().await?;
    let (scope, _runtime, state, run) = start_fixture(&mut f).await?;
    scope
        .hooks
        .after_admission
        .enabled
        .store(true, std::sync::atomic::Ordering::Release);
    send(
        &state,
        0,
        b'R',
        call(protocol::READ, json!({"source":f.source})),
    )?;
    tokio::time::timeout(IDLE, scope.hooks.after_admission.reached.notified()).await?;
    let recipient = Recipient::Agent {
        run_id: f.req.run_id,
        stage_execution_id: f.req.stage_execution_id.clone().unwrap(),
        role_id: f.req.agent_id.clone(),
        agent_execution_id: f.req.agent_execution_id.unwrap().to_string(),
    };
    review_source_access::configure(
        &f.pool,
        f.req.run_id,
        0,
        &[PolicyRule {
            recipient,
            source_name: "input.idea".into(),
            allowed: false,
        }],
    )
    .await?;
    scope.hooks.after_admission.resume.notify_one();
    assert_eq!(
        result(&state, 0).await?,
        "closed",
        "committed denial released bytes"
    );
    std::fs::write(state.join("request-1"), "END")?;
    run.await??;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn invalid_tags_do_not_select_an_accepted_submission_timestamp() -> Result<()> {
    let mut f = Fixture::create().await?;
    let (scope, _runtime, state, run) = start_fixture(&mut f).await?;
    std::fs::write(state.join("request-0"), "TRUNC")?;
    assert_eq!(result(&state, 0).await?, "closed");
    send(
        &state,
        1,
        b'S',
        json!({"jsonrpc":"2.0","id":9,"method":"ping"}),
    )?;
    assert_eq!(result(&state, 1).await?, "closed");
    scope
        .hooks
        .after_tag
        .enabled
        .store(true, std::sync::atomic::Ordering::Release);
    let publication = call(
        protocol::SUBMIT,
        json!({"idempotency_key":"valid","outputs":{"out":"ok"}}),
    );
    send(&state, 2, b'S', publication.clone())?;
    tokio::time::timeout(IDLE, scope.hooks.after_tag.reached.notified()).await?;
    let latest_arrival = chrono::Utc::now().timestamp_millis();
    tokio::time::sleep(Duration::from_millis(15)).await;
    scope.hooks.after_tag.resume.notify_one();
    assert!(result(&state, 2).await?.contains("staged"));
    let times = scope.hooks.arrivals.lock().unwrap().clone();
    assert_eq!(times.len(), 1, "unvalidated first byte emitted an arrival");
    assert!(times[0] <= latest_arrival);
    let persisted: i64 = sqlx::query_scalar(
        "SELECT received_at_ms FROM workflow_output_submissions WHERE idempotency_key='valid' AND run_id=$1",
    )
    .bind(f.req.run_id.to_string())
    .fetch_one(&f.pool)
    .await?;
    assert_eq!(times, vec![persisted]);
    send(&state, 3, b'S', publication)?;
    assert!(result(&state, 3).await?.contains("staged"));
    assert_eq!(*scope.hooks.arrivals.lock().unwrap(), times);
    std::fs::write(state.join("request-4"), "END")?;
    run.await??;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn revoke_closes_accepted_stream_and_cancels_pending_pool_fetch() -> Result<()> {
    let mut f = Fixture::create().await?;
    let (scope, _runtime, state, run) = start_fixture(&mut f).await?;
    let wait = crate::pg_fixture::configured("",1,|p|p).await?;
    let hold = wait.acquire().await?;
    *scope.hooks.fetch_wait.lock().unwrap() = Some(wait);
    send(
        &state,
        0,
        b'R',
        call(protocol::READ, json!({"source":f.source})),
    )?;
    tokio::time::timeout(IDLE, scope.hooks.fetch_started.notified()).await?;
    scope.revoke().await?;
    let live = scope
        .hooks
        .fetch_count
        .load(std::sync::atomic::Ordering::Acquire);
    drop(hold);
    assert_eq!(
        live, 0,
        "cancelled async pool wait survived successful revoke"
    );
    assert_eq!(result(&state, 0).await?, "closed");
    std::fs::write(state.join("request-1"), "END")?;
    let _ = run.await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn incomplete_prefix_needs_fresh_authorization_before_body() -> Result<()> {
    let mut f = Fixture::create().await?;
    let (scope, _runtime, state, run) = start_fixture(&mut f).await?;
    scope
        .hooks
        .prefix_only
        .enabled
        .store(true, std::sync::atomic::Ordering::Release);
    send(
        &state,
        0,
        b'R',
        call(protocol::READ, json!({"source":f.source})),
    )?;
    tokio::time::timeout(IDLE, scope.hooks.prefix_only.reached.notified()).await?;
    let recipient = Recipient::Agent {
        run_id: f.req.run_id,
        stage_execution_id: f.req.stage_execution_id.clone().unwrap(),
        role_id: f.req.agent_id.clone(),
        agent_execution_id: f.req.agent_execution_id.unwrap().to_string(),
    };
    review_source_access::configure(
        &f.pool,
        f.req.run_id,
        0,
        &[PolicyRule {
            recipient,
            source_name: "input.idea".into(),
            allowed: false,
        }],
    )
    .await?;
    scope.hooks.prefix_only.resume.notify_one();
    assert_eq!(
        result(&state, 0).await?,
        "partial:0:",
        "received protected bytes after framing prefix"
    );
    std::fs::write(state.join("request-1"), "END")?;
    run.await??;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn revoke_waits_for_physical_read_after_socket_close() -> Result<()> {
    let mut f = Fixture::create().await?;
    let (scope, _runtime, state, run) = start_fixture(&mut f).await?;
    let path = f._temp.path().join("physical-read");
    std::fs::write(&path, "owned body")?;
    let (release, hold) = std::sync::mpsc::channel();
    *scope.hooks.file_gate.lock().unwrap() = Some((path, hold));
    send(
        &state,
        0,
        b'R',
        call(protocol::READ, json!({"source":f.source})),
    )?;
    tokio::time::timeout(IDLE, scope.hooks.fetch_started.notified()).await?;
    let closing = tokio::spawn({
        let scope = scope.clone();
        async move { scope.revoke().await }
    });
    assert_eq!(result(&state, 0).await?, "closed");
    assert!(
        !closing.is_finished(),
        "successful revoke forgot the outstanding physical read"
    );
    release.send(())?;
    tokio::time::timeout(IDLE, closing).await???;
    std::fs::write(state.join("request-1"), "END")?;
    let _ = run.await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn cancel_after_admission_delivers_zero_prompt_bytes_to_peer() -> Result<()> {
    let mut f = Fixture::create().await?;
    let pause = Arc::new(PromptPause { admitted: Default::default(), proceed: Default::default() });
    let (_scope, _runtime, state, run) = start_fixture_with_pause(&mut f, Some(pause.clone())).await?;
    tokio::time::timeout(IDLE, pause.admitted.notified()).await?;
    sqlx::query("UPDATE runs SET cancellation_requested_at='now' WHERE id=$1")
        .bind(f.req.run_id.to_string()).execute(&f.pool).await?;
    std::fs::write(state.join("trace-next-byte"), [])?;
    std::fs::write(state.join("request-0"), b"END")?;
    pause.proceed.notify_one();
    let result = tokio::time::timeout(Duration::from_secs(8), run).await??;
    assert!(!state.join("peer-got-byte").exists(), "peer read prompt bytes after committed cancellation");
    assert!(result.is_err());
    Ok(())
}
