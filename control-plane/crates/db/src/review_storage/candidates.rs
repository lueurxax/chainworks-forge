pub use super::{is_review_output, publication::publish_postgres};

mod postgres;
#[cfg(test)]
mod postgres_tests;

use super::{
    bodies::BodyRef,
    bounded,
    routes::{self, Route},
    StorageError, CANDIDATE_LEASE_MS, POSTGRES_BACKEND,
};
use crate::{
    evidence_spool::sha256_hex,
    session_store::authority::{native, publication},
};
use anyhow::Result;
use chrono::Utc;
use domain::ids::RunId;
use serde::{Deserialize, Serialize};
use sqlx::{Connection, PgPool, Row, PgConnection};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SourceBasis {
    pub generation: i64,
    pub sha256: String,
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Manifest {
    pub schema_version: u32,
    pub run_id: String,
    pub backend: String,
    pub expected_generation: i64,
    pub inputs: Vec<String>,
    pub absences: Vec<String>,
    pub outputs: BTreeMap<String, BodyRef>,
    #[serde(default)]
    pub remote_outputs: BTreeSet<String>,
    #[serde(default)]
    pub sources: BTreeMap<String, SourceBasis>,
    #[serde(default)]
    pub decisions: BTreeMap<String, super::decisions::DecisionFragment>,
}
#[derive(Debug, Clone)]
pub struct PreparedCandidate {
    pub candidate_id: String,
    pub route_epoch: i64,
    pub request_hash: String,
    pub manifest_hash: String,
    pub manifest: Manifest,
}

impl Manifest {
    pub(crate) fn requires_postgres_bodies(&self) -> bool {
        self.backend == POSTGRES_BACKEND
            && (!self.remote_outputs.is_empty() || !self.decisions.is_empty())
    }
}

impl PreparedCandidate {
    /// Keep exact, scoped bytes available to transaction validators. Only the
    /// PostgreSQL producer can confirm durability. A cache hit never does.
    pub(crate) fn retain_for_validation(
        &self,
        root: &std::path::Path,
        outputs: &BTreeMap<String, String>,
        decisions: &BTreeMap<String, Vec<u8>>,
    ) -> Result<()> {
        for name in &self.manifest.remote_outputs {
            let body = self
                .manifest
                .outputs
                .get(name)
                .ok_or(StorageError::Integrity)?;
            let value = outputs.get(name).ok_or(StorageError::Integrity)?;
            super::body_cache::remember(root, body, value.as_bytes())?;
        }
        for (id, fragment) in &self.manifest.decisions {
            let bytes = decisions.get(id).ok_or(StorageError::Integrity)?;
            super::body_cache::remember(root, &fragment.body, bytes)?;
        }
        Ok(())
    }
}

pub(crate) use super::publication::publish_owned;

pub(crate) async fn reserve_postgres(
    tx: native::Tx,
    route: &Route,
    manifest: Manifest,
    key: &str,
    request_hash: &str,
) -> Result<PreparedCandidate> {
    let manifest_json = serde_json::to_string(&manifest)?;
    let manifest_hash = sha256_hex(manifest_json.as_bytes());
    let reservation = postgres::Reservation {
        route,
        manifest: &manifest,
        key,
        request_hash,
        manifest_hash: &manifest_hash,
        manifest_json: &manifest_json,
    };
    let candidate_id = reservation.reserve(tx).await?;
    Ok(PreparedCandidate {
        candidate_id,
        route_epoch: route.epoch,
        request_hash: request_hash.to_owned(),
        manifest_hash,
        manifest,
    })
}

pub(crate) async fn mark_postgres(tx:native::Tx,candidate:&PreparedCandidate) ->Result<()> {
    postgres::mark_prepared(tx,candidate).await
}

pub(super) async fn confirm_lease(
    owner:&crate::session_store::Store,
    conn:&mut sqlx::PgConnection,
    candidate:&PreparedCandidate,
)->Result<bool,sqlx::Error> {
    native::require_confirmed(owner).map_err(|_| sqlx::Error::Protocol("candidate outcome unknown".into()))?;
    postgres::live(Some(conn),owner,candidate,Utc::now().timestamp_millis()).await
}

/// Durable private identity and lease. No network or body I/O occurs while
/// the writer is held. Publication starts only after commit confirmation.
pub async fn reserve(
    pool: &PgPool,
    route: &Route,
    manifest: Manifest,
    key: &str,
    request_hash: &str,
) -> Result<PreparedCandidate> {
    let tx = native::begin(pool).await?.ok_or(StorageError::Unavailable)?;
    reserve_postgres(tx, route, manifest, key, request_hash).await
}

/// Renew only a live lease approaching expiry. The producer rechecks
/// ownership on its own connection after obtaining the candidate lock.
pub(crate) async fn ensure_publication_lease(
    pool: &PgPool,
    candidate: &PreparedCandidate,
) -> Result<()> {
    let remaining_through = Utc::now().timestamp_millis() + CANDIDATE_LEASE_MS / 2;
    if live_publication_lease(pool, None, candidate, remaining_through).await? {
        return Ok(());
    }
    renew(pool, candidate).await
}

/// Read again after acquiring the physical producer lock. A lease inspected
/// before queueing work does not authorize a later materializer.
pub(super) async fn live_publication_lease(
    pool: &PgPool,
    producer: Option<&mut sqlx::PgConnection>,
    candidate: &PreparedCandidate,
    through_ms: i64,
) -> Result<bool, sqlx::Error> {
    if let Some(owner) = crate::session_store::get(pool) {
        // The PostgreSQL producer confirmed its guard before acquiring its
        // connection. An independent lease check takes its own admission.
        let _admission = if producer.is_none() {
            let guard = crate::session_store::publication_read(pool)
                .await
                .ok_or_else(|| sqlx::Error::Protocol("candidate owner unavailable".into()))?;
            crate::session_store::authority::confirm(pool)
                .await
                .map_err(|_| sqlx::Error::Protocol("candidate guards unavailable".into()))?;
            Some(guard)
        } else {
            None
        };
        native::require_known(&owner)
            .map_err(|_| sqlx::Error::Protocol("candidate outcome unknown".into()))?;
        return postgres::live(producer, &owner, candidate, through_ms).await;
    }
    Err(sqlx::Error::Protocol("candidate owner unavailable".into()))
}

pub async fn renew(pool: &PgPool, candidate: &PreparedCandidate) -> Result<()> {
    let tx = native::begin(pool).await?.ok_or(StorageError::Unavailable)?;
    postgres::renew(tx, candidate).await
}

pub async fn mark_prepared(pool: &PgPool, candidate: &PreparedCandidate) -> Result<()> {
    let tx = native::begin(pool).await?.ok_or(StorageError::Unavailable)?;
    postgres::mark_prepared(tx, candidate).await
}

/// The caller checks the exact prepared receipt and lease in the mutation
/// that accepts the generation. Both checks use the same native transaction.
pub(crate) async fn verify_native_fences(
    tx: &mut native::Tx,
    candidate: &PreparedCandidate,
) -> Result<()> {
    postgres::verify_fences(tx, candidate).await
}

pub async fn verify_for_acceptance_tx(
    conn: &mut PgConnection,
    candidate: &PreparedCandidate,
) -> Result<()> {
    anyhow::ensure!(
        conn.is_in_transaction(),
        "review storage acceptance requires a writer transaction"
    );
    check_fences_tx(conn, &candidate.manifest, Some(&candidate.candidate_id)).await?;
    let route = routes::route_conn(conn, candidate.manifest.run_id.parse()?).await?;
    anyhow::ensure!(
        route.epoch == candidate.route_epoch
            && (candidate.manifest.backend != POSTGRES_BACKEND
                || route.backend == POSTGRES_BACKEND)
            && route.state == "active",
        StorageError::RouteChanged
    );
    let valid:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM review_storage_candidates WHERE candidate_id=$1 AND run_id=$2 AND route_epoch=$3 AND request_hash=$4 AND manifest_hash=$5 AND state='prepared' AND lease_until_ms>$6)")
        .bind(&candidate.candidate_id)
        .bind(&candidate.manifest.run_id)
        .bind(candidate.route_epoch)
        .bind(&candidate.request_hash)
        .bind(&candidate.manifest_hash)
        .bind(Utc::now().timestamp_millis())
        .fetch_one(conn).await?;
    anyhow::ensure!(valid, StorageError::CandidateExpired);
    Ok(())
}

