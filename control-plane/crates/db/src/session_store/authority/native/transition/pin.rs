//! Bind the writer's exact input and review summary to its producing stage.
//! Both the stage packet and the transition must survive the same commit.
use super::{destination, Basis, Cursor, Store};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use sqlx::PgConnection;

pub(super) async fn write(
    conn: &mut PgConnection,
    store: &Store,
    basis: &Basis,
    cursor: &Cursor,
) -> Result<Option<Value>> {
    let Some(pin) = basis.pin.as_ref() else {
        return Ok(None);
    };
    let source: Value = serde_json::from_str(&basis.source)?;
    let stage = source["id"].as_str().context("missing_transition_stage")?;
    let selected = cursor
        .selected_transition_id
        .as_deref()
        .context("missing_transition_id")?;
    ensure!(
        pin["source_stage_execution_id"] == stage
            && pin["to_state_id"] == destination(cursor)?
            && pin["selected_transition_id"] == selected
            && pin["snapshot_generation"] == basis.generation
            && (pin["input"].is_object() || pin["review_summary"].is_object()),
        "transition_pin_scope_changed"
    );
    for (field, reference) in [
        ("input", &pin["input"]),
        ("review_summary", &pin["review_summary"]),
    ] {
        if reference.is_null() {
            continue;
        }
        let name = reference["name"]
            .as_str()
            .context("missing_transition_name")?;
        ensure!(
            reference["agent_execution_id"].is_null()
                || reference["agent_execution_id"].is_string(),
            "transition_pin_agent_invalid"
        );
        ensure!(
            if field == "input" {
                reference["stage_execution_id"] == stage
            } else {
                name == "proposal_review_summary"
            },
            "transition_pin_producer_changed"
        );
        let verified:bool=sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM public.workflow_output_versions v
                JOIN public.workflow_output_generations g USING(store_id,run_id,generation)
                WHERE v.store_id=$1 AND v.run_id=$2 AND v.name=$3 AND v.generation=$4
                  AND v.generation<=$5 AND v.sha256=$6 AND g.stage_execution_id=$7
                  AND g.agent_execution_id IS NOT DISTINCT FROM $8
                  AND NOT EXISTS (SELECT 1 FROM public.workflow_output_versions n
                     WHERE n.store_id=$1 AND n.run_id=$2 AND n.name=$3 AND n.generation>$4 AND n.generation<=$5)
                  AND NOT EXISTS (SELECT 1 FROM public.workflow_output_absences a
                     WHERE a.store_id=$1 AND a.run_id=$2 AND a.name=$3 AND a.generation>=$4 AND a.generation<=$5))")
            .bind(&store.id).bind(&cursor.run_id).bind(name).bind(reference["producing_generation"].as_i64())
            .bind(basis.generation).bind(reference["source_sha256"].as_str())
            .bind(reference["stage_execution_id"].as_str()).bind(reference["agent_execution_id"].as_str())
            .fetch_one(&mut *conn).await?;
        ensure!(verified, "transition_pin_version_changed");
    }
    let prior: Option<String> = sqlx::query_scalar(
        "SELECT facts->>'evidence_packet_json' FROM public.publication_guards
        WHERE store_id=$1 AND relation='control_stage_executions' AND identity=$2
          AND facts->>'run_id'=$3 AND facts->>'stage_id'=$4 AND facts ? 'evidence_packet_json'
          AND facts @> ($5::jsonb-'rowid') FOR UPDATE",
    )
    .bind(&store.id)
    .bind(stage)
    .bind(&cursor.run_id)
    .bind(&cursor.current_state_id)
    .bind(&basis.source)
    .fetch_one(&mut *conn)
    .await?;
    let mut packet: Value = serde_json::from_str(prior.as_deref().unwrap_or("{}"))?;
    ensure!(packet.is_object(), "invalid_transition_evidence");
    if packet["p113_writer_transitions"].is_null() {
        packet["p113_writer_transitions"] = json!({});
    }
    let pins = packet["p113_writer_transitions"]
        .as_object_mut()
        .context("invalid_transition_pins")?;
    if let Some(stored) = pins.get(selected) {
        ensure!(stored == pin, "transition_pin_conflict");
        return Ok(None);
    }
    pins.insert(selected.to_string(), pin.clone());
    let after = packet.to_string();
    let n=sqlx::query("UPDATE public.publication_guards SET facts=jsonb_set(facts,'{evidence_packet_json}',to_jsonb($3::text))
        WHERE store_id=$1 AND relation='control_stage_executions' AND identity=$2 AND facts->>'evidence_packet_json' IS NOT DISTINCT FROM $4")
        .bind(&store.id).bind(stage).bind(&after).bind(&prior).execute(conn).await?;
    ensure!(n.rows_affected() == 1, "transition_pin_conflict");
    Ok(Some(json!({"stage":stage,"before":prior,"after":after})))
}
