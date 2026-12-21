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

pub fn all_capability_tool_ids() -> [CapabilityToolId; 72] {
    [
        CapabilityToolId::IdeasCreate,
        CapabilityToolId::IdeasList,
        CapabilityToolId::RunsStart,
        CapabilityToolId::RunsList,
        CapabilityToolId::RunsGet,
        CapabilityToolId::RunsContinuationPreview,
        CapabilityToolId::RunsContinueBlocked,
        CapabilityToolId::RunsContinuationGet,
        CapabilityToolId::RunsContinuationActivate,
        CapabilityToolId::RunsContinuationReconcile,
        CapabilityToolId::RunsContinuationAbort,
        CapabilityToolId::RunsMainSyncRequest,
        CapabilityToolId::RunsMainSyncRetry,
        CapabilityToolId::RunsMainSyncSetOverride,
        CapabilityToolId::RunsMainSyncRepairState,
        CapabilityToolId::RunsMainSyncRecordRecoveryDecision,
        CapabilityToolId::RunsKnowledgeCapsuleIgnore,
        CapabilityToolId::RunsRetrofitCatalogSnapshot,
        CapabilityToolId::RunsCancel,
        CapabilityToolId::RunsResumeEscalationDeadline,
        CapabilityToolId::RunsResumeEscalationChain,
        CapabilityToolId::ApprovalsList,
        CapabilityToolId::ApprovalsResolve,
        CapabilityToolId::StagesRetry,
        CapabilityToolId::StagesConsumeProviderQuotaHold,
        CapabilityToolId::WorkflowConflictsResolve,
        CapabilityToolId::WorkflowLoopBudgetExtend,
        CapabilityToolId::LegacyDiscoveryOverrideCreate,
        CapabilityToolId::ReportsGet,
        CapabilityToolId::ArtifactsOverrideContract,
        CapabilityToolId::WorkflowOutputsSubmit,
        CapabilityToolId::ReviewEvidenceRead,
        CapabilityToolId::ReviewContextGet,
        CapabilityToolId::ReviewHistorySearch,
        CapabilityToolId::ReviewStorageRead,
        CapabilityToolId::ReviewStorageManage,
        CapabilityToolId::P114RolloutManage,
        CapabilityToolId::ReviewSourceAccessConfigure,
        CapabilityToolId::ReviewContextAdmissionConfigure,
        CapabilityToolId::StewardRunAnalysis,
        CapabilityToolId::StewardListAnalyses,
        CapabilityToolId::StewardGetAnalysis,
        CapabilityToolId::RuntimeHealth,
        CapabilityToolId::OperatorAlertsList,
        CapabilityToolId::StorageHealth,
        CapabilityToolId::StorageWritePressure,
        CapabilityToolId::StorageEvidenceSpoolSummary,
        CapabilityToolId::StorageReconcileEvidenceOrphans,
        CapabilityToolId::ProposalGateSettle,
        CapabilityToolId::EffectsList,
        CapabilityToolId::EffectsInspect,
        CapabilityToolId::EffectsReconcile,
        CapabilityToolId::EffectsMarkConflict,
        CapabilityToolId::EffectsMarkUnrecoverable,
        CapabilityToolId::EffectsClearAfterManualVerification,
        CapabilityToolId::StorageMaintenanceRepairSlot,
        CapabilityToolId::StorageProjectionsClearBacklog,
        CapabilityToolId::StorageProjectionsClearPoison,
        CapabilityToolId::AgentsContinuationStatus,
        CapabilityToolId::AgentsContinuationCandidates,
        CapabilityToolId::AgentsContinueWork,
        CapabilityToolId::AutomationAutoRetryLatest,
        CapabilityToolId::P080DiagnosticsGet,
        CapabilityToolId::P080ReconcileRequest,
        CapabilityToolId::P080ClearPermanentHold,
        CapabilityToolId::ProviderSessionShutdown,
        CapabilityToolId::P083RollbackExecution,
        CapabilityToolId::P083SetEnforcementMode,
        CapabilityToolId::RetryRun,
        CapabilityToolId::SideEffectsForceReconcile,
        CapabilityToolId::ProviderSessionMarkProcessAbsent,
        CapabilityToolId::TempArtifactsInventoryPreview,
    ]
}

