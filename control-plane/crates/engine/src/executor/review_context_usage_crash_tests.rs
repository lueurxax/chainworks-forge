use super::*;
use anyhow::Context;
use std::{
    os::unix::{fs::PermissionsExt, process::ExitStatusExt},
    path::Path,
    time::Duration,
};

async fn open_db(root: &Path) -> Result<PgPool> {
    let url = format!("{}", root.join("run.sqlite").display());
    let pool = crate::pg_fixture::open(&url).await?;
    db::writer::register_shared_writer(&pool, Arc::new(db::writer::DbWriter::new(pool.clone())))
        .await?;
    Ok(pool)
}

fn provider(root: &Path) -> Result<()> {
    let script = root.join("provider.py");
    std::fs::write(
        &script,
        r#"#!/usr/bin/env python3
import sys, json, pathlib
root=pathlib.Path(__file__).parent
def send(message):
    print(json.dumps(dict(jsonrpc="2.0",**message)),flush=True)
def usage(fields):
    send({"method":"session/update","params":{"update":{"kind":"usage","usage":fields}}})
for line in sys.stdin:
    msg=json.loads(line)
    method=msg.get("method")
    if method=="session/prompt":
        if (root/"multiple-messages").exists():
            def sdk(message):
                send({"method":"_claude/sdkMessage","params":{"sessionId":"fixture","message":message}})
            for ident,token_in,token_out in [("A",22,8),("B",17,5)]:
                sdk({"type":"stream_event","event":{"type":"message_start","message":{"id":ident,"usage":{"input_tokens":token_in}}}})
                sdk({"type":"stream_event","event":{"type":"message_delta","usage":{"output_tokens":token_out}}})
                sdk({"type":"stream_event","event":{"type":"message_stop"}})
                sdk({"type":"assistant","message":{"id":ident,"usage":{"input_tokens":token_in,"output_tokens":token_out},"content":[{"type":"tool_use","input":{"output_tokens":90000}}]}})
            # An assistant snapshot can repeat an already closed message.
            sdk({"type":"assistant","message":{"id":"A","usage":{"output_tokens":8}}})
            if (root/"prompt-total").exists():
                sdk({"type":"result","usage":{"input_tokens":43,"output_tokens":17}})
                send({"id":msg["id"],"result":{"stopReason":"end_turn","usage":{"outputTokens":16}}})
                continue
            sys.exit(42)
        elif (root/"retry").exists():
            usage({"input_tokens":11,"output_tokens":5})
            send({"id":msg["id"],"result":{"stopReason":"end_turn","sessionId":"fixture","usage":{"input_tokens":2}}})
        else:
            usage({"input_tokens":22})
            false_counts={"input_tokens":90000,"output_tokens":88000,"cached_input_tokens":77000,"token_count":99000}
            send({"method":"_claude/sdkMessage","params":{"sessionId":"fixture","message":{"type":"stream_event","event":{"type":"content_block_start","content_block":{"type":"tool_use","name":"Write","input":false_counts}}}}})
            send({"method":"session/update","params":{"sessionId":"fixture","update":{"sessionUpdate":"tool_call_update","kind":"usage","usage":false_counts,"rawOutput":{"usage":false_counts}}}})
            send({"method":"session/update","params":{"sessionId":"other","update":{"kind":"usage","usage":false_counts}}})
            send({"id":"not-the-active-prompt","result":{"usage":false_counts}})
            send({"method":"session/update","params":{"sessionId":"fixture","update":{"kind":"usage","usage":{"nested":false_counts,"output_tokens":-5}}}})
            usage({"input_tokens":37,"cached_input_tokens":9})
            usage({"input_tokens":37,"cached_input_tokens":9})
            usage({"input_tokens":13})
            send({"id":"after-usage","method":"session/request_permission","params":{"toolCall":{"toolCallId":"fixture","title":"fixture"},"options":[{"kind":"allow_once","optionId":"ok","name":"Allow once"}]}})
    elif msg.get("id")=="after-usage":
        # The executor read every earlier frame before it could reply. Withhold
        # the terminal reply and wait for EOF when that process is killed.
        (root/"consumed").touch()
    elif "id" in msg:
        result={"protocolVersion":1} if method=="initialize" else {"sessionId":"fixture"}
        send({"id":msg["id"],"result":result})
"#,
    )?;
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700))?;
    Ok(())
}

