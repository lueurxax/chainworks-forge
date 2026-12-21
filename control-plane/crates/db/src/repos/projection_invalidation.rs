use anyhow::Result;
use chrono::Utc;
use sqlx::{Row, PgPool};
use std::fmt;

pub const MAX_INVALIDATION_ROWS: i64 = 50_000;
pub const MAX_INVALIDATION_BYTES: i64 = 64 * 1024 * 1024; // 64 MiB
pub const COALESCE_THRESHOLD_PERCENT: i64 = 80;
const BACKLOG_THROTTLE_MS: i64 = 60_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProjectionInvalidationThrottle {
    pub retry_after_ms: i64,
}

impl ProjectionInvalidationThrottle {
    pub const CODE: &'static str = "projection_invalidation_backlog_exceeded";
}

impl fmt::Display for ProjectionInvalidationThrottle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{};retry_after_ms={}", Self::CODE, self.retry_after_ms)
    }
}

impl std::error::Error for ProjectionInvalidationThrottle {}

pub async fn record_invalidation(
    pool: &PgPool,
    projection_name: &str,
    source_name: &str,
    primary_key: &str,
    kind: &str,
    payload_json: Option<serde_json::Value>,
) -> Result<()> {
    let op_name = match kind {
        "upsert" => "projection.invalidation.upsert",
        "delete" => "projection.invalidation.delete",
        _ => "projection.invalidation.generic",
    };

    let mut tx = crate::writer::begin_repository_transaction(pool, op_name).await?;
    let result = record_invalidation_internal(
        &mut **tx,
        projection_name,
        source_name,
        primary_key,
        kind,
        payload_json,
    )
    .await;

    match result {
        Ok(()) => {
            tx.commit().await?;
            Ok(())
        }
        Err(error)
            if error
                .downcast_ref::<ProjectionInvalidationThrottle>()
                .is_some() =>
        {
            tx.commit().await?;
            Err(error)
        }
        Err(error) => Err(error),
    }
}

pub async fn record_invalidation_internal(
    conn: &mut sqlx::PgConnection,
    projection_name: &str,
    source_name: &str,
    primary_key: &str,
    kind: &str,
    payload_json: Option<serde_json::Value>,
) -> Result<()> {
    let now = Utc::now().timestamp_millis();

    let payload_str = payload_json
        .map(|p| serde_json::to_string(&p))
        .transpose()?;
    let size_bytes = payload_str.as_ref().map(|s| s.len() as i64).unwrap_or(0);

    let existing = sqlx::query(
        "SELECT COUNT(*) as count, SUM(size_bytes)::bigint as total_bytes
         FROM projection_invalidation_log
         WHERE projection_name = $1 AND source_name = $2 AND primary_key = $3 AND is_consumed = 0",
    )
    .bind(projection_name)
    .bind(source_name)
    .bind(primary_key)
    .fetch_one(&mut *conn)
    .await?;
    let existing_count: i64 = existing.get("count");
    let existing_bytes: i64 = existing.get::<Option<i64>, _>("total_bytes").unwrap_or(0);

    // 1. Check current backlog size
    let stats = sqlx::query(
        "SELECT COUNT(*) as count, SUM(size_bytes)::bigint as total_bytes
         FROM projection_invalidation_log 
         WHERE projection_name = $1 AND source_name = $2 AND is_consumed = 0",
    )
    .bind(projection_name)
    .bind(source_name)
    .fetch_one(&mut *conn)
    .await?;

    let count: i64 = stats.get("count");
    let total_bytes: i64 = stats.get::<Option<i64>, _>("total_bytes").unwrap_or(0);
    let final_count = count - existing_count + 1;
    let final_bytes = total_bytes - existing_bytes + size_bytes;

    crate::metrics::record_projection_backlog(
        projection_name,
        source_name,
        count as u64,
        total_bytes as u64,
    );

    // 2. Handle 100% capacity (throttle/freeze)
    if final_count > MAX_INVALIDATION_ROWS || final_bytes > MAX_INVALIDATION_BYTES {
        return Err(throttle(conn, projection_name, source_name, now)
            .await?
            .into());
    }

    // Coalesce only after the final footprint is accepted. That preserves an
    // existing valid invalidation when an oversized replacement is rejected.
    sqlx::query(
        "DELETE FROM projection_invalidation_log
         WHERE projection_name = $1 AND source_name = $2 AND primary_key = $3 AND is_consumed = 0",
    )
    .bind(projection_name)
    .bind(source_name)
    .bind(primary_key)
    .execute(&mut *conn)
    .await?;

    // 3. Handle 80% capacity (coalesce) - P087: same-key rows were coalesced
    // above before the final capacity check.
    if count >= (MAX_INVALIDATION_ROWS * COALESCE_THRESHOLD_PERCENT / 100) {
        crate::metrics::increment_counter("projection_invalidation_coalesce_near_capacity_total");
    }

    // 4. Record new invalidation
    sqlx::query(
        "INSERT INTO projection_invalidation_log 
         (projection_name, source_name, primary_key, invalidation_kind, payload_json, size_bytes, created_at_ms, is_consumed)
         VALUES ($1, $2, $3, $4, $5, $6, $7, 0)"
    )
    .bind(projection_name)
    .bind(source_name)
    .bind(primary_key)
    .bind(kind)
    .bind(payload_str)
    .bind(size_bytes)
    .bind(now)
    .execute(&mut *conn)
    .await?;

    Ok(())
}

