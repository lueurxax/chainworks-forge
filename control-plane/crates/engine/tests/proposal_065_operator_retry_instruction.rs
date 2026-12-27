//! P065: Operator Retry Instruction Contract — integration tests.

use chrono::Utc;
use db::repos::{agent_executions, ideas, retry_operator_instructions, runs, stages, work_items};
use db::work_item::{WorkItem, WorkItemKind, WorkItemStatus};
use domain::agent::{AgentExecution, AgentStatus};
use domain::commands::{CallerContext, CallerSurface, Command, PrincipalClass, RetryStageCmd};
use domain::idea::Idea;
use domain::ids::{AgentExecutionId, IdeaId, RunId, StageExecutionId};
use domain::retry_instruction::{validate_operator_instruction, RetryInstructionScopeKind};
use domain::run::Run;
use domain::stage::{StageExecution, StageStatus};
use engine::command_handler::{CommandHandler, CommandResult};
use engine::event_bus;
use engine::work_queue::WorkQueue;

fn make_run(run_id: RunId, idea_id: IdeaId) -> Run {
    Run {
        id: run_id,
        workspace_root: "/tmp/workspace".into(),
        current_state: Some("implementation".into()),
        ..crate::test_records::test_run(idea_id)
    }
}

fn caller(principal_id: &str, principal_class: PrincipalClass) -> CallerContext {
    CallerContext {
        surface: CallerSurface::Mcp,
        principal_id: principal_id.into(),
        principal_class,
        caller_tool: "stages.retry".into(),
        request_id: None,
        caller_class: None,
        token_id: None,
        mcp_idempotency_key: None,
        mcp_idempotency_request_hash: None,
        boundary_row_id: None,
    }
}

fn operator_caller() -> CallerContext { caller("op-1", PrincipalClass::Operator) }
fn agent_caller() -> CallerContext { caller("agent-1", PrincipalClass::Agent) }

fn make_handler(pool: &sqlx::PgPool) -> CommandHandler {
    CommandHandler::new(pool.clone(), event_bus::new_bus(16), WorkQueue::new(pool.clone()))
}

fn retry_cmd(
    run_id: RunId,
    agent_execution_id: Option<AgentExecutionId>,
    operator_instruction: Option<String>,
) -> Command {
    Command::RetryStage(RetryStageCmd {
        run_id,
        stage_id: "implementation".into(),
        consume_quota_budget_now: false,
        agent_execution_id,
        legacy_discovery_override_policy: None,
        legacy_discovery_override_reason: None,
        operator_instruction,
        request_id: Some(uuid::Uuid::new_v4().to_string()),
    })
}

fn extract_binding_id(result: &CommandResult) -> Option<&String> {
    match result {
        CommandResult::StageRetryScheduled { retry_instruction_binding_id, .. } => {
            retry_instruction_binding_id.as_ref()
        }
        other => panic!("Expected StageRetryScheduled, got {:?}", std::mem::discriminant(other)),
    }
}

async fn test_pool() -> sqlx::PgPool {
    let pool = crate::pg_fixture::open("").await.unwrap();
    db::writer::register_shared_writer(&pool, std::sync::Arc::new(db::writer::DbWriter::new(pool.clone())))
        .await
        .unwrap();
    pool
}

async fn setup_failed_stage(pool: &sqlx::PgPool) -> (RunId, IdeaId, StageExecutionId) {
    let (idea_id, run_id, stage_execution_id) = (IdeaId::new(), RunId::new(), StageExecutionId::new());
    ideas::insert(pool, &Idea {
        id: idea_id, title: "P065".into(), body: "retry instruction".into(), ..crate::test_records::test_idea()
    }).await.unwrap();
    runs::insert(pool, &make_run(run_id, idea_id)).await.unwrap();
    stages::insert(pool, &StageExecution {
        id: stage_execution_id, stage_id: "implementation".into(), label: "Implementation".into(),
        status: StageStatus::Failed, ..crate::test_records::test_stage(run_id)
    }).await.unwrap();
    (run_id, idea_id, stage_execution_id)
}

