//! A short, ordered batch of immutable system outputs in a single authorization walk.
//! No permission result, provider identity or receipt survives the call.
use super::{
    search_postgres::Generation, PolicyRule, Recipient, SourceProvenance, SourceReference,
};
use anyhow::Result;
use domain::ids::RunId;
use sqlx::{Connection, PgConnection};
use std::collections::HashMap;

pub(super) struct Batch {
    run: RunId,
    generation: i64,
    row: Generation,
    hashes: HashMap<String, String>,
}

pub(super) async fn generation(
    conn: &mut PgConnection,
    batch: &mut Option<Batch>,
    source: &SourceReference,
    pending: &[SourceProvenance],
    rules: &[PolicyRule],
    recipient: &Recipient,
) -> Result<Option<Generation>> {
    if let Some(saved) = batch {
        if saved.run == source.run_id && saved.generation == source.producing_generation {
            if let Some(hash) = saved.hashes.remove(&source.name) {
                let mut row = saved.row.clone();
                row.2 = hash;
                return Ok(Some(row));
            }
        }
        *batch = None;
    }

    // Only look ahead within the same generation. Check each node again in
    // walk order, including policy, hash, producer and transitive dependencies.
    let mut names = vec![source.name.as_str()];
    let mut bytes = source.name.len();
    if conn.is_in_transaction() {
        for item in pending.iter().take(127) {
            let SourceProvenance::WorkflowOutput { source: next } = item else {
                break;
            };
            bytes = bytes.saturating_add(next.name.len());
            if bytes > 32 * 1024
                || next.run_id != source.run_id
                || next.producing_generation != source.producing_generation
                || next.validate().is_err()
                || next.name.contains('\0')
                || rules
                    .iter()
                    .any(|r| r.source_name == next.name && r.denies_recipient(recipient))
            {
                break;
            }
            names.push(&next.name);
        }
    }
    if names.len() == 1 {
        return Ok(sqlx::query_as(
            "SELECT g.inputs_json,g.base_generation,v.sha256,g.stage_execution_id,
                    g.agent_execution_id,s.stage_id,a.agent_id,g.idempotency_key
             FROM workflow_output_versions v
             JOIN workflow_output_generations g ON g.run_id=v.run_id AND g.generation=v.generation
             JOIN stage_executions s ON s.id=g.stage_execution_id AND s.run_id=g.run_id
             LEFT JOIN agent_executions a ON a.id=g.agent_execution_id AND a.stage_execution_id=s.id
             WHERE v.run_id=$1 AND v.name=$2 AND v.generation=$3",
        )
        .bind(source.run_id.to_string())
        .bind(&source.name)
        .bind(source.producing_generation)
        .fetch_optional(conn)
        .await?);
    }

    // Parameterize the exact version key even after ANALYZE. Load stage data
    // once, without fetching bodies or expanding the whole run's version table.
    type Row = (
        String,
        i64,
        String,
        Option<String>,
        String,
        Option<String>,
        String,
        sqlx::types::Json<HashMap<String, String>>,
    );
    let joined: Option<Row> = sqlx::query_as(
        "SELECT g.inputs_json,g.base_generation,g.stage_execution_id,g.agent_execution_id,
                s.stage_id,a.agent_id,g.idempotency_key,
                (SELECT COALESCE(jsonb_object_agg(w.name,v.sha256),'{}'::jsonb)
                 FROM unnest($3::text[]) w(name)
                 CROSS JOIN LATERAL (
                    SELECT sha256 FROM workflow_output_versions v
                    WHERE v.run_id=$1 AND v.generation=$2 AND v.name=w.name
                      AND (w.name=$4 OR octet_length(v.sha256)=64)
                    OFFSET 0
                 ) v)
         FROM workflow_output_generations g
         JOIN stage_executions s ON s.id=g.stage_execution_id AND s.run_id=g.run_id
         LEFT JOIN agent_executions a ON a.id=g.agent_execution_id AND a.stage_execution_id=s.id
         WHERE g.run_id=$1 AND g.generation=$2",
    )
    .bind(source.run_id.to_string())
    .bind(source.producing_generation)
    .bind(names)
    .bind(&source.name)
    .fetch_optional(conn)
    .await?;
    let Some((inputs, base, stage, producer, label, role, key, sqlx::types::Json(mut hashes))) =
        joined
    else {
        return Ok(None);
    };
    let Some(hash) = hashes.remove(&source.name) else {
        return Ok(None);
    };
    let row = (inputs, base, hash, stage, producer, label, role, key);
    if row.4.is_none() && !hashes.is_empty() {
        *batch = Some(Batch {
            run: source.run_id,
            generation: source.producing_generation,
            row: row.clone(),
            hashes,
        });
    }
    Ok(Some(row))
}
