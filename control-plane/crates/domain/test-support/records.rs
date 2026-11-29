//! Shared bases for domain record literals in tests.
//!
//! Use a struct update to supply the test's identities, timestamps, statuses,
//! and other relevant values. These bases perform no I/O and use no clock or
//! random identifier generation.

// Each integration target imports this module independently and uses a subset.
#![allow(dead_code)]

use chrono::DateTime;
use domain::agent::{AgentExecution, AgentStatus};
use domain::escalation::EscalationLedger;
use domain::idea::{Idea, IdeaStatus};
use domain::ids::{AgentExecutionId, IdeaId, RunId, StageExecutionId};
use domain::run::{Run, RunStatus};
use domain::stage::{StageExecution, StageStatus};
use uuid::Uuid;

pub(crate) fn run() -> Run {
    Run {
        id: RunId(Uuid::nil()),
        idea_id: IdeaId(Uuid::nil()),
        status: RunStatus::Pending,
        workflow_id: String::new(),
        workflow_title: String::new(),
        workspace_root: String::new(),
        artifact_root: String::new(),
        started_at: DateTime::UNIX_EPOCH,
        completed_at: None,
        cancellation_requested_at: None,
        cancellation_settled_at: None,
        cancellation_settlement_log: None,
        current_state: None,
        workflow_yaml_path: None,
        agent_catalog_yaml_path: None,
        worktree_root: None,
        base_branch: None,
        base_revision: None,
        target_branch: None,
        delivery_configuration_json: None,
        delivery_preflight_json: None,
        workflow_family: None,
        project_key: None,
        risk_class: None,
        stack: None,
        workflow_snapshot_hash: None,
        catalog_snapshot_hash: None,
        workflow_snapshot_json: None,
        catalog_snapshot_json: None,
        drift_detected_at: None,
        drift_details_json: None,
        chainworks_meta_root: None,
        review_routing_json: None,
        closeout_readiness_mode: None,
    }
}

pub(crate) fn idea() -> Idea {
    Idea {
        id: IdeaId(Uuid::nil()),
        title: String::new(),
        body: String::new(),
        workspace_root_path: None,
        project_key: None,
        status: IdeaStatus::Draft,
        created_at: DateTime::UNIX_EPOCH,
        archived_at: None,
    }
}

pub(crate) fn stage_execution() -> StageExecution {
    StageExecution {
        id: StageExecutionId(Uuid::nil()),
        run_id: RunId(Uuid::nil()),
        stage_id: String::new(),
        label: String::new(),
        status: StageStatus::Pending,
        iteration: 0,
        attempt_number: 0,
        settlement_kind: None,
        started_at: DateTime::UNIX_EPOCH,
        completed_at: None,
        owner_agent: None,
        provider: None,
        model: None,
        stage_type: None,
        validation_failure_json: None,
        evidence_packet_json: None,
        recovery_snapshot_json: None,
        retry_reason: None,
    }
}

pub(crate) fn agent_execution() -> AgentExecution {
    AgentExecution {
        id: AgentExecutionId(Uuid::nil()),
        stage_execution_id: None,
        agent_id: String::new(),
        provider: String::new(),
        model: None,
        started_at: DateTime::UNIX_EPOCH,
        completed_at: None,
        status: AgentStatus::Running,
        owner_execution_lineage_id: None,
        session_lineage_id: None,
        session_generation_id: None,
        rehydrated_from_checkpoint_artifact_id: None,
        invocation_owner_key: None,
        session_reuse_scope: None,
        session_family_id: None,
        session_reuse_disposition: None,
        session_reset_reason: None,
        backend_profile_id: None,
        requested_mcp_extensions_json: None,
        predicted_mcp_extensions_json: None,
        predicted_mcp_runtime_ids_json: None,
        actual_mcp_extensions_json: None,
        actual_mcp_runtime_ids_json: None,
        denied_mcp_extensions_json: None,
        mcp_blocking_issues_json: None,
        actual_mcp_observation_json: None,
        actual_xcode_runtime_observation_json: None,
        mcp_session_startup_latency_ms: None,
        owner_kind: None,
        owner_id: None,
        lead_mediation_record_id: None,
        origin_stage_execution_id: None,
        total_cost_cents: None,
        input_tokens: None,
        output_tokens: None,
        cached_input_tokens: None,
        transcript_artifact_id: None,
        actual_toolchain_mapping_diagnostics_json: None,
        escalation_policy_id: None,
        escalation_policy_hash: None,
        escalation_tier_id: None,
        escalation_tier_kind_raw: None,
        escalation_trigger_raw: None,
        escalation_digest_version: None,
        escalation_ledger_id: None,
    }
}

pub(crate) fn escalation_ledger() -> EscalationLedger {
    EscalationLedger {
        id: String::new(),
        run_id: RunId(Uuid::nil()),
        stage_id: String::new(),
        stage_execution_id: None,
        agent_id: String::new(),
        policy_id: String::new(),
        policy_hash: String::new(),
        status_raw: String::new(),
        current_tier_id: None,
        current_tier_kind_raw: None,
        chain_attempt_index: 0,
        trigger_raw: None,
        pause_reason_raw: None,
        operator_action_hint: None,
        runbook_anchor: None,
        created_at: DateTime::UNIX_EPOCH,
        updated_at: DateTime::UNIX_EPOCH,
    }
}
