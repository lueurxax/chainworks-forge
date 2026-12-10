//! Exercise the real startup path for an upgraded database with mixed owners.
use anyhow::{Context, Result};
use serde_json::{json, Value};
use sqlx::{sqlite::SqlitePoolOptions, SqlitePool};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};
use tokio::io::AsyncWriteExt;
use uuid::Uuid;

const TOKEN: &str = "quarantine-test-operator-xxxxxxxxxx";
const NOW: &str = "2026-12-10T00:00:00Z";
struct Daemon(Child);
impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

async fn legacy_history(url: &str) -> Result<(SqlitePool, String, String)> {
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect(url)
        .await?;
    sqlx::migrate::Migrator::with_migrations(
        db::migrate::MIGRATOR
            .iter()
            .filter(|m| m.version < 128)
            .cloned()
            .collect(),
    )
    .run(&pool)
    .await?;
    let idea = Uuid::new_v4().to_string();
    let run = Uuid::new_v4().to_string();
    let other = Uuid::new_v4().to_string();
    let stage = Uuid::new_v4().to_string();
    sqlx::query(
        "INSERT INTO ideas(id,title,body,created_at) VALUES(?,'historical idea','retain',?)",
    )
    .bind(&idea)
    .bind(NOW)
    .execute(&pool)
    .await?;
    for (id, snapshot) in [
        (
            &run,
            r#"{"workflow":{"review_context_contract_version":"v1"}}"#,
        ),
        (&other, "{}"),
    ] {
        sqlx::query("INSERT INTO runs(id,idea_id,status,workflow_id,workflow_title,workspace_root,artifact_root,started_at,workflow_snapshot_json) VALUES(?,?,'running','wf','history','unused','unused',?,?)")
            .bind(id).bind(&idea).bind(NOW).bind(snapshot).execute(&pool).await?;
    }
    sqlx::query("INSERT INTO stage_executions(id,run_id,stage_id,label,status,started_at) VALUES(?,?,'review','review','completed',?)")
        .bind(&stage).bind(&run).bind(NOW).execute(&pool).await?;
    let hash = db::evidence_spool::sha256_hex(b"abc");
    sqlx::query("INSERT INTO workflow_output_generations VALUES(?,1,?,NULL,0,'[]','accepted',?,?)")
        .bind(&run)
        .bind(&stage)
        .bind(&hash)
        .bind(NOW)
        .execute(&pool)
        .await?;
    sqlx::query("INSERT INTO workflow_output_objects VALUES(?,3,?)")
        .bind(&hash)
        .bind(b"abc".as_slice())
        .execute(&pool)
        .await?;
    sqlx::query("INSERT INTO workflow_output_versions(run_id,generation,name,sha256) VALUES(?,1,'evidence',?)")
        .bind(&run).bind(&hash).execute(&pool).await?;
    for (id, kind, status) in [
        (&other, "invoke_agent", "completed"),
        (&run, "advance_run", "pending"),
    ] {
        sqlx::query("INSERT INTO work_items(id,kind,status,run_id,payload_json,created_at,scheduled_at) VALUES(?,?,?,?,'{}',?,?)")
            .bind(Uuid::new_v4().to_string()).bind(kind).bind(status).bind(id).bind(NOW).bind(NOW).execute(&pool).await?;
    }
    Ok((pool, run, hash))
}

fn configured_daemon(directory: &Path, url: &str, mode: &str) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_control-plane"));
    command
        .env("HOME", directory)
        .env("MODE", mode)
        .env("DATABASE_URL", url)
        .env("GRAPHQL_ADDR", "127.0.0.1:0")
        .env(
            "CHAINWORKS_AUTH_PRINCIPALS_PATH",
            directory.join("principals.json"),
        )
        .env_remove("CHAINWORKS_BOUNDARY_POLICY_PATH")
        .env_remove("CHAINWORKS_REVIEW_STORAGE_CONFIG")
        .env_remove("CHAINWORKS_REVIEW_STORAGE_TEST_CONFIG")
        .current_dir(directory);
    command
}

fn request(port: &str, path: &str, body: Option<Value>) -> Result<Value> {
    let mut curl = Command::new("/usr/bin/curl");
    curl.args([
        "--silent",
        "--show-error",
        "--max-time",
        "3",
        "--noproxy",
        "*",
    ]);
    if let Some(value) = body {
        curl.args([
            "-H",
            "Content-Type: application/json",
            "-H",
            &format!("Authorization: Bearer {TOKEN}"),
            "--data-binary",
            &value.to_string(),
        ]);
    }
    let output = curl
        .arg(format!("http://127.0.0.1:{port}{path}"))
        .output()?;
    anyhow::ensure!(output.status.success(), "curl failed for {path}");
    Ok(serde_json::from_slice(&output.stdout)?)
}

async fn startup_counters(pool: &SqlitePool) -> Result<(i64, i64, i64, i64, i64, i64, i64)> {
    Ok(sqlx::query_as("SELECT (SELECT count(*) FROM p080_rollout_control_v1), (SELECT count(*) FROM durable_monotonic_clock_samples), (SELECT count(*) FROM work_items WHERE status='pending'), (SELECT count(*) FROM workflow_output_generations), (SELECT count(*) FROM command_journal), (SELECT checkpoint FROM review_storage_projection_state WHERE singleton=1), (SELECT count(*) FROM steward_runtime_state)").fetch_one(pool).await?)
}

