//! Session and execution components share the same typed PostgreSQL rehearsal.
//! No installation may replace a divergent namespace or an active lease.
pub mod native;
mod startup;
use super::authority::recovery as execution;
use super::catalog::{self, Data};
use crate::evidence_spool::sha256_hex;
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use sqlx::{AssertSqlSafe, PgConnection, PgPool, Postgres, Transaction};

const CONTRACT: &str = "postgresql_execution_v4";
const SCHEMA: &str = include_str!("postgres.sql");

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Binding {
    store_id: String,
    import_sha256: String,
    applied_seq: i64,
    frontier: (i64, String),
}

impl Binding {
    fn tables(&self) -> impl Iterator<Item = &'static str> {
        catalog::TABLES
            .iter()
            .chain(catalog::EXECUTION_TABLES)
            .copied()
            .chain(execution::names())
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Snapshot {
    contract: String,
    binding: Binding,
    pub(crate) tables: Data,
}

impl Snapshot {
    pub(super) fn frontier(&self) -> &(i64, String) {
        &self.binding.frontier
    }

    fn check_inventory(&self) -> Result<()> {
        ensure!(
            self.contract == CONTRACT
                && self.tables.len() == self.binding.tables().count()
                && self
                    .binding
                    .tables()
                    .all(|table| self.tables.contains_key(table)),
            "session_backup_snapshot_mismatch"
        );
        Ok(())
    }
}

pub(crate) async fn lock(conn: &mut PgConnection, id: &str) -> Result<()> {
    sqlx::query("SET LOCAL lock_timeout='2s'")
        .execute(&mut *conn)
        .await?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1,0))")
        .bind(id)
        .execute(&mut *conn)
        .await
        .context("session_snapshot_busy")?;
    Ok(())
}

/// Serialize with all runtime writers *before* assigning the repeatable-read
/// snapshot. Taking an advisory lock in the snapshot transaction would let
/// its first SELECT observe a state older than a writer it waited for.
/// The backup identity has two connections. One holds this read-only
/// transaction and the other reads and rehearses the image in sequence.
pub(crate) struct ExecutionPin {
    guard: Transaction<'static, Postgres>,
    reader: PgPool,
}

impl ExecutionPin {
    pub(crate) async fn acquire(pool: &PgPool, id: &str) -> Result<Self> {
        ensure!(
            pool.options().get_max_connections() >= 2,
            "execution_snapshot_pool_exhausted"
        );
        let mut guard = pool.begin().await?;
        sqlx::query("SET TRANSACTION READ ONLY")
            .execute(&mut *guard)
            .await?;
        lock(&mut guard, id).await?;
        Ok(Self {
            guard,
            reader: pool.clone(),
        })
    }

    pub(crate) async fn read(&self) -> Result<Transaction<'static, Postgres>> {
        let mut tx = self.reader.begin().await?;
        sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ, READ ONLY")
            .execute(&mut *tx)
            .await?;
        sqlx::query("SET LOCAL search_path = pg_catalog, public, pg_temp")
            .execute(&mut *tx)
            .await?;
        Ok(tx)
    }

    /// For a GC-fenced archive, move the pin to the read-only snapshot.
    /// PostgreSQL assigns it on the first query, not BEGIN. Take that query
    /// while writers are still excluded. Keep this very transaction until
    /// the archive head is published. GC is fenced by the directory owner.
    pub(crate) async fn pin_snapshot(&mut self) -> Result<&mut PgConnection> {
        let mut reader = self.read().await?;
        sqlx::query("SELECT pg_current_snapshot()")
            .execute(&mut *reader)
            .await?;
        let barrier = std::mem::replace(&mut self.guard, reader);
        barrier.rollback().await?;
        Ok(&mut self.guard)
    }

    /// The pinned transaction must still be live when the last part of
    /// the image has been checked. Neither SQLx nor this pin reconnects it.
    pub(crate) async fn confirm(&mut self) -> Result<()> {
        sqlx::query("SELECT 1").execute(&mut *self.guard).await?;
        Ok(())
    }

    pub(crate) async fn release(self) -> Result<()> {
        self.guard.rollback().await?;
        Ok(())
    }
}

async fn check_parent(conn: &mut PgConnection, expected: &Binding) -> Result<()> {
    let (digest, seq): (String, i64) = sqlx::query_as(
        "SELECT import_sha256,applied_seq FROM public.session_stores WHERE store_id=$1",
    )
    .bind(&expected.store_id)
    .fetch_optional(conn)
    .await?
    .context("session_store_missing")?;
    ensure!(
        expected.import_sha256 == digest && expected.applied_seq == seq,
        "session_backup_frontier_mismatch"
    );
    Ok(())
}

