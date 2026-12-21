use anyhow::Result;
use chrono::{DateTime, Utc};
use sqlx::{Postgres, PgPool, Transaction};

use domain::agent::{
    AgentExecutionRuntimeFacts, AgentFailureKind, AgentOutputSettlement, OperatorActionHint,
};
use domain::ids::{AgentExecutionId, RunId};
use crate::session_store::reader::diagnostics::Record;
use super::agent_executions::postgres::{self,Filter};

/// Match the control record emitted by upsert_tx, including integer flags and
/// the original RFC3339 representation. Native publication merges any prior
/// preflight and session observations in its own transaction.
pub(crate) fn publication_image(facts: &AgentExecutionRuntimeFacts) -> Result<serde_json::Value> {
    use serde_json::json;
    let mut image = serde_json::to_value(facts)?;
    image["agent_execution_id"] = json!(facts.agent_execution_id.to_string());
    image["failure_kind"] = json!(facts.failure_kind.as_ref().map(ToString::to_string));
    image["operator_action_hint"] = json!(facts.operator_action_hint.as_ref().map(ToString::to_string));
    image["retry_after"] = json!(facts.retry_after.map(|v| v.to_rfc3339()));
    image["output_settlement"] = json!(facts.output_settlement.to_string());
    image["valid_required_outputs"] = json!(i64::from(facts.valid_required_outputs));
    image["runtime_preflight_provider_launched"] =
        json!(facts.runtime_preflight_provider_launched.map(i64::from));
    image["created_at"] = json!(facts.created_at.to_rfc3339());
    image["updated_at"] = json!(facts.updated_at.to_rfc3339());
    Ok(image)
}

pub async fn upsert(pool: &PgPool, facts: &AgentExecutionRuntimeFacts) -> Result<()> {
    let mut tx =
        crate::writer::begin_repository_transaction(pool, "agent_execution_runtime_facts.upsert")
            .await?;
    upsert_tx(&mut tx, facts).await?;
    tx.commit().await?;
    Ok(())
}

