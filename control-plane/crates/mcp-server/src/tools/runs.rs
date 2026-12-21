use anyhow::{Context, Result};
use sqlx::PgPool;
use std::path::{Path, PathBuf};

use db::repos::{
    artifact_contracts, cancel_late_output_overflow as cancel_late_output_overflow_repo, closeout,
    code_writer_completion_receipts, escalation as escalation_repo, legacy_discovery_overrides,
    rollout_contract_checks, runs, side_effects,
};
use domain::commands::{
    CancelRunCmd, Command, ForceReconcileSideEffectCmd, KnowledgeCapsuleIgnoreCmd, MainSyncMode,
    MainSyncRecordRecoveryDecisionCmd, MainSyncRecoveryDecision, MainSyncRepairStateCmd,
    MainSyncRequestCmd, MainSyncRetryCmd, MainSyncSetRunOverrideCmd, MainSyncTriggerReason,
    MarkProviderSessionProcessAbsentCmd, P083LifecycleDenialCode, P083RollbackExecutionCmd,
    P083SetEnforcementModeCmd, ProposalGateSettlementAction, ResumeEscalationChainCmd,
    ResumeEscalationDeadlineCmd, RetrofitCatalogSnapshotCmd, RetryRunCmd, SettleProposalGateCmd,
    ShutdownProviderSessionCmd, StartRunCmd,
};
use domain::ids::{IdeaId, RunId};
use domain::risk_lineage::RiskAcceptanceLineage;
use engine::command_handler::{validate_caller_request_id, CommandHandler};

use super::{
    enum_prop, int_prop, p083_caller_request_id_prop, p083_lifecycle_denial_value,
    p083_lifecycle_output_schema_inner, p083_lifecycle_success_value, req_str, req_string,
    str_prop, tool_spec, tool_spec_with_output,
};
use crate::protocol::McpTool;
use crate::request_context::mcp_caller;

mod list;

fn p083_lifecycle_output_schema() -> serde_json::Value {
    p083_lifecycle_output_schema_inner(true)
}

fn p083_lifecycle_success(
    caller_request_id: &str,
    idempotency_request_id: &str,
) -> serde_json::Value {
    p083_lifecycle_success_value(caller_request_id, idempotency_request_id)
}

fn p083_lifecycle_denial(
    code: &str,
    message: &str,
    next_action: Option<&str>,
) -> serde_json::Value {
    p083_lifecycle_denial_value(code, message, next_action)
}

fn p058_resume_output_schema(schema_version: &str) -> serde_json::Value {
    serde_json::json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "type": "object",
        "additionalProperties": false,
        "required": [
            "schema_version", "status", "run_id", "escalation_ledger_id",
            "deadline_window_id", "retry_stage_execution_id", "work_item_id",
            "tier_id", "backend_profile_id", "provider", "starts_at",
            "expires_at", "journal_id"
        ],
        "properties": {
            "schema_version": { "const": schema_version },
            "status": { "type": "string", "enum": ["accepted", "replayed"] },
            "run_id": { "type": "string" },
            "escalation_ledger_id": { "type": "string" },
            "deadline_window_id": { "type": "string" },
            "retry_stage_execution_id": { "type": "string" },
            "work_item_id": { "type": "string" },
            "tier_id": { "type": "string" },
            "backend_profile_id": { "type": "string" },
            "provider": { "type": "string" },
            "starts_at": { "type": "string", "format": "date-time" },
            "expires_at": { "type": "string", "format": "date-time" },
            "journal_id": { "type": "string" }
        }
    })
}

pub fn tool_specs() -> Vec<McpTool> {
    let s = || serde_json::json!({ "type": "string" });
    let s_max = |n: u64| serde_json::json!({ "type": "string", "maxLength": n });
    let s_range = |min: u64, max: u64| serde_json::json!({ "type": "string", "minLength": min, "maxLength": max });
    let arr_1k = || serde_json::json!({ "type": "array", "items": { "type": "string", "maxLength": 1024 }, "maxItems": 64 });
    let uuidv7_prop = |desc: &str| {
        serde_json::json!({
            "type": "string",
            "pattern": "^[0-9a-f]{8}-[0-9a-f]{4}-7[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$",
            "description": desc
        })
    };
    let p083_spec = |name: &str, desc: &str, required: &[&str], props: serde_json::Value| {
        let mut properties = props.as_object().cloned().expect("p083 props object");
        properties.insert("caller_request_id".into(), p083_caller_request_id_prop());
        tool_spec_with_output(
            name,
            desc,
            serde_json::json!({
                "$schema": "https://json-schema.org/draft/2020-12/schema",
                "type": "object",
                "required": required,
                "additionalProperties": false,
                "properties": properties
            }),
            p083_lifecycle_output_schema(),
        )
    };
    vec![
        tool_spec(
            "runs.start",
            "Start a new run for an idea",
            serde_json::json!({
                "type": "object",
                "required": ["idea_id", "workflow_id", "workflow_title", "workspace_root", "artifact_root", "workflow_yaml_path", "agent_catalog_yaml_path", "idempotency_key"],
                "properties": {
                    "idea_id": str_prop("ID of the idea"),
                    "workflow_id": s(),
                    "workflow_title": s(),
                    "workspace_root": s(),
                    "artifact_root": s(),
                    "workflow_yaml_path": str_prop("Path to workflow YAML file (enables state-machine execution)"),
                    "agent_catalog_yaml_path": str_prop("Path to agent catalog YAML file"),
                    "idempotency_key": str_prop("Required UUIDv7 per attempt for safe retry."),
                    "delivery_configuration_json": str_prop("Frozen delivery configuration JSON for repo-backed runs"),
                    "review_routing_json": str_prop("Review routing options JSON for P060 dynamic reviewer selection"),
                    "rollout_contract_preflight_policy_json": str_prop("P084 rollout-contract run-start policy request JSON, capped at 64 KiB by the engine. Accepts waiver and/or enforcement_mode objects; server stamps authorization, principal, and audit event.")
                }
            }),
        ),
        tool_spec(
            "runs.get",
            "Get a run by ID",
            serde_json::json!({ "type": "object", "required": ["run_id"], "properties": { "run_id": s() } }),
        ),
        tool_spec(
            "runs.list",
            "List active runs",
            serde_json::json!({ "type": "object", "properties": {} }),
        ),
        p083_spec(
            "runs.cancel",
            "Cancel a run. Requires a CallerRequestId (lowercase UUIDv4) for \
                command_idempotency_contract_v1 replay safety (TTL=120s).",
            &["run_id", "caller_request_id"],
            serde_json::json!({ "run_id": str_prop("UUID of the run to cancel") }),
        ),
        tool_spec_with_output(
            "runs.resume_escalation_deadline",
            "P058: Operator-only recovery for a paused escalation whose exact pause reason is escalation_deadline_elapsed. Opens a new linked deadline window for the frozen current backend-profile tier and queues that tier without rewriting prior ledger, policy, or attempt history.",
            serde_json::json!({
                "$schema": "https://json-schema.org/draft/2020-12/schema",
                "type": "object",
                "additionalProperties": false,
                "required": ["run_id", "escalation_ledger_id", "reason", "idempotency_key"],
                "properties": {
                    "run_id": s(),
                    "escalation_ledger_id": s_range(1, 256),
                    "reason": s_range(1, 1024),
                    "idempotency_key": uuidv7_prop("UUIDv7 replay key for this exact recovery request")
                }
            }),
            p058_resume_output_schema("p058_deadline_resume_v1"),
        ),
        tool_spec_with_output(
            "runs.resume_escalation_chain",
            "P058: Operator-only one-shot recovery for a frozen escalation ledger in terminal human_pause with pause reason escalation_chain_exhausted. Atomically opens a linked bounded window, creates retry authority, queues an explicit frozen backend-profile tier, and preserves prior attempt history.",
            serde_json::json!({
                "$schema": "https://json-schema.org/draft/2020-12/schema",
                "type": "object",
                "additionalProperties": false,
                "required": ["run_id", "escalation_ledger_id", "target_tier_id", "reason", "idempotency_key"],
                "properties": {
                    "run_id": s(),
                    "escalation_ledger_id": s_range(1, 256),
                    "target_tier_id": {
                        "type": "string", "minLength": 1, "maxLength": 256,
                        "description": "Explicit backend_profile tier from the run's frozen escalation policy"
                    },
                    "reason": s_range(1, 1024),
                    "operator_instruction": {
                        "type": "string", "minLength": 1, "maxLength": 2000,
                        "description": "Optional audited one-shot instruction for the recovery-created invocation"
                    },
                    "idempotency_key": uuidv7_prop("UUIDv7 replay key for this exact one-shot recovery")
                }
            }),
            p058_resume_output_schema("p058_chain_resume_v1"),
        ),
        tool_spec(
            "runs.main_sync.request",
            "Queue or dedupe a main-sync request for a run",
            serde_json::json!({
                "type": "object",
                "required": ["run_id", "trigger_reason", "idempotency_key"],
                "properties": {
                    "run_id": s(),
                    "trigger_reason": {
                        "type": "string",
                        "enum": [
                            "before_initial_implementation", "before_retry", "before_review",
                            "operator_request", "before_final_approval", "startup_repair"
                        ]
                    },
                    "idempotency_key": s(),
                    "requested_by_stage_id": s(),
                    "requested_by_work_item_id": s()
                }
            }),
        ),
        tool_spec(
            "runs.main_sync.retry",
            "Retry a previously failed or blocked main-sync request",
            serde_json::json!({
                "type": "object",
                "required": ["run_id", "idempotency_key"],
                "properties": { "run_id": s(), "idempotency_key": s(), "failed_attempt_id": s(), "reason": s() }
            }),
        ),
        tool_spec(
            "runs.main_sync.set_override",
            "Set the per-run main-sync mode override",
            serde_json::json!({
                "type": "object",
                "required": ["run_id", "mode", "reason"],
                "properties": {
                    "run_id": s(),
                    "mode": { "type": "string", "enum": ["off", "dry_run", "manual_only", "automatic"] },
                    "reason": s()
                }
            }),
        ),
        tool_spec(
            "runs.main_sync.repair_state",
            "Reconcile a run stuck in main-sync recovery",
            serde_json::json!({
                "type": "object",
                "required": ["run_id"],
                "properties": { "run_id": s(), "attempt_id": s(), "recovery_note": s() }
            }),
        ),
        tool_spec(
            "runs.main_sync.record_recovery_decision",
            "Record an operator recovery decision for main-sync",
            serde_json::json!({
                "type": "object",
                "required": ["run_id", "decision", "summary"],
                "properties": {
                    "run_id": s(),
                    "decision": { "type": "string", "enum": ["retry_sync", "mark_recovered", "escalate"] },
                    "summary": s()
                }
            }),
        ),
        tool_spec(
            "runs.knowledge_capsule.ignore",
            "Ignore a matched knowledge capsule for the current run",
            serde_json::json!({
                "type": "object",
                "required": ["run_id", "capsule_id", "reason"],
                "properties": { "run_id": s(), "capsule_id": s(), "reason": s() }
            }),
        ),
        tool_spec_with_output(
            "runs.retrofit_catalog_snapshot",
            "P097: Operator-only emergency retrofit of a blocked run's frozen \
                agent catalog snapshot. The command is guarded by current catalog hash, \
                workflow hash stability, escalation-policy-only drift validation, command \
                journal idempotency, and audit logging.",
            serde_json::json!({
                "$schema": "https://json-schema.org/draft/2020-12/schema",
                "type": "object",
                "additionalProperties": false,
                "required": ["run_id", "expected_catalog_snapshot_hash", "reason", "request_id"],
                "properties": {
                    "run_id": s(),
                    "expected_catalog_snapshot_hash": {
                        "type": "string", "minLength": 1, "maxLength": 256,
                        "description": "Frozen catalog snapshot hash observed by the operator before mutation"
                    },
                    "reason": {
                        "type": "string", "minLength": 1, "maxLength": 1024,
                        "description": "Operator audit reason for the emergency retrofit"
                    },
                    "request_id": p083_caller_request_id_prop()
                }
            }),
            serde_json::json!({
                "$schema": "https://json-schema.org/draft/2020-12/schema",
                "type": "object",
                "additionalProperties": false,
                "required": [
                    "retrofitted", "run_id", "previous_catalog_snapshot_hash",
                    "new_catalog_snapshot_hash", "applied_policy_ids", "journal_id", "request_id"
                ],
                "properties": {
                    "retrofitted": { "type": "boolean" },
                    "run_id": s(),
                    "previous_catalog_snapshot_hash": s(),
                    "new_catalog_snapshot_hash": s(),
                    "applied_policy_ids": { "type": "array", "items": s() },
                    "journal_id": s(),
                    "request_id": s(),
                    "denied": { "type": "boolean" },
                    "denial_code": s(),
                    "message": s()
                }
            }),
        ),
        tool_spec(
            "runs.settle_proposal_gate",
            "P077: Execute, import, or waive a proposal gate settlement result. \
                Requires operator principal. The principal field is bound from the authenticated \
                caller context at the engine boundary.",
            serde_json::json!({
                "type": "object",
                "required": [
                    "run_id", "proposal_id", "stage_id", "capability", "journal_id",
                    "authority", "reason", "source_artifacts", "workflow_digest",
                    "worktree_head", "dirty_or_changed_file_digest",
                    "source_generation_ids", "current_fingerprint"
                ],
                "properties": {
                    "run_id": s(),
                    "proposal_id": s_max(64),
                    "stage_id": s_max(128),
                    "action": enum_prop(
                        &["execute", "import_receipt", "waive"],
                        "Defaults to import_receipt when receipt_json is supplied; required otherwise. Use import_receipt with a governed gate receipt, waive to waive with lineage, or execute to run the bounded managed ProposalGateExecutor.",
                    ),
                    "capability": s_max(1024),
                    "journal_id": s_max(1024),
                    "authority": s_max(1024),
                    "reason": s_max(4096),
                    "source_artifacts": arr_1k(),
                    "workflow_digest": s_max(1024),
                    "worktree_head": s_max(1024),
                    "dirty_or_changed_file_digest": s_max(1024),
                    "source_generation_ids": arr_1k(),
                    "current_fingerprint": s_max(1024),
                    "timeout_ms": {
                        "type": "integer", "minimum": 1, "maximum": 600000,
                        "description": "Optional bounded timeout for action=execute. The engine applies a default when omitted."
                    },
                    "accepted_risks": {
                        "type": "array",
                        "description": "Optional typed RiskAcceptanceLineage rows for governed risk settlement.",
                        "items": { "type": "object" },
                        "maxItems": 64
                    },
                    "receipt_json": str_prop("Raw JSON receipt from the gate executor (max 256KiB)")
                }
            }),
        ),
        p083_spec(
            "provider_session.shutdown",
            "P083: Initiate graceful shutdown of a provider session. \
                Requires operator principal and a CallerRequestId (lowercase UUIDv4) \
                for command_idempotency_contract_v1 replay safety.",
            &["provider_session_id", "caller_request_id"],
            serde_json::json!({ "provider_session_id": str_prop("service_owned: authoritative provider session ID from provider_sessions table") }),
        ),
        p083_spec(
            "p083.rollback_execution",
            "P083: Execute rollback to permissive or disabled enforcement mode. \
                Requires operator principal and a CallerRequestId (lowercase UUIDv4) \
                for command_idempotency_contract_v1 replay safety.",
            &["target_enforcement_mode", "caller_request_id"],
            serde_json::json!({ "target_enforcement_mode": enum_prop(&["permissive", "disabled"], "Target rollback enforcement mode") }),
        ),
        p083_spec(
            "p083.set_enforcement_mode",
            "P083: Set the execution-truth enforcement mode (disabled/permissive/enforce). \
                Requires operator principal and a CallerRequestId (lowercase UUIDv4) \
                for command_idempotency_contract_v1 replay safety.",
            &["target_mode", "caller_request_id"],
            serde_json::json!({ "target_mode": enum_prop(&["disabled", "permissive", "enforce"], "Target enforcement mode") }),
        ),
        p083_spec(
            "side_effects.force_reconcile",
            "P083: Force-reconcile a side effect to reconciled status with operator decision. \
                Requires operator principal and a CallerRequestId (lowercase UUIDv4) for \
                command_idempotency_contract_v1 replay safety (TTL=300s). \
                decision_json must be a valid JSON object with schema_version='side_effect_decision_v1'.",
            &["side_effect_id", "decision_json", "caller_request_id"],
            serde_json::json!({
                "side_effect_id": {
                    "type": "string",
                    "pattern": "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
                    "maxLength": 36,
                    "description": "UUID of the side effect to force-reconcile"
                },
                "decision_json": {
                    "type": "string",
                    "maxLength": 65536,
                    "description": "JSON string with schema_version='side_effect_decision_v1' describing the operator reconciliation decision"
                }
            }),
        ),
        p083_spec(
            "runs.retry",
            "P083: Re-queue an AdvanceRun work item for a run that has failed or stalled. \
                Requires operator principal and a CallerRequestId (lowercase UUIDv4) \
                for command_idempotency_contract_v1 replay safety. \
                Rejects runs in terminal states (completed, cancelled, cancelling).",
            &["run_id", "caller_request_id"],
            serde_json::json!({ "run_id": str_prop("UUID of the run to retry") }),
        ),
        p083_spec(
            "provider_session.mark_process_absent",
            "P083: Confirm that the provider process for an identity-ambiguous hold \
                is absent. Atomically sets process_fate to absent_verified and re-opens the held \
                cancellation intent to requested. Requires operator principal and a CallerRequestId \
                (lowercase UUIDv4) for command_idempotency_contract_v1 replay safety.",
            &["provider_session_id", "cancellation_epoch", "caller_request_id"],
            serde_json::json!({
                "provider_session_id": str_prop("service_owned: authoritative provider session ID from provider_sessions table"),
                "cancellation_epoch": int_prop("Epoch ms of the held cancellation intent; prevents stale confirmations")
            }),
        ),
    ]
}

