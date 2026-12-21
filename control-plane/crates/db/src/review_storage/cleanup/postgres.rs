//! Selection is advisory. Before a mark, lock the publication frontier and
//! re-read the lease, the active route, acceptance, pins and maintenance state.
//! No PostgreSQL transaction is held across file I/O or body transfer.
use super::now;
use crate::review_storage::{bodies, candidates::Manifest};
use crate::{
    evidence_spool::sha256_hex,
    review_storage::{self as storage, StorageError},
    session_store::{authority::native, Store},
};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::{collections::BTreeSet, path::PathBuf, sync::Arc};

pub(crate) struct Agenda {
    pub window: Option<(String, i64)>,
    pub candidates: Vec<String>,
}

pub(crate) async fn due(store: &Store, time: i64, limit: i64) -> Result<Agenda> {
    native::require_confirmed(store)?;
    let (window,deadline,candidates):(Option<String>,Option<i64>,Vec<String>)=tokio::time::timeout(storage::REMOTE_DEADLINE,
        sqlx::query_as(
        "WITH marked AS (
           SELECT identity,facts FROM public.publication_guards
            WHERE store_id=$1 AND relation='review_storage_cleanup'
         ), jobs AS (
           SELECT 0 AS priority,identity AS candidate_id,(facts->>'retry_after_ms')::bigint AS retry,
                  (facts->>'marked_at_ms')::bigint AS stamp
             FROM marked WHERE facts->>'state'='deleting'
           UNION ALL
           SELECT 1,c.candidate_id,c.gc_retry_after_ms,c.lease_until_ms
             FROM public.publication_candidates c
            WHERE c.store_id=$1 AND c.state IN ('reserved','prepared','discarded')
              AND c.lease_until_ms<=$2 AND NOT EXISTS(SELECT 1 FROM marked WHERE identity=c.candidate_id)
         )
         , active AS (
           SELECT identity,(facts->>'deadline_ms')::bigint AS deadline FROM public.publication_guards
            WHERE store_id=$1 AND relation='review_storage_backup_windows'
              AND facts->>'state' IN ('backup_freezing','capturing','verifying')
         )
         SELECT (SELECT identity FROM active), (SELECT deadline FROM active),
          ARRAY(SELECT candidate_id FROM jobs WHERE retry<=$2 ORDER BY priority,retry,stamp,candidate_id LIMIT $3)
         FROM public.session_stores s JOIN public.execution_frontiers f USING(store_id)
          WHERE s.store_id=$1 AND s.import_sha256=$4 AND f.applied_seq>=$5
            AND current_setting('synchronous_commit')='on'
            AND NOT EXISTS(SELECT 1 FROM marked WHERE facts->>'state'='deleting' AND
                 (facts->>'retry_after_ms' IS NULL OR facts->>'marked_at_ms' IS NULL))")
        .bind(&store.id).bind(time).bind(limit).bind(&store.digest)
        .bind(store.execution_confirmed()).fetch_one(&store.pg))
        .await.map_err(|_|StorageError::Unavailable)??;
    let window = match (window,deadline) {
        (Some(id),Some(deadline)) => Some((id,deadline)),
        (None,None) => None,
        _ => anyhow::bail!("missing_lifecycle_deadline"),
    };
    Ok(Agenda { window, candidates })
}

async fn held(tx: &mut native::Tx, id: &str) -> Result<bool> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM public.publication_acceptances WHERE store_id=$1 AND candidate_id=$2)
         OR EXISTS(SELECT 1 FROM public.publication_guards WHERE store_id=$1 AND
             (relation='review_source_quarantine'
              OR (relation='review_storage_backup_windows' AND facts->>'state' IN ('backup_freezing','capturing','verifying'))
              OR (relation='review_storage_reader_pins' AND facts->>'candidate_id'=$2 AND (facts->>'expires_at_ms')::bigint>$3)))")
        .bind(&tx.id).bind(id).bind(now()).fetch_one(&mut *tx.pg).await?)
}

async fn current(tx: &mut native::Tx, id: &str) -> Result<Option<Value>> {
    let facts: Option<String> = sqlx::query_scalar(
        "SELECT facts::text FROM public.publication_guards
        WHERE store_id=$1 AND relation='review_storage_cleanup' AND identity=$2 FOR UPDATE",
    )
    .bind(&tx.id)
    .bind(id)
    .fetch_optional(&mut *tx.pg)
    .await?;
    let Some(raw) = facts else { return Ok(None) };
    let row: Value = serde_json::from_str(&raw)?;
    ensure!(
        row["candidate_id"] == id
            && matches!(row["state"].as_str(), Some("deleting" | "deleted"))
            && row["retry_after_ms"].is_i64()
            && row["marked_at_ms"].is_i64(),
        StorageError::Integrity
    );
    Ok(Some(row))
}