pub async fn upsert_tx(
    tx: &mut Transaction<'_, Postgres>,
    facts: &AgentExecutionRuntimeFacts,
) -> Result<()> {
    sqlx::query(
        r#"WITH proposed AS MATERIALIZED (
    SELECT ($1)::text AS agent_execution_id, ($2)::text AS failure_kind, ($3)::text AS failure_kind_raw_debug, ($4)::bigint AS failure_kind_version, ($5)::text AS failure_message_redacted, ($6)::bigint AS failure_message_redaction_version, ($7)::text AS retry_after, ($8)::text AS operator_action_hint, ($9)::bigint AS provider_exit_status, ($10)::text AS transport_error_code, ($11)::text AS supervision_classification, ($12)::text AS output_settlement, ($13)::bigint AS valid_required_outputs, ($14)::bigint AS late_output_count, ($15)::bigint AS ignored_late_output_count, ($16)::text AS session_reuse_reason, ($17)::text AS quota_ledger_id, ($18)::text AS runtime_preflight_phase, ($19)::bigint AS runtime_preflight_attempt_count, ($20)::text AS runtime_preflight_remediation, ($21)::bigint AS runtime_preflight_provider_launched, ($22)::text AS runtime_preflight_json, ($23)::text AS created_at, ($24)::text AS updated_at
), changed AS (
    UPDATE agent_execution_runtime_facts SET failure_kind = excluded.failure_kind, failure_kind_raw_debug = excluded.failure_kind_raw_debug, failure_kind_version = excluded.failure_kind_version, failure_message_redacted = excluded.failure_message_redacted, failure_message_redaction_version = excluded.failure_message_redaction_version, retry_after = excluded.retry_after, operator_action_hint = excluded.operator_action_hint, provider_exit_status = excluded.provider_exit_status, transport_error_code = excluded.transport_error_code, supervision_classification = excluded.supervision_classification, output_settlement = excluded.output_settlement, valid_required_outputs = excluded.valid_required_outputs, late_output_count = excluded.late_output_count, ignored_late_output_count = excluded.ignored_late_output_count, session_reuse_reason = COALESCE(excluded.session_reuse_reason, agent_execution_runtime_facts.session_reuse_reason), quota_ledger_id = COALESCE(excluded.quota_ledger_id, agent_execution_runtime_facts.quota_ledger_id), runtime_preflight_phase = COALESCE(excluded.runtime_preflight_phase, agent_execution_runtime_facts.runtime_preflight_phase), runtime_preflight_attempt_count = COALESCE(excluded.runtime_preflight_attempt_count, agent_execution_runtime_facts.runtime_preflight_attempt_count), runtime_preflight_remediation = COALESCE(excluded.runtime_preflight_remediation, agent_execution_runtime_facts.runtime_preflight_remediation), runtime_preflight_provider_launched = COALESCE(excluded.runtime_preflight_provider_launched, agent_execution_runtime_facts.runtime_preflight_provider_launched), runtime_preflight_json = COALESCE(excluded.runtime_preflight_json, agent_execution_runtime_facts.runtime_preflight_json), updated_at = excluded.updated_at
    FROM proposed excluded WHERE (agent_execution_runtime_facts.agent_execution_id=excluded.agent_execution_id) RETURNING 1
), added AS (
    INSERT INTO agent_execution_runtime_facts (agent_execution_id,failure_kind,failure_kind_raw_debug,failure_kind_version,failure_message_redacted,failure_message_redaction_version,retry_after,operator_action_hint,provider_exit_status,transport_error_code,supervision_classification,output_settlement,valid_required_outputs,late_output_count,ignored_late_output_count,session_reuse_reason,quota_ledger_id,runtime_preflight_phase,runtime_preflight_attempt_count,runtime_preflight_remediation,runtime_preflight_provider_launched,runtime_preflight_json,created_at,updated_at)
    SELECT excluded.agent_execution_id,excluded.failure_kind,excluded.failure_kind_raw_debug,excluded.failure_kind_version,excluded.failure_message_redacted,excluded.failure_message_redaction_version,excluded.retry_after,excluded.operator_action_hint,excluded.provider_exit_status,excluded.transport_error_code,excluded.supervision_classification,excluded.output_settlement,excluded.valid_required_outputs,excluded.late_output_count,excluded.ignored_late_output_count,excluded.session_reuse_reason,excluded.quota_ledger_id,excluded.runtime_preflight_phase,excluded.runtime_preflight_attempt_count,excluded.runtime_preflight_remediation,excluded.runtime_preflight_provider_launched,excluded.runtime_preflight_json,excluded.created_at,excluded.updated_at FROM proposed excluded
    WHERE NOT EXISTS (SELECT 1 FROM agent_execution_runtime_facts WHERE (agent_execution_runtime_facts.agent_execution_id=excluded.agent_execution_id)) RETURNING 1
)
SELECT * FROM changed UNION ALL SELECT * FROM added"#,
    )
    .bind(facts.agent_execution_id.to_string())
    .bind(facts.failure_kind.as_ref().map(ToString::to_string))
    .bind(&facts.failure_kind_raw_debug)
    .bind(facts.failure_kind_version)
    .bind(&facts.failure_message_redacted)
    .bind(facts.failure_message_redaction_version)
    .bind(facts.retry_after.map(|dt| dt.to_rfc3339()))
    .bind(facts.operator_action_hint.as_ref().map(ToString::to_string))
    .bind(facts.provider_exit_status)
    .bind(&facts.transport_error_code)
    .bind(&facts.supervision_classification)
    .bind(facts.output_settlement.to_string())
    .bind(if facts.valid_required_outputs { 1_i64 } else { 0_i64 })
    .bind(facts.late_output_count)
    .bind(facts.ignored_late_output_count)
    .bind(&facts.session_reuse_reason)
    .bind(&facts.quota_ledger_id)
    .bind(&facts.runtime_preflight_phase)
    .bind(facts.runtime_preflight_attempt_count)
    .bind(&facts.runtime_preflight_remediation)
    .bind(facts.runtime_preflight_provider_launched.map(|value| {
        if value { 1_i64 } else { 0_i64 }
    }))
    .bind(&facts.runtime_preflight_json)
    .bind(facts.created_at.to_rfc3339())
    .bind(facts.updated_at.to_rfc3339())
    .execute(&mut **tx)
    .await?;
    Ok(())
}

