//! Immutable presentations explicitly delivered to humans. Physical object
//! identity is never an authorization handle.
use super::review_source_access::{self, AccessError, Recipient, SourceProvenance};
use crate::evidence_spool::sha256_hex;
use anyhow::{ensure, Context, Result};
use domain::ids::RunId;
use serde::Serialize;
use sha2::{Digest, Sha256};
use sqlx::{Connection, FromRow, PgConnection, PgPool};
use tokio::io::{AsyncReadExt, AsyncSeekExt};

mod attachments;
pub use attachments::present_proof;

pub const CHUNK_BYTES: usize = 64 * 1024;

pub struct PartInput<'a> {
    pub title: &'a str,
    pub mime_type: &'a str,
    pub bytes: &'a [u8],
}

pub struct Publication<'a> {
    pub run_id: RunId,
    pub key: &'a str,
    pub title: &'a str,
    pub approval_id: Option<&'a str>,
    /// None publishes to the run's operators, subject to all source policies.
    pub audience_principal: Option<&'a str>,
    pub sources: &'a [SourceProvenance],
    pub parts: &'a [PartInput<'a>],
}

#[derive(Debug, Clone, FromRow)]
pub struct Metadata {
    pub version_id: String,
    pub title: String,
    pub published_at: String,
    pub approval_id: Option<String>,
    pub mime_type: String,
    pub sha256: String,
    pub byte_length: i64,
    sources_json: String,
}

#[derive(Debug, Clone, FromRow, Serialize)]
pub struct Component {
    pub ordinal: i64,
    pub title: String,
    pub mime_type: String,
    pub sha256: String,
    pub byte_length: i64,
    #[serde(skip)]
    workflow_generation: Option<i64>,
    #[serde(skip)]
    workflow_name: Option<String>,
}

pub struct Detail {
    pub metadata: Metadata,
    pub content_text: Option<String>,
    pub components: Vec<Component>,
}

pub async fn publish_tx(conn: &mut PgConnection, req: &Publication<'_>) -> Result<String> {
    publish_version_tx(conn, req, uuid::Uuid::new_v4().to_string()).await
}

