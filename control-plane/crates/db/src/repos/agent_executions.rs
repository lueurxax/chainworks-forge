use anyhow::{anyhow, Context, Result};
use chrono::{DateTime, Utc};
use sqlx::{Row, Postgres, PgPool, Transaction};

use domain::agent::{AgentExecution, AgentStatus};
use domain::ids::{AgentExecutionId, RunId, StageExecutionId};
use domain::provider::ProviderFamily;
use domain::xcode_runtime::{XcodeRuntimeObservation, XcodeRuntimeObservationUpdate};

use crate::writer::begin_registered_immediate_transaction;

pub(crate) mod postgres;
pub use postgres::Attempts;
use postgres::Filter;

pub(crate) const SELECT_COLS: &str = r#"id, stage_execution_id, agent_id, provider, model, status, started_at, completed_at,
                owner_execution_lineage_id, session_lineage_id, session_generation_id, rehydrated_from_checkpoint_artifact_id,
                invocation_owner_key, session_reuse_scope, session_family_id,
                session_reuse_disposition, session_reset_reason,
                backend_profile_id, requested_mcp_extensions_json, predicted_mcp_extensions_json,
                predicted_mcp_runtime_ids_json, actual_mcp_extensions_json, actual_mcp_runtime_ids_json,
                denied_mcp_extensions_json, mcp_blocking_issues_json, actual_mcp_observation_json,
                actual_xcode_runtime_observation_json,
                mcp_session_startup_latency_ms,
                owner_kind, owner_id, lead_mediation_record_id, origin_stage_execution_id,
                total_cost_cents, input_tokens, output_tokens, cached_input_tokens,
                transcript_artifact_id,
                actual_toolchain_mapping_diagnostics_json,
                escalation_policy_id, escalation_policy_hash,
                escalation_tier_id, escalation_tier_kind_raw,
                escalation_trigger_raw, escalation_digest_version, escalation_ledger_id"#;

#[derive(Clone, Debug, PartialEq)]
pub struct RunningAgentExecution {
    pub id: AgentExecutionId,
    pub run_id: RunId,
    pub stage_id: String,
    pub stage_execution_id: StageExecutionId,
    pub provider_family: Option<String>,
    pub session_generation_id: Option<String>,
}

pub async fn insert(pool: &PgPool, exec: &AgentExecution) -> Result<()> {
    let mut tx =
        crate::writer::begin_repository_transaction(pool, "agent_executions.insert").await?;
    insert_tx(&mut tx, exec).await?;
    tx.commit().await?;
    Ok(())
}

