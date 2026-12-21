//! Startup rebuilds have no progress authority. Only the ordinary delivery
//! entry point may acknowledge an exact, pending running revision.
use super::{ensure, json, prepare, Context, Result, Postgres, Transaction, Utc, Value};
use crate::session_store::authority::native::Tx;
use domain::ids::RunId;
use sqlx::PgConnection;

pub(crate) async fn rebuild(mut tx: Tx, run: RunId, paired: bool) -> Result<bool> {
    let Some(change) = readback(&mut tx, &run.to_string()).await? else {
        tx.rollback().await?;
        return Ok(false);
    };
    finish(tx, vec![change], paired).await?;
    Ok(true)
}

/// Per-run publication permits remain held from the second revision read
/// through this commit. Acquire run locks in deterministic order. The shared
/// runtime summary reflects one sample per batch, even with multiple runs.
pub(crate) async fn ordinary(
    mut tx: Tx,
    mut revisions: Vec<(String, i64)>,
    paired: bool,
) -> Result<std::collections::BTreeSet<String>> {
    revisions.sort_unstable();
    let mut saved = std::collections::BTreeSet::new();
    let mut changes = Vec::new();
    for (key, revision) in revisions {
        let Some(change) = readback(&mut tx, &key).await? else {
            continue;
        };
        let row = &change[2];
        ensure!(
            row["status"] == "running" && row["completed_at"].is_null(),
            "ordinary_projection_not_running"
        );
        let applied = sqlx::query(
            "UPDATE public.run_progress SET applied_revision=$3
            WHERE store_id=$1 AND run_id=$2 AND revision=$3 AND applied_revision<revision
              AND run_status='running' AND current_state IS NOT DISTINCT FROM $4
              AND completed_at IS NULL",
        )
        .bind(&tx.id)
        .bind(&key)
        .bind(revision)
        .bind(row["state"].as_str())
        .execute(&mut *tx.pg)
        .await?
        .rows_affected();
        ensure!(
            applied == 1 && saved.insert(key),
            "ordinary_progress_revision_changed"
        );
        changes.push(change);
    }
    if saved.is_empty() {
        tx.rollback().await?;
    } else {
        finish(tx, changes, paired).await?;
    }
    Ok(saved)
}

pub(crate) async fn finish(mut tx: Tx, changes: Vec<Value>, paired: bool) -> Result<()> {
    let health = health(&mut tx.pg, &tx.id).await?;
    tx.commit(None).await
}

// Output acceptance holds the exclusive key before inserting artifacts.
// Run-row locks alone cannot order that append against a projection. Take
// the shared key before any row locks, on a separate statement snapshot,
// and retain it through commit (including change-position allocation).
pub(crate) async fn lock_artifacts(tx: &mut Tx, key: &str) -> Result<()> {
    sqlx::query("SELECT pg_advisory_xact_lock_shared(hashtextextended($1 || ':' || $2, 1))")
        .bind(&tx.id)
        .bind(key)
        .execute(&mut *tx.pg)
        .await?;
    Ok(())
}

pub(crate) async fn readback(tx: &mut Tx, key: &str) -> Result<Option<Value>> {
    lock_artifacts(tx, key).await?;
    readback_locked(tx, key).await
}

