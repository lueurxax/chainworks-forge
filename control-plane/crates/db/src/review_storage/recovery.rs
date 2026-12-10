//! Coordinated logical recovery and fenced route transfer. All remote work runs
//! outside SQLite transactions. A verified pointer is the sole recovery point.
use super::{
    bodies::{self, BodyRef},
    Manifest, StorageError,
};
use crate::{
    evidence_spool::{sha256_hex, write_and_commit},
    writer::begin_repository_transaction,
};
use anyhow::{anyhow, ensure, Context, Result};
use domain::ids::RunId;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sqlx::{Connection, PgPool, Row, SqlitePool};
use std::{
    collections::BTreeMap,
    ffi::OsStr,
    path::{Path, PathBuf},
    time::Duration,
};
fn now() -> i64 {
    chrono::Utc::now().timestamp_millis()
}
const BACKUP_WINDOW_MS: i64 = 60_000;
pub const PG_SCHEMA_VERSION: &str = "review_storage_v1";
const PG_DUMP_TIMEOUT: Duration = Duration::from_secs(30);
const PG_DUMP_VERIFY_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BackupWindow {
    pub backup_id: String,
    pub started_at_ms: i64,
    pub deadline_ms: i64,
    pub frontier: i64,
    pub destination: PathBuf,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BackupReceipt {
    pub backup_id: String,
    pub frontier: i64,
    pub manifest_hash: String,
    pub destination: PathBuf,
    pub verified_at_ms: i64,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TransferReceipt {
    pub transfer_id: String,
    pub run_id: String,
    pub backend: String,
    pub epoch: i64,
    pub frontier: i64,
    pub digest: String,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
struct CapturedCandidate {
    candidate_id: String,
    run_id: String,
    request_hash: String,
    manifest_hash: String,
    manifest_json: String,
    created_at: i64,
    outputs: Vec<CapturedOutput>,
    #[serde(default)]
    decisions: Vec<CapturedDecision>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
struct CapturedOutput {
    name: String,
    body_ref: BodyRef,
    bytes: Vec<u8>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
struct RecoveryManifest {
    contract: String,
    backup_id: String,
    frontier: i64,
    sqlite_sha256: String,
    sqlite_logical_digest: String,
    sqlite_schema_version: i64,
    pg_schema_version: String,
    pg_dump_sha256: String,
    pg_dump_tool_version: String,
    #[serde(default)]
    logical_export_format: String,
    #[serde(default)]
    native_export_sha256: Option<String>,
    candidates: Vec<CapturedCandidate>,
    body_files: BTreeMap<String, String>,
    component_hashes: BTreeMap<String, String>,
    pg_version: String,
    pg_wal_lsn: String,
    created_at_ms: i64,
}

/// Deterministic application-level logical export, not pg_dump or physical WAL
/// recovery. PostgreSQL bytea values retain PostgreSQL's lossless hex JSON form.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct NativeLogicalExport {
    contract: String,
    tables: BTreeMap<String, Value>,
}
const NATIVE_TABLE_KEYS: [(&str, &str); 3] = [
    ("review_storage_candidates", "candidate_id"),
    ("review_storage_outputs", "candidate_id,name"),
    ("review_storage_decisions", "candidate_id,fragment_id"),
];

async fn capture_native_export(pg: &PgPool) -> Result<NativeLogicalExport> {
    let mut tx = pg.begin().await?;
    sqlx::raw_sql("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY").execute(&mut *tx).await?;
    let mut tables = BTreeMap::new();
    for (table, keys) in NATIVE_TABLE_KEYS {
        let query = format!("SELECT COALESCE(jsonb_agg(to_jsonb(t)), '[]'::jsonb)::text FROM (SELECT * FROM public.{table} ORDER BY {keys}) t");
        let rows: String = sqlx::query_scalar(sqlx::AssertSqlSafe(query.as_str())).fetch_one(&mut *tx).await?;
        tables.insert(table.into(), serde_json::from_str(&rows)?);
    }
    tx.rollback().await?;
    Ok(NativeLogicalExport { contract: "native_logical_v1".into(), tables })
}

async fn restore_native_export(conn: &mut sqlx::PgConnection, export: &NativeLogicalExport) -> Result<()> {
    ensure!(export.contract == "native_logical_v1" && export.tables.len() == 3, StorageError::Integrity);
    for (table, keys) in NATIVE_TABLE_KEYS {
        let rows = export.tables.get(table).filter(|rows| rows.is_array()).ok_or(StorageError::Integrity)?;
        // All SQL identifiers come from the closed table set. Exported data is
        // bound as JSON, never interpreted as executable SQL.
        // Verification must work after loss of the live schema as well as loss
        // of its rows. Reconstruct the frozen contract without LIKE/public types.
        let columns = match table {
            "review_storage_candidates" => "candidate_id TEXT PRIMARY KEY,run_id TEXT NOT NULL,request_hash TEXT NOT NULL,manifest_hash TEXT NOT NULL,manifest_json TEXT NOT NULL,created_at BIGINT NOT NULL",
            "review_storage_outputs" => "candidate_id TEXT NOT NULL,name TEXT NOT NULL,access_scope_id TEXT NOT NULL,sha256 TEXT NOT NULL,size_bytes BIGINT NOT NULL,mime_type TEXT NOT NULL,body BYTEA NOT NULL,PRIMARY KEY(candidate_id,name)",
            "review_storage_decisions" => "candidate_id TEXT NOT NULL,fragment_id TEXT NOT NULL,output_name TEXT NOT NULL,decision_id TEXT NOT NULL,selector TEXT NOT NULL,source_sha256 TEXT NOT NULL,access_scope_id TEXT NOT NULL,sha256 TEXT NOT NULL,size_bytes BIGINT NOT NULL,mime_type TEXT NOT NULL,body BYTEA NOT NULL,PRIMARY KEY(candidate_id,fragment_id)",
            _ => unreachable!(),
        };
        let create = format!("CREATE TEMP TABLE {table} ({columns}) ON COMMIT DROP");
        sqlx::raw_sql(sqlx::AssertSqlSafe(create.as_str())).execute(&mut *conn).await?;
        let insert = format!("INSERT INTO pg_temp.{table} SELECT * FROM jsonb_populate_recordset(NULL::pg_temp.{table}, $1::jsonb)");
        sqlx::query(sqlx::AssertSqlSafe(insert.as_str())).bind(serde_json::to_string(rows)?).execute(&mut *conn).await?;
        let select = format!("SELECT COALESCE(jsonb_agg(to_jsonb(t)), '[]'::jsonb)::text FROM (SELECT * FROM pg_temp.{table} ORDER BY {keys}) t");
        let restored: String = sqlx::query_scalar(sqlx::AssertSqlSafe(select.as_str())).fetch_one(&mut *conn).await?;
        ensure!(serde_json::from_str::<Value>(&restored)? == *rows, StorageError::Integrity);
    }
    Ok(())
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct CapturedDecision {
    fragment_id: String,
    decision_id: String,
    selector: String,
    source_sha256: String,
    output: CapturedOutput,
}
fn all_bodies(candidate: &CapturedCandidate) -> impl Iterator<Item = &CapturedOutput> {
    candidate
        .outputs
        .iter()
        .chain(candidate.decisions.iter().map(|d| &d.output))
}
fn validate_candidate(c: &CapturedCandidate) -> Result<()> {
    let manifest: Manifest = serde_json::from_str(&c.manifest_json)?;
    ensure!(
        sha256_hex(c.manifest_json.as_bytes()) == c.manifest_hash,
        StorageError::Integrity
    );
    let expected = if manifest.backend == super::POSTGRES_BACKEND {
        manifest.remote_outputs.len()
    } else {
        manifest
            .outputs
            .keys()
            .filter(|name| super::is_review_output(name))
            .count()
    };
    ensure!(
        expected == c.outputs.len() && manifest.decisions.len() == c.decisions.len(),
        StorageError::Missing
    );
    for output in &c.outputs {
        ensure!(
            manifest.outputs.get(&output.name) == Some(&output.body_ref),
            StorageError::Integrity
        );
    }
    let mut seen = std::collections::BTreeSet::new();
    for decision in &c.decisions {
        let expected = manifest
            .decisions
            .get(&decision.fragment_id)
            .ok_or(StorageError::Integrity)?;
        ensure!(
            seen.insert(&decision.fragment_id)
                && expected.output_name == decision.output.name
                && expected.decision_id == decision.decision_id
                && expected.selector == decision.selector
                && expected.source_sha256 == decision.source_sha256
                && expected.body == decision.output.body_ref
                && manifest
                    .outputs
                    .get(&decision.output.name)
                    .is_some_and(|o| o.sha256 == decision.source_sha256),
            StorageError::Integrity
        );
    }
    for output in all_bodies(c) {
        ensure!(
            output.bytes.len() as i64 == output.body_ref.size_bytes
                && sha256_hex(&output.bytes) == output.body_ref.sha256,
            StorageError::Integrity
        );
    }
    Ok(())
}

/// Acquire the logical barrier after prior cleanup has drained. Prepared
/// candidates lose their acceptance lease; acknowledged history remains readable.
pub async fn begin_backup(pool: &SqlitePool, destination: &Path) -> Result<BackupWindow> {
    ensure!(destination.is_absolute(), "invalid_backup_destination");
    private_directory(destination).await?;
    ensure!(
        free_disk_bytes(destination)? >= 10 * 1024 * 1024 * 1024,
        "operating_budget_exceeded"
    );
    let mut tx = begin_repository_transaction(pool, "review_storage.backup_begin").await?;
    let busy:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM review_storage_backup_windows WHERE state IN ('backup_freezing','capturing','verifying')) OR EXISTS(SELECT 1 FROM review_storage_routes WHERE state='freezing') OR EXISTS(SELECT 1 FROM review_storage_cleanup WHERE state='deleting')").fetch_one(&mut **tx).await?;
    ensure!(!busy, "review_storage_lifecycle_busy");
    let frontier: i64 =
        sqlx::query_scalar("SELECT COALESCE(MAX(event_id),0) FROM review_storage_acceptances")
            .fetch_one(&mut **tx)
            .await?;
    let started = now();
    let id = uuid::Uuid::new_v4().to_string();
    let window = BackupWindow {
        backup_id: id.clone(),
        started_at_ms: started,
        deadline_ms: started + BACKUP_WINDOW_MS,
        frontier,
        destination: destination.to_owned(),
    };
    sqlx::query("INSERT INTO review_storage_backup_windows(backup_id,state,started_at_ms,deadline_ms,frontier,destination) VALUES(?,'backup_freezing',?,?,?,?)").bind(&id).bind(started).bind(window.deadline_ms).bind(frontier).bind(destination.to_string_lossy().as_ref()).execute(&mut **tx).await?;
    sqlx::query("INSERT INTO review_storage_backup_routes SELECT ?,run_id,epoch FROM review_storage_routes WHERE backend='postgresql_v1'").bind(&id).execute(&mut **tx).await?;
    sqlx::query("UPDATE review_storage_candidates SET lease_until_ms=0 WHERE state IN ('reserved','prepared') AND run_id IN (SELECT run_id FROM review_storage_backup_routes WHERE backup_id=?)").bind(&id).execute(&mut **tx).await?;
    tx.commit().await?;
    Ok(window)
}
pub async fn cancel_backup(pool: &SqlitePool, id: &str) -> Result<()> {
    let mut tx = begin_repository_transaction(pool, "review_storage.backup_cancel").await?;
    sqlx::query("UPDATE review_storage_backup_windows SET state='cancelled',error_code='operator_cancelled' WHERE backup_id=? AND state IN ('backup_freezing','capturing','verifying')").bind(id).execute(&mut **tx).await?;
    tx.commit().await?;
    Ok(())
}
/// Persisted windows resume after restart under their original deadline. A
/// process interruption never promotes a partial directory to last-good.
pub async fn pending_backup(pool: &SqlitePool) -> Result<Option<BackupWindow>> {
    let row:Option<(String,i64,i64,i64,String)>=sqlx::query_as("SELECT backup_id,started_at_ms,deadline_ms,frontier,destination FROM review_storage_backup_windows WHERE state IN ('backup_freezing','capturing','verifying')").fetch_optional(pool).await?;
    Ok(row.map(
        |(backup_id, started_at_ms, deadline_ms, frontier, destination)| BackupWindow {
            backup_id,
            started_at_ms,
            deadline_ms,
            frontier,
            destination: PathBuf::from(destination),
        },
    ))
}
pub async fn complete_backup(pool: &SqlitePool, window: &BackupWindow) -> Result<BackupReceipt> {
    let persisted:Option<(String,i64,i64,String)>=sqlx::query_as("SELECT state,deadline_ms,frontier,destination FROM review_storage_backup_windows WHERE backup_id=?").bind(&window.backup_id).fetch_optional(pool).await?;
    let (state, deadline, frontier, destination) =
        persisted.ok_or_else(|| anyhow!("backup_not_found"))?;
    ensure!(
        ["backup_freezing", "capturing", "verifying"].contains(&state.as_str())
            && deadline == window.deadline_ms
            && frontier == window.frontier
            && Path::new(&destination) == window.destination,
        "backup_window_changed"
    );
    let remaining = deadline - now();
    if remaining <= 0 {
        fail_backup(pool, &window.backup_id, "operating_budget_exceeded").await?;
        anyhow::bail!("operating_budget_exceeded")
    }
    let result = tokio::time::timeout(
        Duration::from_millis(remaining as u64),
        capture_and_verify(pool, window),
    )
    .await;
    let manifest = match result {
        Ok(Ok(value)) => value,
        Ok(Err(e)) => {
            fail_backup(pool, &window.backup_id, "backup_verification_failed").await?;
            return Err(e);
        }
        Err(_) => {
            fail_backup(pool, &window.backup_id, "operating_budget_exceeded").await?;
            anyhow::bail!("operating_budget_exceeded")
        }
    };
    let bytes = serde_json::to_vec(&manifest)?;
    let hash = sha256_hex(&bytes);
    durable(&window.destination, "manifest.json", &bytes).await?;
    let receipt = BackupReceipt {
        backup_id: window.backup_id.clone(),
        frontier: window.frontier,
        manifest_hash: hash.clone(),
        destination: window.destination.clone(),
        verified_at_ms: now(),
    };
    // The service-owned last-good marker is written only after independent restore
    // succeeds. The DbWriter CAS observes cancellation and the deadline again.
    let mut tx = begin_repository_transaction(pool, "review_storage.backup_finish").await?;
    let valid:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM review_storage_backup_windows WHERE backup_id=? AND state IN ('backup_freezing','capturing','verifying') AND deadline_ms>?)").bind(&window.backup_id).bind(now()).fetch_one(&mut **tx).await?;
    ensure!(valid, "backup_window_changed");
    sqlx::query("UPDATE review_storage_backup_windows SET state='verified',manifest_json=? WHERE backup_id=?").bind(serde_json::to_string(&manifest)?).bind(&window.backup_id).execute(&mut **tx).await?;
    sqlx::query("INSERT INTO review_storage_last_verified_backup VALUES(1,?,?,?) ON CONFLICT(singleton) DO UPDATE SET backup_id=excluded.backup_id,manifest_hash=excluded.manifest_hash,verified_at_ms=excluded.verified_at_ms").bind(&window.backup_id).bind(&hash).bind(receipt.verified_at_ms).execute(&mut **tx).await?;
    tx.commit().await?;
    // Marker belongs to this verified directory; it cannot overwrite another
    // backup's marker after a failure or interruption.
    durable(
        &window.destination,
        "last_verified_backup",
        &serde_json::to_vec(&receipt)?,
    )
    .await?;
    Ok(receipt)
}
async fn fail_backup(pool: &SqlitePool, id: &str, reason: &str) -> Result<()> {
    let mut tx = begin_repository_transaction(pool, "review_storage.backup_cancel").await?;
    sqlx::query("UPDATE review_storage_backup_windows SET state='failed',error_code=? WHERE backup_id=? AND state IN ('backup_freezing','capturing','verifying')").bind(reason).bind(id).execute(&mut **tx).await?;
    tx.commit().await?;
    Ok(())
}
async fn capture_pg_pool(pool: &SqlitePool) -> Result<Option<PgPool>> {
    Ok(super::backend::load_backup_session(pool).await?.map(|session| session.pool))
}

pub fn parse_pg_major_version(version_output: &str) -> Result<u32> {
    let trimmed = version_output.trim();
    let tail = trimmed
        .split("(PostgreSQL)")
        .nth(1)
        .unwrap_or(trimmed)
        .trim_start();
    let token = tail.split_whitespace().next().unwrap_or("");
    let digits: String = token.chars().take_while(|c| c.is_ascii_digit()).collect();
    let major: u32 = digits
        .parse()
        .map_err(|_| anyhow!("pg_dump_version_unparseable"))?;
    ensure!(major > 0, "pg_dump_version_unparseable");
    Ok(major)
}

pub async fn resolve_pg_dump(
    pg: &PgPool,
    override_tool: Option<&OsStr>,
) -> Result<(PathBuf, String)> {
    let tool_path = match override_tool {
        Some(path) if !path.is_empty() => PathBuf::from(path),
        _ => match std::env::var_os("CHAINWORKS_REVIEW_STORAGE_PG_DUMP") {
            Some(path) if !path.is_empty() => PathBuf::from(path),
            _ => PathBuf::from("pg_dump"),
        },
    };
    let server_version_num: String =
        super::bounded(sqlx::query_scalar("SHOW server_version_num").fetch_one(pg)).await?;
    let server_version_num: u32 = server_version_num
        .trim()
        .parse()
        .map_err(|_| anyhow!("pg_server_version_unparseable"))?;
    let server_major = server_version_num / 10_000;
    ensure!(server_major > 0, "pg_server_version_unparseable");

    let mut cmd = tokio::process::Command::new(&tool_path);
    cmd.kill_on_drop(true)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .env_remove("PGPASSWORD")
        .arg("--version");
    let output = tokio::time::timeout(Duration::from_secs(5), cmd.output())
        .await
        .map_err(|_| anyhow!("pg_dump_version_timeout"))?
        .map_err(|_| anyhow!("pg_dump_unavailable"))?;
    ensure!(output.status.success(), "pg_dump_unavailable");
    let tool_version = String::from_utf8(output.stdout)
        .map_err(|_| anyhow!("pg_dump_version_unparseable"))?
        .trim()
        .to_owned();
    let tool_major = parse_pg_major_version(&tool_version)?;
    ensure!(
        tool_major == server_major,
        "pg_dump_version_mismatch: tool_major={tool_major} server_major={server_major}"
    );
    Ok((tool_path, tool_version))
}

fn pg_ssl_mode_str(mode: sqlx::postgres::PgSslMode) -> &'static str {
    use sqlx::postgres::PgSslMode;
    match mode {
        PgSslMode::Disable => "disable",
        PgSslMode::Allow => "allow",
        PgSslMode::Prefer => "prefer",
        PgSslMode::Require => "require",
        PgSslMode::VerifyCa => "verify-ca",
        PgSslMode::VerifyFull => "verify-full",
    }
}

async fn capture_pg_dump(pg: &PgPool, tool_path: &Path) -> Result<Vec<u8>> {
    let schema: String =
        super::bounded(sqlx::query_scalar("SELECT current_schema()::text").fetch_one(pg)).await?;
    ensure!(
        !schema.is_empty() && schema.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'),
        StorageError::Integrity
    );
    let opts = pg.connect_options();
    let host = opts
        .get_socket()
        .map(|sock| sock.to_string_lossy().into_owned())
        .unwrap_or_else(|| opts.get_host().to_owned());
    let port = opts.get_port();
    let username = opts.get_username();
    let database = opts.get_database().unwrap_or(username);
    let ssl_mode = pg_ssl_mode_str(opts.get_ssl_mode());

    let mut cmd = tokio::process::Command::new(tool_path);
    // libpq defaults must not supplement this protected connection identity.
    for (name, _) in std::env::vars_os() {
        if name.to_string_lossy().to_ascii_uppercase().starts_with("PG") { cmd.env_remove(name); }
    }
    cmd.kill_on_drop(true)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .env_remove("PGPASSWORD")
        .env("PGSSLMODE", ssl_mode)
        .arg("--no-password")
        .arg("--format=plain")
        .arg("--inserts")
        .arg("--no-owner")
        .arg("--no-privileges")
        .arg(format!("--host={host}"))
        .arg(format!("--port={port}"))
        .arg(format!("--username={username}"))
        .arg(format!("--dbname={database}"))
        .arg(format!("--table={schema}.review_storage_candidates"))
        .arg(format!("--table={schema}.review_storage_outputs"))
        .arg(format!("--table={schema}.review_storage_decisions"));

    let output = tokio::time::timeout(PG_DUMP_TIMEOUT, cmd.output())
        .await
        .map_err(|_| anyhow!("pg_dump_timeout"))?
        .map_err(|_| anyhow!("pg_dump_failed"))?;
    if !output.status.success() {
        anyhow::bail!("pg_dump_failed: exit={:?}", output.status.code());
    }
    let text = std::str::from_utf8(&output.stdout).map_err(|_| StorageError::Integrity)?;
    ensure!(
        !output.stdout.is_empty()
            && text.contains("review_storage_candidates")
            && text.contains("review_storage_outputs")
            && text.contains("review_storage_decisions"),
        StorageError::Integrity
    );
    Ok(output.stdout)
}

async fn capture_and_verify(pool: &SqlitePool, window: &BackupWindow) -> Result<RecoveryManifest> {
    let sqlite = window.destination.join("control-plane.sqlite");
    // VACUUM INTO is SQLite's native, transactionally consistent online snapshot;
    // copying the main file would silently omit committed WAL pages.
    if tokio::fs::try_exists(&sqlite).await? {
        tokio::fs::remove_file(&sqlite).await?;
    }
    sqlx::query("VACUUM main INTO ?")
        .bind(sqlite.to_string_lossy().as_ref())
        .execute(pool)
        .await?;
    tokio::fs::File::open(&sqlite).await?.sync_all().await?;
    let verify = readonly_sqlite(&sqlite).await?;
    let frontier:i64=sqlx::query_scalar("SELECT COALESCE(MAX(a.event_id),0) FROM review_storage_acceptances a JOIN review_storage_backup_routes r ON r.run_id=a.run_id WHERE r.backup_id=?").bind(&window.backup_id).fetch_one(&verify).await?;
    ensure!(frontier <= window.frontier, "backup_frontier_changed");
    let sqlite_schema_version: i64 =
        sqlx::query_scalar("SELECT COALESCE(MAX(version),0) FROM _sqlx_migrations")
            .fetch_one(&verify)
            .await?;
    let logical = logical_digest(&verify, None).await?;
    let ids:Vec<String>=sqlx::query_scalar("SELECT DISTINCT a.candidate_id FROM review_storage_acceptances a JOIN review_storage_candidates c ON c.candidate_id=a.candidate_id WHERE a.event_id<=? AND (EXISTS(SELECT 1 FROM review_storage_locations l JOIN review_storage_routes r ON r.run_id=l.run_id WHERE l.candidate_id=a.candidate_id AND r.backend='postgresql_v1') OR EXISTS(SELECT 1 FROM review_storage_decisions d JOIN review_storage_routes r ON r.run_id=d.run_id WHERE d.candidate_id=a.candidate_id AND r.backend='postgresql_v1')) ORDER BY a.event_id").bind(window.frontier).fetch_all(&verify).await?;
    let session = if ids.is_empty() {
        None
    } else {
        Some(super::backend::load_backup_session(pool).await?.ok_or(StorageError::Unavailable)?)
    };
    let pg = session.as_ref().map(|session| session.pool.clone());
    let mut candidates = vec![];
    if let Some(pg) = &pg {
        for id in ids {
            candidates.push(capture_candidate(pg, &id).await?);
        }
    }
    let root = bodies::root_for_conn(&mut *pool.acquire().await?).await?;
    let mut body_files = BTreeMap::new();
    for candidate in &candidates {
        for output in all_bodies(candidate) {
            let original = bodies::read(&root, &output.body_ref).await?;
            ensure!(original == output.bytes, StorageError::Integrity);
            let relative = format!(
                "bodies/{}/{}",
                sha256_hex(output.body_ref.access_scope_id.as_bytes()),
                output.body_ref.sha256
            );
            let final_path = window.destination.join(&relative);
            let parent = final_path.parent().ok_or(StorageError::Integrity)?;
            private_directory(parent).await?;
            durable(parent, &output.body_ref.sha256, &original)
                .await
                .context("copy scoped review body into backup")?;
            body_files.insert(relative, sha256_hex(&original));
        }
    }
    // Preserve legacy SQLite external bodies as well: accepted local history can
    // coexist with PostgreSQL history in the same service snapshot.
    let file: String =
        sqlx::query_scalar("SELECT file FROM pragma_database_list WHERE name='main'")
            .fetch_one(pool)
            .await?;
    let legacy_root = PathBuf::from(format!("{file}.workflow-objects"));
    let external:Vec<String>=sqlx::query_scalar("SELECT DISTINCT o.sha256 FROM workflow_output_objects o JOIN workflow_output_versions v ON v.sha256=o.sha256 JOIN review_storage_routes r ON r.run_id=v.run_id WHERE o.inline_body IS NULL AND (r.backend='sqlite_indexed_v1' OR NOT EXISTS(SELECT 1 FROM review_storage_locations l WHERE l.run_id=v.run_id AND l.name=v.name AND l.generation=v.generation)) ORDER BY o.sha256").fetch_all(&verify).await?;
    for hash in external {
        ensure!(
            hash.len() == 64 && hash.bytes().all(|c| c.is_ascii_hexdigit()),
            StorageError::Integrity
        );
        let bytes = tokio::fs::read(legacy_root.join(&hash))
            .await
            .context("capture local external workflow body")?;
        ensure!(sha256_hex(&bytes) == hash, StorageError::Integrity);
        let dir = window.destination.join("workflow-objects");
        private_directory(&dir).await?;
        durable(&dir, &hash, &bytes).await?;
        body_files.insert(format!("workflow-objects/{hash}"), hash);
    }
    let sqlite_sha256 = sha256_hex(&tokio::fs::read(&sqlite).await?);
    let mut component_hashes = BTreeMap::new();
    component_hashes.insert("control-plane.sqlite".into(), sqlite_sha256.clone());
    for (relative, hash) in &body_files {
        component_hashes.insert(relative.clone(), hash.clone());
    }
    let mut native_export_sha256 = None;
    let mut logical_export_format = String::new();
    let (pg_version, pg_wal_lsn, pg_schema_version, pg_dump_sha256, pg_dump_tool_version) =
        if let Some(pg) = &pg {
            let pg_version = super::bounded(sqlx::query_scalar::<_, String>("SHOW server_version").fetch_one(pg)).await?;
            let pg_wal_lsn = super::bounded(sqlx::query_scalar::<_, String>("SELECT pg_current_wal_lsn()::text").fetch_one(pg)).await?;
            let (dump_sha, tool_version) = if session.as_ref().is_some_and(|session| session.native) {
                let export = capture_native_export(pg).await?;
                let bytes = serde_json::to_vec(&export)?;
                durable(&window.destination, "review_storage.native-logical.json", &bytes).await?;
                let hash = sha256_hex(&bytes);
                component_hashes.insert("review_storage.native-logical.json".into(), hash.clone());
                native_export_sha256 = Some(hash);
                logical_export_format = "native_logical_v1".into();
                ("unused".into(), "unused".into())
            } else {
                // External pg_dump is an unverified fixture diagnostic only.
                // Production credentials never leave the native SQLx client.
                let (tool, version) = resolve_pg_dump(pg, None).await?;
                let bytes = capture_pg_dump(pg, &tool).await?;
                durable(&window.destination, "review_storage.pg_dump.sql", &bytes).await?;
                let hash = sha256_hex(&bytes);
                component_hashes.insert("review_storage.pg_dump.sql".into(), hash.clone());
                logical_export_format = "fixture_pg_dump_plain_v1".into();
                (hash, version)
            };
            (pg_version, pg_wal_lsn, PG_SCHEMA_VERSION.to_owned(), dump_sha, tool_version)
        } else {
            ("unused".into(), "unused".into(), "unused".into(), "unused".into(), "unused".into())
        };
    let manifest = RecoveryManifest {
        contract: "review_storage_v1".into(),
        backup_id: window.backup_id.clone(),
        frontier: window.frontier,
        sqlite_sha256,
        sqlite_logical_digest: logical,
        sqlite_schema_version,
        pg_schema_version,
        pg_dump_sha256,
        pg_dump_tool_version,
        logical_export_format,
        native_export_sha256,
        candidates,
        body_files,
        component_hashes,
        pg_version,
        pg_wal_lsn,
        created_at_ms: now(),
    };
    verify.close().await;
    verify_manifest(&window.destination, &manifest, pg.as_ref())
        .await
        .context("independent backup verification")?;
    Ok(manifest)
}
async fn capture_candidate(pg: &PgPool, id: &str) -> Result<CapturedCandidate> {
    let r=super::bounded(sqlx::query("SELECT candidate_id,run_id,request_hash,manifest_hash,manifest_json,created_at FROM review_storage_candidates WHERE candidate_id=$1").bind(id).fetch_optional(pg)).await?.ok_or(StorageError::Missing)?;
    let json: String = r.try_get(4)?;
    let manifest: Manifest = serde_json::from_str(&json)?;
    let hash: String = r.try_get(3)?;
    ensure!(sha256_hex(json.as_bytes()) == hash, StorageError::Integrity);
    let rows=super::bounded(sqlx::query("SELECT name,access_scope_id,sha256,size_bytes,mime_type,body FROM review_storage_outputs WHERE candidate_id=$1 ORDER BY name").bind(id).fetch_all(pg)).await?;
    let mut outputs = vec![];
    for row in rows {
        let name: String = row.try_get(0)?;
        let reference = BodyRef {
            access_scope_id: row.try_get(1)?,
            sha256: row.try_get(2)?,
            size_bytes: row.try_get(3)?,
            mime_type: row.try_get(4)?,
        };
        let bytes: Vec<u8> = row.try_get(5)?;
        ensure!(
            bytes.len() as i64 == reference.size_bytes
                && sha256_hex(&bytes) == reference.sha256
                && manifest.outputs.get(&name) == Some(&reference),
            StorageError::Integrity
        );
        outputs.push(CapturedOutput {
            name,
            body_ref: reference,
            bytes,
        });
    }
    ensure!(
        outputs.len()
            == manifest
                .outputs
                .keys()
                .filter(|name| super::is_review_output(name))
                .count(),
        StorageError::Missing
    );
    let rows=super::bounded(sqlx::query("SELECT fragment_id,output_name,decision_id,selector,source_sha256,access_scope_id,sha256,size_bytes,mime_type,body FROM review_storage_decisions WHERE candidate_id=$1 ORDER BY fragment_id").bind(id).fetch_all(pg)).await?;
    let mut decisions = vec![];
    for row in rows {
        decisions.push(CapturedDecision {
            fragment_id: row.try_get(0)?,
            decision_id: row.try_get(2)?,
            selector: row.try_get(3)?,
            source_sha256: row.try_get(4)?,
            output: CapturedOutput {
                name: row.try_get(1)?,
                body_ref: BodyRef {
                    access_scope_id: row.try_get(5)?,
                    sha256: row.try_get(6)?,
                    size_bytes: row.try_get(7)?,
                    mime_type: row.try_get(8)?,
                },
                bytes: row.try_get(9)?,
            },
        });
    }
    let candidate = CapturedCandidate {
        candidate_id: r.try_get(0)?,
        run_id: r.try_get(1)?,
        request_hash: r.try_get(2)?,
        manifest_hash: hash,
        manifest_json: json,
        created_at: r.try_get(5)?,
        outputs,
        decisions,
    };
    validate_candidate(&candidate)?;
    Ok(candidate)
}
enum DumpSegment<'a> {
    Code(&'a str),
    Literal(&'a str),
}

fn split_pg_dump_statements(sql: &str) -> Result<Vec<Vec<DumpSegment<'_>>>> {
    let bytes = sql.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut at_line_start = true;
    let mut code_start = 0usize;
    let mut statements: Vec<Vec<DumpSegment<'_>>> = Vec::new();
    let mut current: Vec<DumpSegment<'_>> = Vec::new();

    while i < len {
        let b = bytes[i];
        if at_line_start && (b == b' ' || b == b'\t') {
            i += 1;
            continue;
        }
        // Skip psql meta-commands (e.g. \restrict / \unrestrict in PG 17.6+).
        if at_line_start && b == b'\\' {
            if i > code_start {
                current.push(DumpSegment::Code(&sql[code_start..i]));
            }
            while i < len && bytes[i] != b'\n' {
                i += 1;
            }
            if i < len && bytes[i] == b'\n' {
                i += 1;
            }
            code_start = i;
            at_line_start = true;
            continue;
        }
        if b == b'-' && i + 1 < len && bytes[i + 1] == b'-' {
            if i > code_start {
                current.push(DumpSegment::Code(&sql[code_start..i]));
            }
            while i < len && bytes[i] != b'\n' {
                i += 1;
            }
            if i < len && bytes[i] == b'\n' {
                i += 1;
                at_line_start = true;
            }
            code_start = i;
            continue;
        }
        if b == b'/' && i + 1 < len && bytes[i + 1] == b'*' {
            if i > code_start {
                current.push(DumpSegment::Code(&sql[code_start..i]));
            }
            i += 2;
            let mut depth = 1usize;
            while i < len && depth > 0 {
                if bytes[i] == b'/' && i + 1 < len && bytes[i + 1] == b'*' {
                    depth += 1;
                    i += 2;
                } else if bytes[i] == b'*' && i + 1 < len && bytes[i + 1] == b'/' {
                    depth -= 1;
                    i += 2;
                } else {
                    i += 1;
                }
            }
            ensure!(depth == 0, StorageError::Integrity);
            code_start = i;
            at_line_start = false;
            continue;
        }
        if b == b'\'' || ((b == b'E' || b == b'e') && i + 1 < len && bytes[i + 1] == b'\'') {
            let escape_backslash = b != b'\'';
            let lit_start = i;
            if i > code_start {
                current.push(DumpSegment::Code(&sql[code_start..i]));
            }
            i += if escape_backslash { 2 } else { 1 };
            let mut closed = false;
            while i < len {
                if escape_backslash && bytes[i] == b'\\' {
                    i += 2;
                    continue;
                }
                if bytes[i] == b'\'' {
                    if i + 1 < len && bytes[i + 1] == b'\'' {
                        i += 2;
                        continue;
                    }
                    i += 1;
                    closed = true;
                    break;
                }
                i += 1;
            }
            ensure!(closed, StorageError::Integrity);
            current.push(DumpSegment::Literal(&sql[lit_start..i]));
            code_start = i;
            at_line_start = false;
            continue;
        }
        if b == b'"' {
            i += 1;
            let mut closed = false;
            while i < len {
                if bytes[i] == b'"' {
                    if i + 1 < len && bytes[i + 1] == b'"' {
                        i += 2;
                        continue;
                    }
                    i += 1;
                    closed = true;
                    break;
                }
                i += 1;
            }
            ensure!(closed, StorageError::Integrity);
            at_line_start = false;
            continue;
        }
        if b == b'$' {
            if let Some(rel_end) = bytes[i + 1..].iter().position(|c| *c == b'$') {
                let tag = &sql[i..=i + 1 + rel_end];
                let tag_body = &tag[1..tag.len() - 1];
                let valid_tag = tag_body.is_empty()
                    || (tag_body
                        .as_bytes()
                        .first()
                        .is_some_and(|c| c.is_ascii_alphabetic() || *c == b'_')
                        && tag_body
                            .bytes()
                            .all(|c| c.is_ascii_alphanumeric() || c == b'_'));
                if valid_tag {
                    let lit_start = i;
                    if i > code_start {
                        current.push(DumpSegment::Code(&sql[code_start..i]));
                    }
                    i += tag.len();
                    let rest = &sql[i..];
                    let end_offset = rest.find(tag).ok_or(StorageError::Integrity)?;
                    i += end_offset + tag.len();
                    current.push(DumpSegment::Literal(&sql[lit_start..i]));
                    code_start = i;
                    at_line_start = false;
                    continue;
                }
            }
        }
        if b == b';' {
            if i > code_start {
                current.push(DumpSegment::Code(&sql[code_start..i]));
            }
            statements.push(std::mem::take(&mut current));
            i += 1;
            code_start = i;
            at_line_start = false;
            continue;
        }
        at_line_start = b == b'\n';
        i += 1;
    }
    if code_start < len {
        current.push(DumpSegment::Code(&sql[code_start..len]));
    }
    if current.iter().any(|seg| match seg {
        DumpSegment::Code(s) => !s.trim().is_empty(),
        DumpSegment::Literal(_) => true,
    }) {
        statements.push(current);
    }
    Ok(statements)
}

fn detect_dump_source_schema(statements: &[Vec<DumpSegment<'_>>]) -> Result<String> {
    for stmt in statements {
        let code: String = stmt
            .iter()
            .filter_map(|s| match s {
                DumpSegment::Code(c) => Some(*c),
                DumpSegment::Literal(_) => None,
            })
            .collect();
        let normalized = code.split_whitespace().collect::<Vec<_>>().join(" ");
        let upper = normalized.to_ascii_uppercase();
        if let Some(rest) = upper.strip_prefix("CREATE TABLE ") {
            let orig_rest = normalized["CREATE TABLE ".len()..].trim_start();
            let target = orig_rest
                .split([' ', '('])
                .next()
                .unwrap_or("")
                .trim();
            if let Some((raw_schema, raw_table)) = target.split_once('.') {
                let schema = raw_schema.trim_matches('"');
                let table = raw_table.trim_matches('"');
                if table == "review_storage_candidates"
                    && !schema.is_empty()
                    && schema.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
                {
                    let _ = rest;
                    return Ok(schema.to_owned());
                }
            }
        }
    }
    Err(StorageError::Integrity.into())
}

fn prepare_pg_dump_for_temp_verify(sql: &str) -> Result<Vec<String>> {
    let statements = split_pg_dump_statements(sql)?;
    let src_schema = detect_dump_source_schema(&statements)?;
    let plain_prefix = format!("{src_schema}.review_storage_");
    let quoted_prefix = format!("\"{src_schema}\".review_storage_");
    let quoted_both = format!("\"{src_schema}\".\"review_storage_");
    let quoted_tbl = format!("{src_schema}.\"review_storage_");

    let mut prepared = Vec::new();
    let mut created_candidates = false;
    let mut created_outputs = false;
    let mut created_decisions = false;

    for stmt in statements {
        let mut rebuilt = String::new();
        let mut code_only = String::new();
        for seg in stmt {
            match seg {
                DumpSegment::Code(c) => {
                    let replaced = c
                        .replace(&quoted_both, "pg_temp.\"review_storage_")
                        .replace(&quoted_tbl, "pg_temp.\"review_storage_")
                        .replace(&quoted_prefix, "pg_temp.review_storage_")
                        .replace(&plain_prefix, "pg_temp.review_storage_");
                    code_only.push_str(&replaced);
                    rebuilt.push_str(&replaced);
                }
                DumpSegment::Literal(l) => rebuilt.push_str(l),
            }
        }
        let normalized_code = code_only.split_whitespace().collect::<Vec<_>>().join(" ");
        if normalized_code.is_empty() {
            continue;
        }
        let upper = normalized_code.to_ascii_uppercase();
        if upper.starts_with("SET STATEMENT_TIMEOUT")
            || upper.starts_with("SET LOCK_TIMEOUT")
            || upper.starts_with("SET IDLE_IN_TRANSACTION_SESSION_TIMEOUT")
            || upper.starts_with("SET TRANSACTION_TIMEOUT")
            || upper.starts_with("SET DEFAULT_TABLESPACE")
            || upper.starts_with("SET DEFAULT_TABLE_ACCESS_METHOD")
            || upper.starts_with("SELECT PG_CATALOG.SET_CONFIG")
        {
            continue;
        }
        let allowed = upper.starts_with("SET ")
            || upper.starts_with("CREATE TABLE PG_TEMP.REVIEW_STORAGE_")
            || upper.starts_with("INSERT INTO PG_TEMP.REVIEW_STORAGE_")
            || upper.starts_with("ALTER TABLE ONLY PG_TEMP.REVIEW_STORAGE_")
            || upper.starts_with("ALTER TABLE PG_TEMP.REVIEW_STORAGE_");
        ensure!(allowed, StorageError::Integrity);
        if upper.starts_with("CREATE TABLE PG_TEMP.REVIEW_STORAGE_CANDIDATES") {
            created_candidates = true;
        } else if upper.starts_with("CREATE TABLE PG_TEMP.REVIEW_STORAGE_OUTPUTS") {
            created_outputs = true;
        } else if upper.starts_with("CREATE TABLE PG_TEMP.REVIEW_STORAGE_DECISIONS") {
            created_decisions = true;
        }
        prepared.push(rebuilt);
    }
    ensure!(
        created_candidates && created_outputs && created_decisions,
        StorageError::Integrity
    );
    Ok(prepared)
}

/// Explicit native administrative proof: export using the dedicated backup
/// credential, restore into independent temporary tables, and compare every row.
/// This does not create admission proof or mutate service-owned last-good state.
pub async fn prove_authenticated_backup_export(session: &super::backend::BackupSession) -> Result<()> {
    ensure!(session.native, "backup_credentials_unavailable");
    let export = tokio::time::timeout(PG_DUMP_VERIFY_TIMEOUT, capture_native_export(&session.pool))
        .await.map_err(|_| StorageError::Unavailable)??;
    // Serialize and parse the independent export boundary before restore.
    let encoded = serde_json::to_vec(&export)?;
    let decoded: NativeLogicalExport = serde_json::from_slice(&encoded)?;
    let mut conn = super::bounded(session.pool.acquire()).await?;
    tokio::time::timeout(PG_DUMP_VERIFY_TIMEOUT, async {
        let mut tx = conn.begin().await?;
        restore_native_export(&mut tx, &decoded).await?;
        tx.rollback().await?;
        Ok::<_, anyhow::Error>(())
    }).await.map_err(|_| StorageError::Unavailable)??;
    Ok(())
}

/// Verification restores into an independent SQLite connection and isolated
/// temporary PostgreSQL verification tables before publishing any last-good state.
async fn verify_manifest(root: &Path, m: &RecoveryManifest, pg: Option<&PgPool>) -> Result<()> {
    ensure!(m.contract == "review_storage_v1", StorageError::Integrity);
    ensure!(
        m.sqlite_schema_version <= crate::migrate::binary_schema_version() as i64,
        "incompatible_runtime_schema_version"
    );
    ensure!(
        sha256_hex(&tokio::fs::read(root.join("control-plane.sqlite")).await?) == m.sqlite_sha256,
        StorageError::Integrity
    );
    ensure!(
        m.component_hashes.get("control-plane.sqlite") == Some(&m.sqlite_sha256),
        StorageError::Integrity
    );
    let sqlite = readonly_sqlite(&root.join("control-plane.sqlite")).await?;
    let check: String = sqlx::query_scalar("PRAGMA integrity_check")
        .fetch_one(&sqlite)
        .await?;
    ensure!(check == "ok", StorageError::Integrity);
    let snapshot_schema_version: i64 =
        sqlx::query_scalar("SELECT COALESCE(MAX(version),0) FROM _sqlx_migrations")
            .fetch_one(&sqlite)
            .await?;
    ensure!(
        snapshot_schema_version == m.sqlite_schema_version,
        StorageError::Integrity
    );
    ensure!(
        logical_digest(&sqlite, None).await? == m.sqlite_logical_digest,
        StorageError::Integrity
    );
    let accepted:Vec<(String,String)>=sqlx::query_as("SELECT a.candidate_id,a.manifest_hash FROM review_storage_acceptances a JOIN review_storage_candidates c USING(candidate_id) WHERE (EXISTS(SELECT 1 FROM review_storage_locations l JOIN review_storage_routes r ON r.run_id=l.run_id WHERE l.candidate_id=a.candidate_id AND r.backend='postgresql_v1') OR EXISTS(SELECT 1 FROM review_storage_decisions d JOIN review_storage_routes r ON r.run_id=d.run_id WHERE d.candidate_id=a.candidate_id AND r.backend='postgresql_v1')) AND a.event_id<=? ORDER BY a.event_id").bind(m.frontier).fetch_all(&sqlite).await?;
    ensure!(accepted.len() == m.candidates.len(), StorageError::Missing);
    for (id, hash) in accepted {
        let c = m
            .candidates
            .iter()
            .find(|c| c.candidate_id == id)
            .ok_or(StorageError::Missing)?;
        ensure!(
            c.manifest_hash == hash && sha256_hex(c.manifest_json.as_bytes()) == hash,
            StorageError::Integrity
        );
    }
    for candidate in &m.candidates {
        validate_candidate(candidate)?;
        let accepted:Option<(String,String)>=sqlx::query_as("SELECT a.manifest_hash,c.manifest_json FROM review_storage_acceptances a JOIN review_storage_candidates c USING(candidate_id) WHERE a.candidate_id=?").bind(&candidate.candidate_id).fetch_optional(&sqlite).await?;
        ensure!(
            accepted
                == Some((
                    candidate.manifest_hash.clone(),
                    candidate.manifest_json.clone()
                )),
            StorageError::Integrity
        );
        for output in all_bodies(candidate) {
            let relative = format!(
                "bodies/{}/{}",
                sha256_hex(output.body_ref.access_scope_id.as_bytes()),
                output.body_ref.sha256
            );
            let bytes = tokio::fs::read(root.join(&relative))
                .await
                .with_context(|| format!("verify captured scoped body {relative}"))?;
            ensure!(
                bytes == output.bytes
                    && bytes.len() as i64 == output.body_ref.size_bytes
                    && m.body_files.get(&relative) == Some(&output.body_ref.sha256),
                StorageError::Integrity
            );
        }
    }
    for (relative, hash) in &m.body_files {
        ensure!(
            !Path::new(relative).is_absolute()
                && !Path::new(relative)
                    .components()
                    .any(|c| matches!(c, std::path::Component::ParentDir)),
            StorageError::Integrity
        );
        ensure!(
            sha256_hex(&tokio::fs::read(root.join(relative)).await?) == *hash,
            StorageError::Integrity
        );
        ensure!(
            m.component_hashes.get(relative) == Some(hash),
            StorageError::Integrity
        );
    }
    if !m.candidates.is_empty() || m.pg_dump_sha256 != "unused" || m.native_export_sha256.is_some() {
        ensure!(m.pg_schema_version == PG_SCHEMA_VERSION, "incompatible_pg_schema_version");
        let native_export = if m.logical_export_format == "native_logical_v1" {
            let expected = m.native_export_sha256.as_ref().ok_or(StorageError::Integrity)?;
            ensure!(m.pg_dump_sha256 == "unused" && m.pg_dump_tool_version == "unused"
                && m.component_hashes.get("review_storage.native-logical.json") == Some(expected), StorageError::Integrity);
            let bytes = tokio::fs::read(root.join("review_storage.native-logical.json")).await?;
            ensure!(sha256_hex(&bytes) == *expected, StorageError::Integrity);
            Some(serde_json::from_slice::<NativeLogicalExport>(&bytes)?)
        } else {
            ensure!(m.logical_export_format.is_empty() || m.logical_export_format == "fixture_pg_dump_plain_v1", StorageError::Integrity);
            ensure!(m.native_export_sha256.is_none() && m.pg_dump_tool_version != "unused", StorageError::Integrity);
            None
        };
        let statements = if native_export.is_some() { vec![] } else {
            ensure!(m.component_hashes.get("review_storage.pg_dump.sql") == Some(&m.pg_dump_sha256), StorageError::Integrity);
            let dump_bytes = tokio::fs::read(root.join("review_storage.pg_dump.sql")).await.context("read captured pg_dump")?;
            ensure!(sha256_hex(&dump_bytes) == m.pg_dump_sha256, StorageError::Integrity);
            prepare_pg_dump_for_temp_verify(std::str::from_utf8(&dump_bytes).map_err(|_| StorageError::Integrity)?)?
        };

        let pg = pg.ok_or(StorageError::Unavailable)?;
        let mut conn = super::bounded(pg.acquire()).await?;
        tokio::time::timeout(PG_DUMP_VERIFY_TIMEOUT, async {
            let mut tx = conn.begin().await?;
            sqlx::raw_sql("DROP TABLE IF EXISTS pg_temp.review_storage_decisions, pg_temp.review_storage_outputs, pg_temp.review_storage_candidates")
                .execute(&mut *tx)
                .await?;
            if let Some(export) = &native_export { restore_native_export(&mut tx, export).await?; }
            for stmt in &statements {
                sqlx::raw_sql(sqlx::AssertSqlSafe(stmt.as_str()))
                    .execute(&mut *tx)
                    .await
                    .map_err(|_| StorageError::Integrity)?;
            }
            for c in &m.candidates {
                let cand_row = sqlx::query(
                    "SELECT run_id,request_hash,manifest_hash,manifest_json,created_at FROM pg_temp.review_storage_candidates WHERE candidate_id=$1",
                )
                .bind(&c.candidate_id)
                .fetch_optional(&mut *tx)
                .await?
                .ok_or(StorageError::Missing)?;
                ensure!(
                    cand_row.try_get::<String, _>("run_id")? == c.run_id
                        && cand_row.try_get::<String, _>("request_hash")? == c.request_hash
                        && cand_row.try_get::<String, _>("manifest_hash")? == c.manifest_hash
                        && cand_row.try_get::<String, _>("manifest_json")? == c.manifest_json
                        && cand_row.try_get::<i64, _>("created_at")? == c.created_at,
                    StorageError::Integrity
                );

                let out_rows = sqlx::query(
                    "SELECT name,access_scope_id,sha256,size_bytes,mime_type,body FROM pg_temp.review_storage_outputs WHERE candidate_id=$1 ORDER BY name",
                )
                .bind(&c.candidate_id)
                .fetch_all(&mut *tx)
                .await?;
                ensure!(out_rows.len() == c.outputs.len(), StorageError::Integrity);
                for o in &c.outputs {
                    let row = out_rows
                        .iter()
                        .find(|r| r.get::<String, _>("name") == o.name)
                        .ok_or(StorageError::Missing)?;
                    ensure!(
                        row.try_get::<String, _>("access_scope_id")? == o.body_ref.access_scope_id
                            && row.try_get::<String, _>("sha256")? == o.body_ref.sha256
                            && row.try_get::<i64, _>("size_bytes")? == o.body_ref.size_bytes
                            && row.try_get::<String, _>("mime_type")? == o.body_ref.mime_type
                            && row.try_get::<Vec<u8>, _>("body")? == o.bytes,
                        StorageError::Integrity
                    );
                }

                let dec_rows = sqlx::query(
                    "SELECT fragment_id,output_name,decision_id,selector,source_sha256,access_scope_id,sha256,size_bytes,mime_type,body FROM pg_temp.review_storage_decisions WHERE candidate_id=$1 ORDER BY fragment_id",
                )
                .bind(&c.candidate_id)
                .fetch_all(&mut *tx)
                .await?;
                ensure!(dec_rows.len() == c.decisions.len(), StorageError::Integrity);
                for d in &c.decisions {
                    let row = dec_rows
                        .iter()
                        .find(|r| r.get::<String, _>("fragment_id") == d.fragment_id)
                        .ok_or(StorageError::Missing)?;
                    ensure!(
                        row.try_get::<String, _>("output_name")? == d.output.name
                            && row.try_get::<String, _>("decision_id")? == d.decision_id
                            && row.try_get::<String, _>("selector")? == d.selector
                            && row.try_get::<String, _>("source_sha256")? == d.source_sha256
                            && row.try_get::<String, _>("access_scope_id")?
                                == d.output.body_ref.access_scope_id
                            && row.try_get::<String, _>("sha256")? == d.output.body_ref.sha256
                            && row.try_get::<i64, _>("size_bytes")? == d.output.body_ref.size_bytes
                            && row.try_get::<String, _>("mime_type")? == d.output.body_ref.mime_type
                            && row.try_get::<Vec<u8>, _>("body")? == d.output.bytes,
                        StorageError::Integrity
                    );
                }
            }
            tx.rollback().await?;
            Ok::<_, anyhow::Error>(())
        })
        .await
        .map_err(|_| StorageError::Unavailable)??;
    } else {
        ensure!(m.pg_schema_version == "unused", StorageError::Integrity);
    }
    sqlite.close().await;
    Ok(())
}
async fn readonly_sqlite(path: &Path) -> Result<SqlitePool> {
    Ok(sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(2)
        .connect_with(
            sqlx::sqlite::SqliteConnectOptions::new()
                .filename(path)
                .read_only(true)
                .foreign_keys(true),
        )
        .await?)
}
async fn private_directory(path: &Path) -> Result<()> {
    tokio::fs::create_dir_all(path).await?;
    let meta = tokio::fs::symlink_metadata(path).await?;
    ensure!(
        meta.is_dir() && !meta.file_type().is_symlink(),
        "invalid_backup_destination"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        tokio::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).await?;
    }
    Ok(())
}
fn free_disk_bytes(path: &Path) -> Result<u64> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        let path = std::ffi::CString::new(path.as_os_str().as_bytes())?;
        let mut stat = std::mem::MaybeUninit::<libc::statvfs>::uninit();
        // SAFETY: CString is NUL terminated; stat points to writable statvfs storage.
        let result = unsafe { libc::statvfs(path.as_ptr(), stat.as_mut_ptr()) };
        ensure!(result == 0, "backup_disk_measurement_failed");
        // SAFETY: successful statvfs initialized the structure.
        let stat = unsafe { stat.assume_init() };
        Ok((stat.f_bavail as u64).saturating_mul(stat.f_frsize as u64))
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        anyhow::bail!("backup_disk_measurement_unavailable")
    }
}
async fn durable(root: &Path, name: &str, bytes: &[u8]) -> Result<()> {
    let dest = root.join(name);
    if tokio::fs::try_exists(&dest).await? {
        let existing = tokio::fs::read(&dest).await?;
        if existing == bytes {
            return Ok(());
        }
        tokio::fs::remove_file(&dest).await?;
    }
    let temp = root.join(format!(".incoming-{}", uuid::Uuid::new_v4()));
    write_and_commit(bytes, &temp, &dest, root).await?;
    Ok(())
}