pub fn p064_operator_tool_enabled(tool_name: &str) -> bool {
    let tool_name = canonical_tool_name(tool_name);
    !matches!(
        tool_name,
        "runs.main_sync.request"
            | "runs.main_sync.retry"
            | "runs.main_sync.set_override"
            | "runs.main_sync.repair_state"
            | "runs.main_sync.record_recovery_decision"
            | "runs.knowledge_capsule.ignore"
    )
}

pub fn capability_id_for(tool_name: &str) -> Option<CapabilityToolId> {
    let tool_name = canonical_tool_name(tool_name);
    match tool_name {
        "review_history.list.v1" => Some(CapabilityToolId::ReviewContextGet),
        "review_history.search.v1" => Some(CapabilityToolId::ReviewHistorySearch),
        p114_rollout::NAME => Some(CapabilityToolId::P114RolloutManage),
        "review_storage.get.v1" => Some(CapabilityToolId::ReviewStorageRead),
        "review_storage.route.v1" | "review_storage.backup.v1" | "review_storage.backup.cancel.v1" | "review_storage.archive.v1" | "review_storage.restore.v1" | "review_storage.admission.get.v1" | "review_storage.admission.attest.v1" | "review_storage.admission.disable.v1" => Some(CapabilityToolId::ReviewStorageManage),
        "ideas.create" => Some(CapabilityToolId::IdeasCreate),
        "ideas.list" => Some(CapabilityToolId::IdeasList),
        "runs.start" => Some(CapabilityToolId::RunsStart),
        "runs.list" => Some(CapabilityToolId::RunsList),
        "runs.get" => Some(CapabilityToolId::RunsGet),
        "runs.continuation_preview" => Some(CapabilityToolId::RunsContinuationPreview),
        "runs.continue_blocked" => Some(CapabilityToolId::RunsContinueBlocked),
        "runs.continuation_get" => Some(CapabilityToolId::RunsContinuationGet),
        "runs.continuation_activate" => Some(CapabilityToolId::RunsContinuationActivate),
        "runs.continuation_reconcile" => Some(CapabilityToolId::RunsContinuationReconcile),
        "runs.continuation_abort" => Some(CapabilityToolId::RunsContinuationAbort),
        "runs.main_sync.request" => Some(CapabilityToolId::RunsMainSyncRequest),
        "runs.main_sync.retry" => Some(CapabilityToolId::RunsMainSyncRetry),
        "runs.main_sync.set_override" => Some(CapabilityToolId::RunsMainSyncSetOverride),
        "runs.main_sync.repair_state" => Some(CapabilityToolId::RunsMainSyncRepairState),
        "runs.main_sync.record_recovery_decision" => {
            Some(CapabilityToolId::RunsMainSyncRecordRecoveryDecision)
        }
        "runs.knowledge_capsule.ignore" => Some(CapabilityToolId::RunsKnowledgeCapsuleIgnore),
        "runs.retrofit_catalog_snapshot" => Some(CapabilityToolId::RunsRetrofitCatalogSnapshot),
        "runs.cancel" => Some(CapabilityToolId::RunsCancel),
        "runs.resume_escalation_deadline" => Some(CapabilityToolId::RunsResumeEscalationDeadline),
        "runs.resume_escalation_chain" => Some(CapabilityToolId::RunsResumeEscalationChain),
        "approvals.list" => Some(CapabilityToolId::ApprovalsList),
        "approvals.resolve" => Some(CapabilityToolId::ApprovalsResolve),
        "stages.retry" => Some(CapabilityToolId::StagesRetry),
        "stages.consume_provider_quota_hold" => {
            Some(CapabilityToolId::StagesConsumeProviderQuotaHold)
        }
        "workflow_conflicts.resolve" => Some(CapabilityToolId::WorkflowConflictsResolve),
        "workflow_loop_budget.extend" => Some(CapabilityToolId::WorkflowLoopBudgetExtend),
        "legacy_discovery_override_create" => Some(CapabilityToolId::LegacyDiscoveryOverrideCreate),
        "reports.get" => Some(CapabilityToolId::ReportsGet),
        "artifacts.override_contract" => Some(CapabilityToolId::ArtifactsOverrideContract),
        "review_evidence.read.v1" => Some(CapabilityToolId::ReviewEvidenceRead),
        "review_context.get.v1" => Some(CapabilityToolId::ReviewContextGet),
        "review_context.admission.get.v1" | "review_context.admission.attest.v1" | "review_context.admission.enable.v1" | "review_context.admission.disable.v1" => Some(CapabilityToolId::ReviewContextAdmissionConfigure),
        "review_source_access.configure.v1" => Some(CapabilityToolId::ReviewSourceAccessConfigure),
        "workflow_outputs.submit" | "workflow_outputs.amend_draft.v1" => Some(CapabilityToolId::WorkflowOutputsSubmit),
        "steward.run_analysis" => Some(CapabilityToolId::StewardRunAnalysis),
        "steward.list_analyses" => Some(CapabilityToolId::StewardListAnalyses),
        "steward.get_analysis" => Some(CapabilityToolId::StewardGetAnalysis),
        "runtime.health" => Some(CapabilityToolId::RuntimeHealth),
        "boundary.runtime.get" => Some(CapabilityToolId::RuntimeHealth),
        "operator.alerts.list" => Some(CapabilityToolId::OperatorAlertsList),
        "storage.health" => Some(CapabilityToolId::StorageHealth),
        "storage.write_pressure" => Some(CapabilityToolId::StorageWritePressure),
        "storage.evidence_spool_summary" => Some(CapabilityToolId::StorageEvidenceSpoolSummary),
        "storage.reconcile_evidence_orphans" => {
            Some(CapabilityToolId::StorageReconcileEvidenceOrphans)
        }
        "runs.settle_proposal_gate" => Some(CapabilityToolId::ProposalGateSettle),
        "effects.list" => Some(CapabilityToolId::EffectsList),
        "effects.inspect" => Some(CapabilityToolId::EffectsInspect),
        "effects.reconcile" => Some(CapabilityToolId::EffectsReconcile),
        "effects.mark_conflict" => Some(CapabilityToolId::EffectsMarkConflict),
        "effects.mark_unrecoverable" => Some(CapabilityToolId::EffectsMarkUnrecoverable),
        "effects.clear_after_manual_verification" => {
            Some(CapabilityToolId::EffectsClearAfterManualVerification)
        }
        "storage.maintenance.repair_slot" => Some(CapabilityToolId::StorageMaintenanceRepairSlot),
        "storage.projections.clear_backlog" => {
            Some(CapabilityToolId::StorageProjectionsClearBacklog)
        }
        "storage.projections.clear_poison" => Some(CapabilityToolId::StorageProjectionsClearPoison),
        "agents.continuation_status" => Some(CapabilityToolId::AgentsContinuationStatus),
        "agents.continuation_candidates" => Some(CapabilityToolId::AgentsContinuationCandidates),
        "agents.continue_work" => Some(CapabilityToolId::AgentsContinueWork),
        "automation.auto_retry.latest" => Some(CapabilityToolId::AutomationAutoRetryLatest),
        "p080.diagnostics.get.v1" => Some(CapabilityToolId::P080DiagnosticsGet),
        "p080.reconcile.request.v1" => Some(CapabilityToolId::P080ReconcileRequest),
        "p080.clear_permanent_hold.v1" => Some(CapabilityToolId::P080ClearPermanentHold),
        "provider_session.shutdown" => Some(CapabilityToolId::ProviderSessionShutdown),
        "provider_session.mark_process_absent" => {
            Some(CapabilityToolId::ProviderSessionMarkProcessAbsent)
        }
        "p083.rollback_execution" => Some(CapabilityToolId::P083RollbackExecution),
        "p083.set_enforcement_mode" => Some(CapabilityToolId::P083SetEnforcementMode),
        "runs.retry" => Some(CapabilityToolId::RetryRun),
        "side_effects.force_reconcile" => Some(CapabilityToolId::SideEffectsForceReconcile),
        "temp_artifacts.inventory.preview" => Some(CapabilityToolId::TempArtifactsInventoryPreview),
        _ => None,
    }
}

