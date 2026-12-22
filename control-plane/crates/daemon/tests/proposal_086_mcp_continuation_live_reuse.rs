#[path = "../../domain/test-support/records.rs"]
mod test_records;

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use acp::adapters::claude::ClaudeAgentAdapter;
use acp::adapters::AcpAdapter;
use acp::{AcpRuntimeManager, ExecutionRequest};
use chrono::Utc;
use db::repos::{
    agent_executions, agent_work_continuations, artifacts, ideas, p086_resurrection_raw_receipts,
    runs, sessions, stages,
};
use domain::agent::{AgentExecution, AgentStatus};
use domain::idea::Idea;
use domain::ids::{AgentExecutionId, IdeaId, RunId, StageExecutionId};
use domain::run::Run;
use domain::session::{SessionGeneration, SessionLineage};
use domain::stage::{StageExecution, StageSettlementKind, StageStatus};
use engine::command_handler::CommandHandler;
use engine::event_bus;
use engine::executor::BackgroundExecutor;
use engine::orchestrator::Orchestrator;
use engine::work_queue::WorkQueue;
use mcp_server::protocol::JsonRpcRequest;
use mcp_server::server::McpServer;
use tokio::time::{timeout, Duration};

const ACP_FIXTURE_PREAMBLE: &str = r#"#!/usr/bin/env python3
import json, os, sys

marker_path = __MARKER__
actual_session_id = __SESSION__

def mark(obj):
    with open(marker_path, "a") as f:
        f.write(json.dumps(obj, sort_keys=True) + "\n")

def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

def recv():
    line = sys.stdin.readline()
    return None if not line else json.loads(line)

__START_HOOK__
msg = recv()
if msg is None:
    sys.exit(1)
send({"jsonrpc": "2.0", "id": msg["id"], "result": {"protocolVersion": 1}})

msg = recv()
if msg is None:
    sys.exit(1)
params = msg.get("params", {})
cwd = params.get("cwd", "/tmp")
__SESSION_NEW__
send({"jsonrpc": "2.0", "id": msg["id"], "result": {"sessionId": actual_session_id}})

turn = 0
while True:
    msg = recv()
    if msg is None:
        sys.exit(0)
    if msg.get("method") == "session/close":
        mark({"event": "close"})
        send({"jsonrpc": "2.0", "id": msg["id"], "result": {}})
        sys.exit(0)
    if msg.get("method") != "session/prompt":
        if "id" in msg:
            send({"jsonrpc": "2.0", "id": msg["id"], "result": {}})
        continue
    turn += 1
__PROMPT_BODY__
"#;

#[cfg(unix)]
fn write_executable_script(path: &Path, contents: &str) {
    std::fs::write(path, contents).unwrap();
    let mut perms = std::fs::metadata(path).unwrap().permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(path, perms).unwrap();
}

fn write_acp_fixture(
    tmpdir: &Path,
    filename: &str,
    session_id: &str,
    start_hook: &str,
    session_new: &str,
    prompt_body: &str,
) -> String {
    let script = tmpdir.join(filename);
    let marker = tmpdir.join("markers.jsonl");
    let code = ACP_FIXTURE_PREAMBLE
        .replace("__MARKER__", &format!("{:?}", marker.to_string_lossy()))
        .replace("__SESSION__", &format!("{session_id:?}"))
        .replace("__START_HOOK__", start_hook)
        .replace("__SESSION_NEW__", session_new)
        .replace("__PROMPT_BODY__", prompt_body);
    write_executable_script(&script, &code);
    script.to_string_lossy().into_owned()
}

const RESUME_SESSION_NEW: &str = r#"resume_session_id = params.get("resumeSessionId")
if resume_session_id is None:
    resume_session_id = params.get("config", {}).get("resumeSessionId")
mark({"event": "session_new", "cwd": cwd, "resumeSessionId": resume_session_id, "actualSessionId": actual_session_id})"#;

const REUSE_PROMPT_BODY: &str = r#"    prompt = msg.get("params", {}).get("prompt", "")
    mark({"event": "prompt", "turn": turn, "prompt": prompt})
    if turn == 1:
        send({"jsonrpc": "2.0", "method": "session/update", "params": {"update": {"sessionUpdate": "agent_message_chunk", "content": "first turn completed"}}})
    else:
        send({"jsonrpc":"2.0","method":"session/update","params":{"sessionId":actual_session_id,"update":{"kind":"usage","usage":{"input_tokens":37,"cached_input_tokens":9}}}})
        if os.path.exists(os.path.join(cwd,"interrupt-continuation")):
            sys.exit(42)
        with open(os.path.join(cwd, "p086-second-turn.txt"), "w") as f:
            f.write("continuation wrote this file\n")
        send({"jsonrpc": "2.0", "method": "session/update", "params": {"update": {"sessionUpdate": "agent_message_chunk", "content": "continuation turn ran ./scripts/test-gate.sh proposal-086 passed"}}})
    send({"jsonrpc": "2.0", "id": msg["id"], "result": {"stopReason": "end_turn", "sessionId": actual_session_id}})"#;