pub async fn update_session_reuse_reason(
    pool: &PgPool,
    agent_execution_id: AgentExecutionId,
    session_reuse_reason: &str,
    updated_at: DateTime<Utc>,
) -> Result<()> {
    let mut tx = crate::writer::begin_repository_transaction(
        pool,
        "agent_execution_runtime_facts.update_session_reuse_reason",
    )
    .await?;
    update_session_reuse_reason_tx(
        &mut tx,
        agent_execution_id,
        session_reuse_reason,
        updated_at,
    )
    .await?;
    tx.commit().await?;
    Ok(())
}

pub async fn update_session_reuse_reason_tx(
    tx: &mut Transaction<'_, Postgres>,
    agent_execution_id: AgentExecutionId,
    session_reuse_reason: &str,
    updated_at: DateTime<Utc>,
) -> Result<()> {
    sqlx::query(
        r#"WITH proposed AS MATERIALIZED (
    SELECT ($1)::text AS agent_execution_id, (NULL)::text AS failure_kind, (NULL)::text AS failure_kind_raw_debug, (1)::bigint AS failure_kind_version, (NULL)::text AS failure_message_redacted, (1)::bigint AS failure_message_redaction_version, (NULL)::text AS retry_after, (NULL)::text AS operator_action_hint, (NULL)::bigint AS provider_exit_status, (NULL)::text AS transport_error_code, (NULL)::text AS supervision_classification, ($2)::text AS output_settlement, (0)::bigint AS valid_required_outputs, (0)::bigint AS late_output_count, (0)::bigint AS ignored_late_output_count, ($3)::text AS session_reuse_reason, (NULL)::text AS quota_ledger_id, (NULL)::text AS runtime_preflight_phase, (NULL)::bigint AS runtime_preflight_attempt_count, (NULL)::text AS runtime_preflight_remediation, (NULL)::bigint AS runtime_preflight_provider_launched, (NULL)::text AS runtime_preflight_json, ($4)::text AS created_at, ($4)::text AS updated_at
), changed AS (
    UPDATE agent_execution_runtime_facts SET session_reuse_reason = excluded.session_reuse_reason, updated_at = excluded.updated_at
    FROM proposed excluded WHERE (agent_execution_runtime_facts.agent_execution_id=excluded.agent_execution_id) RETURNING 1
), added AS (
    INSERT INTO agent_execution_runtime_facts (agent_execution_id,failure_kind,failure_kind_raw_debug,failure_kind_version,failure_message_redacted,failure_message_redaction_version,retry_after,operator_action_hint,provider_exit_status,transport_error_code,supervision_classification,output_settlement,valid_required_outputs,late_output_count,ignored_late_output_count,session_reuse_reason,quota_ledger_id,runtime_preflight_phase,runtime_preflight_attempt_count,runtime_preflight_remediation,runtime_preflight_provider_launched,runtime_preflight_json,created_at,updated_at)
    SELECT excluded.agent_execution_id,excluded.failure_kind,excluded.failure_kind_raw_debug,excluded.failure_kind_version,excluded.failure_message_redacted,excluded.failure_message_redaction_version,excluded.retry_after,excluded.operator_action_hint,excluded.provider_exit_status,excluded.transport_error_code,excluded.supervision_classification,excluded.output_settlement,excluded.valid_required_outputs,excluded.late_output_count,excluded.ignored_late_output_count,excluded.session_reuse_reason,excluded.quota_ledger_id,excluded.runtime_preflight_phase,excluded.runtime_preflight_attempt_count,excluded.runtime_preflight_remediation,excluded.runtime_preflight_provider_launched,excluded.runtime_preflight_json,excluded.created_at,excluded.updated_at FROM proposed excluded
    WHERE NOT EXISTS (SELECT 1 FROM agent_execution_runtime_facts WHERE (agent_execution_runtime_facts.agent_execution_id=excluded.agent_execution_id)) RETURNING 1
)
SELECT * FROM changed UNION ALL SELECT * FROM added"#,
    )
    .bind(agent_execution_id.to_string())
    .bind(AgentOutputSettlement::None.to_string())
    .bind(session_reuse_reason)
    .bind(updated_at.to_rfc3339())
    .execute(&mut **tx)
    .await?;
    Ok(())
}