async fn throttle(
    conn: &mut sqlx::PgConnection,
    projection_name: &str,
    source_name: &str,
    now: i64,
) -> Result<ProjectionInvalidationThrottle> {
    crate::metrics::increment_counter("projection_invalidation_backlog_exceeded_total");
    sqlx::query(
        "WITH proposed AS MATERIALIZED (
    SELECT ($1)::text AS projection_name, ($2)::text AS source_name, ($3)::bigint AS watermark_ms, (1)::bigint AS is_poisoned, ('projection_invalidation_backlog_exceeded')::text AS last_error, ($4)::bigint AS updated_at_ms, ($5)::bigint AS throttled_until_ms, (NULL)::bigint AS first_healthy_at_ms
), changed AS (
    UPDATE projection_cursors SET is_poisoned = 1, last_error = 'projection_invalidation_backlog_exceeded', throttled_until_ms = excluded.throttled_until_ms, updated_at_ms = excluded.updated_at_ms, first_healthy_at_ms = NULL
    FROM proposed excluded WHERE (projection_cursors.projection_name=excluded.projection_name AND projection_cursors.source_name=excluded.source_name) RETURNING 1
), added AS (
    INSERT INTO projection_cursors (projection_name,source_name,watermark_ms,is_poisoned,last_error,updated_at_ms,throttled_until_ms,first_healthy_at_ms)
    SELECT excluded.projection_name,excluded.source_name,excluded.watermark_ms,excluded.is_poisoned,excluded.last_error,excluded.updated_at_ms,excluded.throttled_until_ms,excluded.first_healthy_at_ms FROM proposed excluded
    WHERE NOT EXISTS (SELECT 1 FROM projection_cursors WHERE (projection_cursors.projection_name=excluded.projection_name AND projection_cursors.source_name=excluded.source_name)) RETURNING 1
)
SELECT * FROM changed UNION ALL SELECT * FROM added"
    )
    .bind(projection_name)
    .bind(source_name)
    .bind(now)
    .bind(now)
    .bind(now + BACKLOG_THROTTLE_MS)
    .execute(&mut *conn)
    .await?;

    Ok(ProjectionInvalidationThrottle {
        retry_after_ms: BACKLOG_THROTTLE_MS,
    })
}

#[cfg(test)]
pub(crate) async fn record_progress_batch(pool: &PgPool, runs: &[String]) -> Result<()> {
    let tx = crate::writer::begin_repository_transaction(pool, "run_progress.publish").await?;
    record_progress_batch_tx(tx, runs).await
}

/// A progress batch replaces the same seven keys as a nonterminal publish.
/// The global runtime row appears once. Check every source's final footprint
/// before deleting anything, so a throttle can commit only its diagnostic.
pub(crate) async fn record_progress_batch_tx(
    mut tx: crate::writer::QueuedTransaction,
    runs: &[String],
) -> Result<()> {
    if runs.is_empty() {
        tx.rollback().await?;
        return Ok(());
    }
    let mut keys = vec![("runtime_health_summary", "runtime", "global")];
    let unique = runs
        .iter()
        .map(String::as_str)
        .collect::<std::collections::BTreeSet<_>>();
    for run in unique {
        keys.extend([
            ("artifact_noise_summary", "artifacts", run),
            ("artifact_index", "artifacts", run),
            ("approval_inbox", "approvals", run),
            ("run_state_projections", "runs", run),
            ("run_summaries", "runs", run),
            ("stage_summaries", "stages", run),
        ]);
    }
    let keys_json = serde_json::to_string(&keys)?;
    let now = Utc::now().timestamp_millis();
    for backlog in progress_backlogs(&mut tx, &keys_json).await? {
        if backlog.exceeds_limit() {
            let error = throttle(&mut tx, &backlog.projection, &backlog.source, now).await?;
            tx.commit().await?;
            return Err(error.into());
        }
    }
    replace_progress_keys(&mut tx, &keys_json, keys.len(), now).await?;
    tx.commit().await?;
    Ok(())
}

/// One payload-free upsert per checkpoint source. Validate the entire set
/// before replacing anything, in the same order as individual invalidations.
/// The caller owns rollback of the checkpoint and persistence of the diagnostic.
pub(super) async fn record_checkpoint_keys_tx(
    conn: &mut sqlx::PgConnection,
    keys: &[(&str, &str, &str)],
) -> Result<Option<(usize, ProjectionInvalidationThrottle)>> {
    let keys_json = serde_json::to_string(keys)?;
    let now = Utc::now().timestamp_millis();
    let stats = progress_backlogs(conn, &keys_json).await?;
    anyhow::ensure!(stats.len() == keys.len(), "checkpoint_source_set_mismatch");
    for (index, &(projection, source, _)) in keys.iter().enumerate() {
        let backlog = stats
            .iter()
            .find(|row| row.projection == projection && row.source == source)
            .ok_or_else(|| anyhow::anyhow!("checkpoint_source_missing"))?;
        if backlog.exceeds_limit() {
            let error = throttle(conn, projection, source, now).await?;
            return Ok(Some((index, error)));
        }
    }
    replace_progress_keys(conn, &keys_json, keys.len(), now).await?;
    Ok(None)
}

#[derive(sqlx::FromRow)]
struct ProgressBacklog {
    projection: String,
    source: String,
    incoming: i64,
    backlog: i64,
    bytes: i64,
    replaced: i64,
    replaced_bytes: i64,
}

impl ProgressBacklog {
    fn exceeds_limit(&self) -> bool {
        crate::metrics::record_projection_backlog(
            &self.projection,
            &self.source,
            self.backlog as u64,
            self.bytes as u64,
        );
        let final_count = self.backlog - self.replaced + self.incoming;
        let final_bytes = self.bytes - self.replaced_bytes;
        if final_count > MAX_INVALIDATION_ROWS || final_bytes > MAX_INVALIDATION_BYTES {
            return true;
        }
        if self.backlog >= MAX_INVALIDATION_ROWS * COALESCE_THRESHOLD_PERCENT / 100 {
            crate::metrics::increment_counter(
                "projection_invalidation_coalesce_near_capacity_total",
            );
        }
        false
    }
}