/// The caller chose the identity because its saved bytes already name it.
/// A replayed key still returns the version stored under that key.
pub(super) async fn publish_version_tx(
    conn: &mut PgConnection,
    req: &Publication<'_>,
    id: String,
) -> Result<String> {
    ensure!(
        conn.is_in_transaction(),
        "publication requires a transaction"
    );
    ensure!(
        !req.key.is_empty()
            && !req.title.is_empty()
            && !req.parts.is_empty()
            && !req.sources.is_empty(),
        "invalid human publication"
    );
    let run = req.run_id.to_string();
    ensure!(
        valid_publication_sources(req.run_id, req.sources),
        "human files require accepted workflow sources in the same run"
    );
    if let Some(approval) = req.approval_id {
        let owner: Option<String> = sqlx::query_scalar("SELECT run_id FROM approvals WHERE id=$1")
            .bind(approval)
            .fetch_optional(&mut *conn)
            .await?;
        ensure!(owner.as_ref() == Some(&run), "foreign approval");
    }
    let mut parts = Vec::with_capacity(req.parts.len());
    for (index, input) in req.parts.iter().enumerate() {
        ensure!(
            !input.title.is_empty()
                && !input.mime_type.is_empty()
                && input.mime_type.bytes().all(|b| b.is_ascii_graphic()),
            "invalid component metadata"
        );
        parts.push(Component {
            ordinal: index as i64,
            title: input.title.to_owned(),
            mime_type: input.mime_type.to_owned(),
            sha256: sha256_hex(input.bytes),
            byte_length: i64::try_from(input.bytes.len())?,
            workflow_generation: None,
            workflow_name: None,
        });
    }
    let request_hash = sha256_hex(&serde_json::to_vec(&(
        req.title,
        req.approval_id,
        req.audience_principal,
        req.sources,
        &parts,
    ))?);
    if let Some((id,old_hash)) = sqlx::query_as::<_,(String,String)>("SELECT version_id,request_hash FROM human_file_publications WHERE run_id=$1 AND publication_key=$2").bind(&run).bind(req.key).fetch_optional(&mut *conn).await? {
        ensure!(old_hash==request_hash,"human publication idempotency conflict");
        return Ok(id);
    }
    // For composite materials, the identity describes the ordered metadata
    // manifest. Each constituent has its own independently verifiable bytes.
    let (mime, sha, size) = if parts.len() == 1 {
        (
            parts[0].mime_type.as_str(),
            parts[0].sha256.clone(),
            parts[0].byte_length,
        )
    } else {
        let manifest = serde_json::to_vec(&parts)?;
        (
            "application/vnd.chainworks.human-file-manifest+json",
            sha256_hex(&manifest),
            manifest.len() as i64,
        )
    };
    sqlx::query("INSERT INTO human_file_publications(version_id,run_id,publication_key,title,published_at,approval_id,audience_principal,mime_type,sha256,byte_length,sources_json,request_hash) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12)")
        .bind(&id).bind(&run).bind(req.key).bind(req.title).bind(chrono::Utc::now().to_rfc3339()).bind(req.approval_id).bind(req.audience_principal).bind(mime).bind(sha).bind(size).bind(serde_json::to_string(req.sources)?).bind(request_hash).execute(&mut *conn).await?;
    for (part, input) in parts.iter().zip(req.parts) {
        sqlx::query("INSERT INTO human_file_components(version_id,ordinal,title,mime_type,sha256,byte_length) VALUES($1,$2,$3,$4,$5,$6)").bind(&id).bind(part.ordinal).bind(&part.title).bind(&part.mime_type).bind(&part.sha256).bind(part.byte_length).execute(&mut *conn).await?;
        for (index, chunk) in input.bytes.chunks(CHUNK_BYTES).enumerate() {
            sqlx::query("WITH proposed AS MATERIALIZED (
    SELECT ($1)::text AS object_sha256, ($2)::bigint AS ordinal, ($3)::text AS chunk_sha256, ($4)::bytea AS body
)
INSERT INTO human_file_chunks (object_sha256,ordinal,chunk_sha256,body)
    SELECT excluded.object_sha256,excluded.ordinal,excluded.chunk_sha256,excluded.body FROM proposed excluded
    WHERE NOT EXISTS (SELECT 1 FROM human_file_chunks WHERE (human_file_chunks.object_sha256=excluded.object_sha256 AND human_file_chunks.ordinal=excluded.ordinal))").bind(&part.sha256).bind(index as i64).bind(sha256_hex(chunk)).bind(chunk).execute(&mut *conn).await?;
        }
    }
    Ok(id)
}

/// Register a human-facing accepted workflow result. The engine supplies the
/// named decision/finalizer contract and the accepted generation in its own
/// transaction. The canonical object stays retained by the version record.
pub async fn register_output_tx(
    conn: &mut PgConnection,
    run: RunId,
    generation: i64,
    name: &str,
    title: &str,
    mime: &str,
    key: &str,
    approval: Option<&str>,
) -> Result<String> {
    ensure!(
        conn.is_in_transaction(),
        "human publication requires acceptance transaction"
    );
    let (hash,size,at):(String,i64,String)=sqlx::query_as("SELECT v.sha256,o.size_bytes,g.created_at FROM workflow_output_versions v JOIN workflow_output_objects o USING(sha256) JOIN workflow_output_generations g USING(run_id,generation) WHERE v.run_id=$1 AND v.generation=$2 AND v.name=$3")
        .bind(run.to_string()).bind(generation).bind(name).fetch_one(&mut *conn).await?;
    if let Some(id) = approval {
        let same_run: bool =
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM approvals WHERE id=$1 AND run_id=$2)")
                .bind(id)
                .bind(run.to_string())
                .fetch_one(&mut *conn)
                .await?;
        ensure!(same_run, "foreign approval");
    }
    let source = SourceProvenance::WorkflowOutput {
        source: domain::review_context::SourceReference {
            run_id: run,
            name: name.into(),
            producing_generation: generation,
            source_sha256: hash.clone(),
        },
    };
    let source_json = serde_json::to_string(&[source])?;
    // A migrated decision and a live replay must resolve to the same exact version.
    if let Some((id, exact)) = sqlx::query_as::<_, (String, bool)>(
        "SELECT p.version_id, (p.title=$1 AND p.mime_type=$2 AND p.approval_id IS NOT DISTINCT FROM $3
            AND p.sha256=$4 AND p.byte_length=$5 AND c.workflow_generation=$6 AND c.workflow_name=$7)
         FROM human_file_publications p LEFT JOIN human_file_components c
           ON c.version_id=p.version_id AND c.ordinal=0
         WHERE p.run_id=$8 AND p.publication_key=$9",
    )
    .bind(title)
    .bind(mime)
    .bind(approval)
    .bind(&hash)
    .bind(size)
    .bind(generation)
    .bind(name)
    .bind(run.to_string())
    .bind(key)
    .fetch_optional(&mut *conn)
    .await?
    {
        ensure!(
            exact && approval.is_none_or(|a| a == id),
            "human publication idempotency conflict"
        );
        return Ok(id);
    }
    let id = approval
        .map(str::to_owned)
        .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
    let fingerprint = sha256_hex(&serde_json::to_vec(&(title, mime, approval, &source_json))?);
    sqlx::query("INSERT INTO human_file_publications(version_id,run_id,publication_key,title,published_at,approval_id,mime_type,sha256,byte_length,sources_json,request_hash) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11)")
        .bind(&id).bind(run.to_string()).bind(key).bind(title).bind(at).bind(approval).bind(mime).bind(&hash).bind(size).bind(source_json).bind(fingerprint).execute(&mut *conn).await?;
    sqlx::query("INSERT INTO human_file_components(version_id,ordinal,title,mime_type,sha256,byte_length,workflow_generation,workflow_name) VALUES($1,0,$2,$3,$4,$5,$6,$7)").bind(&id).bind(title).bind(mime).bind(hash).bind(size).bind(generation).bind(name).execute(&mut *conn).await?;
    Ok(id)
}