pub async fn update_provider_quota_retry_after_tx(
    tx: &mut Transaction<'_, Postgres>,
    agent_execution_id: AgentExecutionId,
    retry_after: DateTime<Utc>,
    updated_at: DateTime<Utc>,
) -> Result<u64> {
    let updated = sqlx::query(
        r#"UPDATE agent_execution_runtime_facts
           SET retry_after = $1,
               updated_at = $2
           WHERE agent_execution_id = $3
             AND failure_kind = $4
             AND (retry_after IS NULL OR retry_after < $1)"#,
    )
    .bind(retry_after.to_rfc3339())
    .bind(updated_at.to_rfc3339())
    .bind(agent_execution_id.to_string())
    .bind(AgentFailureKind::ProviderQuota.to_string())
    .execute(&mut **tx)
    .await?
    .rows_affected();
    Ok(updated)
}

pub async fn reconcile_provider_quota_retry_after_tx(
    tx: &mut Transaction<'_, Postgres>,
    agent_execution_id: AgentExecutionId,
    retry_after: DateTime<Utc>,
    updated_at: DateTime<Utc>,
) -> Result<u64> {
    let updated = sqlx::query(
        r#"UPDATE agent_execution_runtime_facts
           SET retry_after = $1,
               updated_at = $2
           WHERE agent_execution_id = $3
             AND failure_kind = $4
             AND retry_after > $1"#,
    )
    .bind(retry_after.to_rfc3339())
    .bind(updated_at.to_rfc3339())
    .bind(agent_execution_id.to_string())
    .bind(AgentFailureKind::ProviderQuota.to_string())
    .execute(&mut **tx)
    .await?
    .rows_affected();
    Ok(updated)
}

pub async fn find_by_execution_id(
    pool: &PgPool,
    agent_execution_id: AgentExecutionId,
) -> Result<Option<AgentExecutionRuntimeFacts>> {
    if let Some(store) = crate::session_store::operator_owner(pool).await? {
        return Ok(postgres::read(&store, Filter::Id(agent_execution_id), true).await?.facts.pop());
    }
    let row = sqlx::query(
        r#"SELECT agent_execution_id, failure_kind, failure_kind_raw_debug,
                  failure_kind_version, failure_message_redacted,
                  failure_message_redaction_version, retry_after, operator_action_hint,
                  provider_exit_status, transport_error_code, supervision_classification,
                  output_settlement, valid_required_outputs, late_output_count,
                  ignored_late_output_count, session_reuse_reason, quota_ledger_id,
                  runtime_preflight_phase, runtime_preflight_attempt_count,
                  runtime_preflight_remediation, runtime_preflight_provider_launched,
                  runtime_preflight_json, created_at, updated_at
           FROM agent_execution_runtime_facts WHERE agent_execution_id = $1"#,
    )
    .bind(agent_execution_id.to_string())
    .fetch_optional(pool)
    .await?;
    row.map(|row| parse_runtime_facts_row(&row)).transpose()
}

pub async fn list_by_run(
    pool: &PgPool,
    run_id: RunId,
) -> Result<Vec<AgentExecutionRuntimeFacts>> {
    if let Some(store) = crate::session_store::operator_owner(pool).await? {
        return Ok(postgres::read(&store, Filter::Run(run_id), true).await?.facts);
    }
    // P017: Include both stage-owned executions (via stage_executions join)
    // and mediation-owned executions (via lead_conflict_mediations join).
    let rows = sqlx::query(
        r#"SELECT arf.agent_execution_id, arf.failure_kind, arf.failure_kind_raw_debug,
                  arf.failure_kind_version, arf.failure_message_redacted,
                  arf.failure_message_redaction_version, arf.retry_after,
                  arf.operator_action_hint, arf.provider_exit_status,
                  arf.transport_error_code, arf.supervision_classification,
                  arf.output_settlement, arf.valid_required_outputs,
                  arf.late_output_count, arf.ignored_late_output_count,
                  arf.session_reuse_reason, arf.quota_ledger_id,
                  arf.runtime_preflight_phase, arf.runtime_preflight_attempt_count,
                  arf.runtime_preflight_remediation, arf.runtime_preflight_provider_launched,
                  arf.runtime_preflight_json, arf.created_at, arf.updated_at
           FROM agent_execution_runtime_facts arf
           INNER JOIN agent_executions ae ON ae.id = arf.agent_execution_id
           LEFT JOIN stage_executions se ON se.id = ae.stage_execution_id
           LEFT JOIN lead_conflict_mediations lcm
               ON ae.owner_kind = 'lead_conflict_mediation'
               AND ae.lead_mediation_record_id = lcm.id
           WHERE se.run_id = $1 OR lcm.run_id = $1
           ORDER BY ae.started_at ASC"#,
    )
    .bind(run_id.to_string())
    .fetch_all(pool)
    .await?;
    rows.iter().map(parse_runtime_facts_row).collect()
}

