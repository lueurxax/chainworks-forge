//! Control facts required for a native publication. Only the daemon can
//! originate these changes through the ordered command frontier.
use super::native;
use crate::{
    repos::{execution_source_scopes::ScopeRecord, workflow_outputs::OutputError},
    review_storage::{Route, StorageError},
};
use anyhow::{Result, ensure};
use domain::ids::RunId;
use sqlx::{AssertSqlSafe, Row, PgConnection, PgPool, postgres::PgRow};

pub(crate) async fn route(pool: &PgPool, run: RunId) -> Result<Route> {
    let store = super::get(pool).ok_or(StorageError::Unavailable)?;
    let _admission = native::publication_read(pool).await;
    super::confirm(pool).await?;
    route_for_store(&store,run).await
}

pub(crate) async fn route_for_store(store:&crate::session_store::Store, run:RunId)->Result<Route> {
    read_route(&store.pg, store, run).await
}

pub(crate) async fn route_in_transaction(tx: &mut native::Tx, run: RunId) -> Result<Route> {
    let store = tx.owner_store();
    read_route(&mut *tx.pg, &store, run).await
}

async fn read_route<'e>(
    executor: impl sqlx::Executor<'e, Database = sqlx::Postgres>,
    store: &crate::session_store::Store,
    run: RunId,
) -> Result<Route> {
    native::require_confirmed(store)?;
    let row:String=sqlx::query_scalar("SELECT g.facts::TEXT FROM public.publication_guards g
        JOIN public.session_stores s USING(store_id) JOIN public.execution_frontiers f USING(store_id)
        WHERE g.store_id=$1 AND g.relation='review_storage_routes' AND g.identity=$2
        AND s.import_sha256=$3 AND f.applied_seq>=$4 AND NOT EXISTS
        (SELECT 1 FROM public.publication_guards q WHERE q.store_id=g.store_id AND q.relation='review_source_quarantine')")
        .bind(&store.id).bind(run.to_string()).bind(&store.digest).bind(store.execution_confirmed())
        .fetch_optional(executor).await?.ok_or(StorageError::Unavailable)?;
    Ok(serde_json::from_str(&row)?)
}

pub(crate) async fn active(
    tx: &mut native::Tx,
    run: RunId,
    stage: &str,
    agent: &str,
    scope: Option<&ScopeRecord>,
) -> Result<PgRow> {
    let rows = sqlx::query(include_str!("active.sql"))
        .bind(&tx.id)
        .bind(run.to_string())
        .bind(stage)
        .bind(agent)
        .bind(scope.map(|s| s.scope_id()))
        .fetch_all(&mut *tx.pg)
        .await?;
    ensure!(rows.len() == 1, OutputError::Scope);
    let row = rows.into_iter().next().ok_or(OutputError::Scope)?;
    if let Some(record) = scope {
        record.require_custody(tx).await?;
        let active = record.active();
        let facts = active.facts();
        let recorded: serde_json::Value =
            serde_json::from_str(row.try_get("execution_facts_json")?)?;
        ensure!(
            serde_json::to_value(facts)? == recorded
                && facts.run_id == run
                && facts.stage_execution_id == stage
                && facts.agent_execution_id == agent
                && facts.work_item_id == row.try_get::<&str, _>("work_item_id")?
                && facts.attempt_count == row.try_get::<i64, _>("attempt_count")?
                && facts.stage_id == row.try_get::<&str, _>("stage_id")?
                && facts.agent_id == row.try_get::<&str, _>("agent_id")?
                && facts.provider == row.try_get::<&str, _>("provider")?
                && facts.idea_id == row.try_get::<&str, _>("idea_id")?
                && facts.claimed_at == row.try_get::<&str, _>("claimed_at")?
                && facts.session_generation_id.as_deref()
                    == row.try_get::<Option<&str>, _>("current_session_generation_id")?
                && facts.approval_granted == row.try_get::<bool, _>("approval_granted")?
                && facts.workflow_sha256 == row.try_get::<&str, _>("workflow_sha256")?
                && facts.catalog_sha256 == row.try_get::<&str, _>("catalog_sha256")?
                && active.task_payload_json() == row.try_get::<&str, _>("payload_json")?,
            OutputError::Scope
        );
    }
    Ok(row)
}

/// Keep a writer from changing the local command frontier until the native
/// read has observed the corresponding durable facts. None is unbound only.
async fn read_owner(
    pool: &PgPool,
) -> Result<
    Option<(
        std::sync::Arc<super::Store>,
        tokio::sync::OwnedRwLockReadGuard<()>,
    )>,
> {
    let guard=native::publication_read(pool).await.ok_or(StorageError::Unavailable)?;
    let store = super::get(pool).ok_or(StorageError::Unavailable)?;
    native::require_known(&store)?;
    super::confirm(pool).await?;
    Ok(Some((store, guard)))
}

pub enum ProviderResultGuard {
    Inactive,
    HostInterrupted,
    Running,
}

/// Both predicates use one snapshot. A non-host claim supersession must
/// still reach the source claim check at settlement, including quarantine.
pub async fn provider_result_guard(
    pool: &PgPool,
    execution: domain::ids::AgentExecutionId,
) -> Result<Option<ProviderResultGuard>> {
    let Some((store, _guard)) = read_owner(pool).await? else {
        return Ok(None);
    };
    let (running, interrupted):(bool,bool) = crate::review_storage::bounded(
        sqlx::query_as(
            "SELECT EXISTS(SELECT 1 FROM public.publication_guards a
                       WHERE a.store_id=s.store_id AND a.relation='agent_executions'
                         AND a.identity=$3 AND a.facts->>'id'=$3 AND a.facts->>'status'='running'),
                    EXISTS(SELECT 1 FROM public.publication_guards h
                       WHERE h.store_id=s.store_id AND h.relation='host_interruption_affected_executions'
                         AND h.facts->>'agent_execution_id'=$3)
             FROM public.session_stores s JOIN public.execution_frontiers f USING(store_id)
             WHERE s.store_id=$1 AND s.import_sha256=$2 AND f.applied_seq>=$4",
        )
        .bind(&store.id)
        .bind(&store.digest)
        .bind(execution.to_string())
        .bind(store.execution_confirmed())
        .fetch_one(&store.pg),
    ).await?;
    Ok(Some(if !running {
        ProviderResultGuard::Inactive
    } else if interrupted {
        ProviderResultGuard::HostInterrupted
    } else {
        ProviderResultGuard::Running
    }))
}

