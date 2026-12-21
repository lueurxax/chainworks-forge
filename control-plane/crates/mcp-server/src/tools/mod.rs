// boundary-no-op: internal mcp-server refactor preserves exact wire schemas, capability checks, error codes, and responses.
pub mod agents;
pub mod approvals;
pub mod artifacts;
pub mod automation;
pub mod effects;
pub mod ideas;
pub mod p080;
pub mod p114_rollout;
pub mod reports;
pub mod run_continuations;
pub mod review_context;
pub mod runs;
pub mod runtime;
pub mod scanner;
pub mod stages;
pub mod steward;
pub mod storage;
pub mod temp_artifacts;
pub mod workflow_outputs;

use crate::protocol::McpTool;
use domain::CapabilityToolId;

macro_rules! define_mcp_tools {
    (
        $( $id:path => ($name:literal, $module:ident $(, alias: $alias:literal )? ) ),+ $(,)?
    ) => {
        pub fn all_capability_tool_ids() -> [CapabilityToolId; 72] {
            [
                $( $id, )+
                CapabilityToolId::WorkflowOutputsSubmit,
                CapabilityToolId::ReviewEvidenceRead,
                CapabilityToolId::ReviewContextGet,
                CapabilityToolId::ReviewHistorySearch,
                CapabilityToolId::ReviewStorageRead,
                CapabilityToolId::ReviewStorageManage,
                CapabilityToolId::P114RolloutManage,
                CapabilityToolId::ReviewSourceAccessConfigure,
                CapabilityToolId::ReviewContextAdmissionConfigure,
            ]
        }

        pub fn capability_id_for(tool_name: &str) -> Option<CapabilityToolId> {
            match canonical_tool_name(tool_name) {
                $( $name => Some($id), )+
                "review_history.list.v1" => Some(CapabilityToolId::ReviewContextGet),
                "review_history.search.v1" => Some(CapabilityToolId::ReviewHistorySearch),
                p114_rollout::NAME => Some(CapabilityToolId::P114RolloutManage),
                "review_storage.get.v1" => Some(CapabilityToolId::ReviewStorageRead),
                "review_storage.route.v1"
                | "review_storage.backup.v1"
                | "review_storage.backup.cancel.v1"
                | "review_storage.archive.v1"
                | "review_storage.restore.v1"
                | "review_storage.admission.get.v1"
                | "review_storage.admission.attest.v1"
                | "review_storage.admission.disable.v1" => Some(CapabilityToolId::ReviewStorageManage),
                "review_evidence.read.v1" => Some(CapabilityToolId::ReviewEvidenceRead),
                "review_context.get.v1" => Some(CapabilityToolId::ReviewContextGet),
                "review_context.admission.get.v1"
                | "review_context.admission.attest.v1"
                | "review_context.admission.enable.v1"
                | "review_context.admission.disable.v1" => Some(CapabilityToolId::ReviewContextAdmissionConfigure),
                "review_source_access.configure.v1" => Some(CapabilityToolId::ReviewSourceAccessConfigure),
                "workflow_outputs.submit" | "workflow_outputs.amend_draft.v1" => Some(CapabilityToolId::WorkflowOutputsSubmit),
                "boundary.runtime.get" => Some(CapabilityToolId::RuntimeHealth),
                _ => None,
            }
        }

        pub fn canonical_tool_name(tool_name: &str) -> &str {
            match tool_name {
                $( $( $alias => $name, )? )+
                "p114_rollout_manage_v1" => p114_rollout::NAME,
                "review_history_list_v1" => "review_history.list.v1",
                "review_history_search_v1" => "review_history.search.v1",
                "review_storage_get_v1" => "review_storage.get.v1",
                "review_storage_route_v1" => "review_storage.route.v1",
                "review_storage_backup_v1" => "review_storage.backup.v1",
                "review_storage_backup_cancel_v1" => "review_storage.backup.cancel.v1",
                "review_storage_archive_v1" => "review_storage.archive.v1",
                "review_storage_restore_v1" => "review_storage.restore.v1",
                "review_storage_admission_get_v1" => "review_storage.admission.get.v1",
                "review_storage_admission_attest_v1" => "review_storage.admission.attest.v1",
                "review_storage_admission_disable_v1" => "review_storage.admission.disable.v1",
                "review_evidence_read_v1" => "review_evidence.read.v1",
                "review_context_get_v1" => "review_context.get.v1",
                "review_context_admission_attest_v1" => "review_context.admission.attest.v1",
                "review_context_admission_get_v1" => "review_context.admission.get.v1",
                "review_context_admission_enable_v1" => "review_context.admission.enable.v1",
                "review_context_admission_disable_v1" => "review_context.admission.disable.v1",
                "review_source_access_configure_v1" => "review_source_access.configure.v1",
                "workflow_outputs_submit" => "workflow_outputs.submit",
                "workflow_outputs_amend_draft_v1" => "workflow_outputs.amend_draft.v1",
                "boundary_runtime_get" => "boundary.runtime.get",
                _ => tool_name,
            }
        }

        pub fn mcp_tool_for(id: CapabilityToolId) -> McpTool {
            match id {
                CapabilityToolId::ReviewHistorySearch => tool_spec_by_name(review_storage::tool_specs(), "review_history.search.v1"),
                CapabilityToolId::ReviewStorageRead => tool_spec_by_name(review_storage::tool_specs(), "review_storage.get.v1"),
                CapabilityToolId::P114RolloutManage => p114_rollout::tool_spec(),
                CapabilityToolId::ReviewStorageManage => tool_spec_by_name(review_storage::tool_specs(), "review_storage.admission.get.v1"),
                CapabilityToolId::ReviewContextAdmissionConfigure => tool_spec_by_name(review_context::tool_specs(), "review_context.admission.get.v1"),
                CapabilityToolId::ReviewEvidenceRead => tool_spec_by_name(review_context::tool_specs(), "review_evidence.read.v1"),
                CapabilityToolId::ReviewContextGet => tool_spec_by_name(review_context::tool_specs(), "review_context.get.v1"),
                CapabilityToolId::ReviewSourceAccessConfigure => tool_spec_by_name(review_context::tool_specs(), "review_source_access.configure.v1"),
                CapabilityToolId::WorkflowOutputsSubmit => workflow_outputs::submit_spec(),
                // These capabilities govern the authenticated offline operator CLI.
                // They are deliberately absent from all_capability_tool_ids and the MCP registry.
                CapabilityToolId::XcodeEffectsDiagnostics
                | CapabilityToolId::XcodeEffectsReconcile
                | CapabilityToolId::XcodeProjectTrust
                | CapabilityToolId::XcodeGlobalAdmin => {
                    panic!("operator-only capability has no MCP tool")
                }
                $( $id => tool_spec_by_name($module::tool_specs(), $name), )+
            }
        }
    };
}