/// Operator transactions already acquired the artifact lock before
/// changing their run and stage. Both reads use the same locked cut.
pub(crate) async fn readback_locked(tx: &mut Tx, key: &str) -> Result<Option<Value>> {
    let raw:String=sqlx::query_scalar(
      "SELECT r.facts::text FROM public.publication_guards r
        JOIN public.publication_guards c ON c.store_id=r.store_id AND c.relation='runs' AND c.identity=r.identity
          AND c.facts->>'idea_id'=r.facts->>'idea_id' AND c.facts->>'status'=r.facts->>'status'
          AND c.facts->>'current_state' IS NOT DISTINCT FROM r.facts->>'current_state'
          AND c.facts->>'workflow_snapshot_hash' IS NOT DISTINCT FROM r.facts->>'workflow_snapshot_hash'
          AND c.facts->>'catalog_snapshot_hash' IS NOT DISTINCT FROM r.facts->>'catalog_snapshot_hash'
        WHERE r.store_id=$1 AND r.relation='control_runs' AND r.identity=$2
          AND NOT EXISTS(SELECT 1 FROM public.publication_guards WHERE store_id=$1 AND relation='review_source_quarantine')
        FOR UPDATE OF r,c")
        .bind(&tx.id).bind(key).fetch_optional(&mut *tx.pg).await?.context("startup_projection_source_changed")?;
    let image: Value = serde_json::from_str(&raw)?;
    let status = image["status"]
        .as_str()
        .context("startup_run_status_missing")?;
    let state = image["current_state"].as_str();
    let end = image["completed_at"].as_str();
    let workflow = serde_json::from_value(image["workflow_snapshot_hash"].clone())?;
    let catalog = serde_json::from_value(image["catalog_snapshot_hash"].clone())?;
    let Some((at, implementation, projection)) = prepare(
        &mut tx.pg, &tx.store, key, &workflow, &catalog, status, state,
    )
    .await?
    else {
        return Ok(None);
    };
    let (frontier,noise):(i64,Option<String>)=sqlx::query_as(concat!(
        include_str!("../../../../../repos/projections/artifact_check.sql"),
        include_str!("../readback_rows.sql"),
        "SELECT COALESCE((SELECT max(frontier) FROM consumed),0),(SELECT data::text FROM noise)
         WHERE (SELECT ok FROM artifacts_valid)
           AND (SELECT count(*) FROM consumed)=(SELECT count(*) FROM marks)
  AND (SELECT count(*) FROM saved)=2+(SELECT count(*) FROM artifact_rows)+(SELECT count(*) FROM noise)
                 +(SELECT count(*) FROM approvals)+(SELECT count(*) FROM stages)"))
        .bind(&tx.id).bind(key).bind(status).bind(state).bind(end).bind(&at)
        .bind(&implementation).bind(projection.to_string())
        .fetch_optional(&mut *tx.pg).await?.context("startup_projection_changed")?;

    Ok(Some(json!(["checkpoint","materialized",{
        "projection":projection,"implementation":implementation,"frontier":frontier,
        "artifact_noise":noise.map(|s|serde_json::from_str::<Value>(&s)).transpose()?,
        "status":status,"state":state,"completed_at":end
    }])))
}

/// Recompute the same projection in a restore snapshot without writing it.
pub(crate) async fn health_sample(pg: &mut PgConnection, store: &str) -> Result<Value> {
    let (families, active, circuits, effects, continuations, covered): (
        String,
        i64,
        i64,
        i64,
        i64,
        bool,
    ) = sqlx::query_as(include_str!("health.sql"))
        .bind(store)
        .fetch_one(&mut *pg)
        .await?;
    ensure!(covered, "startup_runtime_provider_missing");
    let families = serde_json::from_str::<Value>(&families)?;
    let image = json!({
        "id":1,"updated_at_ms":Utc::now().timestamp_millis(),"active_sessions":active,
        "runtime_families_json":families.to_string(),"open_hot_read_circuits":circuits,
        "side_effect_unresolved_count":effects,"continuation_active_count":continuations
    });
    Ok(image)
}

pub(crate) async fn health(pg: &mut PgConnection, store: &str) -> Result<Value> {
    // Serialize the global sample before acquiring its statement snapshot.
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 23))")
        .bind(store)
        .execute(&mut *pg)
        .await?;
    let image = health_sample(pg, store).await?;
    let count = sqlx::query(
        "INSERT INTO public.publication_guards AS g(store_id,relation,identity,facts)
        VALUES($1,'control_runtime_health_summary','1',$2::jsonb)
        ON CONFLICT(store_id,relation,identity) DO UPDATE SET facts=EXCLUDED.facts
        WHERE g.facts->>'id'='1'",
    )
    .bind(store)
    .bind(image.to_string())
    .execute(pg)
    .await?
    .rows_affected();
    ensure!(count == 1, "startup_runtime_health_changed");
    Ok(image)
}