async fn progress_backlogs(
    conn: &mut sqlx::PgConnection,
    keys_json: &str,
) -> Result<Vec<ProgressBacklog>> {
    Ok(sqlx::query_as(
        "WITH targets(p,s,k) AS MATERIALIZED (
           SELECT forge.field(value,'$[0]'),forge.field(value,'$[1]'),forge.field(value,'$[2]')
           FROM forge.entries($1)
         ), sources AS (
           SELECT p,s,COUNT(*) AS incoming FROM targets GROUP BY p,s
         )
         SELECT a.p AS projection,a.s AS source,a.incoming,COUNT(i.id) AS backlog,COALESCE(SUM(i.size_bytes)::bigint,0) AS bytes,
                COUNT(t.k) AS replaced,
                COALESCE(SUM(CASE WHEN t.k IS NOT NULL THEN i.size_bytes END)::bigint,0) AS replaced_bytes
         FROM sources a LEFT JOIN projection_invalidation_log i
           ON i.projection_name=a.p AND i.source_name=a.s AND i.is_consumed=0
         LEFT JOIN targets t ON t.p=a.p AND t.s=a.s AND t.k=i.primary_key
         GROUP BY a.p,a.s,a.incoming ORDER BY a.p,a.s",
    )
    .bind(keys_json)
    .fetch_all(conn)
    .await?)
}

async fn replace_progress_keys(
    conn: &mut sqlx::PgConnection,
    keys_json: &str,
    key_count: usize,
    now: i64,
) -> Result<()> {
    // A replacement needs a new monotonic id even when the previous row has
    // the same timestamp: an in-flight projection may acknowledge the old id.
    sqlx::query(
        "DELETE FROM projection_invalidation_log
         WHERE is_consumed=0 AND (projection_name,source_name,primary_key) IN (
            SELECT forge.field(value,'$[0]'),forge.field(value,'$[1]'),forge.field(value,'$[2]')
            FROM forge.entries($1)
         )",
    )
    .bind(keys_json)
    .execute(&mut *conn)
    .await?;
    let inserted = sqlx::query(
        "INSERT INTO projection_invalidation_log
            (projection_name,source_name,primary_key,invalidation_kind,payload_json,size_bytes,created_at_ms,is_consumed)
         SELECT forge.field(value,'$[0]'),forge.field(value,'$[1]'),forge.field(value,'$[2]'),
                'upsert',NULL,0,$2,0 FROM forge.entries($1) ORDER BY key"
    ).bind(keys_json).bind(now).execute(conn).await?;
    anyhow::ensure!(
        inserted.rows_affected() == key_count as u64,
        "progress_invalidation_incomplete"
    );
    Ok(())
}

/// Returns the command_journal id so MCP transport can link mcp_command_idempotency.
pub async fn clear_backlog(
    pool: &PgPool,
    projection_name: &str,
    source_name: &str,
    caller_principal_id: Option<&str>,
    caller_principal_class: Option<&str>,
    request_id: Option<&str>,
    mcp_idempotency_key: Option<&str>,
    mcp_idempotency_request_hash: Option<&str>,
    mcp_boundary_row_id: Option<&str>,
) -> Result<String> {
    let now = Utc::now();
    let now_ms = now.timestamp_millis();
    let mut tx =
        crate::writer::begin_repository_transaction(pool, "projection.invalidation.clear").await?;

    let journal_id = uuid::Uuid::new_v4().to_string();
    let payload = serde_json::json!({
        "projection_name": projection_name,
        "source_name": source_name,
    });
    crate::repos::mcp_command_idempotency::claim_pending_for_command_tx(
        &mut tx,
        mcp_idempotency_key,
        "storage.projections.clear_backlog",
        caller_principal_id.unwrap_or_default(),
        mcp_idempotency_request_hash,
        mcp_boundary_row_id,
    )
    .await?;
    crate::repos::command_journal::record_tx(
        &mut tx,
        &journal_id,
        "StorageProjectionsClearBacklog",
        &payload.to_string(),
        None,
        now,
        Some("mcp"),
        caller_principal_id,
        caller_principal_class,
        Some("storage.projections.clear_backlog"),
        request_id,
        None,
        mcp_idempotency_key,
        mcp_boundary_row_id,
    )
    .await?;

    // P087: Clear only unconsumed backlog rows.
    sqlx::query(
        "DELETE FROM projection_invalidation_log WHERE projection_name = $1 AND source_name = $2 AND is_consumed = 0",
    )
    .bind(projection_name)
    .bind(source_name)
    .execute(&mut **tx)
    .await?;

    // Reset first_healthy_at_ms: after clearing backlog, the cursor is no longer
    // poisoned but lag is unknown. The 48-hour freshness window restarts from zero.
    sqlx::query(
        "UPDATE projection_cursors
         SET is_poisoned = 0, last_error = NULL, throttled_until_ms = NULL,
             updated_at_ms = $1, first_healthy_at_ms = NULL
         WHERE projection_name = $2 AND source_name = $3",
    )
    .bind(now_ms)
    .bind(projection_name)
    .bind(source_name)
    .execute(&mut **tx)
    .await?;

    crate::repos::command_journal::complete_entry_tx(&mut tx, &journal_id, Utc::now()).await?;
    tx.commit().await?;
    Ok(journal_id)
}

