use super::db;
use anyhow::Result;
use db::repos::workflow_outputs::{self as outputs, drafts::*};
use db::writer::{register_shared_writer, DbWriter};
use domain::ids::{AgentExecutionId, IdeaId, RunId, StageExecutionId};
use serde_json::json;
use sqlx::PgPool;
use std::{collections::BTreeMap, sync::Arc};

pub struct Fixture {
    pub pool: PgPool,
    pub basis: DraftBasis,
    pub stage: String,
    pub agent: String,
}
impl Fixture {
    // Recovery verifies the live claim against both execution images.
    pub fn claimed(run: RunId, stage: &str, agent: &str, item: &str) -> serde_json::Value {
        json!({
            "agent_execution_id": agent,
            "artifact_claim_key": {
                "run_id": run, "stage_execution_id": stage, "owner_kind": "stage_execution",
                "owner_id": stage, "agent_execution_id": agent, "source_work_item_id": item
            }
        })
    }

    pub async fn seed(url: &str) -> Result<Self> {
        Self::seed_with_body(url, "# Proposal\nold unique text\n").await
    }

    pub async fn seed_with_body(url: &str, body: &str) -> Result<Self> {
        let pool = crate::pg_fixture::open(url).await?;
        register_shared_writer(&pool, Arc::new(DbWriter::new(pool.clone()))).await?;
        let run = RunId::new();
        let stage = StageExecutionId::new().to_string();
        let idea = IdeaId::new().to_string();
        let agent = AgentExecutionId::new().to_string();
        sqlx::query("INSERT INTO ideas(id,title,body,created_at) VALUES ($1,'test','test','now')")
            .bind(&idea)
            .execute(&pool)
            .await?;
        sqlx::query("INSERT INTO runs(id,idea_id,status,workflow_id,workflow_title,workspace_root,artifact_root,started_at,current_state) VALUES ($1,$2,'running','wf','wf','unused','unused','now','refine')").bind(run.to_string()).bind(idea).execute(&pool).await?;
        sqlx::query("INSERT INTO stage_executions(id,run_id,stage_id,label,status,started_at) VALUES ($1,$2,'refine','refine','running','now')").bind(&stage).bind(run.to_string()).execute(&pool).await?;
        // The PostgreSQL owner pins both frozen snapshots before a retry
        // can recover the prior execution's private submission.
        let workflow = r#"{"workflow":{"execution":{"artifact_transport":"versioned_api"}},"initial_state":"refine","states":{"refine":{}}}"#;
        let catalog = r#"{"catalog_snapshot_format_version":1,"agents":[{"id":"proposal_writer"}]}"#;
        sqlx::query("UPDATE runs SET workflow_snapshot_json=$1, workflow_snapshot_hash=$2,
                     catalog_snapshot_json=$3, catalog_snapshot_hash=$4 WHERE id=$5")
            .bind(workflow)
            .bind(db::evidence_spool::sha256_hex(workflow.as_bytes()))
            .bind(catalog)
            .bind(db::evidence_spool::sha256_hex(catalog.as_bytes()))
            .bind(run.to_string())
            .execute(&pool)
            .await?;
        let backlog = BTreeMap::from([(
            "score_lift_backlog".into(),
            json!({"review_pass_id":"pass-a","items":[{"id":"A"},{"id":"B"}]}).to_string(),
        )]);
        outputs::commit(
            &pool,
            &outputs::CommitOutputs {
                run_id: run,
                stage_execution_id: &stage,
                agent_execution_id: None,
                expected_generation: 0,
                idempotency_key: "inputs",
                inputs: &[],
                outputs: &backlog,
            },
        )
        .await?;
        sqlx::query("INSERT INTO agent_executions(id,stage_execution_id,owner_id,agent_id,provider,status,started_at) VALUES ($1,$2,$3,'proposal_writer','test','running','now')").bind(&agent).bind(&stage).bind(&stage).execute(&pool).await?;
        let payload = json!({"run_id":run,"stage_id":"refine","task_name":"refine_proposal","agent_id":"proposal_writer","stage_execution_id":stage,"task_inputs":["score_lift_backlog"],"task_outputs":["proposal_current","proposal_revision_summary","proposal_feedback_coverage"],"workflow_output_generation":1,"workflow_output_execution":agent,"workflow_data_plane":"forge_api_v1","p058_claimed":Self::claimed(run, &stage, &agent, &agent)});
        sqlx::query("INSERT INTO work_items(id,kind,payload_json,status,run_id,stage_id,attempt_count,created_at,scheduled_at) VALUES ($1,'invoke_agent',$2,'running',$3,'refine',1,'now','now')").bind(&agent).bind(payload.to_string()).bind(run.to_string()).execute(&pool).await?;
        sqlx::query("INSERT INTO artifact_source_generation_claims(run_id,owner_id,stage_execution_id,agent_execution_id,source_work_item_id,created_at,updated_at) VALUES ($1,$2,$2,$3,$3,'now','now')").bind(run.to_string()).bind(&stage).bind(&agent).execute(&pool).await?;
        let input = outputs::read_at(&pool, run, "score_lift_backlog", 1)
            .await?
            .unwrap();
        let basis = DraftBasis {
            run_id: run,
            source_stage_execution_id: stage.clone(),
            source_agent_execution_id: agent.clone(),
            task_name: "refine_proposal".into(),
            review_pass_id: "pass-a".into(),
            input_generation: 1,
            input_hashes: BTreeMap::from([("score_lift_backlog".into(), input.sha256)]),
        };
        let output = BTreeMap::from([("proposal_current".into(),body.into()),("proposal_revision_summary".into(),json!({"decision":"old","items":[{"id":"A","status":"open","source_issue_ids":["a"],"external_wait":{"owner":"ops"}},{"id":"B","status":"open","source_issue_ids":["b"]}]}).to_string()),("proposal_feedback_coverage".into(),json!({"source_review_pass_id":"pass-a","backlog_items_addressed":["A","B"],"backlog_items_unresolved":[],"backlog_items_deferred":[],"backlog_items_disputed":[]}).to_string())]);
        outputs::submit(
            &pool,
            &outputs::CommitOutputs {
                run_id: run,
                stage_execution_id: &stage,
                agent_execution_id: Some(&agent),
                expected_generation: 1,
                idempotency_key: "root",
                inputs: &[],
                outputs: &output,
            },
        )
        .await?;
        Ok(Self {
            pool,
            basis,
            stage,
            agent,
        })
    }
    pub fn grant(&self, parent: &str, scope: AmendmentScope) -> IssueGrant {
        IssueGrant {
            basis: self.basis.clone(),
            current_stage_execution_id: self.stage.clone(),
            current_agent_execution_id: self.agent.clone(),
            parent_revision_id: parent.into(),
            defect_id: "defect-1".into(),
            output_name: "proposal_revision_summary".into(),
            scope,
            max_amendments: 3,
        }
    }
    pub fn amendment(
        &self,
        parent: &DraftRevision,
        grant: &AmendmentGrant,
        key: &str,
        operations: Vec<DraftOperation>,
    ) -> AmendDraft {
        AmendDraft {
            schema_version: 1,
            basis: self.basis.clone(),
            current_stage_execution_id: self.stage.clone(),
            current_agent_execution_id: self.agent.clone(),
            parent_revision_id: parent.draft_revision_id.clone(),
            parent_hashes: parent.output_hashes.clone(),
            grant_id: grant.grant_id.clone(),
            idempotency_key: key.into(),
            operations,
        }
    }
    pub async fn tip(&self) -> Result<DraftRevision> {
        Ok(
            selected_revision(&self.pool, &self.basis, &self.stage, &self.agent)
                .await?
                .unwrap(),
        )
    }
}