pub async fn insert_tx(tx: &mut Transaction<'_, Postgres>, exec: &AgentExecution) -> Result<()> {
    let owner_kind = exec.owner_kind.as_deref().unwrap_or("stage_execution");
    let stage_execution_id = exec.stage_execution_id.map(|id| id.to_string());
    let owner_id = exec.owner_id.clone().or_else(|| {
        (owner_kind == "stage_execution")
            .then(|| stage_execution_id.clone())
            .flatten()
    });
    sqlx::query(
        "INSERT INTO agent_executions
         (id, stage_execution_id, agent_id, provider, provider_family, model, status, started_at, completed_at,
          owner_execution_lineage_id, session_lineage_id, session_generation_id, rehydrated_from_checkpoint_artifact_id,
          invocation_owner_key, session_reuse_scope, session_family_id,
          session_reuse_disposition, session_reset_reason,
          backend_profile_id, requested_mcp_extensions_json, predicted_mcp_extensions_json,
          predicted_mcp_runtime_ids_json, actual_mcp_extensions_json, actual_mcp_runtime_ids_json,
          denied_mcp_extensions_json, mcp_blocking_issues_json, actual_mcp_observation_json,
          actual_xcode_runtime_observation_json,
          mcp_session_startup_latency_ms,
          owner_kind, owner_id, lead_mediation_record_id, origin_stage_execution_id,
          escalation_policy_id, escalation_policy_hash,
          escalation_tier_id, escalation_tier_kind_raw,
          escalation_trigger_raw, escalation_digest_version, escalation_ledger_id)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17, $18, $19, $20, $21, $22, $23, $24, $25, $26, $27, $28, $29, $30, $31, $32, $33, $34, $35, $36, $37, $38, $39, $40)",
    )
    .bind(exec.id.to_string())
    .bind(&stage_execution_id)
    .bind(&exec.agent_id)
    .bind(&exec.provider)
    .bind(ProviderFamily::canonicalize_known_alias(&exec.provider))
    .bind(&exec.model)
    .bind(exec.status.to_string())
    .bind(exec.started_at.to_rfc3339())
    .bind(exec.completed_at.map(|d| d.to_rfc3339()))
    .bind(&exec.owner_execution_lineage_id)
    .bind(&exec.session_lineage_id)
    .bind(&exec.session_generation_id)
    .bind(&exec.rehydrated_from_checkpoint_artifact_id)
    .bind(&exec.invocation_owner_key)
    .bind(&exec.session_reuse_scope)
    .bind(&exec.session_family_id)
    .bind(&exec.session_reuse_disposition)
    .bind(&exec.session_reset_reason)
    .bind(&exec.backend_profile_id)
    .bind(&exec.requested_mcp_extensions_json)
    .bind(&exec.predicted_mcp_extensions_json)
    .bind(&exec.predicted_mcp_runtime_ids_json)
    .bind(&exec.actual_mcp_extensions_json)
    .bind(&exec.actual_mcp_runtime_ids_json)
    .bind(&exec.denied_mcp_extensions_json)
    .bind(&exec.mcp_blocking_issues_json)
    .bind(&exec.actual_mcp_observation_json)
    .bind(&exec.actual_xcode_runtime_observation_json)
    .bind(exec.mcp_session_startup_latency_ms)
    .bind(owner_kind)
    .bind(&owner_id)
    .bind(&exec.lead_mediation_record_id)
    .bind(&exec.origin_stage_execution_id)
    .bind(&exec.escalation_policy_id)
    .bind(&exec.escalation_policy_hash)
    .bind(&exec.escalation_tier_id)
    .bind(&exec.escalation_tier_kind_raw)
    .bind(&exec.escalation_trigger_raw)
    .bind(&exec.escalation_digest_version)
    .bind(&exec.escalation_ledger_id)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

pub async fn find_by_id(pool: &PgPool, id: AgentExecutionId) -> Result<Option<AgentExecution>> {
    if let Some(store) = crate::session_store::operator_owner(pool).await? {
        return Ok(postgres::read(&store, Filter::Id(id), false).await?.executions.pop());
    }
    let query = format!("SELECT {SELECT_COLS} FROM agent_executions WHERE id = $1");
    let row = sqlx::query(sqlx::AssertSqlSafe(query.as_str()))
        .bind(id.to_string())
        .fetch_optional(pool)
        .await?;

    row.map(|row| parse_agent_execution_row(&row)).transpose()
}

pub async fn find_by_id_tx(
    tx: &mut Transaction<'_, Postgres>,
    id: AgentExecutionId,
) -> Result<Option<AgentExecution>> {
    let query = format!("SELECT {SELECT_COLS} FROM agent_executions WHERE id = $1");
    let row = sqlx::query(sqlx::AssertSqlSafe(query.as_str()))
        .bind(id.to_string())
        .fetch_optional(&mut **tx)
        .await?;

    row.map(|row| parse_agent_execution_row(&row)).transpose()
}

pub async fn update_completed(
    pool: &PgPool,
    id: AgentExecutionId,
    status: AgentStatus,
    completed_at: DateTime<Utc>,
) -> Result<()> {
    let mut tx =
        crate::writer::begin_repository_transaction(pool, "agent_executions.update_completed")
            .await?;
    update_completed_tx(&mut tx, id, status, completed_at).await?;
    tx.commit().await?;
    Ok(())
}

pub async fn update_completed_tx(
    tx: &mut Transaction<'_, Postgres>,
    id: AgentExecutionId,
    status: AgentStatus,
    completed_at: DateTime<Utc>,
) -> Result<()> {
    sqlx::query("UPDATE agent_executions SET status = $1, completed_at = $2 WHERE id = $3")
        .bind(status.to_string())
        .bind(completed_at.to_rfc3339())
        .bind(id.to_string())
        .execute(&mut **tx)
        .await?;
    Ok(())
}

