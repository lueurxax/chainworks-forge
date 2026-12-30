//! Single-owner mutations. Distinct sessions can commit in parallel. Keep
//! publication of a committed row ordered with respect to the same key.
use super::{catalog, get, ProcessIdentity, Store};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use sqlx::{AssertSqlSafe, PgPool};
use std::collections::{hash_map::DefaultHasher, BTreeSet};
use std::hash::{Hash, Hasher};
use std::sync::{atomic::Ordering, Arc};

pub(crate) struct Mutation {
    table: &'static str,
    data: Value,
    mode: Mode,
}
enum Mode {
    Insert(&'static str),
    Update(&'static str, &'static str),
}

pub(crate) fn insert(table: &'static str, data: Value) -> Mutation {
    Mutation {
        table,
        data,
        mode: Mode::Insert(""),
    }
}
pub(crate) fn update(
    table: &'static str,
    data: Value,
    fields: &'static str,
    condition: &'static str,
) -> Mutation {
    Mutation {
        table,
        data,
        mode: Mode::Update(fields, condition),
    }
}

impl Mutation {
    fn stripe(&self) -> usize {
        let mut h = DefaultHasher::new();
        self.table.hash(&mut h);
        for col in catalog::keys(self.table).split(',') {
            self.data[col].hash(&mut h);
        }
        (h.finish() % 256) as usize
    }
    fn sql(&self) -> String {
        let table = self.table;
        let row = format!("jsonb_populate_record(NULL::public.{table},$2::jsonb) n");
        let body = match self.mode {
            Mode::Insert(conflict) => {
                let cols = catalog::columns(table);
                format!("INSERT INTO public.{table} AS t(store_id,{cols}) SELECT $1,{cols} FROM {row} {conflict}")
            }
            Mode::Update(fields, condition) => {
                let key = catalog::keys(table)
                    .split(',')
                    .map(|c| format!("t.{c}=n.{c}"))
                    .collect::<Vec<_>>()
                    .join(" AND ");
                format!("UPDATE public.{table} t SET {fields} FROM {row} WHERE t.store_id=$1 AND {key} {condition}")
            }
        };
        format!("{body} RETURNING (to_jsonb(t)-'store_id')::text")
    }
}

pub(crate) async fn write(pool: &PgPool, mutations: Vec<Mutation>) -> Result<bool> {
    let store = get(pool).context("session_store_missing")?;
    write_owned(&store,mutations).await
}

/// Keep the owner alive until a cancelled request has a definitive result or fence.
pub(super) async fn write_owned(store: &Arc<Store>, mutations: Vec<Mutation>) -> Result<bool> {
    let store = store.clone();
    tokio::spawn(async move {
        let _admission = store.publication_read().await;
        super::authority::native::require_confirmed(&store)?;
        finish_write(&store, mutations).await
    })
    .await?
}

/// Nothing is durable before COMMIT is sent. A deadline in that phase has a
/// known outcome: the dropped transaction rolls back and the same owner keeps
/// serving. The caller still sees this write as failed; nothing replays it here.
/// Only an unanswered COMMIT leaves the outcome unknown.
async fn finish_write(store: &Arc<Store>, mutations: Vec<Mutation>) -> Result<bool> {
    let deadline = crate::review_storage::REMOTE_DEADLINE;
    let prepared = tokio::time::timeout(deadline, prepare(store, mutations))
        .await
        .context("session_write_timeout")??;
    let Some((tx, _stripes)) = prepared else {
        return Ok(false);
    };
    let unknown = "session_commit_unknown_restart_required";
    match tokio::time::timeout(deadline, tx.commit()).await {
        Ok(Ok(())) => Ok(true),
        Ok(Err(error)) => {
            store.failed.store(true, Ordering::Release);
            Err(error).context(unknown)
        }
        Err(_) => {
            store.failed.store(true, Ordering::Release);
            anyhow::bail!(unknown)
        }
    }
}

type Prepared<'a> = (
    sqlx::Transaction<'static, sqlx::Postgres>,
    Vec<tokio::sync::MutexGuard<'a, ()>>,
);

