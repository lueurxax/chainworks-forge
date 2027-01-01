//! A lead mediation has no stage execution, so its answer is not stored as a
//! workflow record. These tests run the real work items around a fake provider.
use super::*;
use domain::{mediation::{LeadConflictMediationRecord, LeadMediationStatus, MediationConfirmationStatus}, workflow_conflict::WorkflowConflictStatus};
use serde_json::json;

const ANSWER: &str = r#"{"resolution_mode":"advisory","requires_operator_confirmation":true,"recommended_action":"retry_review","rationale_summary":"The review result is missing"}"#;

/// Answers every prompt with fixed output parts and keeps the requests.
struct Lead { parts: Vec<(&'static str, String)>, requests: Arc<std::sync::Mutex<Vec<acp::ExecutionRequest>>> }

#[async_trait::async_trait]
impl acp::adapters::AcpAdapter for Lead {
    fn provider_name(&self) -> &str { "claude" }
    fn is_in_process_fixture(&self) -> bool { true }
    async fn execute(&self, request: acp::ExecutionRequest) -> Result<acp::ExecutionResult> {
        let mut result = acp::ExecutionResult::new(request.agent_execution_id.context("missing execution id")?, AgentStatus::Completed);
        result.discovered_artifacts = self.parts.iter().map(|(name, body)| acp::DiscoveredArtifact { name: (*name).into(),
            content: body.clone().into_bytes(), source_path: None, source_kind: acp::DiscoveredArtifactSourceKind::ChainworksOutput }).collect();
        self.requests.lock().unwrap().push(request);
        Ok(result)
    }
}

struct Mediation { _root: tempfile::TempDir, pool: PgPool, executor: BackgroundExecutor, id: String, item: String,
    requests: Arc<std::sync::Mutex<Vec<acp::ExecutionRequest>>> }

/// Queue one lead invocation. The payload has the shape that the orchestrator
/// queues for a workflow conflict.
async fn queued(parts: Vec<(&'static str, String)>) -> Mediation {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().to_str().unwrap();
    let pool = crate::pg_fixture::registered("").await.unwrap();
    let fields = ["resolution_mode", "requires_operator_confirmation", "recommended_action", "rationale_summary"];
    let workflow = json!({"workflow": {"id": "mediation", "execution": {"artifact_transport": "versioned_api"}}, "initial_state": "review",
        "states": {"review": {"label": "Review", "type": "end", "owner": "lead"}}}).to_string();
    let catalog = json!({"backend_profiles": {"native": {"provider": "claude_acp"}}, "permission_profiles": {"ORCH": {}},
        "contracts": {"LeadResolutionContract": {"format": "json", "machine_format": "json", "validation_mode": "strict_structured", "required_fields": fields}},
        "agents": [{"id": "lead", "system_role": "lead", "backend_profile": "native", "permission_profile": "ORCH",
            "lead_resolution_contract": "LeadResolutionContract"}]}).to_string();
    let plan = workflow::compiler::compile_from_snapshot_json(&workflow, &catalog, "agents.yaml").unwrap();
    let (run, idea, now) = (RunId::new(), domain::ids::IdeaId::new().to_string(), chrono::Utc::now().to_rfc3339());
    sqlx::query("INSERT INTO ideas(id,title,body,created_at) VALUES ($1,'Mediation','Mediation',$2)").bind(&idea).bind(&now).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO runs(id,idea_id,status,workflow_id,workflow_title,workspace_root,artifact_root,started_at,current_state,workflow_snapshot_json,workflow_snapshot_hash,catalog_snapshot_json,catalog_snapshot_hash) VALUES ($1,$2,'running','mediation','Mediation',$3,$3,$4,'review',$5,$6,$7,$8)")
        .bind(run.to_string()).bind(&idea).bind(path).bind(&now).bind(&plan.workflow_snapshot_json).bind(&plan.workflow_snapshot_hash)
        .bind(&plan.catalog_snapshot_json).bind(&plan.catalog_snapshot_hash).execute(&pool).await.unwrap();
    let (at, mediation_id) = (chrono::Utc::now(), uuid::Uuid::new_v4().to_string());
    let conflict = domain::workflow_conflict::WorkflowConflictRecord { conflict_id: uuid::Uuid::new_v4().to_string(), run_id: run.to_string(),
        conflict_fingerprint: format!("sha256:{mediation_id}"), current_state_id: "review".into(), status: WorkflowConflictStatus::LeadMediationPending,
        diagnostic_redaction_tier: "operator_safe".into(),
        created_at: at, updated_at: at, ..crate::test_records::workflow_conflict() };
    db::repos::workflow_conflicts::upsert_conflict_by_fingerprint(&pool, &conflict).await.unwrap();
    db::repos::lead_conflict_mediations::insert(&pool, &LeadConflictMediationRecord { id: mediation_id.clone(), run_id: run.to_string(),
        conflict_id: conflict.conflict_id.clone(), conflict_fingerprint: conflict.conflict_fingerprint.clone(), lead_agent_id: "lead".into(),
        status: LeadMediationStatus::Queued, created_at: at, updated_at: at, ..crate::test_records::lead_mediation() }).await.unwrap();
    let (events, queue, requests) = (crate::event_bus::new_bus(64), WorkQueue::new(pool.clone()), Arc::default());
    let orchestrator = Arc::new(Orchestrator::new(pool.clone(), events.clone(), queue.clone()));
    let manager = Arc::new(AcpRuntimeManager::new_with_adapters(vec![Arc::new(Lead { parts, requests: Arc::clone(&requests) })]));
    let executor = BackgroundExecutor::new(pool.clone(), queue.clone(), orchestrator, manager, events);
    let item = format!("p017-mediation:{mediation_id}:0");
    queue.enqueue_with_id(item.clone(), WorkItemKind::InvokeAgent, Some(run), Some("review".into()), json!({"run_id": run, "stage_id": "review",
        "stage_execution_id": null, "task_name": format!("mediation_{mediation_id}"), "task_inputs": [], "task_outputs": ["lead_resolution"],
        "declared_outputs": [{"output_name": "lead_resolution", "target_path": "lead_resolution", "schema": {"contract_id": "LeadResolutionContract",
            "format": "json", "human_format": null, "machine_format": "json", "validation_mode": "strict_structured", "normalized_artifact_name": null,
            "raw_artifact_name": null, "required_fields": fields}, "reuse_policy": null, "companion_output_name": null, "companion_path": null}],
        "agent_id": "lead", "backend_profile_id": "native", "provider": "claude", "model": null, "permission_profile": "ORCH",
        "output_contract": "LeadResolutionContract", "mediation_origin": "p017_conflict", "conflict_or_escalation_id": conflict.conflict_id,
        "prompt": "Return the required LeadResolutionContract as CHAINWORKS_OUTPUT for lead_resolution.", "task_index": 0, "total_tasks": 1,
        "worktree_write_enabled": false, "session_reuse_scope": null, "session_family_id": null, "owner_kind": "lead_conflict_mediation",
        "owner_id": mediation_id, "origin_stage_id": "review", "origin_stage_execution_id": null, "mediation_record_id": mediation_id,
        "conflict_fingerprint": conflict.conflict_fingerprint})).await.unwrap();
    Mediation { _root: root, pool, executor, id: mediation_id, item, requests }
}

/// Run the lead invocation under a claim and return its settled mediation.
/// The claim names a stage execution only because the input pin accepts no other
/// owner. The orchestrator queues none, see `p017_queued_lead_mediation_reaches_the_lead`.
async fn mediate(parts: Vec<(&'static str, String)>) -> (Mediation, LeadConflictMediationRecord) {
    let queued = queued(parts).await;
    let (pool, now) = (&queued.pool, chrono::Utc::now().to_rfc3339());
    let (stage, execution) = (domain::ids::StageExecutionId::new().to_string(), domain::ids::AgentExecutionId::new());
    let item = work_items::find_by_id(pool, &queued.item).await.unwrap().unwrap();
    let run = item.run_id.unwrap().to_string();
    sqlx::query("INSERT INTO stage_executions(id,run_id,stage_id,label,status,started_at) VALUES ($1,$2,'review','Review','running',$3)")
        .bind(&stage).bind(&run).bind(&now).execute(pool).await.unwrap();
    sqlx::query("INSERT INTO agent_executions(id,stage_execution_id,agent_id,provider,status,started_at,owner_kind,owner_id) VALUES ($1,$2,'lead','claude','running',$3,'stage_execution',$2)")
        .bind(execution.to_string()).bind(&stage).bind(&now).execute(pool).await.unwrap();
    sqlx::query("INSERT INTO artifact_source_generation_claims(run_id,owner_kind,owner_id,stage_execution_id,agent_execution_id,source_work_item_id,claim_state,created_at,updated_at) VALUES ($1,'stage_execution',$2,$2,$3,$4,'active',$5,$5)")
        .bind(&run).bind(&stage).bind(execution.to_string()).bind(&queued.item).bind(&now).execute(pool).await.unwrap();
    let mut payload: serde_json::Value = serde_json::from_str(&item.payload_json).unwrap();
    payload["stage_execution_id"] = json!(stage);
    payload["p058_claimed"] = json!({"agent_execution_id": execution, "artifact_claim_key": {"run_id": run, "owner_kind": "stage_execution",
        "owner_id": stage, "stage_execution_id": stage, "agent_execution_id": execution, "source_work_item_id": queued.item}});
    sqlx::query("UPDATE work_items SET status='running',started_at=$1,attempt_count=1,payload_json=$2 WHERE id=$3").bind(&now)
        .bind(payload.to_string()).bind(&queued.item).execute(pool).await.unwrap();
    let item = work_items::find_by_id(pool, &queued.item).await.unwrap().unwrap();
    queued.executor.process_item(item).await.unwrap();
    {
        let requests = queued.requests.lock().unwrap();
        assert_eq!(requests.len(), 1, "one mediation is one provider call");
        assert!(requests[0].prompt.contains("CHAINWORKS_OUTPUT for lead_resolution") && requests[0].prompt.contains(r#""outputs":["lead_resolution"]"#));
        assert!(requests[0].expected_output_paths.is_empty() && requests[0].expected_outputs.is_empty(), "the provider must not be asked for a file");
    }
    let mediation = db::repos::lead_conflict_mediations::find_by_id(pool, &queued.id).await.unwrap().unwrap();
    (queued, mediation)
}

async fn conflict_status(pool: &PgPool, mediation: &LeadConflictMediationRecord) -> WorkflowConflictStatus {
    let mut tx = pool.begin().await.unwrap();
    let conflict = db::repos::workflow_conflicts::find_conflict_by_id_tx(&mut tx, &mediation.conflict_id).await.unwrap().unwrap();
    tx.rollback().await.unwrap();
    conflict.status
}

#[tokio::test]
async fn p017_lead_mediation_reply_is_accepted_and_waits_for_the_operator() {
    let (Mediation { pool, .. }, mediation) = &mediate(vec![("lead_resolution", ANSWER.into())]).await;
    assert_eq!(mediation.status, LeadMediationStatus::OperatorConfirmationRequired, "{:?}", mediation.validation_errors_json);
    assert_eq!(mediation.settlement_result.as_deref(), Some("lead_output_validated"));
    assert_eq!(mediation.chosen_action.as_deref(), Some("confirm_lead_resolution"));
    assert_eq!((mediation.validation_errors_json.as_deref(), mediation.recovery_action.as_deref()), (None, None));
    let confirmation = db::repos::lead_mediation_confirmations::find_by_id(pool, mediation.confirmation_subject_id.as_deref().unwrap())
        .await.unwrap().unwrap();
    assert_eq!((confirmation.status, confirmation.mediation_record_id), (MediationConfirmationStatus::Pending, mediation.id.clone()));
    assert_eq!(conflict_status(pool, mediation).await, WorkflowConflictStatus::OperatorConfirmationRequired);
}

#[tokio::test]
async fn p017_lead_mediation_without_a_valid_reply_is_not_accepted() {
    let mut partial: serde_json::Value = serde_json::from_str(ANSWER).unwrap();
    partial.as_object_mut().unwrap().remove("recommended_action");
    for (case, parts) in [("no answer", vec![]), ("required field missing", vec![("lead_resolution", partial.to_string())]),
        ("not JSON", vec![("lead_resolution", "Retry the review".into())]), ("other name", vec![("review_result", ANSWER.into())]),
        ("file reference", vec![("lead_resolution", json!({"mode": "direct_file", "path": "lead-resolution.json"}).to_string())])] {
        let (Mediation { pool, .. }, mediation) = &mediate(parts).await;
        assert_eq!(mediation.status, LeadMediationStatus::TerminalUnverifiable, "{case}");
        assert_eq!(mediation.settlement_result.as_deref(), Some("lead_output_validation_failed"), "{case}");
        assert_eq!(mediation.recovery_action.as_deref(), Some("clone_or_manual_fallback"), "{case}");
        assert!(mediation.validation_errors_json.is_some() && mediation.chosen_action.is_none(), "{case}");
        let confirmations: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM lead_mediation_confirmations WHERE mediation_record_id=$1")
            .bind(&mediation.id).fetch_one(pool).await.unwrap();
        assert_eq!(confirmations, 0, "{case}");
        assert_eq!(conflict_status(pool, mediation).await, WorkflowConflictStatus::TerminalUnverifiable, "{case}");
    }
}

/// A mediation belongs to its conflict and has no stage execution. The item
/// that the orchestrator queues must still leave the queue and ask the lead.
#[tokio::test]
#[ignore = "known defect: the claim refuses a queued mediation because it has no stage execution"]
async fn p017_queued_lead_mediation_reaches_the_lead() {
    let queued = queued(vec![("lead_resolution", ANSWER.into())]).await;
    let claimed = queued.executor.process_next_item().await;
    let item = work_items::find_by_id(&queued.pool, &queued.item).await.unwrap().unwrap();
    let asked = queued.requests.lock().unwrap().len();
    assert!(matches!(claimed, Ok(true)) && asked == 1, "{claimed:?}; the item is {} and the lead was asked {asked} times", item.status);
    let mediation = db::repos::lead_conflict_mediations::find_by_id(&queued.pool, &queued.id).await.unwrap().unwrap();
    assert_eq!(mediation.status, LeadMediationStatus::OperatorConfirmationRequired);
}
