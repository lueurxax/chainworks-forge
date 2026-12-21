use anyhow::Result;
use serde_json::{json, Value};
use sqlx::PgPool;

use domain::commands::{
    Command, ConsumeProviderQuotaHoldCmd, ExtendWorkflowLoopBudgetCmd,
    OverrideLegacyDiscoveryPolicyCmd, ResolveWorkflowConflictTransitionCmd, RetryStageCmd,
    WorkflowLoopBudgetExtensionCmd,
};
use domain::discovery::LegacyBroadDiscoveryPolicy;
use domain::ids::{RunId, StageExecutionId};
use engine::command_handler::{validate_caller_request_id, CommandHandler};

use super::{
    p083_caller_request_id_prop, p083_lifecycle_output_schema_inner, p083_lifecycle_success_value,
    req_str, req_string, tool_spec, tool_spec_with_output,
};
use crate::protocol::McpTool;
use crate::request_context::mcp_caller;

fn p083_lifecycle_output_schema() -> Value {
    p083_lifecycle_output_schema_inner(false)
}

#[derive(Debug)]
pub(crate) struct GitPushRetryHold(pub String);

impl std::fmt::Display for GitPushRetryHold {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(domain::side_effect::MCP_ERROR_REQUIRES_RECONCILIATION)
    }
}

pub fn tool_specs() -> Vec<McpTool> {
    let retry_idem =
        json!({ "type": "string", "description": "Required UUIDv7 per attempt for safe retry." });
    vec![
        tool_spec_with_output(
            "stages.retry",
            "Retry a failed or blocked stage. Requires a CallerRequestId \
             (lowercase UUIDv4) for command_idempotency_contract_v1 replay safety (TTL=120s).",
            json!({
                "$schema": "https://json-schema.org/draft/2020-12/schema",
                "type": "object",
                "required": ["stage_execution_id", "caller_request_id"],
                "additionalProperties": false,
                "properties": {
                    "stage_execution_id": { "type": "string" },
                    "caller_request_id": p083_caller_request_id_prop(),
                    "agent_execution_id": {
                        "type": "string",
                        "description": "Optional. Retry only this InvokeAgent execution instead of the full stage fanout."
                    },
                    "consume_quota_budget_now": { "type": "boolean", "description": "Allow an early retry before a persisted quota retry_after has elapsed." },
                    "legacy_discovery_override_policy": { "type": "string", "enum": ["workflow_opt_in"], "description": "Optional audited one-shot legacy discovery policy for this retry attempt." },
                    "legacy_discovery_override_reason": { "type": "string", "description": "Required reason when legacy_discovery_override_policy is set." },
                    "operator_instruction": { "type": "string", "description": "Optional one-shot operator instruction for the retry-created invocation scope (1-2000 chars, operator-only)." }
                }
            }),
            p083_lifecycle_output_schema(),
        ),
        tool_spec(
            "stages.consume_provider_quota_hold",
            "Consume an active provider quota hold for an existing pending InvokeAgent",
            json!({
                "type": "object",
                "required": ["run_id", "stage_id", "reason", "idempotency_key"],
                "properties": {
                    "run_id": { "type": "string" },
                    "stage_id": { "type": "string" },
                    "reason": { "type": "string", "description": "Operator audit reason for overriding the active quota hold." },
                    "idempotency_key": { "type": "string", "description": "Required UUIDv7 per attempt for safe repair." }
                }
            }),
        ),
        tool_spec(
            "legacy_discovery_override_create",
            "Attach an audited one-shot legacy discovery override to a pending retry attempt",
            json!({
                "type": "object",
                "required": [
                    "run_id", "stage_id", "target_stage_execution_id", "target_attempt_number",
                    "legacy_discovery_override_policy", "legacy_discovery_override_reason", "idempotency_key"
                ],
                "properties": {
                    "run_id": { "type": "string" },
                    "stage_id": { "type": "string" },
                    "target_stage_execution_id": { "type": "string" },
                    "target_attempt_number": { "type": "integer", "minimum": 1 },
                    "legacy_discovery_override_policy": { "type": "string", "enum": ["workflow_opt_in"] },
                    "legacy_discovery_override_reason": { "type": "string" },
                    "idempotency_key": retry_idem
                }
            }),
        ),
        tool_spec(
            "workflow_conflicts.resolve",
            "Resolve a blocking workflow conflict by selecting an existing candidate transition",
            json!({
                "type": "object",
                "required": ["run_id", "conflict_id", "selected_transition_id", "resolution_reason", "idempotency_key"],
                "properties": {
                    "run_id": { "type": "string" },
                    "conflict_id": { "type": "string" },
                    "selected_transition_id": { "type": "string" },
                    "resolution_reason": { "type": "string" },
                    "idempotency_key": retry_idem,
                    "operator_instruction": { "type": "string", "description": "Optional one-shot operator instruction for the retry-created invocation scope (1-2000 chars, operator-only)." },
                    "loop_budget_extension": {
                        "type": "object",
                        "description": "Optional atomic run-local frozen workflow loop budget extension applied before selecting the transition.",
                        "required": ["counter", "additional_cycles", "reason"],
                        "properties": {
                            "counter": { "type": "string" },
                            "additional_cycles": { "type": "integer", "minimum": 1, "maximum": 100 },
                            "reason": { "type": "string" },
                            "target_conflict_id": { "type": "string" }
                        }
                    }
                }
            }),
        ),
        tool_spec(
            "workflow_loop_budget.extend",
            "Extend a run-local frozen workflow loop budget and re-run orchestration",
            json!({
                "type": "object",
                "required": ["run_id", "counter", "additional_cycles", "reason", "idempotency_key"],
                "properties": {
                    "run_id": { "type": "string" },
                    "counter": { "type": "string" },
                    "additional_cycles": { "type": "integer", "minimum": 1, "maximum": 100 },
                    "reason": { "type": "string" },
                    "idempotency_key": retry_idem,
                    "target_conflict_id": { "type": "string" }
                }
            }),
        ),
    ]
}