const RESURRECTION_PROMPT_BODY: &str = r#"    prompt_obj = msg.get("params", {}).get("prompt", "")
    if isinstance(prompt_obj, list):
        prompt = "\n".join(p.get("text", "") if isinstance(p, dict) else str(p) for p in prompt_obj)
    elif isinstance(prompt_obj, dict):
        prompt = prompt_obj.get("text", json.dumps(prompt_obj, sort_keys=True))
    else:
        prompt = str(prompt_obj)
    mark({"event": "prompt", "prompt": prompt})
    fields = {}
    for key, prefix in [
        ("marker", "- Prompt turn marker id: "),
        ("req", "- Request fingerprint sha256: "),
        ("stage", "- Stage execution id: "),
        ("agent", "- Agent execution id: "),
        ("psid", "- Provider session id: "),
    ]:
        fields[key] = next((l.split(": ", 1)[1] for l in prompt.splitlines() if l.startswith(prefix)), "")
    send({"jsonrpc":"2.0","method":"session/update","params":{"sessionId":actual_session_id,"update":{"kind":"usage","usage":{"input_tokens":37,"cached_input_tokens":9}}}})
    with open(os.path.join(cwd, "p086-resurrection-turn.txt"), "w") as f:
        f.write("resurrection continuation wrote this file\n")
    content = (
        f"resurrection turn marker {fields['marker']} request {fields['req']} "
        f"stage {fields['stage']} agent {fields['agent']} provider_session {fields['psid']} "
        "ran ./scripts/test-gate.sh proposal-086 passed"
    )
    send({"jsonrpc": "2.0", "method": "session/update", "params": {"update": {"sessionUpdate": "agent_message_chunk", "content": content}}})
    send({"jsonrpc": "2.0", "id": msg["id"], "result": {"stopReason": "end_turn", "sessionId": actual_session_id}})"#;

const UNCORRELATED_PROMPT_BODY: &str = r#"    prompt = msg.get("params", {}).get("prompt", "")
    mark({"event": "prompt", "prompt": prompt})
    with open(os.path.join(cwd, "p086-resurrection-turn.txt"), "w") as f:
        f.write("uncorrelated resurrection continuation wrote this file\n")
    send({"jsonrpc": "2.0", "method": "session/update", "params": {"update": {"sessionUpdate": "agent_message_chunk", "content": "uncorrelated resurrection turn ran ./scripts/test-gate.sh proposal-086 passed"}}})
    send({"jsonrpc": "2.0", "id": msg["id"], "result": {"stopReason": "end_turn", "sessionId": actual_session_id}})"#;

const LOST_TERMINAL_PROMPT_BODY: &str = r#"    mark({"event": "prompt_then_drop"})
    sys.exit(42)"#;

fn make_resurrection_script(tmpdir: &Path, session_id: &str, start_hook: &str) -> String {
    write_acp_fixture(
        tmpdir,
        &format!("p086_acp_resurrection_{session_id}.py"),
        session_id,
        start_hook,
        RESUME_SESSION_NEW,
        RESURRECTION_PROMPT_BODY,
    )
}

fn continuation_catalog_snapshot_json() -> String {
    serde_json::json!({
        "agents": [{
            "id": "code_writer",
            "continuation_capability": {
                "enabled": true,
                "allowed_triggers": ["operator_mcp", "lead_auto"],
                "live_handle_continuation": {
                    "enabled": true,
                    "require_no_unresolved_side_effects": true
                },
                "provider_session_resurrection": {
                    "enabled": true,
                    "allowed_triggers": ["operator_mcp"],
                    "require_recorded_provider_session_id": true,
                    "fail_closed_when_unsupported": true
                }
            }
        }]
    })
    .to_string()
}

async fn test_pool() -> sqlx::PgPool {
    let pool = crate::pg_fixture::open("")
        .await
        .expect("isolated PostgreSQL owner");
    db::writer::register_shared_writer(&pool, Arc::new(db::writer::DbWriter::new(pool.clone())))
        .await
        .expect("register shared writer");
    pool
}

async fn process_due_item(
    executor: &BackgroundExecutor,
    pool: &sqlx::PgPool,
) -> anyhow::Result<bool> {
    sqlx::query("UPDATE work_items SET scheduled_at = $1 WHERE status = 'pending'")
        .bind((Utc::now() - chrono::Duration::seconds(2)).to_rfc3339())
        .execute(pool)
        .await?;
    executor.process_next_item().await
}