define_mcp_tools! {
    CapabilityToolId::IdeasCreate => ("ideas.create", ideas, alias: "ideas_create"),
    CapabilityToolId::IdeasList => ("ideas.list", ideas, alias: "ideas_list"),
    CapabilityToolId::RunsStart => ("runs.start", runs, alias: "runs_start"),
    CapabilityToolId::RunsList => ("runs.list", runs, alias: "runs_list"),
    CapabilityToolId::RunsGet => ("runs.get", runs, alias: "runs_get"),
    CapabilityToolId::RunsContinuationPreview => ("runs.continuation_preview", run_continuations, alias: "runs_continuation_preview"),
    CapabilityToolId::RunsContinueBlocked => ("runs.continue_blocked", run_continuations, alias: "runs_continue_blocked"),
    CapabilityToolId::RunsContinuationGet => ("runs.continuation_get", run_continuations, alias: "runs_continuation_get"),
    CapabilityToolId::RunsContinuationActivate => ("runs.continuation_activate", run_continuations, alias: "runs_continuation_activate"),
    CapabilityToolId::RunsContinuationReconcile => ("runs.continuation_reconcile", run_continuations, alias: "runs_continuation_reconcile"),
    CapabilityToolId::RunsContinuationAbort => ("runs.continuation_abort", run_continuations, alias: "runs_continuation_abort"),
    CapabilityToolId::RunsMainSyncRequest => ("runs.main_sync.request", runs, alias: "runs_main_sync_request"),
    CapabilityToolId::RunsMainSyncRetry => ("runs.main_sync.retry", runs, alias: "runs_main_sync_retry"),
    CapabilityToolId::RunsMainSyncSetOverride => ("runs.main_sync.set_override", runs, alias: "runs_main_sync_set_override"),
    CapabilityToolId::RunsMainSyncRepairState => ("runs.main_sync.repair_state", runs, alias: "runs_main_sync_repair_state"),
    CapabilityToolId::RunsMainSyncRecordRecoveryDecision => ("runs.main_sync.record_recovery_decision", runs, alias: "runs_main_sync_record_recovery_decision"),
    CapabilityToolId::RunsKnowledgeCapsuleIgnore => ("runs.knowledge_capsule.ignore", runs, alias: "runs_knowledge_capsule_ignore"),
    CapabilityToolId::RunsRetrofitCatalogSnapshot => ("runs.retrofit_catalog_snapshot", runs, alias: "runs_retrofit_catalog_snapshot"),
    CapabilityToolId::RunsCancel => ("runs.cancel", runs, alias: "runs_cancel"),
    CapabilityToolId::RunsResumeEscalationDeadline => ("runs.resume_escalation_deadline", runs, alias: "runs_resume_escalation_deadline"),
    CapabilityToolId::RunsResumeEscalationChain => ("runs.resume_escalation_chain", runs, alias: "runs_resume_escalation_chain"),
    CapabilityToolId::ApprovalsList => ("approvals.list", approvals, alias: "approvals_list"),
    CapabilityToolId::ApprovalsResolve => ("approvals.resolve", approvals, alias: "approvals_resolve"),
    CapabilityToolId::StagesRetry => ("stages.retry", stages, alias: "stages_retry"),
    CapabilityToolId::StagesConsumeProviderQuotaHold => ("stages.consume_provider_quota_hold", stages, alias: "stages_consume_provider_quota_hold"),
    CapabilityToolId::WorkflowConflictsResolve => ("workflow_conflicts.resolve", stages, alias: "workflow_conflicts_resolve"),
    CapabilityToolId::WorkflowLoopBudgetExtend => ("workflow_loop_budget.extend", stages, alias: "workflow_loop_budget_extend"),
    CapabilityToolId::LegacyDiscoveryOverrideCreate => ("legacy_discovery_override_create", stages),
    CapabilityToolId::ReportsGet => ("reports.get", reports, alias: "reports_get"),
    CapabilityToolId::ArtifactsOverrideContract => ("artifacts.override_contract", artifacts, alias: "artifacts_override_contract"),
    CapabilityToolId::StewardRunAnalysis => ("steward.run_analysis", steward, alias: "steward_run_analysis"),
    CapabilityToolId::StewardListAnalyses => ("steward.list_analyses", steward, alias: "steward_list_analyses"),
    CapabilityToolId::StewardGetAnalysis => ("steward.get_analysis", steward, alias: "steward_get_analysis"),
    CapabilityToolId::RuntimeHealth => ("runtime.health", runtime, alias: "runtime_health"),
    CapabilityToolId::OperatorAlertsList => ("operator.alerts.list", runtime, alias: "operator_alerts_list"),
    CapabilityToolId::StorageHealth => ("storage.health", storage, alias: "storage_health"),
    CapabilityToolId::StorageWritePressure => ("storage.write_pressure", storage, alias: "storage_write_pressure"),
    CapabilityToolId::StorageEvidenceSpoolSummary => ("storage.evidence_spool_summary", storage, alias: "storage_evidence_spool_summary"),
    CapabilityToolId::StorageReconcileEvidenceOrphans => ("storage.reconcile_evidence_orphans", storage, alias: "storage_reconcile_evidence_orphans"),
    CapabilityToolId::ProposalGateSettle => ("runs.settle_proposal_gate", runs),
    CapabilityToolId::EffectsList => ("effects.list", effects, alias: "effects_list"),
    CapabilityToolId::EffectsInspect => ("effects.inspect", effects, alias: "effects_inspect"),
    CapabilityToolId::EffectsReconcile => ("effects.reconcile", effects, alias: "effects_reconcile"),
    CapabilityToolId::EffectsMarkConflict => ("effects.mark_conflict", effects, alias: "effects_mark_conflict"),
    CapabilityToolId::EffectsMarkUnrecoverable => ("effects.mark_unrecoverable", effects, alias: "effects_mark_unrecoverable"),
    CapabilityToolId::EffectsClearAfterManualVerification => ("effects.clear_after_manual_verification", effects, alias: "effects_clear_after_manual_verification"),
    CapabilityToolId::StorageMaintenanceRepairSlot => ("storage.maintenance.repair_slot", storage, alias: "storage_maintenance_repair_slot"),
    CapabilityToolId::StorageProjectionsClearBacklog => ("storage.projections.clear_backlog", storage, alias: "storage_projections_clear_backlog"),
    CapabilityToolId::StorageProjectionsClearPoison => ("storage.projections.clear_poison", storage, alias: "storage_projections_clear_poison"),
    CapabilityToolId::AgentsContinuationStatus => ("agents.continuation_status", agents, alias: "agents_continuation_status"),
    CapabilityToolId::AgentsContinuationCandidates => ("agents.continuation_candidates", agents, alias: "agents_continuation_candidates"),
    CapabilityToolId::AgentsContinueWork => ("agents.continue_work", agents, alias: "agents_continue_work"),
    CapabilityToolId::AutomationAutoRetryLatest => ("automation.auto_retry.latest", automation, alias: "automation_auto_retry_latest"),
    CapabilityToolId::P080DiagnosticsGet => ("p080.diagnostics.get.v1", p080, alias: "p080_diagnostics_get_v1"),
    CapabilityToolId::P080ReconcileRequest => ("p080.reconcile.request.v1", p080, alias: "p080_reconcile_request_v1"),
    CapabilityToolId::P080ClearPermanentHold => ("p080.clear_permanent_hold.v1", p080, alias: "p080_clear_permanent_hold_v1"),
    CapabilityToolId::ProviderSessionShutdown => ("provider_session.shutdown", runs, alias: "provider_session_shutdown"),
    CapabilityToolId::P083RollbackExecution => ("p083.rollback_execution", runs, alias: "p083_rollback_execution"),
    CapabilityToolId::P083SetEnforcementMode => ("p083.set_enforcement_mode", runs, alias: "p083_set_enforcement_mode"),
    CapabilityToolId::RetryRun => ("runs.retry", runs, alias: "runs_retry"),
    CapabilityToolId::SideEffectsForceReconcile => ("side_effects.force_reconcile", runs, alias: "side_effects_force_reconcile"),
    CapabilityToolId::ProviderSessionMarkProcessAbsent => ("provider_session.mark_process_absent", runs, alias: "provider_session_mark_process_absent"),
    CapabilityToolId::TempArtifactsInventoryPreview => ("temp_artifacts.inventory.preview", temp_artifacts, alias: "temp_artifacts_inventory_preview"),
}

