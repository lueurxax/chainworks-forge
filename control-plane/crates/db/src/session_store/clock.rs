//! P083 process baselines. They are immutable observations of a boot, with
//! a per-boot generation and a per-store hash chain. Recording one never
//! changes the state or the authority of an existing cancellation request.
use super::{authority::native, catalog::Data, Store};
use crate::evidence_spool::sha256_hex;
use anyhow::{ensure, Context, Result};
use chrono::{DateTime, Utc};
use serde_json::{json, Value};
use sqlx::PgPool;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

pub(super) const TABLE: &str = "execution_clock_baselines";

fn digest(record: &Value) -> Result<String> {
    let mut body = record.clone();
    body.as_object_mut()
        .context("missing_clock_receipt")?
        .remove("digest");
    body.sort_all_objects();
    Ok(sha256_hex(&serde_json::to_vec(&(
        "p083_clock_baseline_v1",
        body,
    ))?))
}

fn check(store: &str, rows: &[Value], imported: &[Value]) -> Result<()> {
    let mut boots = HashMap::<&str, i64>::new();
    let mut ids = HashSet::new();
    for row in imported
        .iter()
        .filter(|row| row["relation"] == "control_durable_monotonic_clock_samples")
    {
        let baseline = &row["facts"];
        let key = baseline["boot_id"].as_str().context("missing_clock_boot")?;
        let generation = baseline["baseline_generation"]
            .as_i64()
            .context("missing_baseline_generation")?;
        let id = baseline["sample_id"].as_str().context("missing_clock_id")?;
        ensure!(
            row["identity"] == id && ids.insert(id) && generation > 0,
            "invalid_imported_clock_sample"
        );
        let prior = boots.entry(key).or_default();
        *prior = (*prior).max(generation);
    }
    let mut previous = Value::Null;
    let mut sorted: Vec<_> = rows.iter().collect();
    sorted.sort_by_key(|r| r["revision"].as_i64());
    for (index, row) in sorted.into_iter().enumerate() {
        let boot = row["boot_id"].as_str().context("missing_clock_boot")?;
        let id = row["sample_id"].as_str().context("missing_clock_id")?;
        let generation = boots.entry(boot).or_default();
        *generation = generation
            .checked_add(1)
            .context("clock_generation_overflow")?;
        let at = row["created_at"]
            .as_str()
            .context("missing_clock_timestamp")?;
        ensure!(
            row["store_id"] == store
                && row["revision"] == i64::try_from(index + 1)?
                && !boot.trim().is_empty()
                && uuid::Uuid::parse_str(id)?.get_version_num() == 4
                && ids.insert(id)
                && row["baseline_generation"] == *generation
                && row["sample_state"] == "baseline"
                && row["monotonic_ms"].as_i64().is_some_and(|ms| ms >= 0)
                && row["clock_skew_ms"] == 0
                && row["observed_at_wall_clock"] == at
                && row["wall_clock_iso8601"] == at
                && DateTime::parse_from_rfc3339(at).is_ok()
                && row["prior_digest"] == previous
                && row["digest"] == digest(row)?,
            "invalid_clock_baseline"
        );
        previous = row["digest"].clone();
    }
    Ok(())
}

pub(super) fn validate(store: &str, data: &Data) -> Result<()> {
    check(
        store,
        data.get(TABLE).context("missing_clock_history")?,
        data.get("publication_guards")
            .context("missing_publication_guards")?,
    )
}

/// Live repair must preserve intervening startups. The sealed history must
/// match the complete prefix before following any new baseline. A cold
/// restore always requires the exact original cut and never calls this.
pub(super) async fn extend(pg: &PgPool, store: &str, data: &mut Data) -> Result<()> {
    validate(store, data)?;
    let records: Vec<String> = sqlx::query_scalar(
        "SELECT to_jsonb(b)::text FROM public.execution_clock_baselines b
         WHERE b.store_id=$1 ORDER BY revision",
    )
    .bind(store)
    .fetch_all(pg)
    .await?;
    let mut live: Vec<Value> = records
        .into_iter()
        .map(|r| serde_json::from_str(&r))
        .collect::<Result<_, _>>()?;
    check(store, &live, &data["publication_guards"])?;
    let mut prefix: Vec<_> = data[TABLE].iter().collect();
    prefix.sort_by_key(|r| r["revision"].as_i64());
    ensure!(
        live.len() >= prefix.len() && live.iter().zip(prefix).all(|(a, b)| a == b),
        "clock_prefix_changed"
    );
    live.sort_by_cached_key(|r| r.to_string());
    data.insert(TABLE.into(), live);
    Ok(())
}

