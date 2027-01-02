//! Binary workflow proofs. The wire value is a small canonical descriptor.
//! The object store is private. A digest alone never confers read authority.
use super::{check_base, object_root, submissions, CommitOutputs, OutputError};
use crate::evidence_spool::{create_spool_parent_safe, sha256_hex};
use crate::repos::review_source_access::{self as access, Recipient};
use crate::write_class::WriteLane;
use crate::writer::{begin_registered_immediate_transaction, class_a_operation};
use anyhow::{ensure, Result};
use domain::{ids::RunId, review_context::SourceReference};
use futures_util::{Stream, StreamExt};
use sha2::{Digest, Sha256};
use sqlx::{PgConnection, PgPool};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use tokio::fs::{self, File};
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};

const PREFIX: &str = "chainworks://proofs/";
const CHUNK: usize = 128 * 1024;
pub const MAX_BYTES: u64 = 256 * 1024 * 1024;

#[derive(Debug, Clone, serde::Serialize, PartialEq)]
pub struct Proof {
    pub sha256: String,
    pub byte_length: u64,
}

impl Proof {
    pub fn descriptor(&self) -> String {
        format!("{PREFIX}v1/{}/{}", self.sha256, self.byte_length)
    }

    fn check(&self, name: &str) -> Result<()> {
        ensure!(
            (1..=MAX_BYTES).contains(&self.byte_length)
                && self.sha256.len() == 64
                && self
                    .sha256
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
                && (1..=256).contains(&name.len())
                && name != "."
                && name != ".."
                && name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b)),
            OutputError::InvalidRequest
        );
        Ok(())
    }
}

pub fn descriptor(name: &str, value: &str) -> Result<Option<Proof>> {
    if !value.starts_with(PREFIX) {
        return Ok(None);
    }
    let (digest, length) = value
        .strip_prefix("chainworks://proofs/v1/")
        .and_then(|s| s.split_once('/'))
        .ok_or(OutputError::InvalidRequest)?;
    let proof = Proof {
        sha256: digest.to_owned(),
        byte_length: length.parse().map_err(|_| OutputError::InvalidRequest)?,
    };
    proof.check(name)?;
    ensure!(proof.descriptor() == value, OutputError::InvalidRequest);
    Ok(Some(proof))
}

pub struct Upload<'a> {
    pub run_id: RunId,
    pub stage: &'a str,
    pub execution: &'a str,
    pub base: i64,
    pub name: &'a str,
    pub proof: Proof,
}

async fn staged(
    conn: &mut PgConnection,
    req: &CommitOutputs<'_>,
    name: &str,
    proof: &Proof,
) -> Result<bool> {
    let entry: Option<(String, i64)> = sqlx::query_as(
        "SELECT sha256,byte_length FROM workflow_output_proofs
         WHERE run_id=$1 AND stage_execution_id=$2 AND agent_execution_id=$3 AND base_generation=$4 AND name=$5"
    ).bind(req.run_id.to_string()).bind(req.stage_execution_id)
        .bind(req.agent_execution_id.ok_or(OutputError::Scope)?)
        .bind(req.expected_generation).bind(name).fetch_optional(conn).await?;
    if let Some((digest, size)) = entry {
        ensure!(
            digest == proof.sha256 && size == proof.byte_length as i64,
            OutputError::IdempotencyConflict
        );
        return Ok(true);
    }
    Ok(false)
}

async fn admission(
    conn: &mut PgConnection,
    req: &CommitOutputs<'_>,
    upload: &Upload<'_>,
) -> Result<bool> {
    access::require_source_production(conn).await?;
    if staged(conn, req, upload.name, &upload.proof).await? {
        return Ok(true);
    }
    let task = submissions::active_task(conn, req).await?;
    ensure!(
        task.allowed_outputs()?.contains(upload.name),
        OutputError::Undeclared
    );
    let inputs = task.task_inputs.iter().map(String::as_str).collect();
    check_base(conn, req, &inputs).await?;
    Ok(false)
}

async fn root(conn: &mut PgConnection) -> Result<PathBuf> {
    Ok(object_root(conn)
        .await?
        .ok_or(OutputError::InvalidRequest)?
        .join("proofs"))
}