fn parse_runtime_facts_row(row: &sqlx::postgres::PgRow) -> Result<AgentExecutionRuntimeFacts> {
    decode(Record::Local(row))
}

pub(crate) fn decode(row: Record<'_>) -> Result<AgentExecutionRuntimeFacts> {
    let agent_execution_id: String = row.field("agent_execution_id")?;
    let failure_kind_raw: Option<String> = row.field("failure_kind")?;
    let parsed_failure_kind = failure_kind_raw
        .as_deref()
        .map(|s| s.parse::<AgentFailureKind>());
    let failure_kind = parsed_failure_kind
        .as_ref()
        .map(|result| result.clone().unwrap_or(AgentFailureKind::Unknown));
    let stored_failure_kind_raw_debug: Option<String> = row.field("failure_kind_raw_debug")?;
    let failure_kind_raw_debug = match (&failure_kind_raw, &parsed_failure_kind) {
        (Some(raw), Some(Err(_))) => Some(
            stored_failure_kind_raw_debug
                .clone()
                .unwrap_or_else(|| raw.clone()),
        ),
        _ => stored_failure_kind_raw_debug,
    };
    let action_hint_raw: Option<String> = row.field("operator_action_hint")?;
    let output_settlement_raw: String = row.field("output_settlement")?;
    let retry_after_raw: Option<String> = row.field("retry_after")?;
    let created_at_raw: String = row.field("created_at")?;
    let updated_at_raw: String = row.field("updated_at")?;
    Ok(AgentExecutionRuntimeFacts {
        agent_execution_id: agent_execution_id
            .parse()
            .map_err(|e| anyhow::anyhow!("{e}"))?,
        failure_kind,
        failure_kind_raw_debug,
        failure_kind_version: row.field("failure_kind_version")?,
        failure_message_redacted: row.field("failure_message_redacted")?,
        failure_message_redaction_version: row.field("failure_message_redaction_version")?,
        retry_after: retry_after_raw
            .map(|s| DateTime::parse_from_rfc3339(&s).map(|dt| dt.with_timezone(&Utc)))
            .transpose()?,
        operator_action_hint: action_hint_raw
            .as_deref()
            .map(|s| s.parse::<OperatorActionHint>())
            .transpose()
            .map_err(anyhow::Error::msg)?,
        provider_exit_status: row.field("provider_exit_status")?,
        transport_error_code: row.field("transport_error_code")?,
        supervision_classification: row.field("supervision_classification")?,
        output_settlement: output_settlement_raw
            .parse::<AgentOutputSettlement>()
            .unwrap_or(AgentOutputSettlement::None),
        valid_required_outputs: row.field::<i64>("valid_required_outputs")? != 0,
        late_output_count: row.field("late_output_count")?,
        ignored_late_output_count: row.field("ignored_late_output_count")?,
        session_reuse_reason: row.field("session_reuse_reason")?,
        quota_ledger_id: row.field("quota_ledger_id")?,
        runtime_preflight_phase: row.field("runtime_preflight_phase")?,
        runtime_preflight_attempt_count: row.field("runtime_preflight_attempt_count")?,
        runtime_preflight_remediation: row.field("runtime_preflight_remediation")?,
        runtime_preflight_provider_launched: row
            .field::<Option<i64>>("runtime_preflight_provider_launched")?
            .map(|value| value != 0),
        runtime_preflight_json: row.field("runtime_preflight_json")?,
        created_at: DateTime::parse_from_rfc3339(&created_at_raw)?.with_timezone(&Utc),
        updated_at: DateTime::parse_from_rfc3339(&updated_at_raw)?.with_timezone(&Utc),
    })
}