/// Returns the command_journal id so MCP transport can link mcp_command_idempotency.
pub async fn clear_poison(
    pool: &PgPool,
    projection_name: &str,
    source_name: &str,
    caller_principal_id: Option<&str>,
    caller_principal_class: Option<&str>,
    request_id: Option<&str>,
    mcp_idempotency_key: Option<&str>,
    mcp_idempotency_request_hash: Option<&str>,
    mcp_boundary_row_id: Option<&str>,
) -> Result<String> {
    let now = Utc::now();
    let now_ms = now.timestamp_millis();
    let mut tx =
        crate::writer::begin_repository_transaction(pool, "projection.invalidation.clear_poison")
            .await?;

    let journal_id = uuid::Uuid::new_v4().to_string();
    let payload = serde_json::json!({
        "projection_name": projection_name,
        "source_name": source_name,
    });
    crate::repos::mcp_command_idempotency::claim_pending_for_command_tx(
        &mut tx,
        mcp_idempotency_key,
        "storage.projections.clear_poison",
        caller_principal_id.unwrap_or_default(),
        mcp_idempotency_request_hash,
        mcp_boundary_row_id,
    )
    .await?;
    crate::repos::command_journal::record_tx(
        &mut tx,
        &journal_id,
        "StorageProjectionsClearPoison",
        &payload.to_string(),
        None,
        now,
        Some("mcp"),
        caller_principal_id,
        caller_principal_class,
        Some("storage.projections.clear_poison"),
        request_id,
        None,
        mcp_idempotency_key,
        mcp_boundary_row_id,
    )
    .await?;

    // Reset first_healthy_at_ms: after clearing poison, the cursor recovers but
    // the 48-hour freshness window restarts from zero to prove sustained health.
    sqlx::query(
        "UPDATE projection_cursors
         SET is_poisoned = 0, last_error = NULL, throttled_until_ms = NULL,
             updated_at_ms = $1, first_healthy_at_ms = NULL
         WHERE projection_name = $2 AND source_name = $3",
    )
    .bind(now_ms)
    .bind(projection_name)
    .bind(source_name)
    .execute(&mut **tx)
    .await?;

    crate::repos::command_journal::complete_entry_tx(&mut tx, &journal_id, Utc::now()).await?;
    tx.commit().await?;
    Ok(journal_id)
}

/// P087: Mark invalidation log rows as consumed after successful projection update.
pub async fn mark_consumed_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    projection_name: &str,
    source_name: &str,
    before_ms: i64,
) -> Result<u64> {
    let now_ms = Utc::now().timestamp_millis();
    let result = sqlx::query(
        "UPDATE projection_invalidation_log 
         SET is_consumed = 1, consumed_at_ms = $1
         WHERE projection_name = $2 AND source_name = $3 AND created_at_ms <= $4 AND is_consumed = 0",
    )
    .bind(now_ms)
    .bind(projection_name)
    .bind(source_name)
    .bind(before_ms)
    .execute(&mut **tx)
    .await?;

    Ok(result.rows_affected())
}

/// P087: Mark invalidation log rows for a specific entity as consumed.
pub async fn mark_consumed_entity_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    projection_name: &str,
    source_name: &str,
    primary_key: &str,
    before_ms: i64,
) -> Result<u64> {
    let now_ms = Utc::now().timestamp_millis();
    let result = sqlx::query(
        "UPDATE projection_invalidation_log 
         SET is_consumed = 1, consumed_at_ms = $1
         WHERE projection_name = $2 AND source_name = $3 AND primary_key = $4 AND created_at_ms <= $5 AND is_consumed = 0
           AND NOT EXISTS (SELECT 1 FROM projection_cursors c
               WHERE c.projection_name = projection_invalidation_log.projection_name
                 AND c.source_name = projection_invalidation_log.source_name AND c.is_poisoned = 1)",
    )
    .bind(now_ms)
    .bind(projection_name)
    .bind(source_name)
    .bind(primary_key)
    .bind(before_ms)
    .execute(&mut **tx)
    .await?;

    Ok(result.rows_affected())
}

pub(super) async fn frontier(pool: &PgPool) -> Result<i64> {
    Ok(
        sqlx::query_scalar("SELECT COALESCE(MAX(id), 0) FROM projection_invalidation_log")
            .fetch_one(pool)
            .await?,
    )
}

