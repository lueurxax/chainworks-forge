//! Freeze the compiled plan, command and initial dispatch as a single decision.
use super::{idea, maintenance, Store};
use crate::{
    evidence_spool::sha256_hex,
    repos::{
        review_source_access, scheduler,
        workflow_conflicts::WorkflowConflictMetricEvent,
    },
    session_store::authority::advance,
    work_item::{WorkItem, WorkItemKind, WorkItemStatus},
    write_class::WriteLane,
    writer,
};
use anyhow::{ensure, Context, Result};
use chrono::{DateTime, Utc};
use domain::{
    commands::{CallerContext, Command, PrincipalClass},
    idea::{Idea, IdeaStatus},
    provider::InvokeAgentCapacityConfig,
    run::{Run, RunStatus},
};
use serde_json::{json, Value};
use std::sync::Arc;

const OP: &str = "command.StartRun";

pub struct Start<'a> {
    pub permit: &'a crate::review_storage::search::admission::StartPermit,
    pub run: &'a Run,
    pub idea: &'a Idea,
    pub caller: &'a CallerContext,
    pub journal_id: &'a str,
    pub payload_json: &'a str,
    pub created_at: DateTime<Utc>,
    pub capacity: &'a InvokeAgentCapacityConfig,
    pub metrics: &'a [WorkflowConflictMetricEvent],
}

impl Start<'_> {
    fn validate(&self) -> Result<()> {
        ensure!(
            self.caller.principal_class == PrincipalClass::Operator,
            "operator_required"
        );
        let Command::StartRun(request) = serde_json::from_str(self.payload_json)? else {
            anyhow::bail!("wrong_start_request")
        };
        let r = self.run;
        ensure!(
            matches!(self.metrics.len(), 2 | 4)
                && self.metrics[0].metric_name == "phase_c_validation_outcome_total"
                && self.metrics[0].labels_json == json!({"outcome":"pass","source":"compile"})
                && self.metrics[1].metric_name == "phase_c_lead_inventory_external_catalog_total"
                && self.metrics[1].labels_json
                    == json!({"inventory_result":"zero_active_externals",
                   "enforcement_decision":"waive_warning_window","catalog_path":request.agent_catalog_yaml_path})
                && (self.metrics.len() == 2
                    || self.metrics[2].metric_name == "phase_b_dogfood_mediation_completion_rate"
                        && self.metrics[3].metric_name
                            == "phase_b_dogfood_operator_guidance_sufficient_total"),
            "start_validation_missing"
        );
        ensure!(
            request.idea_id == self.idea.id
                && self.idea.id == r.idea_id
                && self.idea.status != IdeaStatus::Archived
                && self.idea.archived_at.is_none()
                && request.workflow_id == r.workflow_id
                && request.workflow_title == r.workflow_title
                && request.delivery_configuration_json.as_deref()
                    == r.delivery_configuration_json.as_ref().map(|_| "[REDACTED]")
                && request.artifact_root == r.artifact_root
                && request.workspace_root == r.workspace_root
                && r.workflow_yaml_path.as_ref() == Some(&request.workflow_yaml_path)
                && r.agent_catalog_yaml_path.as_ref() == Some(&request.agent_catalog_yaml_path)
                && r.project_key.as_deref()
                    == Some(
                        self.idea
                            .project_key
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .unwrap_or("untagged")
                    )
                && r.status == RunStatus::Pending
                && r.completed_at.is_none()
                && r.cancellation_requested_at.is_none()
                && r.cancellation_settled_at.is_none()
                && r.cancellation_settlement_log.is_none()
                && r.worktree_root.is_none()
                && r.base_branch.is_none()
                && r.base_revision.is_none()
                && r.target_branch.is_none()
                && r.drift_detected_at.is_none()
                && r.drift_details_json.is_none()
                && r.chainworks_meta_root.as_deref()
                    == Some(&format!(
                        "{}/.chainworks/runs/{}",
                        r.workspace_root.trim_end_matches('/'),
                        r.id
                    )),
            "invalid_initial_run"
        );
        let raw = r
            .workflow_snapshot_json
            .as_deref()
            .context("missing_workflow_snapshot")?;
        let catalog = r
            .catalog_snapshot_json
            .as_deref()
            .context("missing_catalog_snapshot")?;
        let s: Value = serde_json::from_str(raw)?;
        ensure!(
            r.workflow_snapshot_hash.as_deref() == Some(&sha256_hex(raw.as_bytes()))
                && r.catalog_snapshot_hash.as_deref() == Some(&sha256_hex(catalog.as_bytes()))
                && serde_json::from_str::<Value>(catalog)?.is_object()
                && s["workflow"]["execution"]["artifact_transport"] == "versioned_api"
                && r.current_state.is_some()
                && s["initial_state"].as_str() == r.current_state.as_deref()
                && s["review_context_contract_version"].is_null()
                && s["workflow"]["review_context_contract_version"].is_null()
                && s["workflow"]["execution"]["proposal_repair"] != "targeted_v1",
            "run_snapshot_admission_mismatch"
        );
        Ok(())
    }
}

