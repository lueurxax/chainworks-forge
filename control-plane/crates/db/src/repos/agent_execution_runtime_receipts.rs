use anyhow::Result;

use sqlx::{PgPool, Postgres, Row, Transaction};

use domain::agent::{AgentExecutionRuntimePromptReceiptRecord, AgentExecutionRuntimeReceiptRecord};
use domain::ids::{AgentExecutionId, RunId};

pub async fn upsert(pool: &PgPool, receipt: &AgentExecutionRuntimeReceiptRecord) -> Result<()> {
    let mut tx = crate::writer::begin_repository_transaction(
        pool,
        "agent_execution_runtime_receipts.upsert",
    )
    .await?;
    upsert_tx(&mut tx, receipt).await?;
    tx.commit().await?;
    Ok(())
}

pub async fn upsert_tx(
    tx: &mut Transaction<'_, Postgres>,
    receipt: &AgentExecutionRuntimeReceiptRecord,
) -> Result<()> {
    sqlx::query(
        r#"WITH proposed AS MATERIALIZED (
    SELECT ($1)::text AS runtime_receipt_id, ($2)::text AS agent_execution_id, ('original')::text AS prompt_kind, (0)::bigint AS turn_index, ($3)::text AS provider, ($4)::text AS transport_family, ($5)::text AS status, ($6)::text AS failure_phase, ($7)::bigint AS event_count, ($8)::text AS last_event_kind, ($9)::bigint AS last_event_at_ms, ($10)::text AS receipt_json, ($11)::text AS created_at, ($12)::text AS updated_at
), changed AS (
    UPDATE agent_execution_runtime_receipts SET runtime_receipt_id = excluded.runtime_receipt_id, provider = excluded.provider, transport_family = excluded.transport_family, status = excluded.status, failure_phase = excluded.failure_phase, event_count = excluded.event_count, last_event_kind = excluded.last_event_kind, last_event_at_ms = excluded.last_event_at_ms, receipt_json = excluded.receipt_json, updated_at = excluded.updated_at
    FROM proposed excluded WHERE (agent_execution_runtime_receipts.agent_execution_id=excluded.agent_execution_id AND agent_execution_runtime_receipts.prompt_kind=excluded.prompt_kind AND agent_execution_runtime_receipts.turn_index=excluded.turn_index) RETURNING 1
), added AS (
    INSERT INTO agent_execution_runtime_receipts (runtime_receipt_id,agent_execution_id,prompt_kind,turn_index,provider,transport_family,status,failure_phase,event_count,last_event_kind,last_event_at_ms,receipt_json,created_at,updated_at)
    SELECT excluded.runtime_receipt_id,excluded.agent_execution_id,excluded.prompt_kind,excluded.turn_index,excluded.provider,excluded.transport_family,excluded.status,excluded.failure_phase,excluded.event_count,excluded.last_event_kind,excluded.last_event_at_ms,excluded.receipt_json,excluded.created_at,excluded.updated_at FROM proposed excluded
    WHERE NOT EXISTS (SELECT 1 FROM agent_execution_runtime_receipts WHERE (agent_execution_runtime_receipts.agent_execution_id=excluded.agent_execution_id AND agent_execution_runtime_receipts.prompt_kind=excluded.prompt_kind AND agent_execution_runtime_receipts.turn_index=excluded.turn_index)) RETURNING 1
)
SELECT * FROM changed UNION ALL SELECT * FROM added"#,
    )
    .bind(default_runtime_receipt_id(
        receipt.agent_execution_id,
        "original",
        0,
    ))
    .bind(receipt.agent_execution_id.to_string())
    .bind(&receipt.provider)
    .bind(&receipt.transport_family)
    .bind(&receipt.status)
    .bind(&receipt.failure_phase)
    .bind(receipt.event_count)
    .bind(&receipt.last_event_kind)
    .bind(receipt.last_event_at_ms)
    .bind(&receipt.receipt_json)
    .bind(receipt.created_at.to_rfc3339())
    .bind(receipt.updated_at.to_rfc3339())
    .execute(&mut **tx)
    .await?;
    Ok(())
}

