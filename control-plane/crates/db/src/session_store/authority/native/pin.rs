//! Bind the input snapshot once, under the same owner and work-item lock
//! as the claim. An already pinned attempt is checked again on replay.
use super::{begin, standalone, Store, Tx, REMOTE_DEADLINE};
use crate::repos::{review_context::reviewer_assignments, workflow_outputs::OutputError};
use anyhow::{ensure, Context, Result};
use domain::ids::{AgentExecutionId, RunId};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sqlx::{PgConnection, PgPool};
use std::sync::Arc;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Binding {
    run: RunId,
    item: String,
    execution: AgentExecutionId,
    attempt: i64,
    before: String,
    after: String,
}

pub async fn pin_workflow_inputs(
    pool: &PgPool,
    run: RunId,
    item: &str,
    execution: AgentExecutionId,
) -> Result<Option<i64>> {
    tokio::time::timeout(REMOTE_DEADLINE, async {
        let Some(tx) = begin(pool).await? else {
            return Ok(None);
        };
        apply(tx, run, item, execution, true).await.map(Some)
    })
    .await
    .context("input_pin_outcome_unknown")?
}

pub(crate) async fn direct(
    store: &Arc<Store>,
    run: RunId,
    item: &str,
    execution: AgentExecutionId,
) -> Result<i64> {
    tokio::time::timeout(REMOTE_DEADLINE, async {
        apply(standalone(store).await?, run, item, execution, false).await
    })
    .await
    .context("input_pin_outcome_unknown")?
}