/// Hash exact local records, rather than only body or manifest digests. This
/// includes producing generations, absences, receipts, approvals and policy.
async fn logical_digest(pool: &SqlitePool, run: Option<RunId>) -> Result<String> {
    let mut conn = pool.acquire().await?;
    logical_digest_conn(&mut conn, run).await
}
async fn logical_digest_conn(
    conn: &mut sqlx::SqliteConnection,
    run: Option<RunId>,
) -> Result<String> {
    let tables = [
        "workflow_output_generations",
        "workflow_output_versions",
        "workflow_output_absences",
        "workflow_output_input_provenance",
        "review_storage_acceptances",
        "review_storage_locations",
        "review_storage_decisions",
        "review_source_access_policies",
        "review_scope_plans",
        "review_item_revisions",
        "review_item_decisions",
        "review_criterion_assignments",
        "review_context_heads",
        "review_decision_heads",
    ];
    let mut records: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for table in tables {
        let columns: Vec<String> =
            sqlx::query_scalar("SELECT name FROM pragma_table_info(?) ORDER BY cid")
                .bind(&table)
                .fetch_all(&mut *conn)
                .await?;
        if columns.is_empty() {
            continue;
        }
        ensure!(
            columns
                .iter()
                .all(|c| c.chars().all(|b| b.is_ascii_alphanumeric() || b == '_')),
            StorageError::Integrity
        );
        let json_expr = columns
            .iter()
            .flat_map(|c| [format!("'{c}'"), format!("\"{c}\"")])
            .collect::<Vec<_>>()
            .join(",");
        let mut q = format!("SELECT json_object({json_expr}) FROM {table}");
        if run.is_some() {
            q.push_str(" WHERE run_id=?");
        }
        let mut query = sqlx::query_scalar::<_, String>(sqlx::AssertSqlSafe(q.as_str()));
        if let Some(run) = run {
            query = query.bind(run.to_string());
        }
        let mut rows = query.fetch_all(&mut *conn).await?;
        rows.sort();
        records.insert(table.to_owned(), rows);
    }
    // Approval and artifact binding table names evolve independently. Include all
    // existing run-owned approval tables by schema discovery.
    let approval_tables:Vec<String>=sqlx::query_scalar("SELECT name FROM sqlite_master WHERE type='table' AND (name LIKE '%approval%' OR name='artifact_contract_generations') ORDER BY name").fetch_all(&mut *conn).await?;
    for table in approval_tables {
        ensure!(
            table.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'),
            StorageError::Integrity
        );
        let columns: Vec<String> =
            sqlx::query_scalar("SELECT name FROM pragma_table_info(?) ORDER BY cid")
                .bind(&table)
                .fetch_all(&mut *conn)
                .await?;
        if !columns.iter().any(|c| c == "run_id") {
            continue;
        }
        ensure!(
            columns
                .iter()
                .all(|c| c.chars().all(|b| b.is_ascii_alphanumeric() || b == '_')),
            StorageError::Integrity
        );
        let expr = columns
            .iter()
            .flat_map(|c| [format!("'{c}'"), format!("\"{c}\"")])
            .collect::<Vec<_>>()
            .join(",");
        let q = format!(
            "SELECT json_object({expr}) FROM {table}{}",
            if run.is_some() { " WHERE run_id=?" } else { "" }
        );
        let mut query = sqlx::query_scalar::<_, String>(sqlx::AssertSqlSafe(q.as_str()));
        if let Some(run) = run {
            query = query.bind(run.to_string());
        }
        let mut rows = query.fetch_all(&mut *conn).await?;
        rows.sort();
        records.insert(table, rows);
    }
    Ok(sha256_hex(&serde_json::to_vec(&records)?))
}

