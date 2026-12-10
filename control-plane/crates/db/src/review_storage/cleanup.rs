//! Durable deletion marks protect against reuse while external work runs.
use super::{bodies, Manifest};
use crate::writer::begin_repository_transaction;
use anyhow::{ensure, Result};
use sqlx::SqlitePool;
fn now() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

/// Pin an accepted candidate before handing bytes to an asynchronous reader.
pub async fn pin_reader(pool: &SqlitePool, candidate: &str) -> Result<String> {
    let mut tx = begin_repository_transaction(pool, "review_storage.reader_pin").await?;
    let available:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM review_storage_candidates c WHERE c.candidate_id=? AND c.state='accepted' AND NOT EXISTS(SELECT 1 FROM review_storage_cleanup x WHERE x.candidate_id=c.candidate_id))").bind(candidate).fetch_one(&mut **tx).await?;
    ensure!(available, "accepted_data_missing");
    let pin = uuid::Uuid::new_v4().to_string();
    sqlx::query("INSERT INTO review_storage_reader_pins VALUES(?,?,?)")
        .bind(&pin)
        .bind(candidate)
        .bind(now() + 60_000)
        .execute(&mut **tx)
        .await?;
    tx.commit().await?;
    Ok(pin)
}
pub async fn renew_reader(pool: &SqlitePool, pin: &str) -> Result<()> {
    let mut tx = begin_repository_transaction(pool, "review_storage.reader_pin").await?;
    let changed = sqlx::query(
        "UPDATE review_storage_reader_pins SET expires_at_ms=? WHERE pin_id=? AND expires_at_ms>?",
    )
    .bind(now() + 60_000)
    .bind(pin)
    .bind(now())
    .execute(&mut **tx)
    .await?
    .rows_affected();
    ensure!(changed == 1, "review_storage_reader_expired");
    tx.commit().await?;
    Ok(())
}
pub async fn release_reader(pool: &SqlitePool, pin: &str) -> Result<()> {
    let mut tx = begin_repository_transaction(pool, "review_storage.reader_pin").await?;
    sqlx::query("DELETE FROM review_storage_reader_pins WHERE pin_id=?")
        .bind(pin)
        .execute(&mut **tx)
        .await?;
    tx.commit().await?;
    Ok(())
}
/// Accepted history is retained indefinitely until an explicit archive policy
/// exists. Only expired, unaccepted preparations can enter the deletion set.
pub async fn mark_candidate(pool: &SqlitePool, candidate: &str) -> Result<bool> {
    let mut tx = begin_repository_transaction(pool, "review_storage.cleanup_mark").await?;
    let existing: Option<String> =
        sqlx::query_scalar("SELECT state FROM review_storage_cleanup WHERE candidate_id=?")
            .bind(candidate)
            .fetch_optional(&mut **tx)
            .await?;
    if let Some(state) = existing {
        tx.commit().await?;
        return Ok(state == "deleting");
    }
    let allowed:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM review_storage_candidates c JOIN review_storage_routes r ON r.run_id=c.run_id WHERE c.candidate_id=? AND c.state IN ('reserved','prepared','discarded') AND c.lease_until_ms<=? AND r.state='active' AND NOT EXISTS(SELECT 1 FROM review_storage_acceptances a WHERE a.candidate_id=c.candidate_id) AND NOT EXISTS(SELECT 1 FROM review_storage_reader_pins p WHERE p.candidate_id=c.candidate_id AND p.expires_at_ms>?) AND NOT EXISTS(SELECT 1 FROM review_storage_backup_windows WHERE state IN ('backup_freezing','capturing','verifying')))")
  .bind(candidate).bind(now()).bind(now()).fetch_one(&mut **tx).await?;
    if allowed {
        let json: String = sqlx::query_scalar(
            "SELECT manifest_json FROM review_storage_candidates WHERE candidate_id=?",
        )
        .bind(candidate)
        .fetch_one(&mut **tx)
        .await?;
        let manifest: Manifest = serde_json::from_str(&json)?;
        let others:Vec<String>=sqlx::query_scalar("SELECT manifest_json FROM review_storage_candidates c WHERE c.candidate_id<>? AND NOT EXISTS(SELECT 1 FROM review_storage_cleanup x WHERE x.candidate_id=c.candidate_id AND x.state IN ('deleting','deleted'))").bind(candidate).fetch_all(&mut **tx).await?;
        for body in manifest
            .outputs
            .values()
            .chain(manifest.decisions.values().map(|d| &d.body))
        {
            let shared = others
                .iter()
                .try_fold(false, |found, json| -> Result<bool> {
                    let m: Manifest = serde_json::from_str(json)?;
                    Ok(found
                        || m.outputs
                            .values()
                            .chain(m.decisions.values().map(|d| &d.body))
                            .any(|b| {
                                b.access_scope_id == body.access_scope_id && b.sha256 == body.sha256
                            }))
                })?;
            if !shared {
                sqlx::query("INSERT INTO review_storage_cleanup_objects VALUES(?,?,?,'deleting') ON CONFLICT DO NOTHING").bind(&body.access_scope_id).bind(&body.sha256).bind(candidate).execute(&mut **tx).await?;
            }
        }
        sqlx::query(
            "INSERT INTO review_storage_cleanup VALUES(?,'deleting',?) ON CONFLICT DO NOTHING",
        )
        .bind(candidate)
        .bind(now())
        .execute(&mut **tx)
        .await?;
        sqlx::query("UPDATE review_storage_candidates SET state='discarded' WHERE candidate_id=?")
            .bind(candidate)
            .execute(&mut **tx)
            .await?;
    }
    tx.commit().await?;
    Ok(allowed)
}
/// External deletion is idempotent and outside DbWriter. Equal bytes in another
/// scope always have another physical pathname and independent protection.
pub async fn finish_candidate(pool: &SqlitePool, candidate: &str) -> Result<()> {
    let row:Option<(String,String)>=sqlx::query_as("SELECT c.manifest_json,x.state FROM review_storage_candidates c JOIN review_storage_cleanup x USING(candidate_id) WHERE candidate_id=?").bind(candidate).fetch_optional(pool).await?;
    let Some((json, state)) = row else {
        return Ok(());
    };
    if state == "deleted" {
        return Ok(());
    }
    let blocked:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM review_storage_backup_windows WHERE state IN ('backup_freezing','capturing','verifying'))").fetch_one(pool).await?;
    ensure!(!blocked, "review_storage_backup_freezing");
    let manifest: Manifest = serde_json::from_str(&json)?;
    if let Some(pg) = super::backend_for(pool).await? {
        super::bounded(
            sqlx::query("DELETE FROM review_storage_decisions WHERE candidate_id=$1")
                .bind(candidate)
                .execute(&pg),
        )
        .await?;
        super::bounded(
            sqlx::query("DELETE FROM review_storage_outputs WHERE candidate_id=$1")
                .bind(candidate)
                .execute(&pg),
        )
        .await?;
        super::bounded(
            sqlx::query("DELETE FROM review_storage_candidates WHERE candidate_id=$1")
                .bind(candidate)
                .execute(&pg),
        )
        .await?;
    } else if manifest.backend == super::POSTGRES_BACKEND {
        anyhow::bail!("storage_unavailable")
    }
    let root = bodies::root_for_conn(&mut *pool.acquire().await?).await?;
    for body in manifest
        .outputs
        .values()
        .chain(manifest.decisions.values().map(|d| &d.body))
    {
        let marked:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM review_storage_cleanup_objects WHERE access_scope_id=? AND sha256=? AND candidate_id=?)").bind(&body.access_scope_id).bind(&body.sha256).bind(candidate).fetch_one(pool).await?;
        if marked {
            let path = bodies::path(&root, body)?;
            match tokio::fs::remove_file(&path).await {
                Ok(()) => {
                    if let Some(parent) = path.parent() {
                        tokio::fs::File::open(parent).await?.sync_all().await?;
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(e.into()),
            }
        }
    }
    let mut tx = begin_repository_transaction(pool, "review_storage.cleanup_finish").await?;
    sqlx::query("DELETE FROM review_storage_cleanup_objects WHERE candidate_id=?")
        .bind(candidate)
        .execute(&mut **tx)
        .await?;
    sqlx::query("UPDATE review_storage_cleanup SET state='deleted' WHERE candidate_id=? AND state='deleting'").bind(candidate).execute(&mut **tx).await?;
    tx.commit().await?;
    Ok(())
}
