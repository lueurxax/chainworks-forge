//! A quarantined PostgreSQL namespace cannot start a second producer.
use anyhow::Result;
use serde_json::{json, Value};
use std::fs;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};
#[path = "support/historical.rs"]
mod historical;

const TOKEN: &str = "quarantine-test-operator-xxxxxxxxxx";
const NOW: &str = "2026-12-10T00:00:00Z";
struct Daemon(Child);
impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn configured_daemon(directory: &Path, mode: &str) -> Command {
    let mut command = historical::command(directory);
    command
        .env("CHAINWORKS_TEST_TRANSPORT", mode)
        .env("GRAPHQL_ADDR", "127.0.0.1:0")
        .env(
            "CHAINWORKS_AUTH_PRINCIPALS_PATH",
            directory.join("principals.json"),
        )
        .env_remove("CHAINWORKS_BOUNDARY_POLICY_PATH");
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

#[tokio::test]
async fn quarantined_namespace_rejects_startup_before_workers_or_api() -> Result<()> {
    let tmp = tempfile::tempdir_in("/tmp")?;
    let dir = tmp.path().canonicalize()?;
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))?;
    let (pool, _) = pg_fixture::daemon(&dir, None).await?;
    let principal = dir.join("principals.json");
    fs::write(
        &principal,
        serde_json::to_vec(&json!({"schema_version":3,
        "principals":[{"id":"reader","token":TOKEN,"class":"operator",
          "surface_policies":{"mcp":{"allowed_tools":["runs.get"]}}}]}))?,
    )?;
    fs::set_permissions(&principal, fs::Permissions::from_mode(0o600))?;
    auth::PrincipalTable::load_or_bootstrap(&principal)?;
    let id = uuid::Uuid::new_v4().to_string();
    sqlx::query("INSERT INTO public.publication_guards(store_id,relation,identity,facts)
        VALUES(current_setting('chainworks.store_id'),'review_source_quarantine',$1,jsonb_build_object('run_id',$1::text))")
        .bind(&id).execute(&pool).await?;
    let counters = || {
        sqlx::query_as::<_,(i64,i64,i64)>(
        "SELECT applied_seq,
           (SELECT count(*) FROM public.work_items w WHERE w.store_id=f.store_id),
           (SELECT count(*) FROM public.publication_guards g WHERE g.store_id=f.store_id AND relation='review_source_quarantine')
         FROM public.execution_frontiers f WHERE store_id=current_setting('chainworks.store_id')").fetch_one(&pool)
    };
    let initial = counters().await?;
    assert_eq!(initial.2, 1);
    let log = dir.join("startup.log");
    let mut child = Daemon(
        configured_daemon(&dir, "dev")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(fs::File::create(&log)?)
            .spawn()?,
    );
    let started = Instant::now();
    loop {
        if let Some(status) = child.0.try_wait()? {
            assert_eq!(status.code(), Some(1));
            break;
        }
        anyhow::ensure!(
            started.elapsed() < Duration::from_secs(12),
            "quarantined daemon did not refuse"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let output = fs::read_to_string(log)?;
    let startup_error = output.lines().find_map(|line| line.strip_prefix("Error: "))
        .and_then(|line| line.split_whitespace().next())
        .filter(|tag| tag.len() <= 64 && tag.chars().all(|c| c.is_ascii_lowercase() || c=='_'));
    assert!(output.contains("source_access_denied"),
        "expected the P113 denial at startup, observed {startup_error:?}");
    assert!(!dir.join("chainworks-test-app-support/daemon.port").exists());
    assert_eq!(counters().await?, initial);
    Ok(())
}

#[path = "human_files/http_reload.rs"]
mod human_files;

#[path = "human_files/approval_replay.rs"]
mod approval_replay;

#[path = "human_files/swift_client.rs"]
mod swift_client;

use db::test_postgres as pg_fixture;