pub async fn execute(
    tool_name: &str,
    params: Value,
    pool: &PgPool,
    cmd_handler: &CommandHandler,
    principal: &auth::Principal,
) -> Result<Value> {
    use engine::command_handler::CommandResult;
    match tool_name {
        "stages.retry" => {
            let stage_execution_id: StageExecutionId = params["stage_execution_id"]
                .as_str()
                .ok_or_else(|| anyhow::anyhow!("Missing 'stage_execution_id'"))?
                .parse()?;
            let stage = db::repos::command_journal::retry_target(pool, stage_execution_id)
                .await?
                .ok_or_else(|| {
                    anyhow::anyhow!("Stage execution '{stage_execution_id}' not found")
                })?;
            let request_id = params["caller_request_id"]
                .as_str()
                .ok_or_else(|| anyhow::anyhow!("Missing 'caller_request_id'"))?
                .to_string();
            validate_caller_request_id(&request_id)?;
            let caller = mcp_caller(principal, "stages.retry").with_request_id(request_id.clone());
            let cmd = Command::RetryStage(RetryStageCmd {
                run_id: stage.run_id,
                stage_id: stage.stage_id,
                consume_quota_budget_now: params["consume_quota_budget_now"]
                    .as_bool()
                    .unwrap_or(false),
                agent_execution_id: params["agent_execution_id"]
                    .as_str()
                    .map(str::parse)
                    .transpose()?,
                legacy_discovery_override_policy: params["legacy_discovery_override_policy"]
                    .as_str()
                    .map(parse_legacy_broad_discovery_policy)
                    .transpose()?,
                legacy_discovery_override_reason: params["legacy_discovery_override_reason"]
                    .as_str()
                    .map(String::from),
                operator_instruction: params["operator_instruction"].as_str().map(String::from),
                request_id: Some(request_id.clone()),
            });
            if let Err(error) = cmd_handler.handle(cmd, caller).await {
                let text = error.to_string();
                if text.starts_with(domain::side_effect::MCP_ERROR_REQUIRES_RECONCILIATION)
                    || text.contains("cannot be retried yet")
                    || text.contains("cannot be targeted-retried yet")
                {
                    if let Some(effect) = sqlx::query_scalar::<_, String>(
                        "SELECT e.id FROM side_effects e JOIN workflow_git_push_holds h
                         ON e.run_id=h.run_id AND e.agent_execution_id=h.agent_execution_id
                         WHERE e.run_id=$1 AND e.stage_execution_id=$2 AND e.effect_kind='git_push' LIMIT 1",
                    )
                    .bind(stage.run_id.to_string())
                    .bind(stage_execution_id.to_string())
                    .fetch_optional(pool)
                    .await?
                    {
                        return Err(error.context(GitPushRetryHold(effect)));
                    }
                }
                return Err(error);
            }
            Ok(p083_lifecycle_success_value(&request_id, &request_id))
        }
        "stages.consume_provider_quota_hold" => {
            let cmd = Command::ConsumeProviderQuotaHold(ConsumeProviderQuotaHoldCmd {
                run_id: req_str(&params, "run_id")?.parse::<RunId>()?,
                stage_id: req_string(&params, "stage_id")?,
                reason: req_string(&params, "reason")?,
            });
            let commanded = cmd_handler
                .handle(
                    cmd,
                    mcp_caller(principal, "stages.consume_provider_quota_hold"),
                )
                .await?;
            let CommandResult::ProviderQuotaHoldConsumed {
                run_id,
                stage_id,
                consumed_ledger_count,
                released_work_item_count,
            } = &commanded.result
            else {
                anyhow::bail!("Unexpected command result");
            };
            Ok(json!({
                "consumed": true,
                "run_id": run_id.to_string(),
                "stage_id": stage_id,
                "consumed_ledger_count": consumed_ledger_count,
                "released_work_item_count": released_work_item_count,
                "journal_id": commanded.journal_id,
            }))
        }
        "legacy_discovery_override_create" => {
            let cmd = Command::OverrideLegacyDiscoveryPolicy(OverrideLegacyDiscoveryPolicyCmd {
                run_id: req_str(&params, "run_id")?.parse::<RunId>()?,
                stage_id: req_string(&params, "stage_id")?,
                target_stage_execution_id: req_str(&params, "target_stage_execution_id")?
                    .parse::<StageExecutionId>()?,
                target_attempt_number: parse_target_attempt_number(
                    params.get("target_attempt_number"),
                )?,
                legacy_discovery_override_policy: parse_legacy_broad_discovery_policy(req_str(
                    &params,
                    "legacy_discovery_override_policy",
                )?)?,
                legacy_discovery_override_reason: req_string(
                    &params,
                    "legacy_discovery_override_reason",
                )?,
            });
            let commanded = cmd_handler
                .handle(
                    cmd,
                    mcp_caller(principal, "legacy_discovery_override_create"),
                )
                .await?;
            let CommandResult::LegacyDiscoveryOverrideCreated { override_id } = &commanded.result
            else {
                anyhow::bail!("Unexpected command result");
            };
            Ok(json!({ "override_id": override_id, "journal_id": commanded.journal_id }))
        }
        "workflow_conflicts.resolve" => {
            let cmd =
                Command::ResolveWorkflowConflictTransition(ResolveWorkflowConflictTransitionCmd {
                    run_id: req_str(&params, "run_id")?.parse::<RunId>()?,
                    conflict_id: req_string(&params, "conflict_id")?,
                    selected_transition_id: req_string(&params, "selected_transition_id")?,
                    resolution_reason: req_string(&params, "resolution_reason")?,
                    operator_instruction: params["operator_instruction"].as_str().map(String::from),
                    loop_budget_extension: parse_loop_budget_extension(
                        params.get("loop_budget_extension"),
                    )?,
                });
            let commanded = cmd_handler
                .handle(cmd, mcp_caller(principal, "workflow_conflicts.resolve"))
                .await?;
            let CommandResult::WorkflowConflictTransitionSelected {
                selected_transition_id,
                selected_next_state_id,
                retry_instruction_binding_id,
                ..
            } = &commanded.result
            else {
                anyhow::bail!("Unexpected command result");
            };
            Ok(json!({
                "resolved": true,
                "selected_transition_id": selected_transition_id,
                "selected_next_state_id": selected_next_state_id,
                "retry_instruction_binding_id": retry_instruction_binding_id,
                "journal_id": commanded.journal_id,
            }))
        }
        "workflow_loop_budget.extend" => {
            let run_id: RunId = req_str(&params, "run_id")?.parse()?;
            let extension = parse_loop_budget_extension(Some(&params))?
                .ok_or_else(|| anyhow::anyhow!("Missing loop budget extension payload"))?;
            let commanded = cmd_handler
                .handle(
                    Command::ExtendWorkflowLoopBudget(ExtendWorkflowLoopBudgetCmd {
                        run_id,
                        extension,
                    }),
                    mcp_caller(principal, "workflow_loop_budget.extend"),
                )
                .await?;
            let CommandResult::WorkflowLoopBudgetExtended {
                counter,
                previous_max,
                new_max,
                ..
            } = &commanded.result
            else {
                anyhow::bail!("Unexpected command result");
            };
            Ok(json!({
                "extended": true,
                "counter": counter,
                "previous_max": previous_max,
                "new_max": new_max,
                "journal_id": commanded.journal_id,
            }))
        }
        _ => Err(anyhow::anyhow!("Unknown tool: {tool_name}")),
    }
}