pub async fn accept_tx(
    conn: &mut PgConnection,
    candidate: &PreparedCandidate,
    generation: i64,
) -> Result<()> {
    let accepted_at_ms = Utc::now().timestamp_millis();
    let receipt = serde_json::json!({"accepted_at_ms":accepted_at_ms,"schema_version":1,"run_id":candidate.manifest.run_id,"generation":generation,"candidate_id":candidate.candidate_id,"manifest_hash":candidate.manifest_hash});
    anyhow::ensure!(candidate.manifest.backend == POSTGRES_BACKEND, StorageError::Integrity);
    let event: i64 = sqlx::query_scalar("INSERT INTO review_storage_acceptances(run_id,generation,candidate_id,manifest_hash,request_hash,receipt_json,route_epoch,accepted_at_ms) VALUES($1,$2,$3,$4,$5,$6,$7,$8) RETURNING event_id")
        .bind(&candidate.manifest.run_id)
        .bind(generation)
        .bind(&candidate.candidate_id)
        .bind(&candidate.manifest_hash)
        .bind(&candidate.request_hash)
        .bind(receipt.to_string())
        .bind(candidate.route_epoch)
        .bind(accepted_at_ms)
        .fetch_one(&mut *conn).await?;
    for name in &candidate.manifest.remote_outputs {
            let body = &candidate.manifest.outputs[name];
            sqlx::query("INSERT INTO review_storage_locations(run_id,name,generation,candidate_id,access_scope_id,sha256,size_bytes,mime_type) VALUES($1,$2,$3,$4,$5,$6,$7,$8)")
        .bind(&candidate.manifest.run_id)
        .bind(name)
        .bind(generation)
        .bind(&candidate.candidate_id)
        .bind(&body.access_scope_id)
        .bind(&body.sha256)
        .bind(body.size_bytes)
        .bind(&body.mime_type)
        .execute(&mut *conn).await?;
    }
    super::decisions::accept_tx(
        conn,
        &candidate.manifest.run_id,
        generation,
        &candidate.candidate_id,
        &candidate.manifest,
    )
    .await?;
    // The link verifies the accepted candidate against its receipt and body.
    // Publish that state inside this transaction before materialising the link.
    let accepted = sqlx::query("UPDATE review_storage_candidates SET state='accepted'
        WHERE candidate_id=$1 AND run_id=$2 AND route_epoch=$3 AND request_hash=$4
          AND manifest_hash=$5 AND state='prepared' RETURNING candidate_id")
        .bind(&candidate.candidate_id)
        .bind(&candidate.manifest.run_id)
        .bind(candidate.route_epoch)
        .bind(&candidate.request_hash)
        .bind(&candidate.manifest_hash)
        .fetch_optional(&mut *conn)
        .await?;
    anyhow::ensure!(accepted.is_some(), StorageError::CandidateExpired);
    let linked: bool = sqlx::query_scalar(include_str!("link_drafts.sql"))
        .bind(event).fetch_one(&mut *conn).await?;
    anyhow::ensure!(linked, "execution_draft_link_failed");
    Ok(())
}

#[derive(Debug, Clone)]
pub struct AcceptedLocation {
    pub candidate_id: String,
    pub manifest_hash: String,
    pub reference: BodyRef,
}
pub async fn location_tx(
    conn: &mut PgConnection,
    run: RunId,
    name: &str,
    generation: i64,
) -> Result<Option<AcceptedLocation>> {
    let row=sqlx::query("SELECT l.candidate_id,l.access_scope_id,l.sha256,l.size_bytes,l.mime_type,a.manifest_hash FROM review_storage_locations l JOIN review_storage_acceptances a ON a.run_id=l.run_id AND a.generation=l.generation AND a.candidate_id=l.candidate_id WHERE l.run_id=$1 AND l.name=$2 AND l.generation=$3")
        .bind(run.to_string())
        .bind(name)
        .bind(generation)
        .fetch_optional(conn).await?;
    Ok(row.map(|r| AcceptedLocation {
        candidate_id: r.get("candidate_id"),
        manifest_hash: r.get("manifest_hash"),
        reference: BodyRef {
            access_scope_id: r.get("access_scope_id"),
            sha256: r.get("sha256"),
            size_bytes: r.get("size_bytes"),
            mime_type: r.get("mime_type"),
        },
    }))
}

/// Public reads require the PostgreSQL record. Internal validation pins
/// cannot serve as an outage fallback for accepted history.
pub async fn read_postgres(
    pg: &PgPool,
    run: RunId,
    name: &str,
    location: &AcceptedLocation,
) -> Result<Vec<u8>> {
    let row=bounded(sqlx::query("SELECT c.run_id,c.manifest_hash,c.manifest_json,o.access_scope_id,o.sha256,o.size_bytes,o.mime_type,o.body FROM review_storage_candidates c JOIN review_storage_outputs o ON o.candidate_id=c.candidate_id WHERE c.candidate_id=$1 AND o.name=$2")
        .bind(&location.candidate_id)
        .bind(name)
        .fetch_optional(pg)).await?.ok_or(StorageError::Missing)?;
    let bytes: Vec<u8> = row.try_get("body")?;
    let manifest_json: String = row.try_get("manifest_json")?;
    let manifest: Manifest =
        serde_json::from_str(&manifest_json).map_err(|_| StorageError::Integrity)?;
    anyhow::ensure!(
        row.get::<String, _>("run_id") == run.to_string()
            && row.get::<String, _>("manifest_hash") == location.manifest_hash
            && sha256_hex(manifest_json.as_bytes()) == location.manifest_hash
            && manifest.outputs.get(name) == Some(&location.reference)
            && row.get::<String, _>("access_scope_id") == location.reference.access_scope_id
            && row.get::<String, _>("sha256") == location.reference.sha256
            && row.get::<i64, _>("size_bytes") == location.reference.size_bytes
            && row.get::<String, _>("mime_type") == location.reference.mime_type
            && bytes.len() as i64 == location.reference.size_bytes
            && sha256_hex(&bytes) == location.reference.sha256,
        StorageError::Integrity
    );
    Ok(bytes)
}

/// All publication fences are examined under the same writer serialization as
/// backup and cleanup marks. No body is materialized after an object mark.
pub(crate) async fn check_fences_tx(
    conn: &mut PgConnection,
    manifest: &Manifest,
    candidate: Option<&str>,
) -> Result<()> {
    if manifest.backend == POSTGRES_BACKEND {
        let backup:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM review_storage_backup_windows WHERE state IN ('backup_freezing','capturing','verifying'))")
        .fetch_one(&mut *conn).await?;
        anyhow::ensure!(!backup, StorageError::RouteChanged);
    }
    if let Some(candidate) = candidate {
        let deleting: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM review_storage_cleanup WHERE candidate_id=$1 AND state='deleting')",
        )
        .bind(candidate)
        .fetch_one(&mut *conn)
        .await?;
        anyhow::ensure!(!deleting, StorageError::CandidateExpired);
    }
    for body in manifest
        .outputs
        .values()
        .chain(manifest.decisions.values().map(|fragment| &fragment.body))
    {
        let deleting:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM review_storage_cleanup_objects WHERE access_scope_id=$1 AND sha256=$2 AND state='deleting')")
        .bind(&body.access_scope_id)
        .bind(&body.sha256)
        .fetch_one(&mut *conn).await?;
        anyhow::ensure!(!deleting, StorageError::CandidateExpired);
    }
    Ok(())
}