async fn cold_tables(conn: &mut PgConnection, binding: &Binding) -> Result<(Data, Vec<String>)> {
    let mut tables = catalog::read_pg(conn, &binding.store_id).await?;
    tables.extend(catalog::read_execution_pg(conn, &binding.store_id).await?);
    let (execution, missing) = execution::read(conn, &binding.store_id).await?;
    tables.extend(execution);
    Ok((tables, missing))
}

/// Rehearse on an empty schema even when the source database is gone. Using
/// the production types, checks, primary keys and foreign keys catches invalid
/// snapshots without granting the backup principal writes to public tables.
pub(crate) async fn verify_temporary(pg: &PgPool, snapshot: &Snapshot) -> Result<()> {
    let mut tx = pg.begin().await?;
    let mut ddl = String::from(SCHEMA);
    snapshot.check_inventory()?;
    ddl.push_str(include_str!("authority/schema.sql"));
    ddl.push_str(include_str!("../review_storage/recovery/archive.sql"));
    ddl.push_str(include_str!("authority/scheduler.sql"));
    ddl.push_str(include_str!("authority/drafts.sql"));
    let schema = ddl
        .replace("CREATE TABLE IF NOT EXISTS", "CREATE TEMP TABLE")
        .replace("public.", "pg_temp.");
    sqlx::raw_sql(AssertSqlSafe(schema.as_str()))
        .execute(&mut *tx)
        .await?;
    let binding = &snapshot.binding;
    sqlx::query(
        "INSERT INTO pg_temp.session_stores(store_id,import_sha256,applied_seq) VALUES ($1,$2,$3)",
    )
    .bind(&binding.store_id)
    .bind(&binding.import_sha256)
    .bind(binding.applied_seq)
    .execute(&mut *tx)
    .await?;
    execution::restore(&mut tx, &binding.store_id, &snapshot.tables, true).await?;
    for table in binding
        .tables()
        .filter(|name| !execution::names().any(|t| t == *name))
    {
        let cols = catalog::columns(table);
        let insert = format!(
            "INSERT INTO pg_temp.{table} (store_id,{cols})
            SELECT $1,{cols} FROM jsonb_populate_recordset(NULL::pg_temp.{table},$2::jsonb)"
        );
        let rows = &snapshot.tables[table];
        for chunk in rows.chunks(512) {
            sqlx::query(AssertSqlSafe(insert.as_str()))
                .bind(&binding.store_id)
                .bind(serde_json::to_string(chunk)?)
                .execute(&mut *tx)
                .await?;
        }
        let order = catalog::keys(table).replacen(',', " COLLATE \"C\",", 1);
        let order = if order.contains(',') {
            order
        } else {
            format!("{order} COLLATE \"C\"")
        };
        let read = format!(
            "SELECT (to_jsonb(t)-'store_id')::text FROM pg_temp.{table} t
            WHERE store_id=$1 ORDER BY {order}"
        );
        let restored: Vec<String> = sqlx::query_scalar(AssertSqlSafe(read.as_str()))
            .bind(&binding.store_id)
            .fetch_all(&mut *tx)
            .await?;
        ensure!(
            restored.len() == rows.len(),
            "session_backup_count_mismatch"
        );
        for (row, expected) in restored.iter().zip(rows) {
            ensure!(
                serde_json::from_str::<serde_json::Value>(row)? == *expected,
                "session_backup_readback_mismatch"
            );
        }
    }
    tx.rollback().await?;
    Ok(())
}

pub(crate) async fn extend_live_observations(pg: &PgPool, snapshot: &mut Snapshot) -> Result<()> {
    let (cut, _) = &snapshot.binding.frontier;
    super::clock::extend(pg, &snapshot.binding.store_id, &mut snapshot.tables).await?;
    execution::observations::extend(pg, &snapshot.binding.store_id, &mut snapshot.tables, *cut)
        .await?;
    Ok(())
}