/// Migration 137 captures each exact P094 version once. Its verified bytes
/// supply the decision identity for both inline and external storage.
pub async fn recover_historical_questions(pool: &PgPool) -> Result<()> {
    // Historical metadata is never permission to write through a quarantine.
    if super::review_source_access::store_quarantined(pool).await? {return Ok(());}
    const NAME: &str = "blocker_boundary_approval_request";
    const STAGE: &str = "state_9_blocker_boundary_approval";
    let rows: Vec<(String, i64, String, String, i64)> = sqlx::query_as(
        "SELECT run_id,generation,stage,sha256,size_bytes FROM human_file_historical_questions",
    )
    .fetch_all(pool)
    .await?;
    for (run, generation, stage, sha256, size_bytes) in rows {
        let run: RunId = run.parse()?;
        let Ok(Some(version)) = super::workflow_outputs::read_at(pool, run, NAME, generation).await
        else {
            // Keep the candidate available for recovery if the object is restored.
            continue;
        };
        let bytes = version.content.as_bytes();
        if version.generation != generation
            || version.stage_execution_id != stage
            || version.agent_execution_id.is_some()
            || version.sha256 != sha256
            || i64::try_from(bytes.len())? != size_bytes
            || sha256_hex(bytes) != sha256
        {
            continue;
        }
        let body = serde_json::from_slice::<serde_json::Value>(bytes).ok();
        let verified = body.as_ref().filter(|v| {
            v["schema_version"] == "blocker_boundary_approval_request_v1"
                && v["approval_link_state"] == "linked"
                && v["run_id"] == run.to_string()
                && v["approval_stage_id"] == STAGE
                && v["approval_stage_execution_id"] == stage
                && v["stage_execution_id"] == stage
        });
        let mut tx = crate::writer::begin_repository_transaction(pool, "human_files.recover_historical_questions").await?;
        if let Some((id, at)) = verified.and_then(|v| {
            v["approval_id"]
                .as_str()
                .zip(v["approval_requested_at"].as_str())
        }) {
            let exact: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM approvals a JOIN workflow_output_generations g ON g.run_id=a.run_id
                 JOIN workflow_output_versions v ON v.run_id=g.run_id AND v.generation=g.generation
                 JOIN workflow_output_objects o ON o.sha256=v.sha256
                 LEFT JOIN workflow_output_approval_link_intents i ON i.run_id=g.run_id AND i.stage_execution_id=g.stage_execution_id
                 WHERE a.id=$1 AND a.run_id=$2 AND a.stage_id=$3 AND a.requested_at=$4 AND g.generation=$5
                   AND g.stage_execution_id=$6 AND g.agent_execution_id IS NULL AND g.idempotency_key='p094:'||g.stage_execution_id||':link'
                   AND v.name=$7 AND v.sha256=$8 AND o.size_bytes=$9
                   AND (i.approval_id IS NULL OR (i.approval_id=a.id AND i.requested_at=a.requested_at AND i.expected_generation=g.base_generation AND i.idempotency_key=g.idempotency_key)))"
            ).bind(id).bind(run.to_string()).bind(STAGE).bind(at).bind(generation).bind(&stage)
             .bind(NAME).bind(&sha256).bind(size_bytes).fetch_one(&mut **tx).await?;
            if exact {
                register_output_tx(
                    &mut tx,
                    run,
                    generation,
                    NAME,
                    "Blocker boundary approval",
                    "application/json",
                    &format!("approval:{id}:boundary"),
                    Some(id),
                )
                .await?;
            }
        }
        sqlx::query("DELETE FROM human_file_historical_questions WHERE run_id=$1 AND generation=$2")
            .bind(run.to_string())
            .bind(generation)
            .execute(&mut **tx)
            .await?;
        tx.commit().await?;
    }
    Ok(())
}

