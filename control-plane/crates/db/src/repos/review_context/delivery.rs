//! One snapshot for independent decisions, actual delivery metadata and shadow
//! observations. External callers must authorize the complete source set.
use anyhow::Result;
use domain::{ids::RunId, review_context::SourceReference};
use serde_json::{json, Value};
use sqlx::{Connection, SqliteConnection, SqlitePool};

pub async fn readback_json(pool: &SqlitePool, run: RunId) -> Result<Value> {
    let mut connection = pool.acquire().await?;
    let mut tx = connection.begin().await?;
    let result = readback_json_conn(&mut tx, run).await?;
    tx.commit().await?;
    Ok(result)
}

pub async fn readback_json_conn(conn: &mut SqliteConnection, run: RunId) -> Result<Value> {
    super::capture::capture_conn(conn, run).await?.into_value()
}

pub(super) async fn delivery(conn: &mut SqliteConnection, run: RunId) -> Result<Value> {
    let packet:Option<String>=sqlx::query_scalar("SELECT validation_failure_json FROM stage_executions WHERE run_id=? AND json_valid(validation_failure_json) AND json_extract(validation_failure_json,'$.review_package_status') IS NOT NULL ORDER BY started_at DESC,id DESC LIMIT 1")
        .bind(run.to_string()).fetch_optional(&mut *conn).await?;
    if let Some(packet) = packet {
        let packet: Value = serde_json::from_str(&packet)?;
        let mut delivery = json!({});
        for field in [
            "review_pass_id",
            "accepted_review_generation",
            "selection_manifest_generation",
            "selection_manifest_sha256",
            "writer_input_manifest_sha256",
            "stage_execution_id",
            "attempt_number",
            "review_package_status",
            "review_package_reason_code",
            "backend_decision",
            "reconstruction_attempted",
            "frozen_mode_preserved",
            "review_package_duration_ms",
            "review_package_dispatch_duration_ms",
            "review_package_dispatch_checks",
            "review_package_authorization_duration_ms",
            "review_package_authorization_checks",
            "review_package_attempt_count",
            "review_package_total_duration_ms",
            "review_package_hold_count",
            "review_package_assembly_checks",
            "review_package_assembly_count",
            "review_package_revalidation_count",
            "review_package_revalidation_duration_ms",
            "review_package_authorization_count",
            "review_package_observed_at",
            "retained_source_reconstruction_count",
            "retained_source_reconstruction_reason",
        ] {
            if let Some(v) = packet
                .get(field)
                .filter(|v| !v.is_object() && !v.is_array())
            {
                delivery[field] = v.clone();
            }
        }
        let mut sources = Vec::new();
        if let Some(inputs) = packet
            .pointer("/writer_input_manifest/inputs")
            .and_then(Value::as_array)
        {
            for input in inputs {
                if let (Some(name), Some(generation), Some(hash)) = (
                    input["name"].as_str(),
                    input["producing_generation"].as_i64(),
                    input["source_sha256"].as_str(),
                ) {
                    sources.push(SourceReference {
                        run_id: run,
                        name: name.into(),
                        producing_generation: generation,
                        source_sha256: hash.into(),
                    });
                }
            }
        }
        delivery["sources"] = serde_json::to_value(sources)?;
        Ok(delivery)
    } else {
        Ok(Value::Null)
    }
}