async fn setup_retry_stage_and_journal(
    pool: &sqlx::PgPool,
    run_id: RunId,
) -> (StageExecutionId, String) {
    let new_stage_execution_id = StageExecutionId::new();
    stages::insert(pool, &StageExecution {
        id: new_stage_execution_id, stage_id: "implementation".into(), label: "Implementation".into(),
        attempt_number: 2, retry_reason: Some("operator_retry".into()), ..crate::test_records::test_stage(run_id)
    }).await.unwrap();
    let journal_id = uuid::Uuid::new_v4().to_string();
    db::repos::command_journal::record(
        pool, &journal_id, "RetryStage", "{}", Some(&run_id.to_string()), Utc::now(),
        Some("mcp"), Some("op-1"), Some("operator"), Some("stages.retry"), None, None, None, None,
    ).await.unwrap();
    (new_stage_execution_id, journal_id)
}

fn binding_input(
    journal_id: String,
    run_id: RunId,
    source_stage_execution_id: StageExecutionId,
    retry_stage_execution_id: StageExecutionId,
    instruction_text: &str,
) -> domain::retry_instruction::RetryInstructionBindingInput {
    domain::retry_instruction::RetryInstructionBindingInput {
        journal_id, run_id, stage_id: "implementation".into(),
        source_stage_execution_id, retry_stage_execution_id, retry_attempt_number: 2,
        target_agent_execution_id: None, scope_kind: RetryInstructionScopeKind::FullStageRetry,
        instruction_text: instruction_text.into(),
        created_by_principal_id: "op-1".into(), created_by_principal_class: "operator".into(),
    }
}

#[tokio::test]
async fn p065_full_stage_retry_with_operator_instruction_creates_binding() {
    let pool = test_pool().await;
    let (run_id, _, _) = setup_failed_stage(&pool).await;
    let result = make_handler(&pool)
        .handle(retry_cmd(run_id, None, Some("Focus only on the GraphQL scheduler slice.".into())), operator_caller())
        .await
        .unwrap();
    let binding_id = extract_binding_id(&result.result).expect("binding id must be present for instructed retry");

    let bindings = retry_operator_instructions::list_by_run(&pool, run_id).await.unwrap();
    assert_eq!(bindings.len(), 1);
    assert_eq!(bindings[0].binding_id, *binding_id);
    assert_eq!(bindings[0].instruction_text, "Focus only on the GraphQL scheduler slice.");
    assert_eq!(bindings[0].scope_kind, RetryInstructionScopeKind::FullStageRetry);
    assert_eq!((bindings[0].created_by_principal_id.as_str(), bindings[0].created_by_principal_class.as_str()), ("op-1", "operator"));
    assert!(bindings[0].target_agent_execution_id.is_none());

    let deliveries = retry_operator_instructions::list_deliveries_by_binding(&pool, binding_id).await.unwrap();
    assert_eq!(deliveries.len(), 0, "full-stage retry defers child delivery creation to orchestrator");
}

#[tokio::test]
async fn p065_full_stage_retry_without_instruction_has_no_binding() {
    let pool = test_pool().await;
    let (run_id, _, _) = setup_failed_stage(&pool).await;
    let result = make_handler(&pool).handle(retry_cmd(run_id, None, None), operator_caller()).await.unwrap();
    assert!(extract_binding_id(&result.result).is_none(), "no binding when instruction is absent");
    assert_eq!(retry_operator_instructions::list_by_run(&pool, run_id).await.unwrap().len(), 0);
}

#[tokio::test]
async fn p065_validation_failure_rejects_empty_instruction() {
    let pool = test_pool().await;
    let (run_id, _, _) = setup_failed_stage(&pool).await;
    let err = make_handler(&pool)
        .handle(retry_cmd(run_id, None, Some("   ".into())), operator_caller())
        .await
        .err()
        .expect("empty-after-trim instruction must fail");
    assert!(err.to_string().contains("empty"), "error message should mention empty, got: {err}");
    assert_eq!(retry_operator_instructions::list_by_run(&pool, run_id).await.unwrap().len(), 0, "validation failure must leave no bindings");
}

#[tokio::test]
async fn p065_validation_failure_rejects_too_long_instruction() {
    let pool = test_pool().await;
    let (run_id, _, _) = setup_failed_stage(&pool).await;
    let err = make_handler(&pool).handle(retry_cmd(run_id, None, Some("a".repeat(2001))), operator_caller()).await;
    assert!(err.is_err(), ">2000 char instruction must fail");
}

