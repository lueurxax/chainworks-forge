use anyhow::{ensure, Context, Result};
use chrono::{DateTime, Utc};
use domain::{
    approval::Approval,
    ids::{ApprovalId, RunId, StageExecutionId},
};
use sqlx::{Postgres, PgPool, Transaction};

pub use crate::session_store::authority::native::grant::{ApprovalGrant, Granted};
pub use crate::session_store::authority::native::manual_retry::{ManualRetry, Retried};
#[derive(Debug,PartialEq,Eq)]
pub struct RestoredRetry {
    pub journal_id: String,
    pub advance_work_item_id: String,
}

pub struct RestoredApproval {
    pub journal_id: String,
    pub advance_work_item_id: Option<String>,
}

pub(super) mod postgres;
#[cfg(test)]
mod postgres_tests;

/// Read the approval from the store that committed the decision. Replays
/// must not depend on the local approval inbox catching up.
pub async fn approval(pool: &PgPool, id: ApprovalId) -> Result<Option<Approval>> {
    let Some(store) = postgres::owner(pool).await? else {
        return super::approvals::find_by_id(pool, id).await;
    };
    let row: Option<Approval> =
        postgres::by_key(&store, "control_approvals", &id.to_string()).await?;
    ensure!(
        row.as_ref().is_none_or(|a| a.id == id),
        "operator_approval_mismatch"
    );
    Ok(row)
}

/// Only a durable, still-pending manual gate can suppress startup catch-up.
/// The decision transaction supplies its own continuation when it commits.
pub async fn waiting_for_operator(pool: &PgPool, run: RunId) -> Result<bool> {
    let Some(mut tx) = crate::session_store::authority::native::begin(pool).await? else {
        return Ok(false);
    };
    let waiting = crate::review_storage::bounded(
        sqlx::query_scalar(include_str!("command_journal/waiting_gate.sql"))
            .bind(&tx.id)
            .bind(run.to_string())
            .fetch_one(&mut *tx.pg),
    )
    .await?;
    tx.pg.rollback().await?;
    Ok(waiting)
}

pub async fn pending_approval(
    pool: &PgPool,
    run: RunId,
    stage: &str,
) -> Result<Option<Approval>> {
    if let Some(store) = postgres::owner(pool).await? {
        return postgres::pending_approval(&store, &run.to_string(), stage).await;
    }
    super::approvals::find_pending_by_run_stage(pool, run, stage).await
}

/// A compatibility request can name only the run and stage. A replay must
/// resolve to the original decision even if a later attempt is pending.
pub async fn approval_for_request(
    pool: &PgPool,
    principal: &str,
    request: &str,
    run: RunId,
    stage: &str,
) -> Result<Option<Approval>> {
    if let Some(lease) =
        super::command_idempotency::find_active_by_request(pool, principal, request).await?
    {
        ensure!(
            lease.command == "approvals.resolve",
            "REQUEST_INTENT_MISMATCH: different command"
        );
        if lease.lease_state == "committed" {
            let outcome: serde_json::Value = serde_json::from_str(
                lease
                    .outcome_json
                    .as_deref()
                    .context("IDEMPOTENCY_REPLAY_CORRUPT: missing approval receipt")?,
            )?;
            let id: ApprovalId = outcome["approval_id"]
                .as_str()
                .context("IDEMPOTENCY_REPLAY_CORRUPT: missing approval")?
                .parse()?;
            let row = approval(pool, id)
                .await?
                .context("IDEMPOTENCY_REPLAY_CORRUPT: missing decision")?;
            ensure!(
                row.run_id == run && row.stage_id == stage,
                "REQUEST_INTENT_MISMATCH: different gate"
            );
            return Ok(Some(row));
        }
    }
    pending_approval(pool, run, stage).await
}

#[derive(serde::Deserialize)]
pub struct RetryTarget {
    pub id: StageExecutionId,
    pub run_id: RunId,
    pub stage_id: String,
}

pub async fn retry_target(pool: &PgPool, id: StageExecutionId) -> Result<Option<RetryTarget>> {
    if let Some(store) = postgres::owner(pool).await? {
        let row: Option<RetryTarget> =
            postgres::by_key(&store, "control_stage_executions", &id.to_string()).await?;
        ensure!(
            row.as_ref().is_none_or(|a| a.id == id),
            "operator_stage_mismatch"
        );
        return Ok(row);
    }
    Ok(super::stages::find_by_id(pool, id)
        .await?
        .map(|stage| RetryTarget {
            id: stage.id,
            run_id: stage.run_id,
            stage_id: stage.stage_id,
        }))
}