/// Cleanup retires external materialization, never the original request's
/// identity or byte commitment. Only a completed deletion can be rebuilt.
async fn insert_candidate(
    conn: &mut PgConnection,
    route: &Route,
    manifest: &Manifest,
    key: &str,
    digest: &str,
    hash: &str,
    json: &str,
) -> Result<String> {
    let id = uuid::Uuid::new_v4().to_string();
    sqlx::query("INSERT INTO review_storage_candidates(candidate_id,run_id,route_epoch,expected_generation,idempotency_key,request_hash,manifest_hash,lease_until_ms,state,manifest_json) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,'reserved',$9)")
        .bind(&id)
        .bind(&manifest.run_id)
        .bind(route.epoch)
        .bind(manifest.expected_generation)
        .bind(key)
        .bind(digest)
        .bind(hash)
        .bind(Utc::now().timestamp_millis()+CANDIDATE_LEASE_MS)
        .bind(json)
        .execute(conn).await?;
    Ok(id)
}

async fn rebuild_completed_cleanup_tx(conn: &mut PgConnection, id: &str) -> Result<()> {
    sqlx::query("UPDATE review_storage_candidates SET state='reserved',gc_retry_after_ms=0 WHERE candidate_id=$1 AND state='discarded' AND EXISTS(SELECT 1 FROM review_storage_cleanup x WHERE x.candidate_id=review_storage_candidates.candidate_id AND x.state='deleted')")
        .bind(id).execute(&mut *conn).await?;
    sqlx::query("DELETE FROM review_storage_cleanup WHERE candidate_id=$1 AND state='deleted'")
        .bind(id)
        .execute(conn)
        .await?;
    Ok(())
}