pub async fn update_mcp_provenance(
    pool: &PgPool,
    id: AgentExecutionId,
    backend_profile_id: Option<&str>,
    requested_mcp_extensions_json: Option<&str>,
    predicted_mcp_extensions_json: Option<&str>,
    predicted_mcp_runtime_ids_json: Option<&str>,
    denied_mcp_extensions_json: Option<&str>,
    mcp_blocking_issues_json: Option<&str>,
) -> Result<()> {
    if let Some(tx) = crate::session_store::authority::native::begin(pool).await? {
        use crate::session_store::authority::native::observations::Observation;
        return Observation::Provenance {
            backend_profile_id: backend_profile_id.map(str::to_owned),
            requested_mcp_extensions_json: requested_mcp_extensions_json.map(str::to_owned),
            predicted_mcp_extensions_json: predicted_mcp_extensions_json.map(str::to_owned),
            predicted_mcp_runtime_ids_json: predicted_mcp_runtime_ids_json.map(str::to_owned),
            denied_mcp_extensions_json: denied_mcp_extensions_json.map(str::to_owned),
            mcp_blocking_issues_json: mcp_blocking_issues_json.map(str::to_owned),
        }
        .record(tx, id)
        .await;
    }
    crate::execute_repository_write!(
        pool,
        "agent_executions.update_mcp_provenance",
        sqlx::query(
            "UPDATE agent_executions
         SET backend_profile_id = $1,
             requested_mcp_extensions_json = $2,
             predicted_mcp_extensions_json = $3,
             predicted_mcp_runtime_ids_json = $4,
             denied_mcp_extensions_json = $5,
             mcp_blocking_issues_json = $6
         WHERE id = $7",
        )
        .bind(backend_profile_id)
        .bind(requested_mcp_extensions_json)
        .bind(predicted_mcp_extensions_json)
        .bind(predicted_mcp_runtime_ids_json)
        .bind(denied_mcp_extensions_json)
        .bind(mcp_blocking_issues_json)
        .bind(id.to_string())
    )?;
    Ok(())
}