pub async fn execute(
    tool_name: &str,
    params: serde_json::Value,
    pool: &PgPool,
    cmd_handler: &CommandHandler,
    principal: &auth::Principal,
) -> Result<serde_json::Value> {
    execute_with_readback_config(
        tool_name,
        params,
        pool,
        cmd_handler,
        principal,
        Default::default(),
    )
    .await
}

pub async fn execute_with_readback_config(
    tool_name: &str,
    params: serde_json::Value,
    pool: &PgPool,
    cmd_handler: &CommandHandler,
    principal: &auth::Principal,
    config: engine::run_carry_forward::readback::ReadbackConfig,
) -> Result<serde_json::Value> {
    let mut value = execute_inner(tool_name, params, pool, cmd_handler, principal).await?;
    if matches!(tool_name, "runs.get" | "runs.list") {
        let rows = match &mut value {
            serde_json::Value::Array(rows) => rows.as_mut_slice(),
            other => std::slice::from_mut(other),
        };
        for row in rows {
            if let Some(id) = row["id"].as_str().and_then(|s| s.parse::<RunId>().ok()) {
                let fields =
                    super::run_continuations::compact_fields(pool, id, principal, config).await?;
                if let Some(object) = row.as_object_mut() {
                    object.extend(fields.as_object().expect("compact object").clone());
                }
            }
        }
    }
    Ok(value)
}

async fn execute_inner(
    tool_name: &str,
    params: serde_json::Value,
    pool: &PgPool,
    cmd_handler: &CommandHandler,
    principal: &auth::Principal,
) -> Result<serde_json::Value> {
    match tool_name {
        "runs.start" => {
            let idea_id: IdeaId = req_str(&params, "idea_id")?.parse()?;
            let workflow_id = req_string(&params, "workflow_id")?;
            let workflow_title = req_string(&params, "workflow_title")?;
            let workspace_root = req_string(&params, "workspace_root")?;
            let artifact_root = req_string(&params, "artifact_root")?;
            let workflow_yaml_path = req_string(&params, "workflow_yaml_path")?;
            let agent_catalog_yaml_path = req_string(&params, "agent_catalog_yaml_path")?;
            let idempotency_key = req_string(&params, "idempotency_key")?;
            let delivery_configuration_json = params["delivery_configuration_json"]
                .as_str()
                .map(String::from);
            let review_routing_json = params["review_routing_json"].as_str().map(String::from);
            let rollout_contract_preflight_policy_json = params
                ["rollout_contract_preflight_policy_json"]
                .as_str()
                .map(String::from);

            let (workspace_root, artifact_root, workflow_yaml_path, agent_catalog_yaml_path) =
                canonicalize_run_start_paths(
                    &workspace_root,
                    &artifact_root,
                    &workflow_yaml_path,
                    &agent_catalog_yaml_path,
                )?;

            // Run creation copies the seed project and routing preferences and
            // can dispatch a provider. Require the caller's original Idea access.
            graphql_server::review_context::visible_idea(pool, idea_id, principal)
                .await?
                .ok_or(db::repos::review_source_access::AccessError::NotFound)?;
            let caller = mcp_caller(&principal, "runs.start").with_request_id(idempotency_key);
            let commanded = cmd_handler
                .handle(
                    Command::StartRun(StartRunCmd {
                        idea_id,
                        workflow_id,
                        workflow_title,
                        workspace_root,
                        artifact_root,
                        delivery_configuration_json,
                        workflow_yaml_path,
                        agent_catalog_yaml_path,
                        review_routing_json,
                        rollout_contract_preflight_policy_json,
                        closeout_readiness_mode: None,
                    }),
                    caller,
                )
                .await?;
            let run_id = match &commanded.result {
                engine::command_handler::CommandResult::RunStarted { run_id } => *run_id,
                engine::command_handler::CommandResult::StartRunBlockedByDeliveryPreflight(
                    blocked,
                ) => {
                    return Ok(serde_json::json!({
                        "blocked": true,
                        "reason": "delivery_preflight_failed",
                        "delivery_preflight": blocked.delivery_preflight,
                        "journal_id": commanded.journal_id,
                    }));
                }
                _ => return Err(anyhow::anyhow!("Unexpected result")),
            };
            graphql_server::review_context::can_project_idea_seed(pool,run_id,principal).await?;
            let run = runs::find_by_id(pool, run_id)
                .await?
                .ok_or_else(|| anyhow::anyhow!("Run not found"))?;
            let mut value = serde_json::to_value(&run)?;
            if let Some(obj) = value.as_object_mut() {
                obj.insert(
                    "journal_id".to_string(),
                    serde_json::Value::String(commanded.journal_id),
                );
            }
            attach_implementation_self_assessment_summary(pool, value, true, principal, None).await
        }

        "runs.get" => {
            let run_id: RunId = params["run_id"]
                .as_str()
                .ok_or_else(|| anyhow::anyhow!("Missing 'run_id'"))?
                .parse()?;
            let run = runs::find_by_id(pool, run_id).await?;
            match run {
                Some(run) => {
                    let is_operator = matches!(principal.class, auth::PrincipalClass::Operator);
                    let mut value = serde_json::to_value(&run)?;
                    // SEC HIGH-001: strip operator-only snapshot fields before any caller-visible return.
                    redact_run_snapshot_fields(&mut value, is_operator);
                    // HIGH-002: projection, overrides, and retry readbacks are Operator-only.
                    if is_operator {
                        if let Some(obj) = value.as_object_mut() {
                            if let Some(projection) =
                                db::repos::artifact_contracts::find_run_state_projection(
                                    pool, run_id,
                                )
                                .await?
                            {
                                obj.insert(
                                    "active_artifact_index".into(),
                                    projection.active_index_json,
                                );
                                obj.insert(
                                    "run_state_projection".into(),
                                    projection.run_state_json,
                                );
                                obj.insert(
                                    "operator_overrides".into(),
                                    serde_json::to_value(
                                        db::repos::artifact_contracts::list_overrides(pool, run_id)
                                            .await?,
                                    )?,
                                );
                            }
                            obj.insert(
                                "legacy_discovery_overrides".into(),
                                serde_json::to_value(
                                    legacy_discovery_overrides::list_by_run(pool, run_id).await?,
                                )?,
                            );
                            obj.insert(
                                "retry_authority".into(),
                                crate::tools::reports::retry_authority_current_json(pool, run_id)
                                    .await?,
                            );
                            obj.insert(
                                "retry_authority_history".into(),
                                crate::tools::reports::retry_authority_history_json(pool, run_id)
                                    .await?,
                            );
                            obj.insert(
                                "p091_orphan_repair_readback".into(),
                                crate::tools::reports::p091_orphan_repair_readback_json(
                                    pool, run_id,
                                )
                                .await?,
                            );
                        }
                    }
                    let value = attach_implementation_self_assessment_summary(
                        pool,
                        value,
                        is_operator,
                        principal,
                        None,
                    )
                    .await?;
                    // P077 BLK-004: attach closeout_readiness_summary parity on runs.get.
                    let value = attach_closeout_readiness_summary(pool, value).await?;
                    let mut value = value;
                    if let Some(obj) = value.as_object_mut() {
                        obj.insert(
                            "p082_recovery_matrix_readback".to_string(),
                            crate::tools::reports::p082_recovery_matrix_readback_json(
                                pool,
                                run_id,
                                &principal.class,
                            )
                            .await?,
                        );
                        obj.insert(
                            "p082_recovery_matrix_readbacks".to_string(),
                            crate::tools::reports::p082_recovery_matrix_readbacks_json(
                                pool,
                                run_id,
                                &principal.class,
                                "runs_get",
                            )
                            .await?,
                        );
                        if is_operator {
                            obj.insert(
                                "p094_boundary_readback".to_string(),
                                crate::tools::reports::p094_boundary_readback_json(pool, run_id)
                                    .await?,
                            );
                            obj.insert(
                                "p094_rollout_decision".to_string(),
                                crate::tools::reports::p094_rollout_decision_json(pool, run_id)
                                    .await?,
                            );
                        }
                    }
                    // P058 Phase 1: attach escalation_readback parity on runs.get.
                    // Full chain detail only for Operator; summary-only for Agent/Observer.
                    let mut value=attach_escalation_readback(pool, value, principal).await?;
                    graphql_server::review_context::protect_run_json(pool,run_id,principal,&mut value).await?;
                    Ok(value)
                }
                None => Ok(serde_json::Value::Null),
            }
        }

        "runs.list" => {
            let started = std::time::Instant::now();
            let values = list::read(pool, principal).await?;
            db::metrics::record_hot_read_latency("runs.list", started.elapsed());
            Ok(serde_json::Value::Array(values))
        }

        "runs.cancel" => {
            let run_id = parse_run_id(&params)?;
            let request_id = req_caller_request_id(&params)?;
            // SEC-P083-MED-003: stamp the validated CallerRequestId into CallerContext so
            // command_journal.request_id carries the lifecycle request id, not the HTTP request id.
            let caller = mcp_caller(&principal, "runs.cancel").with_request_id(request_id.clone());
            let commanded = cmd_handler
                .handle(Command::CancelRun(CancelRunCmd { run_id, request_id: Some(request_id.clone()) }), caller)
                .await?;
            let mut response = p083_lifecycle_success(&request_id, &request_id);
            if let Some(obj) = response.as_object_mut() {
                obj.insert("journal_id".to_string(), serde_json::Value::String(commanded.journal_id));
            }
            Ok(response)
        }

        "runs.resume_escalation_deadline" | "runs.resume_escalation_chain" => {
            if !matches!(principal.class, auth::PrincipalClass::Operator) {
                anyhow::bail!("forbidden: {tool_name} requires operator principal");
            }
            let (cmd, schema_version, label) = if tool_name == "runs.resume_escalation_deadline" {
                (
                    Command::ResumeEscalationDeadline(ResumeEscalationDeadlineCmd {
                        run_id: parse_run_id(&params)?,
                        escalation_ledger_id: req_string(&params, "escalation_ledger_id")?,
                        reason: req_string(&params, "reason")?,
                        idempotency_key: req_string(&params, "idempotency_key")?,
                    }),
                    "p058_deadline_resume_v1",
                    "ResumeEscalationDeadline",
                )
            } else {
                let operator_instruction = params
                    .get("operator_instruction")
                    .map(|value| {
                        value
                            .as_str()
                            .ok_or_else(|| anyhow::anyhow!("'operator_instruction' must be a string"))
                            .map(str::to_string)
                    })
                    .transpose()?;
                (
                    Command::ResumeEscalationChain(ResumeEscalationChainCmd {
                        run_id: parse_run_id(&params)?,
                        escalation_ledger_id: req_string(&params, "escalation_ledger_id")?,
                        target_tier_id: req_string(&params, "target_tier_id")?,
                        reason: req_string(&params, "reason")?,
                        operator_instruction,
                        idempotency_key: req_string(&params, "idempotency_key")?,
                    }),
                    "p058_chain_resume_v1",
                    "ResumeEscalationChain",
                )
            };
            let commanded = cmd_handler.handle(cmd, mcp_caller(&principal, tool_name)).await?;
            match commanded.result {
                engine::command_handler::CommandResult::EscalationDeadlineResumed {
                    run_id, escalation_ledger_id, deadline_window_id, retry_stage_execution_id,
                    work_item_id, tier_id, backend_profile_id, provider, starts_at, expires_at, replayed,
                }
                | engine::command_handler::CommandResult::EscalationChainResumed {
                    run_id, escalation_ledger_id, deadline_window_id, retry_stage_execution_id,
                    work_item_id, tier_id, backend_profile_id, provider, starts_at, expires_at, replayed,
                } => Ok(p058_resume_response(
                    schema_version, run_id, escalation_ledger_id, deadline_window_id,
                    retry_stage_execution_id, work_item_id, tier_id, backend_profile_id,
                    provider, starts_at, expires_at, replayed, commanded.journal_id,
                )),
                _ => Err(anyhow::anyhow!("unexpected result from {label} command")),
            }
        }

        "runs.main_sync.request"
        | "runs.main_sync.retry"
        | "runs.main_sync.set_override"
        | "runs.main_sync.repair_state"
        | "runs.main_sync.record_recovery_decision"
        | "runs.knowledge_capsule.ignore" => {
            let opt = |k: &str| params[k].as_str().map(String::from);
            let run_id = parse_run_id(&params)?;
            let (cmd, label) = match tool_name {
                "runs.main_sync.request" => (
                    Command::MainSyncRequest(MainSyncRequestCmd {
                        run_id,
                        trigger_reason: parse_main_sync_trigger_reason(req_str(&params, "trigger_reason")?)?,
                        idempotency_key: req_string(&params, "idempotency_key")?,
                        requested_by_stage_id: opt("requested_by_stage_id"),
                        requested_by_work_item_id: opt("requested_by_work_item_id"),
                    }),
                    "MainSyncRequest",
                ),
                "runs.main_sync.retry" => (
                    Command::MainSyncRetry(MainSyncRetryCmd {
                        run_id,
                        idempotency_key: req_string(&params, "idempotency_key")?,
                        failed_attempt_id: opt("failed_attempt_id"),
                        reason: opt("reason"),
                    }),
                    "MainSyncRetry",
                ),
                "runs.main_sync.set_override" => (
                    Command::MainSyncSetRunOverride(MainSyncSetRunOverrideCmd {
                        run_id,
                        mode: parse_main_sync_mode(req_str(&params, "mode")?)?,
                        reason: req_string(&params, "reason")?,
                    }),
                    "MainSyncSetRunOverride",
                ),
                "runs.main_sync.repair_state" => (
                    Command::MainSyncRepairState(MainSyncRepairStateCmd {
                        run_id,
                        attempt_id: opt("attempt_id"),
                        recovery_note: opt("recovery_note"),
                    }),
                    "MainSyncRepairState",
                ),
                "runs.main_sync.record_recovery_decision" => (
                    Command::MainSyncRecordRecoveryDecision(MainSyncRecordRecoveryDecisionCmd {
                        run_id,
                        decision: parse_main_sync_recovery_decision(req_str(&params, "decision")?)?,
                        summary: req_string(&params, "summary")?,
                    }),
                    "MainSyncRecordRecoveryDecision",
                ),
                _ => (
                    Command::KnowledgeCapsuleIgnore(KnowledgeCapsuleIgnoreCmd {
                        run_id,
                        capsule_id: req_string(&params, "capsule_id")?,
                        reason: req_string(&params, "reason")?,
                    }),
                    "KnowledgeCapsuleIgnore",
                ),
            };
            cmd_handler.handle(cmd, mcp_caller(&principal, tool_name)).await?;
            unreachable!("{label} is contract-only and should not return success yet");
        }

        "runs.retrofit_catalog_snapshot" => {
            if !matches!(principal.class, auth::PrincipalClass::Operator) {
                return Ok(serde_json::json!({
                    "retrofitted": false,
                    "denied": true,
                    "denial_code": "operator_required",
                    "message": "runs.retrofit_catalog_snapshot requires operator principal class"
                }));
            }
            let request_id = req_string(&params, "request_id")?;
            validate_caller_request_id(&request_id)?;
            let caller = mcp_caller(&principal, "runs.retrofit_catalog_snapshot")
                .with_request_id(request_id.clone());
            let commanded = cmd_handler
                .handle(
                    Command::RetrofitCatalogSnapshot(RetrofitCatalogSnapshotCmd {
                        run_id: parse_run_id(&params)?,
                        expected_catalog_snapshot_hash: req_string(
                            &params,
                            "expected_catalog_snapshot_hash",
                        )?,
                        reason: req_string(&params, "reason")?,
                        scope: Default::default(),
                    }),
                    caller,
                )
                .await?;
            match commanded.result {
                engine::command_handler::CommandResult::CatalogSnapshotRetrofitted {
                    run_id: result_run_id,
                    previous_catalog_snapshot_hash,
                    new_catalog_snapshot_hash,
                    applied_policy_ids,
                } => Ok(serde_json::json!({
                    "retrofitted": true,
                    "run_id": result_run_id.to_string(),
                    "previous_catalog_snapshot_hash": previous_catalog_snapshot_hash,
                    "new_catalog_snapshot_hash": new_catalog_snapshot_hash,
                    "applied_policy_ids": applied_policy_ids,
                    "journal_id": commanded.journal_id,
                    "request_id": request_id,
                })),
                _ => Err(anyhow::anyhow!(
                    "Unexpected result from RetrofitCatalogSnapshot"
                )),
            }
        }

        "runs.settle_proposal_gate" => {
            let run_id = parse_run_id(&params)?;
            let proposal_id = req_string(&params, "proposal_id")?;
            let stage_id = req_string(&params, "stage_id")?;
            let capability = req_string(&params, "capability")?;
            let journal_id = req_string(&params, "journal_id")?;
            let authority = req_string(&params, "authority")?;
            let reason = req_string(&params, "reason")?;
            if reason.len() > 4096 {
                anyhow::bail!("'reason' exceeds maximum length of 4096 bytes");
            }
            let source_artifacts =
                parse_bounded_string_array(&params, "source_artifacts", 64, 1024)?;
            let workflow_digest = req_string(&params, "workflow_digest")?;
            let worktree_head = req_string(&params, "worktree_head")?;
            let dirty_or_changed_file_digest = req_string(&params, "dirty_or_changed_file_digest")?;
            let source_generation_ids =
                parse_bounded_string_array(&params, "source_generation_ids", 64, 1024)?;
            let current_fingerprint = req_string(&params, "current_fingerprint")?;
            let timeout_ms = match params.get("timeout_ms") {
                None | Some(serde_json::Value::Null) => None,
                Some(value) => {
                    let timeout = value
                        .as_u64()
                        .ok_or_else(|| anyhow::anyhow!("'timeout_ms' must be an integer"))?;
                    if !(1..=600_000).contains(&timeout) {
                        anyhow::bail!("'timeout_ms' must be between 1 and 600000");
                    }
                    Some(timeout)
                }
            };
            // sec-002: cap receipt_json at 256 KiB
            let receipt_json = params["receipt_json"].as_str().map(str::to_string);
            if let Some(ref r) = receipt_json {
                if r.len() > 262_144 {
                    anyhow::bail!("'receipt_json' exceeds maximum length of 256 KiB");
                }
            }
            let accepted_risks = match params.get("accepted_risks") {
                None | Some(serde_json::Value::Null) => Vec::new(),
                Some(value) => {
                    let raw = serde_json::to_string(value)?;
                    if raw.len() > 262_144 {
                        anyhow::bail!("'accepted_risks' exceeds maximum length of 256 KiB");
                    }
                    let risks: Vec<RiskAcceptanceLineage> =
                        serde_json::from_value(value.clone())
                            .map_err(|error| anyhow::anyhow!("invalid accepted_risks: {error}"))?;
                    if risks.len() > 64 {
                        anyhow::bail!("'accepted_risks' exceeds maximum of 64 entries");
                    }
                    risks
                }
            };
            let has_receipt = receipt_json
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty());
            let action_str = params["action"].as_str();
            // When receipt is present, default to import_receipt.
            // When receipt is absent, action must be specified explicitly.
            let resolved_action = match (action_str, has_receipt) {
                (Some(a), _) => a,
                (None, true) => "import_receipt",
                (None, false) => anyhow::bail!(
                    "action is required when receipt_json is absent; \
                     use action=waive with lineage or provide a governed gate receipt and action=import_receipt"
                ),
            };
            let action = match resolved_action {
                "record_settlement" => anyhow::bail!(
                    "record_settlement is no longer supported; \
                     use import_receipt with a governed gate receipt from ./scripts/test-gate.sh proposal-077"
                ),
                "execute" => ProposalGateSettlementAction::Execute,
                "import_receipt" => ProposalGateSettlementAction::ImportReceipt,
                "waive" => ProposalGateSettlementAction::Waive,
                other => anyhow::bail!("invalid proposal gate settlement action '{other}'"),
            };

            let caller = mcp_caller(&principal, "runs.settle_proposal_gate");
            let commanded = cmd_handler
                .handle(
                    Command::SettleProposalGate(SettleProposalGateCmd {
                        run_id,
                        proposal_id,
                        stage_id,
                        action,
                        // Overridden at engine boundary from CallerContext (BLK-008)
                        principal: String::new(),
                        capability,
                        journal_id,
                        authority,
                        reason,
                        source_artifacts,
                        workflow_digest,
                        worktree_head,
                        dirty_or_changed_file_digest,
                        source_generation_ids,
                        current_fingerprint,
                        timeout_ms,
                        receipt_json,
                        accepted_risks,
                    }),
                    caller,
                )
                .await?;
            match commanded.result {
                engine::command_handler::CommandResult::ProposalGateSettled {
                    run_id,
                    gate_id,
                    journal_id: settled_journal_id,
                    gate_generation_id,
                    readiness_generation_id,
                } => Ok(serde_json::json!({
                    "settled": true,
                    "run_id": run_id.to_string(),
                    "gate_id": gate_id,
                    "journal_id": settled_journal_id,
                    "gate_generation_id": gate_generation_id,
                    "readiness_generation_id": readiness_generation_id,
                })),
                _ => Err(anyhow::anyhow!("Unexpected result from SettleProposalGate")),
            }
        }

        "provider_session.shutdown"
        | "runs.retry"
        | "side_effects.force_reconcile"
        | "provider_session.mark_process_absent" => {
            if let Some(denial) = require_p083_operator(principal, tool_name) {
                return Ok(denial);
            }
            let request_id = req_caller_request_id(&params)?;
            let (cmd, label) = match tool_name {
                "provider_session.shutdown" => {
                    let reason = params["reason"]
                        .as_str()
                        .unwrap_or("operator_requested_provider_session_shutdown")
                        .to_string();
                    validate_p083_reason(&reason, 1024)?;
                    (
                        Command::ShutdownProviderSession(ShutdownProviderSessionCmd {
                            provider_session_id: req_string(&params, "provider_session_id")?,
                            request_id: request_id.clone(),
                            reason,
                        }),
                        "ShutdownProviderSession",
                    )
                }
                "runs.retry" => (
                    Command::RetryRun(RetryRunCmd {
                        run_id: parse_run_id(&params)?,
                        request_id: request_id.clone(),
                    }),
                    "RetryRun",
                ),
                "side_effects.force_reconcile" => (
                    Command::ForceReconcileSideEffect(ForceReconcileSideEffectCmd {
                        effect_id: req_string(&params, "side_effect_id")?,
                        request_id: request_id.clone(),
                        decision_json: req_string(&params, "decision_json")?,
                    }),
                    "ForceReconcileSideEffect",
                ),
                _ => (
                    Command::MarkProviderSessionProcessAbsent(MarkProviderSessionProcessAbsentCmd {
                        provider_session_id: req_string(&params, "provider_session_id")?,
                        cancellation_epoch: params["cancellation_epoch"]
                            .as_i64()
                            .ok_or_else(|| anyhow::anyhow!("Missing or invalid 'cancellation_epoch'"))?,
                        request_id: request_id.clone(),
                    }),
                    "MarkProviderSessionProcessAbsent",
                ),
            };
            let caller = mcp_caller(&principal, tool_name).with_request_id(request_id.clone());
            let commanded = cmd_handler.handle(cmd, caller).await?;
            match commanded.result {
                engine::command_handler::CommandResult::ProviderSessionShutdownRecorded { idempotency_request_id, .. }
                | engine::command_handler::CommandResult::ProviderSessionShutdownHeld { idempotency_request_id, .. }
                | engine::command_handler::CommandResult::RunRetried { idempotency_request_id, .. }
                | engine::command_handler::CommandResult::SideEffectForceReconciled { idempotency_request_id, .. }
                | engine::command_handler::CommandResult::ProviderSessionMarkedAbsent { idempotency_request_id, .. } => {
                    Ok(p083_lifecycle_success(&request_id, &idempotency_request_id))
                }
                _ => Err(anyhow::anyhow!("Unexpected result from {label}")),
            }
        }

        "p083.rollback_execution" | "p083.set_enforcement_mode" => {
            let is_rollback = tool_name == "p083.rollback_execution";
            let denial = if is_rollback {
                validate_p083_rollback_execution_params(&params)
            } else {
                validate_p083_set_enforcement_mode_params(&params)
            };
            if let Some(denial) = denial.or_else(|| require_p083_operator(principal, tool_name)) {
                return Ok(denial);
            }
            let request_id = params["caller_request_id"].as_str().expect("validated").to_string();
            if let Err(err) = validate_caller_request_id(&request_id) {
                return Ok(p083_mcp_denial(
                    P083LifecycleDenialCode::MalformedRequestId,
                    &format!("caller_request_id must be lowercase UUIDv4: {err}"),
                ));
            }
            let (cmd, label) = if is_rollback {
                (
                    Command::P083RollbackExecution(P083RollbackExecutionCmd {
                        request_id: request_id.clone(),
                        target_enforcement_mode: params["target_enforcement_mode"].as_str().expect("validated").to_string(),
                        reason: "operator_requested_p083_rollback".to_string(),
                    }),
                    "P083RollbackExecution",
                )
            } else {
                (
                    Command::P083SetEnforcementMode(P083SetEnforcementModeCmd {
                        request_id: request_id.clone(),
                        target_mode: params["target_mode"].as_str().expect("validated").to_string(),
                        reason: "operator_requested_p083_enforcement_mode_change".to_string(),
                    }),
                    "P083SetEnforcementMode",
                )
            };
            let caller = mcp_caller(&principal, tool_name).with_request_id(request_id.clone());
            let commanded = cmd_handler.handle(cmd, caller).await?;
            match commanded.result {
                engine::command_handler::CommandResult::P083RollbackExecutionScheduled { idempotency_request_id, .. }
                | engine::command_handler::CommandResult::P083EnforcementModeSet { idempotency_request_id, .. } => {
                    Ok(p083_lifecycle_success(&request_id, &idempotency_request_id))
                }
                _ => Err(anyhow::anyhow!("Unexpected result from {label}")),
            }
        }

        _ => Err(anyhow::anyhow!("Unknown tool: {tool_name}")),
    }
}

