//! Compatibility journal for accepted workflow generations predating native
//! review storage. Original public identities, request hashes and visibility
//! records are never rewritten.
use std::collections::{BTreeMap, BTreeSet};

use anyhow::Result;
use domain::ids::RunId;
use serde::Serialize;
use sqlx::{SqliteConnection, SqlitePool};

use super::{
    bodies::BodyRef,
    candidates::{Manifest, SourceBasis},
    decisions, routes, StorageError, SQLITE_BACKEND,
};
use crate::{
    evidence_spool::sha256_hex, repos::workflow_outputs, writer::begin_repository_transaction,
};

#[derive(Clone, Serialize, sqlx::FromRow)]
struct Generation {
    generation: i64,
    base_generation: i64,
    stage_execution_id: String,
    agent_execution_id: Option<String>,
    inputs_json: String,
    idempotency_key: String,
    request_hash: String,
    created_at: String,
}
#[derive(Clone, Serialize, sqlx::FromRow)]
struct Version {
    generation: i64,
    name: String,
    sha256: String,
    size_bytes: Option<i64>,
    next_stage_hint: Option<String>,
    next_action_hint: Option<String>,
}
#[derive(Serialize)]
struct Snapshot {
    generations: Vec<Generation>,
    versions: Vec<Version>,
    absences: Vec<(i64, String)>,
    provenance: Vec<(i64, String, String, Option<i64>, Option<String>, String)>,
}
impl Snapshot {
    fn digest(&self) -> Result<String> {
        Ok(sha256_hex(&serde_json::to_vec(self)?))
    }
    fn source(&self, name: &str, at: i64) -> Option<SourceBasis> {
        let version = self
            .versions
            .iter()
            .rev()
            .find(|version| version.name == name && version.generation <= at)?;
        if self.absences.iter().any(|(generation, absent)| {
            absent == name && *generation > version.generation && *generation <= at
        }) {
            return None;
        }
        Some(SourceBasis {
            generation: version.generation,
            sha256: version.sha256.clone(),
        })
    }
}
async fn snapshot(conn: &mut SqliteConnection, run: RunId) -> Result<Snapshot> {
    let generations=sqlx::query_as("SELECT generation,base_generation,stage_execution_id,agent_execution_id,inputs_json,idempotency_key,request_hash,created_at FROM workflow_output_generations WHERE run_id=? ORDER BY generation")
        .bind(run.to_string()).fetch_all(&mut *conn).await?;
    let versions=sqlx::query_as("SELECT v.generation,v.name,v.sha256,o.size_bytes,v.next_stage_hint,v.next_action_hint FROM workflow_output_versions v LEFT JOIN workflow_output_objects o ON o.sha256=v.sha256 WHERE v.run_id=? ORDER BY v.generation,v.name")
        .bind(run.to_string()).fetch_all(&mut *conn).await?;
    let absences=sqlx::query_as("SELECT generation,name FROM workflow_output_absences WHERE run_id=? ORDER BY generation,name")
        .bind(run.to_string()).fetch_all(&mut *conn).await?;
    let provenance=sqlx::query_as("SELECT generation,name,kind,source_generation,source_sha256,basis_json FROM workflow_output_input_provenance WHERE run_id=? ORDER BY generation,name")
        .bind(run.to_string()).fetch_all(&mut *conn).await?;
    Ok(Snapshot {
        generations,
        versions,
        absences,
        provenance,
    })
}
struct PreparedLegacy {
    generation: Generation,
    candidate_id: String,
    manifest: Manifest,
    manifest_json: String,
    manifest_hash: String,
}

/// A compatibility manifest describes the surviving old projection. Its own
/// hash cannot replace the original P117 request commitment.
pub(crate) fn candidate_id(
    run: RunId,
    generation: i64,
    request_hash: &str,
    manifest_hash: &str,
) -> Result<String> {
    let identity = ("review_storage_legacy_v1", run, generation, request_hash, manifest_hash);
    Ok(sha256_hex(&serde_json::to_vec(&identity)?))
}

