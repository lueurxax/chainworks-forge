// boundary-no-op: P058 and P061 accept answers of a superseded attempt and of its retry the same way.
use domain::ids::{AgentExecutionId, RunId, StageExecutionId};

/// Bind the attempt to its work item as the worker does and accept its answer.
pub(super) async fn answer(
    pool: &sqlx::PgPool,
    item: &str,
    run_id: RunId,
    stage: StageExecutionId,
    agent: AgentExecutionId,
    body: &str,
) -> anyhow::Result<i64> {
    let agent = agent.to_string();
    sqlx::query(
        "UPDATE work_items SET payload_json=(payload_json::jsonb||jsonb_build_object('task_inputs','[]'::jsonb,
            'task_outputs','[\"change_note\"]'::jsonb,'workflow_data_plane','forge_api_v1',
            'workflow_output_generation',0,'workflow_output_execution',$1::text))::text
         WHERE id=$2 AND forge.field(payload_json,'$.p058_claimed.agent_execution_id')=$1",
    )
    .bind(&agent)
    .bind(item)
    .execute(pool)
    .await?;
    let outputs = std::collections::BTreeMap::from([("change_note".to_owned(), body.to_owned())]);
    db::repos::workflow_outputs::commit(
        pool,
        &db::repos::workflow_outputs::CommitOutputs {
            run_id,
            stage_execution_id: &stage.to_string(),
            agent_execution_id: Some(&agent),
            expected_generation: 0,
            idempotency_key: &format!("answer:{agent}"),
            inputs: &[],
            outputs: &outputs,
        },
    )
    .await
}

pub(super) async fn assert_late_answer_refused(
    pool: &sqlx::PgPool,
    item: &str,
    run_id: RunId,
    stage: StageExecutionId,
    agent: AgentExecutionId,
) {
    use db::repos::workflow_outputs::OutputError;
    let refused = answer(pool, item, run_id, stage, agent, "late").await.unwrap_err();
    assert!(matches!(refused.downcast_ref(), Some(OutputError::Scope)), "{refused:#}");
}

pub(super) async fn accepted_answers(pool: &sqlx::PgPool, run_id: RunId) -> Vec<(i64, String, String)> {
    let mut accepted = Vec::new();
    for generation in 1..=db::repos::workflow_outputs::current_generation(pool, run_id).await.unwrap() {
        let record = db::repos::workflow_outputs::read_at(pool, run_id, "change_note", generation).await.unwrap().unwrap();
        accepted.push((record.generation, record.agent_execution_id.unwrap(), record.content));
    }
    accepted
}