fn req_caller_request_id(params: &serde_json::Value) -> Result<String> {
    let request_id = req_string(params, "caller_request_id")?;
    validate_caller_request_id(&request_id)?;
    Ok(request_id)
}

fn require_p083_operator(principal: &auth::Principal, tool: &str) -> Option<serde_json::Value> {
    (!matches!(principal.class, auth::PrincipalClass::Operator)).then(|| {
        p083_lifecycle_denial(
            "principal_class_not_allowed",
            &format!("{tool} requires operator principal class"),
            None,
        )
    })
}

#[allow(clippy::too_many_arguments)]
fn p058_resume_response(
    schema_version: &str,
    run_id: RunId,
    escalation_ledger_id: String,
    deadline_window_id: String,
    retry_stage_execution_id: domain::ids::StageExecutionId,
    work_item_id: String,
    tier_id: String,
    backend_profile_id: String,
    provider: String,
    starts_at: chrono::DateTime<chrono::Utc>,
    expires_at: chrono::DateTime<chrono::Utc>,
    replayed: bool,
    journal_id: String,
) -> serde_json::Value {
    serde_json::json!({
        "schema_version": schema_version,
        "status": if replayed { "replayed" } else { "accepted" },
        "run_id": run_id.to_string(),
        "escalation_ledger_id": escalation_ledger_id,
        "deadline_window_id": deadline_window_id,
        "retry_stage_execution_id": retry_stage_execution_id.to_string(),
        "work_item_id": work_item_id,
        "tier_id": tier_id,
        "backend_profile_id": backend_profile_id,
        "provider": provider,
        "starts_at": starts_at.to_rfc3339(),
        "expires_at": expires_at.to_rfc3339(),
        "journal_id": journal_id,
    })
}

fn parse_bounded_string_array(
    params: &serde_json::Value,
    key: &str,
    max_entries: usize,
    max_len: usize,
) -> Result<Vec<String>> {
    let entries: Vec<String> = params[key]
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("Missing '{key}'"))?
        .iter()
        .map(|v| {
            v.as_str()
                .ok_or_else(|| anyhow::anyhow!("{key} entry is not a string"))
                .map(str::to_string)
        })
        .collect::<Result<Vec<_>>>()?;
    if entries.len() > max_entries {
        anyhow::bail!("'{key}' exceeds maximum of {max_entries} entries");
    }
    for s in &entries {
        if s.len() > max_len {
            anyhow::bail!("{key} entry exceeds maximum length of {max_len} bytes");
        }
    }
    Ok(entries)
}

fn parse_run_id(params: &serde_json::Value) -> Result<RunId> {
    req_str(params, "run_id")?.parse().map_err(Into::into)
}

fn parse_main_sync_trigger_reason(value: &str) -> Result<MainSyncTriggerReason> {
    match value {
        "before_initial_implementation" => Ok(MainSyncTriggerReason::BeforeInitialImplementation),
        "before_retry" => Ok(MainSyncTriggerReason::BeforeRetry),
        "before_review" => Ok(MainSyncTriggerReason::BeforeReview),
        "operator_request" => Ok(MainSyncTriggerReason::OperatorRequest),
        "before_final_approval" => Ok(MainSyncTriggerReason::BeforeFinalApproval),
        "startup_repair" => Ok(MainSyncTriggerReason::StartupRepair),
        _ => anyhow::bail!("unknown trigger_reason: {value}"),
    }
}

fn parse_main_sync_mode(value: &str) -> Result<MainSyncMode> {
    match value {
        "off" => Ok(MainSyncMode::Off),
        "dry_run" => Ok(MainSyncMode::DryRun),
        "manual_only" => Ok(MainSyncMode::ManualOnly),
        "automatic" => Ok(MainSyncMode::Automatic),
        _ => anyhow::bail!("unknown main_sync mode: {value}"),
    }
}

fn parse_main_sync_recovery_decision(value: &str) -> Result<MainSyncRecoveryDecision> {
    match value {
        "retry_sync" => Ok(MainSyncRecoveryDecision::RetrySync),
        "mark_recovered" => Ok(MainSyncRecoveryDecision::MarkRecovered),
        "escalate" => Ok(MainSyncRecoveryDecision::Escalate),
        _ => anyhow::bail!("unknown recovery decision: {value}"),
    }
}