#[tokio::test]
async fn p065_validation_failure_rejects_control_characters() {
    let pool = test_pool().await;
    let (run_id, _, _) = setup_failed_stage(&pool).await;
    let err = make_handler(&pool)
        .handle(retry_cmd(run_id, None, Some("hello\x07world".into())), operator_caller())
        .await
        .err()
        .expect("control character instruction must fail");
    assert!(err.to_string().contains("control character"), "error should mention control character, got: {err}");
}

#[tokio::test]
async fn p065_non_operator_cannot_attach_instruction() {
    let pool = test_pool().await;
    let (run_id, _, _) = setup_failed_stage(&pool).await;
    let err = make_handler(&pool)
        .handle(retry_cmd(run_id, None, Some("Do X".into())), agent_caller())
        .await
        .err()
        .expect("agent principal must not attach instruction");
    assert!(err.to_string().contains("operator_instruction requires operator principal"), "error should mention operator principal, got: {err}");
}

#[tokio::test]
async fn p065_retry_without_instruction_from_agent_still_works() {
    let pool = test_pool().await;
    let (run_id, _, _) = setup_failed_stage(&pool).await;
    let result = make_handler(&pool).handle(retry_cmd(run_id, None, None), agent_caller()).await;
    assert!(result.is_ok(), "agent retry without instruction must succeed");
}

#[test]
fn p065_validate_instruction_trims_and_accepts() {
    assert_eq!(validate_operator_instruction("  Focus on X.  ").unwrap(), "Focus on X.");
}

#[test]
fn p065_validate_instruction_allows_tab_newline() {
    assert!(validate_operator_instruction("line1\n\tline2").is_ok());
}

#[test]
fn p065_validate_instruction_exactly_2000_chars() {
    assert!(validate_operator_instruction(&"b".repeat(2000)).is_ok());
}

#[tokio::test]
async fn p065_targeted_retry_with_instruction_creates_binding_and_child_delivery() {
    let pool = test_pool().await;
    let (run_id, _, old_stage_execution_id) = setup_failed_stage(&pool).await;
    let agent_execution_id = AgentExecutionId::new();
    agent_executions::insert(&pool, &AgentExecution {
        id: agent_execution_id, status: AgentStatus::Failed, started_at: Utc::now(),
        completed_at: Some(Utc::now()), owner_kind: Some("stage_execution".into()),
        owner_id: Some(old_stage_execution_id.to_string()),
        ..crate::test_records::test_execution(Some(old_stage_execution_id))
    }).await.unwrap();

    let now = Utc::now();
    let item_id = format!("p058-invoke:{old_stage_execution_id}:0");
    let failed = WorkItem {
        id: item_id.clone(),
        kind: WorkItemKind::InvokeAgent,
        payload_json: serde_json::json!({
            "stage_id": "implementation", "stage_execution_id": old_stage_execution_id.to_string(),
            "agent_id": "code_writer", "provider": "claude", "model": "sonnet",
            "prompt": "write code", "task_name": "code",
            "task_inputs": [], "task_outputs": [], "declared_outputs": [], "requested_mcp_server_ids": [],
            "session_reuse_scope": "same_agent_family_within_run", "session_family_id": "code_writer",
            "worktree_write_enabled": false,
            "p058_claimed": {
                "agent_execution_id": agent_execution_id.to_string(),
                "artifact_claim_key": {
                    "run_id": run_id.to_string(),
                    "stage_execution_id": old_stage_execution_id.to_string(),
                    "agent_execution_id": agent_execution_id.to_string(),
                    "source_work_item_id": item_id,
                }
            }
        }).to_string(),
        status: WorkItemStatus::Failed,
        run_id: Some(run_id),
        stage_id: Some("implementation".into()),
        created_at: now,
        scheduled_at: now,
        attempt_count: 1,
        last_error: Some("transport error".into()),
    };
    let rejected = work_items::enqueue(&pool, &failed).await.unwrap_err();
    assert!(rejected.to_string().contains("invalid_invoke_enqueue"));
    let mut history = db::writer::begin_repository_transaction(&pool, "test.p065.failed_source").await.unwrap();
    work_items::enqueue_tx(&mut history, &failed).await.unwrap();
    history.commit().await.unwrap();

    let result = make_handler(&pool)
        .handle(retry_cmd(run_id, Some(agent_execution_id), Some("Only implement the GraphQL readback slice.".into())), operator_caller())
        .await
        .unwrap();
    let binding_id = extract_binding_id(&result.result).expect("binding id for targeted retry with instruction");
    let bindings = retry_operator_instructions::list_by_run(&pool, run_id).await.unwrap();
    assert_eq!(bindings.len(), 1);
    assert_eq!(bindings[0].scope_kind, RetryInstructionScopeKind::TargetedRetry);
    assert!(bindings[0].target_agent_execution_id.is_some());

    let deliveries = retry_operator_instructions::list_deliveries_by_binding(&pool, binding_id).await.unwrap();
    assert_eq!(deliveries.len(), 1, "targeted retry must create one child delivery row immediately");
    assert_eq!(deliveries[0].status.to_string(), "pending");
    assert!(deliveries[0].work_item_id.is_some());
}

