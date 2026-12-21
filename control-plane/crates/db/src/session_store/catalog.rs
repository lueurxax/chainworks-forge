//! Static SQL identifiers and lossless transfer between the source and the native schema.
use anyhow::{ensure, Result};
use serde_json::Value;
use sqlx::{AssertSqlSafe, PgConnection};
use std::collections::BTreeMap;

pub(super) type Data = BTreeMap<String, Vec<Value>>;
pub(super) const TABLES: &[&str] = &[
    "session_lineages_legacy",
    "session_lineages",
    "session_generations",
    "session_events",
    "provider_sessions",
    "provider_cancellation_intents",
];

// These PostgreSQL-owned receipts have no SQLite session projection. Only
// cold capture and restore enumerate their history.
pub(super) const EXECUTION_TABLES: &[&str] = &["run_progress", "work_item_completions"];

// These lists intentionally pin the entire old schema. Unknown columns must
// stop cutover, even if the table is currently empty.
pub(super) fn columns(table: &str) -> &'static str {
    match table {
        "session_lineages_legacy" => "id,run_id,stage_id,agent_id,lineage_kind,previous_session_id,created_at",
        "session_lineages" => "id,run_id,agent_id,lineage_id,session_reuse_scope,session_family_id,active_generation_id,created_at,closed_at",
        "session_generations" => "id,lineage_id,generation,invocation_owner_key,provider_session_id,binding_fingerprint,rehydrated_from_checkpoint_artifact_id,working_directory,workspace_mode,runtime_provider,runtime_model,status,turn_count,cumulative_prompt_tokens,cumulative_cost_cents,created_at,ended_at,end_reason,estimated_input_tokens,last_activity_at,latest_cached_input_tokens,latest_output_tokens,latest_model_context_window",
        "session_events" => "id,lineage_id,generation_id,event_type,recorded_at,details_json",
        "provider_sessions" => "provider_session_id,run_id,agent_execution_id,provider,lifecycle_state,process_id,process_start_identity,process_fate,process_fate_updated_at,created_at,updated_at",
        "provider_cancellation_intents" => "provider_session_id,cancellation_epoch,intent_state,reason,requested_at_monotonic_ms,requested_at_wall_clock,baseline_sample_id,shutdown_epoch,shutdown_epoch_assigned_at",
        "run_progress" => "run_id,revision,run_status,current_state,completed_at,published_at,applied_revision",
        "work_item_completions" => "work_item_id,attempt_count,kind,run_id,stage_id,agent_execution_id,completed_at,receipt_id",
        _ => unreachable!("static session catalog"),
    }
}

pub(super) fn keys(table: &str) -> &'static str {
    match table {
        "provider_sessions" => "provider_session_id",
        "provider_cancellation_intents" => "provider_session_id,cancellation_epoch",
        "run_progress" => "run_id",
        "work_item_completions" => "work_item_id,attempt_count",
        _ => "id",
    }
}

pub(super) async fn read_pg(conn: &mut PgConnection, store_id: &str) -> Result<Data> {
    let mut data = Data::new();
    for &table in TABLES {
        let order = match table {
            "provider_sessions" => r#"provider_session_id COLLATE "C""#,
            "provider_cancellation_intents" => {
                r#"provider_session_id COLLATE "C",cancellation_epoch"#
            }
            _ => r#"id COLLATE "C""#,
        };
        let query = format!("SELECT (to_jsonb(t)-'store_id')::text FROM public.{table} t WHERE store_id=$1 ORDER BY {order}");
        let rows: Vec<String> = sqlx::query_scalar(AssertSqlSafe(query))
            .bind(store_id)
            .fetch_all(&mut *conn)
            .await?;
        data.insert(
            table.to_owned(),
            rows.iter()
                .map(|row| serde_json::from_str(row))
                .collect::<Result<_, _>>()?,
        );
    }
    Ok(data)
}

pub(super) async fn insert_pg(conn: &mut PgConnection, store_id: &str, data: &Data) -> Result<()> {
    insert_tables(conn, store_id, data, TABLES).await
}

pub(super) async fn read_execution_pg(conn: &mut PgConnection, store_id: &str) -> Result<Data> {
    let mut data = Data::new();
    for &table in EXECUTION_TABLES {
        let order = match table {
            "run_progress" => r#"run_id COLLATE "C""#,
            "work_item_completions" => r#"work_item_id COLLATE "C",attempt_count"#,
            _ => unreachable!("static execution catalog"),
        };
        // Project only receipt metadata. A future payload column must never
        // enter a cold archive implicitly through row serialization.
        let fields = columns(table);
        let query = format!(
            "SELECT TO_JSONB(r)::TEXT FROM
                (SELECT {fields} FROM public.{table} WHERE store_id=$1) r ORDER BY {order}"
        );
        let rows: Vec<String> = sqlx::query_scalar(AssertSqlSafe(query))
            .bind(store_id)
            .fetch_all(&mut *conn)
            .await?;
        data.insert(
            table.to_owned(),
            rows.iter()
                .map(|row| serde_json::from_str(row))
                .collect::<Result<_, _>>()?,
        );
    }
    Ok(data)
}

pub(super) async fn insert_execution_pg(
    conn: &mut PgConnection,
    store_id: &str,
    data: &Data,
) -> Result<()> {
    insert_tables(conn, store_id, data, EXECUTION_TABLES).await
}

async fn insert_tables(
    conn: &mut PgConnection,
    store_id: &str,
    data: &Data,
    tables: &[&str],
) -> Result<()> {
    for &table in tables {
        let cols = columns(table);
        let statement = format!(
            "INSERT INTO public.{table} (store_id,{cols})
            SELECT $1,{cols} FROM jsonb_populate_recordset(NULL::public.{table},$2::jsonb)"
        );
        for rows in data[table].chunks(512) {
            let inserted = sqlx::query(AssertSqlSafe(statement.as_str()))
                .bind(store_id)
                .bind(serde_json::to_string(rows)?)
                .execute(&mut *conn)
                .await?;
            ensure!(
                inserted.rows_affected() == rows.len() as u64,
                "session_import_count_mismatch"
            );
        }
    }
    Ok(())
}