pub async fn upsert_prompt_receipt(
    pool: &PgPool,
    receipt: &AgentExecutionRuntimePromptReceiptRecord,
) -> Result<()> {
    let mut tx = crate::writer::begin_repository_transaction(
        pool,
        "agent_execution_runtime_receipts.upsert",
    )
    .await?;
    upsert_prompt_receipt_tx(&mut tx, receipt).await?;
    tx.commit().await?;
    Ok(())
}

pub async fn upsert_prompt_receipt_tx(
    tx: &mut Transaction<'_, Postgres>,
    receipt: &AgentExecutionRuntimePromptReceiptRecord,
) -> Result<()> {
    sqlx::query(
        r#"WITH proposed AS MATERIALIZED (
    SELECT ($1)::text AS runtime_receipt_id, ($2)::text AS agent_execution_id, ($3)::text AS prompt_kind, ($4)::bigint AS turn_index, ($5)::text AS prompt_template_id, ($6)::bigint AS prompt_template_version, ($7)::text AS prompt_sha256, ($8)::text AS redacted_prompt_artifact_path, ($9)::text AS expected_output_contract_snapshot_sha256, ($10)::text AS expected_output_contract_snapshot_path, ($11)::text AS repair_or_settlement_reason, ($12)::text AS provider, ($13)::text AS transport_family, ($14)::text AS status, ($15)::text AS failure_phase, ($16)::bigint AS event_count, ($17)::text AS last_event_kind, ($18)::bigint AS last_event_at_ms, ($19)::text AS receipt_json, ($20)::text AS created_at, ($21)::text AS updated_at
), changed AS (
    UPDATE agent_execution_runtime_receipts SET runtime_receipt_id = excluded.runtime_receipt_id, prompt_template_id = excluded.prompt_template_id, prompt_template_version = excluded.prompt_template_version, prompt_sha256 = excluded.prompt_sha256, redacted_prompt_artifact_path = excluded.redacted_prompt_artifact_path, expected_output_contract_snapshot_sha256 = excluded.expected_output_contract_snapshot_sha256, expected_output_contract_snapshot_path = excluded.expected_output_contract_snapshot_path, repair_or_settlement_reason = excluded.repair_or_settlement_reason, provider = excluded.provider, transport_family = excluded.transport_family, status = excluded.status, failure_phase = excluded.failure_phase, event_count = excluded.event_count, last_event_kind = excluded.last_event_kind, last_event_at_ms = excluded.last_event_at_ms, receipt_json = excluded.receipt_json, updated_at = excluded.updated_at
    FROM proposed excluded WHERE (agent_execution_runtime_receipts.agent_execution_id=excluded.agent_execution_id AND agent_execution_runtime_receipts.prompt_kind=excluded.prompt_kind AND agent_execution_runtime_receipts.turn_index=excluded.turn_index) RETURNING 1
), added AS (
    INSERT INTO agent_execution_runtime_receipts (runtime_receipt_id,agent_execution_id,prompt_kind,turn_index,prompt_template_id,prompt_template_version,prompt_sha256,redacted_prompt_artifact_path,expected_output_contract_snapshot_sha256,expected_output_contract_snapshot_path,repair_or_settlement_reason,provider,transport_family,status,failure_phase,event_count,last_event_kind,last_event_at_ms,receipt_json,created_at,updated_at)
    SELECT excluded.runtime_receipt_id,excluded.agent_execution_id,excluded.prompt_kind,excluded.turn_index,excluded.prompt_template_id,excluded.prompt_template_version,excluded.prompt_sha256,excluded.redacted_prompt_artifact_path,excluded.expected_output_contract_snapshot_sha256,excluded.expected_output_contract_snapshot_path,excluded.repair_or_settlement_reason,excluded.provider,excluded.transport_family,excluded.status,excluded.failure_phase,excluded.event_count,excluded.last_event_kind,excluded.last_event_at_ms,excluded.receipt_json,excluded.created_at,excluded.updated_at FROM proposed excluded
    WHERE NOT EXISTS (SELECT 1 FROM agent_execution_runtime_receipts WHERE (agent_execution_runtime_receipts.agent_execution_id=excluded.agent_execution_id AND agent_execution_runtime_receipts.prompt_kind=excluded.prompt_kind AND agent_execution_runtime_receipts.turn_index=excluded.turn_index)) RETURNING 1
)
SELECT * FROM changed UNION ALL SELECT * FROM added"#,
    )
    .bind(&receipt.runtime_receipt_id)
    .bind(receipt.agent_execution_id.to_string())
    .bind(&receipt.prompt_kind)
    .bind(receipt.turn_index)
    .bind(&receipt.prompt_template_id)
    .bind(receipt.prompt_template_version)
    .bind(&receipt.prompt_sha256)
    .bind(&receipt.redacted_prompt_artifact_path)
    .bind(&receipt.expected_output_contract_snapshot_sha256)
    .bind(&receipt.expected_output_contract_snapshot_path)
    .bind(&receipt.repair_or_settlement_reason)
    .bind(&receipt.runtime_receipt.provider)
    .bind(&receipt.runtime_receipt.transport_family)
    .bind(&receipt.runtime_receipt.status)
    .bind(&receipt.runtime_receipt.failure_phase)
    .bind(receipt.runtime_receipt.event_count)
    .bind(&receipt.runtime_receipt.last_event_kind)
    .bind(receipt.runtime_receipt.last_event_at_ms)
    .bind(&receipt.runtime_receipt.receipt_json)
    .bind(receipt.runtime_receipt.created_at.to_rfc3339())
    .bind(receipt.runtime_receipt.updated_at.to_rfc3339())
    .execute(&mut **tx)
    .await?;
    Ok(())
}