pub fn p064_operator_tool_enabled(tool_name: &str) -> bool {
    !matches!(
        canonical_tool_name(tool_name),
        "runs.main_sync.request"
            | "runs.main_sync.retry"
            | "runs.main_sync.set_override"
            | "runs.main_sync.repair_state"
            | "runs.main_sync.record_recovery_decision"
            | "runs.knowledge_capsule.ignore"
    )
}

pub fn codex_compatible_tool(mut tool: McpTool) -> McpTool {
    tool.name = tool.name.replace('.', "_");
    tool
}

pub fn all_tool_specs() -> Vec<McpTool> {
    let mut specs: Vec<McpTool> = [
        ideas::tool_specs,
        runs::tool_specs,
        approvals::tool_specs,
        stages::tool_specs,
        reports::tool_specs,
        review_context::tool_specs,
        review_storage::tool_specs,
        artifacts::tool_specs,
        steward::tool_specs,
        runtime::tool_specs,
        effects::tool_specs,
        storage::tool_specs,
        automation::tool_specs,
        agents::tool_specs,
        p080::tool_specs,
        temp_artifacts::tool_specs,
    ]
    .into_iter()
    .flat_map(|f| f())
    .collect();
    specs.push(p114_rollout::tool_spec());
    specs.push(workflow_outputs::amend_spec());
    specs
}

