mod postgres;
use std::collections::{BTreeMap, BTreeSet};

use anyhow::{ensure, Result};
use domain::{ids::RunId, review_context::SourceReference};
use serde::{Deserialize, Serialize};
use sqlx::{postgres::PgRow, Row, PgConnection};

use crate::evidence_spool::sha256_hex;
use crate::repos::workflow_outputs::{read_at_metadata_conn, OutputError};

#[derive(Deserialize, Serialize)]
pub(in crate::repos) struct TaskPayload {
    pub(in crate::repos) task_name: String,
    pub task_inputs: Vec<String>,
    pub(in crate::repos) task_outputs: Vec<String>,
    #[serde(default)]
    pub declared_outputs: Vec<DeclaredOutput>,
    pub(in crate::repos) workflow_output_generation: i64,
}

#[derive(Deserialize, Serialize)]
pub(in crate::repos) struct DeclaredOutput {
    pub output_name: String,
    pub companion_output_name: Option<String>,
}

impl TaskPayload {
    pub(in crate::repos) fn allowed_outputs(&self) -> Result<BTreeSet<&str>> {
        let mut allowed: BTreeSet<&str> = self.task_outputs.iter().map(String::as_str).collect();
        for declared in &self.declared_outputs {
            if !allowed.contains(declared.output_name.as_str()) {
                return Err(OutputError::Undeclared.into());
            }
            if let Some(companion) = &declared.companion_output_name {
                allowed.insert(companion);
            }
        }
        Ok(allowed)
    }
}

/// Shared predicate for ordinary P117 submission and scoped execution admission.
pub(in crate::repos) async fn active_row(
    conn: &mut PgConnection,
    run: RunId,
    stage: &str,
    agent: &str,
    item: Option<&str>,
) -> Result<PgRow> {
    sqlx::query(
        "SELECT w.payload_json, w.id AS work_item_id, w.attempt_count, c.created_at AS claimed_at,
                c.current_session_generation_id, s.stage_id, a.agent_id, a.provider, r.idea_id
         FROM work_items w
         JOIN runs r ON r.id = w.run_id AND r.cancellation_requested_at IS NULL
         JOIN stage_executions s ON s.id = $2 AND s.run_id = r.id AND s.status = 'running'
                  AND s.stage_id = w.stage_id AND s.stage_id = r.current_state
         JOIN agent_executions a ON a.id = $3 AND a.stage_execution_id = s.id AND a.status = 'running'
         JOIN artifact_source_generation_claims c ON c.run_id = r.id AND c.owner_kind = 'stage_execution'
              AND c.owner_id = s.id AND c.stage_execution_id = s.id AND c.agent_execution_id = a.id
              AND c.source_work_item_id = w.id AND c.claim_state = 'active' AND c.closed_at IS NULL
              AND c.superseding_work_item_id IS NULL AND c.superseded_at IS NULL
              AND c.superseded_by_agent_execution_id IS NULL
         WHERE w.run_id = $1 AND w.status = 'running' AND w.kind = 'invoke_agent' AND forge.valid_json(w.payload_json)
           AND (r.status = 'running' OR (r.status = 'waiting_approval' AND s.stage_type = 'manual_gate'
                AND s.completed_at IS NULL AND a.completed_at IS NULL
                AND s.rowid = (SELECT MAX(n.rowid) FROM stage_executions n
                               WHERE n.run_id = r.id AND n.stage_id = s.stage_id)
                AND EXISTS (SELECT 1 FROM workflow_gate_approval_attempts g
                            JOIN approvals p ON p.id = g.approval_id
                            WHERE g.stage_execution_id = s.id AND p.decision = 'granted' AND p.decided_at IS NOT NULL
                              AND p.rowid = (SELECT MAX(n.rowid) FROM approvals n
                                             WHERE n.run_id = r.id AND n.stage_id = s.stage_id))))
           AND forge.field(w.payload_json,'$.workflow_data_plane') = 'forge_api_v1'
           AND forge.field(w.payload_json,'$.workflow_output_execution') = a.id
           AND forge.field(w.payload_json,'$.p058_claimed.agent_execution_id') = a.id
           AND forge.field(w.payload_json,'$.agent_id') = a.agent_id
           AND forge.field(w.payload_json,'$.stage_execution_id') = s.id
           AND ($4::text IS NULL OR (w.id = $4 AND a.owner_kind = 'stage_execution' AND a.owner_id = s.id
                AND NOT EXISTS (SELECT 1 FROM artifact_source_generation_claims other
                WHERE other.run_id=c.run_id AND other.owner_kind=c.owner_kind AND other.owner_id=c.owner_id
                  AND other.agent_execution_id=c.agent_execution_id AND other.source_work_item_id!=w.id
                  AND other.claim_state='active' AND other.closed_at IS NULL)))",
    ).bind(run.to_string()).bind(stage).bind(agent).bind(item)
     .fetch_optional(conn).await?.ok_or_else(|| OutputError::Scope.into())
}