async fn invoke(
    root: &Path,
    pool: &PgPool,
    run: RunId,
    stage: StageExecutionId,
    exec: AgentExecutionId,
) -> Result<Result<ExecutionResult>> {
    let manager = acp::AcpRuntimeManager::new_with_adapters(vec![Arc::new(
        acp::adapters::claude::ClaudeAgentAdapter::new_with_binary(
            root.join("provider.py").to_string_lossy(),
        ),
    )]);
    let req: acp::ExecutionRequest = serde_json::from_value(
        json!({"run_id":run,"stage_id":"refine",
        "stage_execution_id":stage,"agent_id":"writer","agent_execution_id":exec,"provider":"claude","workspace_root":root,"prompt":"Run the fixture"}),
    )?;
    let call = ProviderCall {
        run_id: run,
        agent_execution_id: exec,
        input_generation: Some(12),
        review_pass_id: Some("pass1".into()),
    };
    measured_call(pool, Some(&call), "primary", None, manager.execute(req)).await
}

#[tokio::test]
#[ignore = "owned child process of the usage checkpoint SIGKILL test"]
async fn usage_child() -> Result<()> {
    let root = std::env::var("CHAINWORKS_USAGE_TEST_ROOT")?;
    let root = Path::new(&root);
    let pool = open_db(root).await?;
    let (run, stage, exec): (RunId, StageExecutionId, AgentExecutionId) =
        serde_json::from_slice(&std::fs::read(root.join("ids"))?)?;
    invoke(root, &pool, run, stage, exec).await??;
    anyhow::bail!("provider unexpectedly completed before SIGKILL")
}