pub fn canonical_tool_name(tool_name: &str) -> &str {
    match tool_name {
        "ideas_create" => "ideas.create",
        "ideas_list" => "ideas.list",
        "runs_start" => "runs.start",
        "runs_list" => "runs.list",
        "runs_get" => "runs.get",
        "runs_continuation_preview" => "runs.continuation_preview",
        "runs_continue_blocked" => "runs.continue_blocked",
        "runs_continuation_get" => "runs.continuation_get",
        "runs_continuation_activate" => "runs.continuation_activate",
        "runs_continuation_reconcile" => "runs.continuation_reconcile",
        "runs_continuation_abort" => "runs.continuation_abort",
        "runs_main_sync_request" => "runs.main_sync.request",
        "runs_main_sync_retry" => "runs.main_sync.retry",
        "runs_main_sync_set_override" => "runs.main_sync.set_override",
        "runs_main_sync_repair_state" => "runs.main_sync.repair_state",
        "runs_main_sync_record_recovery_decision" => "runs.main_sync.record_recovery_decision",
        "runs_knowledge_capsule_ignore" => "runs.knowledge_capsule.ignore",
        "runs_retrofit_catalog_snapshot" => "runs.retrofit_catalog_snapshot",
        "runs_cancel" => "runs.cancel",
        "runs_resume_escalation_deadline" => "runs.resume_escalation_deadline",
        "runs_resume_escalation_chain" => "runs.resume_escalation_chain",
        "approvals_list" => "approvals.list",
        "approvals_resolve" => "approvals.resolve",
        "stages_retry" => "stages.retry",
        "stages_consume_provider_quota_hold" => "stages.consume_provider_quota_hold",
        "workflow_conflicts_resolve" => "workflow_conflicts.resolve",
        "workflow_loop_budget_extend" => "workflow_loop_budget.extend",
        "reports_get" => "reports.get",
        "artifacts_override_contract" => "artifacts.override_contract",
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
        "steward_run_analysis" => "steward.run_analysis",
        "steward_list_analyses" => "steward.list_analyses",
        "steward_get_analysis" => "steward.get_analysis",
        "runtime_health" => "runtime.health",
        "boundary_runtime_get" => "boundary.runtime.get",
        "operator_alerts_list" => "operator.alerts.list",
        "effects_list" => "effects.list",
        "effects_inspect" => "effects.inspect",
        "effects_reconcile" => "effects.reconcile",
        "effects_mark_conflict" => "effects.mark_conflict",
        "effects_mark_unrecoverable" => "effects.mark_unrecoverable",
        "effects_clear_after_manual_verification" => "effects.clear_after_manual_verification",
        "storage_health" => "storage.health",
        "storage_write_pressure" => "storage.write_pressure",
        "storage_evidence_spool_summary" => "storage.evidence_spool_summary",
        "storage_reconcile_evidence_orphans" => "storage.reconcile_evidence_orphans",
        "storage_maintenance_repair_slot" => "storage.maintenance.repair_slot",
        "storage_projections_clear_backlog" => "storage.projections.clear_backlog",
        "storage_projections_clear_poison" => "storage.projections.clear_poison",
        "agents_continuation_status" => "agents.continuation_status",
        "agents_continuation_candidates" => "agents.continuation_candidates",
        "agents_continue_work" => "agents.continue_work",
        "automation_auto_retry_latest" => "automation.auto_retry.latest",
        "p080_diagnostics_get_v1" => "p080.diagnostics.get.v1",
        "p080_reconcile_request_v1" => "p080.reconcile.request.v1",
        "p080_clear_permanent_hold_v1" => "p080.clear_permanent_hold.v1",
        "provider_session_shutdown" => "provider_session.shutdown",
        "provider_session_mark_process_absent" => "provider_session.mark_process_absent",
        "p083_rollback_execution" => "p083.rollback_execution",
        "p083_set_enforcement_mode" => "p083.set_enforcement_mode",
        "runs_retry" => "runs.retry",
        "side_effects_force_reconcile" => "side_effects.force_reconcile",
        "temp_artifacts_inventory_preview" => "temp_artifacts.inventory.preview",
        _ => tool_name,
    }
}

