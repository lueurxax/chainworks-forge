//! Immutable material a human decides on. The bytes are an ordinary human file
//! publication in PostgreSQL. This module adds the exact saved manifest, whose
//! digest is the identity that a decision names.
pub mod approvals;
mod preparation;

use super::human_files::{self as files, PartInput, Publication};
use anyhow::{ensure, Result};
use domain::{
    human_presentations::{self as contract, HumanManifest, HumanPart, PresentationError as Error},
    ids::RunId,
};
use serde::{Deserialize, Serialize};
use sqlx::{FromRow, PgConnection, PgPool};
use std::collections::BTreeMap;

pub const COMPONENT_CHUNK_BYTES: usize = files::CHUNK_BYTES;

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
pub struct HumanFileSummary {
    pub version_id: String,
    pub run_id: String,
    pub title: String,
    pub approval_id: Option<String>,
    pub request_version: Option<i64>,
    pub bundle_sha256: String,
    pub manifest_size: i64,
    pub published_at: String,
}

pub struct HumanFile {
    pub summary: HumanFileSummary,
    pub manifest_bytes: Vec<u8>,
    pub manifest: HumanManifest,
}

/// Every required body was read back and matched the saved manifest.
pub struct VerifiedMaterial {
    pub file: HumanFile,
    pub bodies: BTreeMap<String, Vec<u8>>,
}

macro_rules! summary {
    ($filter:literal) => {
        concat!(
            "SELECT p.version_id,p.run_id,f.title,p.approval_id,p.request_version,p.bundle_sha256,",
            "octet_length(p.manifest_bytes)::bigint AS manifest_size,f.published_at ",
            "FROM human_presentations p JOIN human_file_publications f ON f.version_id=p.version_id ",
            $filter
        )
    };
}

/// Exact bytes checked before the writer is acquired.
pub struct PreparedPublication<'a> {
    manifest: HumanManifest,
    manifest_bytes: &'a [u8],
    bodies: &'a BTreeMap<String, Vec<u8>>,
    key: &'a str,
    title: &'a str,
    bundle: String,
}

impl<'a> PreparedPublication<'a> {
    pub fn new(
        manifest_bytes: &'a [u8],
        bodies: &'a BTreeMap<String, Vec<u8>>,
        key: &'a str,
        title: &'a str,
    ) -> Result<Self> {
        let bundle = contract::sha256(manifest_bytes);
        let manifest = contract::verify_manifest(manifest_bytes, &bundle)?;
        contract::verify_components(&manifest, bodies)?;
        // An optional part that was never produced has no bytes to publish.
        ensure!(
            manifest.parts.iter().all(|part| bodies.contains_key(&part.id)),
            Error::Unavailable
        );
        ensure!(
            !key.is_empty() && key.len() <= 512 && !title.is_empty() && title.len() <= 1024,
            Error::InvalidManifest
        );
        Ok(Self { manifest, manifest_bytes, bodies, key, title, bundle })
    }

    /// Publication, components, chunks and manifest share the caller's
    /// transaction. No reader can observe a version without all of its bytes.
    pub async fn publish_tx(&self, conn: &mut PgConnection) -> Result<HumanFileSummary> {
        let m = &self.manifest;
        if let Some(saved) = sqlx::query_as::<_, HumanFileSummary>(summary!(
            "WHERE f.run_id=$1 AND f.publication_key=$2"
        ))
        .bind(&m.run_id)
        .bind(self.key)
        .fetch_optional(&mut *conn)
        .await?
        {
            ensure!(
                saved.bundle_sha256 == self.bundle && saved.title == self.title,
                Error::IdempotencyConflict
            );
            return Ok(saved);
        }
        let scoped: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM stage_executions WHERE id=$1 AND run_id=$2 AND stage_id=$3)
                AND ($4::text IS NULL OR EXISTS(SELECT 1 FROM approvals WHERE id=$4 AND run_id=$2 AND stage_id=$3))",
        )
        .bind(&m.stage_execution_id)
        .bind(&m.run_id)
        .bind(&m.stage_id)
        .bind(&m.approval_id)
        .fetch_one(&mut *conn)
        .await?;
        ensure!(scoped, Error::NotFound);
        let run: RunId = m.run_id.parse()?;
        let parts = m
            .parts
            .iter()
            .map(|part| PartInput {
                title: &part.name,
                mime_type: &part.mime_type,
                bytes: &self.bodies[&part.id],
            })
            .collect::<Vec<_>>();
        let version = files::publish_version_tx(
            conn,
            &Publication {
                run_id: run,
                key: self.key,
                title: self.title,
                approval_id: m.approval_id.as_deref(),
                audience_principal: None,
                sources: &approvals::sources(run, &m.inputs),
                parts: &parts,
            },
            m.version_id.clone(),
        )
        .await?;
        // The key may belong to a publication that never had a manifest.
        ensure!(version == m.version_id, Error::IdempotencyConflict);
        sqlx::query(
            "INSERT INTO human_presentations(version_id,run_id,approval_id,request_version,
                stage_execution_id,bundle_sha256,manifest_bytes,inputs_json,proposal_sha256)
             VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9)",
        )
        .bind(&version)
        .bind(&m.run_id)
        .bind(&m.approval_id)
        .bind(m.request_version)
        .bind(&m.stage_execution_id)
        .bind(&self.bundle)
        .bind(self.manifest_bytes)
        .bind(serde_json::to_string(&m.inputs)?)
        .bind(&m.proposal_sha256)
        .execute(&mut *conn)
        .await?;
        Ok(sqlx::query_as(summary!("WHERE p.version_id=$1"))
            .bind(&version)
            .fetch_one(conn)
            .await?)
    }
}