pub async fn update_mcp_actual(
    pool: &PgPool,
    id: AgentExecutionId,
    actual_mcp_extensions_json: Option<&str>,
    actual_mcp_runtime_ids_json: Option<&str>,
    actual_mcp_observation_json: Option<&str>,
    mcp_session_startup_latency_ms: Option<i64>,
) -> Result<()> {
    if let Some(tx) = crate::session_store::authority::native::begin(pool).await? {
        use crate::session_store::authority::native::observations::Observation;
        return Observation::Actual {
            actual_mcp_extensions_json: actual_mcp_extensions_json.map(str::to_owned),
            actual_mcp_runtime_ids_json: actual_mcp_runtime_ids_json.map(str::to_owned),
            actual_mcp_observation_json: actual_mcp_observation_json.map(str::to_owned),
            mcp_session_startup_latency_ms: mcp_session_startup_latency_ms,
        }
        .record(tx, id)
        .await;
    }
    crate::execute_repository_write!(
        pool,
        "agent_executions.update_mcp_actual",
        sqlx::query(
            "UPDATE agent_executions
         SET actual_mcp_extensions_json = $1,
             actual_mcp_runtime_ids_json = $2,
             actual_mcp_observation_json = $3,
             mcp_session_startup_latency_ms = $4
         WHERE id = $5",
        )
        .bind(actual_mcp_extensions_json)
        .bind(actual_mcp_runtime_ids_json)
        .bind(actual_mcp_observation_json)
        .bind(mcp_session_startup_latency_ms)
        .bind(id.to_string())
    )?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub async fn update_session_policy(
    pool: &PgPool,
    id: AgentExecutionId,
    session_lineage_id: Option<&str>,
    session_generation_id: Option<&str>,
    rehydrated_from_checkpoint_artifact_id: Option<&str>,
    invocation_owner_key: Option<&str>,
    session_reuse_disposition: Option<&str>,
    session_reset_reason: Option<&str>,
) -> Result<()> {
    crate::execute_repository_write!(
        pool,
        "agent_executions.update_session_policy",
        sqlx::query(
            "UPDATE agent_executions
         SET session_lineage_id = $1,
             session_generation_id = $2,
             rehydrated_from_checkpoint_artifact_id = $3,
             invocation_owner_key = $4,
             session_reuse_disposition = $5,
             session_reset_reason = $6
         WHERE id = $7",
        )
        .bind(session_lineage_id)
        .bind(session_generation_id)
        .bind(rehydrated_from_checkpoint_artifact_id)
        .bind(invocation_owner_key)
        .bind(session_reuse_disposition)
        .bind(session_reset_reason)
        .bind(id.to_string())
    )?;
    Ok(())
}

pub async fn append_xcode_runtime_observation(
    pool: &PgPool,
    id: AgentExecutionId,
    update: XcodeRuntimeObservationUpdate,
) -> Result<()> {
    for attempt in 0..3 {
        let mut tx = begin_registered_immediate_transaction(
            pool,
            crate::writer::class_a_operation(
                "agent_executions.append_xcode_runtime_observation",
                crate::write_class::WriteLane::CriticalBarrier,
                "agent_executions.append_xcode_runtime_observation",
            ),
            "agent_executions.append_xcode_runtime_observation",
        )
        .await?;
        let row = sqlx::query(
            "SELECT actual_xcode_runtime_observation_json FROM agent_executions WHERE id = $1",
        )
        .bind(id.to_string())
        .fetch_optional(&mut **tx)
        .await?;

        let Some(row) = row else {
            return Err(anyhow!("Agent execution not found: {id}"));
        };

        let current_json: Option<String> = row.get("actual_xcode_runtime_observation_json");
        let mut observation = current_json
            .as_deref()
            .map(|json| {
                serde_json::from_str::<XcodeRuntimeObservation>(json).unwrap_or_else(|error| {
                    tracing::error!(
                        agent_execution_id = %id,
                        error = %error,
                        "Recovering corrupt Xcode runtime observation JSON"
                    );
                    let mut observation = XcodeRuntimeObservation::default();
                    observation.record_corrupt_json_recovery(json.len());
                    observation
                })
            })
            .unwrap_or_default();

        observation.apply_update(update.clone());
        observation.apply_default_storage_bounds()?;
        let next_json = serde_json::to_string(&observation)?;

        let result = if let Some(current_json) = current_json.as_deref() {
            sqlx::query(
                "UPDATE agent_executions
                 SET actual_xcode_runtime_observation_json = $1
                 WHERE id = $2 AND actual_xcode_runtime_observation_json = $3",
            )
            .bind(&next_json)
            .bind(id.to_string())
            .bind(current_json)
            .execute(&mut **tx)
            .await?
        } else {
            sqlx::query(
                "UPDATE agent_executions
                 SET actual_xcode_runtime_observation_json = $1
                 WHERE id = $2 AND actual_xcode_runtime_observation_json IS NULL",
            )
            .bind(&next_json)
            .bind(id.to_string())
            .execute(&mut **tx)
            .await?
        };

        if result.rows_affected() == 1 {
            tx.commit().await?;
            return Ok(());
        }

        tx.rollback().await?;
        tracing::warn!(
            agent_execution_id = %id,
            attempt = attempt + 1,
            "Retrying contended Xcode runtime observation append"
        );
    }

    Err(anyhow!(
        "Failed to append Xcode runtime observation after optimistic retries: {id}"
    ))
}

/// One statement covers the exact stage attempt, runtime outcomes and
/// its invocation queue. Only historical, unbound callers use local reads.
pub async fn stage_activity(
    pool: &PgPool, run: RunId, stage: StageExecutionId,
) -> Result<Option<Attempts>> {
    let Some(store) = crate::session_store::operator_owner(pool).await? else {
        return Ok(None);
    };
    Ok(Some(postgres::read(&store, Filter::Activity(run, stage), true).await?))
}

pub async fn find_by_stage(
    pool: &PgPool,
    stage_execution_id: StageExecutionId,
) -> Result<Vec<AgentExecution>> {
    if let Some(store) = crate::session_store::operator_owner(pool).await? {
        return Ok(postgres::read(&store, Filter::Stage(stage_execution_id), false).await?.executions);
    }
    let query = format!(
        "SELECT {SELECT_COLS} FROM agent_executions WHERE stage_execution_id = $1 ORDER BY started_at ASC"
    );
    let rows = sqlx::query(sqlx::AssertSqlSafe(query.as_str()))
        .bind(stage_execution_id.to_string())
        .fetch_all(pool)
        .await?;

    rows.iter().map(parse_agent_execution_row).collect()
}

pub async fn find_by_stage_tx(
    tx: &mut Transaction<'_, Postgres>,
    stage_execution_id: StageExecutionId,
) -> Result<Vec<AgentExecution>> {
    let query = format!(
        "SELECT {SELECT_COLS} FROM agent_executions WHERE stage_execution_id = $1 ORDER BY started_at ASC"
    );
    let rows = sqlx::query(sqlx::AssertSqlSafe(query.as_str()))
        .bind(stage_execution_id.to_string())
        .fetch_all(&mut **tx)
        .await?;

    rows.iter().map(parse_agent_execution_row).collect()
}

pub async fn list_by_run(pool: &PgPool, run_id: RunId) -> Result<Vec<AgentExecution>> {
    if let Some(store) = crate::session_store::operator_owner(pool).await? {
        return Ok(postgres::read(&store, Filter::Run(run_id), false).await?.executions);
    }
    // P017: Include both stage-owned and mediation-owned executions for a run.
    let prefixed_select_cols = SELECT_COLS
        .split(',')
        .map(|col| format!("ae.{}", col.trim()))
        .collect::<Vec<_>>()
        .join(", ");
    let query = format!(
        "SELECT {prefixed_select_cols}
         FROM agent_executions ae
         LEFT JOIN stage_executions se ON se.id = ae.stage_execution_id
         LEFT JOIN lead_conflict_mediations lcm
             ON ae.owner_kind = 'lead_conflict_mediation'
             AND ae.lead_mediation_record_id = lcm.id
         WHERE se.run_id = $1 OR lcm.run_id = $2
         ORDER BY ae.started_at ASC"
    );
    let rows = sqlx::query(sqlx::AssertSqlSafe(query.as_str()))
        .bind(run_id.to_string())
        .bind(run_id.to_string())
        .fetch_all(pool)
        .await?;

    rows.iter().map(parse_agent_execution_row).collect()
}

pub async fn list_running_by_run(pool: &PgPool, run_id: RunId) -> Result<Vec<AgentExecution>> {
    if let Some(store) = crate::session_store::operator_owner(pool).await? {
        return Ok(postgres::read(&store, Filter::Running(run_id), false).await?.executions);
    }
    let prefixed_select_cols = SELECT_COLS
        .split(',')
        .map(|col| format!("ae.{}", col.trim()))
        .collect::<Vec<_>>()
        .join(", ");
    let query = format!(
        "SELECT {prefixed_select_cols}
         FROM agent_executions ae
         INNER JOIN stage_executions se ON se.id = ae.stage_execution_id
         WHERE se.run_id = $1 AND ae.status = $2
         ORDER BY ae.started_at ASC"
    );
    let rows = sqlx::query(sqlx::AssertSqlSafe(query.as_str()))
        .bind(run_id.to_string())
        .bind(AgentStatus::Running.to_string())
        .fetch_all(pool)
        .await?;

    rows.iter().map(parse_agent_execution_row).collect()
}

pub async fn list_by_run_tx(
    tx: &mut Transaction<'_, Postgres>,
    run_id: RunId,
) -> Result<Vec<AgentExecution>> {
    query_by_run(&mut **tx, run_id).await
}

/// Include both stage-owned and mediation-owned executions.
async fn query_by_run<'e>(
    reader: impl sqlx::Executor<'e, Database = Postgres>,
    run_id: RunId,
) -> Result<Vec<AgentExecution>> {
    // P017: Include both stage-owned and mediation-owned executions for a run.
    let prefixed_select_cols = SELECT_COLS
        .split(',')
        .map(|col| format!("ae.{}", col.trim()))
        .collect::<Vec<_>>()
        .join(", ");
    let query = format!(
        "SELECT {prefixed_select_cols}
         FROM agent_executions ae
         LEFT JOIN stage_executions se ON se.id = ae.stage_execution_id
         LEFT JOIN lead_conflict_mediations lcm
             ON ae.owner_kind = 'lead_conflict_mediation'
             AND ae.lead_mediation_record_id = lcm.id
         WHERE se.run_id = $1 OR lcm.run_id = $2
         ORDER BY ae.started_at ASC"
    );
    let rows = sqlx::query(sqlx::AssertSqlSafe(query.as_str()))
        .bind(run_id.to_string())
        .bind(run_id.to_string())
        .fetch_all(reader)
        .await?;

    rows.iter().map(parse_agent_execution_row).collect()
}