/// System publication of local-only outputs can join the native writer without
/// remote preparation, while retaining the same compact acceptance journal.
pub async fn local_candidate_tx(
    conn: &mut PgConnection,
    route: &Route,
    manifest: Manifest,
    key: &str,
    request_hash: &str,
) -> Result<PreparedCandidate> {
    anyhow::ensure!(
        manifest.remote_outputs.is_empty() && manifest.decisions.is_empty()
            && manifest.backend == POSTGRES_BACKEND && route.backend==POSTGRES_BACKEND,
        StorageError::Integrity
    );
    check_fences_tx(conn, &manifest, None).await?;
    let json = serde_json::to_string(&manifest)?;
    let hash = sha256_hex(json.as_bytes());
    let prior:Option<(String,String,String)>=sqlx::query_as("SELECT candidate_id,request_hash,manifest_hash FROM review_storage_candidates WHERE run_id=$1 AND idempotency_key=$2")
        .bind(&manifest.run_id)
        .bind(key)
        .fetch_optional(&mut *conn).await?;
    let id = if let Some((id, digest, manifest_hash)) = prior {
        anyhow::ensure!(
            digest == request_hash && manifest_hash == hash,
            StorageError::Integrity
        );
        check_fences_tx(conn, &manifest, Some(&id)).await?;
        rebuild_completed_cleanup_tx(conn, &id).await?;
        id
    } else {
        insert_candidate(conn, route, &manifest, key, request_hash, &hash, &json).await?
    };
    sqlx::query("UPDATE review_storage_candidates SET state='prepared',lease_until_ms=$1 WHERE candidate_id=$2")
        .bind(Utc::now().timestamp_millis()+CANDIDATE_LEASE_MS)
        .bind(&id)
        .execute(conn).await?;
    Ok(PreparedCandidate {
        candidate_id: id,
        route_epoch: route.epoch,
        request_hash: request_hash.to_owned(),
        manifest_hash: hash,
        manifest,
    })
}

pub async fn accepted_receipt(
    pool: &PgPool,
    run: RunId,
    key: &str,
) -> Result<Option<serde_json::Value>> {
    let json:Option<String>=sqlx::query_scalar("SELECT a.receipt_json FROM review_storage_acceptances a JOIN workflow_output_generations g ON g.run_id=a.run_id AND g.generation=a.generation WHERE g.run_id=$1 AND g.idempotency_key=$2")
        .bind(run.to_string())
        .bind(key)
        .fetch_optional(pool).await?;
    publication::receipt(pool, run, key, json)
        .await?
        .map(|json| serde_json::from_str(&json).map_err(Into::into))
        .transpose()
}