/// Internal control-plane operation. Public callers never submit a manifest.
pub async fn publish(
    pool: &PgPool,
    manifest_bytes: &[u8],
    bodies: &BTreeMap<String, Vec<u8>>,
    key: &str,
    title: &str,
) -> Result<HumanFileSummary> {
    let prepared = PreparedPublication::new(manifest_bytes, bodies, key, title)?;
    let mut tx =
        crate::writer::begin_repository_transaction(pool, "human_presentations.publish").await?;
    let saved = prepared.publish_tx(&mut tx).await?;
    tx.commit().await?;
    Ok(saved)
}

/// Metadata only. Neither a manifest nor a component body is returned.
pub async fn list_human_files(pool: &PgPool, run: RunId) -> Result<Vec<HumanFileSummary>> {
    Ok(sqlx::query_as(summary!(
        "WHERE p.run_id=$1 ORDER BY f.published_at DESC,p.version_id DESC"
    ))
    .bind(run.to_string())
    .fetch_all(pool)
    .await?)
}

pub async fn exists(pool: &PgPool, version: &str) -> Result<bool> {
    Ok(
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM human_presentations WHERE version_id=$1)")
            .bind(version)
            .fetch_one(pool)
            .await?,
    )
}

/// Verify the saved manifest without loading any component. Decisions and
/// handoff use [`verify_material`], which reads the complete bundle.
pub async fn read_manifest(pool: &PgPool, run: RunId, version: &str) -> Result<HumanFile> {
    let mut tx = pool.begin().await?;
    let summary: HumanFileSummary =
        sqlx::query_as(summary!("WHERE p.version_id=$1 AND p.run_id=$2"))
            .bind(version)
            .bind(run.to_string())
            .fetch_optional(&mut *tx)
            .await?
            .ok_or(Error::NotFound)?;
    let (manifest_bytes, stage, inputs, proposal): (Vec<u8>, String, String, Option<String>) =
        sqlx::query_as(
            "SELECT manifest_bytes,stage_execution_id,inputs_json,proposal_sha256
             FROM human_presentations WHERE version_id=$1",
        )
        .bind(version)
        .fetch_one(&mut *tx)
        .await?;
    let components: Vec<(i64, String, String, String, i64)> = sqlx::query_as(
        "SELECT ordinal,title,mime_type,sha256,byte_length FROM human_file_components
         WHERE version_id=$1 ORDER BY ordinal",
    )
    .bind(version)
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;
    let manifest = contract::verify_manifest(&manifest_bytes, &summary.bundle_sha256)?;
    // The indexed columns are lookups only. They may never disagree with the
    // bytes whose digest the human saw.
    ensure!(
        manifest.version_id == summary.version_id
            && manifest.run_id == summary.run_id
            && manifest.approval_id == summary.approval_id
            && manifest.request_version == summary.request_version
            && manifest.stage_execution_id == stage
            && manifest.proposal_sha256 == proposal
            && serde_json::to_string(&manifest.inputs)? == inputs
            && manifest.parts.len() == components.len()
            && manifest.parts.iter().zip(&components).enumerate().all(
                |(index, (part, (ordinal, title, mime, hash, size)))| {
                    *ordinal == index as i64
                        && part.name == *title
                        && part.mime_type == *mime
                        && part.sha256 == *hash
                        && i64::try_from(part.length).ok() == Some(*size)
                }
            ),
        Error::Unavailable
    );
    Ok(HumanFile { summary, manifest_bytes, manifest })
}

pub async fn verify_material(pool: &PgPool, run: RunId, version: &str) -> Result<VerifiedMaterial> {
    let file = read_manifest(pool, run, version).await?;
    let mut bodies = BTreeMap::new();
    for part in &file.manifest.parts {
        match load(pool, part).await {
            Ok(bytes) => {
                bodies.insert(part.id.clone(), bytes);
            }
            Err(_) if !part.required => {}
            Err(error) => return Err(error),
        }
    }
    contract::verify_components(&file.manifest, &bodies)?;
    Ok(VerifiedMaterial { file, bodies })
}

pub async fn read_human_file(pool: &PgPool, run: RunId, version: &str) -> Result<HumanFile> {
    Ok(verify_material(pool, run, version).await?.file)
}

async fn load(pool: &PgPool, part: &HumanPart) -> Result<Vec<u8>> {
    files::read_object(pool, &part.sha256, part.length).await.map_err(|error| {
        // A lost connection is retryable. Only a completed read can show that
        // the saved bytes are missing or damaged.
        if error.is::<sqlx::Error>() { error } else { Error::Unavailable.into() }
    })
}

pub async fn read_component(
    pool: &PgPool,
    run: RunId,
    version: &str,
    part: &str,
) -> Result<Vec<u8>> {
    let file = read_manifest(pool, run, version).await?;
    let part = file.manifest.parts.iter().find(|p| p.id == part).ok_or(Error::NotFound)?;
    load(pool, part).await
}
