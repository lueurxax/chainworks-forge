use std::collections::{BTreeMap, BTreeSet};

use anyhow::Result;
use chrono::Utc;
use domain::ids::RunId;
use serde::{Deserialize, Serialize};
use sqlx::{sqlite::SqliteRow, Row, SqliteConnection, SqlitePool};

use super::{check_base, fingerprint, objects, validate_request, CommitOutputs, OutputError};
use crate::write_class::WriteLane;
use crate::writer::{begin_registered_immediate_transaction, class_a_operation};

mod recovery;
pub use recovery::{current_submission, interrupted_submission};

#[derive(Debug)]
pub struct OutputSubmission {
    pub stage_execution_id: String,
    pub agent_execution_id: String,
    pub expected_generation: i64,
    pub idempotency_key: String,
    pub outputs: BTreeMap<String, String>,
}

#[derive(Deserialize, Serialize)]
pub(super) struct TaskPayload {
    pub(super) task_name: String,
    pub task_inputs: Vec<String>,
    pub(super) task_outputs: Vec<String>,
    #[serde(default)]
    pub declared_outputs: Vec<DeclaredOutput>,
    workflow_output_generation: i64,
}

#[derive(Deserialize, Serialize)]
pub(super) struct DeclaredOutput {
    pub output_name: String,
    pub companion_output_name: Option<String>,
}

/// Recover a private draft for this execution only. A draft can be incomplete
/// and is never visible to `read_at` or to transition predicates.
pub async fn read_submission(
    pool: &SqlitePool,
    run_id: RunId,
    stage_execution_id: &str,
    agent_execution_id: &str,
) -> Result<Option<OutputSubmission>> {
    let mut conn = pool.acquire().await?;
    let row = sqlx::query(
        "SELECT stage_execution_id, agent_execution_id, expected_generation, idempotency_key, output_hashes_json
         FROM workflow_output_submissions WHERE run_id = ? AND stage_execution_id = ? AND agent_execution_id = ?",
    ).bind(run_id.to_string()).bind(stage_execution_id).bind(agent_execution_id)
     .fetch_optional(&mut *conn).await?;
    decode_submission(&mut conn, row).await
}

/// Return an earlier private draft of the same frozen task for explicit repair.
/// A different run, task, stage or agent cannot contribute a correction basis.
pub async fn latest_submission_for_task(
    pool: &SqlitePool,
    run_id: RunId,
    stage_id: &str,
    agent_id: &str,
    task_name: &str,
    before_exec: &str,
) -> Result<Option<OutputSubmission>> {
    let mut conn = pool.acquire().await?;
    let row = sqlx::query(
        "SELECT d.stage_execution_id, d.agent_execution_id, d.expected_generation, d.idempotency_key, d.output_hashes_json
         FROM workflow_output_submissions d
         JOIN workflow_output_submission_origins origin ON origin.run_id=d.run_id
            AND origin.agent_execution_id=d.agent_execution_id AND origin.stage_execution_id=d.stage_execution_id
         JOIN agent_executions old ON old.id = d.agent_execution_id AND old.stage_execution_id = d.stage_execution_id
         JOIN stage_executions s ON s.id = d.stage_execution_id AND s.run_id = d.run_id
         JOIN agent_executions cur ON cur.id = ?1 AND cur.agent_id = old.agent_id AND old.rowid < cur.rowid
         JOIN stage_executions cur_stage ON cur_stage.id = cur.stage_execution_id
                                        AND cur_stage.run_id = d.run_id AND cur_stage.stage_id = s.stage_id
                                        AND cur_stage.iteration = s.iteration
         JOIN artifact_source_generation_claims claim ON claim.run_id=d.run_id
            AND claim.stage_execution_id=cur_stage.id AND claim.agent_execution_id=cur.id
            AND claim.claim_state='active' AND claim.closed_at IS NULL
         JOIN work_items current_item ON current_item.id=claim.source_work_item_id
            AND current_item.run_id=d.run_id AND current_item.status='running'
         WHERE d.run_id = ?2 AND s.stage_id = ?3 AND old.agent_id = ?4 AND d.task_name = ?5
           AND json_extract(current_item.payload_json,'$.workflow_output_execution')=cur.id
           AND json_extract(current_item.payload_json,'$.task_name')=d.task_name
           AND json_extract(origin.task_payload_json,'$.task_inputs')=json_extract(current_item.payload_json,'$.task_inputs')
           AND json_extract(origin.task_payload_json,'$.task_outputs')=json_extract(current_item.payload_json,'$.task_outputs')
         ORDER BY old.rowid DESC LIMIT 1",
    ).bind(before_exec).bind(run_id.to_string()).bind(stage_id).bind(agent_id).bind(task_name)
     .fetch_optional(&mut *conn).await?;
    decode_submission(&mut conn, row).await
}

