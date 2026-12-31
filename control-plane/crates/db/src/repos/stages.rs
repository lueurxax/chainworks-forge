use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use sqlx::{Postgres, PgPool, Transaction};

use domain::ids::{RunId, StageExecutionId};
use domain::stage::{StageExecution, StageSettlementKind, StageStatus};

pub(crate) mod postgres;
use crate::session_store::transition::stage::{self, Edit};

pub use crate::session_store::transition::stage::StageCommit;
pub use crate::session_store::transition::tasks::{dispatch_claimed, independent_tasks};

/// Execute only on behalf of the leased parent. A false result denotes
/// an unbound fixture or an operation without a coordinator claim.
pub async fn complete_claimed_end(
    pool: &PgPool,
    run: &domain::run::Run,
    stage: &StageExecution,
    at: DateTime<Utc>,
) -> Result<bool> {
    Ok(commit_claimed_end(pool,run,stage,at).await?!=StageCommit::Unclaimed)
}

pub async fn commit_claimed_end(
    pool: &PgPool,
    run: &domain::run::Run,
    stage: &StageExecution,
    at: DateTime<Utc>,
) -> Result<StageCommit> {
    anyhow::ensure!(
        stage.run_id == run.id && run.current_state.as_ref().is_none_or(|id| id == &stage.stage_id),
        "stage_scope_changed"
    );
    Box::pin(stage::complete(pool, run, stage, at)).await
}

/// Close a terminal stage from the exact published invocation set.
pub async fn complete_claimed_tasks(
    pool: &PgPool,
    run: &domain::run::Run,
    stage: &StageExecution,
    invokes: &[crate::work_item::WorkItem],
    at: DateTime<Utc>,
) -> Result<StageCommit> {
    Box::pin(stage::complete_tasks(pool, run, stage, invokes, at)).await
}

/// The first claimed versioned run can publish its stage and gate together.
pub async fn enter_initial_gate(
    pool: &PgPool,
    run: &domain::run::Run,
    stage: &StageExecution,
) -> Result<Option<domain::approval::Approval>> {
    if saved_presentation(run, stage) {
        return Ok(None);
    }
    Box::pin(crate::session_store::transition::initial::paired(pool, run, stage)).await
}

/// The compact gate writer stores only the request, attempt and inbox. An
/// immutable gate also needs its presentation request, which the relational
/// approval writer creates in the same transaction.
fn saved_presentation(run: &domain::run::Run, stage: &StageExecution) -> bool {
    use domain::human_presentations::{contract_from_snapshot, PresentationContract};
    matches!(
        contract_from_snapshot(run.workflow_snapshot_json.as_deref(), &stage.stage_id),
        Ok(PresentationContract::ImmutableV1)
    )
}

pub async fn enter_claimed_gate(
    pool: &PgPool,
    run: &domain::run::Run,
    stage: &StageExecution,
    approval: &domain::approval::Approval,
) -> Result<bool> {
    if saved_presentation(run, stage) {
        return Ok(false);
    }
    Box::pin(stage::manual(pool,run,stage,approval)).await
}

pub async fn insert(pool: &PgPool, stage: &StageExecution) -> Result<()> {
    if Box::pin(stage::write(pool, Edit::Insert(stage))).await? {
        return Ok(());
    }
    let mut tx = crate::writer::begin_repository_transaction(pool, "stages.insert").await?;
    insert_tx(&mut tx, stage).await?;
    tx.commit().await?;
    Ok(())
}

pub async fn insert_tx(tx: &mut Transaction<'_, Postgres>, stage: &StageExecution) -> Result<()> {
    insert_stage_execution_query(stage)
        .execute(&mut **tx)
        .await
        .context("insert stage execution")?;
    Ok(())
}

pub(crate) const SELECT_COLS: &str = r#"id, run_id, stage_id, label, status, iteration, attempt_number,
             settlement_kind, started_at, completed_at,
             owner_agent, provider, model, stage_type,
             validation_failure_json, evidence_packet_json, recovery_snapshot_json, retry_reason"#;

async fn find_by_id_exec<'e>(
    executor: impl sqlx::Executor<'e, Database = Postgres>,
    id: StageExecutionId,
) -> Result<Option<StageExecution>> {
    let query = format!("SELECT {SELECT_COLS} FROM stage_executions WHERE id = $1");
    let row = sqlx::query(sqlx::AssertSqlSafe(query.as_str()))
        .bind(id.to_string())
        .fetch_optional(executor)
        .await
        .context("find stage execution by id")?;

    row.map(|r| parse_stage_row(&r)).transpose()
}