async fn apply(
    mut tx: Tx,
    run: RunId,
    item: &str,
    execution: AgentExecutionId,
    project: bool,
) -> Result<i64> {
    let (before,attempt,stage,role,head,settled):(String,i64,String,String,i64,i64)=sqlx::query_as(
        "SELECT w.payload_json,w.attempt_count,s.identity,a.facts->>'agent_id',
            COALESCE((SELECT MAX(generation) FROM public.workflow_output_generations
                      WHERE store_id=$1 AND run_id=$2),0),
            COALESCE((SELECT MAX(generation) FROM public.publication_settlements
                      WHERE store_id=$1 AND run_id=$2),0)
         FROM public.work_items w
         JOIN public.publication_guards r ON r.store_id=w.store_id AND r.relation='runs' AND r.identity=w.run_id
         JOIN public.publication_guards a ON a.store_id=w.store_id AND a.relation='agent_executions'
              AND a.identity=$4 AND a.facts->>'status'='running' AND a.facts->>'owner_kind'='stage_execution'
         JOIN public.publication_guards s ON s.store_id=w.store_id AND s.relation='stage_executions'
              AND s.identity=a.facts->>'stage_execution_id' AND a.facts->>'owner_id'=s.identity
              AND s.facts->>'run_id'=w.run_id AND s.facts->>'stage_id'=w.stage_id AND s.facts->>'status'='running'
         JOIN public.publication_guards c ON c.store_id=w.store_id AND c.relation='artifact_source_generation_claims'
              AND c.facts->>'source_work_item_id'=w.id AND c.facts->>'agent_execution_id'=a.identity
              AND c.facts->>'owner_kind'='stage_execution' AND c.facts->>'owner_id'=s.identity
              AND c.facts->>'stage_execution_id'=s.identity AND c.facts->>'run_id'=w.run_id
              AND c.facts->>'claim_state'='active' AND c.facts->>'closed_at' IS NULL
              AND c.facts->>'superseding_work_item_id' IS NULL AND c.facts->>'superseded_at' IS NULL
              AND c.facts->>'superseded_by_agent_execution_id' IS NULL
         WHERE w.store_id=$1 AND w.run_id=$2 AND w.id=$3 AND w.kind='invoke_agent' AND w.status='running'
           AND NOT EXISTS (SELECT 1 FROM public.publication_guards WHERE store_id=$1 AND relation='review_source_quarantine')
         FOR UPDATE OF w FOR SHARE OF a,c,s,r")
        .bind(&tx.id).bind(run.to_string()).bind(item).bind(execution.to_string())
        .fetch_optional(&mut *tx.pg).await?.context(OutputError::Scope)?;
    ensure!(settled <= head, "input_pin_frontier_incomplete");
    let mut payload: Value = serde_json::from_str(&before)?;
    ensure!(
        payload["p058_claimed"]["agent_execution_id"] == execution.to_string()
            && payload["stage_execution_id"] == stage
            && payload["agent_id"] == role
            && payload["run_id"] == run.to_string(),
        OutputError::Scope
    );
    let selected = select_input(&mut tx, run, item, &payload, head).await?;
    if payload["workflow_output_execution"] == execution.to_string() {
        let prior = payload["workflow_output_generation"]
            .as_i64()
            .context(OutputError::Scope)?;
        ensure!(
            payload["workflow_data_plane"] == "forge_api_v1"
                && (0..=head).contains(&prior)
                && selected.is_none_or(|value| value == prior),
            OutputError::Scope
        );
        tx.pg.rollback().await?;
        return Ok(prior);
    }
    let generation = selected.unwrap_or(head);
    payload["workflow_data_plane"] = json!("forge_api_v1");
    payload["workflow_output_generation"] = json!(generation);
    payload["workflow_output_execution"] = json!(execution);
    let after = serde_json::to_string(&payload)?;
    let result=sqlx::query("UPDATE public.work_items SET payload_json=$6 WHERE store_id=$1 AND run_id=$2
        AND id=$3 AND kind='invoke_agent' AND status='running' AND attempt_count=$4 AND payload_json=$5")
        .bind(&tx.id).bind(run.to_string()).bind(item).bind(attempt).bind(&before).bind(&after)
        .execute(&mut *tx.pg).await?;
    ensure!(result.rows_affected() == 1, OutputError::Scope);
    tx.commit(None).await?;
    Ok(generation)
}

async fn select_input(
    tx: &mut Tx,
    run: RunId,
    item: &str,
    p: &Value,
    head: i64,
) -> Result<Option<i64>> {
    let mut selected = None;
    let stage = p["stage_execution_id"]
        .as_str()
        .context(OutputError::Scope)?;
    if let Some(value) = p.get("p113_input_generation") {
        let generation = value.as_i64().context(OutputError::Scope)?;
        let handoff = &p["p113_review_context"];
        ensure!(
            (1..=head).contains(&generation)
                && handoff["accepted_generation"].as_i64() == Some(generation)
                && handoff["stage_execution_id"] == stage
                && handoff["run_id"] == run.to_string(),
            OutputError::Scope
        );
        selected = Some(generation);
    }
    if p.get("p060_input_generation").is_some() || p.get("p060_input_record").is_some() {
        let generation = p["p060_input_generation"]
            .as_i64()
            .context(OutputError::Scope)?;
        let name = p["p060_input_record"]
            .as_str()
            .context(OutputError::Scope)?;
        ensure!(
            (1..=head).contains(&generation)
                && matches!(name, "agent_selection_plan_v1" | "review_corpus_bundle_v2"),
            OutputError::Scope
        );
        let source:String=sqlx::query_scalar("SELECT g.stage_execution_id FROM public.workflow_output_generations g
            JOIN public.workflow_output_versions v USING(store_id,run_id,generation)
            WHERE g.store_id=$1 AND g.run_id=$2 AND g.generation=$3 AND g.agent_execution_id IS NULL AND v.name=$4")
            .bind(&tx.id).bind(run.to_string()).bind(generation).bind(name)
            .fetch_optional(&mut *tx.pg).await?.context(OutputError::Scope)?;
        if source != stage {
            ensure!(p["targeted_retry"].is_object(), OutputError::Scope);
            let (pg, store) = (&mut *tx.pg, tx.id.as_str());
            if name == "agent_selection_plan_v1" {
                reviewer_assignments::verify_retry(pg, store, run, item, p, &source).await?;
            } else {
                reviewer_assignments::verify_aggregator_retry(pg, store, run, item, p, &source)
                    .await?;
            }
        }
        selected = Some(generation);
    }
    if let Some(value) = p.get("p117_branch_frontier") {
        let frontier = value.as_i64().context(OutputError::Scope)?;
        let input = &p["p117_branch_input"];
        let generation = input["producing_generation"]
            .as_i64()
            .context(OutputError::Scope)?;
        ensure!(
            (1..=head).contains(&frontier) && (1..=frontier).contains(&generation),
            OutputError::Scope
        );
        ensure!(
            input["agent_execution_id"].is_null() || input["agent_execution_id"].is_string(),
            OutputError::Scope
        );
        sqlx::query("SELECT 1 FROM public.workflow_output_versions v
            JOIN public.workflow_output_generations g USING(store_id,run_id,generation)
            WHERE v.store_id=$1 AND v.run_id=$2 AND v.name=$3 AND g.stage_execution_id=$4
              AND g.agent_execution_id IS NOT DISTINCT FROM $5 AND v.sha256=$6 AND v.generation=$7
              AND v.generation=(SELECT MAX(n.generation) FROM public.workflow_output_versions n
                 WHERE n.store_id=v.store_id AND n.run_id=v.run_id AND n.name=v.name AND n.generation<=$8)")
            .bind(&tx.id).bind(run.to_string()).bind(input["name"].as_str()).bind(input["stage_execution_id"].as_str())
            .bind(input["agent_execution_id"].as_str()).bind(input["source_sha256"].as_str()).bind(generation).bind(frontier)
            .fetch_optional(&mut *tx.pg).await?.context(OutputError::Scope)?;
        selected = Some(frontier);
    }
    Ok(selected)
}
