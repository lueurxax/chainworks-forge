//! Immutable decision fragments embedded in an otherwise local output. Their
//! original output remains local; the manifest binds each remote fragment to
//! its exact original output digest and JSON pointer.
use std::collections::BTreeMap;

use anyhow::Result;
use domain::{ids::RunId, review_context::ReviewItemDecisionV1};
use serde::{Deserialize, Serialize};
use sqlx::{PgConnection, Row, PgPool};

use super::{bodies::BodyRef, candidates::Manifest, StorageError, POSTGRES_BACKEND};
use crate::{evidence_spool::sha256_hex, repos::workflow_outputs};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DecisionFragment {
    pub output_name: String,
    pub decision_id: String,
    pub selector: String,
    pub source_sha256: String,
    pub body: BodyRef,
}

pub struct ExtractedDecisions {
    pub fragments: BTreeMap<String, DecisionFragment>,
    pub bytes: BTreeMap<String, Vec<u8>>,
}

/// The same native decision schema used by P113 settlement. Parsing does not
/// confer issuer authority; the existing settlement transaction validates it.
pub fn extract(run: RunId, outputs: &BTreeMap<String, String>) -> Result<ExtractedDecisions> {
    let mut fragments = BTreeMap::new();
    let mut bytes = BTreeMap::new();
    for (name, original) in outputs {
        let Ok(value) = serde_json::from_str::<serde_json::Value>(original) else {
            continue;
        };
        let Some(decisions) = value.get("review_item_decisions") else {
            continue;
        };
        let decisions = decisions.as_array().ok_or(StorageError::Integrity)?;
        for (index, value) in decisions.iter().enumerate() {
            let decision: ReviewItemDecisionV1 =
                serde_json::from_value(value.clone()).map_err(|_| StorageError::Integrity)?;
            anyhow::ensure!(
                decision.schema_version == 1
                    && decision.run_id == run
                    && !decision.decision_id.trim().is_empty(),
                StorageError::Integrity
            );
            let id = sha256_hex(&serde_json::to_vec(&(name, &decision.decision_id))?);
            let canonical = serde_json::to_vec(&decision)?;
            // P113 treats an identical decision repeated within the same
            // publication as a replay. Retain its first exact source pointer;
            // a different payload under that identity remains a hard conflict.
            if let Some(previous) = bytes.get(&id) {
                anyhow::ensure!(previous == &canonical, StorageError::Integrity);
                continue;
            }
            let fragment = DecisionFragment {
                output_name: name.clone(),
                decision_id: decision.decision_id,
                selector: format!("/review_item_decisions/{index}"),
                source_sha256: sha256_hex(original.as_bytes()),
                body: BodyRef {
                    access_scope_id: format!("workflow-decision:{run}/{name}/{id}"),
                    sha256: sha256_hex(&canonical),
                    size_bytes: canonical.len() as i64,
                    mime_type: "application/json".to_owned(),
                },
            };
            fragments.insert(id.clone(), fragment);
            bytes.insert(id, canonical);
        }
    }
    Ok(ExtractedDecisions { fragments, bytes })
}

pub async fn publish_tx(
    conn: &mut PgConnection,
    candidate_id: &str,
    manifest: &Manifest,
    bytes: &BTreeMap<String, Vec<u8>>,
) -> Result<(), sqlx::Error> {
    for (id, fragment) in &manifest.decisions {
        let body = bytes
            .get(id)
            .ok_or_else(|| sqlx::Error::Protocol("missing decision fragment".into()))?;
        sqlx::query(
            "INSERT INTO review_storage_decisions
             (candidate_id,fragment_id,output_name,decision_id,selector,source_sha256,
              access_scope_id,sha256,size_bytes,mime_type,body)
             VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11)
             ON CONFLICT(candidate_id,fragment_id) DO NOTHING",
        )
        .bind(candidate_id)
        .bind(id)
        .bind(&fragment.output_name)
        .bind(&fragment.decision_id)
        .bind(&fragment.selector)
        .bind(&fragment.source_sha256)
        .bind(&fragment.body.access_scope_id)
        .bind(&fragment.body.sha256)
        .bind(fragment.body.size_bytes)
        .bind(&fragment.body.mime_type)
        .bind(body)
        .execute(&mut *conn)
        .await?;
        let row=sqlx::query("SELECT output_name,decision_id,selector,source_sha256,access_scope_id,sha256,size_bytes,mime_type,body FROM review_storage_decisions WHERE candidate_id=$1 AND fragment_id=$2")
            .bind(candidate_id).bind(id).fetch_one(&mut *conn).await?;
        let stored = fragment_from_row(&row)?;
        let stored_bytes: Vec<u8> = row.try_get("body")?;
        if stored != *fragment || stored_bytes != *body {
            return Err(sqlx::Error::Protocol("immutable decision conflict".into()));
        }
    }
    Ok(())
}

pub(super) fn fragment_from_row(row: &sqlx::postgres::PgRow) -> Result<DecisionFragment, sqlx::Error> {
    Ok(DecisionFragment {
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
    })
}