async fn decode_submission(
    conn: &mut SqliteConnection,
    row: Option<SqliteRow>,
) -> Result<Option<OutputSubmission>> {
    let Some(row) = row else {
        return Ok(None);
    };
    let hashes: BTreeMap<String, String> =
        serde_json::from_str(row.try_get("output_hashes_json")?)?;
    let mut outputs = BTreeMap::new();
    for (name, hash) in hashes {
        outputs.insert(name, objects::content(conn, &hash).await?);
    }
    Ok(Some(OutputSubmission {
        stage_execution_id: row.try_get("stage_execution_id")?,
        agent_execution_id: row.try_get("agent_execution_id")?,
        expected_generation: row.try_get("expected_generation")?,
        idempotency_key: row.try_get("idempotency_key")?,
        outputs,
    }))
}

/// Return the claimed work item on first submission. On identical redelivery,
/// return the original result, including after the execution has terminated.
async fn admission(
    conn: &mut SqliteConnection,
    req: &CommitOutputs<'_>,
    digest: &str,
) -> Result<Option<TaskPayload>> {
    let run = req.run_id.to_string();
    let agent = req.agent_execution_id.ok_or(OutputError::Scope)?;
    if let Some((key, original)) = sqlx::query_as::<_, (String, String)>(
        "SELECT idempotency_key, request_hash FROM workflow_output_submissions
         WHERE run_id = ? AND (idempotency_key = ? OR agent_execution_id = ?) LIMIT 1",
    )
    .bind(&run)
    .bind(req.idempotency_key)
    .bind(agent)
    .fetch_optional(&mut *conn)
    .await?
    {
        if key == req.idempotency_key && original == digest {
            return Ok(None);
        }
        return Err(OutputError::IdempotencyConflict.into());
    }
    let task = active_task(conn, req).await?;
    let mut allowed: BTreeSet<&str> = task.task_outputs.iter().map(String::as_str).collect();
    for declared in &task.declared_outputs {
        if !allowed.contains(declared.output_name.as_str()) {
            return Err(OutputError::Undeclared.into());
        }
        if let Some(companion) = &declared.companion_output_name {
            allowed.insert(companion);
        }
    }
    if req
        .outputs
        .keys()
        .any(|name| !allowed.contains(name.as_str()))
    {
        return Err(OutputError::Undeclared.into());
    }
    let inputs = task.task_inputs.iter().map(String::as_str).collect();
    check_base(conn, req, &inputs).await?;
    Ok(Some(task))
}

pub(super) async fn active_task(
    conn: &mut SqliteConnection,
    req: &CommitOutputs<'_>,
) -> Result<TaskPayload> {
    let agent = req.agent_execution_id.ok_or(OutputError::Scope)?;
    let json: String = sqlx::query_scalar(
        "SELECT w.payload_json FROM work_items w
         JOIN runs r ON r.id = w.run_id AND r.cancellation_requested_at IS NULL
         JOIN stage_executions s ON s.id = ?2 AND s.run_id = r.id AND s.status = 'running'
                  AND s.stage_id = w.stage_id AND s.stage_id = r.current_state
         JOIN agent_executions a ON a.id = ?3 AND a.stage_execution_id = s.id AND a.status = 'running'
         JOIN artifact_source_generation_claims c ON c.run_id = r.id AND c.owner_kind = 'stage_execution'
              AND c.owner_id = s.id AND c.stage_execution_id = s.id AND c.agent_execution_id = a.id
              AND c.source_work_item_id = w.id AND c.claim_state = 'active' AND c.closed_at IS NULL
              AND c.superseding_work_item_id IS NULL AND c.superseded_at IS NULL
              AND c.superseded_by_agent_execution_id IS NULL
         WHERE w.run_id = ?1 AND w.status = 'running' AND w.kind = 'invoke_agent' AND json_valid(w.payload_json)
           AND (r.status = 'running' OR (r.status = 'waiting_approval' AND s.stage_type = 'manual_gate'
                AND s.completed_at IS NULL AND a.completed_at IS NULL
                AND s.rowid = (SELECT MAX(n.rowid) FROM stage_executions n
                               WHERE n.run_id = r.id AND n.stage_id = s.stage_id)
                AND EXISTS (SELECT 1 FROM workflow_gate_approval_attempts g
                            JOIN approvals p ON p.id = g.approval_id
                            WHERE g.stage_execution_id = s.id AND p.decision = 'granted' AND p.decided_at IS NOT NULL
                              AND p.rowid = (SELECT MAX(n.rowid) FROM approvals n
                                             WHERE n.run_id = r.id AND n.stage_id = s.stage_id))))
           AND json_extract(w.payload_json, '$.workflow_data_plane') = 'forge_api_v1'
           AND json_extract(w.payload_json, '$.workflow_output_execution') = a.id
           AND json_extract(w.payload_json, '$.p058_claimed.agent_execution_id') = a.id
           AND json_extract(w.payload_json, '$.agent_id') = a.agent_id
           AND json_extract(w.payload_json, '$.stage_execution_id') = s.id",
    ).bind(req.run_id.to_string()).bind(req.stage_execution_id).bind(agent).fetch_optional(&mut *conn).await?
     .ok_or(OutputError::Scope)?;
    let task: TaskPayload = serde_json::from_str(&json)?;
    if task.workflow_output_generation != req.expected_generation {
        return Err(OutputError::GenerationConflict.into());
    }
    Ok(task)
}