/// Fetch and verify all missing original bytes before a new transfer freezes
/// the run. A previously interrupted SQLite-source transfer can safely resume:
/// the compatibility rows are additive and checked against its unchanged epoch.
pub async fn backfill(pool: &SqlitePool, run: RunId) -> Result<()> {
    let mut conn = pool.acquire().await?;
    let missing:Vec<i64>=sqlx::query_scalar("SELECT g.generation FROM workflow_output_generations g LEFT JOIN review_storage_acceptances a ON a.run_id=g.run_id AND a.generation=g.generation WHERE g.run_id=? AND a.event_id IS NULL ORDER BY g.generation")
        .bind(run.to_string()).fetch_all(&mut *conn).await?;
    if missing.is_empty() {
        return Ok(());
    }
    let route = routes::route_conn(&mut conn, run).await?;
    anyhow::ensure!(
        route.backend == SQLITE_BACKEND && matches!(route.state.as_str(), "active" | "freezing"),
        StorageError::RouteChanged
    );
    let original = snapshot(&mut conn, run).await?;
    let original_digest = original.digest()?;
    drop(conn);
    let mut prepared = Vec::new();
    for generation in original
        .generations
        .iter()
        .filter(|generation| missing.contains(&generation.generation))
    {
        let mut values = BTreeMap::new();
        let mut outputs = BTreeMap::new();
        for version in original
            .versions
            .iter()
            .filter(|version| version.generation == generation.generation)
        {
            let record = workflow_outputs::read_at(pool, run, &version.name, generation.generation)
                .await?
                .ok_or(StorageError::Missing)?;
            anyhow::ensure!(
                record.generation == generation.generation
                    && record.sha256 == version.sha256
                    && Some(record.content.len() as i64) == version.size_bytes,
                StorageError::Integrity
            );
            outputs.insert(
                version.name.clone(),
                BodyRef {
                    access_scope_id: format!("workflow-output:{run}/{}", version.name),
                    sha256: version.sha256.clone(),
                    size_bytes: record.content.len() as i64,
                    mime_type: "text/plain; charset=utf-8".to_owned(),
                },
            );
            values.insert(version.name.clone(), record.content);
        }
        let inputs: BTreeSet<String> =
            serde_json::from_str(&generation.inputs_json).map_err(|_| StorageError::Integrity)?;
        let sources = inputs
            .iter()
            .filter_map(|name| {
                original
                    .source(name, generation.base_generation)
                    .map(|basis| (name.clone(), basis))
            })
            .collect();
        let absences: Vec<String> = original
            .absences
            .iter()
            .filter(|(at, _)| *at == generation.generation)
            .map(|(_, name)| name.clone())
            .collect();
        anyhow::ensure!(
            absences.iter().all(|name| !outputs.contains_key(name)),
            StorageError::Integrity
        );
        let manifest = Manifest {
            schema_version: 1,
            run_id: run.to_string(),
            backend: SQLITE_BACKEND.to_owned(),
            expected_generation: generation.base_generation,
            inputs: inputs.into_iter().collect(),
            absences,
            outputs,
            remote_outputs: BTreeSet::new(),
            sources,
            decisions: decisions::extract(run, &values)?.fragments,
        };
        let manifest_json = serde_json::to_string(&manifest)?;
        let manifest_hash = sha256_hex(manifest_json.as_bytes());
        let candidate_id = candidate_id(run, generation.generation, &generation.request_hash, &manifest_hash)?;
        prepared.push(PreparedLegacy {
            generation: generation.clone(),
            candidate_id,
            manifest,
            manifest_json,
            manifest_hash,
        });
    }
    let mut tx = begin_repository_transaction(pool, "review_storage.backfill").await?;
    anyhow::ensure!(
        routes::route_conn(&mut tx, run).await? == route
            && snapshot(&mut tx, run).await?.digest()? == original_digest,
        StorageError::RouteChanged
    );
    let backup:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM review_storage_backup_windows WHERE state IN ('backup_freezing','capturing','verifying'))")
        .fetch_one(&mut **tx).await?;
    anyhow::ensure!(!backup, StorageError::RouteChanged);
    for legacy in prepared {
        let existing:Option<(String,String)>=sqlx::query_as("SELECT candidate_id,manifest_hash FROM review_storage_acceptances WHERE run_id=? AND generation=?")
            .bind(run.to_string()).bind(legacy.generation.generation).fetch_optional(&mut **tx).await?;
        if let Some((id, hash)) = existing {
            anyhow::ensure!(
                id == legacy.candidate_id && hash == legacy.manifest_hash,
                StorageError::Integrity
            );
            continue;
        }
        sqlx::query("INSERT INTO review_storage_candidates(candidate_id,run_id,route_epoch,expected_generation,idempotency_key,request_hash,manifest_hash,lease_until_ms,state,manifest_json) VALUES(?,?,?,?,?,?,?,0,'accepted',?)")
            .bind(&legacy.candidate_id).bind(run.to_string()).bind(route.epoch).bind(legacy.generation.base_generation)
            .bind(&legacy.generation.idempotency_key).bind(&legacy.generation.request_hash).bind(&legacy.manifest_hash).bind(&legacy.manifest_json)
            .execute(&mut **tx).await?;
        let accepted_at_ms = chrono::DateTime::parse_from_rfc3339(&legacy.generation.created_at)
            .map(|date| date.timestamp_millis())
            .unwrap_or(0);
        let receipt = serde_json::json!({"schema_version":1,"run_id":run,"generation":legacy.generation.generation,"candidate_id":legacy.candidate_id,"manifest_hash":legacy.manifest_hash,"accepted_at_ms":accepted_at_ms});
        sqlx::query("INSERT INTO review_storage_acceptances(run_id,generation,candidate_id,manifest_hash,request_hash,receipt_json,route_epoch,accepted_at_ms) VALUES(?,?,?,?,?,?,?,?)")
            .bind(run.to_string()).bind(legacy.generation.generation).bind(&legacy.candidate_id).bind(&legacy.manifest_hash)
            .bind(&legacy.generation.request_hash).bind(receipt.to_string()).bind(route.epoch).bind(accepted_at_ms)
            .execute(&mut **tx).await?;
        decisions::accept_tx(
            &mut tx,
            &run.to_string(),
            legacy.generation.generation,
            &legacy.candidate_id,
            &legacy.manifest,
        )
        .await?;
    }
    tx.commit().await?;
    Ok(())
}