// A native publication stores the original runtime receipt in the immutable
// settlement. The prompt guard carries identity and template metadata only.
// Read both in one statement, scoped to the session, run, stage and execution.
// Later prompts and receipts from the relational writer keep their own detail.
fn receipt_query(selection: &'static str) -> String {
    format!(
        "SELECT ar.*,
            (SELECT NULLIF(z.terminal->'receipt', 'null'::jsonb)::text
             FROM public.publication_settlements z
             JOIN agent_executions execution ON execution.id=z.agent_execution_id
             JOIN stage_executions stage ON stage.id=execution.stage_execution_id
                 AND stage.run_id=z.run_id
             WHERE z.store_id=current_setting('chainworks.store_id')
               AND z.agent_execution_id=ar.agent_execution_id
               AND ar.prompt_kind='original' AND ar.turn_index=0) AS settled_receipt
         FROM agent_execution_runtime_receipts ar {selection}"
    )
}

fn runtime_row(row: &sqlx::postgres::PgRow) -> Result<AgentExecutionRuntimeReceiptRecord> {
    if let Some(raw) = row.try_get::<Option<String>, _>("settled_receipt")? {
        let saved: AgentExecutionRuntimeReceiptRecord = serde_json::from_str(&raw)?;
        anyhow::ensure!(
            saved.agent_execution_id.to_string()
                == row.try_get::<String, _>("agent_execution_id")?
                && row.try_get::<String, _>("runtime_receipt_id")?
                    == default_runtime_receipt_id(saved.agent_execution_id, "original", 0),
            "publication_prompt_identity"
        );
        return Ok(saved);
    }
    // A dangling guard has no detail. Reject it before the generated
    // decoder reads any of the required columns.
    use sqlx::ValueRef;
    for column in [
        "agent_execution_id",
        "provider",
        "transport_family",
        "status",
        "event_count",
        "receipt_json",
        "created_at",
        "updated_at",
    ] {
        anyhow::ensure!(
            !row.try_get_raw(column)?.is_null(),
            "runtime_receipt_detail_missing"
        );
    }
    parse_row(row)
}

