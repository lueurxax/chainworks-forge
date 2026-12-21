//! Compact snapshots remain inline. Larger captures are immutable JSON byte
//! sequences, pageable even after the underlying run advances. Page callers
//! must reauthorize the capture's complete provenance immediately before release.
use std::collections::BTreeMap;

use anyhow::{ensure, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
use domain::{ids::RunId, review_context::SourceReference};
use serde_json::{json, Value};
use sqlx::{PgConnection, PgPool};

use crate::{
    evidence_spool::sha256_hex, repos::review_source_access::AccessError, write_class::WriteLane,
    writer,
};

pub(super) const INLINE_BYTES: usize = 1024 * 1024;
pub(super) const PAGE_BYTES: usize = 64 * 1024;
const FREEZE: &str = "review_context.freeze_snapshot";

/// Use only on the server-built projection. Provider bytes are never authority.
pub fn snapshot_sources(run: RunId, snapshot: &Value) -> Result<Vec<SourceReference>> {
    let mut sources = BTreeMap::new();
    collect_sources(run, snapshot, &mut sources, INLINE_BYTES)?;
    Ok(sources.into_values().collect())
}
pub(super) fn collect_sources(
    run: RunId,
    snapshot: &Value,
    sources: &mut BTreeMap<(String, i64), SourceReference>,
    bound: usize,
) -> Result<()> {
    let mut pending = vec![snapshot];
    while let Some(value) = pending.pop() {
        match value {
            Value::Object(object) => {
                if ["run_id", "name", "producing_generation", "source_sha256"]
                    .iter()
                    .all(|key| object.contains_key(*key))
                {
                    let source: SourceReference = serde_json::from_value(value.clone())?;
                    source.validate()?;
                    ensure!(source.run_id == run, "foreign review context source");
                    let key = (source.name.clone(), source.producing_generation);
                    if let Some(previous) = sources.insert(key, source.clone()) {
                        ensure!(previous == source, "conflicting review context source");
                    }
                    ensure!(
                        sources.len() <= bound,
                        "review context source count exceeds durable versions"
                    );
                }
                pending.extend(object.values());
            }
            Value::Array(values) => pending.extend(values),
            _ => {}
        }
    }
    Ok(())
}

mod legacy;

#[derive(Clone)]
struct Header {
    size: i64,
    source_hash: String,
    sources: Vec<SourceReference>,
    sealed: bool,
}

// Fixed-width digest fields and explicit lengths bind the lookup to the run,
// canonical JSON, exact source set, byte extent and position. Index substitution
// cannot change the independent commitment created from the original capture.
fn binding(
    run: RunId,
    digest: &str,
    size: i64,
    source_hash: &str,
    page: i64,
    page_hash: &str,
) -> String {
    use sha2::{Digest, Sha256};
    let mut hash = Sha256::new();
    hash.update(b"review_context_page_v1");
    hash.update(run.inner().as_bytes());
    hash.update(digest.as_bytes());
    hash.update(size.to_be_bytes());
    hash.update(source_hash.as_bytes());
    hash.update(page.to_be_bytes());
    hash.update(page_hash.as_bytes());
    format!("{:x}", hash.finalize())
}

async fn insert_commitment(
    conn: &mut PgConnection,
    run: RunId,
    digest: &str,
    page: i64,
    value: &str,
) -> Result<()> {
    sqlx::query("INSERT INTO review_context_snapshot_commitments VALUES($1,$2,$3,$4)")
        .bind(run.to_string())
        .bind(digest)
        .bind(page)
        .bind(value)
        .execute(conn)
        .await?;
    Ok(())
}

pub(super) async fn persist(
    pool: &PgPool,
    run: RunId,
    digest: &str,
    size: usize,
    sources: &[SourceReference],
    reader: &mut tempfile::SpooledTempFile,
) -> Result<()> {
    use std::io::Read;
    let size = i64::try_from(size)?;
    let op = writer::class_a_operation(
        FREEZE,
        WriteLane::CriticalBarrier,
        format!("{run}/{digest}"),
    );
    let mut tx = writer::begin_registered_immediate_transaction(pool, op, FREEZE).await?;
    let encoded = serde_json::to_string(sources)?;
    let source_hash = sha256_hex(encoded.as_bytes());
    let fresh=sqlx::query("WITH proposed AS MATERIALIZED (
    SELECT ($1)::text AS run_id, ($2)::text AS sha256, ($3)::bigint AS size_bytes, ($4)::text AS sources_json, ($5)::text AS sources_sha256
)
INSERT INTO review_context_snapshots (run_id,sha256,size_bytes,sources_json,sources_sha256)
    SELECT excluded.run_id,excluded.sha256,excluded.size_bytes,excluded.sources_json,excluded.sources_sha256 FROM proposed excluded
    WHERE NOT EXISTS (SELECT 1 FROM review_context_snapshots WHERE (review_context_snapshots.run_id=excluded.run_id AND review_context_snapshots.sha256=excluded.sha256))")
        .bind(run.to_string()).bind(digest).bind(size).bind(&encoded).bind(&source_hash).execute(&mut **tx).await?.rows_affected()==1;
    let header = if fresh {
        insert_commitment(
            &mut tx,
            run,
            digest,
            -1,
            &binding(run, digest, size, &source_hash, -1, ""),
        )
        .await?;
        Header {
            size,
            source_hash,
            sources: vec![],
            sealed: true,
        }
    } else {
        let header = load_header(&mut tx, run, digest, true).await?;
        if header.size != size || header.sources != sources {
            return Err(AccessError::IntegrityMismatch.into());
        }
        header
    };
    let mut buf = vec![0; PAGE_BYTES];
    let pages = (size as usize).div_ceil(PAGE_BYTES);
    for index in 0..pages {
        let remain = size as usize - index * PAGE_BYTES;
        let body = &mut buf[..remain.min(PAGE_BYTES)];
        reader.read_exact(body)?;
        let hash = sha256_hex(body);
        let page = index as i64;
        if fresh {
            let inserted=sqlx::query("WITH proposed AS MATERIALIZED (
    SELECT ($1)::text AS run_id, ($2)::text AS sha256, ($3)::bytea AS body
)
INSERT INTO review_context_page_objects (run_id,sha256,body)
    SELECT excluded.run_id,excluded.sha256,excluded.body FROM proposed excluded
    WHERE NOT EXISTS (SELECT 1 FROM review_context_page_objects WHERE (review_context_page_objects.run_id=excluded.run_id AND review_context_page_objects.sha256=excluded.sha256))")
                .bind(run.to_string()).bind(&hash).bind(&*body).execute(&mut **tx).await?.rows_affected();
            if inserted == 0 {
                let matches: bool = sqlx::query_scalar(
                    "SELECT body=$1 FROM review_context_page_objects WHERE run_id=$2 AND sha256=$3",
                )
                .bind(&*body)
                .bind(run.to_string())
                .bind(&hash)
                .fetch_one(&mut **tx)
                .await?;
                if !matches {
                    return Err(AccessError::IntegrityMismatch.into());
                }
            }
            sqlx::query("INSERT INTO review_context_snapshot_pages VALUES($1,$2,$3,$4)")
                .bind(run.to_string())
                .bind(digest)
                .bind(page)
                .bind(&hash)
                .execute(&mut **tx)
                .await?;
            insert_commitment(
                &mut tx,
                run,
                digest,
                page,
                &binding(run, digest, size, &header.source_hash, page, &hash),
            )
            .await?;
        } else {
            let (stored_hash, stored) = checked_page(&mut tx, run, digest, page, &header).await?;
            if stored_hash != hash || stored != body {
                return Err(AccessError::IntegrityMismatch.into());
            }
        }
    }
    let count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM review_context_snapshot_pages WHERE run_id=$1 AND snapshot_sha256=$2",
    )
    .bind(run.to_string())
    .bind(digest)
    .fetch_one(&mut **tx)
    .await?;
    if count != pages as i64 {
        return Err(AccessError::IntegrityMismatch.into());
    }
    tx.commit().await?;
    Ok(())
}