/// A missing or malformed run guard must never bypass review preflight.
/// The compiler allows only the absent contract and v1.
pub async fn publication_review_context_v1(pool: &PgPool, run: RunId) -> Result<bool> {
    let Some((store, _guard)) = read_owner(pool).await? else {
        return Ok(sqlx::query_scalar(
            "SELECT COALESCE(forge.field(workflow_snapshot_json,'$.workflow.review_context_contract_version')='v1',false) FROM runs WHERE id=$1",
        )
        .bind(run.to_string())
        .fetch_one(pool)
        .await?);
    };
    let version: Option<String> = crate::review_storage::bounded(
        sqlx::query_scalar(
            "SELECT g.facts->>'context_version'
             FROM public.publication_guards g JOIN public.session_stores s USING(store_id)
             JOIN public.execution_frontiers f USING(store_id)
             WHERE g.store_id=$1 AND s.import_sha256=$2 AND f.applied_seq>=$4
               AND g.relation='runs' AND g.identity=$3 AND g.facts->>'id'=$3
               AND g.facts->'context_valid'='1'::JSONB AND g.facts ? 'context_version'",
        )
        .bind(&store.id)
        .bind(&store.digest)
        .bind(run.to_string())
        .bind(store.execution_confirmed())
        .fetch_one(&store.pg),
    )
    .await?;
    match version.as_deref() {
        Some("v1") => Ok(true),
        None => Ok(false),
        Some(_) => Err(StorageError::Integrity.into()),
    }
}