/// No writer lease or database connection is retained while waiting on a client.
/// A short final transaction fences the execution and rechecks the live caller.
pub async fn upload<B: AsRef<[u8]>, E>(
    pool: &PgPool,
    upload: &Upload<'_>,
    stream: impl Stream<Item = Result<B, E>>,
    current: impl Fn() -> bool,
) -> Result<String> {
    let Upload {
        run_id,
        stage,
        execution,
        base,
        name,
        proof,
    } = upload;
    proof.check(name)?;
    ensure!(*base >= 0 && current(), OutputError::Scope);
    let value = proof.descriptor();
    let outputs = BTreeMap::from([(name.to_string(), value.clone())]);
    let key = format!("{run_id}/{stage}/{execution}/{base}/{name}");
    let req = CommitOutputs {
        run_id: *run_id,
        stage_execution_id: stage,
        agent_execution_id: Some(execution),
        expected_generation: *base,
        idempotency_key: &key,
        inputs: &[],
        outputs: &outputs,
    };
    let dir = {
        let mut conn = pool.acquire().await?;
        admission(&mut conn, &req, upload).await?;
        root(&mut conn).await?
    };
    let parent = dir.parent().ok_or(OutputError::Corrupt)?;
    let ancestor = parent.parent().ok_or(OutputError::Corrupt)?;
    create_spool_parent_safe(ancestor, &dir).await?;
    let (file, temp) = tempfile::NamedTempFile::new_in(&dir)?.into_parts();
    let mut file = File::from_std(file);
    let mut digest = Sha256::new();
    let mut written = 0u64;
    futures_util::pin_mut!(stream);
    while let Some(frame) = stream.next().await {
        let frame = frame.map_err(|_| OutputError::InvalidRequest)?;
        for bytes in frame.as_ref().chunks(CHUNK) {
            written += bytes.len() as u64;
            ensure!(written <= proof.byte_length, OutputError::InvalidRequest);
            digest.update(bytes);
            file.write_all(bytes).await?;
        }
    }
    ensure!(
        written == proof.byte_length && format!("{:x}", digest.finalize()) == proof.sha256,
        OutputError::InvalidRequest
    );
    file.flush().await?;
    file.sync_all().await?;
    drop(file);
    ensure!(current(), OutputError::Scope);
    match fs::hard_link(&temp, dir.join(&proof.sha256)).await {
        Ok(()) => (),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            verified(&dir, proof).await?;
        }
        Err(e) => return Err(e.into()),
    }
    drop(temp);
    for path in [dir.as_path(), parent, ancestor] {
        File::open(path).await?.sync_all().await?;
    }
    let op = class_a_operation(
        "workflow_outputs.stage_proof",
        WriteLane::OperatorCommand,
        &key,
    );
    let mut tx =
        begin_registered_immediate_transaction(pool, op, "workflow_outputs.stage_proof").await?;
    let replay = admission(&mut tx, &req, upload).await?;
    if !replay {
        sqlx::query("INSERT INTO workflow_output_proofs
            (run_id,stage_execution_id,agent_execution_id,base_generation,name,sha256,byte_length,created_at)
            VALUES ($1,$2,$3,$4,$5,$6,$7,$8)")
            .bind(run_id.to_string()).bind(*stage).bind(*execution).bind(base).bind(*name)
            .bind(&proof.sha256).bind(proof.byte_length as i64).bind(chrono::Utc::now().to_rfc3339())
            .execute(&mut **tx).await?;
    }
    ensure!(current(), OutputError::Scope);
    tx.commit().await?;
    if replay {
        super::publication::staged_proof(pool, upload).await?;
        ensure!(current(), OutputError::Scope);
    }
    Ok(value)
}