/// Archive one accepted event independently from the live PostgreSQL database.
/// The SQLite event remains authoritative; missing later archives are gaps.
pub async fn archive_event(pool: &SqlitePool, event_id: i64, destination: &Path) -> Result<String> {
    let id: Option<String> =
        sqlx::query_scalar("SELECT candidate_id FROM review_storage_acceptances WHERE event_id=?")
            .bind(event_id)
            .fetch_optional(pool)
            .await?;
    let id = id.ok_or(StorageError::Missing)?;
    let pg = capture_pg_pool(pool)
        .await?
        .ok_or(StorageError::Unavailable)?;
    let candidate = capture_candidate(&pg, &id).await?;
    private_directory(destination).await?;
    let bytes = serde_json::to_vec(&candidate)?;
    let hash = sha256_hex(&bytes);
    let name = format!("accepted-{event_id}-{hash}.json");
    durable(destination, &name, &bytes).await?;
    let checked: CapturedCandidate =
        serde_json::from_slice(&tokio::fs::read(destination.join(&name)).await?)?;
    ensure!(
        serde_json::to_vec(&checked)? == bytes,
        StorageError::Integrity
    );
    let mut tx = begin_repository_transaction(pool, "review_storage.archive_record").await?;
    sqlx::query("INSERT INTO review_storage_archives VALUES(?,?,?,?) ON CONFLICT(event_id) DO UPDATE SET archive_path=excluded.archive_path,manifest_hash=excluded.manifest_hash,verified_at_ms=excluded.verified_at_ms").bind(event_id).bind(destination.join(name).to_string_lossy().as_ref()).bind(&hash).bind(now()).execute(&mut **tx).await?;
    tx.commit().await?;
    Ok(hash)
}
/// Restore application logical rows through the backup then contiguous verified
/// archives. Missing B is explicit and leaves its dependent route held.
pub async fn restore_postgresql(
    pool: &SqlitePool,
    backup: &Path,
    target: &PgPool,
) -> Result<Vec<(String, i64)>> {
    let mut tx = begin_repository_transaction(pool, "review_storage.backup_begin").await?;
    let blocked:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM review_storage_backup_windows WHERE state IN ('backup_freezing','capturing','verifying')) OR EXISTS(SELECT 1 FROM review_storage_routes WHERE state='freezing')").fetch_one(&mut **tx).await?;
    ensure!(!blocked, "review_storage_lifecycle_busy");
    sqlx::query("UPDATE review_storage_routes SET state='held',epoch=epoch+1 WHERE backend='postgresql_v1' AND state='active'").execute(&mut **tx).await?;
    tx.commit().await?;
    tokio::time::timeout(
        Duration::from_secs(120),
        restore_postgresql_inner(pool, backup, target),
    )
    .await
    .map_err(|_| anyhow!("operating_budget_exceeded"))?
}
async fn restore_postgresql_inner(
    pool: &SqlitePool,
    backup: &Path,
    target: &PgPool,
) -> Result<Vec<(String, i64)>> {
    let m: RecoveryManifest =
        serde_json::from_slice(&tokio::fs::read(backup.join("manifest.json")).await?)?;
    verify_manifest(backup, &m, Some(target)).await?;
    super::initialize_backend(target).await?;
    let body_root = bodies::root_for_conn(&mut *pool.acquire().await?).await?;
    let source_file: String =
        sqlx::query_scalar("SELECT file FROM pragma_database_list WHERE name='main'")
            .fetch_one(pool)
            .await?;
    if !source_file.is_empty() {
        let legacy = PathBuf::from(format!("{source_file}.workflow-objects"));
        for (relative, hash) in &m.body_files {
            if relative.starts_with("workflow-objects/") {
                private_directory(&legacy).await?;
                let bytes = tokio::fs::read(backup.join(relative)).await?;
                ensure!(sha256_hex(&bytes) == *hash, StorageError::Integrity);
                durable(&legacy, hash, &bytes).await?;
            }
        }
    }

    for c in &m.candidates {
        restore_candidate(target, c).await?;
        restore_bodies(&body_root, c).await?;
    }
    let later:Vec<(i64,String,i64,String,String)>=sqlx::query_as("SELECT a.event_id,a.run_id,a.generation,a.candidate_id,a.manifest_hash FROM review_storage_acceptances a JOIN review_storage_candidates c USING(candidate_id) WHERE a.event_id>? AND (EXISTS(SELECT 1 FROM review_storage_locations l JOIN review_storage_routes r ON r.run_id=l.run_id WHERE l.candidate_id=a.candidate_id AND r.backend='postgresql_v1') OR EXISTS(SELECT 1 FROM review_storage_decisions d JOIN review_storage_routes r ON r.run_id=d.run_id WHERE d.candidate_id=a.candidate_id AND r.backend='postgresql_v1')) ORDER BY a.event_id").bind(m.frontier).fetch_all(pool).await?;
    let mut gaps = vec![];
    let mut restored_generations = vec![];
    for c in &m.candidates {
        let generation: i64 = sqlx::query_scalar(
            "SELECT generation FROM review_storage_acceptances WHERE candidate_id=?",
        )
        .bind(&c.candidate_id)
        .fetch_one(pool)
        .await?;
        restored_generations.push((c.run_id.clone(), generation));
    }
    let mut blocked_runs = std::collections::BTreeSet::new();
    for (event, run, generation, id, manifest_hash) in later {
        let archive: Option<(String, String)> = sqlx::query_as(
            "SELECT archive_path,manifest_hash FROM review_storage_archives WHERE event_id=?",
        )
        .bind(event)
        .fetch_optional(pool)
        .await?;
        let restored = async {
            let (path, hash) = archive.ok_or(StorageError::Missing)?;
            let bytes = tokio::fs::read(path).await?;
            ensure!(sha256_hex(&bytes) == hash, StorageError::Integrity);
            let c: CapturedCandidate = serde_json::from_slice(&bytes)?;
            ensure!(
                c.candidate_id == id && c.manifest_hash == manifest_hash,
                StorageError::Integrity
            );
            restore_candidate(target, &c).await?;
            restore_bodies(&body_root, &c).await
        }
        .await;
        if blocked_runs.contains(&run) || restored.is_err() {
            blocked_runs.insert(run.clone());
            gaps.push((run, generation));
        } else {
            restored_generations.push((run, generation));
        }
    }
    let affected: Vec<String> = sqlx::query_scalar(
        "SELECT run_id FROM review_storage_routes WHERE backend='postgresql_v1' AND state='held'",
    )
    .fetch_all(pool)
    .await?;
    let affected = affected
        .into_iter()
        .map(|run| run.parse())
        .collect::<Result<Vec<RunId>, _>>()?;
    super::search::reset_index(
        pool,
        &super::search::SearchIndex::postgresql(target.clone()).await?,
        &affected,
    )
    .await?;
    let mut tx = begin_repository_transaction(pool, "review_storage.backup_finish").await?;
    super::search::reset_run_acks_tx(&mut tx, &affected).await?;
    for (run, generation) in &restored_generations {
        sqlx::query("DELETE FROM review_storage_restore_gaps WHERE run_id=? AND generation=?")
            .bind(run)
            .bind(generation)
            .execute(&mut **tx)
            .await?;
    }
    for (run, generation) in &gaps {
        sqlx::query("INSERT INTO review_storage_restore_gaps VALUES(?,?,'accepted_data_missing',?) ON CONFLICT DO NOTHING").bind(run).bind(generation).bind(now()).execute(&mut **tx).await?;
        sqlx::query("UPDATE review_storage_routes SET state='held' WHERE run_id=?")
            .bind(run)
            .execute(&mut **tx)
            .await?;
    }
    sqlx::query("UPDATE review_storage_routes SET state='active' WHERE backend='postgresql_v1' AND state='held' AND NOT EXISTS(SELECT 1 FROM review_storage_restore_gaps g WHERE g.run_id=review_storage_routes.run_id)").execute(&mut **tx).await?;
    tx.commit().await?;
    Ok(gaps)
}
async fn restore_bodies(root: &Path, c: &CapturedCandidate) -> Result<()> {
    for output in all_bodies(c) {
        let actual = bodies::put(
            root,
            &output.body_ref.access_scope_id,
            &output.bytes,
            &output.body_ref.mime_type,
        )
        .await?;
        ensure!(actual == output.body_ref, StorageError::Integrity);
    }
    Ok(())
}
async fn restore_candidate(pg: &PgPool, c: &CapturedCandidate) -> Result<()> {
    validate_candidate(c)?;
    tokio::time::timeout(Duration::from_secs(2),async {
  let mut tx=pg.begin().await?;
  sqlx::query("INSERT INTO review_storage_candidates(candidate_id,run_id,request_hash,manifest_hash,manifest_json,created_at) VALUES($1,$2,$3,$4,$5,$6) ON CONFLICT DO NOTHING").bind(&c.candidate_id).bind(&c.run_id).bind(&c.request_hash).bind(&c.manifest_hash).bind(&c.manifest_json).bind(c.created_at).execute(&mut *tx).await?;
  for o in &c.outputs {sqlx::query("INSERT INTO review_storage_outputs(candidate_id,name,access_scope_id,sha256,size_bytes,mime_type,body) VALUES($1,$2,$3,$4,$5,$6,$7) ON CONFLICT DO NOTHING").bind(&c.candidate_id).bind(&o.name).bind(&o.body_ref.access_scope_id).bind(&o.body_ref.sha256).bind(o.body_ref.size_bytes).bind(&o.body_ref.mime_type).bind(&o.bytes).execute(&mut *tx).await?;}
  for d in &c.decisions{let o=&d.output;sqlx::query("INSERT INTO review_storage_decisions(candidate_id,fragment_id,output_name,decision_id,selector,source_sha256,access_scope_id,sha256,size_bytes,mime_type,body) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11) ON CONFLICT DO NOTHING").bind(&c.candidate_id).bind(&d.fragment_id).bind(&o.name).bind(&d.decision_id).bind(&d.selector).bind(&d.source_sha256).bind(&o.body_ref.access_scope_id).bind(&o.body_ref.sha256).bind(o.body_ref.size_bytes).bind(&o.body_ref.mime_type).bind(&o.bytes).execute(&mut *tx).await?;}
  tx.commit().await?;Ok::<_,anyhow::Error>(())
 }).await.map_err(|_|StorageError::Unavailable)??;
    let actual = capture_candidate(pg, &c.candidate_id).await?;
    ensure!(
        actual.manifest_json == c.manifest_json
            && actual.manifest_hash == c.manifest_hash
            && actual.request_hash == c.request_hash
            && serde_json::to_vec(&actual.outputs)? == serde_json::to_vec(&c.outputs)?
            && serde_json::to_vec(&actual.decisions)? == serde_json::to_vec(&c.decisions)?,
        StorageError::Integrity
    );
    Ok(())
}

