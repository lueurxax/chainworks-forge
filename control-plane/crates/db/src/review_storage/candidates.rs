pub use super::is_review_output;

use super::{
    backend_for,
    bodies::BodyRef,
    bounded,
    routes::{self, Route},
    StorageError, CANDIDATE_LEASE_MS, POSTGRES_BACKEND,
};
use crate::{
    evidence_spool::sha256_hex,
    write_class::WriteLane,
    writer::{begin_registered_immediate_transaction, class_a_operation},
};
use anyhow::Result;
use chrono::Utc;
use domain::ids::RunId;
use serde::{Deserialize, Serialize};
use sqlx::{Connection, PgPool, Row, SqliteConnection, SqlitePool};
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

/// Durable private identity and lease. This short writer command never calls
/// PostgreSQL or writes body bytes.
pub async fn reserve(
    pool: &SqlitePool,
    route: &Route,
    manifest: Manifest,
    key: &str,
    request_hash: &str,
) -> Result<PreparedCandidate> {
    let manifest_json = serde_json::to_string(&manifest)?;
    let manifest_hash = sha256_hex(manifest_json.as_bytes());
    let op = class_a_operation(
        "review_storage.reserve",
        WriteLane::CriticalBarrier,
        format!("{}/{}", manifest.run_id, key),
    );
    let mut tx = begin_registered_immediate_transaction(pool, op, "review_storage.reserve").await?;
    let current = routes::route_conn(&mut tx, manifest.run_id.parse()?).await?;
    anyhow::ensure!(
        &current == route && current.state == "active",
        StorageError::RouteChanged
    );
    check_fences_tx(&mut tx, &manifest, None).await?;
    let prior=sqlx::query("SELECT candidate_id,route_epoch,request_hash,manifest_hash,state FROM review_storage_candidates WHERE run_id=? AND idempotency_key=?")
        .bind(&manifest.run_id)
        .bind(key)
        .fetch_optional(&mut **tx).await?;
    let candidate_id = if let Some(row) = prior {
        check_fences_tx(
            &mut tx,
            &manifest,
            Some(&row.get::<String, _>("candidate_id")),
        )
        .await?;
        anyhow::ensure!(
            row.get::<String, _>("request_hash") == request_hash,
            crate::repos::workflow_outputs::OutputError::IdempotencyConflict
        );
        if row.get::<i64, _>("route_epoch") == route.epoch {
            anyhow::ensure!(
                row.get::<String, _>("manifest_hash") == manifest_hash,
                StorageError::Integrity
            );
            let id: String = row.get("candidate_id");
            sqlx::query("UPDATE review_storage_candidates SET lease_until_ms=? WHERE candidate_id=? AND state IN ('reserved','prepared')")
        .bind(Utc::now().timestamp_millis()+CANDIDATE_LEASE_MS)
        .bind(&id)
        .execute(&mut **tx).await?;
            id
        } else {
            anyhow::ensure!(
                row.get::<String, _>("state") != "accepted",
                StorageError::RouteChanged
            );
            sqlx::query("DELETE FROM review_storage_candidates WHERE candidate_id=?")
                .bind(row.get::<String, _>("candidate_id"))
                .execute(&mut **tx)
                .await?;
            insert_candidate(
                &mut tx,
                route,
                &manifest,
                key,
                request_hash,
                &manifest_hash,
                &manifest_json,
            )
            .await?
        }
    } else {
        insert_candidate(
            &mut tx,
            route,
            &manifest,
            key,
            request_hash,
            &manifest_hash,
            &manifest_json,
        )
        .await?
    };
    tx.commit().await?;
    Ok(PreparedCandidate {
        candidate_id,
        route_epoch: route.epoch,
        request_hash: request_hash.to_owned(),
        manifest_hash,
        manifest,
    })
}
async fn insert_candidate(
    conn: &mut SqliteConnection,
    route: &Route,
    manifest: &Manifest,
    key: &str,
    digest: &str,
    hash: &str,
    json: &str,
) -> Result<String> {
    let id = uuid::Uuid::new_v4().to_string();
    sqlx::query("INSERT INTO review_storage_candidates(candidate_id,run_id,route_epoch,expected_generation,idempotency_key,request_hash,manifest_hash,lease_until_ms,state,manifest_json) VALUES (?,?,?,?,?,?,?,?,'reserved',?)")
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
pub async fn renew(pool: &SqlitePool, candidate: &PreparedCandidate) -> Result<()> {
    let op = class_a_operation(
        "review_storage.renew",
        WriteLane::CriticalBarrier,
        &candidate.candidate_id,
    );
    let mut tx = begin_registered_immediate_transaction(pool, op, "review_storage.renew").await?;
    let count=sqlx::query("UPDATE review_storage_candidates SET lease_until_ms=? WHERE candidate_id=? AND state IN ('reserved','prepared') AND lease_until_ms>? AND EXISTS(SELECT 1 FROM review_storage_routes r WHERE r.run_id=review_storage_candidates.run_id AND r.epoch=review_storage_candidates.route_epoch AND r.state='active')")
        .bind(Utc::now().timestamp_millis()+CANDIDATE_LEASE_MS)
        .bind(&candidate.candidate_id)
        .bind(Utc::now().timestamp_millis())
        .execute(&mut **tx).await?.rows_affected();
    anyhow::ensure!(count == 1, StorageError::CandidateExpired);
    tx.commit().await?;
    Ok(())
}
pub async fn mark_prepared(pool: &SqlitePool, candidate: &PreparedCandidate) -> Result<()> {
    let op = class_a_operation(
        "review_storage.prepared",
        WriteLane::CriticalBarrier,
        &candidate.candidate_id,
    );
    let mut tx =
        begin_registered_immediate_transaction(pool, op, "review_storage.prepared").await?;
    let count=sqlx::query("UPDATE review_storage_candidates SET state='prepared' WHERE candidate_id=? AND manifest_hash=? AND lease_until_ms>? AND state IN ('reserved','prepared') AND EXISTS(SELECT 1 FROM review_storage_routes r WHERE r.run_id=review_storage_candidates.run_id AND r.epoch=review_storage_candidates.route_epoch AND r.state='active')")
        .bind(&candidate.candidate_id)
        .bind(&candidate.manifest_hash)
        .bind(Utc::now().timestamp_millis())
        .execute(&mut **tx).await?.rows_affected();
    if count != 1 {
        let accepted:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM review_storage_candidates WHERE candidate_id=? AND request_hash=? AND manifest_hash=? AND state='accepted')")
        .bind(&candidate.candidate_id)
        .bind(&candidate.request_hash)
        .bind(&candidate.manifest_hash)
        .fetch_one(&mut **tx).await?;
        anyhow::ensure!(accepted, StorageError::RouteChanged);
    }
    tx.commit().await?;
    Ok(())
}