async fn seed_run_with_completed_code_writer(
    pool: &sqlx::PgPool,
    workspace_root: &str,
) -> (RunId, StageExecutionId, AgentExecutionId) {
    let now = Utc::now();
    let (idea_id, run_id) = (IdeaId::new(), RunId::new());
    let (stage_execution_id, agent_execution_id) = (StageExecutionId::new(), AgentExecutionId::new());
    let workflow_snapshot_json = serde_json::json!({
        "id": "wf-p086",
        "initial_state": "state_10_implementation_refined",
        "states": { "state_10_implementation_refined": { "owner": "code_writer" } }
    })
    .to_string();
    let catalog_snapshot_json = continuation_catalog_snapshot_json();
    let sha = |s: &str| db::evidence_spool::sha256_hex(s.as_bytes());

    ideas::insert(
        pool,
        &Idea {
            id: idea_id,
            title: "P086 continuation e2e".into(),
            workspace_root_path: Some(workspace_root.to_string()),
            created_at: now,
            archived_at: None,
            ..crate::test_records::test_idea()
        },
    )
    .await
    .unwrap();
    runs::insert(
        pool,
        &Run {
            id: run_id,
            workflow_id: "wf-p086".into(),
            workflow_title: "P086 Workflow".into(),
            workspace_root: workspace_root.to_string(),
            artifact_root: workspace_root.to_string(),
            started_at: now,
            current_state: Some("state_10_implementation_refined".into()),
            worktree_root: Some(workspace_root.to_string()),
            workflow_snapshot_hash: Some(sha(&workflow_snapshot_json)),
            catalog_snapshot_hash: Some(sha(&catalog_snapshot_json)),
            workflow_snapshot_json: Some(workflow_snapshot_json),
            catalog_snapshot_json: Some(catalog_snapshot_json),
            chainworks_meta_root: Some(format!("{workspace_root}/.chainworks/runs/{run_id}")),
            ..crate::test_records::test_run(idea_id)
        },
    )
    .await
    .unwrap();
    stages::insert(
        pool,
        &StageExecution {
            id: stage_execution_id,
            stage_id: "state_10_implementation_refined".into(),
            label: "Implementation refined".into(),
            status: StageStatus::Completed,
            settlement_kind: Some(StageSettlementKind::Completed),
            started_at: now,
            completed_at: Some(now),
            owner_agent: Some("code_writer".into()),
            provider: Some("claude".into()),
            model: Some("fixture-model".into()),
            ..crate::test_records::test_stage(run_id)
        },
    )
    .await
    .unwrap();

    let lineage = SessionLineage {
        id: "lineage-p086".into(),
        lineage_id: "lineage-p086".into(),
        session_family_id: Some("code_writer".into()),
        active_generation_id: Some("p086-generation".into()),
        created_at: now,
        closed_at: None,
        ..crate::test_records::test_lineage(run_id.to_string())
    };
    sessions::insert_lineage(pool, &lineage).await.unwrap();
    sessions::insert_generation(
        pool,
        &SessionGeneration {
            id: "p086-generation".into(),
            lineage_id: lineage.id.clone(),
            generation: 1,
            invocation_owner_key: "code_writer".into(),
            provider_session_id: Some("fixture-session-reuse".into()),
            binding_fingerprint: "c".repeat(64),
            working_directory: workspace_root.to_string(),
            workspace_mode: "write".into(),
            runtime_provider: "claude".into(),
            runtime_model: "fixture-model".into(),
            turn_count: 1,
            created_at: now,
            last_activity_at: Some(now),
            ended_at: None,
            ..crate::test_records::test_generation()
        },
    )
    .await
    .unwrap();
    agent_executions::insert(
        pool,
        &AgentExecution {
            id: agent_execution_id,
            model: Some("fixture-model".into()),
            started_at: now,
            completed_at: Some(now),
            status: AgentStatus::Completed,
            session_lineage_id: Some(lineage.id),
            session_generation_id: Some("p086-generation".into()),
            invocation_owner_key: Some("code_writer".into()),
            session_reuse_scope: Some("same_agent_family_within_run".into()),
            session_family_id: Some("code_writer".into()),
            session_reuse_disposition: Some("reused".into()),
            backend_profile_id: Some("claude_code_writer".into()),
            owner_kind: Some("stage_execution".into()),
            owner_id: Some(stage_execution_id.to_string()),
            ..crate::test_records::test_execution(Some(stage_execution_id))
        },
    )
    .await
    .unwrap();
    db::repos::work_items::enqueue(
        pool,
        &db::work_item::WorkItem {
            id: format!("source-invoke:{agent_execution_id}"),
            kind: db::work_item::WorkItemKind::InvokeAgent,
            payload_json: serde_json::json!({
                "run_id": run_id.to_string(),
                "stage_execution_id": stage_execution_id.to_string(),
                "agent_id": "code_writer",
                "p058_claimed": { "agent_execution_id": agent_execution_id.to_string() },
                "prompt": "first turn"
            })
            .to_string(),
            status: db::work_item::WorkItemStatus::Completed,
            run_id: Some(run_id),
            stage_id: Some("state_10_implementation_refined".into()),
            created_at: now,
            scheduled_at: now,
            attempt_count: 1,
            last_error: None,
        },
    )
    .await
    .unwrap();

    (run_id, stage_execution_id, agent_execution_id)
}

