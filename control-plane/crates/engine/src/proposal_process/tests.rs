use super::*;
use db::writer::{register_shared_writer, DbWriter};
use domain::ids::{AgentExecutionId, IdeaId, StageExecutionId};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::AsyncBufReadExt;
use tokio::process::Command;

struct Fixture {
    pool: PgPool,
    run: RunId,
    stage: String,
    agent: String,
}

impl Fixture {
    async fn staged() -> Result<Self> {
        Self::staged_at("").await
    }

    async fn staged_at(url: &str) -> Result<Self> {
        let pool = crate::pg_fixture::open(url).await?;
        register_shared_writer(&pool, Arc::new(DbWriter::new(pool.clone()))).await?;
        let run = RunId::new();
        let idea = IdeaId::new();
        let agent = AgentExecutionId::new().to_string();
        let stage = StageExecutionId::new().to_string();
        sqlx::query("INSERT INTO ideas(id,title,body,created_at) VALUES ($1,'test','test','now')")
            .bind(idea.to_string())
            .execute(&pool)
            .await?;
        sqlx::query("INSERT INTO runs(id,idea_id,status,workflow_id,workflow_title,workspace_root,artifact_root,started_at,current_state)
                     VALUES ($1,$2,'running','wf','wf','test','test','now','refine')")
            .bind(run.to_string()).bind(idea.to_string()).execute(&pool).await?;
        sqlx::query(
            "INSERT INTO stage_executions(id,run_id,stage_id,label,status,started_at)
                     VALUES ($1,$2,'refine','refine','running','now')",
        )
        .bind(&stage)
        .bind(run.to_string())
        .execute(&pool)
        .await?;
        sqlx::query("INSERT INTO agent_executions(id,stage_execution_id,owner_id,agent_id,provider,status,started_at)
                     VALUES ($1,$2,$2,'proposal_writer','codex','running','now')")
            .bind(&agent).bind(&stage).execute(&pool).await?;
        let payload = serde_json::json!({"task_name":"refine_proposal","agent_id":"proposal_writer",
            "stage_execution_id":stage,"workflow_output_execution":agent,"workflow_data_plane":"forge_api_v1",
            "p058_claimed":{"agent_execution_id":agent}});
        sqlx::query("INSERT INTO work_items(id,kind,payload_json,status,run_id,stage_id,created_at,scheduled_at)
                     VALUES ($1,'invoke_agent',$2,'running',$3,'refine','now','now')")
            .bind(&agent).bind(payload.to_string()).bind(run.to_string()).execute(&pool).await?;
        sqlx::query("INSERT INTO artifact_source_generation_claims(run_id,owner_id,stage_execution_id,agent_execution_id,source_work_item_id,created_at,updated_at)
                     VALUES ($1,$2,$2,$3,$3,'now','now')")
            .bind(run.to_string()).bind(&stage).bind(&agent).execute(&pool).await?;
        sqlx::query("INSERT INTO workflow_output_submissions(run_id,stage_execution_id,agent_execution_id,task_name,expected_generation,idempotency_key,request_hash,output_hashes_json,created_at)
                     VALUES ($1,$2,$3,'refine_proposal',0,'staged',$4,'{}','now')")
            .bind(run.to_string()).bind(&stage).bind(&agent).bind("0".repeat(64)).execute(&pool).await?;
        sqlx::query("INSERT INTO workflow_output_submission_origins(run_id,agent_execution_id,stage_execution_id,source_work_item_id,task_payload_json)
                     VALUES ($1,$2,$3,$2,$4)")
            .bind(run.to_string()).bind(&agent).bind(&stage).bind(payload.to_string()).execute(&pool).await?;
        Ok(Self {
            pool,
            run,
            stage,
            agent,
        })
    }

    async fn startup_recovery_allowed(&self) -> Result<bool> {
        allows_startup_staged_recovery(&self.pool, self.run, &self.stage, &self.agent).await
    }

    fn profile(&self) -> Result<String> {
        profile_for(&self.agent)
    }

    async fn record_primary(&self, pid: u32) -> Result<()> {
        let launched = AcpLaunchedProcess {
            child_pid: pid,
            process_group_id: pid,
        };
        let observer = LaunchObserver::new(
            self.pool.clone(),
            self.run,
            self.stage.clone(),
            self.agent.clone(),
            "primary",
        );
        observer.provider_process_launched(launched.clone()).await?;
        observer.provider_process_launched(launched).await
    }
}

#[tokio::test]
async fn bounded_model_api_requires_its_own_finished_receipt_without_a_pid() -> Result<()> {
    let f = Fixture::staged().await?;
    let observer = LaunchObserver::new(
        f.pool.clone(),
        f.run,
        f.stage.clone(),
        f.agent.clone(),
        "primary",
    );
    assert!(observer.bounded_model_api_admitted().await.is_err());
    sqlx::query("UPDATE agent_executions SET provider='ollama_text' WHERE id=$1")
        .bind(&f.agent)
        .execute(&f.pool)
        .await?;
    observer.bounded_model_api_admitted().await?;
    assert!(observer.bounded_model_api_admitted().await.is_err());
    assert!(!f.startup_recovery_allowed().await?);
    observer.bounded_model_api_finished().await?;
    assert!(f.startup_recovery_allowed().await?);
    let row: (String, Option<i64>, Option<i64>, Option<i64>, Option<String>) = sqlx::query_as(
        "SELECT process_kind,process_id,process_group_id,process_uid,process_start_identity
         FROM workflow_proposal_provider_processes WHERE agent_execution_id=$1",
    )
    .bind(&f.agent)
    .fetch_one(&f.pool)
    .await?;
    assert_eq!(row, ("bounded_model_api".into(), None, None, None, None));
    Ok(())
}

fn profile_for(agent: &str) -> Result<String> {
    Ok(format!(
        "(version 1)(allow default){}",
        acp::p114_lifetime::profile_rules(agent.parse()?)
    ))
}

struct VerificationAdapter {
    witness: String,
    agent: String,
}

#[async_trait::async_trait]
impl acp::adapters::AcpAdapter for VerificationAdapter {
    fn provider_name(&self) -> &str {
        "fixture"
    }

    fn prepare_launch_spec(
        &self,
        _: &acp::ExecutionRequest,
        _: &mut acp::adapters::LaunchResourceGuard,
    ) -> Result<acp::adapters::AcpLaunchSpec> {
        let mut launch = acp::adapters::AcpLaunchSpec::new("/usr/bin/sandbox-exec");
        let program = r#"
import json, os, socket, sys
for line in sys.stdin:
    message = json.loads(line)
    if 'id' not in message:
        continue
    method = message['method']
    if method == 'initialize':
        result = {'protocolVersion': 1}
    elif method == 'session/new':
        result = {'sessionId': 'process-binding-fixture'}
    elif method == 'session/prompt':
        # A provider has no database credentials. Ask the independent test
        # owner to check the committed binding before answering the prompt.
        with socket.socket(socket.AF_UNIX) as witness:
            witness.settimeout(10)
            witness.connect(sys.argv[1])
            witness.sendall(f"{os.getpid()} {os.getpgid(0)}\n".encode())
            if witness.recv(1) != b"1":
                raise RuntimeError("missing durable binding before the prompt")
        result = {'stopReason': 'end_turn'}
    else:
        result = {}
    print(json.dumps({'jsonrpc':'2.0','id':message['id'],'result':result}), flush=True)
"#;
        launch.args = vec![
            "-p".into(),
            profile_for(&self.agent)?,
            "/usr/bin/python3".into(),
            "-c".into(),
            program.into(),
            self.witness.clone(),
        ];
        Ok(launch)
    }

    fn prepare_session_new_spec(
        &self,
        _: &acp::ExecutionRequest,
    ) -> Result<acp::adapters::AcpSessionNewSpec> {
        Ok(acp::adapters::AcpSessionNewSpec::new("fixture", "default"))
    }
}

#[tokio::test]
async fn actual_provider_child_reads_its_durable_binding_from_first_prompt() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let witness = temp.path().join("w");
    let listener = tokio::net::UnixListener::bind(&witness)?;
    let f = Fixture::staged().await?;
    let manager = acp::AcpRuntimeManager::new_with_adapters(vec![Arc::new(VerificationAdapter {
        witness: witness.display().to_string(),
        agent: f.agent.clone(),
    })]);
    let req = acp::ExecutionRequest {
        run_id: f.run,
        stage_execution_id: Some(f.stage.clone()),
        agent_execution_id: Some(f.agent.parse()?),
        stage_id: "refine".into(),
        attempt_number: 1,
        agent_id: "proposal_writer".into(),
        provider: "fixture".into(),
        model: None,
        effort: None,
        workspace_root: temp.path().display().to_string(),
        approved_metadata_root: None,
        prompt: "verify recorded process binding".into(),
        worktree_root: None,
        worktree_write_enabled: false,
        worktree_strategy: None,
        expected_output_paths: vec![],
        expected_outputs: vec![],
        keep_session_alive: false,
        reuse_existing_session: false,
        session_generation_id: None,
        provider_session_id: None,
        provider_runtime_home: None,
        mcp_servers: vec![],
        chainworks_meta_root: None,
        legacy_broad_discovery_policy: domain::discovery::LegacyBroadDiscoveryPolicy::Disabled,
        xcode_shim_injection_signal: false,
        requires_xcode_host_execution: false,
        owner_kind: "stage_execution".into(),
        owner_id: Some(f.stage.clone()),
        origin_stage_id: None,
        origin_stage_execution_id: None,
        mediation_record_id: None,
        toolchain_home: None,
        toolchain_go_scope_enabled: false,
        p079_repair_canonical_paths: Some(vec![]),
        input_manifest: None,
    };
    let observer = Arc::new(LaunchObserver::new(
        f.pool.clone(),
        f.run,
        f.stage.clone(),
        f.agent.clone(),
        "primary",
    ));
    let check = async {
        use tokio::io::AsyncWriteExt;
        let (mut child, _) = listener.accept().await?;
        let mut line = String::new();
        tokio::io::BufReader::new(&mut child).read_line(&mut line).await?;
        let (pid, group) = line.trim().split_once(' ').context("missing process identity")?;
        let row: (i64,i64,String,String) = sqlx::query_as(
            "SELECT process_id::bigint,process_group_id::bigint,process_start_identity,sandbox_lifetime
             FROM workflow_proposal_provider_processes WHERE agent_execution_id=$1
             AND dispatch_key='primary' AND process_kind='subprocess'",
        ).bind(&f.agent).fetch_one(&f.pool).await?;
        assert_eq!((row.0,row.1),(pid.parse::<i64>()?,group.parse::<i64>()?));
        assert!(!row.2.is_empty());
        assert_eq!(row.3,"seatbelt_label_v1");
        child.write_all(b"1").await?;
        Ok::<_,anyhow::Error>(())
    };
    let (result,bound) = tokio::join!(manager.execute_with_launch_observer(req,observer),
        tokio::time::timeout(Duration::from_secs(30),check));
    let result=result?;
    bound??;
    assert_eq!(result.status, domain::agent::AgentStatus::Completed);
    assert!(f.startup_recovery_allowed().await?);
    Ok(())
}

#[tokio::test]
async fn staged_recovery_holds_after_a_grandchild_leaves_the_original_group() -> Result<()> {
    let f = Fixture::staged().await?;
    let profile = f.profile()?;
    let provider = r#"
import os, signal, sys, time
if os.fork() == 0:
    os.setsid()
    if os.fork() != 0:
        os._exit(0)
    signal.alarm(20)
    print(os.getpid(), flush=True)
    sys.stdin.buffer.read(1)
    os._exit(0)
time.sleep(20)
"#;
    let mut launch = Command::new("/usr/bin/sandbox-exec");
    launch
        .args(["-p", &profile, "/usr/bin/python3", "-c", provider])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .kill_on_drop(true);
    acp::transport::isolate_process_group(&mut launch);
    let mut leader = launch.spawn()?;
    let old_pid = leader.id().unwrap();
    let mut lines = tokio::io::BufReader::new(leader.stdout.take().unwrap()).lines();
    let detached: i32 = tokio::time::timeout(Duration::from_secs(5), lines.next_line())
        .await??
        .expect("detached grandchild readiness")
        .parse()?;
    assert_ne!(unsafe { libc::getpgid(detached) }, old_pid as i32);
    f.record_primary(old_pid).await?;
    let keep_detached_alive = leader.stdin.take().unwrap();
    leader.kill().await?;
    let mut unrelated = Command::new("/bin/sleep")
        .arg("20")
        .kill_on_drop(true)
        .spawn()?;
    assert_eq!(unsafe { libc::kill(detached, 0) }, 0);
    assert!(
        !f.startup_recovery_allowed().await?,
        "detached grandchild still exists"
    );
    drop(keep_detached_alive);
    tokio::time::timeout(Duration::from_secs(2), async {
        while unsafe { libc::kill(detached, 0) } == 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await?;
    // Simulate the recorded numeric PID being reassigned to an unrelated
    // live process. The historical start identity remains unchanged.
    sqlx::query("UPDATE workflow_proposal_provider_processes SET process_id=$1,process_group_id=$1 WHERE agent_execution_id=$2")
        .bind(i64::from(unrelated.id().unwrap())).bind(&f.agent).execute(&f.pool).await?;
    assert!(
        f.startup_recovery_allowed().await?,
        "last labelled descendant is gone"
    );
    assert!(unrelated.try_wait()?.is_none());
    unrelated.kill().await?;
    Ok(())
}

#[tokio::test]
async fn staged_recovery_holds_until_the_owned_provider_group_exits() -> Result<()> {
    let f = Fixture::staged().await?;
    assert!(!f.startup_recovery_allowed().await?);
    let profile = f.profile()?;
    let mut launch = Command::new("/usr/bin/sandbox-exec");
    launch
        .args(["-p", &profile, "/bin/sleep", "30"])
        .kill_on_drop(true);
    acp::transport::isolate_process_group(&mut launch);
    let mut leader = launch.spawn()?;
    let pid = leader.id().unwrap();
    f.record_primary(pid).await?;
    assert!(!f.startup_recovery_allowed().await?);
    assert!(leader.try_wait()?.is_none());
    let mut member = Command::new("/usr/bin/sandbox-exec")
        .args(["-p", &profile, "/bin/sleep", "30"])
        .kill_on_drop(true)
        .process_group(pid as i32)
        .spawn()?;
    let member_pid = member.id().unwrap() as i32;
    let agent = f.agent.parse()?;
    tokio::time::timeout(Duration::from_secs(2), async {
        while acp::p114_lifetime::contains_process(agent, member_pid) != Some(true) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await?;
    leader.kill().await?;
    assert!(
        !f.startup_recovery_allowed().await?,
        "leader exit does not prove group exit"
    );
    assert!(
        member.try_wait()?.is_none(),
        "proof never signals live processes"
    );
    member.kill().await?;
    assert!(
        f.startup_recovery_allowed().await?,
        "kernel-observed group absence releases restore"
    );
    let result: Option<String> = sqlx::query_scalar(
        "SELECT terminated_at FROM workflow_proposal_provider_processes WHERE agent_execution_id=$1",
    )
    .bind(f.agent)
    .fetch_one(&f.pool)
    .await?;
    assert!(
        result.is_some(),
        "termination proof persists for subsequent recovery"
    );
    Ok(())
}

#[tokio::test]
async fn historical_group_only_termination_receipt_does_not_authorize_recovery() -> Result<()> {
    let f = Fixture::staged().await?;
    sqlx::query("INSERT INTO workflow_proposal_provider_processes(run_id,stage_execution_id,agent_execution_id,source_work_item_id,dispatch_key,process_kind,process_id,process_group_id,process_uid,process_start_identity,bound_at,terminated_at)
                 VALUES ($1,$2,$3,$3,'primary','subprocess',999,999,$4,'old-identity','then','now')")
        .bind(f.run.to_string()).bind(&f.stage).bind(&f.agent)
        .bind(current_uid()).execute(&f.pool).await?;
    assert!(!f.startup_recovery_allowed().await?);
    Ok(())
}