/// Original bytes and immutable manifest become durable in PostgreSQL together.
/// The transaction is entirely outside SQLite's writer lease.
pub async fn publish_postgres(
    pool: &SqlitePool,
    candidate: &PreparedCandidate,
    values: &BTreeMap<String, String>,
) -> Result<()> {
    let postgres = backend_for(pool).await?.ok_or(StorageError::Unavailable)?;
    let manifest_json = serde_json::to_string(&candidate.manifest)?;
    let extracted = super::decisions::extract(candidate.manifest.run_id.parse()?, values)?;
    anyhow::ensure!(
        extracted.fragments == candidate.manifest.decisions,
        StorageError::Integrity
    );
    let publication = async {
        let mut transaction = postgres.begin().await?;
        let fsync: String = sqlx::query_scalar("SHOW fsync")
            .fetch_one(&mut *transaction)
            .await?;
        if fsync != "on" {
            return Err(sqlx::Error::Protocol("durability unavailable".into()));
        }
        sqlx::query("SET LOCAL synchronous_commit=on")
            .execute(&mut *transaction)
            .await?;
        sqlx::query(
            "INSERT INTO review_storage_candidates
             (candidate_id,run_id,request_hash,manifest_hash,manifest_json,created_at)
             VALUES ($1,$2,$3,$4,$5,$6) ON CONFLICT(candidate_id) DO NOTHING",
        )
        .bind(&candidate.candidate_id)
        .bind(&candidate.manifest.run_id)
        .bind(&candidate.request_hash)
        .bind(&candidate.manifest_hash)
        .bind(&manifest_json)
        .bind(Utc::now().timestamp_millis())
        .execute(&mut *transaction)
        .await?;
        let original: (String, String) = sqlx::query_as(
            "SELECT manifest_hash,manifest_json FROM review_storage_candidates WHERE candidate_id=$1",
        )
        .bind(&candidate.candidate_id)
        .fetch_one(&mut *transaction)
        .await?;
        if original != (candidate.manifest_hash.clone(), manifest_json.clone()) {
            return Err(sqlx::Error::Protocol("immutable candidate conflict".into()));
        }
        let mut output_rows = Vec::with_capacity(candidate.manifest.remote_outputs.len());
        for name in &candidate.manifest.remote_outputs {
            let reference = candidate
                .manifest
                .outputs
                .get(name)
                .ok_or_else(|| sqlx::Error::Protocol("incomplete candidate".into()))?;
            let bytes = values
                .get(name)
                .ok_or_else(|| sqlx::Error::Protocol("incomplete candidate".into()))?
                .as_bytes();
            output_rows.push((name.as_str(), reference, bytes));
        }
        if !output_rows.is_empty() {
            for chunk in output_rows.chunks(500) {
                let mut builder = sqlx::QueryBuilder::<sqlx::Postgres>::new(
                    "INSERT INTO review_storage_outputs (candidate_id,name,access_scope_id,sha256,size_bytes,mime_type,body) ",
                );
                builder.push_values(chunk.iter(), |mut b, (name, reference, bytes)| {
                    b.push_bind(&candidate.candidate_id)
                        .push_bind(*name)
                        .push_bind(&reference.access_scope_id)
                        .push_bind(&reference.sha256)
                        .push_bind(reference.size_bytes)
                        .push_bind(&reference.mime_type)
                        .push_bind(*bytes);
                });
                builder.push(" ON CONFLICT(candidate_id,name) DO NOTHING");
                builder.build().execute(&mut *transaction).await?;
            }
            let stored_rows = sqlx::query(
                "SELECT name,sha256,size_bytes,body FROM review_storage_outputs WHERE candidate_id=$1",
            )
            .bind(&candidate.candidate_id)
            .fetch_all(&mut *transaction)
            .await?;
            let mut stored_by_name = std::collections::HashMap::with_capacity(stored_rows.len());
            for row in stored_rows {
                let name: String = row.try_get("name")?;
                let sha256: String = row.try_get("sha256")?;
                let size_bytes: i64 = row.try_get("size_bytes")?;
                let body: Vec<u8> = row.try_get("body")?;
                stored_by_name.insert(name, (sha256, size_bytes, body));
            }
            for (name, reference, bytes) in &output_rows {
                let Some((sha256, size_bytes, body)) = stored_by_name.get(*name) else {
                    return Err(sqlx::Error::Protocol("immutable output conflict".into()));
                };
                if sha256 != &reference.sha256
                    || *size_bytes != reference.size_bytes
                    || body.as_slice() != *bytes
                {
                    return Err(sqlx::Error::Protocol("immutable output conflict".into()));
                }
            }
        }
        let mut decision_rows = Vec::with_capacity(candidate.manifest.decisions.len());
        for (id, fragment) in &candidate.manifest.decisions {
            let body = extracted
                .bytes
                .get(id)
                .ok_or_else(|| sqlx::Error::Protocol("missing decision fragment".into()))?;
            decision_rows.push((id.as_str(), fragment, body.as_slice()));
        }
        if !decision_rows.is_empty() {
            for chunk in decision_rows.chunks(500) {
                let mut builder = sqlx::QueryBuilder::<sqlx::Postgres>::new(
                    "INSERT INTO review_storage_decisions (candidate_id,fragment_id,output_name,decision_id,selector,source_sha256,access_scope_id,sha256,size_bytes,mime_type,body) ",
                );
                builder.push_values(chunk.iter(), |mut b, (id, fragment, body)| {
                    b.push_bind(&candidate.candidate_id)
                        .push_bind(*id)
                        .push_bind(&fragment.output_name)
                        .push_bind(&fragment.decision_id)
                        .push_bind(&fragment.selector)
                        .push_bind(&fragment.source_sha256)
                        .push_bind(&fragment.body.access_scope_id)
                        .push_bind(&fragment.body.sha256)
                        .push_bind(fragment.body.size_bytes)
                        .push_bind(&fragment.body.mime_type)
                        .push_bind(*body);
                });
                builder.push(" ON CONFLICT(candidate_id,fragment_id) DO NOTHING");
                builder.build().execute(&mut *transaction).await?;
            }
            let stored_rows = sqlx::query(
                "SELECT fragment_id,output_name,decision_id,selector,source_sha256,access_scope_id,sha256,size_bytes,mime_type,body FROM review_storage_decisions WHERE candidate_id=$1",
            )
            .bind(&candidate.candidate_id)
            .fetch_all(&mut *transaction)
            .await?;
            let mut stored_by_id = std::collections::HashMap::with_capacity(stored_rows.len());
            for row in stored_rows {
                let fragment_id: String = row.try_get("fragment_id")?;
                let stored = super::decisions::DecisionFragment {
                    output_name: row.try_get("output_name")?,
                    decision_id: row.try_get("decision_id")?,
                    selector: row.try_get("selector")?,
                    source_sha256: row.try_get("source_sha256")?,
                    body: BodyRef {
                        access_scope_id: row.try_get("access_scope_id")?,
                        sha256: row.try_get("sha256")?,
                        size_bytes: row.try_get("size_bytes")?,
                        mime_type: row.try_get("mime_type")?,
                    },
                };
                let body: Vec<u8> = row.try_get("body")?;
                stored_by_id.insert(fragment_id, (stored, body));
            }
            for (id, fragment, body) in &decision_rows {
                let Some((stored, stored_bytes)) = stored_by_id.get(*id) else {
                    return Err(sqlx::Error::Protocol("immutable decision conflict".into()));
                };
                if stored != *fragment || stored_bytes.as_slice() != *body {
                    return Err(sqlx::Error::Protocol("immutable decision conflict".into()));
                }
            }
        }
        transaction.commit().await?;
        Ok(())
    };
    bounded(publication).await
}