/// A producer can replace a pending row while a reader is preparing its projection.
/// The autoincrement ID distinguishes two replacements in the same millisecond.
pub(super) async fn acknowledge_frontier_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    projection: &str,
    source: &str,
    entity: Option<&str>,
    frontier: i64,
) -> Result<()> {
    sqlx::query("UPDATE projection_invalidation_log SET is_consumed = 1, consumed_at_ms = $1
                 WHERE projection_name = $2 AND source_name = $3 AND ($4::text IS NULL OR primary_key = $4)
                   AND id <= $5 AND is_consumed = 0 AND NOT EXISTS (
                       SELECT 1 FROM projection_cursors
                       WHERE projection_name = $2 AND source_name = $3 AND is_poisoned = 1)")
        .bind(Utc::now().timestamp_millis()).bind(projection).bind(source).bind(entity).bind(frontier)
        .execute(&mut **tx).await?;
    Ok(())
}

/// P087: Returns (projection_name, source_name) pairs ordered by oldest unconsumed
/// invalidation watermark — oldest first = highest drain priority.
/// Consumers call this when the backlog is at or near capacity to pick which
/// projection/source pair to drain first, satisfying the proposal's requirement that
/// consumers prioritize the oldest source watermark.
pub async fn get_drain_priority_queue(pool: &PgPool) -> Result<Vec<(String, String)>> {
    let rows = sqlx::query(
        "SELECT i.projection_name, i.source_name, MIN(i.created_at_ms) AS oldest_ms
         FROM projection_invalidation_log i
         WHERE i.is_consumed = 0 AND NOT EXISTS (
             SELECT 1 FROM projection_cursors c WHERE c.projection_name = i.projection_name
                 AND c.source_name = i.source_name AND c.is_poisoned = 1)
         GROUP BY i.projection_name, i.source_name
         ORDER BY oldest_ms ASC",
    )
    .fetch_all(pool)
    .await?;

    Ok(rows
        .into_iter()
        .map(|r| {
            (
                r.get::<String, _>("projection_name"),
                r.get::<String, _>("source_name"),
            )
        })
        .collect())
}

/// P087: Freeze a cursor after consumer retry exhaustion.
/// Frozen cursors preserve unconsumed rows and watermark tombstones until an operator
/// calls clear_backlog or clear_poison followed by a successful replay.
pub async fn freeze_cursor_after_retry_exhaustion(
    pool: &PgPool,
    projection_name: &str,
    source_name: &str,
    retry_count: u32,
) -> Result<()> {
    let now = Utc::now().timestamp_millis();
    let mut tx =
        crate::writer::begin_repository_transaction(pool, "projection.invalidation.freeze_cursor")
            .await?;

    sqlx::query(
        "WITH proposed AS MATERIALIZED (
    SELECT ($1)::text AS projection_name, ($2)::text AS source_name, ($3)::bigint AS watermark_ms, (1)::bigint AS is_poisoned, ('projection_invalidation_consumer_retry_exhausted')::text AS last_error, ($4)::bigint AS updated_at_ms, (NULL)::bigint AS first_healthy_at_ms
), changed AS (
    UPDATE projection_cursors SET is_poisoned = 1, last_error = 'projection_invalidation_consumer_retry_exhausted', updated_at_ms = excluded.updated_at_ms, first_healthy_at_ms = NULL
    FROM proposed excluded WHERE (projection_cursors.projection_name=excluded.projection_name AND projection_cursors.source_name=excluded.source_name) RETURNING 1
), added AS (
    INSERT INTO projection_cursors (projection_name,source_name,watermark_ms,is_poisoned,last_error,updated_at_ms,first_healthy_at_ms)
    SELECT excluded.projection_name,excluded.source_name,excluded.watermark_ms,excluded.is_poisoned,excluded.last_error,excluded.updated_at_ms,excluded.first_healthy_at_ms FROM proposed excluded
    WHERE NOT EXISTS (SELECT 1 FROM projection_cursors WHERE (projection_cursors.projection_name=excluded.projection_name AND projection_cursors.source_name=excluded.source_name)) RETURNING 1
)
SELECT * FROM changed UNION ALL SELECT * FROM added",
    )
    .bind(projection_name)
    .bind(source_name)
    .bind(now)
    .bind(now)
    .execute(&mut **tx)
    .await?;

    crate::metrics::increment_counter("projection_cursor_freeze_retry_exhaustion_total");
    tracing::warn!(
        event = "projection_cursor_freeze_retry_exhaustion",
        projection_name = %projection_name,
        source_name = %source_name,
        retry_count = retry_count,
        "Freezing projection cursor after consumer retry exhaustion; operator clear required"
    );

    tx.commit().await?;
    Ok(())
}

pub async fn reap_consumed_log_tx(tx: &mut sqlx::Transaction<'_, sqlx::Postgres>) -> Result<u64> {
    let now_ms = Utc::now().timestamp_millis();
    let cutoff = now_ms - 24 * 60 * 60 * 1000;

    // Retain consumed rows for 24 hours AND until one successful checkpoint:
    // a non-poisoned cursor with watermark_ms >= consumed_at_ms proves the
    // projection has rebuilt past this invalidation.
    let result = sqlx::query(
        "DELETE FROM projection_invalidation_log
         WHERE is_consumed = 1 AND consumed_at_ms < $1
           AND EXISTS (
             SELECT 1 FROM projection_cursors pc
             WHERE pc.projection_name = projection_invalidation_log.projection_name
               AND pc.source_name = projection_invalidation_log.source_name
               AND pc.is_poisoned = 0
               AND pc.watermark_ms >= projection_invalidation_log.consumed_at_ms
           )",
    )
    .bind(cutoff)
    .execute(&mut **tx)
    .await?;

    Ok(result.rows_affected())
}

#[cfg(test)]
mod tests {
    use super::*;

    const CHECKPOINT_KEYS: [(&str, &str, &str); 3] = [
        ("artifact_noise_summary", "artifacts", "run-a"),
        ("runtime_health_summary", "runtime", "global"),
        ("run_state_projections", "runs", "run-a"),
    ];

    #[tokio::test]
    async fn checkpoint_replaces_only_pending_keys_and_preserves_export_frontier() -> Result<()> {
        let pool = crate::pg_fixture::registered("").await?;
        // Model the byte ceiling without allocating a large payload. Replacing
        // both pending run-a rows brings this source exactly to the limit.
        sqlx::query(
            "INSERT INTO projection_invalidation_log
             (projection_name, source_name, primary_key, invalidation_kind,
              size_bytes, created_at_ms, is_consumed) VALUES
             ('run_state_projections','runs','run-a','delete',7,1,0),
             ('run_state_projections','runs','run-a','upsert',5,2,0),
             ('run_state_projections','runs','run-a','upsert',9,3,1),
             ('run_state_projections','runs','run-b','upsert',$1,4,0)",
        )
        .bind(MAX_INVALIDATION_BYTES)
        .execute(&pool)
        .await?;
        let old = frontier(&pool).await?;
        let mut tx =
            crate::writer::begin_repository_transaction(&pool, "run_progress.publish").await?;
        assert!(record_checkpoint_keys_tx(&mut tx, &CHECKPOINT_KEYS)
            .await?
            .is_none());
        acknowledge_frontier_tx(&mut tx, "run_state_projections", "runs", Some("run-a"), old)
            .await?;
        tx.commit().await?;

        let retained: Vec<(String, i64, i64)> = sqlx::query_as(
            "SELECT primary_key, size_bytes, is_consumed FROM projection_invalidation_log
             WHERE id <= $1 ORDER BY id",
        )
        .bind(old)
        .fetch_all(&pool)
        .await?;
        assert_eq!(
            retained,
            vec![
                ("run-a".to_owned(), 9, 1),
                ("run-b".to_owned(), MAX_INVALIDATION_BYTES, 0)
            ]
        );
        let fresh: Vec<(String, String, String)> = sqlx::query_as(
            "SELECT projection_name, source_name, primary_key FROM projection_invalidation_log
             WHERE id > $1 AND is_consumed = 0 AND invalidation_kind = 'upsert'
               AND payload_json IS NULL AND size_bytes = 0 ORDER BY id",
        )
        .bind(old)
        .fetch_all(&pool)
        .await?;
        assert_eq!(
            fresh,
            CHECKPOINT_KEYS.map(|(p, s, k)| (p.to_owned(), s.to_owned(), k.to_owned()))
        );
        Ok(())
    }