pub fn codex_compatible_tool(mut tool: McpTool) -> McpTool {
    tool.name = tool.name.replace('.', "_");
    tool
}

pub fn mcp_tool_for(id: CapabilityToolId) -> McpTool {
    match id {
        CapabilityToolId::RunsContinuationPreview => {
            tool_spec_by_name(run_continuations::tool_specs(), "runs.continuation_preview")
        }
        CapabilityToolId::RunsContinueBlocked => {
            tool_spec_by_name(run_continuations::tool_specs(), "runs.continue_blocked")
        }
        CapabilityToolId::RunsContinuationGet => {
            tool_spec_by_name(run_continuations::tool_specs(), "runs.continuation_get")
        }
        CapabilityToolId::RunsContinuationActivate => tool_spec_by_name(
            run_continuations::tool_specs(),
            "runs.continuation_activate",
        ),
        CapabilityToolId::RunsContinuationReconcile => tool_spec_by_name(
            run_continuations::tool_specs(),
            "runs.continuation_reconcile",
        ),
        CapabilityToolId::RunsContinuationAbort => {
            tool_spec_by_name(run_continuations::tool_specs(), "runs.continuation_abort")
        }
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
        | CapabilityToolId::XcodeGlobalAdmin => panic!("operator-only capability has no MCP tool"),
        CapabilityToolId::IdeasCreate => tool_spec_by_name(ideas::tool_specs(), "ideas.create"),
        CapabilityToolId::IdeasList => tool_spec_by_name(ideas::tool_specs(), "ideas.list"),
        CapabilityToolId::RunsStart => tool_spec_by_name(runs::tool_specs(), "runs.start"),
        CapabilityToolId::RunsList => tool_spec_by_name(runs::tool_specs(), "runs.list"),
        CapabilityToolId::RunsGet => tool_spec_by_name(runs::tool_specs(), "runs.get"),
        CapabilityToolId::RunsMainSyncRequest => {
            tool_spec_by_name(runs::tool_specs(), "runs.main_sync.request")
        }
        CapabilityToolId::RunsMainSyncRetry => {
            tool_spec_by_name(runs::tool_specs(), "runs.main_sync.retry")
        }
        CapabilityToolId::RunsMainSyncSetOverride => {
            tool_spec_by_name(runs::tool_specs(), "runs.main_sync.set_override")
        }
        CapabilityToolId::RunsMainSyncRepairState => {
            tool_spec_by_name(runs::tool_specs(), "runs.main_sync.repair_state")
        }
        CapabilityToolId::RunsMainSyncRecordRecoveryDecision => tool_spec_by_name(
            runs::tool_specs(),
            "runs.main_sync.record_recovery_decision",
        ),
        CapabilityToolId::RunsKnowledgeCapsuleIgnore => {
            tool_spec_by_name(runs::tool_specs(), "runs.knowledge_capsule.ignore")
        }
        CapabilityToolId::RunsRetrofitCatalogSnapshot => {
            tool_spec_by_name(runs::tool_specs(), "runs.retrofit_catalog_snapshot")
        }
        CapabilityToolId::RunsCancel => tool_spec_by_name(runs::tool_specs(), "runs.cancel"),
        CapabilityToolId::RunsResumeEscalationDeadline => {
            tool_spec_by_name(runs::tool_specs(), "runs.resume_escalation_deadline")
        }
        CapabilityToolId::RunsResumeEscalationChain => {
            tool_spec_by_name(runs::tool_specs(), "runs.resume_escalation_chain")
        }
        CapabilityToolId::ApprovalsList => {
            tool_spec_by_name(approvals::tool_specs(), "approvals.list")
        }
        CapabilityToolId::ApprovalsResolve => {
            tool_spec_by_name(approvals::tool_specs(), "approvals.resolve")
        }
        CapabilityToolId::StagesRetry => tool_spec_by_name(stages::tool_specs(), "stages.retry"),
        CapabilityToolId::StagesConsumeProviderQuotaHold => {
            tool_spec_by_name(stages::tool_specs(), "stages.consume_provider_quota_hold")
        }
        CapabilityToolId::WorkflowConflictsResolve => {
            tool_spec_by_name(stages::tool_specs(), "workflow_conflicts.resolve")
        }
        CapabilityToolId::WorkflowLoopBudgetExtend => {
            tool_spec_by_name(stages::tool_specs(), "workflow_loop_budget.extend")
        }
        CapabilityToolId::LegacyDiscoveryOverrideCreate => {
            tool_spec_by_name(stages::tool_specs(), "legacy_discovery_override_create")
        }
        CapabilityToolId::ReportsGet => tool_spec_by_name(reports::tool_specs(), "reports.get"),
        CapabilityToolId::ArtifactsOverrideContract => {
            tool_spec_by_name(artifacts::tool_specs(), "artifacts.override_contract")
        }
        CapabilityToolId::StewardRunAnalysis => {
            tool_spec_by_name(steward::tool_specs(), "steward.run_analysis")
        }
        CapabilityToolId::StewardListAnalyses => {
            tool_spec_by_name(steward::tool_specs(), "steward.list_analyses")
        }
        CapabilityToolId::StewardGetAnalysis => {
            tool_spec_by_name(steward::tool_specs(), "steward.get_analysis")
        }
        CapabilityToolId::RuntimeHealth => {
            tool_spec_by_name(runtime::tool_specs(), "runtime.health")
        }
        CapabilityToolId::OperatorAlertsList => {
            tool_spec_by_name(runtime::tool_specs(), "operator.alerts.list")
        }
        CapabilityToolId::StorageHealth => {
            tool_spec_by_name(storage::tool_specs(), "storage.health")
        }
        CapabilityToolId::StorageWritePressure => {
            tool_spec_by_name(storage::tool_specs(), "storage.write_pressure")
        }
        CapabilityToolId::StorageEvidenceSpoolSummary => {
            tool_spec_by_name(storage::tool_specs(), "storage.evidence_spool_summary")
        }
        CapabilityToolId::StorageReconcileEvidenceOrphans => {
            tool_spec_by_name(storage::tool_specs(), "storage.reconcile_evidence_orphans")
        }
        CapabilityToolId::ProposalGateSettle => {
            tool_spec_by_name(runs::tool_specs(), "runs.settle_proposal_gate")
        }
        CapabilityToolId::EffectsList => tool_spec_by_name(effects::tool_specs(), "effects.list"),
        CapabilityToolId::EffectsInspect => {
            tool_spec_by_name(effects::tool_specs(), "effects.inspect")
        }
        CapabilityToolId::EffectsReconcile => {
            tool_spec_by_name(effects::tool_specs(), "effects.reconcile")
        }
        CapabilityToolId::EffectsMarkConflict => {
            tool_spec_by_name(effects::tool_specs(), "effects.mark_conflict")
        }
        CapabilityToolId::EffectsMarkUnrecoverable => {
            tool_spec_by_name(effects::tool_specs(), "effects.mark_unrecoverable")
        }
        CapabilityToolId::EffectsClearAfterManualVerification => tool_spec_by_name(
            effects::tool_specs(),
            "effects.clear_after_manual_verification",
        ),
        CapabilityToolId::StorageMaintenanceRepairSlot => {
            tool_spec_by_name(storage::tool_specs(), "storage.maintenance.repair_slot")
        }
        CapabilityToolId::StorageProjectionsClearBacklog => {
            tool_spec_by_name(storage::tool_specs(), "storage.projections.clear_backlog")
        }
        CapabilityToolId::StorageProjectionsClearPoison => {
            tool_spec_by_name(storage::tool_specs(), "storage.projections.clear_poison")
        }
        CapabilityToolId::AgentsContinuationStatus => {
            tool_spec_by_name(agents::tool_specs(), "agents.continuation_status")
        }
        CapabilityToolId::AgentsContinuationCandidates => {
            tool_spec_by_name(agents::tool_specs(), "agents.continuation_candidates")
        }
        CapabilityToolId::AgentsContinueWork => {
            tool_spec_by_name(agents::tool_specs(), "agents.continue_work")
        }
        CapabilityToolId::AutomationAutoRetryLatest => {
            tool_spec_by_name(automation::tool_specs(), "automation.auto_retry.latest")
        }
        CapabilityToolId::P080DiagnosticsGet => {
            tool_spec_by_name(p080::tool_specs(), "p080.diagnostics.get.v1")
        }
        CapabilityToolId::P080ReconcileRequest => {
            tool_spec_by_name(p080::tool_specs(), "p080.reconcile.request.v1")
        }
        CapabilityToolId::P080ClearPermanentHold => {
            tool_spec_by_name(p080::tool_specs(), "p080.clear_permanent_hold.v1")
        }
        CapabilityToolId::ProviderSessionShutdown => {
            tool_spec_by_name(runs::tool_specs(), "provider_session.shutdown")
        }
        CapabilityToolId::ProviderSessionMarkProcessAbsent => {
            tool_spec_by_name(runs::tool_specs(), "provider_session.mark_process_absent")
        }
        CapabilityToolId::P083RollbackExecution => {
            tool_spec_by_name(runs::tool_specs(), "p083.rollback_execution")
        }
        CapabilityToolId::P083SetEnforcementMode => {
            tool_spec_by_name(runs::tool_specs(), "p083.set_enforcement_mode")
        }
        CapabilityToolId::RetryRun => tool_spec_by_name(runs::tool_specs(), "runs.retry"),
        CapabilityToolId::SideEffectsForceReconcile => {
            tool_spec_by_name(runs::tool_specs(), "side_effects.force_reconcile")
        }
        CapabilityToolId::TempArtifactsInventoryPreview => tool_spec_by_name(
            temp_artifacts::tool_specs(),
            "temp_artifacts.inventory.preview",
        ),
    }
}