/// List every `agent_executions` row owned by the given mediation record,
/// ordered by `started_at` ASC (so callers can index attempts as 1..N).
///
/// API-001 (P017 R2 audit): the workflow-conflict mediation readback must
/// expose conflict-scoped execution attempts. This focused query avoids
/// the joinful `list_by_run` and returns only mediation-owned rows for a
/// single mediation, letting MCP/GraphQL build `execution_attempts`
/// without scanning the whole run.
pub async fn list_by_mediation_id(
    pool: &PgPool,
    mediation_id: &str,
) -> Result<Vec<AgentExecution>> {
    let query = format!(
        "SELECT {SELECT_COLS}
         FROM agent_executions
         WHERE owner_kind = 'lead_conflict_mediation'
           AND lead_mediation_record_id = $1
         ORDER BY started_at ASC"
    );
    let rows = sqlx::query(sqlx::AssertSqlSafe(query.as_str()))
        .bind(mediation_id)
        .fetch_all(pool)
        .await
        .context("list agent_executions by mediation_id")?;
    rows.iter().map(parse_agent_execution_row).collect()
}

pub async fn cancel_running_by_run(
    pool: &PgPool,
    run_id: RunId,
    completed_at: DateTime<Utc>,
) -> Result<()> {
    // BLK-003: Cancel both stage-owned and mediation-owned executions for the run.
    crate::execute_repository_write!(
        pool,
        "agent_executions.cancel_running_by_run",
        sqlx::query(
            "UPDATE agent_executions
         SET status = $1, completed_at = $2
         WHERE status = $3 AND (
             stage_execution_id IN (
                 SELECT id FROM stage_executions WHERE run_id = $4
             )
             OR (
                 owner_kind = 'lead_conflict_mediation'
                 AND lead_mediation_record_id IN (
                     SELECT id FROM lead_conflict_mediations WHERE run_id = $5
                 )
             )
         )",
        )
        .bind(AgentStatus::Cancelled.to_string())
        .bind(completed_at.to_rfc3339())
        .bind(AgentStatus::Running.to_string())
        .bind(run_id.to_string())
        .bind(run_id.to_string())
    )?;
    Ok(())
}