fn principal(recipient: &Recipient) -> Result<&str> {
    match recipient {
        Recipient::Principal { principal_id, .. } if !principal_id.is_empty() => Ok(principal_id),
        _ => Err(AccessError::NotFound.into()),
    }
}

pub async fn owner(pool: &PgPool, version: &str) -> Result<Option<RunId>> {
    let run: Option<String> =
        sqlx::query_scalar("SELECT run_id FROM human_file_publications WHERE version_id=$1")
            .bind(version)
            .fetch_optional(pool)
            .await?;
    run.map(|id| Ok(id.parse()?)).transpose()
}

// The shared-Idea and historical-artifact APIs bind the full principal scope
// across runs. They cannot be registered as run-local presentation sources.
fn valid_publication_sources(run: RunId, sources: &[SourceProvenance]) -> bool {
    !sources.is_empty() && sources.iter().all(|s| matches!(
        s, SourceProvenance::WorkflowOutput { source } if source.run_id == run && source.validate().is_ok()
    ))
}

struct Release {
    sources: Vec<SourceProvenance>,
    authorization: review_source_access::AuthorizationReceipt,
}

fn hidden_release(error: &anyhow::Error) -> bool {
    matches!(error.downcast_ref::<AccessError>(),
        Some(AccessError::NotFound | AccessError::StaleAuthorization))
}

impl Release {
    async fn prepare(
        conn: &mut PgConnection,
        recipient: &Recipient,
        sources: Vec<SourceProvenance>,
    ) -> Result<Option<Self>> {
        match review_source_access::authorize_sources_conn(conn, recipient, &sources).await {
            Ok(authorization) => Ok(Some(Self { sources, authorization })),
            Err(error) if hidden_release(&error) => Ok(None),
            Err(error) => Err(error),
        }
    }

    async fn admit_required(&self, pool: &PgPool) -> Result<()> {
        review_source_access::admit_source_release(
            pool, &self.authorization.recipient, &self.sources, Some(&self.authorization),
        ).await?;
        Ok(())
    }

    async fn admit(&self, pool: &PgPool) -> Result<bool> {
        match self.admit_required(pool).await {
            Ok(()) => Ok(true),
            Err(error) if hidden_release(&error) => Ok(false),
            Err(error) => Err(error),
        }
    }
}

async fn authorized(
    conn: &mut PgConnection,
    recipient: &Recipient,
    row: &Metadata,
) -> Result<Option<Release>> {
    let sources: Vec<SourceProvenance> = serde_json::from_str(&row.sources_json)?;
    if !valid_publication_sources(recipient.run_id(), &sources) {
        return Ok(None);
    }
    Release::prepare(conn, recipient, sources).await
}

async fn selected(
    conn: &mut PgConnection,
    recipient: &Recipient,
    version: &str,
) -> Result<Option<(Metadata, Release)>> {
    let sql="SELECT version_id,title,published_at,approval_id,mime_type,sha256,byte_length,sources_json FROM human_file_publications WHERE version_id=$1 AND run_id=$2 AND (audience_principal IS NULL OR audience_principal=$3)";
    let row: Option<Metadata> = sqlx::query_as(sql)
        .bind(version)
        .bind(recipient.run_id().to_string())
        .bind(principal(recipient)?)
        .fetch_optional(&mut *conn)
        .await?;
    if let Some(row) = row {
        if let Some(release) = authorized(conn, recipient, &row).await? {
            return Ok(Some((row, release)));
        }
    }
    Ok(None)
}