pub async fn find_by_id(pool: &PgPool, id: StageExecutionId) -> Result<Option<StageExecution>> {
    if let Some(store) = postgres::owner(pool).await? {
        return postgres::find_by_id(&store, id).await;
    }
    find_by_id_exec(pool, id).await
}

pub async fn find_by_id_tx(
    tx: &mut Transaction<'_, Postgres>,
    id: StageExecutionId,
) -> Result<Option<StageExecution>> {
    find_by_id_exec(&mut **tx, id).await
}

async fn list_by_run_exec<'e>(
    executor: impl sqlx::Executor<'e, Database = Postgres>,
    run_id: RunId,
) -> Result<Vec<StageExecution>> {
    let query = format!(
        "SELECT {SELECT_COLS} FROM stage_executions WHERE run_id = $1 ORDER BY started_at ASC, id ASC"
    );
    let rows = sqlx::query(sqlx::AssertSqlSafe(query.as_str()))
        .bind(run_id.to_string())
        .fetch_all(executor)
        .await
        .context("list stage executions by run")?;

    rows.iter().map(|r| parse_stage_row(r)).collect()
}

pub async fn list_by_run(pool: &PgPool, run_id: RunId) -> Result<Vec<StageExecution>> {
    if let Some(store) = postgres::owner(pool).await? {
        return postgres::list_by_run(&store, run_id).await;
    }
    list_by_run_exec(pool, run_id).await
}

pub async fn list_by_run_tx(
    tx: &mut Transaction<'_, Postgres>,
    run_id: RunId,
) -> Result<Vec<StageExecution>> {
    list_by_run_exec(&mut **tx, run_id).await
}

/// Transition selection uses the insertion ordinal for equally timed attempts.
/// The public stage list instead uses the stage execution identifier.
pub async fn latest_transition_source(
    pool: &PgPool,
    run: RunId,
    state: &str,
) -> Result<Option<StageExecution>> {
    if let Some(store) = postgres::owner(pool).await? {
        return postgres::latest_transition_source(&store, run, state).await;
    }
    let id: Option<String> = sqlx::query_scalar(
        "SELECT id FROM stage_executions WHERE run_id=$1 AND stage_id=$2
         ORDER BY iteration DESC,attempt_number DESC,started_at DESC,rowid DESC LIMIT 1",
    )
    .bind(run.to_string())
    .bind(state)
    .fetch_optional(pool)
    .await
    .context("select latest transition source")?;
    let Some(id) = id else {
        return Ok(None);
    };
    let stage = find_by_id(pool, id.parse()?)
        .await?
        .context("transition stage missing")?;
    anyhow::ensure!(
        stage.run_id == run && stage.stage_id == state,
        "stage_scope_mismatch"
    );
    Ok(Some(stage))
}

pub async fn update_status(
    pool: &PgPool,
    id: StageExecutionId,
    status: StageStatus,
) -> Result<()> {
    if Box::pin(stage::write(pool, Edit::Status(id, &status))).await? {
        return Ok(());
    }
    let mut tx = crate::writer::begin_repository_transaction(pool, "stages.update_status").await?;
    update_status_tx(&mut tx, id, status).await?;
    tx.commit().await?;
    Ok(())
}

/// Whether this gate attempt is not yet entered and its gate has no open
/// request. A targeted retry may name an attempt with a newer sibling, so the
/// caller keeps the choice of attempt.
pub async fn awaits_gate_request_tx(
    tx: &mut Transaction<'_, Postgres>,
    id: StageExecutionId,
) -> Result<bool> {
    sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM stage_executions s WHERE s.id=$1
           AND s.status IN ('pending','running') AND s.completed_at IS NULL
           AND NOT EXISTS (SELECT 1 FROM approvals a WHERE a.run_id=s.run_id
                           AND a.stage_id=s.stage_id AND a.decision IN ('pending','requested')))",
    )
    .bind(id.to_string())
    .fetch_one(&mut **tx)
    .await
    .context("recheck manual gate attempt")
}