async fn load_header(
    conn: &mut PgConnection,
    run: RunId,
    digest: &str,
    upgrade: bool,
) -> Result<Header> {
    let row:Option<(i64,String,String,Option<String>,bool)>=sqlx::query_as(
        "SELECT s.size_bytes,s.sources_json,s.sources_sha256,c.binding_sha256,u.run_id IS NOT NULL
         FROM review_context_snapshots s LEFT JOIN review_context_snapshot_commitments c ON c.run_id=s.run_id AND c.snapshot_sha256=s.sha256 AND c.page=-1
         LEFT JOIN review_context_unsealed_snapshots u ON u.run_id=s.run_id AND u.sha256=s.sha256 WHERE s.run_id=$1 AND s.sha256=$2")
        .bind(run.to_string()).bind(digest).fetch_optional(&mut *conn).await?;
    let (size, encoded, source_hash, seal, old) = row.ok_or(AccessError::NotFound)?;
    if size <= 0 || sha256_hex(encoded.as_bytes()) != source_hash {
        return Err(AccessError::IntegrityMismatch.into());
    }
    let sources: Vec<SourceReference> =
        serde_json::from_str(&encoded).map_err(|_| AccessError::IntegrityMismatch)?;
    let expected = binding(run, digest, size, &source_hash, -1, "");
    if old && seal.is_none() {
        legacy::verify(conn, run, digest, size, &sources).await?;
        if upgrade {
            insert_commitment(conn, run, digest, -1, &expected).await?;
            for page in 0..(size as usize).div_ceil(PAGE_BYTES) as i64 {
                let hash:String=sqlx::query_scalar("SELECT page_sha256 FROM review_context_snapshot_pages WHERE run_id=$1 AND snapshot_sha256=$2 AND page=$3")
                    .bind(run.to_string()).bind(digest).bind(page).fetch_one(&mut *conn).await?;
                insert_commitment(
                    conn,
                    run,
                    digest,
                    page,
                    &binding(run, digest, size, &source_hash, page, &hash),
                )
                .await?;
            }
            sqlx::query(
                "DELETE FROM review_context_unsealed_snapshots WHERE run_id=$1 AND sha256=$2",
            )
            .bind(run.to_string())
            .bind(digest)
            .execute(conn)
            .await?;
        }
        Ok(Header {
            size,
            source_hash,
            sources,
            sealed: upgrade,
        })
    } else if !old && seal.as_deref() == Some(expected.as_str()) {
        Ok(Header {
            size,
            source_hash,
            sources,
            sealed: true,
        })
    } else {
        Err(AccessError::IntegrityMismatch.into())
    }
}

pub async fn frozen_sources(
    conn: &mut PgConnection,
    run: RunId,
    digest: &str,
) -> Result<Vec<SourceReference>> {
    Ok(load_header(conn, run, digest, false).await?.sources)
}

async fn checked_page(
    conn: &mut PgConnection,
    run: RunId,
    digest: &str,
    page: i64,
    header: &Header,
) -> Result<(String, Vec<u8>)> {
    let offset = page
        .checked_mul(PAGE_BYTES as i64)
        .filter(|n| *n >= 0 && *n < header.size)
        .ok_or(AccessError::NotFound)?;
    let row:Option<(String,Option<Vec<u8>>,Option<String>)>=sqlx::query_as(
        "SELECT p.page_sha256,o.body,c.binding_sha256 FROM review_context_snapshot_pages p
         LEFT JOIN review_context_page_objects o ON p.run_id=o.run_id AND p.page_sha256=o.sha256
         LEFT JOIN review_context_snapshot_commitments c ON c.run_id=p.run_id AND c.snapshot_sha256=p.snapshot_sha256 AND c.page=p.page
         WHERE p.run_id=$1 AND p.snapshot_sha256=$2 AND p.page=$3")
        .bind(run.to_string()).bind(digest).bind(page).fetch_optional(conn).await?;
    let (hash, body, commitment) = row.ok_or(AccessError::IntegrityMismatch)?;
    let body = body.ok_or(AccessError::IntegrityMismatch)?;
    let expected = binding(run, digest, header.size, &header.source_hash, page, &hash);
    if header.sealed && commitment.as_deref() != Some(expected.as_str())
        || body.len() as i64 != (header.size - offset).min(PAGE_BYTES as i64)
        || sha256_hex(&body) != hash
    {
        return Err(AccessError::IntegrityMismatch.into());
    }
    Ok((hash, body))
}

fn response(digest: &str, page: i64, (hash, bytes): (String, Vec<u8>)) -> Value {
    json!({"schema_version":1,"snapshot_sha256":digest,"page":page,"page_sha256":hash,"data_base64":STANDARD.encode(bytes)})
}

pub async fn snapshot_page(
    pool: &PgPool,
    run: RunId,
    digest: &str,
    page: i64,
) -> Result<Value> {
    use sqlx::Connection;
    let mut conn = pool.acquire().await?;
    let mut tx = conn.begin().await?;
    let header = load_header(&mut tx, run, digest, false).await?;
    let part = checked_page(&mut tx, run, digest, page, &header).await?;
    tx.commit().await?;
    Ok(response(digest, page, part))
}

pub async fn admit_page(
    pool: &PgPool,
    run: RunId,
    principal_id: &str,
    digest: &str,
    page: i64,
) -> Result<Value> {
    use crate::repos::review_source_access::{self, Recipient};
    let op_id = "review_context.admit_page";
    let id = uuid::Uuid::new_v4().to_string();
    let op = writer::class_a_operation(op_id, WriteLane::CriticalBarrier, &id);
    let mut tx = writer::begin_registered_immediate_transaction(pool, op, op_id).await?;
    // A corrupted provenance root cannot authorize or even identify a capture.
    let header = load_header(&mut tx, run, digest, true)
        .await
        .map_err(|_| AccessError::NotFound)?;
    let roots = header
        .sources
        .iter()
        .cloned()
        .map(Into::into)
        .collect::<Vec<_>>();
    let recipient = Recipient::Principal {
        run_id: run,
        principal_id: principal_id.into(),
    };
    let receipt = review_source_access::authorize_sources_conn(&mut tx, &recipient, &roots).await?;
    let part = checked_page(&mut tx, run, digest, page, &header).await?;
    sqlx::query("INSERT INTO review_context_page_admissions(admission_id,run_id,snapshot_sha256,page,principal_id,policy_version,admitted_at) VALUES($1,$2,$3,$4,$5,$6,$7)")
        .bind(id).bind(run.to_string()).bind(digest).bind(page).bind(principal_id).bind(receipt.policy_version)
        .bind(chrono::Utc::now().to_rfc3339()).execute(&mut **tx).await?;
    tx.commit().await?;
    Ok(response(digest, page, part))
}
