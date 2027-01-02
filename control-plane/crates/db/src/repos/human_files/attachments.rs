use super::*;
use crate::repos::workflow_outputs::proofs;
use crate::write_class::WriteLane;
use crate::writer::{begin_registered_immediate_transaction, class_a_operation};

/// Only an explicit presentation creates a human entry. Its audience is the caller.
pub async fn present_proof(
    pool: &PgPool,
    recipient: &Recipient,
    generation: i64,
    name: &str,
    digest: &str,
    current: impl Fn() -> bool,
) -> Result<String> {
    let run = recipient.run_id();
    let audience = principal(recipient)?;
    let reader = proofs::open(pool, recipient.clone(), generation, name, digest).await?;
    let size = reader.length() as i64;
    let sources = [SourceProvenance::WorkflowOutput {
        source: reader.reference().clone(),
    }];
    let authorization = reader.authorization().clone();
    drop(reader);
    let source_json = serde_json::to_string(&sources)?;
    let fingerprint = sha256_hex(&serde_json::to_vec(&(
        audience,
        &source_json,
        digest,
        size,
    ))?);
    let key = format!("proof-v1:{fingerprint}");
    let op = class_a_operation(
        "human_files.present_proof",
        WriteLane::OperatorCommand,
        &key,
    );
    let mut tx =
        begin_registered_immediate_transaction(pool, op, "human_files.present_proof").await?;
    let active =
        review_source_access::authorize_sources_queued(&mut tx, recipient, &sources).await?;
    ensure!(authorization == active, AccessError::NotFound);
    ensure!(current(), AccessError::NotFound);
    // A retry can reach a second daemon. Serialize only this run and
    // publication key, then look up its immutable version in the same transaction.
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(format!("{run}:{key}"))
        .execute(&mut **tx)
        .await?;
    let previous: Option<String> = sqlx::query_scalar(
        "SELECT version_id FROM human_file_publications
         WHERE run_id=$1 AND publication_key=$2 AND audience_principal=$3 AND request_hash=$4",
    )
    .bind(run.to_string())
    .bind(&key)
    .bind(audience)
    .bind(&fingerprint)
    .fetch_optional(&mut **tx)
    .await?;
    if let Some(id) = previous {
        ensure!(current(), AccessError::NotFound);
        tx.commit().await?;
        return Ok(id);
    }
    let id = uuid::Uuid::new_v4().to_string();
    sqlx::query(
        "INSERT INTO human_file_publications
        (version_id,run_id,publication_key,title,published_at,audience_principal,mime_type,
         sha256,byte_length,sources_json,request_hash)
        VALUES($1,$2,$3,$4,$5,$6,'application/octet-stream',$7,$8,$9,$10)",
    )
    .bind(&id)
    .bind(run.to_string())
    .bind(key)
    .bind(name)
    .bind(chrono::Utc::now().to_rfc3339())
    .bind(audience)
    .bind(digest)
    .bind(size)
    .bind(source_json)
    .bind(fingerprint)
    .execute(&mut **tx)
    .await?;
    sqlx::query(
        "INSERT INTO human_file_components
        (version_id,ordinal,title,mime_type,sha256,byte_length,workflow_generation,workflow_name)
        VALUES($1,0,$2,'application/octet-stream',$3,$4,$5,$6)",
    )
    .bind(&id)
    .bind(name)
    .bind(digest)
    .bind(size)
    .bind(generation)
    .bind(name)
    .execute(&mut **tx)
    .await?;
    ensure!(current(), AccessError::NotFound);
    tx.commit().await?;
    Ok(id)
}