#[tokio::test]
async fn review_context_transport_sigkill_retains_usage_and_separate_retry() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path().canonicalize()?;
    provider(&root)?;
    let (pool, run, stage, exec) = fixture_on(open_db(&root).await?).await?;
    std::fs::write(root.join("ids"), serde_json::to_vec(&(run, stage, exec))?)?;
    pool.close().await;
    let log = std::fs::File::create(root.join("child.log"))?;
    let mut child = tokio::process::Command::new(std::env::current_exe()?)
        .args([
            "--ignored",
            "--exact",
            "executor::review_context_measurements::tests::crash::usage_child",
            "--nocapture",
        ])
        .env("CHAINWORKS_USAGE_TEST_ROOT", &root)
        .stdout(log.try_clone()?)
        .stderr(log)
        .kill_on_drop(true)
        .spawn()?;
    tokio::time::timeout(Duration::from_secs(30), async {
        while !root.join("consumed").exists() {
            if let Some(status) = child.try_wait()? {
                anyhow::bail!(
                    "child {status}: {}",
                    std::fs::read_to_string(root.join("child.log"))?
                );
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        Ok::<(), anyhow::Error>(())
    })
    .await
    .context("ACP never consumed the usage frames")??;
    let live_pool = open_db(&root).await?;
    let live = db::repos::review_context::readback_json(&live_pool, run).await?;
    live_pool.close().await;
    child.start_kill()?;
    assert_eq!(child.wait().await?.signal(), Some(libc::SIGKILL));

    assert_eq!(
        live["provider_usage"]["input_tokens"], 37,
        "tool payloads and unrelated frames must not be billed"
    );
    assert_eq!(live["provider_usage"]["cached_input_tokens"], 9);
    assert_eq!(live["provider_usage"]["output_tokens"], Value::Null);
    let reopened = open_db(&root).await?;
    let before = db::repos::review_context::readback_json(&reopened, run).await?;
    let usage = &before["provider_usage"];
    assert_eq!(
        usage["input_tokens"], 37,
        "known input usage lost on SIGKILL"
    );
    assert_eq!(usage["cached_input_tokens"], 9);
    assert_eq!(usage["output_tokens"], Value::Null);
    assert_eq!(usage["call_count"], 1);
    assert_eq!(usage["pending_calls"], 1);
    assert_eq!(usage["calls"][0]["provider_status"], Value::Null);
    assert_eq!(usage["calls"][0]["duration_us"], Value::Null);
    let duplicate = invoke(&root, &reopened, run, stage, exec)
        .await
        .expect_err("redelivery of the interrupted call must stop before provider dispatch");
    assert!(duplicate.to_string().contains("already dispatched"));
    let retry = AgentExecutionId::new();
    let next_stage = StageExecutionId::new();
    sqlx::query("INSERT INTO stage_executions(id,run_id,stage_id,label,status,started_at,attempt_number) VALUES($1,$2,'refine','refine','running','2026-12-09T00:01:00Z',2)")
        .bind(next_stage.to_string()).bind(run.to_string()).execute(&reopened).await?;
    sqlx::query("INSERT INTO agent_executions(id,stage_execution_id,agent_id,provider,status,started_at) VALUES($1,$2,'writer','claude','running','now')")
        .bind(retry.to_string()).bind(next_stage.to_string()).execute(&reopened).await?;
    std::fs::write(root.join("retry"), b"")?;
    invoke(&root, &reopened, run, next_stage, retry).await??;
    let after = db::repos::review_context::readback_json(&reopened, run).await?;
    let usage = &after["provider_usage"];
    assert_eq!(usage["input_tokens"], 48);
    assert_eq!(usage["output_tokens"], 5);
    assert_eq!(usage["cached_input_tokens"], 9);
    assert_eq!(usage["pending_calls"], 1);
    assert_eq!(usage["call_count"], 2);
    assert_eq!(usage["calls"][1]["attempt_number"], 2);
    assert_eq!(usage["calls"][1]["agent_execution_id"], retry.to_string());
    Ok(())
}

#[tokio::test]
async fn review_context_transport_usage_checkpoint_failure_holds_the_turn() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path().canonicalize()?;
    provider(&root)?;
    let (pool, run, stage, exec) = fixture_on(open_db(&root).await?).await?;
    let _reject_stream_usage=crate::pg_fixture::WriteProbe::install(&pool,"publication_guards","UPDATE",
        "NEW.relation='record_review_provider_calls' AND ((NEW.facts->>'provider_status') IS NULL AND (OLD.facts->'input_tokens' IS DISTINCT FROM NEW.facts->'input_tokens'))","RAISE EXCEPTION 'database is locked: injected stream checkpoint failure'").await?;
    std::fs::write(root.join("retry"), b"")?;
    let held = invoke(&root, &pool, run, stage, exec).await.expect_err(
        "the observed usage write failed; terminal provider response must not be accepted",
    );
    assert!(held.to_string().contains("review_usage_checkpoint_failed"));
    assert!(!crate::executor::is_transient_persistence_contention_error(
        &held
    ));
    let after = db::repos::review_context::readback_json(&pool, run).await?;
    assert_eq!(after["provider_usage"]["input_tokens"], 11);
    assert_eq!(after["provider_usage"]["output_tokens"], 5);
    assert_eq!(
        after["provider_usage"]["calls"][0]["provider_status"],
        "usage_checkpoint_failed"
    );
    Ok(())
}

#[tokio::test]
async fn review_context_transport_sums_claude_message_usage_after_eof_and_reopen() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path().canonicalize()?;
    provider(&root)?;
    std::fs::write(root.join("multiple-messages"), b"1")?;
    let (pool, run, stage, exec) = fixture_on(open_db(&root).await?).await?;
    assert!(invoke(&root, &pool, run, stage, exec).await?.is_err());
    pool.close().await;
    let reopened = open_db(&root).await?;
    let state = db::repos::review_context::readback_json(&reopened, run).await?;
    let usage = &state["provider_usage"];
    assert_eq!(
        usage["output_tokens"], 13,
        "two distinct billed messages produced 8 + 5"
    );
    assert_eq!(usage["input_tokens"], 39);
    assert!(usage["cached_input_tokens"].is_null());
    assert_eq!(usage["call_count"], 1);
    assert_eq!(usage["calls"][0]["provider_status"], "dispatch_error");

    std::fs::write(root.join("prompt-total"), b"1")?;
    let (pool, run, stage, exec) = fixture_on(reopened).await?;
    let result = invoke(&root, &pool, run, stage, exec).await??;
    assert_eq!(
        result.usage.as_ref().and_then(|u| u.output_tokens),
        Some(17)
    );
    let state = db::repos::review_context::readback_json(&pool, run).await?;
    assert_eq!(state["provider_usage"]["input_tokens"], 43);
    assert_eq!(state["provider_usage"]["output_tokens"], 17);
    Ok(())
}