async fn enable_review_usage(
    pool: &sqlx::PgPool,
    run: RunId,
    stage: StageExecutionId,
    agent: AgentExecutionId,
    prior_ledger: bool,
) {
    use db::repos::review_source_access::{admit_provider_release, Recipient};
    let frozen: String = sqlx::query_scalar("SELECT workflow_snapshot_json FROM runs WHERE id=$1")
        .bind(run.to_string())
        .fetch_one(pool)
        .await
        .unwrap();
    let mut snapshot: serde_json::Value = serde_json::from_str(&frozen).unwrap();
    snapshot["workflow"]["review_context_contract_version"] = serde_json::json!("v1");
    let frozen = snapshot.to_string();
    sqlx::query("UPDATE runs SET workflow_snapshot_json=$1,workflow_snapshot_hash=$2 WHERE id=$3")
        .bind(&frozen)
        .bind(db::evidence_spool::sha256_hex(frozen.as_bytes()))
        .bind(run.to_string())
        .execute(pool)
        .await
        .unwrap();
    admit_provider_release(
        pool,
        &Recipient::Agent {
            run_id: run,
            stage_execution_id: stage.to_string(),
            role_id: "code_writer".into(),
            agent_execution_id: agent.to_string(),
        },
        &[],
    )
    .await
    .unwrap();
    sqlx::query("UPDATE work_items SET payload_json=(payload_json::jsonb||jsonb_build_object('workflow_output_execution',$1::text,'workflow_output_generation',12,'p113_reviewer_assignment.review_pass_id','pass-12'))::text WHERE id=$2")
        .bind(agent.to_string())
        .bind(format!("source-invoke:{agent}"))
        .execute(pool)
        .await
        .unwrap();
    if prior_ledger {
        sqlx::query("INSERT INTO review_provider_calls (agent_execution_id,call_key,run_id,review_pass_id,input_generation,started_at_us,send_state,sent_at_us,send_evidence,provider_status) VALUES ($1,'primary',$2,'pass-12',12,1,'sent',1,'prompt_flushed','completed')")
            .bind(agent.to_string())
            .bind(run.to_string())
            .execute(pool)
            .await
            .unwrap();
    }
}

async fn assert_continuation_usage_after_redelivery(
    executor: &BackgroundExecutor,
    pool: &sqlx::PgPool,
    run: RunId,
    agent: AgentExecutionId,
    id: &str,
    prior_ledger: bool,
    interrupted: bool,
) {
    use db::work_item::{WorkItem, WorkItemKind, WorkItemStatus};
    let now = Utc::now();
    let payload: String = sqlx::query_scalar("SELECT payload_json FROM work_items WHERE kind='process_continuation' AND forge.field(payload_json,'$.continuation_id')=$1 LIMIT 1")
        .bind(id)
        .fetch_one(pool)
        .await
        .unwrap();
    db::repos::work_items::enqueue(
        pool,
        &WorkItem {
            id: format!("redelivery:{id}"),
            kind: WorkItemKind::ProcessContinuation,
            payload_json: payload,
            status: WorkItemStatus::Pending,
            run_id: None,
            stage_id: None,
            created_at: now,
            scheduled_at: now,
            attempt_count: 0,
            last_error: None,
        },
    )
    .await
    .unwrap();
    assert!(process_due_item(executor, pool).await.unwrap());
    let json = db::repos::review_context::readback_json(pool, run).await.unwrap();
    let usage = &json["provider_usage"];
    assert_eq!(usage["input_tokens"], 37);
    assert_eq!(usage["cached_input_tokens"], 9);
    assert!(usage["output_tokens"].is_null());
    assert_eq!(usage["call_count"], 1 + i64::from(prior_ledger));
    let key = format!("p086:{id}");
    let call = usage["calls"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["call_key"] == key)
        .expect("continuation ledger identity");
    assert_eq!(call["agent_execution_id"], agent.to_string());
    assert_eq!(call["input_generation"], 12);
    assert_eq!(call["attempt_number"], 1);
    assert_eq!(call["review_pass_id"], "pass-12");
    assert!(call["duration_us"].as_i64().is_some_and(|us| us > 0));
    if interrupted {
        assert_eq!(call["provider_status"], "dispatch_error");
    }
}

