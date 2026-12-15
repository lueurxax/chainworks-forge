use serde::{Deserialize, Serialize};

use crate::discovery::LegacyBroadDiscoveryPolicy;
use crate::ids::{AgentExecutionId, ApprovalId, IdeaId, RunId, StageExecutionId};
use crate::mediation::MediationConfirmationDecision;
use crate::risk_lineage::RiskAcceptanceLineage;

crate::enum_text::impl_text_codec! {
    #[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum PrincipalClass {
        Operator => "operator",
        Agent => "agent",
        Observer => "observer",
        ReadOnlyOperator => "read_only_operator",
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Command {
    CreateIdea(CreateIdeaCmd),
    StartRun(StartRunCmd),
    ApproveStage(ApproveStageCmd),
    RejectStage(RejectStageCmd),
    RetryStage(RetryStageCmd),
    ConsumeProviderQuotaHold(ConsumeProviderQuotaHoldCmd),
    ResolveWorkflowConflictTransition(ResolveWorkflowConflictTransitionCmd),
    ExtendWorkflowLoopBudget(ExtendWorkflowLoopBudgetCmd),
    OverrideLegacyDiscoveryPolicy(OverrideLegacyDiscoveryPolicyCmd),
    MainSyncRequest(MainSyncRequestCmd),
    MainSyncRetry(MainSyncRetryCmd),
    MainSyncSetRunOverride(MainSyncSetRunOverrideCmd),
    MainSyncRepairState(MainSyncRepairStateCmd),
    MainSyncRecordRecoveryDecision(MainSyncRecordRecoveryDecisionCmd),
    KnowledgeCapsuleIgnore(KnowledgeCapsuleIgnoreCmd),
    RetrofitCatalogSnapshot(RetrofitCatalogSnapshotCmd),
    CancelRun(CancelRunCmd),
    RetryRun(RetryRunCmd),
    ResetSession(ResetSessionCmd),
    RunStewardAnalysis(RunStewardAnalysisCmd),
    OverrideArtifactContract(OverrideArtifactContractCmd),
    ResolveLeadMediationConfirmation(ResolveLeadMediationConfirmationCmd),
    ResolveApproval(ResolveApprovalCmd),
    SettleProposalGate(SettleProposalGateCmd),
    ShutdownProviderSession(ShutdownProviderSessionCmd),
    P083RollbackExecution(P083RollbackExecutionCmd),
    P083SetEnforcementMode(P083SetEnforcementModeCmd),
    ForceReconcileSideEffect(ForceReconcileSideEffectCmd),
    MarkProviderSessionProcessAbsent(MarkProviderSessionProcessAbsentCmd),
    ResumeEscalationDeadline(ResumeEscalationDeadlineCmd),
    ResumeEscalationChain(ResumeEscalationChainCmd),
}

macro_rules! cmd_structs {
    ($($(#[$m:meta])* pub struct $name:ident { $($body:tt)* })*) => {
        $(
            $(#[$m])*
            #[derive(Clone, Debug, Serialize, Deserialize)]
            pub struct $name { $($body)* }
        )*
    };
}

macro_rules! eq_cmd_structs {
    ($($(#[$m:meta])* pub struct $name:ident { $($body:tt)* })*) => {
        $(
            $(#[$m])*
            #[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
            pub struct $name { $($body)* }
        )*
    };
}

cmd_structs! {
    pub struct CreateIdeaCmd {
        pub title: String,
        pub body: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub workspace_root_path: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub project_key: Option<String>,
    }
    pub struct StartRunCmd {
        pub idea_id: IdeaId,
        pub workflow_id: String,
        pub workflow_title: String,
        pub workspace_root: String,
        pub artifact_root: String,
        pub delivery_configuration_json: Option<String>,
        pub workflow_yaml_path: String,
        pub agent_catalog_yaml_path: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub review_routing_json: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub rollout_contract_preflight_policy_json: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub closeout_readiness_mode: Option<String>,
    }
    pub struct ApproveStageCmd {
        pub run_id: RunId,
        pub stage_id: String,
        pub comment: Option<String>,
    }
    pub struct RejectStageCmd {
        pub run_id: RunId,
        pub stage_id: String,
        pub comment: Option<String>,
    }
    pub struct RetryStageCmd {
        pub run_id: RunId,
        pub stage_id: String,
        #[serde(default)]
        pub consume_quota_budget_now: bool,
        #[serde(default)]
        pub agent_execution_id: Option<AgentExecutionId>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub legacy_discovery_override_policy: Option<LegacyBroadDiscoveryPolicy>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub legacy_discovery_override_reason: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub operator_instruction: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub request_id: Option<String>,
    }
    pub struct ConsumeProviderQuotaHoldCmd {
        pub run_id: RunId,
        pub stage_id: String,
        pub reason: String,
    }
    pub struct ResumeEscalationDeadlineCmd {
        pub run_id: RunId,
        pub escalation_ledger_id: String,
        pub reason: String,
        pub idempotency_key: String,
    }
    pub struct ResumeEscalationChainCmd {
        pub run_id: RunId,
        pub escalation_ledger_id: String,
        pub target_tier_id: String,
        pub reason: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub operator_instruction: Option<String>,
        pub idempotency_key: String,
    }
    pub struct ResolveWorkflowConflictTransitionCmd {
        pub run_id: RunId,
        pub conflict_id: String,
        pub selected_transition_id: String,
        pub resolution_reason: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub operator_instruction: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub loop_budget_extension: Option<WorkflowLoopBudgetExtensionCmd>,
    }
    pub struct WorkflowLoopBudgetExtensionCmd {
        pub counter: String,
        pub additional_cycles: u32,
        pub reason: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub target_conflict_id: Option<String>,
    }
    pub struct ExtendWorkflowLoopBudgetCmd {
        pub run_id: RunId,
        pub extension: WorkflowLoopBudgetExtensionCmd,
    }
    pub struct OverrideLegacyDiscoveryPolicyCmd {
        pub run_id: RunId,
        pub stage_id: String,
        pub target_stage_execution_id: StageExecutionId,
        pub target_attempt_number: i64,
        pub legacy_discovery_override_policy: LegacyBroadDiscoveryPolicy,
        pub legacy_discovery_override_reason: String,
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CatalogSnapshotRetrofitScope {
    #[default]
    EscalationPolicyOnly,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RetrofitCatalogSnapshotCmd {
    pub run_id: RunId,
    pub expected_catalog_snapshot_hash: String,
    pub reason: String,
    #[serde(default)]
    pub scope: CatalogSnapshotRetrofitScope,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MainSyncMode {
    #[default]
    Off,
    DryRun,
    ManualOnly,
    Automatic,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KnowledgeCapsulesMode {
    #[default]
    Off,
    EmitOnly,
    AttachAndInject,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MainSyncTriggerReason {
    BeforeInitialImplementation,
    BeforeRetry,
    BeforeReview,
    OperatorRequest,
    BeforeFinalApproval,
    StartupRepair,
}

eq_cmd_structs! {
    pub struct MainSyncRequestCmd {
        pub run_id: RunId,
        pub trigger_reason: MainSyncTriggerReason,
        pub idempotency_key: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub requested_by_stage_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub requested_by_work_item_id: Option<String>,
    }
    pub struct MainSyncRetryCmd {
        pub run_id: RunId,
        pub idempotency_key: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub failed_attempt_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub reason: Option<String>,
    }
    pub struct MainSyncSetRunOverrideCmd {
        pub run_id: RunId,
        pub mode: MainSyncMode,
        pub reason: String,
    }
    pub struct MainSyncRepairStateCmd {
        pub run_id: RunId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub attempt_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub recovery_note: Option<String>,
    }
    pub struct MainSyncRecordRecoveryDecisionCmd {
        pub run_id: RunId,
        pub decision: MainSyncRecoveryDecision,
        pub summary: String,
    }
    pub struct KnowledgeCapsuleIgnoreCmd {
        pub run_id: RunId,
        pub capsule_id: String,
        pub reason: String,
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MainSyncRecoveryDecision {
    RetrySync,
    MarkRecovered,
    Escalate,
}

cmd_structs! {
    pub struct CancelRunCmd {
        pub run_id: RunId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub request_id: Option<String>,
    }
    pub struct RetryRunCmd {
        pub run_id: RunId,
        pub request_id: String,
    }
    pub struct ForceReconcileSideEffectCmd {
        pub effect_id: String,
        pub request_id: String,
        pub decision_json: String,
    }
    pub struct OverrideArtifactContractCmd {
        pub run_id: RunId,
        pub contract_id: String,
        pub override_type: String,
        pub from_status: String,
        pub to_status: String,
        pub reason: String,
        pub source_artifacts: Vec<String>,
        pub expires_at_stage: String,
    }
    pub struct ResetSessionCmd {
        pub run_id: RunId,
        pub stage_id: String,
    }
    pub struct ResolveLeadMediationConfirmationCmd {
        pub run_id: RunId,
        pub mediation_record_id: String,
        pub confirmation_subject_id: String,
        pub decision: MediationConfirmationDecision,
        pub comment: Option<String>,
        pub conflict_fingerprint: String,
        pub idempotency_key: String,
    }
}

crate::enum_text::impl_text_codec! {
    #[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum ApprovalResolutionDecision {
        Approved => "approved",
        Rejected => "rejected",
    }
}

impl std::str::FromStr for ApprovalResolutionDecision {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "approved" | "granted" => Ok(Self::Approved),
            "rejected" => Ok(Self::Rejected),
            other => Err(format!("Unknown ApprovalResolutionDecision: {other}")),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ResolveApprovalCmd {
    pub approval_id: ApprovalId,
    pub decision: ApprovalResolutionDecision,
    pub rationale: Option<String>,
    pub run_id: RunId,
    pub stage_id: String,
    #[serde(default)]
    pub idempotency_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProposalGateSettlementAction {
    RecordSettlement,
    Execute,
    ImportReceipt,
    Waive,
}

cmd_structs! {
    pub struct SettleProposalGateCmd {
        pub run_id: RunId,
        pub proposal_id: String,
        pub stage_id: String,
        pub action: ProposalGateSettlementAction,
        pub principal: String,
        pub capability: String,
        pub journal_id: String,
        pub authority: String,
        pub reason: String,
        pub source_artifacts: Vec<String>,
        pub workflow_digest: String,
        pub worktree_head: String,
        pub dirty_or_changed_file_digest: String,
        pub source_generation_ids: Vec<String>,
        pub current_fingerprint: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub timeout_ms: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub receipt_json: Option<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        pub accepted_risks: Vec<RiskAcceptanceLineage>,
    }
    pub struct ShutdownProviderSessionCmd {
        pub provider_session_id: String,
        pub request_id: String,
        pub reason: String,
    }
    pub struct P083RollbackExecutionCmd {
        pub request_id: String,
        pub target_enforcement_mode: String,
        pub reason: String,
    }
    pub struct P083SetEnforcementModeCmd {
        pub request_id: String,
        pub target_mode: String,
        pub reason: String,
    }
    pub struct MarkProviderSessionProcessAbsentCmd {
        pub provider_session_id: String,
        pub cancellation_epoch: i64,
        pub request_id: String,
    }
}

crate::enum_text::impl_text_codec! {
    #[derive(Clone, Debug, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum CallerSurface {
        Mcp => "mcp",
        Graphql => "graphql",
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CallerContext {
    pub surface: CallerSurface,
    pub principal_id: String,
    pub principal_class: PrincipalClass,
    pub caller_tool: String,
    #[serde(default)]
    pub request_id: Option<String>,
    #[serde(default)]
    pub caller_class: Option<String>,
    #[serde(skip)]
    pub token_id: Option<String>,
    #[serde(skip)]
    pub mcp_idempotency_key: Option<String>,
    #[serde(skip)]
    pub mcp_idempotency_request_hash: Option<String>,
    #[serde(skip)]
    pub boundary_row_id: Option<String>,
}

macro_rules! with_opt_str {
    ($($fn_name:ident => $field:ident),* $(,)?) => {
        $(
            pub fn $fn_name(mut self, value: impl Into<String>) -> Self {
                self.$field = Some(value.into());
                self
            }
        )*
    };
}

impl CallerContext {
    fn new(
        surface: CallerSurface,
        principal_id: &str,
        principal_class: PrincipalClass,
        caller_tool: &str,
    ) -> Self {
        Self {
            surface,
            principal_id: principal_id.to_string(),
            principal_class,
            caller_tool: caller_tool.to_string(),
            request_id: None,
            caller_class: None,
            token_id: None,
            mcp_idempotency_key: None,
            mcp_idempotency_request_hash: None,
            boundary_row_id: None,
        }
    }

    pub fn mcp(principal_id: &str, principal_class: &PrincipalClass, tool_name: &str) -> Self {
        Self::new(
            CallerSurface::Mcp,
            principal_id,
            principal_class.clone(),
            tool_name,
        )
    }

    pub fn graphql(
        principal_id: &str,
        principal_class: &PrincipalClass,
        mutation_name: &str,
    ) -> Self {
        Self::new(
            CallerSurface::Graphql,
            principal_id,
            principal_class.clone(),
            mutation_name,
        )
    }

    with_opt_str!(
        with_request_id => request_id,
        with_caller_class => caller_class,
        with_token_id => token_id,
        with_mcp_idempotency_key => mcp_idempotency_key,
        with_mcp_idempotency_request_hash => mcp_idempotency_request_hash,
        with_boundary_row_id => boundary_row_id,
    );

    pub fn test_fixture() -> Self {
        Self::new(
            CallerSurface::Mcp,
            "test-operator",
            PrincipalClass::Operator,
            "test",
        )
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RunStewardAnalysisCmd {
    pub reason: String,
    pub artifact_base: Option<String>,
}

crate::enum_text::impl_text_codec! {
    #[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum P083LifecycleDenialCode {
        MissingCallerRequestId => "missing_caller_request_id",
        MalformedRequestId => "malformed_request_id",
        PrincipalClassNotAllowed => "principal_class_not_allowed",
        LifecycleStateInvalid => "lifecycle_state_invalid",
        SchemaInvalid => "schema_invalid",
        AdditionalPropertiesRejected => "additional_properties_rejected",
        RollbackTargetRequired => "rollback_target_required",
        RollbackTargetInvalid => "rollback_target_invalid",
        RequestIntentMismatch => "request_intent_mismatch",
        IdempotencyInFlight => "idempotency_in_flight",
        IdempotencyReplayed => "idempotency_replayed",
        IdempotencyExpiredReacquired => "idempotency_expired_reacquired",
        OperatorRequired => "operator_required",
        P083OperatorRequired => "p083_operator_required",
        ProviderSessionNotFound => "provider_session_not_found",
        RunNotFound => "run_not_found",
        StageNotRetryable => "stage_not_retryable",
        ApprovalNotActionable => "approval_not_actionable",
        SideEffectNotReconcilable => "side_effect_not_reconcilable",
        EnforcementModeTransitionDenied => "enforcement_mode_transition_denied",
        IdentityAmbiguous => "identity_ambiguous",
        IdempotencyReplayCorrupt => "idempotency_replay_corrupt",
        IdempotencyTerminalFailure => "idempotency_terminal_failure",
        Internal => "internal",
    }
    as_str(&self);
    all_const(ALL);
}

pub struct P083CommandTtlPolicy {
    pub command: &'static str,
    pub ttl_seconds: u64,
    pub recommended_min_ttl_seconds: u64,
}

pub const P083_COMMAND_TTL_POLICIES: &[P083CommandTtlPolicy] = &[
    P083CommandTtlPolicy {
        command: "runs.cancel",
        ttl_seconds: 120,
        recommended_min_ttl_seconds: 60,
    },
    P083CommandTtlPolicy {
        command: "runs.retry",
        ttl_seconds: 120,
        recommended_min_ttl_seconds: 60,
    },
    P083CommandTtlPolicy {
        command: "stages.retry",
        ttl_seconds: 120,
        recommended_min_ttl_seconds: 60,
    },
    P083CommandTtlPolicy {
        command: "approvals.resolve",
        ttl_seconds: 300,
        recommended_min_ttl_seconds: 120,
    },
    P083CommandTtlPolicy {
        command: "side_effects.force_reconcile",
        ttl_seconds: 300,
        recommended_min_ttl_seconds: 120,
    },
    P083CommandTtlPolicy {
        command: "provider_session.shutdown",
        ttl_seconds: 120,
        recommended_min_ttl_seconds: 90,
    },
    P083CommandTtlPolicy {
        command: "provider_session.mark_process_absent",
        ttl_seconds: 120,
        recommended_min_ttl_seconds: 90,
    },
    P083CommandTtlPolicy {
        command: "p083.rollback_execution",
        ttl_seconds: 120,
        recommended_min_ttl_seconds: 60,
    },
    P083CommandTtlPolicy {
        command: "p083.set_enforcement_mode",
        ttl_seconds: 120,
        recommended_min_ttl_seconds: 60,
    },
];

pub fn p083_ttl_policy_for(command: &str) -> Option<&'static P083CommandTtlPolicy> {
    P083_COMMAND_TTL_POLICIES
        .iter()
        .find(|p| p.command == command)
}

pub fn p083_ttl_below_recommendation(command: &str, ttl_seconds: u64) -> Option<u64> {
    p083_ttl_policy_for(command).and_then(|p| {
        (ttl_seconds < p.recommended_min_ttl_seconds).then_some(p.recommended_min_ttl_seconds)
    })
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FailedTerminalRetryAllowed {
    Always,
    AfterCooldownSeconds(u64),
    Never,
}

pub struct P083FailedTerminalRetryPolicy {
    pub command: &'static str,
    pub retry_allowed: FailedTerminalRetryAllowed,
    pub rationale: &'static str,
}

pub const P083_FAILED_TERMINAL_RETRY_POLICIES: &[P083FailedTerminalRetryPolicy] = &[
    P083FailedTerminalRetryPolicy {
        command: "runs.cancel",
        retry_allowed: FailedTerminalRetryAllowed::Always,
        rationale: "Cancel is idempotent in effect; a new attempt with the same intent is safe.",
    },
    P083FailedTerminalRetryPolicy {
        command: "runs.retry",
        retry_allowed: FailedTerminalRetryAllowed::Always,
        rationale: "Re-queue is safe to retry; backend guards against double-queuing via run status.",
    },
    P083FailedTerminalRetryPolicy {
        command: "stages.retry",
        retry_allowed: FailedTerminalRetryAllowed::Always,
        rationale: "Stage retry is guarded by stage status; new same-intent request may proceed.",
    },
    P083FailedTerminalRetryPolicy {
        command: "approvals.resolve",
        retry_allowed: FailedTerminalRetryAllowed::Never,
        rationale: "Approval resolution is a one-way state transition; failure requires a human decision, not an automatic retry.",
    },
    P083FailedTerminalRetryPolicy {
        command: "side_effects.force_reconcile",
        retry_allowed: FailedTerminalRetryAllowed::Always,
        rationale: "Force-reconcile failure leaves the side effect unresolved; a new attempt is safe.",
    },
    P083FailedTerminalRetryPolicy {
        command: "provider_session.shutdown",
        retry_allowed: FailedTerminalRetryAllowed::AfterCooldownSeconds(30),
        rationale: "Shutdown failure may reflect a transient identity state; 30s cooldown reduces PID reuse risk.",
    },
    P083FailedTerminalRetryPolicy {
        command: "provider_session.mark_process_absent",
        retry_allowed: FailedTerminalRetryAllowed::AfterCooldownSeconds(30),
        rationale: "Manual process-absent recovery clears an identity hold; cooldown reduces stale identity and PID reuse risk after a failed terminal attempt.",
    },
    P083FailedTerminalRetryPolicy {
        command: "p083.rollback_execution",
        retry_allowed: FailedTerminalRetryAllowed::Always,
        rationale: "Rollback failure is safe to retry with a new request after the prior terminal failure.",
    },
    P083FailedTerminalRetryPolicy {
        command: "p083.set_enforcement_mode",
        retry_allowed: FailedTerminalRetryAllowed::Always,
        rationale: "Mode-set failure is safe to retry; backend enforces CAS on the mode state table.",
    },
];

pub fn p083_failed_terminal_retry_policy_for(
    command: &str,
) -> Option<&'static P083FailedTerminalRetryPolicy> {
    P083_FAILED_TERMINAL_RETRY_POLICIES
        .iter()
        .find(|p| p.command == command)
}

#[cfg(test)]
mod tests {
    use super::*;

    const REQUIRED_P083_COMMANDS: &[&str] = &[
        "runs.cancel",
        "runs.retry",
        "stages.retry",
        "approvals.resolve",
        "side_effects.force_reconcile",
        "provider_session.shutdown",
        "provider_session.mark_process_absent",
        "p083.rollback_execution",
        "p083.set_enforcement_mode",
    ];

    fn retry_allowed(cmd: &str) -> FailedTerminalRetryAllowed {
        p083_failed_terminal_retry_policy_for(cmd)
            .unwrap()
            .retry_allowed
            .clone()
    }

    #[test]
    fn start_run_cmd_serializes_delivery_configuration_json() {
        let cfg = r#"{"repo_identifier":"repo-1","repo_root":"/repo"}"#;
        let cmd = StartRunCmd {
            idea_id: IdeaId::new(),
            workflow_id: "wf-1".into(),
            workflow_title: "Workflow".into(),
            workspace_root: "/tmp/workspace".into(),
            artifact_root: "/tmp/artifacts".into(),
            workflow_yaml_path: "examples/workflows/workflow.yaml".into(),
            agent_catalog_yaml_path: "examples/agents/agents.yaml".into(),
            delivery_configuration_json: Some(cfg.into()),
            review_routing_json: None,
            rollout_contract_preflight_policy_json: None,
            closeout_readiness_mode: None,
        };
        assert_eq!(
            serde_json::to_value(&cmd).unwrap()["delivery_configuration_json"],
            cfg
        );
    }

    #[test]
    fn proposal_064_main_sync_command_round_trips_through_serde() {
        let cmd = Command::MainSyncRequest(MainSyncRequestCmd {
            run_id: RunId::new(),
            trigger_reason: MainSyncTriggerReason::BeforeReview,
            idempotency_key: "run:123:before-review".into(),
            requested_by_stage_id: Some("state_8_review_started".into()),
            requested_by_work_item_id: Some("work-item-1".into()),
        });
        let json = serde_json::to_value(&cmd).unwrap();
        assert_eq!(json["MainSyncRequest"]["trigger_reason"], "before_review");
        assert_eq!(
            json["MainSyncRequest"]["idempotency_key"],
            "run:123:before-review"
        );
        let Command::MainSyncRequest(p) = serde_json::from_value(json).unwrap() else {
            panic!("expected MainSyncRequest");
        };
        assert_eq!(p.trigger_reason, MainSyncTriggerReason::BeforeReview);
        assert_eq!(
            p.requested_by_stage_id.as_deref(),
            Some("state_8_review_started")
        );
    }

    #[test]
    fn proposal_064_mode_enums_use_snake_case_contract_values() {
        assert_eq!(
            serde_json::to_value(MainSyncMode::ManualOnly).unwrap(),
            "manual_only"
        );
        assert_eq!(
            serde_json::to_value(KnowledgeCapsulesMode::AttachAndInject).unwrap(),
            "attach_and_inject"
        );
        assert_eq!(MainSyncMode::default(), MainSyncMode::Off);
        assert_eq!(KnowledgeCapsulesMode::default(), KnowledgeCapsulesMode::Off);
    }

    #[test]
    fn p083_lifecycle_denial_code_all_round_trip_as_str() {
        use P083LifecycleDenialCode::*;
        let codes = [
            MissingCallerRequestId,
            MalformedRequestId,
            PrincipalClassNotAllowed,
            LifecycleStateInvalid,
            SchemaInvalid,
            AdditionalPropertiesRejected,
            RollbackTargetRequired,
            RollbackTargetInvalid,
            RequestIntentMismatch,
            IdempotencyInFlight,
            IdempotencyReplayed,
            IdempotencyExpiredReacquired,
            OperatorRequired,
            P083OperatorRequired,
            ProviderSessionNotFound,
            RunNotFound,
            StageNotRetryable,
            ApprovalNotActionable,
            SideEffectNotReconcilable,
            EnforcementModeTransitionDenied,
            IdentityAmbiguous,
            IdempotencyReplayCorrupt,
            IdempotencyTerminalFailure,
            Internal,
        ];
        assert_eq!(codes.len(), P083LifecycleDenialCode::ALL.len());
        for c in &codes {
            assert!(P083LifecycleDenialCode::ALL.contains(&c.as_str()));
        }
    }

    #[test]
    fn p083_ttl_policy_covers_all_nine_commands() {
        for cmd in REQUIRED_P083_COMMANDS {
            let p = p083_ttl_policy_for(cmd).unwrap_or_else(|| panic!("missing TTL for {cmd}"));
            assert!(p.ttl_seconds >= p.recommended_min_ttl_seconds);
        }
    }

    #[test]
    fn p083_ttl_below_recommendation_returns_none_when_acceptable() {
        assert_eq!(p083_ttl_below_recommendation("runs.cancel", 120), None);
        assert_eq!(p083_ttl_below_recommendation("runs.cancel", 60), None);
    }

    #[test]
    fn p083_ttl_below_recommendation_returns_recommendation_when_too_low() {
        assert_eq!(p083_ttl_below_recommendation("runs.cancel", 10), Some(60));
    }

    #[test]
    fn p083_failed_terminal_retry_policy_covers_all_nine_commands() {
        for cmd in REQUIRED_P083_COMMANDS {
            assert!(
                p083_failed_terminal_retry_policy_for(cmd).is_some(),
                "missing {cmd}"
            );
        }
    }

    #[test]
    fn p083_approvals_resolve_retry_not_allowed_after_terminal_failure() {
        assert_eq!(
            retry_allowed("approvals.resolve"),
            FailedTerminalRetryAllowed::Never
        );
    }

    #[test]
    fn p083_provider_session_shutdown_has_cooldown_policy() {
        assert!(matches!(
            retry_allowed("provider_session.shutdown"),
            FailedTerminalRetryAllowed::AfterCooldownSeconds(_)
        ));
    }

    #[test]
    fn p083_provider_session_mark_process_absent_has_cooldown_policy() {
        let cmd = "provider_session.mark_process_absent";
        assert_eq!(p083_ttl_policy_for(cmd).unwrap().ttl_seconds, 120);
        assert_eq!(
            retry_allowed(cmd),
            FailedTerminalRetryAllowed::AfterCooldownSeconds(30)
        );
    }
}