pub async fn list(pool: &PgPool, recipient: &Recipient) -> Result<Vec<Metadata>> {
    let mut tx = pool.begin().await?;
    let sql = include_str!("human_files/list.sql");
    let rows: Vec<Metadata> = sqlx::query_as(sql)
        .bind(recipient.run_id().to_string())
        .bind(principal(recipient)?)
        .fetch_all(&mut *tx)
        .await?;
    let mut allowed = vec![];
    let mut sources = vec![];
    let mut seen = std::collections::HashSet::new();
    for row in rows {
        if let Some(release) = authorized(&mut tx, recipient, &row).await? {
            for source in release.sources {
                if seen.insert(source.clone()) {
                    sources.push(source);
                }
            }
            allowed.push(row)
        }
    }
    let Some(release) = Release::prepare(&mut tx, recipient, sources).await? else {
        return Ok(vec![]);
    };
    tx.commit().await?;
    #[cfg(test)]
    release_tests::pause("list").await;
    Ok(if release.admit(pool).await? { allowed } else { vec![] })
}

pub async fn component(
    pool: &PgPool,
    recipient: &Recipient,
    version: &str,
    id: &str,
) -> Result<Option<Component>> {
    let Some((part, release)) = select_component(pool, recipient, version, id).await? else {
        return Ok(None);
    };
    #[cfg(test)]
    release_tests::pause("component").await;
    Ok(if release.admit(pool).await? { Some(part) } else { None })
}