pub(crate) async fn execute(
    store: &Arc<Store>,
    command: &Start<'_>,
) -> Result<scheduler::RefreshQueueSummariesResult> {
    command.validate()?;
    let admission = writer::class_a_operation(OP, WriteLane::OperatorCommand, command.journal_id);
    admission
        .validate()
        .map_err(|why| anyhow::anyhow!("invalid_start: {}", why.as_str()))?;
    tokio::time::timeout(admission.deadline.min(crate::review_storage::REMOTE_DEADLINE),async {
        let queued=std::time::Instant::now();
        let _turn=store.scheduler.write().await;
        let mut tx=maintenance(store).await?;
        let wait=queued.elapsed().as_millis() as i64;
        command.permit.check(store, &mut tx.pg).await?;
        let c=command;
        let run=c.run;
        let id=run.id.to_string();
        let seed=run.idea_id.to_string();
        // Re-read the exact idea used for mission and routing outside this
        // transaction. FOR UPDATE serializes competing starts across clients.
        let prior:String=sqlx::query_scalar(
           "SELECT i.facts::text FROM public.publication_guards i
             JOIN public.execution_frontiers f USING(store_id)
            WHERE i.store_id=$1 AND i.relation='ideas' AND i.identity=$2
              AND i.facts->>'id'=i.identity AND f.applied_seq=$3
              AND NOT EXISTS(SELECT 1 FROM public.publication_guards g WHERE g.store_id=$1
                   AND (g.relation='review_source_quarantine' OR
                        g.relation='review_storage_backup_windows' AND g.facts->>'state' IN ('backup_freezing','capturing','verifying')))
            FOR UPDATE OF i FOR SHARE OF f")
            .bind(&tx.id).bind(&seed).bind(store.execution_confirmed()).fetch_one(&mut *tx.pg).await?;
        let current:Idea=serde_json::from_str(&prior)?;
        ensure!(serde_json::to_value(current)?==serde_json::to_value(c.idea)?,"idea_changed");
        let active:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM public.publication_guards
             WHERE store_id=$1 AND relation IN ('runs','control_runs') AND facts->>'idea_id'=$2
               AND (facts->>'status' IS NULL OR facts->>'status' NOT IN ('completed','failed','cancelled')))")
           .bind(&tx.id).bind(&seed).fetch_one(&mut *tx.pg).await?;
        ensure!(!active,"active_run_already_exists");
        review_source_access::ideas::postgres::require_unprotected_seed(&mut tx.pg,store,run.idea_id,&c.caller.principal_id).await?;
        let (journal,mcp)=idea::intake(&mut tx,"StartRun",Some(run.id),c.caller,c.journal_id,c.payload_json,c.created_at).await?;
        let changed=sqlx::query("UPDATE public.publication_guards SET facts=jsonb_set(facts,'{status}','\"active\"')
                  WHERE store_id=$1 AND relation='ideas' AND identity=$2 AND facts=$3::jsonb")
            .bind(&tx.id).bind(&seed).bind(&prior).execute(&mut *tx.pg).await?;
        ensure!(changed.rows_affected()==1,"idea_changed");
        let mut live=serde_json::to_value(run)?;
        live["started_at"]=json!(run.started_at.to_rfc3339());
        let mut frozen=json!({"id":id,"versioned_api":1});
        let mut compact=json!({"context_valid":1,"context_version":null});
        for key in ["id","idea_id","current_state","status","cancellation_requested_at","workflow_snapshot_hash","catalog_snapshot_hash"]{
            compact[key]=live[key].clone();
        }
        for key in ["workflow_snapshot_hash","catalog_snapshot_hash"]{frozen[key]=live[key].clone();}
        for key in ["workflow_snapshot_json","catalog_snapshot_json"]{
            frozen[key]=live.as_object_mut().unwrap().remove(key).context("missing_run_snapshot")?;
        }
        for (relation,value) in [
            ("control_runs",live),("runs",compact),("control_run_snapshots",frozen),
            ("review_storage_routes",json!({"run_id":id,"backend":"postgresql_v1","epoch":1,"state":"active"})),
            ("review_source_access_policies",json!({"run_id":id,"version":0,"rules_json":null})),
        ] {
            ensure!(idea::insert(&mut tx,relation,&id,&value).await?,"duplicate_run_guard");
        }
        for event in c.metrics {
            ensure!(event.run_id.as_ref()==Some(&id) && event.conflict_id.is_none() && event.occurred_at==run.started_at,"wrong_start_event");
            let mut fact=serde_json::to_value(event)?;
            fact["labels_json"]=json!(event.labels_json.to_string());
            fact["occurred_at"]=json!(event.occurred_at.to_rfc3339());
            ensure!(idea::insert(&mut tx,"control_workflow_conflict_metric_events",&event.event_id,&fact).await?,"duplicate_start_event");
        }
        let work=WorkItem{
            id:format!("advance-after-start:{}",c.journal_id),kind:WorkItemKind::AdvanceRun,
            payload_json:json!({"run_id":id}).to_string(),status:WorkItemStatus::Pending,
            run_id:Some(run.id),stage_id:None,created_at:run.started_at,scheduled_at:run.started_at,attempt_count:0,last_error:None,
        };
        advance::insert(&mut tx.pg,&tx.id,&work).await?;
        let refresh=scheduler::owner::refresh_in(&mut tx.pg,store,c.capacity,Utc::now(),OP,wait,None,None).await?;
        tx.commit(None).await?;
        anyhow::Ok(refresh)
    }).await.context("start_run_outcome_unknown")?
}