#[derive(serde::Deserialize)]
struct JournalLink {
    id: String,
    payload_json: String,
    request_id: Option<String>,
    caller_principal_id: Option<String>,
    run_id: Option<String>,
    command_type: String,
    result_status: String,
}

/// A lease with a lost reply must point to a successful operation by the
/// requesting principal in this store. Never infer success from a local row.
pub async fn verify_operator_replay(
    pool: &PgPool,
    id: &str,
    principal: &str,
    run: RunId,
    command_type: &str,
    caller_request: Option<&str>,
) -> Result<()> {
    let Some(store) = postgres::owner(pool).await? else {
        return Ok(());
    };
    let row: JournalLink = postgres::by_key(&store, "control_command_journal", id)
        .await?
        .context("IDEMPOTENCY_REPLAY_CORRUPT: command journal missing")?;
    ensure!(
        row.id == id
            && row.caller_principal_id.as_deref() == Some(principal)
            && row.run_id.as_deref() == Some(run.to_string().as_str())
            && row.command_type == command_type
            && row.result_status == "completed",
        "IDEMPOTENCY_REPLAY_CORRUPT: command journal mismatch"
    );
    // The transport request_id can change after a disconnect. The
    // idempotency key lives in the journaled command itself.
    if let Some(request) = caller_request {
        let payload: serde_json::Value = serde_json::from_str(&row.payload_json)
            .context("IDEMPOTENCY_REPLAY_CORRUPT: invalid journaled command")?;
        ensure!(
            payload[command_type]["request_id"] == request,
            "IDEMPOTENCY_REPLAY_CORRUPT: wrong command request"
        );
    }
    Ok(())
}

/// Record a command invocation in the command journal.
///
/// The journal is a write-once audit trail; entries are never mutated after
/// the initial insert — they are closed by `complete_entry` or `fail_entry`.
///
/// `request_id` is the P042 §9.3 correlation id attached to the inbound
/// request by the `X-Request-ID` middleware. `None` for MCP-stdio mode
/// (which has no HTTP envelope) and for legacy callers that bypass the
/// middleware; all HTTP-born commands carry a populated value.
pub async fn record(
    pool: &PgPool,
    id: &str,
    command_type: &str,
    payload_json: &str,
    run_id: Option<&str>,
    created_at: DateTime<Utc>,
    caller_surface: Option<&str>,
    caller_principal_id: Option<&str>,
    caller_principal_class: Option<&str>,
    caller_tool: Option<&str>,
    request_id: Option<&str>,
    caller_class: Option<&str>,
    mcp_idempotency_key: Option<&str>,
    boundary_row_id: Option<&str>,
) -> Result<()> {
    crate::execute_repository_write!(
        pool,
        "command_journal.record",
        sqlx::query(
        r#"INSERT INTO command_journal (id, command_type, payload_json, result_status, run_id, created_at, caller_surface, caller_principal_id, caller_principal_class, caller_tool, request_id, caller_class, mcp_idempotency_key, boundary_row_id)
           VALUES ($1, $2, $3, 'pending', $4, $5, $6, $7, $8, $9, $10, $11, $12, $13)"#,
    )
        .bind(id)
        .bind(command_type)
        .bind(payload_json)
        .bind(run_id)
        .bind(created_at.to_rfc3339())
        .bind(caller_surface)
        .bind(caller_principal_id)
        .bind(caller_principal_class)
        .bind(caller_tool)
        .bind(request_id)
        .bind(caller_class)
        .bind(mcp_idempotency_key)
        .bind(boundary_row_id)
    )
    .context("record command journal entry")?;
    Ok(())
}

pub async fn record_tx(
    tx: &mut Transaction<'_, Postgres>,
    id: &str,
    command_type: &str,
    payload_json: &str,
    run_id: Option<&str>,
    created_at: DateTime<Utc>,
    caller_surface: Option<&str>,
    caller_principal_id: Option<&str>,
    caller_principal_class: Option<&str>,
    caller_tool: Option<&str>,
    request_id: Option<&str>,
    caller_class: Option<&str>,
    mcp_idempotency_key: Option<&str>,
    boundary_row_id: Option<&str>,
) -> Result<()> {
    sqlx::query(
        r#"INSERT INTO command_journal (id, command_type, payload_json, result_status, run_id, created_at, caller_surface, caller_principal_id, caller_principal_class, caller_tool, request_id, caller_class, mcp_idempotency_key, boundary_row_id)
           VALUES ($1, $2, $3, 'pending', $4, $5, $6, $7, $8, $9, $10, $11, $12, $13)"#,
    )
    .bind(id)
    .bind(command_type)
    .bind(payload_json)
    .bind(run_id)
    .bind(created_at.to_rfc3339())
    .bind(caller_surface)
    .bind(caller_principal_id)
    .bind(caller_principal_class)
    .bind(caller_tool)
    .bind(request_id)
    .bind(caller_class)
    .bind(mcp_idempotency_key)
    .bind(boundary_row_id)
    .execute(&mut **tx)
    .await
    .context("record command journal entry")?;
    Ok(())
}