// Reconstruct the lifecycle records created by promotion and begin_restore.
// Derive their full rows from the independently
// retained hash, original destination, deadline and current access versions.
// The namespace comparison still covers every other record, including the
// controller, approval history, published artifacts and policy graph.
async fn reconcile_backup_metadata(
    conn: &mut PgConnection,
    snapshot: &mut Snapshot,
    fence: &crate::review_storage::lifecycle::restore::RestoreFence,
) -> Result<std::ops::RangeInclusive<i64>> {
    use serde_json::json;
    let (manifest, verified, started): (String, i64, i64) = sqlx::query_as(
        "SELECT w.manifest_json,v.verified_at_ms,r.started_at_ms
           FROM forge.review_storage_backup_windows w
           JOIN forge.review_storage_last_verified_backup v ON v.backup_id=w.backup_id
           JOIN forge.review_storage_backup_windows r ON r.backup_id=$2
          WHERE w.backup_id=$1 AND w.state='verified' AND v.singleton=1
            AND w.error_code IS NULL AND w.started_at_ms<=v.verified_at_ms
            AND v.verified_at_ms<w.deadline_ms AND r.started_at_ms>=v.verified_at_ms
            AND r.started_at_ms<r.deadline_ms AND r.deadline_ms=$3
            AND r.deadline_ms-r.started_at_ms<=120000
            AND r.destination=w.destination AND w.destination=$4
            AND v.manifest_hash=$5",
    )
    .bind(&fence.backup_id)
    .bind(&fence.restore_id)
    .bind(fence.deadline_ms)
    .bind(
        fence
            .destination
            .to_str()
            .context("invalid_restore_destination")?,
    )
    .bind(&fence.manifest_hash)
    .fetch_one(&mut *conn)
    .await?;
    ensure!(
        sha256_hex(manifest.as_bytes()) == fence.manifest_hash,
        "invalid_restore_manifest"
    );
    let rows = snapshot
        .tables
        .get_mut("publication_guards")
        .context("missing_publication_guards")?;
    let original = rows
        .iter_mut()
        .find(|row| {
            row["relation"] == "detail_review_storage_backup_windows"
                && row["identity"] == fence.backup_id
        })
        .context("missing_frozen_backup")?;
    ensure!(
        original["facts"]["manifest_json"].is_null()
            && original["facts"]["error_code"].is_null()
            && original["facts"]["destination"] == fence.destination.to_str().unwrap_or_default()
            && original["facts"]["backup_id"] == fence.backup_id,
        "unexpected_backup_metadata"
    );
    original["facts"]["manifest_json"] = json!(manifest);
    rows.retain(|row| {
        !(row["relation"] == "record_review_storage_last_verified_backup" && row["identity"] == "1")
    });
    rows.push(
        json!({"relation":"record_review_storage_last_verified_backup","identity":"1",
        "facts":{"singleton":1,"backup_id":fence.backup_id,"manifest_hash":fence.manifest_hash,
            "verified_at_ms":verified}}),
    );
    rows.push(
        json!({"relation":"detail_review_storage_backup_windows","identity":fence.restore_id,
        "facts":{"backup_id":fence.restore_id,"started_at_ms":started,"frontier":fence.frontier,
        "destination":fence.destination,"manifest_json":serde_json::to_string(fence)?,
        "error_code":"restore_in_progress"}}),
    );
    let basis: Vec<(String, i64, i64, i64)> = sqlx::query_as(
        "SELECT r.run_id,r.epoch,
         coalesce((SELECT max(a.generation) FROM forge.review_storage_acceptances a
                   WHERE a.run_id=r.run_id),0),
         coalesce((SELECT p.version FROM forge.review_source_access_policies p
                   WHERE p.run_id=r.run_id),0)
         FROM forge.review_storage_routes r WHERE r.backend='postgresql_v1' AND r.state='held'",
    )
    .fetch_all(conn)
    .await?;
    for (run_id, epoch, generation, policy) in basis {
        rows.push(json!({"relation":"record_review_storage_restore_basis",
            "identity":serde_json::to_string(&[&fence.restore_id,&run_id])?,
            "facts":{"restore_id":fence.restore_id,"run_id":run_id,"held_epoch":epoch,
                 "generation":generation,"policy_version":policy}}));
    }
    Ok(verified..=started)
}