async fn active(tx: &mut native::Tx, run: &str) -> Result<()> {
    let routed:bool=sqlx::query_scalar(
       "SELECT EXISTS(SELECT 1 FROM public.publication_guards WHERE store_id=$1 AND relation='review_storage_routes'
        AND identity=$2 AND facts->>'run_id'=$2 AND facts->>'state'='active')")
       .bind(&tx.id).bind(run).fetch_one(&mut *tx.pg).await?;
    ensure!(routed, StorageError::RouteChanged);
    Ok(())
}

pub(crate) async fn mark(store: &Arc<Store>, id: &str) -> Result<bool> {
    let mut tx = native::maintenance(store).await?;
    if let Some(row) = current(&mut tx, id).await? {
        return Ok(row["state"] == "deleting");
    }
    if held(&mut tx, id).await? {
        return Ok(false);
    }
    let row:Option<(String,String,String)> = sqlx::query_as(
        "UPDATE public.publication_candidates SET state='discarded',gc_retry_after_ms=9223372036854775807
         WHERE store_id=$1 AND candidate_id=$2 AND state IN ('reserved','prepared','discarded') AND lease_until_ms<=$3
         RETURNING run_id,manifest_json,manifest_hash")
       .bind(&tx.id).bind(id).bind(now()).fetch_optional(&mut *tx.pg).await?;
    let Some((run, raw, hash)) = row else {
        return Ok(false);
    };
    let manifest: Manifest = serde_json::from_str(&raw)?;
    ensure!(
        sha256_hex(raw.as_bytes()) == hash && manifest.run_id == run,
        StorageError::Integrity
    );
    active(&mut tx, &run).await?;
    let row = json!({"candidate_id":id,"state":"deleting","marked_at_ms":now(),"retry_after_ms":0,
        "displaced_manifest_json":null,"local_successor_id":null});
    mark_objects(&mut tx, &row, &manifest).await?;
    save(tx, row).await?;
    Ok(true)
}

type ObjectKey = (String, String);

fn references(manifest: &Manifest) -> impl Iterator<Item = &bodies::BodyRef> {
    manifest
        .outputs
        .values()
        .chain(manifest.decisions.values().map(|d| &d.body))
}

async fn mark_objects(tx: &mut native::Tx, row: &Value, manifest: &Manifest) -> Result<()> {
    let id = row["candidate_id"].as_str().context("missing_cleanup_id")?;
    // Every current successor is a PostgreSQL consumer. A displaced
    // producer can never authorize collection of a live shared object.
    ensure!(row["local_successor_id"].is_null(), StorageError::Integrity);
    let mut seen = BTreeSet::new();
    for body in references(manifest) {
        let key = (&body.access_scope_id, &body.sha256);
        if !seen.insert(key) {
            continue;
        }
        // Keep the canonical tuple spelling used by the guard inventory.
        let identity = serde_json::to_string(&key)?;
        sqlx::query(
         "INSERT INTO public.publication_guards(store_id,relation,identity,facts)
          SELECT $1,'review_storage_cleanup_objects',$2,
             jsonb_build_object('access_scope_id',$3::text,'sha256',$4::text,'candidate_id',$5::text,'state','deleting')
          WHERE NOT EXISTS(
             SELECT 1 FROM public.publication_candidate_objects o WHERE o.store_id=$1
              AND o.access_scope_id=$3 AND o.sha256=$4 AND o.candidate_id<>$5
              AND NOT EXISTS (SELECT 1 FROM public.publication_guards g WHERE g.store_id=$1
                  AND g.relation='review_storage_cleanup' AND g.identity=o.candidate_id))
          ON CONFLICT(store_id,relation,identity) DO NOTHING")
          .bind(&tx.id).bind(identity).bind(key.0).bind(key.1).bind(id)
          .execute(&mut *tx.pg).await?;
    }
    Ok(())
}

async fn marked(tx: &mut native::Tx, id: &str) -> Result<Vec<ObjectKey>> {
    Ok(sqlx::query_as(
       "SELECT facts->>'access_scope_id',facts->>'sha256' FROM public.publication_guards
        WHERE store_id=$1 AND relation='review_storage_cleanup_objects' AND facts->>'candidate_id'=$2
          AND facts->>'state'='deleting' ORDER BY identity")
       .bind(&tx.id).bind(id).fetch_all(&mut *tx.pg).await?)
}

async fn save(mut tx: native::Tx, row: Value) -> Result<()> {
    let id = row["candidate_id"].as_str().context("missing_cleanup_id")?;
    sqlx::query(
        "INSERT INTO public.publication_guards(store_id,relation,identity,facts)
         VALUES($1,'review_storage_cleanup',$2,$3::text::jsonb)
         ON CONFLICT(store_id,relation,identity) DO UPDATE SET facts=EXCLUDED.facts",
    )
    .bind(&tx.id)
    .bind(id)
    .bind(serde_json::to_string(&row)?)
    .execute(&mut *tx.pg)
    .await?;
    tx.commit(None).await
}

pub(crate) async fn defer(store: &Arc<Store>, id: &str, retry: i64) -> Result<()> {
    let mut tx = native::maintenance(store).await?;
    let row = current(&mut tx, id).await?;
    if row.as_ref().is_some_and(|r| r["state"] == "deleted") {
        return Ok(());
    }
    let updates=sqlx::query(
        "UPDATE public.publication_candidates SET gc_retry_after_ms=$3 WHERE store_id=$1 AND candidate_id=$2
         AND state IN ('discarded','reserved','prepared') AND lease_until_ms<=$4")
       .bind(&tx.id).bind(id).bind(retry).bind(now()).execute(&mut *tx.pg).await?;
    if let Some(mut row) = row {
        row["retry_after_ms"] = json!(retry);
        return save(tx, row).await;
    }
    if updates.rows_affected() != 0 {
        tx.commit(None).await?;
    }
    Ok(())
}

struct Job {
    stamp: i64,
    raw: String,
    paths: Vec<PathBuf>,
    keys: Vec<ObjectKey>,
    postgres: bool,
}

async fn prepare(store: &Arc<Store>, id: &str) -> Result<Option<Job>> {
    let mut tx = native::maintenance(store).await?;
    let Some(row) = current(&mut tx, id).await? else {
        return Ok(None);
    };
    if row["state"] == "deleted" {
        return Ok(None);
    }
    ensure!(!held(&mut tx, id).await?, "review_storage_lifecycle_busy");
    let stored: Option<(String, String, String, String)> = sqlx::query_as(
        "SELECT run_id,state,manifest_json,manifest_hash FROM public.publication_candidates
          WHERE store_id=$1 AND candidate_id=$2 FOR UPDATE",
    )
    .bind(&tx.id)
    .bind(id)
    .fetch_optional(&mut *tx.pg)
    .await?;
    let displaced = row["displaced_manifest_json"].as_str();
    let (run, raw) = match (stored, displaced) {
        (Some((run, status, raw, hash)), None)
            if status == "discarded" && sha256_hex(raw.as_bytes()) == hash =>
        {
            (Some(run), raw)
        }
        (None, Some(text)) => (None, text.to_owned()),
        _ => anyhow::bail!(StorageError::Integrity),
    };
    let manifest: Manifest = serde_json::from_str(&raw)?;
    ensure!(
        run.is_none_or(|key| key == manifest.run_id),
        StorageError::Integrity
    );
    active(&mut tx, &manifest.run_id).await?;
    if displaced.is_some() {
        mark_objects(&mut tx, &row, &manifest).await?;
    }
    let keys = marked(&mut tx, id).await?;
    let mut expected: BTreeSet<_> = keys.iter().cloned().collect();
    let mut paths = Vec::new();
    for body in references(&manifest) {
        if expected.remove(&(body.access_scope_id.clone(), body.sha256.clone())) {
            paths.push(bodies::path(&store.body_root, body)?);
        }
    }
    ensure!(
        expected.is_empty() && paths.len() == keys.len(),
        StorageError::Integrity
    );
    // A cold image containing both a deletion mark and another live
    // consumer must never turn that inconsistency into file loss.
    let shared: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM public.publication_guards g
           JOIN public.publication_candidate_objects o ON o.store_id=g.store_id
             AND o.sha256=g.facts->>'sha256' AND o.access_scope_id=g.facts->>'access_scope_id'
           WHERE g.store_id=$1 AND g.relation='review_storage_cleanup_objects'
             AND g.facts->>'candidate_id'=$2 AND o.candidate_id<>$2
             AND NOT EXISTS(SELECT 1 FROM public.publication_guards x WHERE x.store_id=$1
                  AND x.relation='review_storage_cleanup' AND x.identity=o.candidate_id))",
    )
    .bind(&tx.id)
    .bind(id)
    .fetch_one(&mut *tx.pg)
    .await?;
    ensure!(!shared, StorageError::Integrity);
    let stamp = row["marked_at_ms"]
        .as_i64()
        .context("missing_cleanup_time")?;
    if displaced.is_some() {
        save(tx, row).await?;
    } else {
        tx.rollback().await?;
    }
    Ok(Some(Job {
        stamp,
        raw,
        paths,
        keys,
        postgres: manifest.backend == storage::POSTGRES_BACKEND,
    }))
}

async fn remove_remote(store: &Store, id: &str, raw: &str) -> Result<()> {
    let pg=store.pg.clone();
    storage::bounded(async {
        let mut tx=pg.begin().await?;
        storage::publication::lock_candidate(&mut tx,id).await?;
        // Never unlink the preparation of a different logical owner. Rows
        // may already be absent after a crash between DELETE and the receipt.
        let safe:bool=sqlx::query_scalar(
            "SELECT current_setting('synchronous_commit')='on' AND current_setting('fsync')='on'
              AND NOT EXISTS(SELECT 1 FROM public.review_storage_candidates
                 WHERE candidate_id=$1 AND (manifest_json<>$2 OR manifest_hash<>$3))
              AND NOT EXISTS(SELECT 1 FROM public.publication_candidates WHERE store_id<>$4 AND candidate_id=$1)
              AND NOT EXISTS(SELECT 1 FROM public.publication_acceptances WHERE candidate_id=$1)")
            .bind(id).bind(raw).bind(sha256_hex(raw.as_bytes())).bind(&store.id)
            .fetch_one(&mut *tx).await?;
        if !safe{return Err(sqlx::Error::Protocol("cleanup_identity_changed".into()));}
        for sql in [
            "DELETE FROM public.review_storage_decisions WHERE candidate_id=$1",
            "DELETE FROM public.review_storage_outputs WHERE candidate_id=$1",
            "DELETE FROM public.review_storage_candidates WHERE candidate_id=$1",
        ]{
            sqlx::query(sql).bind(id).execute(&mut *tx).await?;
        }
        tx.commit().await
    }).await?;
    Ok(())
}

pub(crate) async fn finish(store: &Arc<Store>, id: &str) -> Result<()> {
    uuid::Uuid::parse_str(id)?;
    let permit = super::physical_permit()?;
    let gc = super::deletion_permit(&store.body_root).await?;
    let owner = super::lock_at(&store.body_root, &format!("cleanup-{id}"), libc::LOCK_EX).await?;
    let Some(job) = prepare(store, id).await? else {
        return Ok(());
    };
    if job.postgres {
        remove_remote(store, id, &job.raw).await?;
    }
    for path in &job.paths {
        crate::evidence_spool::create_spool_parent_safe(
            store.body_root.parent().ok_or(StorageError::Integrity)?,
            path.parent().ok_or(StorageError::Integrity)?,
        )
        .await?;
    }
    let _ownership = super::remove_files(job.paths, (owner, gc), permit).await?;
    let mut tx = native::maintenance(store).await?;
    let mut row = current(&mut tx, id)
        .await?
        .context("missing_cleanup_receipt")?;
    ensure!(
        row["state"] == "deleting"
            && row["marked_at_ms"] == job.stamp
            && !held(&mut tx, id).await?
            && marked(&mut tx, id).await? == job.keys,
        StorageError::Integrity
    );
    sqlx::query(
        "DELETE FROM public.publication_guards WHERE store_id=$1
             AND relation='review_storage_cleanup_objects' AND facts->>'candidate_id'=$2",
    )
    .bind(&tx.id)
    .bind(id)
    .execute(&mut *tx.pg)
    .await?;
    sqlx::query("UPDATE public.publication_candidates SET gc_retry_after_ms=9223372036854775807
             WHERE store_id=$1 AND candidate_id=$2 AND state='discarded' AND gc_retry_after_ms<>9223372036854775807")
       .bind(&tx.id).bind(id).execute(&mut *tx.pg).await?;
    row["state"] = json!("deleted");
    row["displaced_manifest_json"] = Value::Null;
    row["local_successor_id"] = Value::Null;
    save(tx, row).await
}