/// Execute every mutation and keep its stripes locked for the commit.
/// `None` means that a row no longer matched and nothing was changed.
async fn prepare(store: &Store, mutations: Vec<Mutation>) -> Result<Option<Prepared<'_>>> {
    let stripes: BTreeSet<_> = mutations.iter().map(Mutation::stripe).collect();
    let mut guards = Vec::with_capacity(stripes.len());
    for idx in stripes {
        guards.push(store.stripes[idx].lock().await);
    }
    ensure!(
        !store.failed.load(Ordering::Acquire),
        "session_store_restart_required"
    );
    let mut tx = store.pg.begin().await?;
    sqlx::query(
        "SELECT pg_advisory_xact_lock_shared(hashtextextended(s.store_id,0))
              FROM public.session_stores s JOIN public.execution_frontiers f USING(store_id)
              WHERE s.store_id=$1 AND s.import_sha256=$2 AND f.applied_seq = $3
                AND current_setting('synchronous_commit')='on'
                AND NOT EXISTS(SELECT 1 FROM public.publication_guards q
                     WHERE q.store_id=s.store_id AND q.relation='review_source_quarantine')",
    )
    .bind(&store.id)
    .bind(&store.digest)
    .bind(store.execution_confirmed())
    .fetch_one(&mut *tx)
    .await
    .context("session_store_unavailable")?;
    for m in mutations {
        let row: Option<String> = sqlx::query_scalar(AssertSqlSafe(m.sql()))
            .bind(&store.id)
            .bind(m.data.to_string())
            .fetch_optional(&mut *tx)
            .await?;
        let Some(row) = row else {
            tx.rollback().await?;
            return Ok(None);
        };
        let _:Value = serde_json::from_str(&row)?;
    }
    Ok(Some((tx, guards)))
}

pub(crate) fn register_provider(
    id: &str,
    run: &str,
    execution: Option<&str>,
    provider: &str,
    process: Option<&ProcessIdentity>,
    live: bool,
    allow_reuse: bool,
) -> Mutation {
    let now = chrono::Utc::now().to_rfc3339();
    let mut m = insert(
        "provider_sessions",
        json!({
            "provider_session_id":id,"run_id":run,"agent_execution_id":execution,"provider":provider,
            "lifecycle_state":if live{"live"}else{"registered"},"process_fate":"running",
            "process_id":process.map(|p|p.id),"process_start_identity":process.map(|p|&p.start),
            "created_at":now,"updated_at":now
        }),
    );
    if allow_reuse {
        m.mode = Mode::Insert(if live {
            // A session whose process ended can be opened again by a new one.
            // A held process fate is not overwritten.
            "ON CONFLICT(store_id,provider_session_id) DO UPDATE SET lifecycle_state='live',updated_at=EXCLUDED.updated_at,
               process_fate='running',process_fate_updated_at=NULL,
               process_id=EXCLUDED.process_id,process_start_identity=EXCLUDED.process_start_identity
             WHERE t.run_id=EXCLUDED.run_id AND t.provider=EXCLUDED.provider AND (
               (t.process_fate='running' AND t.lifecycle_state IN ('registered','launch_handshake','live')) OR
               (t.process_fate='absent_verified' AND t.lifecycle_state IN
                 ('self_exit_observed','terminated_graceful','terminated_by_kill','orphan_settled')))"
        } else {
            "ON CONFLICT(store_id,provider_session_id) DO UPDATE SET provider=t.provider
             WHERE t.run_id=EXCLUDED.run_id AND t.provider=EXCLUDED.provider"
        });
    }
    m
}

#[cfg(test)]
#[path = "direct_tests.rs"]
mod tests;