pub(super) async fn append(
    store: &Arc<Store>,
    boot: &str,
    monotonic_ms: i64,
    at: DateTime<Utc>,
) -> Result<(String, i64)> {
    ensure!(
        !boot.trim().is_empty() && monotonic_ms >= 0,
        "invalid_clock_measurement"
    );
    let mut tx = native::standalone(store).await?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 83))")
        .bind(&store.id)
        .execute(&mut *tx.pg)
        .await?;
    let previous: Option<(i64, String)> = sqlx::query_as(
        "SELECT revision,digest FROM public.execution_clock_baselines WHERE store_id=$1
         ORDER BY revision DESC LIMIT 1 FOR SHARE",
    )
    .bind(&store.id)
    .fetch_optional(&mut *tx.pg)
    .await?;
    let revision = previous
        .as_ref()
        .map_or(0, |p| p.0)
        .checked_add(1)
        .context("clock_revision_overflow")?;
    let prior = previous.map(|p| p.1);
    let generation:i64=sqlx::query_scalar(
        "SELECT GREATEST(COALESCE((SELECT max(baseline_generation) FROM public.execution_clock_baselines
             WHERE store_id=$1 AND boot_id=$2),0),
           COALESCE((SELECT max((facts->>'baseline_generation')::bigint) FROM public.publication_guards
             WHERE store_id=$1 AND relation='control_durable_monotonic_clock_samples'
                 AND facts->>'boot_id'=$2),0))+1")
        .bind(&store.id).bind(boot).fetch_one(&mut *tx.pg).await?;
    let sample = uuid::Uuid::new_v4().to_string();
    let at = at.to_rfc3339();
    let body = json!({"store_id":store.id,"revision":revision,"sample_id":sample,
        "boot_id":boot,"baseline_generation":generation,"sample_state":"baseline",
        "monotonic_ms":monotonic_ms,"observed_at_wall_clock":at,"wall_clock_iso8601":at,
        "clock_skew_ms":0,"created_at":at,"prior_digest":prior});
    let seal = digest(&body)?;
    sqlx::query(
        "INSERT INTO public.execution_clock_baselines(store_id,revision,sample_id,boot_id,
            baseline_generation,sample_state,monotonic_ms,observed_at_wall_clock,wall_clock_iso8601,
            clock_skew_ms,created_at,prior_digest,digest)
          VALUES ($1,$2,$3,$4,$5,'baseline',$6,$7,$7,0,$7,$8,$9)",
    )
    .bind(&store.id)
    .bind(revision)
    .bind(&sample)
    .bind(boot)
    .bind(generation)
    .bind(monotonic_ms)
    .bind(at)
    .bind(prior)
    .bind(seal)
    .execute(&mut *tx.pg)
    .await?;
    native::require_confirmed(store)?;
    tx.commit(None).await?;
    Ok((sample, generation))
}

pub async fn startup(
    pool: &PgPool,
    boot: &str,
    monotonic_ms: i64,
    at: DateTime<Utc>,
) -> Result<(String, i64)> {
    let store = super::get(pool).context("clock_store_required")?;
    append(&store, boot, monotonic_ms, at).await
}

pub(super) async fn latest(store: &Arc<Store>) -> Result<Option<String>> {
    let mut tx = native::standalone(store).await?;
    let sample: Option<String>=sqlx::query_scalar(
        "SELECT sample_id FROM (
            SELECT sample_id,baseline_generation,created_at FROM public.execution_clock_baselines
            WHERE store_id=$1 AND sample_state='baseline'
            UNION ALL
            SELECT identity,(facts->>'baseline_generation')::bigint,facts->>'created_at'
            FROM public.publication_guards WHERE store_id=$1
                AND relation='control_durable_monotonic_clock_samples' AND facts->>'sample_state'='baseline'
         ) samples ORDER BY baseline_generation DESC,created_at COLLATE \"C\" DESC,sample_id DESC LIMIT 1")
        .bind(&store.id).fetch_optional(&mut *tx.pg).await?;
    tx.pg.rollback().await?;
    Ok(sample)
}

pub async fn current(pool: &PgPool) -> Result<Option<String>> {
    let store = super::get(pool).context("clock_store_required")?;
    latest(&store).await
}
