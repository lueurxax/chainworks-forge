//! A versioned workflow with verified artifact metadata can publish its
//! complete readback alongside the gate. A file export, contract, advisory,
//! closeout or linked implementation result still needs the enriched path.
use super::{gate::Boundary, Store};
use anyhow::{ensure, Context, Result};
use chrono::Utc;
use serde_json::{json, Value};
use sqlx::{PgConnection, Postgres, Transaction};

pub(super) async fn materialize(
    pg: &mut PgConnection,
    store: &Store,
    edge: Boundary<'_>,
    stage: &str,
    revision: i64,
) -> Result<Option<Value>> {
    let run = edge.expected();
    let key = run.id.to_string();
    let (status, end) = match edge {
        Boundary::Dispatch(..) => ("running", None),
        Boundary::Initial(_, _) | Boundary::Manual(_, _) => ("waiting_approval", None),
        Boundary::End(_, at) | Boundary::Tasks(_, at, ..) => ("completed", Some(at.to_rfc3339())),
    };
    let Some((at, implementation, projection)) = prepare(
        pg,
        store,
        &key,
        &run.workflow_snapshot_hash,
        &run.catalog_snapshot_hash,
        status,
        run.current_state.as_deref(),
    )
    .await?
    else {
        return Ok(None);
    };
    let (frontier, noise): (i64, Option<String>) = sqlx::query_as(concat!(
        include_str!("../../../../repos/projections/artifact_check.sql"),
        include_str!("readback_rows.sql"),
        include_str!("readback.sql")
    ))
    .bind(&store.id)
    .bind(&key)
    .bind(status)
    .bind(&run.current_state)
    .bind(&end)
    .bind(&at)
    .bind(&implementation)
    .bind(projection.to_string())
    .bind(revision)
    .bind(stage)
    .fetch_optional(&mut *pg)
    .await?
    .context("checkpoint_projection_changed")?;
    Ok(Some(json!(["checkpoint","materialized",{
        "projection":projection,"implementation":implementation,"frontier":frontier,
        "artifact_noise":noise.map(|s|serde_json::from_str::<Value>(&s)).transpose()?,
        "status":status,"state":run.current_state,"completed_at":end
    }])))
}

async fn prepare(
    pg: &mut PgConnection,
    store: &Store,
    key: &str,
    workflow: &Option<String>,
    catalog: &Option<String>,
    status: &str,
    state: Option<&str>,
) -> Result<Option<(String, String, Value)>> {
    let eligibility: Option<(bool,bool)>=sqlx::query_as(
        "SELECT b.facts->>'versioned_api'='1',
           COALESCE(b.facts->>'workflow_snapshot_hash'=$3 AND b.facts->>'catalog_snapshot_hash'=$4
             AND encode(sha256(convert_to(b.facts->>'workflow_snapshot_json','UTF8')),'hex')=$3
             AND encode(sha256(convert_to(b.facts->>'catalog_snapshot_json','UTF8')),'hex')=$4
             AND (b.facts->>'workflow_snapshot_json')::jsonb#>>'{workflow,execution,artifact_transport}'='versioned_api',false)
         FROM public.publication_guards b
         JOIN public.publication_guards r ON r.store_id=b.store_id AND r.relation='control_runs' AND r.identity=b.identity
         WHERE b.store_id=$1 AND b.relation='control_run_snapshots' AND b.identity=$2
           AND r.facts->>'cancellation_settlement_log' IS NULL
           AND NOT EXISTS(SELECT 1 FROM public.publication_guards e WHERE e.store_id=$1
              AND e.facts->>'run_id'=$2 AND e.relation IN (
                'control_artifact_contract_generations','control_active_artifact_contracts',
                'control_artifact_contract_overrides','control_artifact_contract_advisories',
                'control_closeout_gate_generations','control_code_writer_completion_receipt_links',
                'control_validation_failure_records'))
           AND NOT EXISTS(SELECT 1 FROM public.publication_guards p WHERE p.store_id=$1
              AND p.relation='control_projection_cursors' AND p.facts->>'is_poisoned'='1'
              AND p.facts->>'projection_name' IN ('run_summaries','stage_summaries'))")
        .bind(&store.id).bind(key).bind(workflow).bind(catalog)
        .fetch_optional(&mut *pg).await?;
    let Some((true, valid)) = eligibility else {
        return Ok(None);
    };
    ensure!(valid, "checkpoint_snapshot_changed");
    let at = Utc::now().to_rfc3339();
    let implementation = serde_json::to_string(
        &domain::code_writer_completion::project_implementation_completion(&[]),
    )?;
    let active = json!({
        "schema_version":"active-artifact-index.v1","run_id":key,"generated_at":at,
        "owner":"postgresql","contracts":{},"invalid_required_artifacts":[],
        "advisory_artifacts":[],"operator_overrides":[],"warnings":[],"exported_path":null
    });
    let state = json!({
        "schema_version":"run-state-projection.v1","run_id":key,"status":status,"current_state":state,
        "active_index_owner":"postgresql","active_artifacts":{},"invalid_required_artifacts":[],
        "advisory_artifacts":[],"operator_overrides":[],"warnings":[],"exported_path":null
    });
    let projection = json!({
        "run_id":key,"active_index_json":active.to_string(),"run_state_json":state.to_string(),
        "exported_active_index_path":null,"exported_run_state_path":null,"updated_at":at
    });

    Ok(Some((at, implementation, projection)))
}

/// A second notification or cold recovery of a previously committed
/// revision must not create another writer obligation after its delivery.
/// The same eligibility and per-run locks apply as for the original edge.
pub(crate) async fn redeliver(
    mut tx: crate::session_store::authority::native::Tx,
    key: &str,
    revision: i64,
    expected: &crate::session_store::progress::Checkpoint<'_>,
    paired: bool,
) -> Result<bool> {
    let Some(change) = startup::readback(&mut tx,key).await? else {
        tx.rollback().await?;
        return Ok(false);
    };
    let row = &change[2];
    ensure!(row["status"]==expected.status && row["state"].as_str()==expected.state
        && row["completed_at"].as_str()==expected.completed_at, "progress_checkpoint_source_changed");
    let matched = sqlx::query(
        "UPDATE public.run_progress SET applied_revision=$3 WHERE store_id=$1 AND run_id=$2
         AND revision=$3 AND applied_revision<revision AND run_status=$4
         AND current_state IS NOT DISTINCT FROM $5 AND completed_at IS NOT DISTINCT FROM $6",
    )
    .bind(&tx.id)
    .bind(key)
    .bind(revision)
    .bind(expected.status)
    .bind(expected.state)
    .bind(expected.completed_at)
    .execute(&mut *tx.pg)
    .await?;
    ensure!(matched.rows_affected()==1,"progress_checkpoint_source_changed");
    startup::finish(tx, vec![change], paired).await?;
    Ok(true)
}

mod startup;
pub(crate) use startup::{finish, health, health_sample, lock_artifacts, ordinary, readback_locked, rebuild};
#[cfg(test)]
pub(crate) use startup::readback;
// Only paired historical consumers use this ordered change. It cannot grant
// a revision, release a provider, or acknowledge a newer invalidation.