pub async fn find_by_execution_id(
    pool: &PgPool,
    agent_execution_id: AgentExecutionId,
) -> Result<Option<AgentExecutionRuntimeReceiptRecord>> {
    let row = sqlx::query(sqlx::AssertSqlSafe(receipt_query(
        "WHERE ar.agent_execution_id=$1 AND ar.prompt_kind='original' AND ar.turn_index=0",
    )))
    .bind(agent_execution_id.to_string())
    .fetch_optional(pool)
    .await?;
    row.as_ref().map(runtime_row).transpose()
}

pub async fn list_by_execution_id(
    pool: &PgPool,
    agent_execution_id: AgentExecutionId,
) -> Result<Vec<AgentExecutionRuntimePromptReceiptRecord>> {
    let rows = sqlx::query(sqlx::AssertSqlSafe(receipt_query(
        "WHERE ar.agent_execution_id=$1 ORDER BY ar.turn_index ASC, ar.prompt_kind ASC",
    )))
    .bind(agent_execution_id.to_string())
    .fetch_all(pool)
    .await?;
    rows.iter().map(parse_prompt_row).collect()
}

pub async fn list_by_run(
    pool: &PgPool,
    run_id: RunId,
) -> Result<Vec<AgentExecutionRuntimeReceiptRecord>> {
    let rows = sqlx::query(sqlx::AssertSqlSafe(receipt_query(
        "INNER JOIN agent_executions ae ON ae.id = ar.agent_execution_id
         LEFT JOIN stage_executions se ON se.id = ae.stage_execution_id
         LEFT JOIN lead_conflict_mediations lcm
           ON ae.owner_kind = 'lead_conflict_mediation'
           AND ae.lead_mediation_record_id = lcm.id
         WHERE (se.run_id = $1 OR lcm.run_id = $1)
           AND ar.prompt_kind = 'original' AND ar.turn_index = 0
         ORDER BY ae.started_at ASC",
    )))
    .bind(run_id.to_string())
    .fetch_all(pool)
    .await?;
    rows.iter().map(runtime_row).collect()
}

pub(crate) fn original_identity(agent: AgentExecutionId) -> String {
    serde_json::json!([agent, "original", 0]).to_string()
}

pub(crate) fn default_runtime_receipt_id(
    agent_execution_id: AgentExecutionId,
    prompt_kind: &str,
    turn_index: i64,
) -> String {
    format!("{agent_execution_id}:{prompt_kind}:{turn_index}")
}

fn parse_prompt_row(
    row: &sqlx::postgres::PgRow,
) -> Result<AgentExecutionRuntimePromptReceiptRecord> {
    let runtime = runtime_row(row)?;
    let agent_execution_id = runtime.agent_execution_id;
    Ok(AgentExecutionRuntimePromptReceiptRecord {
        runtime_receipt_id: row.try_get("runtime_receipt_id")?,
        agent_execution_id,
        prompt_kind: row.try_get("prompt_kind")?,
        turn_index: row.try_get("turn_index")?,
        prompt_template_id: row.try_get("prompt_template_id")?,
        prompt_template_version: row.try_get("prompt_template_version")?,
        prompt_sha256: row.try_get("prompt_sha256")?,
        redacted_prompt_artifact_path: row.try_get("redacted_prompt_artifact_path")?,
        expected_output_contract_snapshot_sha256: row
            .try_get("expected_output_contract_snapshot_sha256")?,
        expected_output_contract_snapshot_path: row
            .try_get("expected_output_contract_snapshot_path")?,
        repair_or_settlement_reason: row.try_get("repair_or_settlement_reason")?,
        runtime_receipt: runtime,
    })
}

include!(concat!(
    env!("OUT_DIR"),
    "/record-adapters/agent_execution_runtime_receipts.rs"
));