pub fn all_tool_specs() -> Vec<McpTool> {
    let mut specs = Vec::new();
    specs.extend(ideas::tool_specs());
    specs.extend(runs::tool_specs());
    specs.extend(approvals::tool_specs());
    specs.extend(stages::tool_specs());
    specs.extend(reports::tool_specs());
    specs.extend(review_context::tool_specs());
    specs.extend(review_storage::tool_specs());
    specs.push(p114_rollout::tool_spec());
    specs.extend(artifacts::tool_specs());
    specs.extend(steward::tool_specs());
    specs.extend(runtime::tool_specs());
    specs.extend(effects::tool_specs());
    specs.extend(storage::tool_specs());
    specs.extend(automation::tool_specs());
    specs.extend(agents::tool_specs());
    specs.extend(p080::tool_specs());
    specs.extend(temp_artifacts::tool_specs());
    specs.push(workflow_outputs::amend_spec());
    specs
}

fn tool_spec_by_name(specs: Vec<McpTool>, name: &str) -> McpTool {
    specs
        .into_iter()
        .find(|tool| tool.name == name)
        .expect("explicit CapabilityToolId mapping must reference a registered MCP tool")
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
        assert_eq!(
            super::capability_id_for("runs.start"),
            Some(CapabilityToolId::RunsStart)
        );
        assert_eq!(
            super::capability_id_for("steward.run_analysis"),
            Some(CapabilityToolId::StewardRunAnalysis)
        );
        assert_eq!(
            super::capability_id_for("runs.main_sync.request"),
            Some(CapabilityToolId::RunsMainSyncRequest)
        );
        assert_eq!(
            super::mcp_tool_for(CapabilityToolId::RunsKnowledgeCapsuleIgnore).name,
            "runs.knowledge_capsule.ignore"
        );
        assert_eq!(
            super::capability_id_for("runs_resume_escalation_deadline"),
            Some(CapabilityToolId::RunsResumeEscalationDeadline)
        );
        let resume_tool = super::mcp_tool_for(CapabilityToolId::RunsResumeEscalationDeadline);
        assert_eq!(resume_tool.name, "runs.resume_escalation_deadline");
        assert_eq!(resume_tool.input_schema["additionalProperties"], false);
        assert!(resume_tool.output_schema.is_some());
        assert_eq!(
            super::capability_id_for("runs_resume_escalation_chain"),
            Some(CapabilityToolId::RunsResumeEscalationChain)
        );
        let chain_resume_tool = super::mcp_tool_for(CapabilityToolId::RunsResumeEscalationChain);
        assert_eq!(chain_resume_tool.name, "runs.resume_escalation_chain");
        assert_eq!(
            chain_resume_tool.input_schema["additionalProperties"],
            false
        );
        assert!(chain_resume_tool.output_schema.is_some());
        assert_eq!(
            super::capability_id_for("legacy_discovery_override_create"),
            Some(CapabilityToolId::LegacyDiscoveryOverrideCreate)
        );
        assert_eq!(
            super::capability_id_for("workflow_conflicts.resolve"),
            Some(CapabilityToolId::WorkflowConflictsResolve)
        );
        assert_eq!(
            super::capability_id_for("workflow_loop_budget.extend"),
            Some(CapabilityToolId::WorkflowLoopBudgetExtend)
        );
        assert_eq!(
            super::capability_id_for("workflow_conflicts_resolve"),
            Some(CapabilityToolId::WorkflowConflictsResolve)
        );
        assert_eq!(
            super::capability_id_for("workflow_loop_budget_extend"),
            Some(CapabilityToolId::WorkflowLoopBudgetExtend)
        );
        assert_eq!(
            super::capability_id_for("runs_list"),
            Some(CapabilityToolId::RunsList)
        );
        assert_eq!(
            super::capability_id_for("storage.maintenance.repair_slot"),
            Some(CapabilityToolId::StorageMaintenanceRepairSlot)
        );
        assert_eq!(
            super::capability_id_for("storage_maintenance_repair_slot"),
            Some(CapabilityToolId::StorageMaintenanceRepairSlot)
        );
        assert_eq!(
            super::mcp_tool_for(CapabilityToolId::StewardGetAnalysis).name,
            "steward.get_analysis"
        );
        assert_eq!(
            super::mcp_tool_for(CapabilityToolId::LegacyDiscoveryOverrideCreate).name,
            "legacy_discovery_override_create"
        );
        assert_eq!(
            super::mcp_tool_for(CapabilityToolId::WorkflowConflictsResolve).name,
            "workflow_conflicts.resolve"
        );
        assert_eq!(
            super::mcp_tool_for(CapabilityToolId::WorkflowLoopBudgetExtend).name,
            "workflow_loop_budget.extend"
        );
        assert_eq!(super::capability_id_for("missing.tool"), None);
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