fn tool_spec_by_name(specs: Vec<McpTool>, name: &str) -> McpTool {
    specs
        .into_iter()
        .find(|tool| tool.name == name)
        .expect("explicit CapabilityToolId mapping must reference a registered MCP tool")
}

// ── Shared schema & parameter helpers for tool modules ──────────────────────

pub(crate) fn tool_spec(name: &str, description: &str, input_schema: serde_json::Value) -> McpTool {
    McpTool {
        name: name.into(),
        description: description.into(),
        input_schema,
        output_schema: None,
    }
}

pub(crate) fn tool_spec_with_output(
    name: &str,
    description: &str,
    input_schema: serde_json::Value,
    output_schema: serde_json::Value,
) -> McpTool {
    McpTool {
        name: name.into(),
        description: description.into(),
        input_schema,
        output_schema: Some(output_schema),
    }
}

pub(crate) fn str_prop(description: &str) -> serde_json::Value {
    serde_json::json!({ "type": "string", "description": description })
}

pub(crate) fn enum_prop(values: &[&str], description: &str) -> serde_json::Value {
    serde_json::json!({ "type": "string", "enum": values, "description": description })
}

pub(crate) fn int_prop(description: &str) -> serde_json::Value {
    serde_json::json!({ "type": "integer", "description": description })
}