    #[tokio::test]
    async fn checkpoint_throttles_first_overfull_source_before_any_replacement() -> Result<()> {
        let pool = crate::pg_fixture::registered("").await?;
        // The two overfull sources are in reverse lexical order in the checkpoint.
        sqlx::query(
            "INSERT INTO projection_invalidation_log
             (projection_name, source_name, primary_key, invalidation_kind, size_bytes, created_at_ms)
             VALUES ('runtime_health_summary','runtime','other','upsert',$1,1),
                    ('run_state_projections','runs','run-b','upsert',$1,1)",
        )
        .bind(MAX_INVALIDATION_BYTES + 1)
        .execute(&pool)
        .await?;
        let old = frontier(&pool).await?;
        let mut tx =
            crate::writer::begin_repository_transaction(&pool, "run_progress.publish").await?;
        let (index, throttle) = record_checkpoint_keys_tx(&mut tx, &CHECKPOINT_KEYS)
            .await?
            .expect("overfull checkpoint must throttle");
        assert_eq!(index, 1);
        assert_eq!(throttle.retry_after_ms, BACKLOG_THROTTLE_MS);
        let current: i64 = sqlx::query_scalar("SELECT MAX(id) FROM projection_invalidation_log")
            .fetch_one(&mut **tx)
            .await?;
        assert_eq!(current, old);
        tx.rollback().await?;

        let (projection, source, key) = CHECKPOINT_KEYS[index];
        let error = record_invalidation(&pool, projection, source, key, "upsert", None)
            .await
            .unwrap_err();
        assert_eq!(
            error.downcast_ref::<ProjectionInvalidationThrottle>(),
            Some(&throttle)
        );
        let poisoned: Vec<(String, String)> = sqlx::query_as(
            "SELECT projection_name, source_name FROM projection_cursors
             WHERE is_poisoned = 1 AND first_healthy_at_ms IS NULL",
        )
        .fetch_all(&pool)
        .await?;
        assert_eq!(poisoned, vec![(projection.to_owned(), source.to_owned())]);
        assert_eq!(frontier(&pool).await?, old);
        Ok(())
    }

    #[tokio::test]
    async fn proposal_087_projection_invalidation_records_and_clears_rows() {
        let pool = crate::pg_fixture::registered("").await.unwrap();

        record_invalidation(
            &pool,
            "runs_home",
            "runs",
            "run-p087",
            "upsert",
            Some(serde_json::json!({"status": "running"})),
        )
        .await
        .expect("projection invalidation writes must be registered and executable");

        let count: i64 = pg_test_support::scalar!(
            &pool,
            "SELECT COUNT(*) FROM projection_invalidation_log \
             WHERE projection_name = 'runs_home' AND source_name = 'runs'",
        );
        assert_eq!(count, 1);

        clear_backlog(
            &pool,
            "runs_home",
            "runs",
            None,
            None,
            None,
            None,
            None,
            None,
        )
        .await
        .expect("projection invalidation clear must be registered and executable");
        let count_after_clear: i64 = pg_test_support::scalar!(
            &pool,
            "SELECT COUNT(*) FROM projection_invalidation_log \
             WHERE projection_name = 'runs_home' AND source_name = 'runs'",
        );
        assert_eq!(count_after_clear, 0);
    }