/// Idempotent transfer freezes the route once and verifies exact local truth
/// again at CAS. Sources stay in place until an explicit retention policy exists.
pub async fn transfer(
    pool: &SqlitePool,
    run: RunId,
    target: &str,
    key: &str,
) -> Result<TransferReceipt> {
    ensure!(
        [super::SQLITE_BACKEND, super::POSTGRES_BACKEND].contains(&target) && !key.is_empty(),
        "invalid_transfer"
    );
    super::legacy::backfill(pool, run).await?;
    let mut tx = begin_repository_transaction(pool, "review_storage.transfer_begin").await?;
    let existing:Option<(String,String,i64,i64,i64,String,String,Option<String>)>=sqlx::query_as("SELECT transfer_id,target_backend,route_epoch,frontier,policy_version,state,source_digest,receipt_json FROM review_storage_transfers WHERE run_id=? AND idempotency_key=?").bind(run.to_string()).bind(key).fetch_optional(&mut **tx).await?;
    let (id, epoch, frontier, _policy, digest) = if let Some((
        id,
        dest,
        epoch,
        frontier,
        policy,
        state,
        digest,
        receipt,
    )) = existing
    {
        ensure!(dest == target, "idempotency_conflict");
        if state == "committed" {
            let receipt = serde_json::from_str(receipt.as_deref().ok_or(StorageError::Integrity)?)?;
            tx.commit().await?;
            return Ok(receipt);
        }
        (id, epoch, frontier, policy, digest)
    } else {
        let blocked:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM review_storage_backup_windows WHERE state IN ('backup_freezing','capturing','verifying')) OR EXISTS(SELECT 1 FROM review_storage_cleanup x JOIN review_storage_candidates c USING(candidate_id) WHERE c.run_id=? AND x.state='deleting')").bind(run.to_string()).fetch_one(&mut **tx).await?;
        ensure!(!blocked, "review_storage_lifecycle_busy");
        let route = super::routes::route_conn(&mut tx, run).await?;
        ensure!(route.state == "active", "review_storage_route_changed");
        let frontier: i64 = sqlx::query_scalar(
            "SELECT COALESCE(MAX(generation),0) FROM workflow_output_generations WHERE run_id=?",
        )
        .bind(run.to_string())
        .fetch_one(&mut **tx)
        .await?;
        let policy: i64 = sqlx::query_scalar(
            "SELECT COALESCE((SELECT version FROM review_source_access_policies WHERE run_id=?),0)",
        )
        .bind(run.to_string())
        .fetch_one(&mut **tx)
        .await?;
        // Digest is computed after the freeze commits; a placeholder is never a CAS
        // credential and cannot be supplied by the caller.
        let id = uuid::Uuid::new_v4().to_string();
        let epoch = route.epoch + 1;
        sqlx::query("UPDATE review_storage_routes SET state='freezing',epoch=? WHERE run_id=? AND epoch=? AND state='active'").bind(epoch).bind(run.to_string()).bind(route.epoch).execute(&mut **tx).await?;
        sqlx::query("UPDATE review_storage_candidates SET lease_until_ms=0 WHERE run_id=? AND state IN ('reserved','prepared')").bind(run.to_string()).execute(&mut **tx).await?;
        sqlx::query(
            "INSERT INTO review_storage_transfers VALUES(?,?,?,?,?,?,?,?,'copying','',NULL)",
        )
        .bind(&id)
        .bind(run.to_string())
        .bind(key)
        .bind(route.backend)
        .bind(target)
        .bind(epoch)
        .bind(frontier)
        .bind(policy)
        .execute(&mut **tx)
        .await?;
        (id, epoch, frontier, policy, String::new())
    };
    tx.commit().await?;
    let policy: i64 = sqlx::query_scalar(
        "SELECT COALESCE((SELECT version FROM review_source_access_policies WHERE run_id=?),0)",
    )
    .bind(run.to_string())
    .fetch_one(pool)
    .await?;
    let current_digest = logical_digest(pool, Some(run)).await?;
    ensure!(
        digest.is_empty() || digest == current_digest,
        "transfer_source_changed"
    );
    let rows:Vec<(String,i64,String)>=sqlx::query_as("SELECT v.name,v.generation,v.sha256 FROM workflow_output_versions v WHERE v.run_id=? ORDER BY v.generation,v.name").bind(run.to_string()).fetch_all(pool).await?;
    let root = bodies::root_for_conn(&mut *pool.acquire().await?).await?;
    let mut copies = vec![];
    let mut placements: Vec<(String, i64, String, BodyRef)> = vec![];
    for (name, generation, hash) in rows {
        if !super::is_review_output(&name) {
            continue;
        }
        let bytes = super::search::read_accepted_bytes(pool, run, &name, generation).await?;
        ensure!(sha256_hex(&bytes) == hash, StorageError::Integrity);
        if target == super::SQLITE_BACKEND {
            copies.push((hash, bytes));
        } else {
            let (candidate,json):(String,String)=sqlx::query_as("SELECT a.candidate_id,c.manifest_json FROM review_storage_acceptances a JOIN review_storage_candidates c USING(candidate_id) WHERE a.run_id=? AND a.generation=?").bind(run.to_string()).bind(generation).fetch_one(pool).await?;
            let manifest: Manifest = serde_json::from_str(&json)?;
            let reference = manifest.outputs.get(&name).ok_or(StorageError::Integrity)?;
            let materialized = bodies::put(
                &root,
                &reference.access_scope_id,
                &bytes,
                &reference.mime_type,
            )
            .await?;
            ensure!(&materialized == reference, StorageError::Integrity);
            placements.push((name, generation, candidate, reference.clone()));
        }
    }
    if target == super::POSTGRES_BACKEND {
        let pg = super::backend_for(pool)
            .await?
            .ok_or(StorageError::Unavailable)?;
        let manifests:Vec<(String,String,String,String)>=sqlx::query_as("SELECT c.candidate_id,c.manifest_json,c.request_hash,c.manifest_hash FROM review_storage_acceptances a JOIN review_storage_candidates c USING(candidate_id) WHERE a.run_id=? ORDER BY a.generation").bind(run.to_string()).fetch_all(pool).await?;
        for (candidate, json, request_hash, manifest_hash) in manifests {
            let m: Manifest = serde_json::from_str(&json)?;
            let mut outputs = vec![];
            for (name, reference) in &m.outputs {
                if !super::is_review_output(&name) {
                    continue;
                }
                let bytes = bodies::read(&root, &reference).await?;
                outputs.push(CapturedOutput {
                    name: name.clone(),
                    body_ref: reference.clone(),
                    bytes,
                });
            }
            let mut decisions = vec![];
            let generation: i64 = sqlx::query_scalar(
                "SELECT generation FROM review_storage_acceptances WHERE candidate_id=?",
            )
            .bind(&candidate)
            .fetch_one(pool)
            .await?;
            for (fragment_id, d) in &m.decisions {
                let bytes = super::decisions::read_fragment(
                    pool,
                    run,
                    &d.output_name,
                    generation,
                    &d.decision_id,
                )
                .await?;
                let actual =
                    bodies::put(&root, &d.body.access_scope_id, &bytes, &d.body.mime_type).await?;
                ensure!(actual == d.body, StorageError::Integrity);
                decisions.push(CapturedDecision {
                    fragment_id: fragment_id.clone(),
                    decision_id: d.decision_id.clone(),
                    selector: d.selector.clone(),
                    source_sha256: d.source_sha256.clone(),
                    output: CapturedOutput {
                        name: d.output_name.clone(),
                        body_ref: d.body.clone(),
                        bytes,
                    },
                });
            }
            if outputs.is_empty() && decisions.is_empty() {
                continue;
            }
            let c = CapturedCandidate {
                candidate_id: candidate,
                run_id: run.to_string(),
                request_hash,
                manifest_hash,
                manifest_json: json,
                created_at: now(),
                outputs,
                decisions,
            };
            restore_candidate(&pg, &c).await?;
        }
    }
    // Materialize the legacy control bytes before writer acquisition. Inserting
    // metadata later cannot accidentally make an incomplete body visible.
    let file: String =
        sqlx::query_scalar("SELECT file FROM pragma_database_list WHERE name='main'")
            .fetch_one(pool)
            .await?;
    let legacy = PathBuf::from(format!("{file}.workflow-objects"));
    if !file.is_empty() && !copies.is_empty() {
        private_directory(&legacy).await?;
        for (hash, bytes) in &copies {
            durable(&legacy, hash, bytes).await?;
        }
    }
    ensure!(
        logical_digest(pool, Some(run)).await? == current_digest,
        "transfer_source_changed"
    );
    let receipt = TransferReceipt {
        transfer_id: id.clone(),
        run_id: run.to_string(),
        backend: target.into(),
        epoch: epoch + 1,
        frontier,
        digest: current_digest.clone(),
    };
    let target_index = super::search::index_for_backend(pool, target).await?;
    super::search::reset_index(pool, &target_index, &[run]).await?;
    let mut tx = begin_repository_transaction(pool, "review_storage.transfer_finish").await?;
    let route = super::routes::route_conn(&mut tx, run).await?;
    let head: i64 = sqlx::query_scalar(
        "SELECT COALESCE(MAX(generation),0) FROM workflow_output_generations WHERE run_id=?",
    )
    .bind(run.to_string())
    .fetch_one(&mut **tx)
    .await?;
    let current_policy: i64 = sqlx::query_scalar(
        "SELECT COALESCE((SELECT version FROM review_source_access_policies WHERE run_id=?),0)",
    )
    .bind(run.to_string())
    .fetch_one(&mut **tx)
    .await?;
    ensure!(
        route.epoch == epoch
            && route.state == "freezing"
            && head == frontier
            && current_policy == policy,
        "transfer_source_changed"
    );
    ensure!(
        logical_digest_conn(&mut tx, Some(run)).await? == current_digest,
        "transfer_source_changed"
    );
    for (hash, bytes) in copies {
        let inline = (file.is_empty() || bytes.len() <= 2048).then_some(bytes.as_slice());
        sqlx::query("INSERT INTO workflow_output_objects(sha256,size_bytes,inline_body) VALUES(?,?,?) ON CONFLICT(sha256) DO UPDATE SET inline_body=COALESCE(workflow_output_objects.inline_body,excluded.inline_body)").bind(hash).bind(bytes.len() as i64).bind(inline).execute(&mut **tx).await?;
    }
    for (name, generation, candidate, reference) in placements {
        sqlx::query("INSERT INTO review_storage_locations(run_id,name,generation,candidate_id,access_scope_id,sha256,size_bytes,mime_type) VALUES(?,?,?,?,?,?,?,?) ON CONFLICT DO NOTHING").bind(run.to_string()).bind(name).bind(generation).bind(candidate).bind(reference.access_scope_id).bind(reference.sha256).bind(reference.size_bytes).bind(reference.mime_type).execute(&mut **tx).await?;
    }
    super::search::reset_run_acks_tx(&mut tx, &[run]).await?;
    sqlx::query("UPDATE review_storage_routes SET backend=?,epoch=?,state='active' WHERE run_id=? AND epoch=? AND state='freezing'").bind(target).bind(epoch+1).bind(run.to_string()).bind(epoch).execute(&mut **tx).await?;
    sqlx::query("UPDATE review_storage_transfers SET state='committed',source_digest=?,receipt_json=? WHERE transfer_id=? AND route_epoch=?").bind(&current_digest).bind(serde_json::to_string(&receipt)?).bind(&id).bind(epoch).execute(&mut **tx).await?;
    tx.commit().await?;
    Ok(receipt)
}
/// Run-only diagnostics contain no other run's progress, backup or service paths.
pub async fn readback_run(pool: &SqlitePool, run: RunId) -> Result<Value> {
    let route = super::route(pool, run).await?;
    let gaps:Vec<(i64,String)>=sqlx::query_as("SELECT generation,reason FROM review_storage_restore_gaps WHERE run_id=? ORDER BY generation")
        .bind(run.to_string()).fetch_all(pool).await?;
    Ok(json!({"contract":"review_storage_v1","route":route,"recovery_gaps":gaps}))
}
pub async fn readback(pool: &SqlitePool, run: RunId) -> Result<Value> {
    let route = super::route(pool, run).await?;
    let gaps:Vec<(i64,String)>=sqlx::query_as("SELECT generation,reason FROM review_storage_restore_gaps WHERE run_id=? ORDER BY generation").bind(run.to_string()).fetch_all(pool).await?;
    let checkpoint: i64 = sqlx::query_scalar(
        "SELECT checkpoint FROM review_storage_projection_state WHERE singleton=1",
    )
    .fetch_one(pool)
    .await?;
    let backup:Option<(String,String,i64)>=sqlx::query_as("SELECT backup_id,manifest_hash,verified_at_ms FROM review_storage_last_verified_backup WHERE singleton=1").fetch_optional(pool).await?;
    let archive_frontier:i64=sqlx::query_scalar("SELECT COALESCE(MAX(a.event_id),0) FROM review_storage_acceptances a WHERE NOT EXISTS(SELECT 1 FROM review_storage_acceptances x LEFT JOIN review_storage_archives y USING(event_id) JOIN review_storage_candidates c USING(candidate_id) WHERE x.event_id<=a.event_id AND (EXISTS(SELECT 1 FROM review_storage_locations l JOIN review_storage_routes r ON r.run_id=l.run_id WHERE l.candidate_id=x.candidate_id AND r.backend='postgresql_v1') OR EXISTS(SELECT 1 FROM review_storage_decisions d JOIN review_storage_routes r ON r.run_id=d.run_id WHERE d.candidate_id=x.candidate_id AND r.backend='postgresql_v1')) AND y.event_id IS NULL)").fetch_one(pool).await?;
    Ok(
        json!({"contract":"review_storage_v1","route":route,"recovery_gaps":gaps,"projection_checkpoint":checkpoint,"last_verified_backup":backup,"archive_verified_frontier":archive_frontier,"pending_backup":pending_backup(pool).await?}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn production_backup_never_falls_back_to_runtime_credentials() {
        let sqlite = crate::pool::create_pool("sqlite::memory:").await.unwrap();
        let runtime = sqlx::postgres::PgPoolOptions::new().connect_lazy_with(
            sqlx::postgres::PgConnectOptions::new_without_pgpass()
                .username(super::super::backend::RUNTIME_ROLE),
        );
        super::super::backend::install_verified_backend(&sqlite, runtime).await.unwrap();
        assert!(capture_pg_pool(&sqlite).await.is_err(), "backup needs an explicit administrative credential loader");
    }

    #[tokio::test]
    #[ignore = "requires explicit isolated PostgreSQL fixture"]
    async fn native_logical_export_restores_without_live_schema() -> Result<()> {
        use std::str::FromStr;
        let dsn = std::env::var("REVIEW_STORAGE_TEST_DATABASE_URL")?;
        let admin = sqlx::postgres::PgPoolOptions::new().connect(&dsn).await?;
        let name = format!("native_restore_{}", uuid::Uuid::new_v4().simple());
        let create = format!("CREATE DATABASE {name}");
        sqlx::raw_sql(sqlx::AssertSqlSafe(create.as_str())).execute(&admin).await?;
        let target = sqlx::postgres::PgPoolOptions::new().connect_with(
            sqlx::postgres::PgConnectOptions::from_str(&dsn)?.database(&name),
        ).await?;
        let result = async {
            let absent: bool = sqlx::query_scalar("SELECT to_regclass('public.review_storage_candidates') IS NULL").fetch_one(&target).await?;
            ensure!(absent);
            let export = NativeLogicalExport {
                contract: "native_logical_v1".into(),
                tables: BTreeMap::from([
                    ("review_storage_candidates".into(), json!([{
                        "candidate_id":"candidate", "run_id":"run", "request_hash":"request",
                        "manifest_hash":"manifest", "manifest_json":"{\"title\":\"Резервная копия\"}", "created_at":1
                    }])),
                    ("review_storage_outputs".into(), json!([{
                        "candidate_id":"candidate", "name":"proposal_review_binary", "access_scope_id":"scope",
                        "sha256":"body", "size_bytes":5, "mime_type":"application/octet-stream", "body":"\\x00ff3b275c"
                    }])),
                    ("review_storage_decisions".into(), json!([])),
                ]),
            };
            let bytes = serde_json::to_vec(&export)?;
            let decoded = serde_json::from_slice(&bytes)?;
            let mut tx = target.begin().await?;
            restore_native_export(&mut tx, &decoded).await?;
            let body: Vec<u8> = sqlx::query_scalar("SELECT body FROM pg_temp.review_storage_outputs").fetch_one(&mut *tx).await?;
            ensure!(body == [0,255,59,39,92]);
            let text: String = sqlx::query_scalar("SELECT manifest_json FROM pg_temp.review_storage_candidates").fetch_one(&mut *tx).await?;
            ensure!(text.contains("Резервная копия"));
            tx.rollback().await?;
            Ok::<_, anyhow::Error>(())
        }.await;
        target.close().await;
        let drop = format!("DROP DATABASE {name}");
        let cleanup = sqlx::raw_sql(sqlx::AssertSqlSafe(drop.as_str())).execute(&admin).await;
        result?;
        cleanup?;
        Ok(())
    }

    #[test]
    fn parses_pg_dump_major_versions() {
        assert_eq!(parse_pg_major_version("pg_dump (PostgreSQL) 17.10").unwrap(), 17);
        assert_eq!(
            parse_pg_major_version("pg_dump (PostgreSQL) 12.22 (Homebrew)").unwrap(),
            12
        );
        assert_eq!(parse_pg_major_version("pg_dump (PostgreSQL) 18beta1").unwrap(), 18);
        assert!(parse_pg_major_version("not a version").is_err());
    }

    #[test]
    fn pg_dump_rewriter_preserves_literals_and_rejects_disallowed_sql() {
        let sample = "\
\\restrict abc123
SET statement_timeout = 0;
SELECT pg_catalog.set_config('search_path', '', false);
CREATE TABLE public.review_storage_candidates (candidate_id TEXT PRIMARY KEY);
CREATE TABLE public.review_storage_outputs (candidate_id TEXT NOT NULL, name TEXT NOT NULL, body BYTEA NOT NULL);
CREATE TABLE public.review_storage_decisions (candidate_id TEXT NOT NULL, fragment_id TEXT NOT NULL);
INSERT INTO public.review_storage_candidates VALUES ('c1; public.review_storage_candidates');
ALTER TABLE ONLY public.review_storage_outputs ADD CONSTRAINT fk FOREIGN KEY (candidate_id) REFERENCES public.review_storage_candidates(candidate_id);
\\unrestrict abc123
";
        let stmts = prepare_pg_dump_for_temp_verify(sample).unwrap();
        assert_eq!(stmts.len(), 5);
        assert!(stmts[0].contains("CREATE TABLE pg_temp.review_storage_candidates"));
        assert!(stmts[3].contains("INSERT INTO pg_temp.review_storage_candidates VALUES ('c1; public.review_storage_candidates')"));
        assert!(stmts[4].contains("REFERENCES pg_temp.review_storage_candidates"));

        let tampered = format!("{sample}\nDROP TABLE public.review_storage_candidates;\n");
        assert!(prepare_pg_dump_for_temp_verify(&tampered).is_err());
    }
}