pub(crate) fn p083_caller_request_id_prop_with_desc(description: &str) -> serde_json::Value {
    serde_json::json!({
        "type": "string",
        "pattern": "^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$",
        "description": description
    })
}

pub(crate) fn p083_caller_request_id_prop() -> serde_json::Value {
    p083_caller_request_id_prop_with_desc(
        "CallerRequestId: lowercase UUIDv4 for command_idempotency_contract_v1",
    )
}

pub(crate) fn p083_lifecycle_output_schema_inner(include_journal_id: bool) -> serde_json::Value {
    let mut properties = serde_json::json!({
        "schema_version": { "type": "string" },
        "status": { "type": "string", "enum": ["accepted", "replayed", "aliased", "denied"] },
        "request_id": { "type": "string" },
        "denial": {
            "type": "object",
            "additionalProperties": false,
            "required": ["code", "message"],
            "properties": {
                "code": { "type": "string" },
                "message": { "type": "string" },
                "next_action": { "type": "string" }
            }
        }
    });
    if include_journal_id {
        properties["journal_id"] = serde_json::json!({ "type": "string" });
    }
    serde_json::json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "type": "object",
        "additionalProperties": false,
        "required": ["schema_version", "status"],
        "properties": properties
    })
}

pub(crate) fn p083_lifecycle_success_value(
    caller_request_id: &str,
    idempotency_request_id: &str,
) -> serde_json::Value {
    let status = if caller_request_id == idempotency_request_id {
        "accepted"
    } else {
        "aliased"
    };
    serde_json::json!({
        "schema_version": "p083_lifecycle_response_v1",
        "status": status,
        "request_id": idempotency_request_id
    })
}

pub(crate) fn p083_lifecycle_denial_value(
    code: &str,
    message: &str,
    next_action: Option<&str>,
) -> serde_json::Value {
    let mut denial = serde_json::json!({ "code": code, "message": message });
    if let Some(next_action) = next_action {
        denial["next_action"] = serde_json::json!(next_action);
    }
    serde_json::json!({
        "schema_version": "p083_lifecycle_response_v1",
        "status": "denied",
        "denial": denial
    })
}

pub(crate) fn req_str<'a>(params: &'a serde_json::Value, key: &str) -> anyhow::Result<&'a str> {
    params[key]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("Missing '{key}'"))
}

pub(crate) fn req_string(params: &serde_json::Value, key: &str) -> anyhow::Result<String> {
    req_str(params, key).map(str::to_string)
}

#[cfg(test)]
mod tests {
    use domain::CapabilityToolId;

    #[test]
    fn p114_amendment_routes_with_the_submission_capability() {
        assert_eq!(super::capability_id_for("workflow_outputs.amend_draft.v1"), Some(CapabilityToolId::WorkflowOutputsSubmit));
        assert_eq!(super::canonical_tool_name("workflow_outputs_amend_draft_v1"), "workflow_outputs.amend_draft.v1");
    }

    #[test]
    fn xcode_operator_capabilities_are_not_advertised_or_routed_over_mcp() {
        for id in [
            CapabilityToolId::XcodeEffectsDiagnostics,
            CapabilityToolId::XcodeEffectsReconcile,
            CapabilityToolId::XcodeProjectTrust,
            CapabilityToolId::XcodeGlobalAdmin,
        ] {
            assert!(!super::all_capability_tool_ids().contains(&id));
        }
        for name in [
            "xcode.effects.list",
            "xcode.effects.get",
            "xcode.effects.reconcile",
            "xcode.project_trust",
            "xcode.global_admin",
        ] {
            assert!(super::capability_id_for(name).is_none());
            assert!(!super::all_tool_specs().iter().any(|tool| tool.name == name));
        }
    }