#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct ExecutionFacts {
    pub run_id: RunId,
    pub idea_id: String,
    pub stage_execution_id: String,
    pub approval_granted: bool,
    pub stage_id: String,
    pub agent_execution_id: String,
    pub agent_id: String,
    pub provider: String,
    pub work_item_id: String,
    pub attempt_count: i64,
    pub claimed_at: String,
    pub session_generation_id: Option<String>,
    pub generation: i64,
    pub task_name: String,
    pub task_inputs: Vec<String>,
    pub allowed_outputs: BTreeSet<String>,
    pub visible_inputs: BTreeMap<String, SourceReference>,
    pub workflow_sha256: String,
    pub catalog_sha256: String,
    pub task_payload_sha256: String,
}

/// Constructed only from the actual run, work item and active generation claim.
/// Stored receipts cannot reconstruct this object. Bodies are fetched separately.
pub struct ActiveWorkflowExecution {
    facts: ExecutionFacts,
    task_payload_json: String,
    workflow_json: String,
    catalog_json: String,
}

impl ActiveWorkflowExecution {
    pub fn facts(&self) -> &ExecutionFacts {
        &self.facts
    }
    pub fn task_payload_json(&self) -> &str {
        &self.task_payload_json
    }
    pub fn workflow_snapshot_json(&self) -> &str {
        &self.workflow_json
    }
    pub fn catalog_snapshot_json(&self) -> &str {
        &self.catalog_json
    }

    pub async fn for_dispatch(
        pool: &sqlx::PgPool, run: RunId, stage: &str, agent: &str, item: &str, generation: i64,
    ) -> Result<Self> {
        if let Some(mut tx)=crate::session_store::authority::native::begin(pool).await? {
            let active=Self::from_owner(&mut tx,run,stage,agent,item,generation).await?;
            tx.pg.rollback().await?;
            return Ok(active);
        }
        Self::load(&mut *pool.acquire().await?, run, stage, agent, item, generation).await
    }

    pub async fn load(
        conn: &mut PgConnection,
        run: RunId,
        stage: &str,
        agent: &str,
        item: &str,
        generation: i64,
    ) -> Result<Self> {
        let row = active_row(conn, run, stage, agent, Some(item)).await?;
        let task_payload_json: String = row.try_get("payload_json")?;
        let task: TaskPayload = serde_json::from_str(&task_payload_json)?;
        ensure!(
            generation >= 0 && generation == task.workflow_output_generation,
            OutputError::GenerationConflict
        );
        task.check_input_generation(conn, run, stage, agent).await?;
        let allowed_outputs = task
            .allowed_outputs()?
            .into_iter()
            .map(str::to_owned)
            .collect();
        let (workflow_json,workflow_sha256,catalog_json,catalog_sha256):(String,String,String,String)=
            sqlx::query_as("SELECT workflow_snapshot_json,workflow_snapshot_hash,catalog_snapshot_json,catalog_snapshot_hash
                FROM runs WHERE id=$1 AND workflow_snapshot_json IS NOT NULL AND catalog_snapshot_json IS NOT NULL
                AND workflow_snapshot_hash IS NOT NULL AND catalog_snapshot_hash IS NOT NULL")
                .bind(run.to_string()).fetch_optional(&mut *conn).await?.ok_or(OutputError::Scope)?;
        ensure!(
            sha256_hex(workflow_json.as_bytes()) == workflow_sha256
                && sha256_hex(catalog_json.as_bytes()) == catalog_sha256,
            OutputError::Scope
        );
        let mut visible_inputs = BTreeMap::new();
        for name in &task.task_inputs {
            if let Some(v) = read_at_metadata_conn(conn, run, name, generation).await? {
                let source = SourceReference {
                    run_id: run,
                    name: name.clone(),
                    producing_generation: v.generation,
                    source_sha256: v.sha256,
                };
                source.validate()?;
                visible_inputs.insert(name.clone(), source);
            }
        }
        let stage_id: String = row.try_get("stage_id")?;
        let approval_granted = crate::repos::approvals::decision_for_attempt(
            conn, run, &stage_id, Some(stage.parse()?), false,
        ).await?.as_deref() == Some("granted");
        let facts = ExecutionFacts {
            approval_granted,
            run_id: run,
            idea_id: row.try_get("idea_id")?,
            stage_execution_id: stage.into(),
            stage_id,
            agent_execution_id: agent.into(),
            agent_id: row.try_get("agent_id")?,
            provider: row.try_get("provider")?,
            work_item_id: row.try_get("work_item_id")?,
            attempt_count: row.try_get("attempt_count")?,
            claimed_at: row.try_get("claimed_at")?,
            session_generation_id: row.try_get("current_session_generation_id")?,
            generation,
            task_name: task.task_name,
            task_inputs: task.task_inputs,
            allowed_outputs,
            visible_inputs,
            workflow_sha256,
            catalog_sha256,
            task_payload_sha256: sha256_hex(task_payload_json.as_bytes()),
        };
        Ok(Self {
            facts,
            task_payload_json,
            workflow_json,
            catalog_json,
        })
    }

    pub(super) async fn require_current(&self, conn: &mut PgConnection) -> Result<()> {
        let f = &self.facts;
        let current = Self::load(
            conn,
            f.run_id,
            &f.stage_execution_id,
            &f.agent_execution_id,
            &f.work_item_id,
            f.generation,
        )
        .await?;
        ensure!(current.facts == *f, OutputError::Scope);
        Ok(())
    }
}
