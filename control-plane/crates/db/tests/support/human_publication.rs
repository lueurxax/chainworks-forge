use anyhow::Result;
use db::repos::{review_source_access, workflow_outputs};
use domain::ids::{RunId, StageExecutionId};
use sqlx::PgPool;
use std::collections::BTreeMap;

pub async fn accepted_source(
    pool: &PgPool,
    run: RunId,
) -> Result<review_source_access::SourceProvenance> {
    let stage = StageExecutionId::new().to_string();
    sqlx::query("INSERT INTO stage_executions(id,run_id,stage_id,label,status,started_at) VALUES ($1,$2,'presentation','presentation','running','2026-12-10T00:00:00Z')")
        .bind(&stage).bind(run.to_string()).execute(pool).await?;
    let generation = workflow_outputs::commit(
        pool,
        &workflow_outputs::CommitOutputs {
            run_id: run,
            stage_execution_id: &stage,
            agent_execution_id: None,
            expected_generation: 0,
            idempotency_key: "test-presentation-source",
            inputs: &[],
            outputs: &BTreeMap::from([("presentation_source".into(), "fixture".into())]),
        },
    )
    .await?;
    Ok(
        review_source_access::workflow_reference_at(pool, run, "presentation_source", generation)
            .await?
            .into(),
    )
}