async fn attach_implementation_self_assessment_summary(
    pool: &PgPool,
    mut value: serde_json::Value,
    is_operator: bool,
    principal: &auth::Principal,
    list: Option<(&list::Metadata, &tokio::sync::OnceCell<serde_json::Value>)>,
) -> Result<serde_json::Value> {
    let run_id = value
        .get("id")
        .and_then(|id| id.as_str())
        .and_then(|id| id.parse::<RunId>().ok());
    let summary = match run_id {
        Some(run_id) if list.is_none_or(|(row, _)| row.assessment) => {
            artifact_contracts::find_active_implementation_self_assessment_summary(pool, run_id)
                .await?
                .map(|stored| {
                    let mut summary = stored.summary;
                    summary.artifact_path =
                        super::reports::public_artifact_path(&summary.artifact_path);
                    serde_json::to_value(summary)
                })
                .transpose()?
        }
        _ => None,
    };

    // HIGH-002: rollout_contract_readback, code_writer_completion_receipts, and
    // side_effect_readback carry operator-only evidence paths and workflow material.
    // Only fetch and attach these for Operator principals.
    let rollout_contract_readback = if is_operator {
        match run_id {
            Some(run_id) if list.is_none_or(|(row, _)| row.rollout) => {
                Some(crate::server::rollout_contract_readback_json(pool, run_id, "mcp").await?)
            }
            _ => None,
        }
    } else {
        None
    };
    // P087/P088: If the projection already includes implementationCompletion (baked by
    // refresh_run_list_readbacks via rebuild_all_for_run), use it directly and skip all
    // receipt DB queries — the full-fidelity receipts list is available on the single-run
    // detail path. Fall back to live receipt queries only for legacy runs without baked
    // projections so the list path stays to one query per run.
    let projected_implementation_completion = value
        .get("implementationCompletion")
        .filter(|v| !v.is_null())
        .cloned();
    let code_writer_completion_receipts = if is_operator {
        match run_id {
            Some(run_id) => {
                if let Some(projected) = projected_implementation_completion {
                    Some((serde_json::Value::Null, projected))
                } else {
                    let canonical_receipts = if list.is_none_or(|(row, _)| row.receipts) {
                        code_writer_completion_receipts::list_canonical_by_run(pool, run_id).await?
                    } else {
                        Vec::new()
                    };
                    let implementation_completion = serde_json::to_value(
                        domain::code_writer_completion::project_implementation_completion(
                            &canonical_receipts,
                        ),
                    )?;
                    Some((
                        serde_json::to_value(&canonical_receipts)?,
                        implementation_completion,
                    ))
                }
            }
            None => None,
        }
    } else {
        None
    };
    let side_effect_readback = if is_operator {
        match run_id {
            Some(run_id) => {
                build_side_effect_readback(
                    pool,
                    run_id,
                    principal,
                    list.is_none_or(|(row, _)| row.effects),
                )
                .await?
            }
            None => None,
        }
    } else {
        None
    };

    if let Some(object) = value.as_object_mut() {
        object.insert(
            "implementation_self_assessment_summary".to_string(),
            summary.unwrap_or(serde_json::Value::Null),
        );
        if is_operator {
            object.insert(
                "code_writer_completion_receipts".to_string(),
                code_writer_completion_receipts
                    .as_ref()
                    .map(|(receipts, _)| receipts.clone())
                    .unwrap_or(serde_json::Value::Null),
            );
            object.insert(
                "implementationCompletion".to_string(),
                code_writer_completion_receipts
                    .map(|(_, implementation_completion)| implementation_completion)
                    .unwrap_or_else(|| {
                        serde_json::to_value(
                            domain::code_writer_completion::project_implementation_completion(&[]),
                        )
                        .unwrap_or(serde_json::Value::Null)
                    }),
            );
            let mut enriched_rollout = rollout_contract_readback.unwrap_or(serde_json::Value::Null);
            if let Some(run_id) = run_id {
                enrich_rollout_contract_readback_p083(
                    pool,
                    &mut enriched_rollout,
                    run_id,
                    list.map(|(_, migrations)| migrations),
                )
                .await?;
            }
            object.insert("rollout_contract_readback".to_string(), enriched_rollout);
            object.insert(
                "side_effect_readback".to_string(),
                side_effect_readback.unwrap_or(serde_json::Value::Null),
            );
        }
    }

    Ok(value)
}

async fn build_side_effect_readback(
    pool: &PgPool,
    run_id: RunId,
    principal: &auth::Principal,
    has_effects: bool,
) -> Result<Option<serde_json::Value>> {
    let unresolved = if has_effects {
        side_effects::list_unresolved_for_run(pool, &run_id.to_string()).await?
    } else {
        Vec::new()
    };
    if !unresolved.is_empty() && !graphql_server::review_context::side_effects::visible(pool, run_id, principal).await? {
        return Ok(None);
    }
    let items: Vec<serde_json::Value> = unresolved
        .iter()
        .map(|effect| {
            let observed = effect
                .observed_evidence_summary_json
                .as_deref()
                .map(parse_json_or_string);
            let expected = effect
                .expected_evidence_json
                .as_deref()
                .map(parse_json_or_string);
            let report_path = observed
                .as_ref()
                .and_then(|value| value.get("manifest_path"))
                .and_then(|value| value.as_str())
                .map(ToOwned::to_owned);
            serde_json::json!({
                "id": effect.id.to_string(),
                "run_id": effect.run_id.to_string(),
                "stage_execution_id": effect.stage_execution_id.to_string(),
                "agent_execution_id": effect.agent_execution_id.as_ref().map(|id| id.to_string()),
                "effect_kind": effect.effect_kind.to_string(),
                "status": effect.status.to_string(),
                "target_key": effect.target_key,
                "external_write_attempted": effect.external_write_attempted,
                "expected_evidence": expected,
                "observed_evidence_summary": observed,
                "evidence_root": effect.evidence_root.clone(),
                "readback_source": "side_effects_ledger",
                "report_path": report_path,
                "blocked_reason": side_effect_blocked_reason(&effect.status),
                "operator_next_action": side_effect_operator_next_action(&effect.status),
                "recommended_mcp_tool": side_effect_operator_next_action(&effect.status),
                "retry_forbidden": true,
                "last_error_kind": effect.last_error_kind.clone(),
                "updated_at": effect.updated_at.to_rfc3339()
            })
        })
        .collect();

    Ok(Some(serde_json::json!({
        "schema_version": "p078_side_effect_readback_v1",
        "run_id": run_id.to_string(),
        "unresolved_count": items.len(),
        "blocked": !items.is_empty(),
        "readback_source": "side_effects_ledger",
        "effects": items
    })))
}

fn parse_json_or_string(raw: &str) -> serde_json::Value {
    serde_json::from_str(raw).unwrap_or_else(|_| serde_json::Value::String(raw.to_string()))
}

fn side_effect_blocked_reason(status: &domain::side_effect::SideEffectStatus) -> &'static str {
    match status {
        domain::side_effect::SideEffectStatus::Prepared => "prepared_effect_not_executed",
        domain::side_effect::SideEffectStatus::Executing => "executing_effect_not_settled",
        domain::side_effect::SideEffectStatus::ExternallyObserved => {
            "external_write_observed_pending_settlement"
        }
        domain::side_effect::SideEffectStatus::NeedsReconciliation => "effect_needs_reconciliation",
        domain::side_effect::SideEffectStatus::Conflict => "effect_conflict_requires_disposition",
        domain::side_effect::SideEffectStatus::Unrecoverable => {
            "effect_unrecoverable_requires_manual_clear"
        }
        _ => "not_blocking",
    }
}

fn side_effect_operator_next_action(
    status: &domain::side_effect::SideEffectStatus,
) -> &'static str {
    match status {
        domain::side_effect::SideEffectStatus::NeedsReconciliation
        | domain::side_effect::SideEffectStatus::ExternallyObserved => "effects.reconcile",
        domain::side_effect::SideEffectStatus::Conflict => {
            "effects.mark_unrecoverable or effects.clear_after_manual_verification"
        }
        domain::side_effect::SideEffectStatus::Unrecoverable => {
            "effects.clear_after_manual_verification"
        }
        _ => "effects.inspect",
    }
}

/// P083 HARDEN-002 + rollout_readback_api_parity_v1: Enrich the MCP rollout_contract_readback
/// with all required rollout_contract_* prefixed fields and p083_shutdown_queue_rank.
///
/// Adds the full rollout_readback_api_parity_v1 key set by aliasing existing legacy fields
/// with the required rollout_contract_* prefix, plus:
/// - `rollout_contract_rollback_disposition`: wrapped+validated rollback_disposition_v1 object.
/// - `p083_shutdown_queue_rank`: [integer, null] — latest shutdown queue_rank per mcp_schema_queue_rank_rule.
///
/// Mutates the readback JSON in-place; no-op if rollout_contract_readback is null.
pub(crate) async fn enrich_rollout_contract_readback_p083(
    pool: &PgPool,
    readback: &mut serde_json::Value,
    run_id: RunId,
    migrations: Option<&tokio::sync::OnceCell<serde_json::Value>>,
) -> anyhow::Result<()> {
    let Some(obj) = readback.as_object_mut() else {
        return Ok(());
    };

    // Add rollout_contract_* prefixed aliases for rollout_readback_api_parity_v1 compliance.
    // The DB readback emits legacy unprefixed keys (status, enforcement_mode, etc.);
    // the parity contract requires rollout_contract_* keys in all lanes.
    let alias_pairs: &[(&str, &str)] = &[
        ("status", "rollout_contract_status"),
        ("backend_decision", "rollout_contract_decision"),
        ("failure_reasons", "rollout_contract_failure_reasons"),
        ("waiver_state", "rollout_contract_waiver_state"),
        ("waiver_expires_at", "rollout_contract_waiver_expires_at"),
        ("enforcement_mode", "rollout_contract_enforcement_mode"),
        (
            "enforcement_mode_reason",
            "rollout_contract_enforcement_mode_reason",
        ),
        ("hold_conditions", "rollout_contract_hold_conditions"),
        ("source_lane", "rollout_contract_source_lane"),
        ("enabled_state", "rollout_contract_enabled_state"),
        (
            "disabled_reason_code",
            "rollout_contract_disabled_reason_code",
        ),
        ("action_id", "rollout_contract_action_id"),
        ("operator_message", "rollout_contract_operator_message"),
        (
            "projection_integrity",
            "rollout_contract_projection_integrity",
        ),
        (
            "cutover_policy_revision",
            "rollout_contract_cutover_policy_revision",
        ),
        (
            "diagnostic_redaction",
            "rollout_contract_diagnostic_redaction",
        ),
        ("next_steps", "rollout_contract_next_steps"),
    ];
    for (src, dst) in alias_pairs {
        if let Some(v) = obj.get(*src).cloned() {
            obj.insert(dst.to_string(), v);
        }
    }

    // Wrap rollback_disposition → rollout_contract_rollback_disposition with schema_version.
    // Per mcp_schema_rule: the value is a rollback_disposition_v1 data object (schema_version,
    // mode, data_loss_risk, steps). JSON Schema metadata ($schema, additionalProperties) must
    // NOT be embedded in the data value — those belong in the MCP tool's input/output schema.
    // Per output_validation_rule: when no authoritative rollback_disposition exists the field
    // is null — do NOT fabricate a synthetic not_applicable object.
    // Per rollout_readback_api_parity_v1: fail closed on invalid disposition — do not null-coalesce.
    // additionalProperties=false: use wrap_rollback_disposition_for_readback which strictly
    // whitelists only mode, data_loss_risk, steps, and sets schema_version — all extra keys stripped.
    let rollout_contract_rollback_disposition = if let Some(inline) =
        obj.get("rollback_disposition").cloned()
    {
        let wrapped = graphql_server::types::p083::wrap_rollback_disposition_for_readback(&inline);
        graphql_server::types::p083::validate_rollback_disposition_v1(&wrapped).map_err(|e| {
            anyhow::anyhow!(
                "rollout_contract_rollback_disposition validation failed: {}",
                e
            )
        })?;
        wrapped
    } else {
        serde_json::Value::Null
    };
    obj.insert(
        "rollout_contract_rollback_disposition".to_string(),
        rollout_contract_rollback_disposition,
    );

    // p083_shutdown_queue_rank: load the latest queue_rank for unrecovered receipts for this run.
    let queue_rank = serde_json::to_value(
        db::repos::shutdown_receipts::latest_queue_rank(pool, &run_id.to_string()).await?,
    )?;
    obj.insert("p083_shutdown_queue_rank".to_string(), queue_rank);

    // MISSING-009: P083 migration readback parity.
    // Every MCP rollout readback lane must include applied_migrations with logical_id, filename,
    // sha256, dependencies, applied_at, schema_version, state, and verification_query_result.
    let load_migrations = || async {
        let rows = rollout_contract_checks::p083_migration_readback(pool).await?;
        Ok::<_, anyhow::Error>(serde_json::to_value(rows)?)
    };
    let migration_json = match migrations {
        Some(shared) => shared.get_or_try_init(load_migrations).await?.clone(),
        None => load_migrations().await?,
    };
    obj.insert("applied_migrations".to_string(), migration_json);

    // MISSING-004 / post_cancel_late_output_contract_v1.readback_fields: include
    // p083_cancel_late_output_overflow in MCP rollout readback lane per rollout_readback_api_parity_v1.
    // Fields: scope, normalized_run_id, normalized_provider_session_id, cancellation_epoch,
    // overflow_kind, dropped_message_count, dropped_byte_count, quarantine_uri,
    // reservation_release_state, projection_mutation_blocked.
    let overflow_rows = cancel_late_output_overflow_repo::find_by_run_id(pool, &run_id.to_string())
        .await?;
    let overflow_json: Vec<serde_json::Value> = overflow_rows
        .iter()
        .map(|r| {
            serde_json::json!({
                "scope": r.scope,
                "normalized_run_id": r.normalized_run_id,
                "normalized_provider_session_id": r.normalized_provider_session_id,
                "cancellation_epoch": r.cancellation_epoch,
                "overflow_kind": r.overflow_kind,
                "dropped_message_count": r.dropped_message_count,
                "dropped_byte_count": r.dropped_byte_count,
                "quarantine_uri": r.quarantine_uri,
                "reservation_release_state": r.reservation_release_state,
                "projection_mutation_blocked": r.projection_mutation_blocked,
            })
        })
        .collect();
    obj.insert(
        "p083_cancel_late_output_overflow".to_string(),
        serde_json::Value::Array(overflow_json),
    );

    Ok(())
}

/// Load the latest queue_rank from shutdown_interrupted_receipts for any provider session
/// linked to this run. Returns null if no unrecovered queued_no_signal receipts exist.
/// P077 BLK-004: Attach closeout_readiness_summary to a run JSON value.
///
/// Routes through CloseoutReadinessSummaryAccessor (R14 §architecture.single_accessor)
/// so GraphQL, MCP runs.get/list, and exported projections all share one typed shape.
async fn attach_closeout_readiness_summary(
    pool: &PgPool,
    mut value: serde_json::Value,
) -> Result<serde_json::Value> {
    let run_id = value
        .get("id")
        .and_then(|id| id.as_str())
        .and_then(|id| id.parse::<RunId>().ok());

    let summary_value = match run_id {
        Some(run_id) => {
            let run_id_str = run_id.to_string();
            match closeout::load_closeout_readiness_summary(pool, &run_id_str).await? {
                Some(summary) => serde_json::to_value(&summary)?,
                None => serde_json::Value::Null,
            }
        }
        None => serde_json::Value::Null,
    };

    if let Some(object) = value.as_object_mut() {
        object.insert(
            "closeout_readiness_summary".to_string(),
            summary_value.clone(),
        );
        object.insert(
            "implementation_closeout_readiness_summary".to_string(),
            summary_value,
        );
    }

    Ok(value)
}

/// P058 SEC-003: Per-array row caps to prevent unbounded MCP readback expansion.
const ESCALATION_MAX_LEDGERS: usize = 50;
const ESCALATION_MAX_EVENTS_PER_LEDGER: usize = 200;
const ESCALATION_MAX_EXEC_METAS_PER_LEDGER: usize = 100;