    #[test]
    fn mcp_tool_converter_covers_registered_tools() {
        for (name, expected) in [
            ("runs.start", Some(CapabilityToolId::RunsStart)),
            (
                "steward.run_analysis",
                Some(CapabilityToolId::StewardRunAnalysis),
            ),
            (
                "runs.main_sync.request",
                Some(CapabilityToolId::RunsMainSyncRequest),
            ),
            (
                "runs_resume_escalation_deadline",
                Some(CapabilityToolId::RunsResumeEscalationDeadline),
            ),
            (
                "runs_resume_escalation_chain",
                Some(CapabilityToolId::RunsResumeEscalationChain),
            ),
            (
                "legacy_discovery_override_create",
                Some(CapabilityToolId::LegacyDiscoveryOverrideCreate),
            ),
            (
                "workflow_conflicts.resolve",
                Some(CapabilityToolId::WorkflowConflictsResolve),
            ),
            (
                "workflow_loop_budget.extend",
                Some(CapabilityToolId::WorkflowLoopBudgetExtend),
            ),
            (
                "workflow_conflicts_resolve",
                Some(CapabilityToolId::WorkflowConflictsResolve),
            ),
            (
                "workflow_loop_budget_extend",
                Some(CapabilityToolId::WorkflowLoopBudgetExtend),
            ),
            ("runs_list", Some(CapabilityToolId::RunsList)),
            (
                "storage.maintenance.repair_slot",
                Some(CapabilityToolId::StorageMaintenanceRepairSlot),
            ),
            (
                "storage_maintenance_repair_slot",
                Some(CapabilityToolId::StorageMaintenanceRepairSlot),
            ),
            ("missing.tool", None),
        ] {
            assert_eq!(super::capability_id_for(name), expected, "name={name}");
        }
        for (id, expected_name) in [
            (
                CapabilityToolId::RunsKnowledgeCapsuleIgnore,
                "runs.knowledge_capsule.ignore",
            ),
            (CapabilityToolId::StewardGetAnalysis, "steward.get_analysis"),
            (
                CapabilityToolId::LegacyDiscoveryOverrideCreate,
                "legacy_discovery_override_create",
            ),
            (
                CapabilityToolId::WorkflowConflictsResolve,
                "workflow_conflicts.resolve",
            ),
            (
                CapabilityToolId::WorkflowLoopBudgetExtend,
                "workflow_loop_budget.extend",
            ),
        ] {
            assert_eq!(super::mcp_tool_for(id).name, expected_name);
        }
        for (id, expected_name) in [
            (
                CapabilityToolId::RunsResumeEscalationDeadline,
                "runs.resume_escalation_deadline",
            ),
            (
                CapabilityToolId::RunsResumeEscalationChain,
                "runs.resume_escalation_chain",
            ),
        ] {
            let tool = super::mcp_tool_for(id);
            assert_eq!(tool.name, expected_name);
            assert_eq!(tool.input_schema["additionalProperties"], false);
            assert!(tool.output_schema.is_some());
        }
    }

    #[test]
    fn all_capability_tool_ids_resolve_to_registered_tool_specs() {
        for tool_id in super::all_capability_tool_ids() {
            let tool = super::mcp_tool_for(tool_id);
            assert!(
                super::capability_id_for(&tool.name).is_some(),
                "registered tool {} must map back to a capability id",
                tool.name
            );
        }
    }

    #[test]
    fn p064_operator_tools_are_registered_but_hidden_until_modes_enable_runtime() {
        assert_eq!(
            super::capability_id_for("runs.main_sync.request"),
            Some(CapabilityToolId::RunsMainSyncRequest)
        );
        assert_eq!(
            super::capability_id_for("runs.knowledge_capsule.ignore"),
            Some(CapabilityToolId::RunsKnowledgeCapsuleIgnore)
        );
        assert!(!super::p064_operator_tool_enabled("runs.main_sync.request"));
        assert!(!super::p064_operator_tool_enabled(
            "runs.knowledge_capsule.ignore"
        ));
        assert!(super::p064_operator_tool_enabled("runs.get"));
    }

    #[test]
    fn proposal_087_repair_slot_tool_is_registered_for_codex_aliases() {
        assert_eq!(
            super::canonical_tool_name("storage_maintenance_repair_slot"),
            "storage.maintenance.repair_slot"
        );
        assert_eq!(
            super::capability_id_for("storage_maintenance_repair_slot"),
            Some(CapabilityToolId::StorageMaintenanceRepairSlot)
        );
        assert_eq!(
            super::mcp_tool_for(CapabilityToolId::StorageMaintenanceRepairSlot).name,
            "storage.maintenance.repair_slot"
        );
    }
}

pub mod review_storage;