pub async fn verify_for_acceptance_tx(
    conn: &mut SqliteConnection,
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
    let valid:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM review_storage_candidates WHERE candidate_id=? AND run_id=? AND route_epoch=? AND request_hash=? AND manifest_hash=? AND state='prepared' AND lease_until_ms>?)")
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
    conn: &mut SqliteConnection,
    candidate: &PreparedCandidate,
    generation: i64,
) -> Result<()> {
    let accepted_at_ms = Utc::now().timestamp_millis();
    let receipt = serde_json::json!({"accepted_at_ms":accepted_at_ms,"schema_version":1,"run_id":candidate.manifest.run_id,"generation":generation,"candidate_id":candidate.candidate_id,"manifest_hash":candidate.manifest_hash});
    sqlx::query("INSERT INTO review_storage_acceptances(run_id,generation,candidate_id,manifest_hash,request_hash,receipt_json,route_epoch,accepted_at_ms) VALUES(?,?,?,?,?,?,?,?)")
        .bind(&candidate.manifest.run_id)
        .bind(generation)
        .bind(&candidate.candidate_id)
        .bind(&candidate.manifest_hash)
        .bind(&candidate.request_hash)
        .bind(receipt.to_string())
        .bind(candidate.route_epoch)
        .bind(accepted_at_ms)
        .execute(&mut *conn).await?;
    if candidate.manifest.backend == POSTGRES_BACKEND {
        for name in &candidate.manifest.remote_outputs {
            let body = &candidate.manifest.outputs[name];
            sqlx::query("INSERT INTO review_storage_locations(run_id,name,generation,candidate_id,access_scope_id,sha256,size_bytes,mime_type) VALUES(?,?,?,?,?,?,?,?)")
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
    }
    super::decisions::accept_tx(
        conn,
        &candidate.manifest.run_id,
        generation,
        &candidate.candidate_id,
        &candidate.manifest,
    )
    .await?;
    sqlx::query("UPDATE review_storage_candidates SET state='accepted' WHERE candidate_id=?")
        .bind(&candidate.candidate_id)
        .execute(conn)
        .await?;
    Ok(())
}

#[derive(Debug, Clone)]
pub struct AcceptedLocation {
    pub candidate_id: String,
    pub manifest_hash: String,
    pub reference: BodyRef,
}
pub async fn location_tx(
    conn: &mut SqliteConnection,
    run: RunId,
    name: &str,
    generation: i64,
) -> Result<Option<AcceptedLocation>> {
    let row=sqlx::query("SELECT l.candidate_id,l.access_scope_id,l.sha256,l.size_bytes,l.mime_type,a.manifest_hash FROM review_storage_locations l JOIN review_storage_acceptances a ON a.run_id=l.run_id AND a.generation=l.generation AND a.candidate_id=l.candidate_id WHERE l.run_id=? AND l.name=? AND l.generation=?")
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

/// Public reads require the PostgreSQL record. The local verified spool is
/// intentionally used only by internal transaction validation, never as an
/// outage fallback for accepted history.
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
async fn check_fences_tx(
    conn: &mut SqliteConnection,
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
            "SELECT EXISTS(SELECT 1 FROM review_storage_cleanup WHERE candidate_id=?)",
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
        let deleting:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM review_storage_cleanup_objects WHERE access_scope_id=? AND sha256=? AND state='deleting')")
        .bind(&body.access_scope_id)
        .bind(&body.sha256)
        .fetch_one(&mut *conn).await?;
        anyhow::ensure!(!deleting, StorageError::CandidateExpired);
    }
    Ok(())
}

