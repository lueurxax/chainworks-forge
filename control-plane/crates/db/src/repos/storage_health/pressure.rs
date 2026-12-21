//! Class D samples share their existing merge rule and retention bounds.
//! They are derived operational data. No execution cursor is advanced.
use super::{merge_write_pressure_payload, StorageWritePressureSnapshot as Sample};
use crate::{
    review_storage::{bounded, REMOTE_DEADLINE},
    session_store::{authority::native, Store},
    writer::{TELEMETRY_SNAPSHOT_RETAIN_LATEST, TELEMETRY_SNAPSHOT_TTL_HOURS},
};
use anyhow::{ensure, Context, Result};
use chrono::{DateTime, Utc};
use sqlx::Row;

pub(super) async fn insert(store: &Store, sample: &Sample) -> Result<u32> {
    // DbWriter::submit_work_cancellable holds native::writer through this
    // callback. Re-entering its publication barrier would wait on ourselves.
    tokio::time::timeout(REMOTE_DEADLINE, async {
        native::require_confirmed(store)?;
        let mut tx = store.pg.begin().await?;
        store.lock_pg(&mut tx).await?;
        // Serialize the window merge and the per-store retention cut. The
        // next statement observes the preceding writer's committed sample.
        sqlx::query(
            "SELECT pg_advisory_xact_lock(hashtextextended('storage-pressure:'||s.store_id, 0))
             FROM public.session_stores s JOIN public.execution_frontiers f USING(store_id)
             WHERE s.store_id=$1 AND s.import_sha256=$2 AND f.applied_seq>=$3
               AND current_setting('synchronous_commit')='on' FOR SHARE OF s",
        )
        .bind(&store.id)
        .bind(&store.digest)
        .bind(store.execution_confirmed())
        .fetch_one(&mut *tx)
        .await?;
        let from = sample.window_start.to_rfc3339();
        let to = sample.window_end.to_rfc3339();
        let prior: Option<(String, String)> = sqlx::query_as(
            "SELECT id,payload_json FROM public.storage_write_pressure_snapshots
             WHERE store_id=$1 AND window_start=$2 AND window_end=$3 FOR UPDATE",
        )
        .bind(&store.id)
        .bind(&from)
        .bind(&to)
        .fetch_optional(&mut *tx)
        .await?;
        let (id, value) = match prior {
            Some((original, text)) => (
                original,
                merge_write_pressure_payload(
                    serde_json::from_str(&text)?,
                    sample.payload_json.clone(),
                ),
            ),
            None => (sample.id.clone(), sample.payload_json.clone()),
        };
        let payload = serde_json::to_string(&value)?;
        ensure!(
            payload.len() <= 65_536,
            "merged storage write pressure payload exceeds 65536 bytes"
        );
        sqlx::query(
            "INSERT INTO public.storage_write_pressure_snapshots
               (store_id,id,window_start,window_end,payload_json,created_at)
             VALUES($1,$2,$3,$4,$5,$6)
             ON CONFLICT(store_id,window_start,window_end)
             DO UPDATE SET payload_json=excluded.payload_json,created_at=excluded.created_at",
        )
        .bind(&store.id)
        .bind(id)
        .bind(from)
        .bind(to)
        .bind(payload)
        .bind(sample.created_at)
        .execute(&mut *tx)
        .await?;
        let cutoff =
            sample.created_at - chrono::Duration::hours(TELEMETRY_SNAPSHOT_TTL_HOURS as i64);
        let pruned = sqlx::query(
            "DELETE FROM public.storage_write_pressure_snapshots
             WHERE store_id=$1 AND (created_at<$2 OR id IN (
                SELECT id FROM public.storage_write_pressure_snapshots
                WHERE store_id=$1 ORDER BY created_at DESC,id DESC OFFSET $3))",
        )
        .bind(&store.id)
        .bind(cutoff)
        .bind(TELEMETRY_SNAPSHOT_RETAIN_LATEST)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        tx.commit().await?;
        Ok::<_, anyhow::Error>(1 + u32::try_from(pruned)?)
    })
    .await
    .context("write pressure delivery timed out")?
}

pub(super) async fn latest(store: &Store) -> Result<Option<Sample>> {
    // Resolve a concurrent control COMMIT before sampling its frontier. The
    // barrier and query share a deadline. An unknown outcome still fails.
    tokio::time::timeout(REMOTE_DEADLINE, async {
        let _admission = store.publication_read().await;
        native::require_confirmed(store)?;
        let sample = read_latest(store).await?;
        native::require_confirmed(store)?;
        Ok(sample)
    })
    .await
    .context("write pressure read timed out")?
}

async fn read_latest(store: &Store) -> Result<Option<Sample>> {
    let row = bounded(
        sqlx::query(
            "SELECT last.id,last.window_start,last.window_end,last.payload_json,last.created_at
         FROM public.session_stores s JOIN public.execution_frontiers f USING(store_id)
         LEFT JOIN LATERAL (
             SELECT id,window_start,window_end,payload_json,created_at
             FROM public.storage_write_pressure_snapshots WHERE store_id=s.store_id
             ORDER BY created_at DESC,id DESC LIMIT 1
         ) last ON TRUE
         WHERE s.store_id=$1 AND s.import_sha256=$2 AND f.applied_seq>=$3
           AND current_setting('synchronous_commit')='on'",
        )
        .bind(&store.id)
        .bind(&store.digest)
        .bind(store.execution_confirmed())
        .fetch_one(&store.pg),
    )
    .await?;
    let Some(id) = row.try_get::<Option<String>, _>("id")? else {
        return Ok(None);
    };
    Ok(Some(Sample {
        id,
        window_start: row
            .try_get::<String, _>("window_start")?
            .parse::<DateTime<Utc>>()?,
        window_end: row
            .try_get::<String, _>("window_end")?
            .parse::<DateTime<Utc>>()?,
        payload_json: serde_json::from_str(row.try_get("payload_json")?)?,
        created_at: row.try_get("created_at")?,
    }))
}