/// Called only after both source and replacement claims have been verified.
/// Reuse immutable bytes by identity. Preparation verifies them before acceptance.
pub(super) async fn recover_tx(
    conn: &mut PgConnection,
    req: &CommitOutputs<'_>,
    source: &str,
    hashes: &str,
) -> Result<()> {
    let rows: Vec<(String, String, i64)> = sqlx::query_as(
        "SELECT name,sha256,byte_length FROM workflow_output_proofs
         WHERE run_id=$1 AND stage_execution_id=$2 AND agent_execution_id=$3
           AND base_generation=$4 AND accepted_generation IS NULL",
    )
    .bind(req.run_id.to_string())
    .bind(req.stage_execution_id)
    .bind(source)
    .bind(req.expected_generation)
    .fetch_all(&mut *conn)
    .await?;
    if rows.is_empty() {
        return Ok(());
    }
    let submitted: BTreeMap<String, String> = serde_json::from_str(hashes)?;
    for (name, sha256, size) in rows {
        let proof = Proof {
            sha256,
            byte_length: size as u64,
        };
        proof.check(&name)?;
        if submitted.get(&name) != Some(&sha256_hex(proof.descriptor().as_bytes()))
            || staged(conn, req, &name, &proof).await?
        {
            continue;
        }
        sqlx::query("INSERT INTO workflow_output_proofs
                     (run_id,stage_execution_id,agent_execution_id,base_generation,name,sha256,byte_length,created_at)
                     VALUES ($1,$2,$3,$4,$5,$6,$7,$8)")
            .bind(req.run_id.to_string()).bind(req.stage_execution_id).bind(req.agent_execution_id)
            .bind(req.expected_generation).bind(name).bind(proof.sha256).bind(size)
            .bind(chrono::Utc::now().to_rfc3339()).execute(&mut *conn).await?;
    }
    Ok(())
}

pub(super) fn require_preparation(req: &CommitOutputs<'_>) -> Result<()> {
    ensure!(
        !req.outputs.values().any(|v| v.starts_with(PREFIX)),
        OutputError::InvalidRequest
    );
    Ok(())
}

pub(super) async fn validate(
    conn: &mut PgConnection,
    req: &CommitOutputs<'_>,
    verify: bool,
) -> Result<()> {
    for (name, value) in req.outputs {
        if let Some(proof) = descriptor(name, value)? {
            ensure!(staged(conn, req, name, &proof).await?, OutputError::Scope);
            if verify {
                verified(&root(conn).await?, &proof).await?;
            }
        }
    }
    Ok(())
}

pub(super) async fn accept_tx(
    conn: &mut PgConnection,
    req: &CommitOutputs<'_>,
    generation: i64,
) -> Result<()> {
    for (name, value) in req.outputs {
        if let Some(proof) = descriptor(name, value)? {
            let result = sqlx::query("UPDATE workflow_output_proofs SET accepted_generation=$1
                WHERE run_id=$2 AND stage_execution_id=$3 AND agent_execution_id=$4 AND base_generation=$5
                  AND name=$6 AND sha256=$7 AND byte_length=$8 AND accepted_generation IS NULL")
                .bind(generation).bind(req.run_id.to_string()).bind(req.stage_execution_id)
                .bind(req.agent_execution_id).bind(req.expected_generation).bind(name)
                .bind(proof.sha256).bind(proof.byte_length as i64).execute(&mut *conn).await?;
            ensure!(result.rows_affected() == 1, OutputError::Scope);
        }
    }
    Ok(())
}

/// The human publication reader constructs its own verified chunk manifest.
pub(in crate::repos) async fn accepted_file(
    pool: &PgPool,
    run: RunId,
    generation: i64,
    name: &str,
    proof: &Proof,
) -> Result<File> {
    proof.check(name)?;
    let linked: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM workflow_output_proofs WHERE run_id=$1
         AND accepted_generation=$2 AND name=$3 AND sha256=$4 AND byte_length=$5)",
    )
    .bind(run.to_string())
    .bind(generation)
    .bind(name)
    .bind(&proof.sha256)
    .bind(proof.byte_length as i64)
    .fetch_one(pool)
    .await?;
    ensure!(linked, OutputError::NotFound);
    super::publication::proof(pool, run, name, generation, &proof.sha256, proof.byte_length as i64).await?;
    let dir = root(&mut *pool.acquire().await?).await?;
    checked_file(&dir, proof).await
}