/// System publication of local-only outputs can join the native writer without
/// remote preparation, while retaining the same compact acceptance journal.
pub async fn local_candidate_tx(
    conn: &mut SqliteConnection,
    route: &Route,
    manifest: Manifest,
    key: &str,
    request_hash: &str,
) -> Result<PreparedCandidate> {
    anyhow::ensure!(
        manifest.remote_outputs.is_empty() && manifest.backend == super::SQLITE_BACKEND,
        StorageError::Integrity
    );
    let json = serde_json::to_string(&manifest)?;
    let hash = sha256_hex(json.as_bytes());
    let prior:Option<(String,String,String)>=sqlx::query_as("SELECT candidate_id,request_hash,manifest_hash FROM review_storage_candidates WHERE run_id=? AND idempotency_key=?")
        .bind(&manifest.run_id)
        .bind(key)
        .fetch_optional(&mut *conn).await?;
    let id = if let Some((id, digest, manifest_hash)) = prior {
        anyhow::ensure!(
            digest == request_hash && manifest_hash == hash,
            StorageError::Integrity
        );
        id
    } else {
        insert_candidate(conn, route, &manifest, key, request_hash, &hash, &json).await?
    };
    sqlx::query("UPDATE review_storage_candidates SET state='prepared',lease_until_ms=? WHERE candidate_id=?")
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
    pool: &SqlitePool,
    run: RunId,
    key: &str,
) -> Result<Option<serde_json::Value>> {
    let json:Option<String>=sqlx::query_scalar("SELECT a.receipt_json FROM review_storage_acceptances a JOIN workflow_output_generations g ON g.run_id=a.run_id AND g.generation=a.generation WHERE g.run_id=? AND g.idempotency_key=?")
        .bind(run.to_string())
        .bind(key)
        .fetch_optional(pool).await?;
    json.map(|json| serde_json::from_str(&json).map_err(Into::into))
        .transpose()
}