/// P058 Phase 1: Build escalation_readback JSON for a run.
/// Returns the same frozen escalation fields as the GraphQL runEscalationReadback query.
/// Parity rules (must match graphql-server/src/types/escalation.rs::run_escalation_readback):
///   - has_active_escalation: true only when trigger_raw IS NOT NULL or status != 'active' (BLOCK-2)
///   - paused_chain_count / dominant_pause_reason_raw: include both "paused" and "exhausted" status
/// Row caps: max 50 ledgers, 200 events/ledger, 100 exec metas/ledger; truncated arrays include
/// a `*_truncated: true` marker and `*_total` count.
/// Authorization: call only for Operator principals; use build_escalation_readback_summary_json
/// for Agent/Observer principals.
pub async fn build_escalation_readback_json(
    pool: &PgPool,
    run_id: RunId,
) -> Result<serde_json::Value> {
    // Fetch the capped page of ledgers plus aggregate totals from separate COUNT queries
    // so that chains_total / paused_chain_count are accurate even when >ESCALATION_MAX_LEDGERS
    // rows exist (SEC-P058-004, SEC-P058-005).
    let all_ledgers = escalation_repo::find_ledgers_by_run(pool, run_id).await?;
    let chains_total = escalation_repo::count_ledgers_by_run(pool, run_id).await?;
    let paused_count = escalation_repo::count_paused_ledgers_by_run(pool, run_id).await?;
    // BLOCK-2: use triggered count (trigger_raw IS NOT NULL OR status != 'active') rather than
    // chains_total to avoid false has_active_escalation for claim-start ledgers.
    let triggered_count = escalation_repo::count_triggered_ledgers_by_run(pool, run_id).await?;
    let dominant_pause_reason =
        escalation_repo::dominant_pause_reason_for_run(pool, run_id).await?;

    let ledger_page_len = all_ledgers.len();
    let ledgers_truncated =
        ledger_page_len >= ESCALATION_MAX_LEDGERS && chains_total > ESCALATION_MAX_LEDGERS as i64;
    let ledgers = &all_ledgers[..ledger_page_len.min(ESCALATION_MAX_LEDGERS)];
    let has_active = triggered_count > 0;

    let mut chains: Vec<serde_json::Value> = Vec::with_capacity(ledgers.len());
    for ledger in ledgers {
        let all_events = escalation_repo::find_events_by_ledger(pool, &ledger.id).await?;
        let all_exec_metas =
            escalation_repo::find_execution_metadata_by_ledger(pool, &ledger.id).await?;

        // Use separate COUNT queries so totals are accurate even when fetch is capped.
        let event_total = escalation_repo::count_events_by_ledger(pool, &ledger.id).await?;
        let meta_total = escalation_repo::count_metas_by_ledger(pool, &ledger.id).await?;
        let events_truncated = all_events.len() >= ESCALATION_MAX_EVENTS_PER_LEDGER
            && event_total > ESCALATION_MAX_EVENTS_PER_LEDGER as i64;
        let metas_truncated = all_exec_metas.len() >= ESCALATION_MAX_EXEC_METAS_PER_LEDGER
            && meta_total > ESCALATION_MAX_EXEC_METAS_PER_LEDGER as i64;
        let runtime_readback =
            escalation_repo::runtime_readback_from_events(ledger, &all_events, events_truncated);

        let event_values: Vec<serde_json::Value> = all_events
            .iter()
            .take(ESCALATION_MAX_EVENTS_PER_LEDGER)
            .map(|ev| {
                serde_json::json!({
                    "id": ev.id,
                    "escalation_ledger_id": ev.escalation_ledger_id,
                    "event_kind_raw": ev.event_kind_raw,
                    "tier_id": ev.tier_id,
                    "tier_kind_raw": ev.tier_kind_raw,
                    "trigger_raw": ev.trigger_raw,
                    "pause_reason_raw": ev.pause_reason_raw,
                    "payload_json": ev.payload_json,
                    "redaction_version": ev.redaction_version,
                    "created_at": ev.created_at.to_rfc3339(),
                })
            })
            .collect();
        let meta_values: Vec<serde_json::Value> = all_exec_metas
            .iter()
            .take(ESCALATION_MAX_EXEC_METAS_PER_LEDGER)
            .map(|em| {
                serde_json::json!({
                    "agent_execution_id": em.agent_execution_id.to_string(),
                    "escalation_ledger_id": em.escalation_ledger_id,
                    "tier_id": em.tier_id,
                    "tier_kind_raw": em.tier_kind_raw,
                    "tier_attempt_index": em.tier_attempt_index,
                    "trigger_raw": em.trigger_raw,
                    "digest_version": em.digest_version,
                    "capacity_probe_counter": em.capacity_probe_counter,
                    "created_at": em.created_at.to_rfc3339(),
                    "updated_at": em.updated_at.to_rfc3339(),
                    // Phase 1b+: shadow columns read from agent_execution_runtime_facts via LEFT JOIN.
                    "would_select_tier_id": em.would_select_tier_id,
                    "would_select_trigger_raw": em.would_select_trigger_raw,
                    "would_select_decision_json": em.would_select_decision_json,
                    "digest_inputs": escalation_repo::digest_inputs_for_meta_from_events(
                        &all_events,
                        &em.tier_id,
                        em.trigger_raw.as_deref(),
                    ),
                })
            })
            .collect();
        chains.push(serde_json::json!({
            "id": ledger.id,
            "run_id": ledger.run_id.to_string(),
            "stage_id": ledger.stage_id,
            "agent_id": ledger.agent_id,
            "policy_id": ledger.policy_id,
            "policy_hash": ledger.policy_hash,
            "status_raw": ledger.status_raw,
            "current_tier_id": ledger.current_tier_id,
            "current_tier_kind_raw": ledger.current_tier_kind_raw,
            "chain_attempt_index": ledger.chain_attempt_index,
            "trigger_raw": ledger.trigger_raw,
            "pause_reason_raw": ledger.pause_reason_raw,
            "operator_action_hint": ledger.operator_action_hint,
            "runbook_anchor": ledger.runbook_anchor,
            "created_at": ledger.created_at.to_rfc3339(),
            "updated_at": ledger.updated_at.to_rfc3339(),
            "waiting_retry_after_until": runtime_readback.waiting_retry_after_until,
            "trace_unavailable_reason_raw": runtime_readback.trace_unavailable_reason_raw,
            "escalation_trace_json_redacted": runtime_readback.escalation_trace_json_redacted,
            "policy_drift_state": runtime_readback.policy_drift_state,
            "external_acknowledgement_ref": runtime_readback.external_acknowledgement_ref,
            "feature_flag_state": runtime_readback.feature_flag_state,
            "events": event_values,
            "events_truncated": events_truncated,
            "events_total": event_total,
            "execution_metas": meta_values,
            "execution_metas_truncated": metas_truncated,
            "execution_metas_total": meta_total,
        }));
    }
    Ok(serde_json::json!({
        "run_id": run_id.to_string(),
        "chains": chains,
        "chains_truncated": ledgers_truncated,
        "chains_total": chains_total,
        "paused_chain_count": paused_count,
        "has_active_escalation": has_active,
        "dominant_pause_reason_raw": dominant_pause_reason,
    }))
}

/// P058 Phase 1: Build escalation_readback summary JSON for non-Operator principals.
/// Returns aggregate fields only — no chain detail, events, execution metadata, or operator hints.
/// Agent/Observer principals see paused_chain_count and has_active_escalation only.
/// SEC-004: dominant_pause_reason_raw is intentionally excluded — it leaks summary operator
/// hint intent to non-Operator principals contrary to the authz contract.
pub async fn build_escalation_readback_summary_json(
    pool: &PgPool,
    run_id: RunId,
) -> Result<serde_json::Value> {
    // Use unbounded aggregate COUNT queries so paused_chain_count is accurate
    // even when the run has more than ESCALATION_MAX_LEDGERS chains.
    // BLOCK-2: use triggered count (not chains_total) to avoid false has_active_escalation.
    let triggered_count = escalation_repo::count_triggered_ledgers_by_run(pool, run_id).await?;
    let paused_count = escalation_repo::count_paused_ledgers_by_run(pool, run_id).await?;
    let has_active = triggered_count > 0;
    Ok(serde_json::json!({
        "run_id": run_id.to_string(),
        "paused_chain_count": paused_count,
        "has_active_escalation": has_active,
        "chains_redacted": true,
    }))
}

/// SEC-P083-MED-001: Validate a P083 operator-supplied reason field before persistence.
/// Reasons are stored verbatim in p083_enforcement_mode_state.mode_reason and
/// p083_rollback_audit.reason. Reject oversized inputs (DB-bloat / OOM risk) and control
/// characters (log injection / credential-pattern risk). Returns a bounded, printable string.
///
/// `max_bytes` should match the maxLength declared in the MCP tool input_schema.
fn validate_p083_reason(reason: &str, max_bytes: usize) -> anyhow::Result<()> {
    if reason.len() > max_bytes {
        anyhow::bail!(
            "reason exceeds maximum length of {} bytes (got {})",
            max_bytes,
            reason.len()
        );
    }
    // Reject C0/C1 control characters (except common whitespace: space, \t, \n, \r).
    for (i, ch) in reason.char_indices() {
        if ch.is_control() && !matches!(ch, ' ' | '\t' | '\n' | '\r') {
            anyhow::bail!(
                "reason contains a disallowed control character at byte offset {i} (U+{:04X})",
                ch as u32
            );
        }
    }
    Ok(())
}

fn p083_mcp_denial(code: P083LifecycleDenialCode, message: &str) -> serde_json::Value {
    p083_lifecycle_denial(code.as_str(), message, None)
}

fn p083_unknown_property_denial(
    obj: &serde_json::Map<String, serde_json::Value>,
    allowed: &[&str],
) -> Option<serde_json::Value> {
    let mut unknown: Vec<&str> = obj
        .keys()
        .map(String::as_str)
        .filter(|key| !allowed.contains(key))
        .collect();
    unknown.sort_unstable();
    unknown.first().map(|key| {
        p083_mcp_denial(
            P083LifecycleDenialCode::AdditionalPropertiesRejected,
            &format!("additional property rejected: {key}"),
        )
    })
}

fn validate_p083_mode_params(
    params: &serde_json::Value,
    mode_field: &str,
    allowed_modes: &[&str],
    missing_code: P083LifecycleDenialCode,
    invalid_code: P083LifecycleDenialCode,
    invalid_msg: &str,
) -> Option<serde_json::Value> {
    let Some(obj) = params.as_object() else {
        return Some(p083_mcp_denial(
            P083LifecycleDenialCode::SchemaInvalid,
            "request arguments must be a JSON object",
        ));
    };
    if let Some(denial) = p083_unknown_property_denial(obj, &[mode_field, "caller_request_id"]) {
        return Some(denial);
    }
    if obj
        .get("caller_request_id")
        .and_then(|v| v.as_str())
        .is_none()
    {
        return Some(p083_mcp_denial(
            P083LifecycleDenialCode::MissingCallerRequestId,
            "caller_request_id is required",
        ));
    }
    match obj.get(mode_field).and_then(|v| v.as_str()) {
        Some(m) if allowed_modes.contains(&m) => None,
        Some(_) => Some(p083_mcp_denial(invalid_code, invalid_msg)),
        None => Some(p083_mcp_denial(
            missing_code,
            &format!("{mode_field} is required"),
        )),
    }
}

fn validate_p083_rollback_execution_params(
    params: &serde_json::Value,
) -> Option<serde_json::Value> {
    validate_p083_mode_params(
        params,
        "target_enforcement_mode",
        &["permissive", "disabled"],
        P083LifecycleDenialCode::RollbackTargetRequired,
        P083LifecycleDenialCode::RollbackTargetInvalid,
        "target_enforcement_mode must be 'permissive' or 'disabled'",
    )
}

fn validate_p083_set_enforcement_mode_params(
    params: &serde_json::Value,
) -> Option<serde_json::Value> {
    validate_p083_mode_params(
        params,
        "target_mode",
        &["disabled", "permissive", "enforce"],
        P083LifecycleDenialCode::LifecycleStateInvalid,
        P083LifecycleDenialCode::LifecycleStateInvalid,
        "target_mode must be 'disabled', 'permissive', or 'enforce'",
    )
}

/// SEC-001: Validate that a caller-supplied filesystem path does not contain path traversal
/// sequences, null bytes, or Windows-style separators that could escape the intended root.
/// This is a defense-in-depth check; canonicalization and server-side authorization are the
/// primary controls, but we reject suspicious inputs before any `std::fs` call.
fn validate_run_start_path(field: &str, path: &str) -> anyhow::Result<()> {
    if path.contains('\0') {
        anyhow::bail!("runs.start: field '{field}' contains a null byte");
    }
    // Reject Windows-style separators (the daemon runs on macOS/Linux only).
    if path.contains('\\') {
        anyhow::bail!("runs.start: field '{field}' contains a backslash separator");
    }
    // Reject traversal components regardless of surrounding context.
    for component in path.split('/') {
        if component == ".." {
            anyhow::bail!("runs.start: field '{field}' contains a path traversal component '..'");
        }
    }
    // Reject scheme-like prefixes that could be used to confuse path resolution.
    if path.contains("://") {
        anyhow::bail!("runs.start: field '{field}' contains a URI scheme separator");
    }
    Ok(())
}

fn canonicalize_run_start_paths(
    workspace_root: &str,
    artifact_root: &str,
    workflow_yaml_path: &str,
    agent_catalog_yaml_path: &str,
) -> anyhow::Result<(String, String, String, String)> {
    canonicalize_run_start_paths_with_resource_root(
        workspace_root,
        artifact_root,
        workflow_yaml_path,
        agent_catalog_yaml_path,
        packaged_resource_root_from_current_exe(),
    )
}

fn canonicalize_run_start_paths_with_resource_root(
    workspace_root: &str,
    artifact_root: &str,
    workflow_yaml_path: &str,
    agent_catalog_yaml_path: &str,
    packaged_resource_root: Option<PathBuf>,
) -> anyhow::Result<(String, String, String, String)> {
    for (field, path) in [
        ("workspace_root", workspace_root),
        ("artifact_root", artifact_root),
        ("workflow_yaml_path", workflow_yaml_path),
        ("agent_catalog_yaml_path", agent_catalog_yaml_path),
    ] {
        validate_run_start_path(field, path)?;
    }

    let workspace_path = Path::new(workspace_root);
    // MEDIUM-001: fail-closed when workspace_root does not exist. Returning uncanonicalized
    // paths would skip the descendant containment check and allow arbitrary daemon-readable
    // YAML paths to pass through to the compiler under an Operator token.
    if !workspace_path.exists() {
        anyhow::bail!(
            "runs.start: workspace_root '{}' does not exist; create the directory before starting a run",
            workspace_root
        );
    }
    let canonical_workspace = std::fs::canonicalize(workspace_path)
        .with_context(|| format!("runs.start: canonicalize workspace_root '{workspace_root}'"))?;
    let res_root = packaged_resource_root.as_deref();
    let artifact = canonicalize_run_start_child_path("artifact_root", artifact_root, &canonical_workspace, None, true)?;
    let workflow = canonicalize_run_start_child_path("workflow_yaml_path", workflow_yaml_path, &canonical_workspace, res_root, false)?;
    let catalog = canonicalize_run_start_child_path("agent_catalog_yaml_path", agent_catalog_yaml_path, &canonical_workspace, res_root, false)?;
    Ok((
        canonical_workspace.to_string_lossy().to_string(),
        artifact.to_string_lossy().to_string(),
        workflow.to_string_lossy().to_string(),
        catalog.to_string_lossy().to_string(),
    ))
}

fn packaged_resource_root_from_current_exe() -> Option<PathBuf> {
    let mode = std::env::var("MODE").ok()?;
    if mode != "packaged-app" && mode != "packaged-helper" {
        return None;
    }
    let exe = std::env::current_exe().ok()?;
    let resources = exe.parent()?.parent()?.join("Resources");
    resources.exists().then(|| {
        std::fs::canonicalize(&resources).unwrap_or_else(|_| normalize_path_components(&resources))
    })
}

fn canonicalize_run_start_child_path(
    field: &str,
    raw: &str,
    canonical_workspace: &Path,
    packaged_resource_root: Option<&Path>,
    allow_missing_leaf: bool,
) -> anyhow::Result<PathBuf> {
    let path = Path::new(raw);
    let canonical = if path.exists() {
        std::fs::canonicalize(path)
            .with_context(|| format!("runs.start: canonicalize field '{field}'"))?
    } else if allow_missing_leaf {
        let parent = path
            .parent()
            .ok_or_else(|| anyhow::anyhow!("runs.start: field '{field}' has no parent"))?;
        let leaf = path
            .file_name()
            .ok_or_else(|| anyhow::anyhow!("runs.start: field '{field}' has no leaf"))?;
        if !parent.exists() {
            anyhow::bail!("runs.start: field '{field}' parent does not exist");
        }
        std::fs::canonicalize(parent)
            .with_context(|| format!("runs.start: canonicalize parent for field '{field}'"))?
            .join(leaf)
    } else {
        anyhow::bail!("runs.start: field '{field}' does not exist");
    };

    let is_packaged_resource =
        packaged_resource_root.is_some_and(|resource_root| canonical.starts_with(resource_root));
    if !canonical.starts_with(canonical_workspace) && !is_packaged_resource {
        anyhow::bail!("runs.start: field '{field}' escapes canonical workspace_root");
    }
    Ok(canonical)
}

fn normalize_path_components(path: &Path) -> PathBuf {
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                normalized.pop();
            }
            other => normalized.push(other.as_os_str()),
        }
    }
    normalized
}