async fn checked_file(dir: &Path, proof: &Proof) -> Result<File> {
    ensure!(
        fs::symlink_metadata(dir.parent().ok_or(OutputError::Corrupt)?)
            .await?
            .is_dir()
            && fs::symlink_metadata(dir).await?.is_dir(),
        OutputError::Corrupt
    );
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    let file = options.open(dir.join(&proof.sha256)).await?;
    let meta = file.metadata().await?;
    ensure!(
        meta.is_file() && meta.len() == proof.byte_length,
        OutputError::Corrupt
    );
    Ok(file)
}

// Check the whole digest before releasing a single byte. Keep only a per-chunk
// digest vector (at most 64 KiB), then check again against that manifest on I/O.
pub(super) async fn verified(dir: &Path, proof: &Proof) -> Result<(File, Vec<[u8; 32]>)> {
    let mut file = checked_file(dir, proof).await?;
    let mut remaining = proof.byte_length as usize;
    let mut buf = vec![0; CHUNK];
    let mut hashes = Vec::new();
    let mut hash = Sha256::new();
    while remaining > 0 {
        let part = &mut buf[..remaining.min(CHUNK)];
        file.read_exact(part).await?;
        hashes.push(Sha256::digest(&*part).into());
        hash.update(&*part);
        remaining -= part.len();
    }
    ensure!(
        format!("{:x}", hash.finalize()) == proof.sha256,
        OutputError::Corrupt
    );
    file.rewind().await?;
    Ok((file, hashes))
}

pub struct Reader {
    pool: PgPool,
    recipient: Recipient,
    source: SourceReference,
    authorization: access::AuthorizationReceipt,
    file: File,
    hashes: std::vec::IntoIter<[u8; 32]>,
    remaining: usize,
}

impl Reader {
    pub(in crate::repos) fn reference(&self) -> &SourceReference {
        &self.source
    }

    pub(in crate::repos) fn authorization(&self) -> &access::AuthorizationReceipt {
        &self.authorization
    }

    pub fn length(&self) -> usize {
        self.remaining
    }

    pub async fn next_chunk(&mut self) -> Result<Option<Vec<u8>>> {
        let Some(expected) = self.hashes.next() else {
            return Ok(None);
        };
        let mut bytes = vec![0; self.remaining.min(CHUNK)];
        self.file.read_exact(&mut bytes).await?;
        ensure!(Sha256::digest(&bytes)[..] == expected, OutputError::Corrupt);
        access::admit_release(
            &self.pool,
            &self.recipient,
            std::slice::from_ref(&self.source),
            Some(&self.authorization),
        )
        .await?;
        self.remaining -= bytes.len();
        Ok(Some(bytes))
    }
}

pub async fn open(
    pool: &PgPool,
    recipient: Recipient,
    generation: i64,
    name: &str,
    digest: &str,
) -> Result<Reader> {
    let run = recipient.run_id();
    let source = access::workflow_reference_at(pool, run, name, generation).await?;
    ensure!(
        source.producing_generation == generation,
        OutputError::NotFound
    );
    let authorization = access::authorize(pool, &recipient, std::slice::from_ref(&source)).await?;
    let size: i64 = sqlx::query_scalar(
        "SELECT byte_length FROM workflow_output_proofs
        WHERE run_id=$1 AND accepted_generation=$2 AND name=$3 AND sha256=$4",
    )
    .bind(run.to_string())
    .bind(generation)
    .bind(name)
    .bind(digest)
    .fetch_optional(pool)
    .await?
    .ok_or(OutputError::NotFound)?;
    let proof = Proof {
        sha256: digest.to_owned(),
        byte_length: size as u64,
    };
    proof.check(name)?;
    ensure!(
        sha256_hex(proof.descriptor().as_bytes()) == source.source_sha256,
        OutputError::Corrupt
    );
    let dir = root(&mut *pool.acquire().await?).await?;
    let (file, hashes) = verified(&dir, &proof).await?;
    super::publication::proof(pool, run, name, generation, digest, size).await?;
    #[cfg(test)]
    crate::repos::human_files::release_tests::pause("proof-open").await;
    access::admit_release(pool, &recipient, std::slice::from_ref(&source), Some(&authorization)).await?;
    Ok(Reader {
        pool: pool.clone(),
        recipient,
        source,
        authorization,
        file,
        hashes: hashes.into_iter(),
        remaining: size as usize,
    })
}

#[cfg(test)]
mod release_tests;