pub async fn cancel_running_by_run_tx(
    tx: &mut Transaction<'_, Postgres>,
    run_id: RunId,
    completed_at: DateTime<Utc>,
) -> Result<u64> {
    // BLK-003: Cancel both stage-owned and mediation-owned executions for the run.
    let result = sqlx::query(
        "UPDATE agent_executions
         SET status = $1, completed_at = $2
         WHERE status = $3 AND (
             stage_execution_id IN (
                 SELECT id FROM stage_executions WHERE run_id = $4
             )
             OR (
                 owner_kind = 'lead_conflict_mediation'
                 AND lead_mediation_record_id IN (
                     SELECT id FROM lead_conflict_mediations WHERE run_id = $5
                 )
             )
         )",
    )
    .bind(AgentStatus::Cancelled.to_string())
    .bind(completed_at.to_rfc3339())
    .bind(AgentStatus::Running.to_string())
    .bind(run_id.to_string())
    .bind(run_id.to_string())
    .execute(&mut **tx)
    .await?;
    Ok(result.rows_affected())
}

pub async fn cancel_running_by_stage_tx(
    tx: &mut Transaction<'_, Postgres>,
    stage_execution_id: StageExecutionId,
    completed_at: DateTime<Utc>,
) -> Result<u64> {
    let result = sqlx::query(
        "UPDATE agent_executions
         SET status = $1, completed_at = $2
         WHERE status = $3 AND stage_execution_id = $4",
    )
    .bind(AgentStatus::Cancelled.to_string())
    .bind(completed_at.to_rfc3339())
    .bind(AgentStatus::Running.to_string())
    .bind(stage_execution_id.to_string())
    .execute(&mut **tx)
    .await?;
    Ok(result.rows_affected())
}