pub async fn accept_tx(
    conn: &mut PgConnection,
    run: &str,
    generation: i64,
    candidate_id: &str,
    manifest: &Manifest,
) -> Result<()> {
    for (id, fragment) in &manifest.decisions {
        sqlx::query(
            "INSERT INTO review_storage_decisions
             (run_id,generation,name,decision_id,fragment_id,candidate_id,selector,source_sha256,
              access_scope_id,sha256,size_bytes,mime_type) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12)",
        )
        .bind(run)
        .bind(generation)
        .bind(&fragment.output_name)
        .bind(&fragment.decision_id)
        .bind(id)
        .bind(candidate_id)
        .bind(&fragment.selector)
        .bind(&fragment.source_sha256)
        .bind(&fragment.body.access_scope_id)
        .bind(&fragment.body.sha256)
        .bind(fragment.body.size_bytes)
        .bind(&fragment.body.mime_type)
        .execute(&mut *conn)
        .await?;
    }
    Ok(())
}

/// Internal native reader. Callers authorize the original SourceReference
/// before invoking this method; it never broadens source policy authority.
pub async fn read_fragment(
    pool: &PgPool,
    run: RunId,
    name: &str,
    generation: i64,
    decision_id: &str,
) -> Result<Vec<u8>> {
    let mut conn = pool.acquire().await?;
    let row=sqlx::query("SELECT d.*,a.manifest_hash FROM review_storage_decisions d JOIN review_storage_acceptances a ON a.candidate_id=d.candidate_id AND a.run_id=d.run_id AND a.generation=d.generation WHERE d.run_id=$1 AND d.name=$2 AND d.generation=$3 AND d.decision_id=$4")
        .bind(run.to_string()).bind(name).bind(generation).bind(decision_id).fetch_optional(&mut *conn).await?.ok_or(StorageError::Missing)?;
    let candidate_id: String = row.try_get("candidate_id")?;
    let fragment_id: String = row.try_get("fragment_id")?;
    let manifest_hash: String = row.try_get("manifest_hash")?;
    let fragment = DecisionFragment {
        output_name: name.to_owned(),
        decision_id: decision_id.to_owned(),
        selector: row.try_get("selector")?,
        source_sha256: row.try_get("source_sha256")?,
        body: BodyRef {
            access_scope_id: row.try_get("access_scope_id")?,
            sha256: row.try_get("sha256")?,
            size_bytes: row.try_get("size_bytes")?,
            mime_type: row.try_get("mime_type")?,
        },
    };
    let route = super::routes::route_conn(&mut conn, run).await?;
    let postgres = if route.backend == POSTGRES_BACKEND {
        Some(super::backend_for_conn(&mut conn)
            .await?
            .ok_or(StorageError::Unavailable)?)
    } else {
        None
    };
    drop(conn);
    crate::session_store::authority::publication::decision(
        pool, run, name, generation, decision_id, &candidate_id,
    ).await?;
    if let Some(postgres) = postgres {
        let row=super::bounded(sqlx::query("SELECT d.*,c.manifest_hash,c.manifest_json FROM review_storage_decisions d JOIN review_storage_candidates c ON c.candidate_id=d.candidate_id WHERE d.candidate_id=$1 AND d.fragment_id=$2")
            .bind(&candidate_id).bind(&fragment_id).fetch_optional(&postgres)).await?.ok_or(StorageError::Missing)?;
        let body: Vec<u8> = row.try_get("body")?;
        let manifest_json: String = row.try_get("manifest_json")?;
        let manifest: Manifest =
            serde_json::from_str(&manifest_json).map_err(|_| StorageError::Integrity)?;
        anyhow::ensure!(
            row.get::<String, _>("manifest_hash") == manifest_hash
                && sha256_hex(manifest_json.as_bytes()) == manifest_hash
                && manifest.decisions.get(&fragment_id) == Some(&fragment)
                && fragment_from_row(&row)? == fragment
                && body.len() as i64 == fragment.body.size_bytes
                && sha256_hex(&body) == fragment.body.sha256,
            StorageError::Integrity
        );
        return Ok(body);
    }
    let original = workflow_outputs::read_at(pool, run, name, generation)
        .await?
        .ok_or(StorageError::Missing)?;
    anyhow::ensure!(
        original.generation == generation && original.sha256 == fragment.source_sha256,
        StorageError::Integrity
    );
    let value: serde_json::Value =
        serde_json::from_str(&original.content).map_err(|_| StorageError::Integrity)?;
    let decision: ReviewItemDecisionV1 = serde_json::from_value(
        value
            .pointer(&fragment.selector)
            .ok_or(StorageError::Missing)?
            .clone(),
    )
    .map_err(|_| StorageError::Integrity)?;
    let bytes = serde_json::to_vec(&decision)?;
    anyhow::ensure!(
        bytes.len() as i64 == fragment.body.size_bytes
            && sha256_hex(&bytes) == fragment.body.sha256,
        StorageError::Integrity
    );
    Ok(bytes)
}