fn parse_loop_budget_extension(
    value: Option<&Value>,
) -> Result<Option<WorkflowLoopBudgetExtensionCmd>> {
    let Some(value) = value.filter(|v| !v.is_null()) else {
        return Ok(None);
    };
    let additional_cycles = u32::try_from(
        value["additional_cycles"]
            .as_u64()
            .ok_or_else(|| anyhow::anyhow!("Missing 'additional_cycles'"))?,
    )
    .map_err(|_| anyhow::anyhow!("additional_cycles is too large"))?;
    Ok(Some(WorkflowLoopBudgetExtensionCmd {
        counter: req_string(value, "counter")?,
        additional_cycles,
        reason: req_string(value, "reason")?,
        target_conflict_id: value["target_conflict_id"].as_str().map(String::from),
    }))
}

fn parse_legacy_broad_discovery_policy(value: &str) -> Result<LegacyBroadDiscoveryPolicy> {
    match value {
        "workflow_opt_in" => Ok(LegacyBroadDiscoveryPolicy::WorkflowOptIn),
        "disabled" => Ok(LegacyBroadDiscoveryPolicy::Disabled),
        _ => anyhow::bail!("unknown legacy_discovery_override_policy: {value}"),
    }
}

fn parse_target_attempt_number(value: Option<&Value>) -> Result<i64> {
    let attempt_number = value
        .and_then(Value::as_i64)
        .ok_or_else(|| anyhow::anyhow!("Missing 'target_attempt_number'"))?;
    if attempt_number <= 0 {
        anyhow::bail!("target_attempt_number must be greater than 0");
    }
    Ok(attempt_number)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;
    use db::repos::{ideas, runs, stages, workflow_conflicts};
    use domain::idea::Idea;
    use domain::ids::{IdeaId, StageExecutionId};
    use domain::run::{Run, RunStatus};
    use domain::stage::{StageExecution, StageStatus};
    use domain::workflow_conflict::{
        candidate_transition_hash, workflow_conflict_fingerprint, CandidateTransitionEvaluation,
        WorkflowConflictReason, WorkflowConflictRecord, WorkflowConflictStatus,
    };
    use engine::event_bus;
    use engine::work_queue::WorkQueue;

    #[test]
    fn parse_target_attempt_number_rejects_non_positive_values() {
        assert!(parse_target_attempt_number(Some(&serde_json::json!(0))).is_err());
        assert!(parse_target_attempt_number(Some(&serde_json::json!(-1))).is_err());
        assert_eq!(
            parse_target_attempt_number(Some(&serde_json::json!(1))).unwrap(),
            1
        );
    }

    #[test]
    fn workflow_conflicts_resolve_schema_accepts_operator_instruction() {
        let spec = tool_specs()
            .into_iter()
            .find(|tool| tool.name == "workflow_conflicts.resolve")
            .expect("workflow_conflicts.resolve tool spec exists");
        assert_eq!(
            spec.input_schema["properties"]["operator_instruction"]["type"],
            serde_json::json!("string")
        );
        assert!(
            !spec.input_schema["required"]
                .as_array()
                .unwrap()
                .iter()
                .any(|value| value == "operator_instruction"),
            "operator_instruction must remain optional"
        );
        assert_eq!(
            spec.input_schema["properties"]["loop_budget_extension"]["properties"]["counter"]
                ["type"],
            serde_json::json!("string")
        );
        assert!(
            !spec.input_schema["required"]
                .as_array()
                .unwrap()
                .iter()
                .any(|value| value == "loop_budget_extension"),
            "loop_budget_extension must remain optional"
        );
    }

    #[test]
    fn workflow_loop_budget_extend_schema_is_registered() {
        let spec = tool_specs()
            .into_iter()
            .find(|tool| tool.name == "workflow_loop_budget.extend")
            .expect("workflow_loop_budget.extend tool spec exists");
        assert_eq!(
            spec.input_schema["properties"]["additional_cycles"]["maximum"],
            serde_json::json!(100)
        );
        assert!(
            spec.input_schema["required"]
                .as_array()
                .unwrap()
                .iter()
                .any(|value| value == "reason"),
            "standalone loop budget extension must require an audited reason"
        );
    }

    #[tokio::test]
    async fn workflow_conflicts_resolve_response_includes_retry_instruction_binding_id() {
        let pool = crate::pg_fixture::open("").await.unwrap();
        let writer = std::sync::Arc::new(db::writer::DbWriter::new(pool.clone()));
        db::writer::register_shared_writer(&pool, writer)
            .await
            .unwrap();

        let idea_id = IdeaId::new();
        let run_id = RunId::new();
        let state_id = "state_8_implementation_continued";
        let transition_id =
            "state_8_implementation_continued__to__state_8_implementation_continued__0";

        ideas::insert(
            &pool,
            &Idea {
                id: idea_id,
                title: "Test idea".into(),
                ..crate::test_records::test_idea()
            },
        )
        .await
        .unwrap();
        let run = Run {
            id: run_id,
            status: RunStatus::Blocked,
            workflow_id: "wf-test".into(),
            workflow_title: "Test Workflow".into(),
            artifact_root: "/tmp/art".into(),
            current_state: Some(state_id.into()),
            ..crate::test_records::test_run(idea_id)
        };
        runs::insert(&pool, &run).await.unwrap();

        let completed_stage_id = StageExecutionId::new();
        stages::insert(
            &pool,
            &StageExecution {
                id: completed_stage_id,
                stage_id: state_id.into(),
                label: "Implementation Continued".into(),
                status: StageStatus::Completed,
                iteration: 50,
                started_at: Utc::now(),
                completed_at: Some(Utc::now()),
                ..crate::test_records::test_stage(run_id)
            },
        )
        .await
        .unwrap();

        let candidates = vec![CandidateTransitionEvaluation {
            transition_id: transition_id.into(),
            from_state_id: state_id.into(),
            to_state_id: state_id.into(),
            required_artifacts: vec!["implementation_self_assessment_v2".into()],
            missing_artifacts: Vec::new(),
            missing_fields: Vec::new(),
            source_artifact_ids: vec!["implementation_self_assessment_v2".into()],
            sanitized_diagnostic: Some(
                "Loop budget exhausted for implementation_progress_count: 50/50 iterations".into(),
            ),
            ..crate::test_records::test_transition_evaluation()
        }];
        let reason = WorkflowConflictReason::NoDeclarativeTransitionMatched;
        let candidate_hash = candidate_transition_hash(&candidates);
        let conflict = WorkflowConflictRecord {
            conflict_id: uuid::Uuid::new_v4().to_string(),
            conflict_fingerprint: workflow_conflict_fingerprint(
                &run_id.to_string(),
                state_id,
                &reason,
                &candidate_hash,
                &[],
            ),
            run_id: run_id.to_string(),
            stage_execution_id: Some(completed_stage_id.to_string()),
            current_state_id: state_id.into(),
            reason,
            operator_label: "No declarative workflow transition matched".into(),
            status: WorkflowConflictStatus::OperatorConfirmationRequired,
            candidate_transitions: candidates,
            candidate_transition_hash: candidate_hash,
            created_at: Utc::now(),
            updated_at: Utc::now(),
            diagnostic_redaction_tier: "operator_safe".into(),
            ..crate::test_records::workflow_conflict()
        };
        let conflict_id = conflict.conflict_id.clone();
        workflow_conflicts::upsert_conflict_by_fingerprint(&pool, &conflict)
            .await
            .unwrap();

        let handler = CommandHandler::new(
            pool.clone(),
            event_bus::new_bus(16),
            WorkQueue::new(pool.clone()),
        );
        let response = execute(
            "workflow_conflicts.resolve",
            serde_json::json!({
                "run_id": run_id.to_string(),
                "conflict_id": conflict_id,
                "selected_transition_id": transition_id,
                "resolution_reason": "operator selected one more refine",
                "operator_instruction": "Refine only the requested blockers."
            }),
            &pool,
            &handler,
            &auth::Principal::new("operator-test", auth::PrincipalClass::Operator),
        )
        .await
        .unwrap();

        assert_eq!(response["resolved"], serde_json::json!(true));
        assert!(
            response["retry_instruction_binding_id"].as_str().is_some(),
            "MCP response should surface retry instruction binding id"
        );
    }
}
