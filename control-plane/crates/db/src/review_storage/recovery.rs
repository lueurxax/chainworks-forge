//! PostgreSQL logical backup and fenced repair of accepted history.
//! A verified pointer is the sole recovery point.
use super::{
    bodies::{self, BodyRef},
    Manifest, StorageError,
};
use crate::{
    evidence_spool::{sha256_hex, write_and_commit},
    session_store::backup as sessions,
    writer::begin_repository_transaction,
};
use anyhow::{anyhow, ensure, Context, Result};
use domain::ids::RunId;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sqlx::{Connection, PgPool, Row};
use std::{
    collections::BTreeMap,
    ffi::OsStr,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
#[path = "recovery_accepted.rs"]
mod accepted;
#[path = "recovery/archive.rs"]
pub(super) mod archive;
#[path = "recovery/proof_files.rs"]
mod proof_files;
pub mod cold;

fn now() -> i64 {
    chrono::Utc::now().timestamp_millis()
}
const BACKUP_WINDOW_MS: i64 = 60_000;
pub const MINIMUM_FREE_DISK_BYTES: u64 = 10 * 1024 * 1024 * 1024;

/// This release implements the explicitly approved trial budgets. Attestation
/// must not claim support for different values than the running lifecycle uses.
pub fn validate_supported_operating_budgets(
    rpo_seconds: u64,
    rto_seconds: u64,
    backup_pause_seconds: u64,
    minimum_free_disk_bytes: u64,
    new_paid_services_allowed: bool,
    max_recurring_cost_usd: Option<f64>,
) -> Result<()> {
    ensure!(
        rpo_seconds == 60
            && rto_seconds == 120
            && backup_pause_seconds == 60
            && minimum_free_disk_bytes == MINIMUM_FREE_DISK_BYTES
            && !new_paid_services_allowed
            && max_recurring_cost_usd.is_none_or(|cost| cost.is_finite() && cost == 0.0),
        "operating_budget_exceeded"
    );
    Ok(())
}
pub(crate) fn ensure_supported_disk(path: &Path) -> Result<()> {
    ensure!(
        free_disk_bytes(path)? >= MINIMUM_FREE_DISK_BYTES,
        "operating_budget_exceeded"
    );
    Ok(())
}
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
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    proofs: Vec<proof_files::ProofRef>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
struct CapturedOutput {
    name: String,
    body_ref: BodyRef,
    bytes: Vec<u8>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RecoveryManifest {
    contract:String,
    backup_id:String,
    store_id:String,
    frontier:i64,
    seal:cold::Seal,
    witness:cold::RecoveryWitness,
    created_at_ms:i64,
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
    sqlx::raw_sql("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY")
        .execute(&mut *tx)
        .await?;
    let mut tables = BTreeMap::new();
    for (table, keys) in NATIVE_TABLE_KEYS {
        let query = format!("SELECT COALESCE(jsonb_agg(to_jsonb(t)), '[]'::jsonb)::text FROM (SELECT * FROM public.{table} ORDER BY {keys}) t");
        let rows: String = sqlx::query_scalar(sqlx::AssertSqlSafe(query.as_str()))
            .fetch_one(&mut *tx)
            .await?;
        tables.insert(table.into(), serde_json::from_str(&rows)?);
    }
    tx.rollback().await?;
    Ok(NativeLogicalExport {
        contract: "native_logical_v1".into(),
        tables,
    })
}

async fn restore_native_export(
    conn: &mut sqlx::PgConnection,
    export: &NativeLogicalExport,
) -> Result<()> {
    ensure!(
        export.contract == "native_logical_v1" && export.tables.len() == 3,
        StorageError::Integrity
    );
    for (table, keys) in NATIVE_TABLE_KEYS {
        let rows = export
            .tables
            .get(table)
            .filter(|rows| rows.is_array())
            .ok_or(StorageError::Integrity)?;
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
        sqlx::raw_sql(sqlx::AssertSqlSafe(create.as_str()))
            .execute(&mut *conn)
            .await?;
        let insert = format!("INSERT INTO pg_temp.{table} SELECT * FROM jsonb_populate_recordset(NULL::pg_temp.{table}, $1::jsonb)");
        sqlx::query(sqlx::AssertSqlSafe(insert.as_str()))
            .bind(serde_json::to_string(rows)?)
            .execute(&mut *conn)
            .await?;
        let select = format!("SELECT COALESCE(jsonb_agg(to_jsonb(t)), '[]'::jsonb)::text FROM (SELECT * FROM pg_temp.{table} ORDER BY {keys}) t");
        let restored: String = sqlx::query_scalar(sqlx::AssertSqlSafe(select.as_str()))
            .fetch_one(&mut *conn)
            .await?;
        ensure!(
            serde_json::from_str::<Value>(&restored)? == *rows,
            StorageError::Integrity
        );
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
    let expected: std::collections::BTreeSet<_> = manifest
        .outputs
        .keys()
        .filter(|name| super::is_review_output(name))
        .collect();
    let actual: std::collections::BTreeSet<_> =
        c.outputs.iter().map(|output| &output.name).collect();
    ensure!(
        c.run_id == manifest.run_id
            && actual == expected
            && actual.len() == c.outputs.len()
            && (manifest.backend != super::POSTGRES_BACKEND
                || manifest
                    .remote_outputs
                    .iter()
                    .collect::<std::collections::BTreeSet<_>>()
                    == expected)
            && manifest.decisions.len() == c.decisions.len(),
        StorageError::Integrity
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
pub async fn begin_backup(pool: &PgPool, destination: &Path) -> Result<BackupWindow> {
    ensure!(destination.is_absolute(), "invalid_backup_destination");
    private_directory(destination).await?;
    ensure_supported_disk(destination)?;
    let mut tx = begin_repository_transaction(pool, "review_storage.backup_begin").await?;
    let busy:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM review_storage_backup_windows WHERE state IN ('backup_freezing','capturing','verifying')) OR EXISTS(SELECT 1 FROM review_storage_routes WHERE state='freezing') OR EXISTS(SELECT 1 FROM review_storage_cleanup WHERE state='deleting')").fetch_one(&mut **tx).await?;
    ensure!(!busy, "review_storage_lifecycle_busy");
    crate::session_store::connection::identity(&mut tx).await?;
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
    sqlx::query("INSERT INTO review_storage_backup_windows(backup_id,state,started_at_ms,deadline_ms,frontier,destination) VALUES($1,'backup_freezing',$2,$3,$4,$5)").bind(&id).bind(started).bind(window.deadline_ms).bind(frontier).bind(destination.to_string_lossy().as_ref()).execute(&mut **tx).await?;
    sqlx::query("INSERT INTO review_storage_backup_routes SELECT $1,run_id,epoch FROM review_storage_routes WHERE backend='postgresql_v1'").bind(&id).execute(&mut **tx).await?;
    sqlx::query("UPDATE review_storage_candidates SET lease_until_ms=0 WHERE state IN ('reserved','prepared') AND run_id IN (SELECT run_id FROM review_storage_backup_routes WHERE backup_id=$1)").bind(&id).execute(&mut **tx).await?;
    tx.commit().await?;
    Ok(window)
}
pub async fn cancel_backup(pool: &PgPool, id: &str) -> Result<()> {
    let mut tx = begin_repository_transaction(pool, "review_storage.backup_cancel").await?;
    sqlx::query("UPDATE review_storage_backup_windows SET state='cancelled',error_code='operator_cancelled' WHERE backup_id=$1 AND COALESCE(error_code,'')<>'restore_in_progress' AND state IN ('backup_freezing','capturing','verifying')").bind(id).execute(&mut **tx).await?;
    tx.commit().await?;
    Ok(())
}
/// Persisted windows resume after restart under their original deadline. A
/// process interruption never promotes a partial directory to last-good.
pub async fn pending_backup(pool: &PgPool) -> Result<Option<BackupWindow>> {
    let active: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM review_storage_backup_windows
         WHERE state IN ('backup_freezing','capturing','verifying'))",
    )
    .fetch_one(pool)
    .await?;
    if !active {
        return Ok(None);
    }

    // Reconcile from the durable original deadline, never a new timeout measured
    // from restart. This is safe even if an old capture is still completing:
    // promotion checks the same state/deadline under DbWriter.
    let mut tx = begin_repository_transaction(pool, "review_storage.backup_cancel").await?;
    sqlx::query("UPDATE review_storage_backup_windows SET state='failed',error_code='operating_budget_exceeded' WHERE state IN ('backup_freezing','capturing','verifying') AND deadline_ms<=$1")
        .bind(now()).execute(&mut **tx).await?;
    tx.commit().await?;
    let row:Option<(String,i64,i64,i64,String)>=sqlx::query_as("SELECT backup_id,started_at_ms,deadline_ms,frontier,destination FROM review_storage_backup_windows WHERE COALESCE(error_code,'')<>'restore_in_progress' AND state IN ('backup_freezing','capturing','verifying')").fetch_optional(pool).await?;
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
pub async fn complete_backup(pool: &PgPool, window: &BackupWindow) -> Result<BackupReceipt> {
    let remaining = window.deadline_ms - now();
    if remaining <= 0 {
        fail_backup(pool, &window.backup_id, "operating_budget_exceeded").await?;
        anyhow::bail!("operating_budget_exceeded");
    }
    let receipt = match tokio::time::timeout(
        Duration::from_millis(remaining as u64),
        complete_backup_before_deadline(pool, window),
    )
    .await
    {
        Ok(Ok(receipt)) => receipt,
        Ok(Err(error)) => {
            if error.to_string() != "review_storage_lifecycle_busy" {
                fail_backup(pool, &window.backup_id, "backup_verification_failed").await?;
            }
            return Err(error);
        }
        Err(_) => {
            fail_backup(pool, &window.backup_id, "operating_budget_exceeded").await?;
            anyhow::bail!("operating_budget_exceeded");
        }
    };
    // The PostgreSQL verified pointer is authoritative. A diagnostic receipt
    // marker must not stall this worker (and later window expiry) after promotion.
    let marker = serde_json::to_vec(&receipt)?;
    if !matches!(
        tokio::time::timeout(
            super::REMOTE_DEADLINE,
            durable(&window.destination, "last_verified_backup", &marker)
        )
        .await,
        Ok(Ok(()))
    ) {
        tracing::warn!(
            code = "backup_receipt_marker_deferred",
            "verified backup receipt marker unavailable"
        );
    }
    Ok(receipt)
}
async fn complete_backup_before_deadline(
    pool: &PgPool,
    window: &BackupWindow,
) -> Result<BackupReceipt> {
    uuid::Uuid::parse_str(&window.backup_id)?;
    let ownership = Arc::new(
        super::cleanup::lifecycle_lock(pool, &format!("backup-{}", window.backup_id)).await?,
    );
    let persisted:Option<(String,i64,i64,String)>=sqlx::query_as("SELECT state,deadline_ms,frontier,destination FROM review_storage_backup_windows WHERE backup_id=$1 AND COALESCE(error_code,'')<>'restore_in_progress'").bind(&window.backup_id).fetch_optional(pool).await?;
    let (state, deadline, frontier, destination) =
        persisted.ok_or_else(|| anyhow!("backup_not_found"))?;
    ensure!(
        ["backup_freezing", "capturing", "verifying"].contains(&state.as_str())
            && deadline == window.deadline_ms
            && frontier == window.frontier
            && Path::new(&destination) == window.destination,
        "backup_window_changed"
    );
    let manifest = capture_and_verify(pool, window, &ownership).await?;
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
    let valid:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM review_storage_backup_windows WHERE backup_id=$1 AND state IN ('backup_freezing','capturing','verifying') AND deadline_ms>$2)").bind(&window.backup_id).bind(now()).fetch_one(&mut **tx).await?;
    ensure!(valid, "backup_window_changed");
    sqlx::query("UPDATE review_storage_backup_windows SET state='verified',manifest_json=$1 WHERE backup_id=$2").bind(serde_json::to_string(&manifest)?).bind(&window.backup_id).execute(&mut **tx).await?;
    sqlx::query("WITH proposed AS MATERIALIZED (
    SELECT (1)::bigint AS singleton, ($1)::text AS backup_id, ($2)::text AS manifest_hash, ($3)::bigint AS verified_at_ms
), changed AS (
    UPDATE review_storage_last_verified_backup SET backup_id=excluded.backup_id, manifest_hash=excluded.manifest_hash, verified_at_ms=excluded.verified_at_ms
    FROM proposed excluded WHERE (review_storage_last_verified_backup.singleton=excluded.singleton) RETURNING 1
), added AS (
    INSERT INTO review_storage_last_verified_backup (singleton,backup_id,manifest_hash,verified_at_ms)
    SELECT excluded.singleton,excluded.backup_id,excluded.manifest_hash,excluded.verified_at_ms FROM proposed excluded
    WHERE NOT EXISTS (SELECT 1 FROM review_storage_last_verified_backup WHERE (review_storage_last_verified_backup.singleton=excluded.singleton)) RETURNING 1
)
SELECT * FROM changed UNION ALL SELECT * FROM added").bind(&window.backup_id).bind(&hash).bind(receipt.verified_at_ms).execute(&mut **tx).await?;
    tx.commit().await?;
    Ok(receipt)
}
pub(crate) async fn fail_backup(pool: &PgPool, id: &str, reason: &str) -> Result<()> {
    let mut tx = begin_repository_transaction(pool, "review_storage.backup_cancel").await?;
    sqlx::query("UPDATE review_storage_backup_windows SET state='failed',error_code=$1 WHERE backup_id=$2 AND state IN ('backup_freezing','capturing','verifying')").bind(reason).bind(id).execute(&mut **tx).await?;
    tx.commit().await?;
    Ok(())
}

async fn capture_and_verify(pool:&PgPool,window:&BackupWindow,ownership:&Arc<std::fs::File>)->Result<RecoveryManifest>{
    let store=crate::session_store::get(pool).context("execution_owner_required")?;
    let owner=cold::Owner::fresh(store.id.parse()?)?;
    let backup=super::backend::load_backup_session(pool).await?.ok_or(StorageError::Unavailable)?;
    let dir=window.destination.join("execution");
    let objects=crate::session_store::connection::objects(pool)?;
    let pin = super::cleanup::operator_objects(&store.body_root).await?;
    let (seal, witness) = cold::Archive::new(&dir, &owner)?
        .with_lifecycle(ownership.clone())
        .with_object_pin(pin)
        .seal_with_witness(&backup, &objects, None)
        .await?;
    Ok(RecoveryManifest{
        contract:"postgresql_execution_backup_v3".into(),
        backup_id:window.backup_id.clone(),
        store_id:store.id.clone(),
        frontier:window.frontier,
        seal,witness,created_at_ms:now(),
    })
}

async fn capture_candidate(pg: &PgPool, id: &str) -> Result<CapturedCandidate> {
    let mut conn = super::bounded(pg.acquire()).await?;
    capture_candidate_on(&mut conn, id).await
}

// Transfers may target an isolated schema. Use the same namespace as the
// selected backend for reads and inserts. Cold execution pins its namespace
// for the transaction before invoking either helper.
async fn capture_candidate_on(pg: &mut sqlx::PgConnection, id: &str) -> Result<CapturedCandidate> {
    capture_page(pg, &[id])
        .await?
        .pop()
        .ok_or_else(|| StorageError::Missing.into())
}

const CAPTURE_PAGE: usize = 16;
type CandidateRows = Vec<sqlx::postgres::PgRow>;

fn by_candidate(rows: CandidateRows) -> Result<BTreeMap<String, CandidateRows>> {
    let mut groups = BTreeMap::<String, CandidateRows>::new();
    for row in rows {
        groups
            .entry(row.try_get("candidate_id")?)
            .or_default()
            .push(row);
    }
    Ok(groups)
}

/// Keep one pinned connection and the order in the execution image. A missing
/// header, repeated identity or extra row invalidates the entire capture.
async fn capture_page(pg: &mut sqlx::PgConnection, ids: &[&str]) -> Result<Vec<CapturedCandidate>> {
    ensure!(
        !ids.is_empty() && ids.len() <= CAPTURE_PAGE,
        StorageError::Integrity
    );
    let mut headers = by_candidate(
        super::bounded(
            sqlx::query(
                "SELECT candidate_id,run_id,request_hash,manifest_hash,manifest_json,created_at
         FROM review_storage_candidates WHERE candidate_id=ANY($1::text[])",
            )
            .bind(ids)
            .fetch_all(&mut *pg),
        )
        .await?,
    )?;
    ensure!(headers.len() == ids.len(), StorageError::Missing);
    let mut outputs = by_candidate(
        super::bounded(
            sqlx::query(
                "SELECT name,access_scope_id,sha256,size_bytes,mime_type,body,candidate_id
         FROM review_storage_outputs WHERE candidate_id=ANY($1::text[]) ORDER BY candidate_id,name",
            )
            .bind(ids)
            .fetch_all(&mut *pg),
        )
        .await?,
    )?;
    let mut decisions = by_candidate(super::bounded(sqlx::query(
        "SELECT fragment_id,output_name,decision_id,selector,source_sha256,access_scope_id,
                sha256,size_bytes,mime_type,body,candidate_id
         FROM review_storage_decisions WHERE candidate_id=ANY($1::text[]) ORDER BY candidate_id,fragment_id",
    ).bind(ids).fetch_all(&mut *pg)).await?)?;
    let mut page = Vec::with_capacity(ids.len());
    for &id in ids {
        let header = headers.remove(id).ok_or(StorageError::Missing)?;
        let [row] = header.as_slice() else {
            return Err(StorageError::Integrity.into());
        };
        page.push(decode_candidate(
            row,
            outputs.remove(id).unwrap_or_default(),
            decisions.remove(id).unwrap_or_default(),
        )?);
    }
    ensure!(
        headers.is_empty() && outputs.is_empty() && decisions.is_empty(),
        StorageError::Integrity
    );
    Ok(page)
}

fn decode_candidate(
    r: &sqlx::postgres::PgRow,
    output_rows: CandidateRows,
    decision_rows: CandidateRows,
) -> Result<CapturedCandidate> {
    let json: String = r.try_get(4)?;
    let manifest: Manifest = serde_json::from_str(&json)?;
    let hash: String = r.try_get(3)?;
    ensure!(sha256_hex(json.as_bytes()) == hash, StorageError::Integrity);
    let mut outputs = vec![];
    for row in output_rows {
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
    let mut decisions = vec![];
    for row in decision_rows {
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
        proofs: vec![],
    };
    validate_candidate(&candidate)?;
    Ok(candidate)
}

/// Explicit native administrative proof: export using the dedicated backup
/// credential, restore into independent temporary tables, and compare every row.
/// This does not create admission proof or mutate service-owned last-good state.
pub async fn prove_authenticated_backup_export(
    session: &super::backend::BackupSession,
) -> Result<()> {
    ensure!(session.native, "backup_credentials_unavailable");
    let export = tokio::time::timeout(PG_DUMP_VERIFY_TIMEOUT, capture_native_export(&session.pool))
        .await
        .map_err(|_| StorageError::Unavailable)??;
    // Serialize and parse the independent export boundary before restore.
    let encoded = serde_json::to_vec(&export)?;
    let decoded: NativeLogicalExport = serde_json::from_slice(&encoded)?;
    let mut conn = super::bounded(session.pool.acquire()).await?;
    tokio::time::timeout(PG_DUMP_VERIFY_TIMEOUT, async {
        let mut tx = conn.begin().await?;
        restore_native_export(&mut tx, &decoded).await?;
        tx.rollback().await?;
        Ok::<_, anyhow::Error>(())
    })
    .await
    .map_err(|_| StorageError::Unavailable)??;
    Ok(())
}


pub(super) async fn private_directory(path: &Path) -> Result<()> {
    proof_files::private_root(path).await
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

/// Archive an accepted event independently of the live review body store.
/// Missing later archives remain explicit recovery gaps.
pub async fn archive_event(pool: &PgPool, event_id: i64, destination: &Path) -> Result<String> {
    let owner = crate::session_store::get(pool).context("execution_owner_required")?;
    ensure!(destination==super::lifecycle::owned_root(pool,"archives").await?,"invalid_archive_destination");
    let session=super::backend::load_backup_session(pool).await?.ok_or(StorageError::Unavailable)?;
    archive_postgres(&owner,&session,event_id,destination).await
}

#[derive(Clone,Copy)]
struct ArchiveSource<'a>(&'a crate::session_store::Store);

impl ArchiveSource<'_> {
    async fn proofs(self)->Result<PathBuf>{
        Ok(self.0.object_root.as_ref().ok_or(StorageError::Integrity)?.join("proofs"))
    }
    async fn owner(self, op:&str, destination:&Path)->Result<Arc<std::fs::File>>{
        let key=sha256_hex(format!("{op}:{}",destination.display()).as_bytes());
        Ok(Arc::new(super::cleanup::lock_at(&self.0.body_root,&format!("proof-{key}"),libc::LOCK_EX).await?))
    }
    async fn required(self,run:&str,generation:i64,manifest:&Manifest,c:&CapturedCandidate)->Result<Vec<proof_files::ProofRef>>{
        archive::remote(proof_files::accepted_postgres(self.0,run,generation,manifest,Some(c))).await
    }
}

// Use the dedicated backup session for the remote bodies, and compare the
// source namespace before reading anything. Final registration rechecks the
// live acceptance and backup barrier in the runtime transaction.
pub(super) async fn archive_postgres(
    store: &crate::session_store::Store,
    session: &super::backend::BackupSession,
    event_id: i64,
    destination: &Path,
) -> Result<String> {
    ensure!(
        event_id > 0,
        StorageError::Integrity
    );
    let _management =
        super::cleanup::lock_at(&store.body_root, "management", libc::LOCK_EX).await?;
    ensure_supported_disk(destination)?;
    let event = archive::event(store, event_id).await?;
    let authenticated:bool=sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM public.session_stores s JOIN public.publication_acceptances a USING(store_id)
          WHERE s.store_id=$1 AND s.import_sha256=$2 AND a.event_id=$3 AND a.candidate_id=$4
            AND a.request_hash=$5 AND a.manifest_hash=$6 AND a.run_id=$7 AND a.generation=$8)")
        .bind(&store.id).bind(&store.digest).bind(event_id).bind(&event.acceptance.candidate_id)
        .bind(&event.acceptance.request_hash).bind(&event.acceptance.manifest_hash)
        .bind(&event.acceptance.run_id).bind(event.acceptance.generation)
        .fetch_one(&session.pool).await?;
    ensure!(authenticated, StorageError::Integrity);
    write_event(ArchiveSource(store), event, destination, &session.pool).await
}

async fn write_event(
    source: ArchiveSource<'_>,
    event: archive::Event,
    destination: &Path,
    backend:&PgPool,
) -> Result<String> {
    let acceptance = event.acceptance;
    let event_id = acceptance.event_id;
    let json = event.manifest_json;
    ensure!(
        sha256_hex(json.as_bytes()) == acceptance.manifest_hash,
        StorageError::Integrity
    );
    let manifest: Manifest = serde_json::from_str(&json)?;
    let generation = acceptance.generation;
    let mut candidate = if manifest
        .outputs
        .keys()
        .any(|name| super::is_review_output(name))
        || !manifest.decisions.is_empty()
    {
        capture_candidate(backend, &acceptance.candidate_id).await?
    } else {
        // Proof-only bundles have no remote review body candidate.
        CapturedCandidate {
            candidate_id: acceptance.candidate_id.clone(),
            run_id: acceptance.run_id.clone(),
            request_hash: acceptance.request_hash.clone(),
            manifest_hash: acceptance.manifest_hash.clone(),
            manifest_json: json,
            created_at: event.accepted_at_ms,
            outputs: vec![],
            decisions: vec![],
            proofs: vec![],
        }
    };
    acceptance.check(&candidate)?;
    candidate.proofs = source
        .required(&acceptance.run_id, generation, &manifest, &candidate)
        .await?;
    private_directory(destination).await?;
    let bytes = serde_json::to_vec(&candidate)?;
    let hash = sha256_hex(&bytes);
    let name = format!("accepted-{event_id}-{hash}.json");
    let archive_path = destination.join(&name);
    if let Ok(metadata) = tokio::fs::symlink_metadata(&archive_path).await {
        ensure!(metadata.is_file(), StorageError::Integrity);
    }
    let proof_owner = if candidate.proofs.is_empty() {
        None
    } else {
        Some(
            source
                .owner(&format!("archive-{event_id}"), destination)
                .await?,
        )
    };
    proof_files::capture_archive(
        source,
        &archive_path,
        &candidate.proofs,
        proof_owner.clone(),
    )
    .await?;
    durable(destination, &name, &bytes).await?;
    let checked: CapturedCandidate =
        serde_json::from_slice(&tokio::fs::read(destination.join(&name)).await?)?;
    ensure!(
        serde_json::to_vec(&checked)? == bytes,
        StorageError::Integrity
    );
    // Both immutable metadata and streamed sidecars are independently read back
    // before recording the durable archive pointer.
    let expected = source
        .required(&checked.run_id, generation, &manifest, &checked)
        .await?;
    proof_files::check_archive_files(&archive_path, &checked, &expected, proof_owner.clone())
        .await?;
    archive::record(source.0,&acceptance,destination,&hash).await?;
    Ok(hash)
}

/// Restore application logical rows through the backup then contiguous verified
/// archives. Missing B is explicit and leaves its dependent route held.
pub(crate) async fn restore_postgresql_fenced(
    pool: &PgPool,
    backup: &Path,
    target: &PgPool,
    fence: &super::lifecycle::restore::RestoreFence,
) -> Result<Vec<(String, i64)>> {

    // A live repair never recreates authority. Authenticate the external
    // image against the exact operator CAS before copying any payload.
    let store=crate::session_store::get(pool).context("execution_owner_required")?;
    let owner=cold::Owner::fresh(store.id.parse()?)?;
    ensure!(backup==fence.destination,"invalid_restore_destination");
    let _ownership=proof_files::owner(pool,"snapshot-restore",backup).await?;
    let raw=tokio::fs::read(backup.join("manifest.json")).await?;
    ensure!(sha256_hex(&raw)==fence.manifest_hash,StorageError::Integrity);
    let manifest:RecoveryManifest=serde_json::from_slice(&raw)?;
    ensure!(manifest.contract=="postgresql_execution_backup_v3" &&
        manifest.backup_id==fence.backup_id && manifest.store_id==store.id &&
        manifest.frontier<=fence.frontier,StorageError::Integrity);
    super::verify_backend(target).await?;
    let objects=crate::session_store::connection::objects(pool)?;
    let root=backup.join("execution");
    let source=cold::Archive::new(&root,&owner)?;
    let (mut image,candidates)=source.repair_source(&manifest.seal,&manifest.witness,&objects).await
        .inspect_err(|_| tracing::warn!(phase="archive", "Operator restore check failed"))?;
    sessions::verify_temporary(target,&image).await
        .inspect_err(|_| tracing::warn!(phase="rehearsal", "Operator restore check failed"))?;
    sessions::extend_live_observations(target,&mut image).await
        .inspect_err(|_| tracing::warn!(phase="observations", "Operator restore check failed"))?;
    let mut read=pool.begin().await?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ").execute(&mut *read).await?;
    sessions::bind_operator_restore(&mut read, &mut image, fence, &objects).await
        .inspect_err(|_| tracing::warn!(phase="live_authority", "Operator restore check failed"))?;
    let required=accepted::basis(&mut read).await
        .inspect_err(|_| tracing::warn!(phase="acceptances", "Operator restore check failed"))?;
    read.commit().await?;
    #[cfg(test)]
    if let Some(pause) = super::publication::physical_pause::take(&format!("operator-restore:{}",fence.backup_id)) {
        pause.suspend().await;
    }
    let captured:BTreeMap<_,_>=candidates.iter().map(|c|(c.candidate_id.as_str(),c)).collect();
    let mut gaps = vec![];
    let mut restored_generations = vec![];
    let mut blocked_runs = std::collections::BTreeSet::new();
    for entry in &required {
        let mut phase = "manifest";
        let material = async {
            ensure!(!blocked_runs.contains(&entry.run_id), StorageError::Missing);
            let manifest = entry.manifest(pool).await?;
            phase = "local_proofs";
            let remote_material = manifest
                .outputs
                .keys()
                .any(|name| super::is_review_output(name))
                || !manifest.decisions.is_empty();
            // Proof-only/non-review generations require their A/B payloads
            // before this legacy optimization can acknowledge the generation.
            if !remote_material
                && proof_files::accepted_requirements(
                    pool,
                    &entry.run_id,
                    entry.generation,
                    &manifest,
                    None,
                )
                .await?
                .is_empty()
            {
                return Ok(None);
            }
            let candidate = match captured.get(entry.candidate_id.as_str()) {
                Some(candidate) => {
                    phase = "captured_candidate";
                    entry.check(candidate)?;
                    phase = "captured_proofs";
                    proof_files::accepted_requirements(pool,&entry.run_id,entry.generation,&manifest,Some(candidate)).await?;
                    std::borrow::Cow::Borrowed(*candidate)
                }
                None => {
                    phase = "event_archive";
                    std::borrow::Cow::Owned(entry.source(pool).await?)
                }
            };
            Ok::<_, anyhow::Error>(Some(candidate))
        }
        .await;
        match material {
            Ok(candidate) => {
                if let Some(candidate) = candidate {
                    // A target write or readback failure interrupts the restore.
                    // It does not erase the verified recovery source.
                    restore_candidate(target, &candidate).await?;
                }
                restored_generations.push((entry.run_id.clone(), entry.generation));
            }
            Err(error) => {
                if blocked_runs.insert(entry.run_id.clone()) {
                    let reason = match error.downcast_ref::<sqlx::Error>() {
                        Some(sqlx::Error::RowNotFound) => "missing_row",
                        Some(sqlx::Error::ColumnDecode { .. }) => "column_decode",
                        Some(_) => "database_error",
                        None if error.root_cause().to_string() == "publication_outcome_unknown" =>
                            "publication_outcome_unknown",
                        None => error.downcast_ref::<StorageError>()
                            .map(StorageError::code)
                            .unwrap_or("invalid_material"),
                    };
                    tracing::warn!(phase, reason, generation = entry.generation,
                        "Operator restore rejected accepted material");
                }
                gaps.push((entry.run_id.clone(), entry.generation));
            }
        }
    }

    sessions::verify_operator_namespace(target,&image).await
        .inspect_err(|_| tracing::warn!(phase="repaired_namespace", "Operator restore check failed"))?;
    let affected:Vec<String>=sqlx::query_scalar(
        "SELECT run_id FROM review_storage_routes WHERE backend='postgresql_v1' AND state='held'")
    .fetch_all(pool)
    .await?;
    let affected = affected
        .into_iter()
        .map(|run| run.parse())
        .collect::<Result<Vec<RunId>, _>>()?;
    let store=archive::owner(pool).await?;
    let mut tx=begin_repository_transaction(pool,"review_storage.backup_finish").await?;
    super::lifecycle::restore::validate_restore_tx(&mut tx,fence).await?;
    sessions::check_operator_destination(&mut tx,&image).await
        .inspect_err(|_| tracing::warn!(phase="destination", "Operator restore check failed"))?;
    ensure!(accepted::basis(&mut tx).await? ==required,"restore_basis_changed");
    super::search::reset_held_tx(&mut tx, &store, &affected).await?;
    for (run, generation) in &restored_generations {
        sqlx::query("DELETE FROM review_storage_restore_gaps WHERE run_id=$1 AND generation=$2")
            .bind(run)
            .bind(generation)
            .execute(&mut **tx)
            .await?;
    }
    for (run, generation) in &gaps {
        sqlx::query("WITH proposed AS MATERIALIZED (
    SELECT ($1)::text AS run_id, ($2)::bigint AS generation, ('accepted_data_missing')::text AS reason, ($3)::bigint AS detected_at_ms
)
INSERT INTO review_storage_restore_gaps (run_id,generation,reason,detected_at_ms)
    SELECT excluded.run_id,excluded.generation,excluded.reason,excluded.detected_at_ms FROM proposed excluded
    WHERE NOT EXISTS (SELECT 1 FROM review_storage_restore_gaps WHERE (review_storage_restore_gaps.run_id=excluded.run_id AND review_storage_restore_gaps.generation=excluded.generation))").bind(run).bind(generation).bind(now()).execute(&mut **tx).await?;
        sqlx::query("UPDATE review_storage_routes SET state='held' WHERE run_id=$1")
            .bind(run)
            .execute(&mut **tx)
            .await?;
    }
        sqlx::query("UPDATE review_storage_backup_windows SET state='restored',error_code=NULL WHERE backup_id=$1").bind(&fence.restore_id).execute(&mut **tx).await?;
        sqlx::query("UPDATE review_storage_routes SET state='active' WHERE backend='postgresql_v1' AND state='held' AND EXISTS(SELECT 1 FROM review_storage_restore_basis b WHERE b.restore_id=$1 AND b.run_id=review_storage_routes.run_id AND b.held_epoch=review_storage_routes.epoch) AND NOT EXISTS(SELECT 1 FROM review_storage_restore_gaps g WHERE g.run_id=review_storage_routes.run_id)").bind(&fence.restore_id).execute(&mut **tx).await?;
    tx.commit().await?;
    Ok(gaps)
}

async fn insert_candidate(tx: &mut sqlx::PgConnection, c: &CapturedCandidate) -> Result<bool> {
    let row = sqlx::query("INSERT INTO review_storage_candidates(candidate_id,run_id,request_hash,manifest_hash,manifest_json,created_at) VALUES($1,$2,$3,$4,$5,$6) ON CONFLICT DO NOTHING").bind(&c.candidate_id).bind(&c.run_id).bind(&c.request_hash).bind(&c.manifest_hash).bind(&c.manifest_json).bind(c.created_at).execute(&mut *tx).await?;
  for o in &c.outputs {sqlx::query("INSERT INTO review_storage_outputs(candidate_id,name,access_scope_id,sha256,size_bytes,mime_type,body) VALUES($1,$2,$3,$4,$5,$6,$7) ON CONFLICT DO NOTHING").bind(&c.candidate_id).bind(&o.name).bind(&o.body_ref.access_scope_id).bind(&o.body_ref.sha256).bind(o.body_ref.size_bytes).bind(&o.body_ref.mime_type).bind(&o.bytes).execute(&mut *tx).await?;}
  for d in &c.decisions{let o=&d.output;sqlx::query("INSERT INTO review_storage_decisions(candidate_id,fragment_id,output_name,decision_id,selector,source_sha256,access_scope_id,sha256,size_bytes,mime_type,body) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11) ON CONFLICT DO NOTHING").bind(&c.candidate_id).bind(&d.fragment_id).bind(&o.name).bind(&d.decision_id).bind(&d.selector).bind(&d.source_sha256).bind(&o.body_ref.access_scope_id).bind(&o.body_ref.sha256).bind(o.body_ref.size_bytes).bind(&o.body_ref.mime_type).bind(&o.bytes).execute(&mut *tx).await?;}
    Ok(row.rows_affected() == 1)
}

async fn restore_candidate(pg: &PgPool, c: &CapturedCandidate) -> Result<()> {
    validate_candidate(c)?;
    tokio::time::timeout(Duration::from_secs(2),async {
  let mut tx=pg.begin().await?;
  insert_candidate(&mut tx,c).await?;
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

pub async fn readback_run(pool: &PgPool, run: RunId) -> Result<Value> {
    let route = super::route(pool, run).await?;
    let gaps:Vec<(i64,String)>=sqlx::query_as("SELECT generation,reason FROM review_storage_restore_gaps WHERE run_id=$1 ORDER BY generation")
        .bind(run.to_string()).fetch_all(pool).await?;
    Ok(json!({"contract":"review_storage_v1","route":route,"recovery_gaps":gaps}))
}
pub async fn readback(pool: &PgPool, run: RunId) -> Result<Value> {
    let route = super::route(pool, run).await?;
    let gaps:Vec<(i64,String)>=sqlx::query_as("SELECT generation,reason FROM review_storage_restore_gaps WHERE run_id=$1 ORDER BY generation").bind(run.to_string()).fetch_all(pool).await?;
    let store = archive::owner(pool).await?;
    let checkpoint=super::search::owner_checkpoint(&store).await?;
    let backup:Option<(String,String,i64)>=sqlx::query_as("SELECT backup_id,manifest_hash,verified_at_ms FROM review_storage_last_verified_backup WHERE singleton=1").fetch_optional(pool).await?;
    let archive_frontier = archive::frontier(&store).await?;
    Ok(
        json!({"contract":"review_storage_v1","route":route,"recovery_gaps":gaps,"projection_checkpoint":checkpoint,"last_verified_backup":backup,"archive_verified_frontier":archive_frontier,"pending_backup":pending_backup(pool).await?}),
    )
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    async fn whole_store_digest_covers_queued_assignment_and_binding() -> Result<()> {
        let pool = crate::pg_fixture::registered("").await?;
        let store = crate::session_store::get(&pool).unwrap();
        let image = || sessions::fixture::capture(&store.pg,&store.id);
        let empty = image().await?;
        let run = RunId::new().to_string();
        let pass = uuid::Uuid::new_v4().to_string();
        let hash = sha256_hex(b"{}");
        let body = json!({"run_id":run,"review_pass_id":pass,"frontier":0,
                         "body_json":"{}","sha256":hash});
        let binding = json!({"source_work_item_id":"work","role_id":"review","run_id":run,
                             "review_pass_id":pass,"frontier":0,"sha256":hash});
        let mut previous=empty;
        for (relation,identity,record) in [
            ("control_review_assignment_bodies",json!([run,pass,0,hash]).to_string(),body),
            ("control_review_assignment_bindings","work".to_owned(),binding),
        ] {
            sqlx::query("INSERT INTO public.publication_guards(store_id,relation,identity,facts)
                         VALUES($1,$2,$3,$4)")
                .bind(&store.id).bind(relation).bind(&identity).bind(&record).execute(&store.pg).await?;
            let next=image().await?;
            assert_ne!(sha256_hex(&next),sha256_hex(&previous));
            let snapshot=sessions::fixture::verify(&store.pg,&store.id,&next,&sha256_hex(&next)).await?;
            assert!(snapshot.tables["publication_guards"].iter().any(|g|
                g["identity"]==identity && g["relation"]==relation && g["facts"]==record));
            previous=next;
        }
        Ok(())
    }

    use super::*;

    #[tokio::test]
    async fn cold_capture_page_preserves_request_order_and_rejects_cross_candidate_bytes() -> Result<()>
    {
        let pool = crate::pg_fixture::server().await?;
        let mut tx = pool.begin().await?;
        let schema =
            include_str!("postgres.sql").replace("CREATE TABLE IF NOT EXISTS", "CREATE TEMP TABLE");
        sqlx::raw_sql(sqlx::AssertSqlSafe(schema.as_str()))
            .execute(&mut *tx)
            .await?;
        let make = |id: &str| -> Result<CapturedCandidate> {
            let name = "proposal_review_alpha";
            let output = |content: String| CapturedOutput {
                body_ref: BodyRef {
                    access_scope_id: format!("workflow-output:run/{name}"),
                    sha256: sha256_hex(content.as_bytes()),
                    size_bytes: content.len() as i64,
                    mime_type: "text/plain".into(),
                },
                name: name.into(),
                bytes: content.into_bytes(),
            };
            let original = output(format!("output-{id}"));
            let decision = output(format!("decision-{id}"));
            let manifest = json!({
                "schema_version":1,"run_id":"run","backend":super::super::POSTGRES_BACKEND,
                "expected_generation":1,"inputs":[],"absences":[],
                "outputs":{(name):original.body_ref},"remote_outputs":[name],
                "decisions":{"fragment":{"output_name":name,"decision_id":"accept",
                    "selector":"key","source_sha256":original.body_ref.sha256,"body":decision.body_ref}}
            })
            .to_string();
            let candidate = CapturedCandidate {
                candidate_id: id.into(),
                run_id: "run".into(),
                created_at: 1,
                request_hash: sha256_hex(id.as_bytes()),
                manifest_hash: sha256_hex(manifest.as_bytes()),
                manifest_json: manifest,
                decisions: vec![CapturedDecision {
                    fragment_id: "fragment".into(),
                    decision_id: "accept".into(),
                    selector: "key".into(),
                    source_sha256: original.body_ref.sha256.clone(),
                    output: decision,
                }],
                outputs: vec![original],
                proofs: Vec::new(),
            };
            validate_candidate(&candidate)?;
            Ok(candidate)
        };
        let expected = vec![make("z")?, make("a")?];
        for c in &expected {
            ensure!(insert_candidate(&mut tx, c).await?);
        }
        let page = capture_page(&mut tx, &["z", "a"]).await?;
        assert_eq!(serde_json::to_vec(&page)?, serde_json::to_vec(&expected)?);
        assert!(capture_page(&mut tx, &["z", "missing"]).await.is_err());
        assert!(capture_page(&mut tx, &["z", "z"]).await.is_err());
        sqlx::query(
            "UPDATE pg_temp.review_storage_decisions SET body=(
            SELECT body FROM pg_temp.review_storage_decisions WHERE candidate_id='z')
            WHERE candidate_id='a'",
        )
        .execute(&mut *tx)
        .await?;
        assert!(capture_page(&mut tx, &["z", "a"]).await.is_err());
        assert_eq!(capture_candidate_on(&mut tx, "z").await?.candidate_id, "z");
        sqlx::query("DELETE FROM pg_temp.review_storage_outputs WHERE candidate_id='z'")
            .execute(&mut *tx)
            .await?;
        assert!(capture_candidate_on(&mut tx, "z").await.is_err());
        tx.rollback().await?;
        Ok(())
    }

    #[tokio::test]
    async fn production_backup_never_falls_back_to_runtime_credentials() {
        let pool = crate::pg_fixture::registered("").await.unwrap();
        let runtime = sqlx::postgres::PgPoolOptions::new().connect_lazy_with(
            sqlx::postgres::PgConnectOptions::new_without_pgpass()
                .username(super::super::backend::RUNTIME_ROLE),
        );
        super::super::backend::install_verified_backend(&pool, runtime)
            .await
            .unwrap();
        assert!(
            super::super::backend::load_backup_session(&pool).await.is_err(),
            "backup needs an explicit administrative credential loader"
        );
    }

    #[tokio::test]
    #[ignore = "requires explicit isolated PostgreSQL fixture"]
    async fn native_logical_export_restores_without_live_schema() -> Result<()> {
        let admin = crate::pg_fixture::server().await?;
        let name = format!("native_restore_{}", uuid::Uuid::new_v4().simple());
        let create = format!("CREATE DATABASE {name}");
        sqlx::raw_sql(sqlx::AssertSqlSafe(create.as_str()))
            .execute(&admin)
            .await?;
        let target = sqlx::postgres::PgPoolOptions::new()
            .connect_with((*admin.connect_options()).clone().database(&name))
            .await?;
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
        let cleanup = sqlx::raw_sql(sqlx::AssertSqlSafe(drop.as_str()))
            .execute(&admin)
            .await;
        result?;
        cleanup?;
        Ok(())
    }

    #[test]
    fn logical_export_rejects_an_unrecognized_protocol_field() {
        let extra=json!({"contract":"native_logical_v1","tables":{},"statements":[]});
        assert!(serde_json::from_value::<NativeLogicalExport>(extra).is_err());
    }

    #[tokio::test]
    async fn logical_export_never_executes_arbitrary_table_names_or_statements() -> Result<()> {
        let pool=crate::pg_fixture::server().await?;
        let mut tx=pool.begin().await?;
        let mut export=NativeLogicalExport {
            contract:"native_logical_v1".into(),
            tables:NATIVE_TABLE_KEYS.iter().map(|(name,_)| (name.to_string(),json!([]))).collect(),
        };
        export.tables.remove("review_storage_candidates");
        export.tables.insert("SELECT 1".into(),json!([]));
        assert!(restore_native_export(&mut tx,&export).await.is_err());
        assert_eq!(sqlx::query_scalar::<_,i64>("SELECT 1::bigint").fetch_one(&mut *tx).await?,1);
        Ok(())
    }
}

#[cfg(test)]
#[path = "recovery/proof_files_tests.rs"]
mod proof_files_tests;

#[cfg(test)]
#[path = "recovery/archive_tests.rs"]
mod archive_tests;