async fn call_continue_work(
    server: &McpServer,
    agent_execution_id: AgentExecutionId,
    run_id: RunId,
    stage_execution_id: StageExecutionId,
    mode: &str,
    idempotency_key: &str,
) -> String {
    let (instruction, blocker) = if mode == "live_handle_continuation" {
        (
            "Continue the same live ACP session and report test-gate evidence.",
            "need live continuation proof",
        )
    } else {
        (
            "Continue from the recorded provider session and report test-gate evidence.",
            "need provider session resurrection proof",
        )
    };
    let req = JsonRpcRequest {
        jsonrpc: "2.0".into(),
        id: Some(serde_json::json!(1)),
        method: "tools/call".into(),
        params: Some(serde_json::json!({
            "name": "agents.continue_work",
            "arguments": {
                "agent_execution_id": agent_execution_id.to_string(),
                "run_id": run_id.to_string(),
                "stage_execution_id": stage_execution_id.to_string(),
                "session_generation_id": "p086-generation",
                "provider_session_id": "fixture-session-reuse",
                "mode": mode,
                "trigger_kind": "operator_mcp",
                "idempotency_key": idempotency_key,
                "operator_instruction": instruction,
                "max_turns": 2,
                "max_wall_clock_seconds": 120,
                "blockers": [blocker]
            }
        })),
    };
    let principal = auth::Principal::new("test-operator", auth::PrincipalClass::Operator);
    let response = server.handle_request(req, &principal).await;
    assert!(response.error.is_none(), "MCP error: {:?}", response.error);
    let result = response.result.expect("tools/call result");
    let admitted: serde_json::Value =
        serde_json::from_str(result["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(admitted["outcome"], "accepted");
    admitted["continuation_id"].as_str().unwrap().to_string()
}

struct P086Harness {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    pool: sqlx::PgPool,
    acp: Arc<AcpRuntimeManager>,
    server: McpServer,
    executor: BackgroundExecutor,
    run_id: RunId,
    stage_id: StageExecutionId,
    agent_id: AgentExecutionId,
}

impl P086Harness {
    async fn new(script_fn: impl FnOnce(&Path) -> String) -> Self {
        let pool = test_pool().await;
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let script = script_fn(&root);
        let adapter = Arc::new(ClaudeAgentAdapter::new_with_binary(script)) as Arc<dyn AcpAdapter>;
        let acp = Arc::new(AcpRuntimeManager::new_with_adapters(vec![adapter]));
        let events = event_bus::new_bus(64);
        let queue = WorkQueue::new(pool.clone());
        let orchestrator = Arc::new(Orchestrator::new(pool.clone(), events.clone(), queue.clone()));
        let handler = Arc::new(CommandHandler::new(pool.clone(), events.clone(), queue.clone()));
        let server = McpServer::new(pool.clone(), handler, auth::PrincipalTable::test_fixture())
            .with_acp_runtime(Arc::clone(&acp));
        let executor = BackgroundExecutor::new(pool.clone(), queue, orchestrator, acp.clone(), events);
        let (run_id, stage_id, agent_id) =
            seed_run_with_completed_code_writer(&pool, root.to_str().unwrap()).await;
        Self { _tmp: tmp, root, pool, acp, server, executor, run_id, stage_id, agent_id }
    }

    async fn admit(&self, mode: &str, key: &str) -> String {
        call_continue_work(&self.server, self.agent_id, self.run_id, self.stage_id, mode, key).await
    }

    async fn run_due(&self) {
        let markers_path = self.root.join("markers.jsonl");
        let processed = timeout(Duration::from_secs(10), process_due_item(&self.executor, &self.pool))
            .await
            .unwrap_or_else(|_| {
                panic!(
                    "P086 worker timed out; markers:\n{}",
                    std::fs::read_to_string(&markers_path).unwrap_or_else(|e| e.to_string())
                )
            })
            .unwrap();
        assert!(processed);
    }

    fn markers(&self) -> String {
        std::fs::read_to_string(self.root.join("markers.jsonl")).unwrap()
    }

    async fn continuation(&self, id: &str) -> agent_work_continuations::ContinuationRecord {
        agent_work_continuations::find_by_id(&self.pool, id)
            .await
            .unwrap()
            .expect("continuation row")
    }

    async fn artifact_json(&self, id: &Option<String>) -> (domain::artifact::Artifact, serde_json::Value) {
        let art = artifacts::find_by_id(&self.pool, id.as_ref().unwrap().parse().unwrap())
            .await
            .unwrap()
            .expect("artifact row");
        let json = serde_json::from_str(&std::fs::read_to_string(&art.file_path).unwrap()).unwrap();
        (art, json)
    }

    async fn phase(&self, id: &str) -> String {
        sqlx::query_scalar("SELECT resurrection_phase FROM agent_work_continuations WHERE id = $1")
            .bind(id)
            .fetch_one(&self.pool)
            .await
            .unwrap()
    }
}

#[cfg(unix)]
#[tokio::test]
async fn p049_resurrection_missing_snapshot_never_launches_provider() {
    let h = P086Harness::new(|root| {
        make_resurrection_script(root, "fixture-session-reuse", "mark({'event': 'process_started'})")
    })
    .await;
    let source = h.root.join("source.md");
    std::fs::write(&source, "necessary input").unwrap();
    let workspace = h.root.to_str().unwrap();
    let mut builder = acp::input_context::InputContextBuilder::new(workspace, h.run_id, 0);
    builder
        .artifact_context("proposal", source.to_str().unwrap(), source.to_str().unwrap())
        .unwrap();
    let prompt = builder.finish("first turn".into()).unwrap();
    let manifest: serde_json::Value = serde_json::from_str(
        prompt.lines().next().unwrap().strip_prefix("CHAINWORKS_INPUT_MANIFEST_V1 ").unwrap(),
    )
    .unwrap();
    std::fs::remove_file(manifest["artifacts"][0]["path"].as_str().unwrap()).unwrap();
    sqlx::query("UPDATE work_items SET payload_json = (payload_json::jsonb||jsonb_build_object('prompt',$1::text))::text WHERE id = $2")
        .bind(prompt)
        .bind(format!("source-invoke:{}", h.agent_id))
        .execute(&h.pool)
        .await
        .unwrap();
    let id = h.admit("provider_session_resurrection", "01890f3d-7df9-7cc8-98c4-dc0c0c073989").await;
    h.run_due().await;
    assert!(!h.root.join("markers.jsonl").exists(), "input failure must precede launch");
    let row = h.continuation(&id).await;
    assert_eq!(row.status, "failed");
    assert!(row.failure_reason.as_deref().unwrap_or("").contains("input_context"), "{row:?}");
}

#[cfg(unix)]
#[tokio::test]
async fn p086_mcp_continue_work_reuses_live_acp_session_and_materializes_terminal_artifacts() {
    run_reused_continuation(false).await;
}

#[cfg(unix)]
#[tokio::test]
async fn p086_mcp_continue_work_interrupted_preserves_received_usage() {
    run_reused_continuation(true).await;
}

async fn run_reused_continuation(interrupted: bool) {
    let h = P086Harness::new(|root| {
        write_acp_fixture(
            root,
            "p086_acp_reuse.py",
            "fixture-session-reuse",
            "",
            r#"mark({"event": "session_new", "cwd": cwd})"#,
            REUSE_PROMPT_BODY,
        )
    })
    .await;
    enable_review_usage(&h.pool, h.run_id, h.stage_id, h.agent_id, true).await;
    if interrupted {
        std::fs::write(h.root.join("interrupt-continuation"), b"1").unwrap();
    }
    let ws = h.root.to_string_lossy().into_owned();
    let first = h
        .acp
        .start_session(ExecutionRequest {
            run_id: h.run_id,
            stage_execution_id: Some(h.stage_id.to_string()),
            stage_id: "state_10_implementation_refined".into(),
            attempt_number: 1,
            agent_execution_id: Some(h.agent_id),
            agent_id: "code_writer".into(),
            provider: "claude".into(),
            model: Some("fixture-model".into()),
            effort: None,
            workspace_root: ws.clone(),
            prompt: "first turn".into(),
            worktree_root: Some(ws.clone()),
            worktree_write_enabled: true,
            worktree_strategy: None,
            expected_output_paths: Vec::new(),
            expected_outputs: Vec::new(),
            keep_session_alive: true,
            reuse_existing_session: false,
            session_generation_id: Some("p086-generation".into()),
            provider_session_id: None,
            provider_runtime_home: None,
            mcp_servers: Vec::new(),
            chainworks_meta_root: Some(format!("{ws}/.chainworks/runs/{}", h.run_id)),
            legacy_broad_discovery_policy: domain::discovery::LegacyBroadDiscoveryPolicy::Disabled,
            xcode_shim_injection_signal: false,
            requires_xcode_host_execution: false,
            owner_kind: "stage_execution".into(),
            owner_id: Some(h.stage_id.to_string()),
            origin_stage_id: None,
            origin_stage_execution_id: None,
            mediation_record_id: None,
            toolchain_home: None,
            toolchain_go_scope_enabled: false,
            approved_metadata_root: None,
            p079_repair_canonical_paths: None,
            input_manifest: None,
        })
        .await
        .unwrap();
    assert_eq!(first.status, AgentStatus::Completed);
    assert_eq!(first.provider_session_id.as_deref(), Some("fixture-session-reuse"));

    let id = h.admit("live_handle_continuation", "01890f3d-7df9-7cc8-98c4-dc0c0c073981").await;
    let pending_kind: String = sqlx::query_scalar(
        "SELECT kind FROM work_items WHERE status='pending' ORDER BY created_at DESC LIMIT 1",
    )
    .fetch_one(&h.pool)
    .await
    .unwrap();
    assert_eq!(pending_kind, "process_continuation");
    h.run_due().await;

    let markers = h.markers();
    assert_eq!(markers.lines().filter(|l| l.contains(r#""event": "session_new""#)).count(), 1);
    assert_eq!(markers.lines().filter(|l| l.contains(r#""event": "prompt""#)).count(), 2);
    assert!(markers.contains("# P086 Continuation Mode Reset"));

    let row = h.continuation(&id).await;
    assert_continuation_usage_after_redelivery(&h.executor, &h.pool, h.run_id, h.agent_id, &id, true, interrupted).await;
    if interrupted {
        assert_eq!(row.status, "failed");
        return;
    }
    assert_eq!(row.status, "succeeded");
    for field in [
        &row.canonical_request_artifact_id,
        &row.attach_receipt_artifact_id,
        &row.response_artifact_id,
        &row.result_or_no_progress_artifact_id,
        &row.evidence_bundle_artifact_id,
        &row.worktree_readback_artifact_id,
        &row.continuation_report_artifact_id,
    ] {
        assert!(field.is_some());
    }
    let ledger_kinds: Vec<String> = sqlx::query_scalar(
        "SELECT side_effect_kind FROM agent_external_side_effect_ledger WHERE continuation_id = $1 ORDER BY sequence_number ASC",
    )
    .bind(&id)
    .fetch_all(&h.pool)
    .await
    .unwrap();
    assert_eq!(ledger_kinds, vec!["provider_session_attach", "runtime_lease", "worktree_lease", "provider_send"]);

    let (resp_art, resp_json) = h.artifact_json(&row.response_artifact_id).await;
    assert_eq!(resp_art.contract_id, "continuation_response_snapshot_v1");
    assert_eq!(resp_json["payload"]["response_artifact_id"].as_str(), row.response_artifact_id.as_deref());
    assert_eq!(resp_json["payload"]["reused_existing_session"], true);

    let (res_art, res_json) = h.artifact_json(&row.result_or_no_progress_artifact_id).await;
    assert_eq!(res_art.contract_id, "continuation_result_v1");
    assert!(res_json["payload"]["tests_or_gates"].as_array().unwrap().iter().any(|r| {
        r["name"] == "test-gate"
            && r["status"] == "passed"
            && r["detail"].as_str().is_some_and(|d| d.contains("proposal-086"))
    }));

    let (ev_art, ev_json) = h.artifact_json(&row.evidence_bundle_artifact_id).await;
    assert_eq!(ev_art.contract_id, "agent_continuation_evidence_bundle_v1");
    assert_eq!(ev_json["payload"]["reused_existing_session"], true);
    assert_eq!(ev_json["payload"]["provider_session_id"], "fixture-session-reuse");
    h.acp.close_session("p086-generation").await.unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn p086_mcp_continue_work_resurrects_provider_session_and_records_v2_receipt() {
    let h = P086Harness::new(|root| make_resurrection_script(root, "fixture-session-reuse", "")).await;
    enable_review_usage(&h.pool, h.run_id, h.stage_id, h.agent_id, false).await;
    let id = h.admit("provider_session_resurrection", "01890f3d-7df9-7cc8-98c4-dc0c0c073982").await;
    h.run_due().await;
    let markers = h.markers();
    assert!(markers.contains(r#""resumeSessionId": "fixture-session-reuse""#));
    assert!(markers.contains("# P086 Continuation Mode Reset"));
    assert_eq!(markers.lines().filter(|l| l.contains(r#""event": "session_new""#)).count(), 1);
    assert_eq!(markers.lines().filter(|l| l.contains(r#""event": "prompt""#)).count(), 1);
    assert_continuation_usage_after_redelivery(&h.executor, &h.pool, h.run_id, h.agent_id, &id, false, false).await;

    let row = h.continuation(&id).await;
    assert_eq!((row.mode.as_str(), row.status.as_str()), ("provider_session_resurrection", "succeeded"));
    for field in [
        &row.canonical_request_artifact_id,
        &row.attach_receipt_artifact_id,
        &row.response_artifact_id,
        &row.result_or_no_progress_artifact_id,
    ] {
        assert!(field.is_some());
    }
    let receipt = p086_resurrection_raw_receipts::find_by_continuation_id(&h.pool, &id)
        .await
        .unwrap()
        .expect("raw v2 receipt");
    let rj: serde_json::Value = serde_json::from_str(&receipt.raw_receipt_json).unwrap();
    assert_eq!(rj["schema_version"], 2);
    assert_eq!(rj["requested_provider_session_id"], "fixture-session-reuse");
    assert_eq!(rj["actual_provider_session_id"], "fixture-session-reuse");
    assert_eq!(rj["resurrection_phase"], "completed");
    assert!(rj["prompt_sent_at"].as_str().is_some_and(|v| !v.is_empty()));
    assert_eq!(h.phase(&id).await, "completed");
}

#[cfg(unix)]
#[tokio::test]
async fn p086_resurrection_rejects_uncorrelated_terminal_response() {
    let h = P086Harness::new(|root| {
        write_acp_fixture(
            root,
            "p086_acp_resurrection_uncorrelated_fixture-session-reuse.py",
            "fixture-session-reuse",
            "",
            RESUME_SESSION_NEW,
            UNCORRELATED_PROMPT_BODY,
        )
    })
    .await;
    let id = h.admit("provider_session_resurrection", "01890f3d-7df9-7cc8-98c4-dc0c0c073984").await;
    h.run_due().await;
    assert!(h.markers().contains(r#""event": "prompt""#));
    let row = h.continuation(&id).await;
    assert_eq!((row.status.as_str(), row.failure_reason.as_deref()), ("failed", Some("terminal_response_uncorrelated")));
    let (_, resp_json) = h.artifact_json(&row.response_artifact_id).await;
    assert_eq!(resp_json["payload"]["status"], "failed");
    assert!(resp_json["payload"]["provider_status"].is_null());
    let (np_art, np_json) = h.artifact_json(&row.result_or_no_progress_artifact_id).await;
    assert_eq!(np_art.contract_id, "continuation_no_progress_report_v1");
    assert_eq!(np_json["payload"]["no_progress_reason"], "terminal_response_uncorrelated");
    assert_eq!(h.phase(&id).await, "failed_closed");
}

#[cfg(unix)]
#[tokio::test]
async fn p086_resurrection_fail_closes_when_attach_receipt_persistence_fails() {
    let h = P086Harness::new(|root| make_resurrection_script(root, "fixture-session-reuse", "")).await;
    let id = h.admit("provider_session_resurrection", "01890f3d-7df9-7cc8-98c4-dc0c0c073985").await;
    sqlx::query("DROP TABLE p086_resurrection_raw_receipts").execute(&h.pool).await.unwrap();
    h.run_due().await;
    let markers = h.markers();
    assert!(markers.contains(r#""event": "session_new""#));
    assert!(markers.contains(r#""event": "close""#));
    assert!(!markers.contains(r#""event": "prompt""#));
    let row = h.continuation(&id).await;
    assert_eq!((row.status.as_str(), row.failure_reason.as_deref()), ("failed", Some("attach_receipt_persist_failed")));
    assert!(row.attach_receipt_artifact_id.is_none());
    assert_eq!(h.phase(&id).await, "failed_closed");
}

#[cfg(unix)]
#[tokio::test]
async fn p086_resurrection_records_claude_session_store_recovery_in_raw_receipt() {
    let h = P086Harness::new(|root| {
        write_acp_fixture(
            root,
            "p086_acp_resurrection_lost_terminal_fixture-session-reuse.py",
            "fixture-session-reuse",
            "",
            RESUME_SESSION_NEW,
            LOST_TERMINAL_PROMPT_BODY,
        )
    })
    .await;
    let id = h.admit("provider_session_resurrection", "01890f3d-7df9-7cc8-98c4-dc0c0c073986").await;
    let continuation = h.continuation(&id).await;
    let recovered_text = format!(
        "p086-prompt-turn:{id}:provider_session_attach {} {} {} fixture-session-reuse CHAINWORKS_OUTPUT {{\"continuation\":\"recovered\"}} ./scripts/test-gate.sh proposal-086 passed",
        continuation.request_fingerprint_sha256,
        continuation.stage_execution_id,
        continuation.agent_execution_id
    );
    let session_line = serde_json::json!({
        "type": "assistant",
        "message": {
            "id": "msg-recovered-p086",
            "stop_reason": "end_turn",
            "content": [{ "type": "text", "text": recovered_text }]
        }
    });
    let claude_root = h.root.join("claude-projects");
    let transcript = claude_root.join("-workspace").join("fixture-session-reuse.jsonl");
    std::fs::create_dir_all(transcript.parent().unwrap()).unwrap();
    std::fs::write(&transcript, format!("{session_line}\n")).unwrap();
    std::env::set_var("CHAINWORKS_CLAUDE_SESSION_STORE_ROOT", claude_root.to_string_lossy().as_ref());
    h.run_due().await;
    std::env::remove_var("CHAINWORKS_CLAUDE_SESSION_STORE_ROOT");
    assert!(h.markers().contains(r#""event": "prompt_then_drop""#));
    assert_eq!(h.continuation(&id).await.status, "succeeded");
    let receipt = p086_resurrection_raw_receipts::find_by_continuation_id(&h.pool, &id)
        .await
        .unwrap()
        .expect("raw v2 receipt");
    let rj: serde_json::Value = serde_json::from_str(&receipt.raw_receipt_json).unwrap();
    assert_eq!(rj["session_store_recovery_result"], "recovered_task_complete");
    assert_eq!(rj["session_store_transcript_path"], transcript.to_string_lossy().as_ref());
    assert_eq!(rj["session_store_ownership_source"], "provider_session_id");
    assert_eq!(rj["session_store_transcript_digest"].as_str().map(str::len), Some(64));
    assert!(rj["session_store_read_at"].as_str().is_some());
}

#[cfg(unix)]
#[tokio::test]
async fn p086_mcp_continue_work_rejects_resurrection_identity_mismatch_before_prompt() {
    let h = P086Harness::new(|root| make_resurrection_script(root, "different-session", "")).await;
    let id = h.admit("provider_session_resurrection", "01890f3d-7df9-7cc8-98c4-dc0c0c073983").await;
    h.run_due().await;
    assert!(!h.markers().contains(r#""event": "prompt""#));
    let row = h.continuation(&id).await;
    assert_eq!((row.status.as_str(), row.failure_reason.as_deref()), ("failed", Some("actual_session_mismatch")));
    assert!(p086_resurrection_raw_receipts::find_by_continuation_id(&h.pool, &id).await.unwrap().is_none());
    assert_eq!(h.phase(&id).await, "failed_closed");
}

#[cfg(test)]
mod pg_fixture {
    include!(concat!(env!("CARGO_MANIFEST_DIR"), "/../db/src/test_postgres.rs"));
}
