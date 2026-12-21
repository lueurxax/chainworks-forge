//! Exercise the real stdio EOF and HTTP SIGTERM paths with an disposable PostgreSQL owner.
use super::*;
use anyhow::ensure;
use fs2::FileExt;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const ACTIVE_ID: &str = "00000000-0000-4000-8000-000000000001";

// Delay the registered backup reader after the lifecycle worker takes
// its real file lock. The command and publisher pools remain independent.
pub(super) async fn delay_backup_checkout(pool: &PgPool) -> Result<()> {
    use db::review_storage::backend;
    let lock = db::session_store::connection::objects(pool)?.join(format!(
        "review-bodies/.lifecycle-locks/backup-{ACTIVE_ID}.lock"
    ));
    let reader = backend::backup_backend_for(pool)
        .await?
        .context("no backup backend")?;
    let slow = reader
        .options()
        .clone()
        .acquire_timeout(Duration::from_secs(60))
        .before_acquire(move |_, _| {
            let lock = lock.clone();
            Box::pin(async move {
                while lock.exists() && !Path::new("release-capture").exists() {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                Ok(true)
            })
        })
        .connect_with((*reader.connect_options()).clone())
        .await?;
    backend::install_backup_backend(pool, slow).await
}

#[test]
#[ignore = "spawned as an isolated child by the shutdown tests"]
fn daemon_child() -> Result<()> {
    let wiring = if std::env::var_os("CHAINWORKS_TEST_STALLED_BACKUP").is_some() {
        DaemonWiring::StalledBackup
    } else {
        DaemonWiring::Normal
    };
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .thread_stack_size(DAEMON_WORKER_STACK_BYTES)
        .enable_all()
        .build()?
        .block_on(run_daemon(wiring))
}

struct OwnedChild(Child);
impl Drop for OwnedChild {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn launch(dir: &Path, mode: &str, stalled: bool) -> Result<OwnedChild> {
    let mut cmd = Command::new(std::env::current_exe()?);
    let examples = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../examples");
    cmd.args([
        "--exact",
        "storage_shutdown_tests::daemon_child",
        "--ignored",
        "--nocapture",
    ])
    .env_clear()
    .env("PATH", "/usr/bin:/bin")
    .env("HOME", dir)
    .env("AGENT_CATALOG_PATH", examples.join("agents/agents.yaml"))
    .env(
        "STEWARD_CONFIG_PATH",
        examples.join("steward/steward_config.yaml"),
    )
    .env("MODE", "test")
    .env("TMPDIR", dir)
    .env("CHAINWORKS_TEST_TRANSPORT", mode)
    .env(
        "CHAINWORKS_REVIEW_STORAGE_TEST_CONFIG",
        dir.join("isolated-postgres.json"),
    )
    .env("GRAPHQL_ADDR", "127.0.0.1:0")
    .env(
        "CHAINWORKS_AUTH_PRINCIPALS_PATH",
        dir.join("principals.json"),
    )
    .current_dir(dir)
    .stdin(Stdio::piped())
    .stdout(Stdio::null())
    .stderr(fs::File::create(dir.join("daemon.log"))?);
    if stalled {
        cmd.env("CHAINWORKS_TEST_STALLED_BACKUP", "1");
    }
    Ok(OwnedChild(cmd.spawn()?))
}

async fn wait_until(mut done: impl FnMut() -> Result<bool>, dir: &Path) -> Result<()> {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !done()? {
        ensure!(
            Instant::now() < deadline,
            "daemon condition timed out: {}",
            fs::read_to_string(dir.join("daemon.log"))?
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    Ok(())
}

#[tokio::test]
async fn outage_child_without_postgres_profile_refuses_before_sqlite() -> Result<()> {
    let tmp = tempfile::tempdir_in("/tmp")?;
    let dir = tmp.path().canonicalize()?;
    let executable = std::env::current_exe()?;
    let mut child = OwnedChild(
        Command::new(&executable)
            .args([
                "--exact",
                "storage_shutdown_tests::daemon_child",
                "--ignored",
                "--nocapture",
            ])
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", &dir)
            .env("TMPDIR", &dir)
            .env("MODE", "test")
            .env("DATABASE_URL", format!("{}", dir.join("main.db").display()))
            .env("GRAPHQL_ADDR", "127.0.0.1:0")
            .env(
                "CHAINWORKS_AUTH_PRINCIPALS_PATH",
                dir.join("principals.json"),
            )
            .current_dir(&dir)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(fs::File::create(dir.join("daemon.log"))?)
            .spawn()?,
    );
    wait_until(
        || Ok(child.0.try_wait()?.is_some() || dir.join("main.db").exists()),
        &dir,
    )
    .await?;
    ensure!(
        !dir.join("main.db").exists(),
        "outage harness opened SQLite without a profile"
    );
    ensure!(
        child.0.wait()?.code() == Some(101),
        "outage harness did not refuse startup"
    );
    let log = fs::read_to_string(dir.join("daemon.log"))?;
    ensure!(
        log.contains("session_store_configuration_required"),
        "wrong admission failure: {log}"
    );
    ensure!(
        !log.contains("migration preflight"),
        "preflight ran before storage admission"
    );
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Capture {
    Idle,
    Stalled,
    Released,
}

async fn test_shutdown(mode: &str, capture: Capture) -> Result<()> {
    let stalled = capture != Capture::Idle;
    let tmp = tempfile::tempdir_in("/tmp")?;
    let dir = tmp.path().canonicalize()?;
    let (pool, objects) = crate::pg_fixture::daemon(&dir, None).await?;
    let mut child = launch(&dir, mode, stalled)?;
    let ready = dir.join("chainworks-test-app-support/build-sha.txt");
    wait_until(|| Ok(ready.exists()), &dir).await?;
    if mode == "dev" {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        // A served request proves the full HTTP listener is polling SIGTERM.
        let port = fs::read_to_string(dir.join("chainworks-test-app-support/daemon.port"))?;
        let mut connection =
            tokio::net::TcpStream::connect(("127.0.0.1", port.trim().parse::<u16>()?)).await?;
        connection
            .write_all(b"GET /health HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
            .await?;
        let mut response = Vec::new();
        tokio::time::timeout(
            Duration::from_secs(3),
            connection.read_to_end(&mut response),
        )
        .await??;
        ensure!(
            response.starts_with(b"HTTP/1.1 200"),
            "HTTP daemon did not reach ready state"
        );
    }
    let mut deadline_ms = 0;
    let previous_id = uuid::Uuid::new_v4().to_string();
    let mut previous_hash = String::new();
    if stalled {
        let initial = chrono::Utc::now().timestamp_millis();
        let destination = objects.parent().unwrap().join("backups").join(&previous_id);
        sqlx::query("INSERT INTO review_storage_backup_windows(backup_id,state,started_at_ms,deadline_ms,frontier,destination) VALUES($1,'backup_freezing',$2,$3,0,$4)")
            .bind(&previous_id).bind(initial).bind(initial + 60_000).bind(destination.to_string_lossy().as_ref()).execute(&pool).await?;
        let end = Instant::now() + Duration::from_secs(10);
        loop {
            if let Some(hash) = sqlx::query_scalar(
                "SELECT manifest_hash FROM review_storage_last_verified_backup WHERE backup_id=$1",
            )
            .bind(&previous_id)
            .fetch_optional(&pool)
            .await?
            {
                previous_hash = hash;
                break;
            }
            ensure!(
                Instant::now() < end,
                "initial backup did not verify: {}",
                fs::read_to_string(dir.join("daemon.log"))?
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let now = chrono::Utc::now().timestamp_millis();
        deadline_ms = now + 60_000;
        let destination = objects.parent().unwrap().join("backups").join(ACTIVE_ID);
        sqlx::query("INSERT INTO review_storage_backup_windows(backup_id,state,started_at_ms,deadline_ms,frontier,destination) VALUES($1,'backup_freezing',$2,$3,0,$4)")
            .bind(ACTIVE_ID).bind(now).bind(deadline_ms).bind(destination.to_string_lossy().as_ref()).execute(&pool).await?;
        let lock = objects.join(format!(
            "review-bodies/.lifecycle-locks/backup-{ACTIVE_ID}.lock"
        ));
        wait_until(|| {
            match fs::File::open(&lock) {
                Ok(f) => Ok(matches!(f.try_lock_exclusive(), Err(e) if e.kind()==std::io::ErrorKind::WouldBlock)),
                Err(e) if e.kind()==std::io::ErrorKind::NotFound => Ok(false),
                Err(e) => Err(e.into())
            }
        }, &dir).await?;
    }
    let started = Instant::now();
    if mode == "mcp" {
        drop(child.0.stdin.take());
    } else {
        // Send the signal only to this owned child process.
        ensure!(unsafe { libc::kill(child.0.id() as i32, libc::SIGTERM) } == 0);
    }
    if capture == Capture::Released {
        wait_until(
            || {
                Ok(fs::read_to_string(dir.join("daemon.log"))?
                    .contains("Draining review storage workers"))
            },
            &dir,
        )
        .await?;
        fs::write(dir.join("release-capture"), b"")?;
    }
    wait_until(|| Ok(child.0.try_wait()?.is_some()), &dir).await?;
    let status = child.0.wait()?;
    eprintln!(
        "mode={mode} capture={capture:?} exit={:?} elapsed_ms={}",
        status.code(),
        started.elapsed().as_millis()
    );
    if !stalled {
        ensure!(
            status.success() && started.elapsed() < SHUTDOWN_DRAIN_DEADLINE,
            "quiet daemon did not drain within budget"
        );
        return Ok(());
    }
    if capture == Capture::Released {
        assert!(status.success(), "a completed capture should drain cleanly");
        let (state, deadline, verified): (String, i64, String) = sqlx::query_as(
            "SELECT w.state,w.deadline_ms,v.backup_id FROM review_storage_backup_windows w CROSS JOIN review_storage_last_verified_backup v WHERE w.backup_id=$1",
        ).bind(ACTIVE_ID).fetch_one(&pool).await?;
        assert_eq!(
            (state.as_str(), deadline, verified.as_str()),
            ("verified", deadline_ms, ACTIVE_ID)
        );
        return Ok(());
    }
    ensure!(
        fs::read_to_string(dir.join("daemon.log"))?.contains("review_storage_shutdown_incomplete"),
        "missing explicit storage drain diagnostic"
    );
    assert_eq!(
        status.code(),
        Some(EX_TEMPFAIL),
        "shutdown claimed completion with the physical backup active"
    );
    let row: (String,i64,String,String) = sqlx::query_as("SELECT w.state,w.deadline_ms,v.backup_id,v.manifest_hash FROM review_storage_backup_windows w CROSS JOIN review_storage_last_verified_backup v WHERE w.backup_id=$1").bind(ACTIVE_ID).fetch_one(&pool).await?;
    assert_eq!(
        row,
        (
            "backup_freezing".into(),
            deadline_ms,
            previous_id,
            previous_hash
        )
    );
    // A restart without the delayed checkout must resume the original window.
    let mut restarted = launch(&dir, mode, false)?;
    let end = Instant::now() + Duration::from_secs(20);
    loop {
        let row: (String,i64,String) = sqlx::query_as("SELECT w.state,w.deadline_ms,v.backup_id FROM review_storage_backup_windows w CROSS JOIN review_storage_last_verified_backup v WHERE w.backup_id=$1").bind(ACTIVE_ID).fetch_one(&pool).await?;
        if row.0 == "verified" {
            assert_eq!(row.1, deadline_ms);
            assert_eq!(row.2, ACTIVE_ID);
            eprintln!(
                "mode={mode} recovery=verified original_deadline_ms={deadline_ms} prior_verified_preserved=true"
            );
            break;
        }
        ensure!(
            Instant::now() < end && restarted.0.try_wait()?.is_none(),
            "original backup did not resume: {row:?}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    Ok(())
}

#[tokio::test]
async fn stdio_stalled_backup_reports_incomplete() -> Result<()> {
    test_shutdown("mcp", Capture::Stalled).await
}

#[tokio::test]
async fn http_stalled_backup_reports_incomplete() -> Result<()> {
    test_shutdown("dev", Capture::Stalled).await
}

#[tokio::test]
async fn idle_stdio_and_http_shutdown_complete_promptly() -> Result<()> {
    test_shutdown("mcp", Capture::Idle).await?;
    test_shutdown("dev", Capture::Idle).await
}

#[tokio::test]
async fn backup_released_during_shutdown_is_verified_before_clean_exit() -> Result<()> {
    test_shutdown("mcp", Capture::Released).await?;
    test_shutdown("dev", Capture::Released).await
}