    #[tokio::test]
    async fn proposal_087_projection_invalidation_oversize_payload_fails_closed_with_throttle() {
        let pool = crate::pg_fixture::registered("").await.unwrap();
        let payload = serde_json::json!({
            "blob": "x".repeat((MAX_INVALIDATION_BYTES as usize) + 1)
        });

        let err = record_invalidation(
            &pool,
            "runs_home",
            "runs",
            "run-oversize",
            "upsert",
            Some(payload),
        )
        .await
        .expect_err("oversize invalidation payload must fail closed");
        let typed = err
            .downcast_ref::<ProjectionInvalidationThrottle>()
            .expect("backlog throttle must be a typed retry-after error");
        assert_eq!(typed.retry_after_ms, BACKLOG_THROTTLE_MS);
        let message = err.to_string();
        assert!(message.contains("projection_invalidation_backlog_exceeded"));
        assert!(message.contains("retry_after_ms=60000"));

        let row = sqlx::query(
            "SELECT is_poisoned, last_error, throttled_until_ms FROM projection_cursors \
             WHERE projection_name = 'runs_home' AND source_name = 'runs'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(row.get::<i64, _>("is_poisoned"), 1);
        assert_eq!(
            row.get::<Option<String>, _>("last_error").as_deref(),
            Some("projection_invalidation_backlog_exceeded")
        );
        assert!(
            row.get::<Option<i64>, _>("throttled_until_ms").is_some(),
            "poisoned cursor must expose retry-after throttle readback"
        );

        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM projection_invalidation_log")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(count, 0, "oversize payload must not be inserted");
    }

    #[tokio::test]
    async fn proposal_087_projection_invalidation_lifecycle() {
        let pool = crate::pg_fixture::registered("").await.unwrap();
        let now = Utc::now().timestamp_millis();

        // 1. Record invalidation
        record_invalidation(&pool, "p1", "s1", "k1", "upsert", None)
            .await
            .unwrap();

        let count: i64 = pg_test_support::scalar!(
            &pool,
            "SELECT COUNT(*) FROM projection_invalidation_log WHERE is_consumed = 0",
        );
        assert_eq!(count, 1);

        // 2. Mark consumed
        let mut tx = pool.begin().await.unwrap();
        mark_consumed_tx(&mut tx, "p1", "s1", now + 1000)
            .await
            .unwrap();
        tx.commit().await.unwrap();

        let count: i64 = pg_test_support::scalar!(
            &pool,
            "SELECT COUNT(*) FROM projection_invalidation_log WHERE is_consumed = 0",
        );
        assert_eq!(count, 0);
        let count_consumed: i64 = pg_test_support::scalar!(
            &pool,
            "SELECT COUNT(*) FROM projection_invalidation_log WHERE is_consumed = 1",
        );
        assert_eq!(count_consumed, 1);
    }

    #[tokio::test]
    async fn replay_preserves_a_replacement_with_the_same_clock_timestamp_and_a_poisoned_cursor() {
        let pool = crate::pg_fixture::registered("").await.unwrap();
        let record = || record_invalidation(&pool, "run_summaries", "runs", "key", "upsert", None);
        record().await.unwrap();
        let old = frontier(&pool).await.unwrap();
        let clock: i64 = sqlx::query_scalar("SELECT created_at_ms FROM projection_invalidation_log WHERE id = $1")
            .bind(old).fetch_one(&pool).await.unwrap();
        record().await.unwrap();
        let new = frontier(&pool).await.unwrap();
        assert!(new > old);
        sqlx::query("UPDATE projection_invalidation_log SET created_at_ms = $1 WHERE id = $2")
            .bind(clock).bind(new).execute(&pool).await.unwrap();
        let mut tx = crate::writer::begin_repository_transaction(&pool, "projection.invalidation.mark_consumed").await.unwrap();
        acknowledge_frontier_tx(&mut tx, "run_summaries", "runs", Some("key"), old).await.unwrap();
        tx.commit().await.unwrap();
        freeze_cursor_after_retry_exhaustion(&pool, "run_summaries", "runs", 1).await.unwrap();
        assert!(get_drain_priority_queue(&pool).await.unwrap().is_empty());
        let mut tx = crate::writer::begin_repository_transaction(&pool, "projection.invalidation.mark_consumed").await.unwrap();
        acknowledge_frontier_tx(&mut tx, "run_summaries", "runs", Some("key"), new).await.unwrap();
        tx.commit().await.unwrap();
        let pending: i64 = sqlx::query_scalar("SELECT id FROM projection_invalidation_log WHERE is_consumed = 0")
            .fetch_one(&pool).await.unwrap();
        assert_eq!(pending, new);
    }

    #[tokio::test]
    async fn proposal_087_projection_invalidation_coalesces_same_key_before_capacity_check() {
        let pool = crate::pg_fixture::registered("").await.unwrap();
        for idx in 0..MAX_INVALIDATION_ROWS {
            sqlx::query(
                "INSERT INTO projection_invalidation_log (projection_name, source_name, primary_key, invalidation_kind, size_bytes, created_at_ms) VALUES ('runs_home', 'runs', $1, 'upsert', 1, $2)",
            )
            .bind(format!("run-{idx}"))
            .bind(idx)
            .execute(&pool)
            .await
            .unwrap();
        }

        record_invalidation(
            &pool,
            "runs_home",
            "runs",
            "run-7",
            "upsert",
            Some(serde_json::json!({"status": "completed"})),
        )
        .await
        .expect("same-key update at row cap must coalesce before capacity check");

        let count: i64 = pg_test_support::scalar!(
            &pool,
            "SELECT COUNT(*) FROM projection_invalidation_log \
             WHERE projection_name = 'runs_home' AND source_name = 'runs'",
        );
        assert_eq!(count, MAX_INVALIDATION_ROWS);
    }

    #[tokio::test]
    async fn proposal_087_projection_invalidation_oversized_replacement_preserves_prior_row() {
        let pool = crate::pg_fixture::registered("").await.unwrap();
        record_invalidation(
            &pool,
            "runs_home",
            "runs",
            "run-7",
            "upsert",
            Some(serde_json::json!({"status": "pending"})),
        )
        .await
        .unwrap();

        let payload = serde_json::json!({
            "blob": "x".repeat((MAX_INVALIDATION_BYTES as usize) + 1)
        });
        let err = record_invalidation(&pool, "runs_home", "runs", "run-7", "upsert", Some(payload))
            .await
            .expect_err("oversized replacement must fail closed");
        assert!(err
            .downcast_ref::<ProjectionInvalidationThrottle>()
            .is_some());

        let row = sqlx::query(
            "SELECT invalidation_kind, payload_json, is_consumed
             FROM projection_invalidation_log
             WHERE projection_name = 'runs_home' AND source_name = 'runs' AND primary_key = 'run-7'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(row.get::<String, _>("invalidation_kind"), "upsert");
        assert_eq!(row.get::<i64, _>("is_consumed"), 0);
        assert!(row
            .get::<Option<String>, _>("payload_json")
            .unwrap()
            .contains("pending"));
    }

    #[tokio::test]
    async fn checkpoint_archive_pin_defers_projection_without_poisoning_or_acknowledging() -> Result<()> {
        use crate::repos::projections::drain_oldest_pending_invalidation;
        let pool = crate::pg_fixture::registered("").await?;
        sqlx::query(
            "INSERT INTO projection_invalidation_log
             (projection_name,source_name,primary_key,invalidation_kind,size_bytes,created_at_ms)
             VALUES ('runtime_health_summary','runtime','global','upsert',1,1)",
        )
        .execute(&pool)
        .await?;
        let store = crate::session_store::get(&pool).unwrap();
        let pin = crate::session_store::backup::ExecutionPin::acquire(&store.pg, &store.id).await?;
        let group = ("runtime_health_summary".to_owned(), "runtime".to_owned());
        assert_eq!(drain_oldest_pending_invalidation(&pool).await?, None);
        assert_eq!(get_drain_priority_queue(&pool).await?, [group.clone()]);
        pin.release().await?;

        // The archive releases its physical pin before the operator verifies
        // the copy. A queued maintenance write must also honor the durable
        // window, both before and after the snapshot is taken.
        use crate::review_storage::recovery::{begin_backup, cancel_backup};
        let destination = tempfile::tempdir()?;
        let backup = begin_backup(&pool, &destination.path().join("point")).await?;
        let before: Option<i64> = sqlx::query_scalar(
            "SELECT updated_at_ms FROM runtime_health_summary WHERE id=1",
        ).fetch_optional(&pool).await?;
        for state in ["backup_freezing", "capturing", "verifying"] {
            sqlx::query("UPDATE review_storage_backup_windows SET state=$1 WHERE backup_id=$2")
                .bind(state).bind(&backup.backup_id).execute(&pool).await?;
            assert_eq!(drain_oldest_pending_invalidation(&pool).await?, None, "{state}");
            assert_eq!(get_drain_priority_queue(&pool).await?, [group.clone()]);
            let after: Option<i64> = sqlx::query_scalar(
                "SELECT updated_at_ms FROM runtime_health_summary WHERE id=1",
            ).fetch_optional(&pool).await?;
            assert_eq!(after, before, "health image changed during {state}");
        }
        cancel_backup(&pool, &backup.backup_id).await?;
        assert_eq!(drain_oldest_pending_invalidation(&pool).await?, Some(group));
        assert!(get_drain_priority_queue(&pool).await?.is_empty());
        let consumed: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM projection_invalidation_log
             WHERE projection_name='runtime_health_summary' AND is_consumed=1",
        ).fetch_one(&pool).await?;
        assert_eq!(consumed, 1);
        Ok(())
    }

    #[tokio::test]
    async fn proposal_087_drain_priority_queue_orders_by_oldest_watermark() {
        let pool = crate::pg_fixture::registered("").await.unwrap();

        // Insert rows for two (projection, source) pairs with distinct ages.
        // "slow_proj" has an older entry (created_at_ms = 100) than "fast_proj" (1000).
        pg_test_support::execute!(
            &pool,
            "INSERT INTO projection_invalidation_log
             (projection_name, source_name, primary_key, invalidation_kind, size_bytes, created_at_ms)
             VALUES ('slow_proj', 's1', 'k1', 'upsert', 1, 100)",
        );

        pg_test_support::execute!(
            &pool,
            "INSERT INTO projection_invalidation_log
             (projection_name, source_name, primary_key, invalidation_kind, size_bytes, created_at_ms)
             VALUES ('fast_proj', 's1', 'k1', 'upsert', 1, 1000)",
        );

        let queue = get_drain_priority_queue(&pool).await.unwrap();
        assert_eq!(queue.len(), 2);
        assert_eq!(
            queue[0].0, "slow_proj",
            "oldest entry must be first in drain queue"
        );
        assert_eq!(queue[1].0, "fast_proj");
    }

    #[tokio::test]
    async fn proposal_087_drain_priority_queue_excludes_consumed_rows() {
        let pool = crate::pg_fixture::registered("").await.unwrap();

        // Consumed row must not appear in the drain queue.
        pg_test_support::execute!(
            &pool,
            "INSERT INTO projection_invalidation_log
             (projection_name, source_name, primary_key, invalidation_kind, size_bytes, created_at_ms, is_consumed)
             VALUES ('p1', 's1', 'k1', 'upsert', 1, 1, 1)",
        );

        let queue = get_drain_priority_queue(&pool).await.unwrap();
        assert!(
            queue.is_empty(),
            "consumed rows must not appear in drain priority queue"
        );
    }

    #[tokio::test]
    async fn proposal_087_freeze_cursor_after_retry_exhaustion_marks_poisoned() {
        let pool = crate::pg_fixture::registered("").await.unwrap();

        freeze_cursor_after_retry_exhaustion(&pool, "run_summaries", "runs", 3)
            .await
            .expect("freeze_cursor must be registered and executable");

        let row = sqlx::query(
            "SELECT is_poisoned, last_error FROM projection_cursors \
             WHERE projection_name = 'run_summaries' AND source_name = 'runs'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();

        assert_eq!(row.get::<i64, _>("is_poisoned"), 1);
        assert_eq!(
            row.get::<Option<String>, _>("last_error").as_deref(),
            Some("projection_invalidation_consumer_retry_exhausted")
        );
    }

    #[tokio::test]
    async fn proposal_087_terminal_write_commits_even_when_backlog_is_at_capacity() {
        // Fill the invalidation log to capacity for "run_summaries"/"runs",
        // then call invalidate_projections_terminal and assert the cursor watermark
        // was written (i.e. the outer transaction would have committed successfully).
        let pool = crate::pg_fixture::registered("").await.unwrap();

        // Fill to row cap
        for idx in 0..MAX_INVALIDATION_ROWS {
            sqlx::query(
                "INSERT INTO projection_invalidation_log (projection_name, source_name, primary_key, invalidation_kind, size_bytes, created_at_ms) VALUES ('run_summaries', 'runs', $1, 'upsert', 1, $2)",
            )
            .bind(format!("run-{idx}"))
            .bind(idx)
            .execute(&pool)
            .await
            .unwrap();
        }

        // Now call invalidate_projections_terminal via a transaction.
        // It must absorb the backlog throttle and return Ok.
        let mut tx = pool.begin().await.unwrap();
        crate::repos::projections::invalidate_projections_terminal(
            &mut tx,
            domain::ids::RunId::new(),
        )
        .await
        .expect("terminal invalidation must not abort when backlog is at capacity");
        tx.commit().await.unwrap();

        // The cursor watermark must have been written despite the backlog being full.
        let cursor_count: i64 = pg_test_support::scalar!(
            &pool,
            "SELECT COUNT(*) FROM projection_cursors \
             WHERE projection_name = 'run_summaries' AND source_name = 'runs'",
        );
        assert_eq!(
            cursor_count, 1,
            "cursor watermark must be written even when invalidation backlog is full"
        );
    }
}