/// SEC HIGH-001: Remove operator-only run snapshot fields for non-Operator MCP principals.
/// These fields carry frozen escalation policies, workflow snapshots, and local filesystem paths
/// that Agent/Observer principals must not be able to recover. Call immediately after serializing
/// a full domain Run — before any caller-facing return — in both runs.get and run:// paths.
pub fn redact_run_snapshot_fields(value: &mut serde_json::Value, is_operator: bool) {
    if is_operator {
        return;
    }
    const OPERATOR_ONLY_FIELDS: &[&str] = &[
        "catalog_snapshot_json",
        "workflow_snapshot_json",
        "delivery_configuration_json",
        "delivery_preflight_json",
        "drift_details_json",
        "chainworks_meta_root",
        "workflow_yaml_path",
        "agent_catalog_yaml_path",
        "worktree_root",
        "base_branch",
        "base_revision",
        "target_branch",
        "workflow_snapshot_hash",
        "catalog_snapshot_hash",
        "review_routing_json",
        "cancellation_settlement_log",
        // HIGH-001: local filesystem paths must not be exposed to Agent/Observer principals.
        "workspace_root",
        "artifact_root",
    ];
    if let Some(obj) = value.as_object_mut() {
        for field in OPERATOR_ONLY_FIELDS {
            obj.remove(*field);
        }
    }
}

/// SEC-003 / HIGH-001: Remove local filesystem path fields and operator-grade completion
/// projection fields from a serialized RunProjectionRow for non-Operator MCP principals.
/// Called on every row returned by runs.list and chainworks://runs.
///
/// The completion/closeout fields carry runtime tool paths, failure envelopes,
/// prompt/artifact paths, and evidence paths that must not be visible to Agent or
/// Observer principals.
pub fn redact_run_projection_paths(value: &mut serde_json::Value, is_operator: bool) {
    if is_operator {
        return;
    }
    const REDACTED_FIELDS: &[&str] = &[
        // Filesystem paths
        "workspace_root",
        "artifact_root",
        "chainworks_meta_root",
        // HIGH-001: operator-grade completion/closeout projection nested objects contain
        // runtime tool paths, failure envelopes, artifact paths, and evidence paths.
        "implementationCompletion",
        "closeout_readiness_summary",
        "implementation_closeout_readiness_summary",
    ];
    if let Some(obj) = value.as_object_mut() {
        for field in REDACTED_FIELDS {
            obj.remove(*field);
        }
    }
}