pub async fn submit(pool: &SqlitePool, req: &CommitOutputs<'_>) -> Result<()> {
    let received_at_ms = Utc::now().timestamp_millis();
    validate_request(req)?;
    let mut conn = pool.acquire().await?;
    let root = objects::object_root(&mut conn).await?;
    let route = crate::review_storage::routes::route_conn(&mut conn, req.run_id).await?;
    let external = req
        .outputs
        .keys()
        .filter(|name| {
            route.backend == crate::review_storage::POSTGRES_BACKEND
                && crate::review_storage::is_review_output(name)
        })
        .cloned()
        .collect();
    let objects = objects::Objects::new_external(root, req.outputs, external)?;
    drop(conn);
    // Frozen inputs are owned by the daemon and identical for the lifetime of
    // the execution. External clients never provide the trusted input set.
    let digest = fingerprint(req, &BTreeSet::new(), &objects)?;
    if admission(&mut *pool.acquire().await?, req, &digest)
        .await?
        .is_none()
    {
        return Ok(());
    }
    crate::repos::review_source_access::require_source_production(&mut *pool.acquire().await?).await?;
    objects.make_durable().await?;
    let op = class_a_operation(
        "workflow_outputs.submit",
        WriteLane::OperatorCommand,
        req.idempotency_key,
    );
    let mut tx =
        begin_registered_immediate_transaction(pool, op, "workflow_outputs.submit").await?;
    if let Some(task) = admission(&mut tx, req, &digest).await? {
        objects.register(&mut tx).await?;
        sqlx::query(
            "INSERT INTO workflow_output_submissions
             (run_id, stage_execution_id, agent_execution_id, task_name, expected_generation, idempotency_key,
              request_hash, output_hashes_json, created_at, received_at_ms) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        ).bind(req.run_id.to_string()).bind(req.stage_execution_id).bind(req.agent_execution_id)
         .bind(&task.task_name).bind(req.expected_generation).bind(req.idempotency_key).bind(digest)
         .bind(serde_json::to_string(&objects.hashes)?).bind(Utc::now().to_rfc3339()).bind(received_at_ms).execute(&mut **tx).await?;
        let captured = sqlx::query(
            "INSERT INTO workflow_output_submission_origins
             (run_id,agent_execution_id,stage_execution_id,source_work_item_id,task_payload_json)
             SELECT c.run_id,c.agent_execution_id,c.stage_execution_id,c.source_work_item_id,?4
             FROM artifact_source_generation_claims c JOIN work_items w ON w.id=c.source_work_item_id
             WHERE c.run_id=?1 AND c.stage_execution_id=?2 AND c.agent_execution_id=?3
               AND c.owner_kind='stage_execution' AND c.claim_state='active' AND c.closed_at IS NULL
               AND w.status='running' AND json_extract(w.payload_json,'$.workflow_output_execution')=?3",
        )
        .bind(req.run_id.to_string()).bind(req.stage_execution_id).bind(req.agent_execution_id)
        .bind(serde_json::to_string(&task)?)
        .execute(&mut **tx).await?.rows_affected();
        if captured != 1 {
            return Err(OutputError::Scope.into());
        }
    }
    tx.commit().await?;
    Ok(())
}
