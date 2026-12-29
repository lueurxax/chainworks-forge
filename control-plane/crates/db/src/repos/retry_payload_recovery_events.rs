use anyhow::{Context, Result};

use domain::ids::RunId;
use domain::retry_authority::RetryPayloadRecoveryEvent;
use serde_json::Value;
use sqlx::{Postgres, PgPool, Transaction};

pub async fn upsert(pool: &PgPool, event: &RetryPayloadRecoveryEvent) -> Result<()> {
    let mut tx =
        crate::writer::begin_repository_transaction(pool, "retry_payload_recovery_events.upsert")
            .await?;
    upsert_tx(&mut tx, event).await?;
    tx.commit().await?;
    Ok(())
}

pub async fn upsert_tx(
    tx: &mut Transaction<'_, Postgres>,
    event: &RetryPayloadRecoveryEvent,
) -> Result<()> {
    sqlx::query(
        r#"WITH proposed AS MATERIALIZED (
    SELECT ($1)::text AS idempotency_key, ($2)::text AS run_id, ($3)::text AS invoke_work_item_id, ($4)::text AS retry_authority_id, ($5)::text AS target_stage_execution_id, ($6)::text AS completed_agent_execution_id, ($7)::text AS reason_code, ($8)::text AS mode, ($9)::bigint AS repaired, ($10)::text AS current_json, ($11)::text AS provenance_json, ($12)::text AS repaired_fields_json, ($13)::text AS diagnostic_json, ($14)::text AS created_at, ($15)::text AS updated_at
), changed AS (
    UPDATE retry_payload_recovery_events SET retry_authority_id = excluded.retry_authority_id, target_stage_execution_id = excluded.target_stage_execution_id, completed_agent_execution_id = excluded.completed_agent_execution_id, reason_code = excluded.reason_code, mode = excluded.mode, repaired = CASE
                 WHEN retry_payload_recovery_events.repaired = 1 THEN 1
                 ELSE excluded.repaired
             END, current_json = excluded.current_json, provenance_json = excluded.provenance_json, repaired_fields_json = excluded.repaired_fields_json, diagnostic_json = excluded.diagnostic_json, updated_at = excluded.updated_at
    FROM proposed excluded WHERE (retry_payload_recovery_events.idempotency_key=excluded.idempotency_key) RETURNING 1
), added AS (
    INSERT INTO retry_payload_recovery_events (idempotency_key,run_id,invoke_work_item_id,retry_authority_id,target_stage_execution_id,completed_agent_execution_id,reason_code,mode,repaired,current_json,provenance_json,repaired_fields_json,diagnostic_json,created_at,updated_at)
    SELECT excluded.idempotency_key,excluded.run_id,excluded.invoke_work_item_id,excluded.retry_authority_id,excluded.target_stage_execution_id,excluded.completed_agent_execution_id,excluded.reason_code,excluded.mode,excluded.repaired,excluded.current_json,excluded.provenance_json,excluded.repaired_fields_json,excluded.diagnostic_json,excluded.created_at,excluded.updated_at FROM proposed excluded
    WHERE NOT EXISTS (SELECT 1 FROM retry_payload_recovery_events WHERE (retry_payload_recovery_events.idempotency_key=excluded.idempotency_key)) RETURNING 1
)
SELECT * FROM changed UNION ALL SELECT * FROM added"#,
    )
    .bind(&event.idempotency_key)
    .bind(event.run_id.to_string())
    .bind(&event.invoke_work_item_id)
    .bind(&event.retry_authority_id)
    .bind(event.target_stage_execution_id.map(|id| id.to_string()))
    .bind(&event.completed_agent_execution_id)
    .bind(&event.reason_code)
    .bind(&event.mode)
    .bind(i64::from(event.repaired))
    .bind(event.current_json.to_string())
    .bind(event.provenance_json.as_ref().map(Value::to_string))
    .bind(event.repaired_fields_json.as_ref().map(Value::to_string))
    .bind(event.diagnostic_json.as_ref().map(Value::to_string))
    .bind(event.created_at.to_rfc3339())
    .bind(event.updated_at.to_rfc3339())
    .execute(&mut **tx)
    .await
    .context("upsert retry payload recovery event")?;
    Ok(())
}

pub async fn list_by_run(
    pool: &PgPool,
    run_id: RunId,
) -> Result<Vec<RetryPayloadRecoveryEvent>> {
    let rows = sqlx::query(sqlx::AssertSqlSafe(select_sql(
        "WHERE run_id = $1 ORDER BY updated_at ASC",
    )))
    .bind(run_id.to_string())
    .fetch_all(pool)
    .await
    .context("list retry payload recovery events by run")?;
    rows.iter().map(parse_row).collect()
}

pub async fn latest_by_authority_for_run(
    pool: &PgPool,
    run_id: RunId,
) -> Result<std::collections::HashMap<String, RetryPayloadRecoveryEvent>> {
    let events = list_by_run(pool, run_id).await?;
    let mut by_authority = std::collections::HashMap::new();
    for event in events {
        if let Some(authority_id) = event.retry_authority_id.clone() {
            by_authority.insert(authority_id, event);
        }
    }
    Ok(by_authority)
}

fn select_sql(where_clause: &str) -> String {
    format!(
        r#"SELECT idempotency_key, run_id, invoke_work_item_id, retry_authority_id,
                  target_stage_execution_id, completed_agent_execution_id, reason_code, mode,
                  repaired, current_json, provenance_json, repaired_fields_json, diagnostic_json,
                  created_at, updated_at
           FROM retry_payload_recovery_events
           {where_clause}"#
    )
}

include!(concat!(
    env!("OUT_DIR"),
    "/record-adapters/retry_payload_recovery_events.rs"
));