pub async fn update_status_tx(
    tx: &mut Transaction<'_, Postgres>,
    id: StageExecutionId,
    status: StageStatus,
) -> Result<()> {
    let id_str = id.to_string();
    let status_str = status.to_string();
    sqlx::query(r#"UPDATE stage_executions SET status = $1 WHERE id = $2"#)
        .bind(status_str)
        .bind(id_str)
        .execute(&mut **tx)
        .await
        .context("update stage execution status")?;
    Ok(())
}

pub async fn settle(
    pool: &PgPool,
    id: StageExecutionId,
    kind: StageSettlementKind,
    at: DateTime<Utc>,
) -> Result<()> {
    if Box::pin(stage::write(pool, Edit::Settle(id, &kind, at))).await? {
        return Ok(());
    }
    let mut tx = crate::writer::begin_repository_transaction(pool, "stages.settle").await?;
    settle_tx(&mut tx, id, kind, at).await?;
    tx.commit().await?;
    Ok(())
}

pub async fn settle_tx(
    tx: &mut Transaction<'_, Postgres>,
    id: StageExecutionId,
    kind: StageSettlementKind,
    at: DateTime<Utc>,
) -> Result<()> {
    let id_str = id.to_string();
    let kind_str = kind.to_string();
    let at_str = at.to_rfc3339();
    let status = match kind {
        StageSettlementKind::Completed => StageStatus::Completed.to_string(),
        StageSettlementKind::Skipped => StageStatus::Skipped.to_string(),
        StageSettlementKind::Failed => StageStatus::Failed.to_string(),
    };

    sqlx::query(
        r#"UPDATE stage_executions SET status = $1, settlement_kind = $2, completed_at = $3 WHERE id = $4"#,
    )
    .bind(status)
    .bind(kind_str)
    .bind(at_str)
    .bind(id_str)
    .execute(&mut **tx)
    .await
    .context("settle stage execution")?;
    Ok(())
}

pub async fn settle_with_terminal_reason_tx(
    tx: &mut Transaction<'_, Postgres>,
    id: StageExecutionId,
    kind: StageSettlementKind,
    at: DateTime<Utc>,
    terminal_reason: &str,
) -> Result<()> {
    let id_str = id.to_string();
    let kind_str = kind.to_string();
    let at_str = at.to_rfc3339();
    let status = match kind {
        StageSettlementKind::Completed => StageStatus::Completed.to_string(),
        StageSettlementKind::Skipped => StageStatus::Skipped.to_string(),
        StageSettlementKind::Failed => StageStatus::Failed.to_string(),
    };

    sqlx::query(
        r#"UPDATE stage_executions
           SET status = $1, settlement_kind = $2, completed_at = $3, terminal_reason = $4
           WHERE id = $5"#,
    )
    .bind(status)
    .bind(kind_str)
    .bind(at_str)
    .bind(terminal_reason)
    .bind(id_str)
    .execute(&mut **tx)
    .await
    .context("settle stage execution with terminal reason")?;
    Ok(())
}

pub async fn update_validation_failure_json(
    pool: &PgPool,
    id: StageExecutionId,
    validation_failure_json: &str,
) -> Result<()> {
    let mut tx = crate::writer::begin_repository_transaction(
        pool,
        "stages.update_validation_failure_json",
    )
    .await?;
    update_validation_failure_json_tx(&mut tx, id, validation_failure_json).await?;
    tx.commit().await?;
    Ok(())
}

pub async fn update_validation_failure_json_tx(
    tx: &mut Transaction<'_, Postgres>,
    id: StageExecutionId,
    validation_failure_json: &str,
) -> Result<()> {
    sqlx::query(r#"UPDATE stage_executions SET validation_failure_json = $1 WHERE id = $2"#)
        .bind(validation_failure_json)
        .bind(id.to_string())
        .execute(&mut **tx)
        .await
        .context("update stage validation failure json (tx)")?;
    Ok(())
}

pub async fn update_recovery_snapshot_json(
    pool: &PgPool,
    id: StageExecutionId,
    recovery_snapshot_json: &str,
) -> Result<()> {
    crate::execute_repository_write!(
        pool,
        "stages.update_recovery_snapshot_json",
        sqlx::query(r#"UPDATE stage_executions SET recovery_snapshot_json = $1 WHERE id = $2"#)
            .bind(recovery_snapshot_json)
            .bind(id.to_string())
    )
    .context("update stage recovery snapshot json")?;
    Ok(())
}

pub async fn update_evidence_packet_json(
    pool: &PgPool,
    id: StageExecutionId,
    evidence_packet_json: &str,
) -> Result<()> {
    crate::execute_repository_write!(
        pool,
        "stages.update_evidence_packet_json",
        sqlx::query(r#"UPDATE stage_executions SET evidence_packet_json = $1 WHERE id = $2"#)
            .bind(evidence_packet_json)
            .bind(id.to_string())
    )
    .context("update stage evidence packet json")?;
    Ok(())
}

include!(concat!(env!("OUT_DIR"), "/record-adapters/stages.rs"));