pub async fn list_running_across_interval(
    pool: &PgPool,
    started_at: DateTime<Utc>,
    ended_at: DateTime<Utc>,
) -> Result<Vec<RunningAgentExecution>> {
    let mut tx = crate::writer::begin_repository_transaction(
        pool,
        "agent_executions.list_running_across_interval",
    )
    .await?;
    let executions = list_running_across_interval_tx(&mut tx, started_at, ended_at).await?;
    tx.commit().await?;
    Ok(executions)
}

pub async fn list_running_across_interval_tx(
    tx: &mut Transaction<'_, Postgres>,
    started_at: DateTime<Utc>,
    ended_at: DateTime<Utc>,
) -> Result<Vec<RunningAgentExecution>> {
    let rows = sqlx::query(
        r#"SELECT ae.id AS id,
                  se.run_id AS run_id,
                  se.stage_id AS stage_id,
                  ae.stage_execution_id AS stage_execution_id,
                  COALESCE(ae.provider_family, ae.provider) AS provider_family,
                  ae.session_generation_id AS session_generation_id
           FROM agent_executions ae
           INNER JOIN stage_executions se ON se.id = ae.stage_execution_id
           WHERE ae.status = $1
             AND ae.started_at <= $2
             AND (ae.completed_at IS NULL OR ae.completed_at >= $3)
           ORDER BY ae.started_at ASC, ae.id ASC"#,
    )
    .bind(AgentStatus::Running.to_string())
    .bind(ended_at.to_rfc3339())
    .bind(started_at.to_rfc3339())
    .fetch_all(&mut **tx)
    .await?;

    rows.into_iter()
        .map(|row| parse_running_agent_execution_row(&row))
        .collect()
}

/// P017 R4 / API-002: persist per-attempt cost and transcript attribution
/// for a completed `agent_executions` row. Used by the executor's
/// mediation-completion path so MCP/GraphQL `execution_attempts.cost`
/// and `transcript_ref` resolve to non-null values.
///
/// Idempotent at the row level — re-running with the same values
/// produces the same result. Stage-owned executions can also call this
/// when usage data is available.
pub async fn update_attempt_attribution_tx(
    tx: &mut Transaction<'_, Postgres>,
    id: AgentExecutionId,
    total_cost_cents: Option<i64>,
    input_tokens: Option<i64>,
    output_tokens: Option<i64>,
    cached_input_tokens: Option<i64>,
    transcript_artifact_id: Option<&str>,
) -> Result<()> {
    sqlx::query(
        "UPDATE agent_executions
         SET total_cost_cents = COALESCE($1, total_cost_cents),
             input_tokens = COALESCE($2, input_tokens),
             output_tokens = COALESCE($3, output_tokens),
             cached_input_tokens = COALESCE($4, cached_input_tokens),
             transcript_artifact_id = COALESCE($5, transcript_artifact_id)
         WHERE id = $6",
    )
    .bind(total_cost_cents)
    .bind(input_tokens)
    .bind(output_tokens)
    .bind(cached_input_tokens)
    .bind(transcript_artifact_id)
    .bind(id.to_string())
    .execute(&mut **tx)
    .await?;
    Ok(())
}

