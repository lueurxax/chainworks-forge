//! P041 gate protocol readback and adapters for its canonical Python owner.
// boundary-no-op: P041 test bridge changes no API principal, authorization or audit contract.

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::fs;
use std::io::{self, Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

pub const REQUIRED_FIXTURES: &[&str] = &[
    "proposal-loop-basic",
    "implementation-refine-review",
    "approval-pause-resume",
    "retry-recovery-flow",
    "cancelled-or-blocked-run",
    "terminal-report-evidence",
    "projection-readback-surface",
];

pub const REQUIRED_COMPARISON_SURFACES: &[&str] = &[
    "canonical_domain_state",
    "projections",
    "graphql_readback",
    "mcp_report_readback",
    "artifact_identity",
    "operator_summary",
];

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ReclaimMarker {
    pub schema_version: String,
    pub overall_status: String,
    pub abandoned_generation_id: String,
    pub preserved_generation_root: Option<String>,
    pub owner_pid: u32,
    pub owner_process_birth_unix_ms: u64,
    pub owner_pgid: Option<u32>,
    pub owner_hostname: String,
    pub owner_last_heartbeat_unix_ms: u64,
    pub owner_last_control_sequence: u64,
    pub observation_count: u32,
    pub freshness_window_ms: u64,
    pub missing_pgid_metadata: bool,
    pub observable_descendants: bool,
    pub written_at_unix_ms: u64,
    pub diagnostic_message: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct InterruptionMarker {
    pub schema_version: String,
    pub overall_status: String,
    pub generation_id: String,
    pub signal: String,
    pub descendant_pgid: Option<u32>,
    pub descendant_absent: bool,
    pub written_at_unix_ms: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TimeoutMarker {
    pub schema_version: String,
    pub overall_status: String,
    pub generation_id: String,
    pub active_fixture: Option<String>,
    pub active_surface: Option<String>,
    pub descendant_pgid: Option<u32>,
    pub descendant_absent: bool,
    pub written_at_unix_ms: u64,
}

pub struct ParityControlRoot {
    root: PathBuf,
}
impl ParityControlRoot {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { root: path.into() }
    }
    pub fn reclaim_marker_path(&self) -> PathBuf {
        self.root.join("reclaim-marker.json")
    }
    pub fn interruption_marker_path(&self) -> PathBuf {
        self.root.join("interruption-marker.json")
    }
    pub fn timeout_marker_path(&self) -> PathBuf {
        self.root.join("timeout-marker.json")
    }
    pub fn read_reclaim_marker(&self) -> Result<Option<ReclaimMarker>> {
        read_optional_json(&self.reclaim_marker_path())
    }
}

fn control_operation(operation: &str, arguments: &Value) -> Result<Value> {
    let mut child = Command::new("python3")
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../scripts/parity/p041_control.py"))
        .arg(operation)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("start canonical P041 control owner")?;
    let write = (|| -> Result<()> {
        let mut input = child.stdin.take().context("P041 owner stdin")?;
        serde_json::to_writer(&mut input, arguments)?;
        input.flush()?;
        Ok(())
    })();
    if let Err(error) = write {
        let _ = child.kill();
        let _ = child.wait();
        return Err(error);
    }
    let result = child.wait_with_output()?;
    anyhow::ensure!(
        result.status.success(),
        "P041 control operation {operation}: {}",
        String::from_utf8_lossy(&result.stderr)
    );
    serde_json::from_slice(&result.stdout).context("decode P041 control result")
}

pub fn run_control_test(name: &str) -> Result<()> {
    control_operation("test", &json!(name)).map(|_| ())
}

pub fn write_atomic_json<T: Serialize>(target: &Path, value: &T) -> Result<()> {
    let data = serde_json::to_vec_pretty(value).context("serialize value for atomic write")?;
    control_operation(
        "atomic",
        &json!({"path": target.as_os_str().as_bytes(), "bytes": data}),
    )
    .map(|_| ())
}

pub fn is_owner_stalled(a: u64, b: u64, c: u64, d: u64) -> bool {
    control_operation("stalled", &json!([a, b, c, d]))
        .expect("canonical P041 freshness")
        .as_bool()
        .expect("freshness boolean")
}

pub fn evaluate_reclaim_decision(alive: bool, pgid: bool, absent: bool) -> String {
    control_operation("decision", &json!([alive, pgid, absent]))
        .expect("canonical P041 reclaim")
        .as_str()
        .expect("reclaim status")
        .to_owned()
}

pub fn write_pre_cleanup_publication(
    pub_current_dir: &Path,
    generation_id: &str,
    commit_sha: &str,
    tree_id: &str,
    tree_clean: bool,
    status_snapshot_sha256: &str,
    status_snapshot_line_count: u64,
) -> Result<()> {
    control_operation(
        "publication",
        &json!({
            "path": pub_current_dir.as_os_str().as_bytes(), "generation": generation_id,
            "commit_sha": commit_sha, "tree_id": tree_id, "tree_clean": tree_clean,
            "status_snapshot_sha256": status_snapshot_sha256,
            "status_snapshot_line_count": status_snapshot_line_count,
        }),
    )
    .map(|_| ())
}

pub async fn wal_checkpoint_before_readback(pool: &sqlx::SqlitePool) -> Result<()> {
    use sqlx::Row;
    let row = sqlx::query("PRAGMA wal_checkpoint(TRUNCATE)")
        .fetch_one(pool)
        .await
        .context("wal_checkpoint(TRUNCATE) PRAGMA failed")?;
    // Column 0: blocked (1 = could not checkpoint all pages due to active readers)
    let blocked: i64 = row.try_get(0).unwrap_or(0);
    if blocked != 0 {
        // One retry with PASSIVE mode (caller should have closed read handles first).
        let retry_row = sqlx::query("PRAGMA wal_checkpoint(PASSIVE)")
            .fetch_one(pool)
            .await
            .context("wal_checkpoint(PASSIVE) fallback PRAGMA failed")?;
        // PRAGMA wal_checkpoint result columns: 0=busy, 1=log (total frames), 2=checkpointed
        let busy: i64 = retry_row.try_get(0).unwrap_or(1);
        let log: i64 = retry_row.try_get(1).unwrap_or(1);
        let checkpointed: i64 = retry_row.try_get(2).unwrap_or(0);
        if busy != 0 || log != checkpointed {
            return Err(anyhow::anyhow!(
                "wal_checkpoint: busy={busy} log={log} checkpointed={checkpointed}; \
                 {} WAL frames remain after PASSIVE retry; \
                 readback aborted to prevent stale WAL state",
                log.saturating_sub(checkpointed),
            ));
        }
    }
    Ok(())
}

fn read_optional_json<T: for<'de> Deserialize<'de>>(path: &Path) -> Result<Option<T>> {
    // 64 KiB cap: control files are small JSON objects; reject oversized files to
    // avoid unbounded memory pressure from corrupted or adversarially crafted files.
    const MAX_CONTROL_FILE_BYTES: u64 = 64 * 1024;
    let mut file = match fs::File::open(path) {
        Ok(file) => file,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) => {
            return Err(err).with_context(|| format!("open control file {}", path.display()))
        }
    };
    let metadata = file
        .metadata()
        .with_context(|| format!("stat opened control file {}", path.display()))?;
    if metadata.len() > MAX_CONTROL_FILE_BYTES {
        return Err(anyhow::anyhow!(
            "control file {} is {} bytes, exceeding the {} byte limit; \
             file may be corrupted — remove it and rerun the gate",
            path.display(),
            metadata.len(),
            MAX_CONTROL_FILE_BYTES,
        ));
    }
    let mut raw = String::new();
    let bytes_read = Read::by_ref(&mut file)
        .take(MAX_CONTROL_FILE_BYTES + 1)
        .read_to_string(&mut raw)
        .with_context(|| format!("read control file {}", path.display()))?;
    if bytes_read as u64 > MAX_CONTROL_FILE_BYTES {
        return Err(anyhow::anyhow!(
            "control file {} exceeds the {} byte limit; file may be corrupted — remove it and rerun the gate",
            path.display(),
            MAX_CONTROL_FILE_BYTES,
        ));
    }
    let value: T = serde_json::from_str(&raw)
        .with_context(|| format!("parse control file {}", path.display()))?;
    Ok(Some(value))
}
