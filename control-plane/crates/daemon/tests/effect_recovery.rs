//! The daemon must recover release effects its predecessor left behind, both
//! those already expired at launch and those whose lease ends later.
use anyhow::{Context, Result};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::process::{Child, Stdio};
use std::time::{Duration, Instant};
#[path = "support/historical.rs"]
mod historical;

struct Daemon(Child);
impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

async fn leave_dispatched_effect(
    pool: &sqlx::PgPool,
    id: &str,
    kind: &str,
    lease_seconds: i64,
) -> Result<()> {
    let now = chrono::Utc::now();
    sqlx::query(
        "INSERT INTO side_effects(id,run_id,stage_execution_id,effect_kind,status,target_key,
             idempotency_key,request_fingerprint,owner_instance_id,lease_acquired_at,lease_renewed_at,
             lease_expires_at,deadline_at,external_write_started_at,external_write_attempted,
             created_at,updated_at)
         VALUES($1,$2,$3,$4,'executing',$1,$1,'fp','stopped-daemon',$5,$5,$6,$7,$5,1,$5,$5)",
    )
    .bind(id)
    .bind(domain::ids::RunId::new().to_string())
    .bind(domain::ids::StageExecutionId::new().to_string())
    .bind(kind)
    .bind(now.to_rfc3339())
    .bind((now + chrono::Duration::seconds(lease_seconds)).to_rfc3339())
    .bind((now + chrono::Duration::hours(1)).to_rfc3339())
    .execute(pool)
    .await?;
    Ok(())
}

async fn status(pool: &sqlx::PgPool, id: &str) -> Result<String> {
    Ok(sqlx::query_scalar("SELECT status FROM side_effects WHERE id=$1")
        .bind(id)
        .fetch_one(pool)
        .await?)
}

#[tokio::test]
async fn daemon_recovers_effects_that_expire_before_and_after_launch() -> Result<()> {
    let home = tempfile::tempdir_in("/tmp")?;
    let dir = home.path().canonicalize()?;
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))?;
    let (pool, _) = pg_fixture::daemon(&dir, None).await?;
    let principals = dir.join("principals.json");
    fs::write(
        &principals,
        serde_json::json!({"schema_version":2,"principals":[{
            "id":"operator","token":"effect-recovery-operator-xxxxxxxx","class":"operator",
            "surface_policies":{"mcp":{"allowed_tools":["runs.get"]}}}]})
        .to_string(),
    )?;
    fs::set_permissions(&principals, fs::Permissions::from_mode(0o600))?;
    leave_dispatched_effect(&pool, "expired-commit", "git_commit", -1).await?;
    leave_dispatched_effect(&pool, "live-archive", "build_archive", 1800).await?;

    let mut child = historical::command(&dir)
        .env("CHAINWORKS_TEST_TRANSPORT", "mcp")
        .env("CHAINWORKS_AUTH_PRINCIPALS_PATH", &principals)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(fs::File::create(dir.join("daemon.log"))?)
        .spawn()?;
    let _stdin = child.stdin.take().context("daemon stdin")?;
    let _daemon = Daemon(child);

    // Judge the ledger only after the daemon has finished its own recovery.
    let log = || fs::read_to_string(dir.join("daemon.log")).unwrap_or_default();
    let started = Instant::now();
    while !log().contains("startup recovery complete") {
        anyhow::ensure!(started.elapsed() < Duration::from_secs(90), "daemon did not start: {}", log());
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(status(&pool, "expired-commit").await?, "needs_reconciliation");
    assert_eq!(status(&pool, "live-archive").await?, "executing", "a live lease must survive a restart");

    sqlx::query("UPDATE side_effects SET lease_expires_at=$1 WHERE id='live-archive'")
        .bind((chrono::Utc::now() - chrono::Duration::seconds(1)).to_rfc3339())
        .execute(&pool)
        .await?;
    let expired = Instant::now();
    while status(&pool, "live-archive").await? == "executing" {
        anyhow::ensure!(expired.elapsed() < Duration::from_secs(60), "the check did not repeat: {}", log());
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(status(&pool, "live-archive").await?, "needs_reconciliation");
    Ok(())
}

// boundary-no-op: waveah rebase aligns new effect_recovery.rs with db::test_postgres
use db::test_postgres as pg_fixture;