/// Look up a journal entry's `request_id` (§9.3 cross-surface
/// correlation test helper).
pub async fn find_request_id(pool: &PgPool, id: &str) -> Result<Option<String>> {
    if let Some(store) = postgres::owner(pool).await? {
        let row: Option<JournalLink> =
            postgres::by_key(&store, "control_command_journal", id).await?;
        ensure!(
            row.as_ref().is_none_or(|r| r.id == id),
            "operator_journal_mismatch"
        );
        return Ok(row.and_then(|r| r.request_id));
    }
    let row: Option<(Option<String>,)> =
        sqlx::query_as("SELECT request_id FROM command_journal WHERE id = $1")
            .bind(id)
            .fetch_optional(pool)
            .await
            .context("find journal request_id")?;
    Ok(row.and_then(|(request_id,)| request_id))
}

/// Look up the first completed command_journal entry by mcp_idempotency_key.
/// Used for committed-unack recovery: when the idempotency record is still a
/// pending sentinel after timeout, this confirms whether the command actually
/// committed so the caller can return a recovery response instead of an error.
pub async fn find_committed_by_idempotency_key(
    pool: &PgPool,
    idempotency_key: &str,
) -> Result<Option<String>> {
    if let Some(store) = postgres::owner(pool).await? {
        return postgres::completed_journal(&store, idempotency_key).await;
    }
    let row: Option<(String,)> = sqlx::query_as(
        "SELECT id FROM command_journal WHERE mcp_idempotency_key = $1 AND result_status = 'completed' LIMIT 1",
    )
    .bind(idempotency_key)
    .fetch_optional(pool)
    .await
    .context("find_committed_by_idempotency_key")?;
    Ok(row.map(|(id,)| id))
}

/// Mark a journal entry as successfully completed.
pub async fn complete_entry(
    pool: &PgPool,
    id: &str,
    completed_at: DateTime<Utc>,
) -> Result<()> {
    crate::execute_repository_write!(
        pool,
        "command_journal.complete_entry",
        sqlx::query(
        "UPDATE command_journal SET result_status = 'completed', completed_at = $1 WHERE id = $2",
    )
        .bind(completed_at.to_rfc3339())
        .bind(id)
    )
    .context("complete command journal entry")?;
    Ok(())
}

pub async fn complete_entry_tx(
    tx: &mut Transaction<'_, Postgres>,
    id: &str,
    completed_at: DateTime<Utc>,
) -> Result<()> {
    sqlx::query(
        "UPDATE command_journal SET result_status = 'completed', completed_at = $1 WHERE id = $2",
    )
    .bind(completed_at.to_rfc3339())
    .bind(id)
    .execute(&mut **tx)
    .await
    .context("complete command journal entry")?;
    Ok(())
}

/// Mark a journal entry as failed with an error message.
pub async fn fail_entry(
    pool: &PgPool,
    id: &str,
    completed_at: DateTime<Utc>,
    error: &str,
) -> Result<()> {
    crate::execute_repository_write!(
        pool,
        "command_journal.fail_entry",
        sqlx::query(
        "UPDATE command_journal SET result_status = 'failed', completed_at = $1, error = $2 WHERE id = $3",
    )
        .bind(completed_at.to_rfc3339())
        .bind(error)
        .bind(id)
    )
    .context("fail command journal entry")?;
    Ok(())
}

pub async fn fail_entry_tx(
    tx: &mut Transaction<'_, Postgres>,
    id: &str,
    completed_at: DateTime<Utc>,
    error: &str,
) -> Result<()> {
    sqlx::query(
        "UPDATE command_journal SET result_status = 'failed', completed_at = $1, error = $2 WHERE id = $3",
    )
    .bind(completed_at.to_rfc3339())
    .bind(error)
    .bind(id)
    .execute(&mut **tx)
    .await
    .context("fail command journal entry")?;
    Ok(())
}