#[tokio::test]
async fn p065_repo_helpers_round_trip() {
    let pool = test_pool().await;
    let (run_id, _, old_stage_execution_id) = setup_failed_stage(&pool).await;
    let (new_stage_execution_id, journal_id) = setup_retry_stage_and_journal(&pool, run_id).await;
    let mut tx = pool.begin().await.unwrap();
    let binding = retry_operator_instructions::create_for_retry_attempt_tx(
        &mut tx, &binding_input(journal_id, run_id, old_stage_execution_id, new_stage_execution_id, "Focus on X"),
    ).await.unwrap();
    assert_eq!(binding.instruction_text, "Focus on X");
    assert_eq!(binding.instruction_sha256.len(), 64);
    assert_eq!(retry_operator_instructions::list_by_retry_stage_execution_id_tx(&mut tx, new_stage_execution_id).await.unwrap().len(), 1);

    let delivery = retry_operator_instructions::create_for_work_item_tx(&mut tx, &binding.binding_id, Some("work-item-1"), None).await.unwrap();
    assert_eq!(delivery.status.to_string(), "pending");
    retry_operator_instructions::mark_delivered_tx(&mut tx, &delivery.delivery_id).await.unwrap();
    tx.commit().await.unwrap();

    assert_eq!(retry_operator_instructions::list_by_run(&pool, run_id).await.unwrap().len(), 1);
    let deliveries = retry_operator_instructions::list_deliveries_by_binding(&pool, &binding.binding_id).await.unwrap();
    assert_eq!(deliveries.len(), 1);
    assert_eq!(deliveries[0].status.to_string(), "delivered");
    assert!(deliveries[0].delivered_at.is_some());
}

#[tokio::test]
async fn p065_mark_failed_sets_reason() {
    let pool = test_pool().await;
    let (run_id, _, old_stage_execution_id) = setup_failed_stage(&pool).await;
    let (new_stage_execution_id, journal_id) = setup_retry_stage_and_journal(&pool, run_id).await;
    let mut tx = pool.begin().await.unwrap();
    let binding = retry_operator_instructions::create_for_retry_attempt_tx(
        &mut tx, &binding_input(journal_id, run_id, old_stage_execution_id, new_stage_execution_id, "Focus on Y"),
    ).await.unwrap();
    let delivery = retry_operator_instructions::create_for_work_item_tx(&mut tx, &binding.binding_id, None, None).await.unwrap();
    retry_operator_instructions::mark_failed_tx(&mut tx, &delivery.delivery_id, "no_invoke_agent_work_items").await.unwrap();
    tx.commit().await.unwrap();

    let deliveries = retry_operator_instructions::list_deliveries_by_binding(&pool, &binding.binding_id).await.unwrap();
    assert_eq!(deliveries[0].status.to_string(), "failed");
    assert_eq!(deliveries[0].failure_reason.as_deref(), Some("no_invoke_agent_work_items"));
}

#[cfg(test)]
mod pg_fixture {
    include!(concat!(env!("CARGO_MANIFEST_DIR"), "/../db/src/test_postgres.rs"));
}

#[path = "../../domain/test-support/records.rs"]
mod test_records;