async fn select_component(
    pool: &PgPool,
    recipient: &Recipient,
    version: &str,
    id: &str,
) -> Result<Option<(Component, Release)>> {
    let Some(ordinal) = id
        .parse::<i64>()
        .ok()
        .filter(|n| *n >= 0 && n.to_string() == id)
    else {
        return Ok(None);
    };
    let mut tx = pool.begin().await?;
    let Some((_, release)) = selected(&mut tx, recipient, version).await? else {
        return Ok(None);
    };
    let sql = "SELECT ordinal,title,mime_type,sha256,byte_length,workflow_generation,workflow_name FROM human_file_components WHERE version_id=$1 AND ordinal=$2";
    let part = sqlx::query_as(sql)
        .bind(version)
        .bind(ordinal)
        .fetch_optional(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(part.map(|part| (part, release)))
}

pub async fn open(
    pool: &PgPool,
    recipient: &Recipient,
    version: &str,
    include_text: bool,
) -> Result<Option<Detail>> {
    let mut tx = pool.begin().await?;
    let Some((metadata, release)) = selected(&mut tx, recipient, version).await? else {
        return Ok(None);
    };
    let sql = "SELECT ordinal,title,mime_type,sha256,byte_length,workflow_generation,workflow_name FROM human_file_components WHERE version_id=$1 ORDER BY ordinal";
    let components: Vec<Component> = sqlx::query_as(sql)
        .bind(version)
        .fetch_all(&mut *tx)
        .await?;
    ensure!(!components.is_empty(), "missing required component");
    if components.len() == 1 {
        let part = &components[0];
        ensure!(
            part.ordinal == 0
                && part.sha256 == metadata.sha256
                && part.mime_type == metadata.mime_type
                && part.byte_length == metadata.byte_length,
            "publication integrity mismatch"
        );
    } else {
        let manifest = serde_json::to_vec(&components)?;
        ensure!(
            sha256_hex(&manifest) == metadata.sha256
                && manifest.len() as i64 == metadata.byte_length,
            "manifest integrity mismatch"
        );
    }
    tx.commit().await?;
    let inline = include_text
        && components.len() == 1
        && metadata.byte_length <= CHUNK_BYTES as i64
        && (metadata.mime_type.starts_with("text/") || metadata.mime_type == "application/json");
    let content_text = if inline {
        let mut reader = match stream(pool, recipient, version, "0").await {
            Ok(Some(reader)) => reader,
            Ok(None) => return Ok(None),
            Err(error) if hidden_release(&error) => return Ok(None),
            Err(error) => return Err(error),
        };
        let bytes = match reader.next_chunk().await {
            Ok(Some(bytes)) => bytes,
            Ok(None) if metadata.byte_length == 0 => vec![],
            Ok(None) => return Ok(None),
            Err(error) if hidden_release(&error) => return Ok(None),
            Err(error) => return Err(error),
        };
        Some(String::from_utf8(bytes)?)
    } else {
        None
    };
    #[cfg(test)]
    release_tests::pause("open").await;
    if !release.admit(pool).await? {
        return Ok(None);
    }
    Ok(Some(Detail {
        metadata,
        content_text,
        components,
    }))
}

// The full digest is verified before HTTP status/headers are sent. Remembering
// one digest per 64 KiB also detects changes between preflight and delivery.
enum Reader {
    Chunks,
    WorkflowInline,
    WorkflowFile(tokio::fs::File),
}
pub struct PartStream {
    pool: PgPool,
    recipient: Recipient,
    version: String,
    release: Release,
    pub metadata: Component,
    reader: Reader,
    expected: Vec<[u8; 32]>,
    next: usize,
}

impl PartStream {
    async fn bytes(&mut self, index: usize) -> Result<Vec<u8>> {
        let offset = index.checked_mul(CHUNK_BYTES).context("invalid offset")?;
        let total = usize::try_from(self.metadata.byte_length)?;
        ensure!(offset < total, "invalid offset");
        let count = (total - offset).min(CHUNK_BYTES);
        let bytes: Vec<u8> = match &mut self.reader {
            Reader::Chunks => {
                let (hash,bytes):(String,Vec<u8>)=sqlx::query_as("SELECT chunk_sha256,body FROM human_file_chunks WHERE object_sha256=$1 AND ordinal=$2").bind(&self.metadata.sha256).bind(index as i64).fetch_one(&self.pool).await?;
                ensure!(sha256_hex(&bytes) == hash, "component integrity mismatch");
                bytes
            }
            Reader::WorkflowInline => {
                sqlx::query_scalar(
                    "SELECT substr(inline_body,$1,$2) FROM workflow_output_objects WHERE sha256=$3",
                )
                .bind(i32::try_from(offset + 1)?)
                .bind(i32::try_from(count)?)
                .bind(&self.metadata.sha256)
                .fetch_one(&self.pool)
                .await?
            }
            Reader::WorkflowFile(file) => {
                file.seek(std::io::SeekFrom::Start(offset as u64)).await?;
                let mut bytes = vec![0; count];
                file.read_exact(&mut bytes).await?;
                bytes
            }
        };
        ensure!(bytes.len() == count, "component length mismatch");
        Ok(bytes)
    }

    pub async fn next_chunk(&mut self) -> Result<Option<Vec<u8>>> {
        if self.next == self.expected.len() {
            return Ok(None);
        }
        let mut tx = self.pool.begin().await?;
        ensure!(
            selected(&mut tx, &self.recipient, &self.version)
                .await?
                .is_some(),
            AccessError::NotFound
        );
        tx.commit().await?;
        let bytes = self.bytes(self.next).await?;
        ensure!(
            Sha256::digest(&bytes)[..] == self.expected[self.next],
            "component integrity mismatch"
        );
        // Serialize the actual release against source-policy replacement after
        // I/O, so a revocation during a read prevents this chunk from escaping.
        self.release.admit_required(&self.pool).await?;
        self.next += 1;
        Ok(Some(bytes))
    }

}

/// Read one content-addressed body whole. Every chunk, the length and the
/// complete digest must match before any byte is returned.
pub(super) async fn read_object(pool: &PgPool, sha256: &str, byte_length: u64) -> Result<Vec<u8>> {
    use futures_util::TryStreamExt;
    let size = usize::try_from(byte_length)?;
    let mut body = Vec::with_capacity(size);
    let mut chunks = sqlx::query_as::<_, (i64, String, Vec<u8>)>(
        "SELECT ordinal,chunk_sha256,body FROM human_file_chunks WHERE object_sha256=$1 ORDER BY ordinal",
    )
    .bind(sha256)
    .fetch(pool);
    let mut next = 0;
    while let Some((ordinal, hash, bytes)) = chunks.try_next().await? {
        ensure!(
            ordinal == next && sha256_hex(&bytes) == hash && bytes.len() <= size - body.len(),
            "component integrity mismatch"
        );
        body.extend_from_slice(&bytes);
        next += 1;
    }
    ensure!(
        body.len() == size && sha256_hex(&body) == sha256,
        "component integrity mismatch"
    );
    Ok(body)
}

async fn workflow_reader(
    pool: &PgPool,
    run: RunId,
    part: &Component,
    generation: i64,
    name: &str,
) -> Result<Reader> {
    // Only the verified pin view inserts workflow-backed parts. Prefixes and
    // paths from client input are never interpreted as an object location.
    // The part pins either the output itself or its accepted proof descriptor.
    let (source,size,inline):(String,i64,bool)=sqlx::query_as("SELECT v.sha256,o.size_bytes,o.inline_body IS NOT NULL FROM workflow_output_versions v JOIN workflow_output_objects o USING(sha256) WHERE v.run_id=$1 AND v.generation=$2 AND v.name=$3")
        .bind(run.to_string()).bind(generation).bind(name).fetch_one(pool).await?;
    if source != part.sha256 {
        let proof = super::workflow_outputs::proofs::Proof {
            sha256: part.sha256.clone(),
            byte_length: part.byte_length.try_into()?,
        };
        ensure!(
            part.mime_type == "application/octet-stream"
                && sha256_hex(proof.descriptor().as_bytes()) == source,
            AccessError::NotFound
        );
        let file =
            super::workflow_outputs::proofs::accepted_file(pool, run, generation, name, &proof)
                .await?;
        return Ok(Reader::WorkflowFile(file));
    }
    ensure!(size == part.byte_length, "component length mismatch");
    if inline {
        return Ok(Reader::WorkflowInline);
    }
    let root = super::workflow_outputs::objects::object_root(&mut *pool.acquire().await?)
        .await?
        .context("object directory missing")?;
    ensure!(
        tokio::fs::symlink_metadata(&root).await?.is_dir()
            && part.sha256.len() == 64
            && part.sha256.bytes().all(|b| b.is_ascii_hexdigit()),
        "invalid object reference"
    );
    let mut options = tokio::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    let file = options.open(root.join(&part.sha256)).await?;
    let meta = file.metadata().await?;
    ensure!(
        meta.is_file() && meta.len() == size as u64,
        "invalid component object"
    );
    Ok(Reader::WorkflowFile(file))
}

pub async fn stream(
    pool: &PgPool,
    recipient: &Recipient,
    version: &str,
    id: &str,
) -> Result<Option<PartStream>> {
    let Some((part, release)) = select_component(pool, recipient, version, id).await? else {
        return Ok(None);
    };
    let reader = match (&part.workflow_generation, &part.workflow_name) {
        (Some(g), Some(n)) => workflow_reader(pool, recipient.run_id(), &part, *g, n).await?,
        (None, None) => Reader::Chunks,
        _ => anyhow::bail!("invalid component source"),
    };
    let mut stream = PartStream {
        pool: pool.clone(),
        recipient: recipient.clone(),
        version: version.into(),
        release,
        metadata: part,
        reader,
        expected: vec![],
        next: 0,
    };
    let mut digest = Sha256::new();
    for i in 0..usize::try_from(stream.metadata.byte_length)?.div_ceil(CHUNK_BYTES) {
        let bytes = stream.bytes(i).await?;
        digest.update(&bytes);
        stream.expected.push(Sha256::digest(bytes).into());
    }
    ensure!(
        format!("{:x}", digest.finalize()) == stream.metadata.sha256,
        "component integrity mismatch"
    );
    #[cfg(test)]
    release_tests::pause("stream").await;
    if !stream.release.admit(pool).await? {
        return Ok(None);
    }
    Ok(Some(stream))
}

pub async fn read_chunk(
    pool: &PgPool,
    recipient: &Recipient,
    version: &str,
    part: &str,
    index: i64,
) -> Result<Vec<u8>> {
    let mut reader = stream(pool, recipient, version, part)
        .await?
        .ok_or(AccessError::NotFound)?;
    reader.next = usize::try_from(index)?;
    ensure!(reader.next < reader.expected.len(), "invalid chunk index");
    reader
        .next_chunk()
        .await?
        .context("missing component chunk")
}

#[cfg(test)]
pub(crate) mod release_tests;