/// Attach escalation_readback to a run JSON value.
/// Extracts run_id from the value's "id" field; returns empty readback when absent or unparseable.
/// Operator principals receive full chain detail; Agent/Observer receive aggregate summary only.
async fn attach_escalation_readback(
    pool: &PgPool,
    mut value: serde_json::Value,
    principal: &auth::Principal,
) -> Result<serde_json::Value> {
    let is_operator = matches!(principal.class, auth::PrincipalClass::Operator);
    let run_id = value
        .get("id")
        .and_then(|id| id.as_str())
        .and_then(|id| id.parse::<RunId>().ok());

    let readback = match (run_id, is_operator) {
        (Some(run_id), true) => build_escalation_readback_json(pool, run_id).await?,
        (Some(run_id), false) => build_escalation_readback_summary_json(pool, run_id).await?,
        // SEC-L-001: route by principal class so Agent/Observer always receive the summary
        // shape (chains_redacted=true) even when run_id is absent or unparseable.
        (None, true) => serde_json::json!({
            "chains": [],
            "paused_chain_count": 0,
            "has_active_escalation": false,
        }),
        (None, false) => serde_json::json!({
            "paused_chain_count": 0,
            "has_active_escalation": false,
            "chains_redacted": true,
        }),
    };

    if let Some(obj) = value.as_object_mut() {
        obj.insert("escalation_readback".to_string(), readback);
    }
    Ok(value)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_fixtures::artifact_readback::{
        persist_blocked_implementation_summary, persist_rollout_contract_readback, RolloutFixture,
    };
    use crate::test_fixtures::pool::test_pool;
    use crate::test_fixtures::run::make_idea;

    use chrono::Utc;
    use db::repos::{artifact_contracts, artifacts, ideas, rollout_contract_checks, runs};
    use domain::artifact::{Artifact, ArtifactFormat};
    use domain::artifact_contracts::{
        parse_implementation_self_assessment_v2, ContractParseContext,
        IMPLEMENTATION_SELF_ASSESSMENT_ARTIFACT_PATH,
        IMPLEMENTATION_SELF_ASSESSMENT_V2_CONTRACT_ID,
    };
    use domain::ids::{ArtifactId, IdeaId, RunId};
    use domain::run::{Run, RunStatus};
    use engine::event_bus;
    use engine::work_queue::WorkQueue;

    fn make_run(id: RunId, idea_id: IdeaId) -> Run {
        Run {
            id,
            status: RunStatus::Ready,
            artifact_root: "/tmp/art".into(),
            delivery_configuration_json: Some(
                "{\"repo_identifier\":\"repo-3\",\"repo_root\":\"/repo-3\",\"base_branch\":\"main\",\"worktree_base_path\":\"/tmp/worktrees\",\"target_branch\":\"cw/release\"}"
                    .into(),
            ),
            delivery_preflight_json: Some(r#"{"passed":true,"checks":[{"id":"repo_root_exists","passed":true}]}"#.into()),
            ..crate::test_records::test_run(idea_id)
        }
    }

    fn canonical_repo_path(rel: &str) -> String {
        let raw = format!("{}/../../../{rel}", env!("CARGO_MANIFEST_DIR"));
        std::fs::canonicalize(&raw)
            .unwrap_or_else(|_| std::path::PathBuf::from(&raw))
            .to_string_lossy()
            .to_string()
    }

    fn make_command_handler(pool: sqlx::PgPool) -> CommandHandler {
        CommandHandler::new(pool.clone(), event_bus::new_bus(64), WorkQueue::new(pool))
    }

    fn test_principal() -> auth::Principal {
        auth::Principal::new("test-operator", auth::PrincipalClass::Operator)
    }

    async fn seed_idea_and_run(pool: &PgPool) -> Run {
        let idea_id = IdeaId::new();
        ideas::insert(pool, &make_idea(idea_id)).await.unwrap();
        let run = make_run(RunId::new(), idea_id);
        runs::insert(pool, &run).await.unwrap();
        run
    }

    async fn exec_as(
        pool: &PgPool,
        tool: &str,
        params: serde_json::Value,
        principal: &auth::Principal,
    ) -> serde_json::Value {
        execute(tool, params, pool, &make_command_handler(pool.clone()), principal)
            .await
            .unwrap()
    }

    async fn exec_op(pool: &PgPool, tool: &str, params: serde_json::Value) -> serde_json::Value {
        exec_as(pool, tool, params, &test_principal()).await
    }

    async fn exec_get(pool: &PgPool, run_id: RunId) -> serde_json::Value {
        exec_op(pool, "runs.get", serde_json::json!({ "run_id": run_id.to_string() })).await
    }

    async fn exec_list(pool: &PgPool) -> serde_json::Value {
        exec_op(pool, "runs.list", serde_json::json!({})).await
    }

    async fn insert_ledger(pool: &PgPool, ledger: &domain::escalation::EscalationLedger) {
        db::repos::escalation::insert_ledger(pool, ledger).await.unwrap();
    }

    async fn command_journal_count(pool: &PgPool) -> i64 {
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM command_journal")
            .fetch_one(pool)
            .await
            .expect("count command_journal")
    }

    async fn assert_p083_denied(tool: &str, params: serde_json::Value, expected_code: &str) {
        let pool = test_pool().await;
        let result = exec_op(&pool, tool, params).await;
        assert_eq!(result["status"], "denied");
        assert_eq!(result["denial"]["code"], expected_code);
        assert_eq!(command_journal_count(&pool).await, 0);
    }

    #[tokio::test]
    #[ignore = "requires an isolated PostgreSQL execution store"]
    async fn operator_response_reads_committed_transport_without_local_readers() -> anyhow::Result<()> {
        let root = tempfile::tempdir()?;
        let pool = crate::pg_fixture::open(&format!(
            "{}",
            root.path().join("operator.sqlite").display()
        ))
        .await?;
        let writer = std::sync::Arc::new(db::writer::DbWriter::new(pool.clone()));
        db::writer::register_shared_writer(&pool, writer.clone()).await?;
        let idea_id = IdeaId::new();
        ideas::insert(&pool, &make_idea(idea_id)).await?;
        let mut run = make_run(RunId::new(), idea_id);
        let body = r#"{"workflow":{"execution":{"artifact_transport":"versioned_api"}}}"#;
        run.workflow_snapshot_hash = Some(db::evidence_spool::sha256_hex(body.as_bytes()));
        run.workflow_snapshot_json = Some(body.into());
        runs::insert(&pool, &run).await?;
        let pg = crate::pg_fixture::server().await?;
        db::review_storage::verify_backend(&pg).await?;
        crate::pg_fixture::require_owner(&pool, pg.clone()).await?;
        let operator = test_principal();
        let response = || {
            super::attach_implementation_self_assessment_summary(
                &pool,
                serde_json::to_value(&run).unwrap(),
                true,
                &operator,
                None,
            )
        };
        let mut held = Vec::new();
        for _ in 0..pool.options().get_max_connections() {
            held.push(pool.acquire().await?);
        }
        let value = tokio::time::timeout(std::time::Duration::from_secs(5), response()).await??;
        let rollout = &value["rollout_contract_readback"];
        assert_eq!(rollout["artifact_transport"], "versioned_api");
        assert_eq!(rollout["p117_full_cutover_status"], "hold");
        assert!(rollout["p083_shutdown_queue_rank"].is_null());
        let migrations = rollout["applied_migrations"].as_array().unwrap();
        // Logical migration_plan_v1 identities survive the PostgreSQL cutover.
        // Keep the original digests independent of the installed ledger and
        // descriptor constants. The deployment has no archived DDL to open.
        let definitions = [
            ("087_p083_001_artifact_lineage_report_kind.sql", "3ccb22b756dcd9dad5d651f2cb0c0ce4b6d50e6baf2fcd160dc28ede7eb41994"),
            ("088_p083_002_command_idempotency_generations.sql", "4ec5aff57d1abe698393c2b05636022b7830545bdc8b686eb2142a49bd182581"),
            ("089_p083_003_shutdown_receipts_and_signals.sql", "5f17e34f887dbc1236d9e38ffda292e32040a693fda44619fc74410e5d9ec22c"),
            ("090_p083_004_cancel_late_output_overflow.sql", "7813d51d4a9ec8e93d1840e6618a91bf888abd461caa26a3d68c7e29d4e0a2f3"),
            ("091_p083_005_enforcement_and_rollback.sql", "b4bf841234167746e553f460dfca9f3d43706a7fa206a2514900dd30a18f0707"),
            ("092_p083_006_durable_monotonic_clock.sql", "cbde9e6662cfe55cbda5cd13b120bf6029eafbbed2eee4d6d3fa3a9c2e44e46a"),
            ("093_p083_007_provider_cancellation_intent_and_process_fate.sql", "85f89614adfe72cd251ae30faa53a07938e342d8667094ec7569606955702900"),
            ("094_p083_008_signal_dispatching_state.sql", "749d02ae23713f4a6e0a31ef9a2516d6ae0cf5d3d7db5a93089a5de48ece5356"),
        ];
        assert_eq!(migrations.len(), definitions.len());
        for (migration, (name, digest)) in migrations.iter().zip(definitions) {
            assert_eq!(migration["filename"], format!("control-plane/crates/db/migrations/{name}"));
            assert_eq!(migration["logical_id"], name[4..].trim_end_matches(".sql"));
            assert_eq!(migration["sha256"], digest);
            assert_eq!(migration["schema_version"], "migration_plan_v1");
            assert!(migration["applied_at"].as_str().is_some_and(|s| !s.is_empty()));
            assert_eq!(migration["state"], "applied");
            assert_eq!(migration["verification_query_result"], "zero_rows");
        }
        let authority = db::review_storage::backend_for(&pool).await?.expect("fixture owner");
        authority.close().await;
        pg.close().await;
        assert!(tokio::time::timeout(std::time::Duration::from_secs(5), response()).await?.is_err());
        drop(held);
        writer.shutdown().await;
        pool.close().await;
        Ok(())
    }

    #[tokio::test]
    async fn p083_mcp_rollback_rejects_unknown_property_before_command_journal() {
        assert_p083_denied(
            "p083.rollback_execution",
            serde_json::json!({
                "target_enforcement_mode": "disabled",
                "caller_request_id": "11111111-1111-4111-8111-111111111111",
                "unexpected": true
            }),
            "additional_properties_rejected",
        )
        .await;
    }

    #[tokio::test]
    async fn p083_mcp_rollback_rejects_invalid_target_before_command_journal() {
        assert_p083_denied(
            "p083.rollback_execution",
            serde_json::json!({
                "target_enforcement_mode": "enforce",
                "caller_request_id": "22222222-2222-4222-8222-222222222222"
            }),
            "rollback_target_invalid",
        )
        .await;
    }

    #[tokio::test]
    async fn p083_mcp_set_enforcement_rejects_unknown_property_before_command_journal() {
        assert_p083_denied(
            "p083.set_enforcement_mode",
            serde_json::json!({
                "target_mode": "permissive",
                "caller_request_id": "33333333-3333-4333-8333-333333333333",
                "extra": "ignored-before-fix"
            }),
            "additional_properties_rejected",
        )
        .await;
    }

    #[test]
    fn resume_escalation_chain_schema_exposes_optional_operator_instruction() {
        let schema = tool_specs()
            .into_iter()
            .find(|t| t.name == "runs.resume_escalation_chain")
            .expect("runs.resume_escalation_chain tool spec")
            .input_schema;
        assert_eq!(
            schema["properties"]["operator_instruction"]["type"],
            "string"
        );
        assert_eq!(
            schema["properties"]["operator_instruction"]["maxLength"],
            2000
        );
        assert_eq!(
            schema["required"]
                .as_array()
                .map(|f| f.iter().any(|x| x == "operator_instruction")),
            Some(false)
        );
    }

    #[tokio::test]
    async fn runs_start_persists_delivery_configuration_json() {
        let start_schema = tool_specs()
            .into_iter()
            .find(|t| t.name == "runs.start")
            .expect("runs.start tool spec")
            .input_schema;
        assert_eq!(
            start_schema["properties"]["review_routing_json"]["type"],
            "string"
        );
        assert_eq!(
            start_schema["required"]
                .as_array()
                .map(|a| a.iter().any(|v| v == "idempotency_key")),
            Some(true)
        );

        let pool = test_pool().await;
        let idea_id = IdeaId::new();
        ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
        let repo = tempfile::tempdir().unwrap();
        for args in [
            vec!["init", "--initial-branch", "main"],
            vec![
                "-c",
                "user.name=Chainworks Test",
                "-c",
                "user.email=chainworks-test@example.invalid",
                "commit",
                "--allow-empty",
                "-m",
                "initial",
            ],
        ] {
            std::process::Command::new("git")
                .args(args)
                .current_dir(repo.path())
                .output()
                .unwrap();
        }
        let worktrees = tempfile::tempdir().unwrap();
        let delivery_json = format!(
            r#"{{"repo_identifier":"repo-1","repo_root":"{}","base_branch":"main","worktree_base_path":"{}","target_branch":"cw/release","release_target_id":"app-store","release_mode":"sandbox"}}"#,
            repo.path().display(),
            worktrees.path().display()
        );
        let workspace_root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../..")
            .canonicalize()
            .unwrap();
        let result = exec_op(
            &pool,
            "runs.start",
            serde_json::json!({
                "idea_id": idea_id.to_string(),
                "workflow_id": "wf-start",
                "workflow_title": "Start Run",
                "workspace_root": workspace_root.to_string_lossy(),
                "artifact_root": workspace_root.join(".test_chainworks_artifacts_tmp").to_string_lossy(),
                "workflow_yaml_path": canonical_repo_path("examples/workflows/workflow.yaml"),
                "agent_catalog_yaml_path": canonical_repo_path("examples/agents/agents.yaml"),
                "idempotency_key": uuid::Uuid::new_v4().to_string(),
                "delivery_configuration_json": delivery_json,
                "review_routing_json": r#"{"mode":"legacy_fixed","force_include":[],"force_exclude":[]}"#
            }),
        )
        .await;
        let run_id = result["id"]
            .as_str()
            .unwrap_or_else(|| panic!("missing id: {result}"));
        let run = runs::find_by_id(&pool, run_id.parse().unwrap())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(run.delivery_configuration_json, Some(delivery_json));
        assert_eq!(
            run.review_routing_json
                .as_deref()
                .and_then(|j| serde_json::from_str::<domain::routing::ReviewRoutingOptions>(j).ok())
                .map(|o| o.mode),
            Some(domain::routing::ReviewRoutingMode::LegacyFixed)
        );
    }

    #[tokio::test]
    async fn runs_start_rejects_workflow_yaml_symlink_escape_from_existing_workspace() {
        let pool = test_pool().await;
        let idea_id = IdeaId::new();
        ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
        let (workspace, outside) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let artifact_root = workspace.path().join(".chainworks");
        std::fs::create_dir_all(&artifact_root).unwrap();
        let catalog_path = workspace.path().join("agents.yaml");
        let outside_workflow = outside.path().join("workflow.yaml");
        let escaped_workflow = workspace.path().join("workflow-link.yaml");
        std::fs::write(&catalog_path, "agents: []\n").unwrap();
        std::fs::write(&outside_workflow, "states: {}\n").unwrap();
        std::os::unix::fs::symlink(&outside_workflow, &escaped_workflow).unwrap();

        let error = execute(
            "runs.start",
            serde_json::json!({
                "idea_id": idea_id.to_string(),
                "workflow_id": "wf-start",
                "workflow_title": "Start Run",
                "workspace_root": workspace.path().to_string_lossy(),
                "artifact_root": artifact_root.to_string_lossy(),
                "workflow_yaml_path": escaped_workflow.to_string_lossy(),
                "agent_catalog_yaml_path": catalog_path.to_string_lossy(),
                "idempotency_key": uuid::Uuid::new_v4().to_string()
            }),
            &pool,
            &make_command_handler(pool.clone()),
            &test_principal(),
        )
        .await
        .unwrap_err();
        assert!(error
            .to_string()
            .contains("escapes canonical workspace_root"));
    }

    #[test]
    fn run_start_paths_allow_packaged_resource_workflow_and_catalog() {
        let (workspace, resources) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let artifact_root = workspace.path().join(".chainworks");
        std::fs::create_dir_all(&artifact_root).unwrap();
        let (workflow, catalog) = (
            resources.path().join("full-mvp-live.yaml"),
            resources.path().join("agents.yaml"),
        );
        std::fs::write(&workflow, "states: {}\n").unwrap();
        std::fs::write(&catalog, "agents: []\n").unwrap();
        let (_, _, resolved_workflow, resolved_catalog) =
            canonicalize_run_start_paths_with_resource_root(
                &workspace.path().to_string_lossy(),
                &artifact_root.to_string_lossy(),
                &workflow.to_string_lossy(),
                &catalog.to_string_lossy(),
                Some(resources.path().canonicalize().unwrap()),
            )
            .unwrap();
        assert_eq!(
            PathBuf::from(resolved_workflow),
            workflow.canonicalize().unwrap()
        );
        assert_eq!(
            PathBuf::from(resolved_catalog),
            catalog.canonicalize().unwrap()
        );
    }

    #[test]
    fn run_start_paths_still_reject_non_resource_workflow_escape() {
        let (workspace, resources, outside) = (
            tempfile::tempdir().unwrap(),
            tempfile::tempdir().unwrap(),
            tempfile::tempdir().unwrap(),
        );
        let artifact_root = workspace.path().join(".chainworks");
        std::fs::create_dir_all(&artifact_root).unwrap();
        let (workflow, catalog) = (
            outside.path().join("workflow.yaml"),
            resources.path().join("agents.yaml"),
        );
        std::fs::write(&workflow, "states: {}\n").unwrap();
        std::fs::write(&catalog, "agents: []\n").unwrap();
        let error = canonicalize_run_start_paths_with_resource_root(
            &workspace.path().to_string_lossy(),
            &artifact_root.to_string_lossy(),
            &workflow.to_string_lossy(),
            &catalog.to_string_lossy(),
            Some(resources.path().canonicalize().unwrap()),
        )
        .unwrap_err();
        assert!(error
            .to_string()
            .contains("escapes canonical workspace_root"));
    }

    #[tokio::test]
    async fn runs_get_returns_cancellation_settlement_log() {
        let pool = test_pool().await;
        let idea_id = IdeaId::new();
        ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
        let log_json = serde_json::json!([{
            "agent_execution_id": "ae-1", "agent_id": "writer", "prior_status": "running",
            "terminal_status": "cancelled", "session_close_attempted": true,
            "session_close_succeeded": true, "settled_at": "2026-04-15T10:00:00Z"
        }]);
        let run = Run {
            cancellation_settlement_log: Some(log_json.to_string()),
            ..make_run(RunId::new(), idea_id)
        };
        runs::insert(&pool, &run).await.unwrap();
        let result = exec_get(&pool, run.id).await;
        let parsed: serde_json::Value =
            serde_json::from_str(result["cancellation_settlement_log"].as_str().unwrap()).unwrap();
        assert_eq!(parsed, log_json);
    }

    #[tokio::test]
    async fn runs_get_returns_implementation_self_assessment_summary() {
        let pool = test_pool().await;
        let run = seed_idea_and_run(&pool).await;
        persist_blocked_implementation_summary(
            &pool,
            run.id,
            "verification blocked by environment",
            "cargo test: blocked",
        )
        .await;
        persist_rollout_contract_readback(&pool, run.id, RolloutFixture::Released).await;
        let result = exec_get(&pool, run.id).await;
        let summary = &result["implementation_self_assessment_summary"];
        assert_eq!(summary["status"], "blocked");
        assert_eq!(summary["implementation_complete"], true);
        assert_eq!(summary["verification_green"], false);
        assert_eq!(
            result["rollout_contract_readback"]["schema_version"],
            "operator_readback_v1"
        );
        assert_eq!(
            result["rollout_contract_readback"]["backend_decision"],
            "release"
        );
    }

    #[tokio::test]
    async fn delivery_preflight_mcp_readback_tests() {
        let pool = test_pool().await;
        let run = seed_idea_and_run(&pool).await;
        let result = exec_get(&pool, run.id).await;
        assert!(result["delivery_preflight_json"]
            .as_str()
            .unwrap()
            .contains("repo_root_exists"));
    }

    #[tokio::test]
    async fn runs_list_returns_projection_summary_not_full_log() {
        let pool = test_pool().await;
        let idea_id = IdeaId::new();
        ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
        let run = Run {
            status: RunStatus::Cancelling,
            cancellation_settlement_log: Some(serde_json::json!([
                { "agent_execution_id": "ae-1", "agent_id": "writer", "prior_status": "running", "terminal_status": "cancelled", "session_close_attempted": true, "session_close_succeeded": true, "settled_at": "2026-04-15T10:00:00Z" },
                { "agent_execution_id": "ae-2", "agent_id": "reviewer", "prior_status": "running", "terminal_status": "cancelled", "session_close_attempted": true, "session_close_succeeded": false, "settled_at": "2026-04-15T10:00:02Z" }
            ]).to_string()),
            ..make_run(RunId::new(), idea_id)
        };
        runs::insert(&pool, &run).await.unwrap();
        db::repos::projections::rebuild_all_for_run(&pool, run.id)
            .await
            .unwrap();
        let result = exec_list(&pool).await;
        let item = result.as_array().unwrap().first().unwrap();
        assert_eq!(
            item["cancellation_settlement_summary"],
            "2/2 agents settled, 1 sessions closed"
        );
        assert!(item.get("cancellation_settlement_log").is_none());
    }

    #[tokio::test]
    async fn runs_list_includes_implementation_self_assessment_summary() {
        let pool = test_pool().await;
        let run = seed_idea_and_run(&pool).await;
        persist_blocked_implementation_summary(
            &pool,
            run.id,
            "verification blocked by environment",
            "cargo test: blocked",
        )
        .await;
        db::repos::projections::rebuild_all_for_run(&pool, run.id)
            .await
            .unwrap();
        let result = exec_list(&pool).await;
        assert_eq!(
            result.as_array().unwrap()[0]["implementation_self_assessment_summary"]["status"],
            "blocked"
        );
    }

    #[tokio::test]
    async fn runs_list_records_production_read_latency_metric() {
        db::repos::storage_health::reset_read_path_metrics_for_tests();
        let pool = test_pool().await;
        let run = seed_idea_and_run(&pool).await;
        db::repos::projections::rebuild_all_for_run(&pool, run.id)
            .await
            .unwrap();
        exec_list(&pool).await;
        let health = db::repos::storage_health::storage_health(&pool)
            .await
            .unwrap();
        assert!(health["readPath"]["runsList"]["sampleCount"]
            .as_u64()
            .is_some_and(|n| n >= 1));
        assert!(health["readPath"]["runsList"]["p95Ms"].as_u64().is_some());
    }

    #[tokio::test]
    async fn runs_list_releases_legacy_rows_in_bounded_transactions_in_projection_order() {
        let pool = test_pool().await;
        let idea_id = IdeaId::new();
        ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
        for _ in 0..35 {
            runs::insert(&pool, &make_run(RunId::new(), idea_id))
                .await
                .unwrap();
        }
        let expected: Vec<_> = db::repos::projections::list_active_projection(&pool)
            .await
            .unwrap()
            .into_iter()
            .map(|row| row.id)
            .collect();
        let handler = make_command_handler(pool.clone());
        let principal = test_principal();
        let result = execute(
            "runs.list",
            serde_json::json!({}),
            &pool,
            &handler,
            &principal,
        )
        .await
        .unwrap();
        let returned: Vec<_> = result
            .as_array()
            .unwrap()
            .iter()
            .map(|row| row["id"].as_str().unwrap())
            .collect();
        assert_eq!(returned, expected);
        let commits:i64=sqlx::query_scalar("SELECT count(DISTINCT xmin::text) FROM public.principal_release_admissions
            WHERE store_id=current_setting('chainworks.store_id')").fetch_one(&pool).await.unwrap();
        assert_eq!(commits,3,"35 independently audited rows fit in three writer transactions");
        let receipts: Vec<(String, String, i64, String)> = sqlx::query_as(
            "SELECT run_id,principal_id,policy_version,sources_json FROM public.principal_release_admissions
                WHERE store_id=current_setting('chainworks.store_id') ORDER BY run_id",
        ).fetch_all(&pool).await.unwrap();
        // Ordering is asserted on the MCP result above. The release locks
        // sort by identity to avoid lock inversion between adjacent pages.
        let mut ids=expected.clone();
        ids.sort();
        assert_eq!(receipts.len(),ids.len());
        for ((run, reader, version, sources), expected_run) in receipts.into_iter().zip(ids) {
            assert_eq!(run,expected_run);
            assert_eq!(reader,principal.id);
            assert_eq!((version, sources.as_str()), (0, "[]"));
        }
    }

    #[tokio::test]
    async fn runs_list_releases_the_next_page_while_the_first_waits_for_its_policy() -> Result<()> {
        assert_independent_list_receipts(17, false).await
    }

    #[tokio::test]
    async fn runs_list_checks_individual_policies_concurrently_on_a_single_page() -> Result<()> {
        assert_independent_list_receipts(2, true).await
    }

    async fn assert_independent_list_receipts(count: usize, protected: bool) -> Result<()> {
        let pool = test_pool().await;
        for _ in 0..count {
            let idea = IdeaId::new();
            ideas::insert(&pool, &make_idea(idea)).await?;
            let run = make_run(RunId::new(), idea);
            runs::insert(&pool, &run).await?;
            if protected {
                let version = db::repos::review_source_access::configure(&pool, run.id, 0, &[]).await?;
                assert_eq!(version, 1);
            }
        }
        let rows = db::repos::projections::list_active_projection(&pool).await?;
        assert_eq!(rows.len(), count);
        let mut hold = pool.begin().await?;
        // A plain capture can read through this lock. The receipt insert
        // must wait for the exact policy row before it can return any data.
        sqlx::query(
            "SELECT identity FROM public.publication_guards
            WHERE store_id=current_setting('chainworks.store_id')
              AND relation='review_source_access_policies' AND identity=$1 FOR UPDATE",
        )
        .bind(&rows[0].id)
        .fetch_one(&mut *hold)
        .await?;
        let principal = test_principal();
        let mut response = Box::pin(list::read(&pool, &principal));
        let next = async {
            loop {
                let ids: Vec<String> = sqlx::query_scalar(
                    "SELECT run_id FROM public.principal_release_admissions
                    WHERE store_id=current_setting('chainworks.store_id')",
                )
                .fetch_all(&pool)
                .await?;
                if !ids.is_empty() {
                    return Ok::<_, sqlx::Error>(ids);
                }
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        };
        let observed = tokio::select! {
            _ = &mut response => panic!("list returned through a locked release policy"),
            ids = tokio::time::timeout(std::time::Duration::from_secs(1), next) => ids,
        };
        hold.rollback().await?;
        // A protected run commits both the local diagnostic receipt and
        // its IdeaSeed provenance in the same release transaction.
        let per_run = if protected { 2 } else { 1 };
        assert_eq!(observed??, vec![rows[count - 1].id.clone(); per_run]);
        let released = response.await?;
        assert_eq!(released.len(), rows.len());
        for (row, value) in rows.iter().zip(released) {
            assert_eq!(value["id"], row.id);
        }
        let audit: (i64, i64, i64) = sqlx::query_as(
            "SELECT count(*), count(DISTINCT run_id), count(DISTINCT xmin::text)
               FROM public.principal_release_admissions WHERE store_id=current_setting('chainworks.store_id')")
            .fetch_one(&pool).await?;
        assert_eq!(audit, ((count * per_run) as i64, count as i64, 2));
        if protected {
            let valid: Vec<bool> = sqlx::query_scalar(
                "SELECT bool_and(policy_version=1 AND principal_id=$1)
                        AND count(DISTINCT xmin::text)=1
                        AND array_agg(jsonb_array_length(sources_json::jsonb)
                                      ORDER BY jsonb_array_length(sources_json::jsonb))=ARRAY[0,1]
                 FROM public.principal_release_admissions
                 WHERE store_id=current_setting('chainworks.store_id') GROUP BY run_id",
            )
            .bind(&principal.id)
            .fetch_all(&pool)
            .await?;
            assert_eq!(valid, [true, true]);
        }
        Ok(())
    }

    #[tokio::test]
    async fn runs_list_mixed_policy_rows_keep_individual_visibility_and_scope() {
        use db::repos::review_source_access::{configure, PolicyRule, Recipient};

        let pool = test_pool().await;
        let protected_idea = IdeaId::new();
        let public_idea = IdeaId::new();
        for id in [protected_idea, public_idea] {
            ideas::insert(&pool, &make_idea(id)).await.unwrap();
        }
        let protected = make_run(RunId::new(), protected_idea);
        let sibling = make_run(RunId::new(), protected_idea);
        let public = make_run(RunId::new(), public_idea);
        for run in [&protected, &sibling, &public] {
            runs::insert(&pool, run).await.unwrap();
        }
        let principal = test_principal();
        configure(
            &pool,
            protected.id,
            0,
            &[PolicyRule {
                recipient: Recipient::Principal {
                    run_id: protected.id,
                    principal_id: principal.id.clone(),
                },
                source_name: "idea".into(),
                allowed: false,
            }],
        )
        .await
        .unwrap();
        let handler = make_command_handler(pool.clone());
        let rows = execute(
            "runs.list",
            serde_json::json!({}),
            &pool,
            &handler,
            &principal,
        )
        .await
        .unwrap();
        for row in rows.as_array().unwrap() {
            if row["id"] == public.id.to_string() {
                assert!(row["workspace_root"].is_string());
                assert_eq!(row["side_effect_readback"]["unresolved_count"], 0);
                assert_eq!(
                    row["code_writer_completion_receipts"],
                    serde_json::json!([])
                );
            } else {
                assert_eq!(row["diagnostics_reason_code"], "source_not_found");
                assert!(row.get("workspace_root").is_none());
                assert!(row.get("side_effect_readback").is_none());
            }
        }
        let receipts: Vec<(String, String, i64, String)> = sqlx::query_as(
            "SELECT run_id,principal_id,policy_version,sources_json
               FROM public.principal_release_admissions
              WHERE store_id=current_setting('chainworks.store_id')",
        )
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(
            receipts,
            [(public.id.to_string(), principal.id.clone(), 0, "[]".into())]
        );
        let copied: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM review_source_release_admissions")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(copied, 0, "principal receipt was written twice");
        let mut restricted = principal;
        restricted.run_scope = Some(vec![public.id.to_string()]);
        assert!(execute(
            "runs.list",
            serde_json::json!({}),
            &pool,
            &handler,
            &restricted
        )
        .await
        .is_err());
        let agent = auth::Principal::new("agent", auth::PrincipalClass::Agent);
        let rows = execute("runs.list", serde_json::json!({}), &pool, &handler, &agent)
            .await
            .unwrap();
        assert_eq!(rows.as_array().unwrap().len(), 3);
        for row in rows.as_array().unwrap() {
            assert!(row.get("workspace_root").is_none());
            assert!(row.get("side_effect_readback").is_none());
            assert_eq!(
                row["diagnostics_reason_code"].is_null(),
                row["id"] == public.id.to_string()
            );
        }
    }

    #[tokio::test]
    async fn proposal_087_runs_list_p95_stays_under_budget_from_projection() {
        db::repos::storage_health::reset_read_path_metrics_for_tests();
        let pool = test_pool().await;
        let idea_id = IdeaId::new();
        ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
        let now = Utc::now().to_rfc3339();
        for index in 0..120 {
            let run = make_run(RunId::new(), idea_id);
            runs::insert(&pool, &run).await.unwrap();
            pg_test_support::execute!(
                &pool,
                r#"INSERT INTO run_summaries
                   (run_id, idea_id, workflow_title, status, total_stages, completed_stages,
                    failed_stages, pending_approvals, started_at, updated_at)
                   VALUES ($1, $2, $3, 'ready', $4, 0, 0, 0, $5, $5)"#,
                run.id.to_string(),
                idea_id.to_string(),
                format!("Workflow {index}"),
                (index % 4) as i64,
                &now,
            );
        }
        let handler = make_command_handler(pool.clone());
        let mut durations_ms = Vec::new();
        for _ in 0..8 {
            let started = std::time::Instant::now();
            let result = execute(
                "runs.list",
                serde_json::json!({}),
                &pool,
                &handler,
                &test_principal(),
            )
            .await
            .unwrap();
            assert_eq!(result.as_array().unwrap().len(), 120);
            durations_ms.push(started.elapsed().as_millis() as u64);
        }
        durations_ms.sort_unstable();
        let p95 = durations_ms[durations_ms.len() - 1];
        eprintln!("runs.list served 120 projected rows per request in {durations_ms:?} ms");
        assert!(
            p95 <= 500,
            "projection-backed runs.list p95 must stay under 500 ms, got {p95} ms from samples {durations_ms:?}"
        );
        let health = db::repos::storage_health::storage_health(&pool)
            .await
            .unwrap();
        assert_eq!(health["readPath"]["runsList"]["sampleCount"], 8);
        assert!(
            health["readPath"]["runsList"]["p95Ms"]
                .as_u64()
                .unwrap_or(u64::MAX)
                <= 500
        );
    }

    #[test]
    fn proposal_064_parsers_accept_frozen_contract_values() {
        assert_eq!(
            parse_main_sync_trigger_reason("before_review").unwrap(),
            MainSyncTriggerReason::BeforeReview
        );
        assert_eq!(
            parse_main_sync_mode("manual_only").unwrap(),
            MainSyncMode::ManualOnly
        );
        assert_eq!(
            parse_main_sync_recovery_decision("retry_sync").unwrap(),
            MainSyncRecoveryDecision::RetrySync
        );
    }

    fn make_ledger(run_id: RunId, status: &str) -> domain::escalation::EscalationLedger {
        domain::escalation::EscalationLedger {
            id: uuid::Uuid::new_v4().to_string(),
            stage_id: "state_10_implementation".to_string(),
            agent_id: "code_writer".to_string(),
            policy_id: "code_writer_default_escalation".to_string(),
            policy_hash: "sha256:abc123".to_string(),
            status_raw: status.to_string(),
            created_at: Utc::now(),
            updated_at: Utc::now(),
            ..crate::test_records::test_escalation_ledger(run_id)
        }
    }

    #[tokio::test]
    async fn runs_get_returns_escalation_readback_key() {
        let pool = test_pool().await;
        let run = seed_idea_and_run(&pool).await;
        let readback = &exec_get(&pool, run.id).await["escalation_readback"];
        assert!(!readback.is_null());
        assert_eq!(readback["chains"].as_array().unwrap().len(), 0);
        assert_eq!(readback["paused_chain_count"], 0);
        assert_eq!(readback["has_active_escalation"], false);
    }

    fn parse_escalation_event_assert(ev: &serde_json::Value, expected_payload: &str) {
        assert_eq!(ev["event_kind_raw"], "escalation.tier_selected");
        assert_eq!(ev["tier_id"], "primary_retry");
        assert_eq!(ev["tier_kind_raw"], "same_backend_retry");
        assert_eq!(ev["trigger_raw"], "contract_output_failure");
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(ev["payload_json"].as_str().unwrap()).unwrap(),
            serde_json::from_str::<serde_json::Value>(expected_payload).unwrap(),
        );
        assert_eq!(ev["redaction_version"], "redaction_v1");
    }

    async fn seed_and_get_escalation(pool: &PgPool, ledger: &domain::escalation::EscalationLedger) -> serde_json::Value {
        insert_ledger(pool, ledger).await;
        exec_get(pool, ledger.run_id).await["escalation_readback"].clone()
    }

    #[tokio::test]
    async fn runs_get_claim_start_ledger_does_not_set_has_active_escalation() {
        let pool = test_pool().await;
        let run = seed_idea_and_run(&pool).await;
        let ledger = domain::escalation::EscalationLedger {
            current_tier_id: Some("primary_retry".into()),
            current_tier_kind_raw: Some("same_backend_retry".into()),
            ..make_ledger(run.id, "active")
        };
        let readback = seed_and_get_escalation(&pool, &ledger).await;
        assert_eq!(readback["has_active_escalation"], false);
        assert_eq!(readback["chains_total"], 1);
        assert_eq!(readback["paused_chain_count"], 0);
    }

    #[tokio::test]
    async fn runs_get_returns_escalation_readback_with_ledger() {
        let pool = test_pool().await;
        let run = seed_idea_and_run(&pool).await;
        let ledger = domain::escalation::EscalationLedger {
            current_tier_id: Some("human_pause".into()),
            current_tier_kind_raw: Some("pause".into()),
            chain_attempt_index: 3,
            trigger_raw: Some("contract_output_failure".into()),
            pause_reason_raw: Some("escalation_chain_exhausted".into()),
            operator_action_hint: Some("Extend the chain or accept terminal pause.".into()),
            runbook_anchor: Some("escalation/chain-exhausted".into()),
            ..make_ledger(run.id, "paused")
        };
        let readback = seed_and_get_escalation(&pool, &ledger).await;
        assert_eq!(readback["paused_chain_count"], 1);
        assert_eq!(readback["has_active_escalation"], true);
        assert_eq!(readback["dominant_pause_reason_raw"], "escalation_chain_exhausted");
        let chains = readback["chains"].as_array().unwrap();
        assert_eq!(chains.len(), 1);
        assert_eq!(chains[0]["status_raw"], "paused");
        assert_eq!(chains[0]["policy_id"], "code_writer_default_escalation");
        assert_eq!(chains[0]["chain_attempt_index"], 3);
        assert!(chains[0]["events"].as_array().is_some() && chains[0]["execution_metas"].as_array().is_some());
    }

    #[tokio::test]
    async fn runs_get_escalation_readback_event_payload_json_roundtrip() {
        let pool = test_pool().await;
        let run = seed_idea_and_run(&pool).await;
        let ledger = domain::escalation::EscalationLedger {
            policy_id: "policy_escalation_v1".into(),
            policy_hash: "sha256:deadbeef".into(),
            current_tier_id: Some("primary_retry".into()),
            current_tier_kind_raw: Some("same_backend_retry".into()),
            chain_attempt_index: 1,
            trigger_raw: Some("contract_output_failure".into()),
            ..make_ledger(run.id, "active")
        };
        insert_ledger(&pool, &ledger).await;
        let event_payload = r#"{"digest_inputs":{"failure_kind":"contract_output_failure"},"redacted_evidence_ref":"sha256:abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789","waiting_retry_after_until":"2026-05-25T12:00:00Z","external_acknowledgement_ref":"ack_p058_001"}"#;
        db::repos::escalation::insert_event(
            &pool,
            &domain::escalation::EscalationEvent {
                id: uuid::Uuid::new_v4().to_string(),
                escalation_ledger_id: ledger.id.clone(),
                payload_json: Some(event_payload.to_string()),
                ..crate::test_records::test_escalation_event()
            },
        ).await.unwrap();

        let readback = &exec_get(&pool, run.id).await["escalation_readback"];
        assert_eq!(readback["run_id"].as_str().unwrap(), run.id.to_string());
        assert_eq!(readback["has_active_escalation"], true);
        assert_eq!(readback["paused_chain_count"], 0);
        assert!(readback["dominant_pause_reason_raw"].is_null());
        let chains = readback["chains"].as_array().unwrap();
        assert_eq!(chains.len(), 1);
        let chain = &chains[0];
        for (k, v) in [
            ("stage_id", "state_10_implementation"), ("agent_id", "code_writer"),
            ("policy_id", "policy_escalation_v1"), ("policy_hash", "sha256:deadbeef"),
            ("status_raw", "active"), ("current_tier_id", "primary_retry"),
            ("current_tier_kind_raw", "same_backend_retry"), ("trigger_raw", "contract_output_failure"),
            ("waiting_retry_after_until", "2026-05-25T12:00:00Z"),
            ("external_acknowledgement_ref", "ack_p058_001"), ("feature_flag_state", "in_flight_continue"),
        ] {
            assert_eq!(chain[k].as_str().unwrap(), v, "chain.{k}");
        }
        assert_eq!(chain["chain_attempt_index"], 1);
        assert!(chain["pause_reason_raw"].is_null());
        parse_escalation_event_assert(&chain["events"].as_array().unwrap()[0], event_payload);
        let trace: serde_json::Value = serde_json::from_str(chain["escalation_trace_json_redacted"].as_str().unwrap()).unwrap();
        assert_eq!(trace["schema_version"], "p058_escalation_trace_redacted_v1");
        assert_eq!(trace["events"].as_array().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn runs_get_agent_principal_receives_summary_only_readback() {
        let pool = test_pool().await;
        let run = seed_idea_and_run(&pool).await;
        let ledger = domain::escalation::EscalationLedger {
            stage_id: "state_10".into(),
            policy_id: "p1".into(),
            policy_hash: "sha256:abc".into(),
            current_tier_id: Some("human_pause".into()),
            current_tier_kind_raw: Some("pause".into()),
            chain_attempt_index: 1,
            trigger_raw: Some("contract_output_failure".into()),
            pause_reason_raw: Some("escalation_chain_exhausted".into()),
            operator_action_hint: Some("Extend the chain.".into()),
            runbook_anchor: Some("escalation/chain-exhausted".into()),
            ..make_ledger(run.id, "paused")
        };
        db::repos::escalation::insert_ledger(&pool, &ledger)
            .await
            .unwrap();

        for (id, class) in [
            ("agent-x", auth::PrincipalClass::Agent),
            ("obs-y", auth::PrincipalClass::Observer),
        ] {
            let p = auth::Principal::new(id, class);
            let rb = &exec_as(
                &pool,
                "runs.get",
                serde_json::json!({ "run_id": run.id.to_string() }),
                &p,
            )
            .await["escalation_readback"];
            assert_eq!(rb["has_active_escalation"], true);
            assert_eq!(rb["paused_chain_count"], 1);
            assert!(rb.get("dominant_pause_reason_raw").is_none());
            assert_eq!(rb["chains_redacted"], true);
            assert!(rb.get("chains").is_none());
        }
    }

    #[tokio::test]
    async fn build_escalation_readback_truncates_events_beyond_cap() {
        let pool = test_pool().await;
        let run = seed_idea_and_run(&pool).await;
        let ledger = make_ledger(run.id, "active");
        insert_ledger(&pool, &ledger).await;
        for _ in 0..(ESCALATION_MAX_EVENTS_PER_LEDGER + 5) {
            db::repos::escalation::insert_event(
                &pool,
                &domain::escalation::EscalationEvent {
                    id: uuid::Uuid::new_v4().to_string(),
                    escalation_ledger_id: ledger.id.clone(),
                    tier_id: None, tier_kind_raw: None, trigger_raw: None,
                    ..crate::test_records::test_escalation_event()
                },
            ).await.unwrap();
        }
        let readback = build_escalation_readback_json(&pool, run.id).await.unwrap();
        let chain = &readback["chains"].as_array().unwrap()[0];
        assert_eq!(chain["events"].as_array().unwrap().len(), ESCALATION_MAX_EVENTS_PER_LEDGER);
        assert_eq!(chain["events_truncated"], true);
        assert!(chain["events_total"].as_u64().unwrap() as usize >= ESCALATION_MAX_EVENTS_PER_LEDGER);
    }

    fn make_run_with_snapshots(id: RunId, idea_id: IdeaId) -> Run {
        Run {
            id,
            workflow_id: "wf-snap".into(),
            workflow_title: "Snapshot Run".into(),
            artifact_root: "/tmp/art".into(),
            current_state: Some("state_1".into()),
            workflow_yaml_path: Some("/workspace/workflows/main.yaml".into()),
            agent_catalog_yaml_path: Some("/workspace/agents/agents.yaml".into()),
            worktree_root: Some("/tmp/worktrees/cw-abc123".into()),
            base_branch: Some("main".into()),
            target_branch: Some("cw/feature".into()),
            delivery_configuration_json: Some(r#"{"repo_identifier":"repo-3"}"#.into()),
            delivery_preflight_json: Some(r#"{"passed":true}"#.into()),
            workflow_snapshot_hash: Some("sha256:wf-hash".into()),
            catalog_snapshot_hash: Some("sha256:cat-hash".into()),
            workflow_snapshot_json: Some(r#"{"states":{"state_1":{"owner":"code_writer"}}}"#.into()),
            catalog_snapshot_json: Some(r#"{"escalation_policies":[{"policy_id":"p1","secret_tier_data":"must-not-leak"}]}"#.into()),
            drift_details_json: Some(r#"{"policy_hash_mismatch":true}"#.into()),
            chainworks_meta_root: Some("/Users/user/Documents/Chainworks Forge/.chainworks".into()),
            ..crate::test_records::test_run(idea_id)
        }
    }

    async fn seed_run_with_snapshots(pool: &PgPool) -> Run {
        let idea_id = IdeaId::new();
        ideas::insert(pool, &make_idea(idea_id)).await.unwrap();
        let run = make_run_with_snapshots(RunId::new(), idea_id);
        runs::insert(pool, &run).await.unwrap();
        run
    }

    #[tokio::test]
    async fn p058_sec001_runs_get_operator_receives_snapshot_fields() {
        let pool = test_pool().await;
        let run = seed_run_with_snapshots(&pool).await;
        let result = exec_get(&pool, run.id).await;
        for field in [
            "catalog_snapshot_json",
            "workflow_snapshot_json",
            "delivery_configuration_json",
            "chainworks_meta_root",
            "workflow_yaml_path",
        ] {
            assert!(result.get(field).is_some(), "Operator must receive {field}");
        }
    }

    #[tokio::test]
    async fn p058_sec001_runs_get_non_operator_snapshot_fields_redacted() {
        let pool = test_pool().await;
        let run = seed_run_with_snapshots(&pool).await;
        let operator_only_fields = [
            "catalog_snapshot_json", "workflow_snapshot_json", "delivery_configuration_json",
            "delivery_preflight_json", "drift_details_json", "chainworks_meta_root",
            "workflow_yaml_path", "agent_catalog_yaml_path", "worktree_root",
        ];
        for (class_name, principal) in [
            ("Agent", auth::Principal::new("agent-a", auth::PrincipalClass::Agent)),
            ("Observer", auth::Principal::new("obs-b", auth::PrincipalClass::Observer)),
        ] {
            let result = exec_as(&pool, "runs.get", serde_json::json!({ "run_id": run.id.to_string() }), &principal).await;
            for field in &operator_only_fields {
                assert!(result.get(*field).is_none(), "{class_name} must not receive {field}");
            }
            assert!(result.get("escalation_readback").is_some());
        }
    }
}