#[tokio::test]
async fn quarantined_upgrade_serves_authorized_history_without_running_producers() -> Result<()> {
    let dir = tempfile::tempdir()?;
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700))?;
    let url = format!(
        "sqlite://{}?mode=rwc",
        dir.path().join("legacy.db").display()
    );
    let (pool, run, hash) = legacy_history(&url).await?;
    let counters = startup_counters(&pool).await?;
    let principal_path = dir.path().join("principals.json");
    std::fs::write(&principal_path, json!({"schema_version":3,"principals":[{"token":TOKEN,"id":"quarantine-reader","class":"operator","surface_policies":{"graphql":{"allow_queries":true,"allow_subscriptions":true,"allowed_mutations":[]},"mcp":{"allowed_tools":["review_evidence.read.v1","xcode.global_admin","xcode.effects.list","xcode.project_trust"]}}}]}).to_string())?;
    std::fs::set_permissions(&principal_path, std::fs::Permissions::from_mode(0o600))?;
    let mut daemon = Daemon(
        configured_daemon(dir.path(), &url, "dev")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(std::fs::File::create(dir.path().join("daemon.log"))?)
            .spawn()?,
    );
    let deadline = Instant::now() + Duration::from_secs(30);
    let port_path = dir.path().join(".chainworks/dev-app-support/daemon.port");
    let (port, health) = loop {
        if let Ok(port) = std::fs::read_to_string(&port_path) {
            if let Ok(health) = request(port.trim(), "/health", None) {
                if health["state"] != "starting" {
                    break (port.trim().to_owned(), health);
                }
            }
        }
        if daemon.0.try_wait()?.is_some() || Instant::now() >= deadline {
            anyhow::bail!(
                "daemon did not bind: {}",
                std::fs::read_to_string(dir.path().join("daemon.log"))?
            );
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    assert_eq!(health["state"], "degraded", "{health}");
    assert!(
        health["degraded"]
            .to_string()
            .contains("unconfined_provider_source_conflict"),
        "{health}"
    );
    let graphql = request(
        &port,
        "/graphql",
        Some(json!({"query":format!("{{ run(id: \"{run}\") {{ id workflowTitle }} }}")})),
    )?;
    assert_eq!(
        graphql["data"]["run"]["workflowTitle"], "history",
        "{graphql}"
    );
    let read = json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{
        "name":"review_evidence.read.v1","arguments":{"run_id":run,
        "source":{"type":"workflow_output","name":"evidence","producing_generation":1,"source_sha256":hash},
        "selector":{"type":"bytes","start":0,"end":3}}}});
    let assert_read = |response: Value| -> Result<()> {
        let text = response["result"]["content"][0]["text"]
            .as_str()
            .context(response.to_string())?;
        assert_eq!(
            serde_json::from_str::<Value>(text)?["fragment_base64"],
            "YWJj",
            "{text}"
        );
        Ok(())
    };
    assert_read(request(&port, "/mcp", Some(read.clone()))?)?;
    let request_file = dir.path().join("admin-request.json");
    std::fs::write(&request_file, br#"{"confirm_legacy_shutdown":true}"#)?;
    let blocked = configured_daemon(dir.path(), &url, "dev")
        .env("CHAINWORKS_MCP_TOKEN", TOKEN)
        .args(["--xcode-admin", "bootstrap-authority"])
        .arg(&request_file)
        .output()?;
    assert!(!blocked.status.success());
    assert!(
        String::from_utf8_lossy(&blocked.stderr).contains("unconfined_provider_source_conflict"),
        "{}",
        String::from_utf8_lossy(&blocked.stderr)
    );
    std::fs::write(
        &request_file,
        serde_json::to_vec(&json!({"run_id":run,"owner":"review","limit":1}))?,
    )?;
    let list = configured_daemon(dir.path(), &url, "dev")
        .env("CHAINWORKS_MCP_TOKEN", TOKEN)
        .args(["--xcode-admin", "effects-list"])
        .arg(&request_file)
        .output()?;
    assert!(
        list.status.success(),
        "{}",
        String::from_utf8_lossy(&list.stderr)
    );
    assert_eq!(
        serde_json::from_slice::<Value>(&list.stdout)?["items"],
        json!([])
    );
    unsafe {
        libc::kill(daemon.0.id() as _, libc::SIGTERM);
    }
    let shutdown = Instant::now() + Duration::from_secs(5);
    while daemon.0.try_wait()?.is_none() {
        anyhow::ensure!(Instant::now() < shutdown, "quarantine did not shut down");
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let mut stdio = tokio::process::Command::from(configured_daemon(dir.path(), &url, "mcp"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;
    let init = json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"clientInfo":{"principal_token":TOKEN}}});
    let mut stdin = stdio.stdin.take().context("missing stdin")?;
    stdin
        .write_all(format!("{init}\n{read}\n").as_bytes())
        .await?;
    drop(stdin);
    let response =
        tokio::time::timeout(Duration::from_secs(30), stdio.wait_with_output()).await??;
    anyhow::ensure!(
        response.status.success(),
        "MCP startup failed: {}",
        String::from_utf8_lossy(&response.stderr)
    );
    let replies: Vec<Value> = serde_json::Deserializer::from_slice(&response.stdout)
        .into_iter()
        .collect::<Result<_, _>>()?;
    assert_eq!(replies.len(), 2);
    assert_read(replies[1].clone())?;
    assert_eq!(startup_counters(&pool).await?, counters);
    Ok(())
}