pub async fn update_attempt_attribution(
    pool: &PgPool,
    id: AgentExecutionId,
    total_cost_cents: Option<i64>,
    input_tokens: Option<i64>,
    output_tokens: Option<i64>,
    cached_input_tokens: Option<i64>,
    transcript_artifact_id: Option<&str>,
) -> Result<()> {
    let mut tx = crate::writer::begin_repository_transaction(
        pool,
        "agent_executions.update_attempt_attribution",
    )
    .await?;
    update_attempt_attribution_tx(
        &mut tx,
        id,
        total_cost_cents,
        input_tokens,
        output_tokens,
        cached_input_tokens,
        transcript_artifact_id,
    )
    .await?;
    tx.commit().await?;
    Ok(())
}

/// P066: Write the toolchain mapping diagnostics JSON document for a completed
/// execution attempt. Called by the adapter/host-executor path after mapping
/// setup completes (or fails). Idempotent — overwrites any prior value.
pub async fn update_toolchain_mapping_diagnostics(
    pool: &PgPool,
    id: AgentExecutionId,
    diagnostics_json: &str,
) -> Result<()> {
    crate::execute_repository_write!(
        pool,
        "agent_executions.update_toolchain_mapping_diagnostics",
        sqlx::query(
            "UPDATE agent_executions
         SET actual_toolchain_mapping_diagnostics_json = $1
         WHERE id = $2",
        )
        .bind(diagnostics_json)
        .bind(id.to_string())
    )?;
    Ok(())
}

include!(concat!(
    env!("OUT_DIR"),
    "/record-adapters/agent_executions.rs"
));

fn decode_provider_family(value: Option<String>) -> Option<String> {
    value
        .as_deref()
        .and_then(ProviderFamily::canonicalize_known_alias)
}
#[cfg(test)]
mod record_adapter_tests {
    use super::*;

    #[tokio::test]
    async fn canonical_decoder_preserves_legacy_columns_date_grammar_and_fault_order() {
        let pool = crate::pg_fixture::open("").await.unwrap();
        sqlx::query("INSERT INTO agent_executions
            (id, agent_id, provider, status, started_at, owner_kind, owner_id, lead_mediation_record_id)
            VALUES ('00000000-0000-0000-0000-000000000001', 'fixture', 'codex', 'running',
                    '2026-01-02T03:04:05Z', 'lead_conflict_mediation', 'fixture-owner', 'fixture-owner')")
            .execute(&pool).await.unwrap();
        let columns = sqlx::query("SELECT column_name::text AS name FROM information_schema.columns WHERE table_schema='forge' AND table_name='agent_executions' ORDER BY ordinal_position")
            .fetch_all(&pool)
            .await
            .unwrap()
            .iter()
            .map(|row| row.get::<String, _>("name"))
            .filter(|name| {
                !name.starts_with("escalation_")
                    && name != "actual_toolchain_mapping_diagnostics_json"
            })
            .collect::<Vec<_>>()
            .join(", ");
        let query = format!("SELECT {columns} FROM agent_executions");
        for (timestamp, status, failed_field) in [
            ("2026-01-02 03:04:05+0000", "running", None),
            ("invalid-date", "running", Some("started_at")),
            ("2026-01-02T03:04:05Z", "invalid-status", Some("status")),
            ("invalid-date", "invalid-status", Some("started_at")),
        ] {
            sqlx::query("UPDATE agent_executions SET started_at = $1, status = $2")
                .bind(timestamp)
                .bind(status)
                .execute(&pool)
                .await
                .unwrap();
            let row = sqlx::query(sqlx::AssertSqlSafe(query.as_str()))
                .fetch_one(&pool)
                .await
                .unwrap();
            let result = parse_agent_execution_row(&row);
            if let Some(field) = failed_field {
                let error = result.unwrap_err();
                assert!(error.to_string().contains(field), "{error:#}");
                if field == "started_at" {
                    assert!(error.downcast_ref::<chrono::ParseError>().is_some());
                }
            } else {
                let execution = result.unwrap();
                assert_eq!(
                    execution.started_at.to_rfc3339(),
                    "2026-01-02T03:04:05+00:00"
                );
                assert!(execution
                    .actual_toolchain_mapping_diagnostics_json
                    .is_none());
                assert!(execution.escalation_ledger_id.is_none());
            }
        }
        pool.close().await;
    }
}
