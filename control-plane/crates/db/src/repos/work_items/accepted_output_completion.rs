use super::*;
use crate::writer::begin_registered_immediate_transaction;

#[derive(Debug, thiserror::Error)]
#[error("accepted_workflow_output_completion_deferred")]
pub struct AcceptedWorkflowOutputCompletionDeferred;

/// A projection failure can requeue an invocation after its immutable output
/// and terminal execution committed. Reconcile only that exact accepted attempt;
/// a runtime-facts flag alone is insufficient authority to skip execution.
pub async fn complete_accepted_workflow_output_attempt(
    pool: &SqlitePool,
    id: &str,
    expected: AgentExecutionId,
    capacity: &InvokeAgentCapacityConfig,
) -> Result<Option<scheduler::RefreshQueueSummariesResult>> {
    let mut conn = pool.acquire().await?;
    if !accepted_current_attempt(&mut conn, id, expected).await? {
        return Ok(None);
    }
    drop(conn);
    // From this point an accepted current outcome has been proven. Failure to
    // finish queue bookkeeping must not turn it into a failed invocation.
    let completion = async {
        let mut tx = begin_registered_immediate_transaction(
            pool,
            crate::writer::class_a_operation(
                "work_items.complete",
                crate::write_class::WriteLane::CriticalBarrier,
                format!("accepted-output:{id}"),
            ),
            "work_items.complete",
        )
        .await?;
        if !accepted_current_attempt(&mut tx, id, expected).await? {
            tx.commit().await?;
            return Ok(None);
        }
        let refresh = complete_attempt_tx(&mut tx, id, Some(expected), capacity).await?;
        tx.commit().await?;
        Ok(Some(refresh))
    }
    .await;
    completion
        .map_err(|error: anyhow::Error| error.context(AcceptedWorkflowOutputCompletionDeferred))
}

async fn accepted_current_attempt(
    conn: &mut sqlx::SqliteConnection,
    id: &str,
    expected: AgentExecutionId,
) -> Result<bool> {
    // Metadata only: original completion is independent of PostgreSQL health.
    // The writer repeats this predicate before the existing completion CAS.
    sqlx::query_scalar(
        r#"SELECT EXISTS(
          SELECT 1 FROM work_items w
          JOIN agent_executions e ON e.id=?2 AND e.status IN ('completed','failed')
          JOIN stage_executions s ON s.id=e.stage_execution_id AND s.run_id=w.run_id
          JOIN artifact_source_generation_claims claim
            ON claim.run_id=w.run_id AND claim.owner_kind='stage_execution'
           AND claim.owner_id=s.id AND claim.stage_execution_id=s.id
           AND claim.agent_execution_id=e.id AND claim.source_work_item_id=w.id
           AND claim.claim_state='closed' AND claim.closed_at IS NOT NULL
           AND claim.superseding_work_item_id IS NULL AND claim.superseded_at IS NULL
           AND claim.superseded_by_agent_execution_id IS NULL
          JOIN workflow_output_generations g
            ON g.run_id=w.run_id AND g.stage_execution_id=s.id AND g.agent_execution_id=e.id
          JOIN review_storage_acceptances a
            ON a.run_id=g.run_id AND a.generation=g.generation AND a.request_hash=g.request_hash
          JOIN review_storage_candidates c
            ON c.candidate_id=a.candidate_id AND c.run_id=g.run_id AND c.state='accepted'
           AND c.request_hash=g.request_hash AND c.manifest_hash=a.manifest_hash
           AND c.idempotency_key=g.idempotency_key AND c.route_epoch=a.route_epoch
          WHERE w.id=?1 AND w.kind='invoke_agent' AND w.status IN ('running','completed')
            AND json_valid(w.payload_json) AND json_valid(c.manifest_json)
            AND json_extract(w.payload_json,'$.workflow_data_plane')='forge_api_v1'
            AND json_extract(w.payload_json,'$.run_id')=w.run_id
            AND json_extract(w.payload_json,'$.stage_execution_id')=s.id
            AND json_extract(w.payload_json,'$.stage_id')=s.stage_id AND w.stage_id=s.stage_id
            AND json_extract(w.payload_json,'$.agent_id')=e.agent_id
            AND json_extract(w.payload_json,'$.p058_claimed.agent_execution_id')=e.id
            AND json_extract(w.payload_json,'$.workflow_output_execution')=e.id
            AND json_extract(w.payload_json,'$.workflow_output_generation')=g.base_generation
            AND c.expected_generation=g.base_generation
            AND json_extract(c.manifest_json,'$.run_id')=g.run_id
            AND json_extract(c.manifest_json,'$.expected_generation')=g.base_generation
            AND json_extract(a.receipt_json,'$.run_id')=g.run_id
            AND json_extract(a.receipt_json,'$.generation')=g.generation
            AND json_extract(a.receipt_json,'$.candidate_id')=c.candidate_id
            AND json_extract(a.receipt_json,'$.manifest_hash')=c.manifest_hash
            AND EXISTS(SELECT 1 FROM workflow_output_versions v
                       WHERE v.run_id=g.run_id AND v.generation=g.generation)
            AND (SELECT COUNT(*) FROM workflow_output_versions v
                 WHERE v.run_id=g.run_id AND v.generation=g.generation)
              = (SELECT COUNT(*) FROM json_each(c.manifest_json,'$.outputs'))
            AND NOT EXISTS(
              SELECT 1 FROM json_each(c.manifest_json,'$.outputs') output
              WHERE NOT EXISTS(
                SELECT 1 FROM workflow_output_versions v
                WHERE v.run_id=g.run_id AND v.generation=g.generation AND v.name=output.key
                  AND v.sha256=json_extract(output.value,'$.sha256')
                  AND json_extract(output.value,'$.access_scope_id')='workflow-output:'||g.run_id||'/'||v.name
                  AND (NOT EXISTS(SELECT 1 FROM json_each(c.manifest_json,'$.remote_outputs') remote
                                  WHERE remote.value=v.name)
                       OR EXISTS(SELECT 1 FROM review_storage_locations location
                                 WHERE location.run_id=v.run_id AND location.generation=v.generation
                                   AND location.name=v.name AND location.candidate_id=c.candidate_id
                                   AND location.sha256=v.sha256
                                   AND location.access_scope_id=json_extract(output.value,'$.access_scope_id')))))
            AND NOT EXISTS(
              SELECT value FROM json_each(w.payload_json,'$.task_inputs')
              EXCEPT SELECT value FROM json_each(g.inputs_json))
            AND NOT EXISTS(
              SELECT value FROM json_each(g.inputs_json)
              EXCEPT SELECT value FROM json_each(w.payload_json,'$.task_inputs'))
            AND NOT EXISTS(
              SELECT value FROM json_each(c.manifest_json,'$.inputs')
              EXCEPT SELECT value FROM json_each(g.inputs_json))
            AND NOT EXISTS(
              SELECT value FROM json_each(g.inputs_json)
              EXCEPT SELECT value FROM json_each(c.manifest_json,'$.inputs'))
            AND NOT EXISTS(SELECT 1 FROM host_interruption_affected_executions host
                           WHERE host.agent_execution_id=e.id)
        )"#,
    )
    .bind(id)
    .bind(expected.to_string())
    .fetch_one(conn)
    .await
    .context("check exact accepted workflow-output attempt before completion")
}