/// Physical repair reads bytes from A and the event archives after A. It
/// never installs their commands, policies, approvals or session state. The
/// live owner must independently validate, retain every accepted generation
/// and carry the exact fenced state through the final writer transaction.
fn verify_repair_history(
    original: &Snapshot,
    current: &Snapshot,
    fence: &crate::review_storage::lifecycle::restore::RestoreFence,
) -> Result<bool> {
    use std::collections::{HashMap, HashSet};
    use serde_json::Value;
    let a = &original.tables;
    let b = &current.tables;
    ensure!(original.binding == current.binding, "session_restore_binding_mismatch");
    let last = |rows: &[Value]| -> Result<i64> {
        let mut ids = rows.iter().map(|r| r["event_id"].as_i64().context("invalid_event_id"))
            .collect::<Result<Vec<_>>>()?;
        ids.sort_unstable();
        ensure!(ids.iter().enumerate().all(|(i,id)| *id == i as i64+1),
                "publication_history_gap");
        Ok(ids.last().copied().unwrap_or_default())
    };
    let cut = last(&a["publication_acceptances"])?;
    ensure!(last(&b["publication_acceptances"])? == fence.frontier &&
            cut <= fence.frontier, "restore_frontier_diverged");
    for table in ["publication_acceptances", "publication_locations", "publication_decisions",
                  "workflow_output_generations", "workflow_output_versions", "workflow_output_absences",
                  "workflow_approval_versions", "work_item_completions", "principal_release_admissions"] {
        let retained: HashSet<_> = b[table].iter().collect();
        ensure!(a[table].iter().all(|r| retained.contains(r)), "accepted_history_changed");
    }
    let mut extended = cut < fence.frontier;
    let index: HashMap<_,_> = b["publication_guards"].iter().map(|r|
        ((&r["relation"], &r["identity"]), &r["facts"])).collect();
    for row in &a["publication_guards"] {
        let Some(relation) = row["relation"].as_str() else { anyhow::bail!("missing_guard_relation") };
        let old = &row["facts"];
        let lookup = || index.get(&(&row["relation"],&row["identity"])).copied()
            .context("missing_repair_guard");
        match relation {
            "review_source_access_policies" => {
                let new = lookup()?;
                if old != new {
                    ensure!(new["version"].as_i64().context("missing_live_policy")? >
                            old["version"].as_i64().context("missing_frozen_policy")?,
                            "source_policy_regressed");
                    extended = true;
                }
            }
            "review_storage_routes" => {
                let new = lookup()?;
                ensure!(new["state"]=="held" && new["backend"]==old["backend"]
                    && new["epoch"].as_i64().context("missing_live_epoch")? >=
                       old["epoch"].as_i64().context("missing_backup_epoch")?, "restore_basis_changed");
            }
            "runs" => {
                let new = lookup()?;
                ensure!(["id","idea_id","workflow_snapshot_hash","catalog_snapshot_hash"]
                    .iter().all(|k|old.get(*k)==new.get(*k)), "execution_origin_changed");
            }
            "review_storage_backup_windows" | "detail_review_storage_backup_windows" |
            "record_review_storage_last_verified_backup" | "record_review_storage_restore_basis" |
            "execution_source_controller" | "control_review_source_release_admissions" =>
                ensure!(old == lookup()?, "restore_basis_changed"),
            _ => {}
        }
    }
    // A previous repair of this same point can have completed with gaps
    // or failed while holding the routes. Its receipt remains part of B.
    let prior = b["publication_guards"].iter().any(|r| {
        let f=&r["facts"];
        r["relation"]=="detail_review_storage_backup_windows"
            && r["identity"]!=fence.restore_id && r["identity"]!=fence.backup_id
            && f["destination"]==fence.destination.to_str().unwrap_or_default()
            && f["manifest_json"].as_str().and_then(|raw|
                serde_json::from_str::<crate::review_storage::lifecycle::restore::RestoreFence>(raw).ok())
                .is_some_and(|prior|prior.backup_id==fence.backup_id &&
                              prior.manifest_hash==fence.manifest_hash &&
                              prior.frontier<=fence.frontier && r["identity"]==prior.restore_id)
    });
    Ok(extended || prior)
}

pub(crate) async fn bind_operator_restore(
    conn: &mut PgConnection,
    snapshot: &mut Snapshot,
    fence: &crate::review_storage::lifecycle::restore::RestoreFence,
    objects: &std::path::Path,
) -> Result<()> {
    snapshot.check_inventory()?;
    ensure!(
        crate::session_store::connection::identity(conn).await? == snapshot.binding.store_id,
        "session_restore_binding_mismatch"
    );
    crate::review_storage::lifecycle::restore::validate_restore_tx(conn, fence).await?;
    let interval = reconcile_backup_metadata(conn, snapshot, fence).await?;
    let high = execution::frontier(conn)
        .await?
        .context("missing_execution_frontier")?;
    let restarted = execution::expect_live_fence(
        conn,
        &mut snapshot.tables,
        &fence.backup_id,
        &fence.restore_id,
        &high,
    )
    .await?;
    snapshot.binding.frontier = high;
    let owner = native::Owner::fresh(snapshot.binding.store_id.parse()?)?;
    let current = native::check_live(conn, &owner, Some(objects)).await
        .inspect_err(|_| tracing::warn!(phase="verified_live_image", "Operator restore check failed"))?;
    if verify_repair_history(snapshot,&current,fence)? {
        // This is a comparison point, never a restore source. Both exact
        // comparisons below include all rows, even those added after A.
        *snapshot = current;
    } else if restarted {
        startup::reconcile(conn, snapshot, &current, interval).await?;
    }
    Ok(())
}

pub(crate) async fn check_operator_destination(
    conn: &mut PgConnection,
    snapshot: &Snapshot,
) -> Result<()> {
    match_namespace(conn, snapshot).await
}

async fn match_namespace(conn: &mut PgConnection, snapshot: &Snapshot) -> Result<()> {
    check_parent(conn, &snapshot.binding).await?;
    let (restored, missing) = cold_tables(conn, &snapshot.binding).await?;
    ensure!(missing.is_empty(), "publication_draft_bytes_missing");
    if restored != snapshot.tables {
        for name in snapshot.binding.tables() {
            if restored.get(name) != snapshot.tables.get(name) {
                tracing::warn!(
                    component = name,
                    "Restore rejected a changed execution component"
                );
            }
        }
        anyhow::bail!("session_restore_rows_mismatch");
    }
    Ok(())
}

/// Read the live namespace under the writer fence before repairing any bytes.
pub(crate) async fn verify_operator_namespace(pg: &PgPool, snapshot: &Snapshot) -> Result<()> {
    let mut tx = pg.begin().await?;
    lock(&mut tx, &snapshot.binding.store_id).await?;
    match_namespace(&mut tx, snapshot).await?;
    tx.commit().await?;
    Ok(())
}

pub(crate) async fn restore_locked(
    tx: &mut PgConnection,
    snapshot: &Snapshot,
    live: bool,
) -> Result<()> {
    let binding = &snapshot.binding;
    if !live {
        let result = sqlx::query(
            "INSERT INTO public.session_stores(store_id,import_sha256,applied_seq)
         VALUES ($1,$2,$3) ON CONFLICT(store_id) DO NOTHING",
        )
        .bind(&binding.store_id)
        .bind(&binding.import_sha256)
        .bind(binding.applied_seq)
        .execute(&mut *tx)
        .await?;
        if result.rows_affected() == 1 {
            catalog::insert_pg(tx, &binding.store_id, &snapshot.tables).await?;
            catalog::insert_execution_pg(tx, &binding.store_id, &snapshot.tables).await?;
            execution::restore(tx, &binding.store_id, &snapshot.tables, false).await?;
        }
    }
    match_namespace(tx, snapshot).await?;
    // A repeated restore discards derived state as well. Search becomes
    // current only after the owner has re-indexed the restored source bytes.
    for statement in [
        "DELETE FROM public.review_storage_search_snapshots WHERE store_id=$1",
        "DELETE FROM public.review_storage_search_segments WHERE store_id=$1",
        "DELETE FROM public.review_storage_search_applied WHERE store_id=$1",
        "DELETE FROM public.review_storage_projection_events_v1 WHERE database_id=$1",
        "DELETE FROM public.review_storage_projection_cursors_v1 WHERE database_id=$1",
    ] {
        sqlx::query(statement)
            .bind(&binding.store_id)
            .execute(&mut *tx)
            .await?;
    }
    Ok(())
}

#[cfg(test)]
pub(crate) mod fixture {
    use super::*;
    use native::Owner;

    pub(crate) async fn capture(pg: &PgPool, id: &str) -> Result<Vec<u8>> {
        let owner = Owner::fresh(id.parse()?)?;
        let mut pin = ExecutionPin::acquire(pg, id).await?;
        let mut tx = pin.read().await?;
        let image = native::capture_locked(&mut tx, &owner).await?;
        tx.rollback().await?;
        let bytes = serde_json::to_vec(&image)?;
        pin.confirm().await?;
        pin.release().await?;
        Ok(bytes)
    }

    pub(crate) async fn verify(
        pg: &PgPool,
        id: &str,
        bytes: &[u8],
        digest: &str,
    ) -> Result<Snapshot> {
        ensure!(sha256_hex(bytes) == digest, "execution_component_corrupt");
        let image: Snapshot = serde_json::from_slice(bytes)?;
        image.check_inventory()?;
        native::validate(&image, &Owner::fresh(id.parse()?)?)?;
        verify_temporary(pg, &image).await?;
        Ok(image)
    }

    pub(crate) async fn restore(pg: &PgPool, image: &Snapshot) -> Result<()> {
        let mut tx = pg.begin().await?;
        lock(&mut tx, &image.binding.store_id).await?;
        restore_locked(&mut tx, image, false).await?;
        tx.commit().await?;
        Ok(())
    }
}

#[cfg(test)]
#[path = "backup_tests.rs"]
mod tests;
