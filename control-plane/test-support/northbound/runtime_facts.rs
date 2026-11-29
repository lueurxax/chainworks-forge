use std::collections::BTreeMap;

use chrono::Utc;
use db::repos::{agent_executions, ideas, runs, sessions, stages};
use domain::agent::AgentExecution;
use domain::discovery::{
    DiscoveryDiagnosticsV1, ExpectedOutputRole, OutputDiscoveryDecision, OutputDiscoveryProvenance,
    OutputDiscoveryReason, OutputDiscoveryStatus, DISCOVERY_DIAGNOSTICS_V1_SCHEMA_VERSION,
};
use domain::idea::{Idea, IdeaStatus};
use domain::ids::{AgentExecutionId, ArtifactId, IdeaId, RunId, StageExecutionId};
use domain::run::{Run, RunStatus};
use domain::session::{SessionGeneration, SessionGenerationStatus, SessionLineage};
use domain::stage::{StageExecution, StageStatus};

#[path = "pool.rs"]
mod pool;
pub(crate) use pool::test_pool;

#[path = "../../crates/domain/test-support/records.rs"]
mod test_records;

fn make_run(run_id: RunId, idea_id: IdeaId) -> Run {
    Run {
        id: run_id,
        idea_id,
        status: RunStatus::Ready,
        workflow_id: "wf".into(),
        workflow_title: "Workflow".into(),
        workspace_root: "/tmp/ws".into(),
        artifact_root: "/tmp/artifacts".into(),
        started_at: Utc::now(),
        current_state: Some("state_1".into()),
        ..test_records::run()
    }
}

pub(crate) async fn seed_execution(
    pool: &sqlx::SqlitePool,
    session_reuse_disposition: &str,
    session_reset_reason: Option<&str>,
    issue_artifact_id: bool,
) -> (
    RunId,
    StageExecutionId,
    AgentExecutionId,
    Option<ArtifactId>,
) {
    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let stage_execution_id = StageExecutionId::new();
    let agent_execution_id = AgentExecutionId::new();
    let artifact_id = issue_artifact_id.then(ArtifactId::new);

    ideas::insert(
        pool,
        &Idea {
            id: idea_id,
            title: "Idea".into(),
            body: "Body".into(),
            status: IdeaStatus::Active,
            created_at: Utc::now(),
            ..test_records::idea()
        },
    )
    .await
    .unwrap();
    runs::insert(pool, &make_run(run_id, idea_id))
        .await
        .unwrap();
    stages::insert(
        pool,
        &StageExecution {
            id: stage_execution_id,
            run_id,
            stage_id: "state_1".into(),
            label: "State 1".into(),
            status: StageStatus::Running,
            iteration: 1,
            attempt_number: 1,
            started_at: Utc::now(),
            ..test_records::stage_execution()
        },
    )
    .await
    .unwrap();
    agent_executions::insert(
        pool,
        &AgentExecution {
            id: agent_execution_id,
            stage_execution_id: Some(stage_execution_id),
            agent_id: "code_writer".into(),
            provider: "claude".into(),
            model: Some("sonnet".into()),
            started_at: Utc::now(),
            status: domain::agent::AgentStatus::Running,
            owner_execution_lineage_id: Some("lineage-owner-1".into()),
            session_lineage_id: Some("session-lineage-1".into()),
            session_generation_id: Some("session-generation-1".into()),
            rehydrated_from_checkpoint_artifact_id: Some("checkpoint-1".into()),
            invocation_owner_key: Some("owner-key".into()),
            session_reuse_scope: Some("same_agent_family_within_run".into()),
            session_family_id: Some("family-1".into()),
            session_reuse_disposition: Some(session_reuse_disposition.into()),
            session_reset_reason: session_reset_reason.map(str::to_owned),
            backend_profile_id: Some("codex_with_mcp".into()),
            requested_mcp_extensions_json: Some(r#"["filesystem"]"#.into()),
            predicted_mcp_extensions_json: Some(r#"["filesystem"]"#.into()),
            predicted_mcp_runtime_ids_json: Some(r#"["fs-runtime"]"#.into()),
            actual_mcp_extensions_json: Some(r#"["filesystem"]"#.into()),
            actual_mcp_runtime_ids_json: Some(r#"["fs-runtime"]"#.into()),
            denied_mcp_extensions_json: Some("[]".into()),
            mcp_blocking_issues_json: Some("[]".into()),
            actual_mcp_observation_json: Some(
                r#"{"source":"provider_session_new_response"}"#.into(),
            ),
            mcp_session_startup_latency_ms: Some(17),
            ..test_records::agent_execution()
        },
    )
    .await
    .unwrap();

    sessions::insert_lineage(
        pool,
        &SessionLineage {
            id: "session-lineage-1".into(),
            run_id: run_id.to_string(),
            agent_id: "code_writer".into(),
            lineage_id: "session-family-1".into(),
            session_reuse_scope: "same_agent_family_within_run".into(),
            session_family_id: Some("family-1".into()),
            active_generation_id: Some("session-generation-1".into()),
            created_at: Utc::now(),
            closed_at: None,
        },
    )
    .await
    .unwrap();
    sessions::insert_generation(
        pool,
        &SessionGeneration {
            id: "session-generation-1".into(),
            lineage_id: "session-lineage-1".into(),
            generation: 1,
            invocation_owner_key: "owner-key".into(),
            provider_session_id: Some("provider-session-1".into()),
            binding_fingerprint: "fingerprint-1".into(),
            rehydrated_from_checkpoint_artifact_id: Some("checkpoint-1".into()),
            working_directory: "/tmp/ws".into(),
            workspace_mode: "workspace".into(),
            runtime_provider: "claude".into(),
            runtime_model: "sonnet".into(),
            status: SessionGenerationStatus::Active,
            turn_count: 0,
            estimated_input_tokens: 0,
            latest_cached_input_tokens: None,
            latest_output_tokens: None,
            latest_model_context_window: None,
            cumulative_prompt_tokens: 0,
            cumulative_cost_cents: 0,
            created_at: Utc::now(),
            last_activity_at: None,
            ended_at: None,
            end_reason: None,
        },
    )
    .await
    .unwrap();

    (run_id, stage_execution_id, agent_execution_id, artifact_id)
}

pub(crate) fn accepted_discovery_decision(
    agent_execution_id: AgentExecutionId,
) -> OutputDiscoveryDecision {
    OutputDiscoveryDecision {
        output_name: "implementation_self_assessment".into(),
        output_role: ExpectedOutputRole::Machine,
        target_path: "implementation/self-assessment.json".into(),
        companion_of: None,
        status: OutputDiscoveryStatus::Accepted,
        reason: OutputDiscoveryReason::ExactPathNew,
        provenance: None,
        canonical_path: Some("/tmp/artifacts/implementation/self-assessment.json".into()),
        root_class: None,
        baseline_status: None,
        size_bytes: Some(128),
        content_digest: Some("sha256:accepted".into()),
        max_bytes_applied: Some(10 * 1024 * 1024),
        aggregate_bytes_after_acceptance: Some(128),
        accepted_payload_ref: Some("provider_envelope:implementation_self_assessment".into()),
        accepted_bytes_sha256: Some("accepted".into()),
        generated_by: Some(agent_execution_id.to_string()),
        diagnostics: BTreeMap::new(),
        decision_at: Utc::now(),
    }
}

pub(crate) fn stale_discovery_decision(
    agent_execution_id: AgentExecutionId,
) -> OutputDiscoveryDecision {
    OutputDiscoveryDecision {
        output_name: "proposal_review".into(),
        output_role: ExpectedOutputRole::Machine,
        target_path: "proposal_review.json".into(),
        companion_of: None,
        status: OutputDiscoveryStatus::Missing,
        reason: OutputDiscoveryReason::StaleExpectedOutput,
        provenance: Some(OutputDiscoveryProvenance::ExactPath),
        canonical_path: Some("/tmp/artifacts/proposal_review.json".into()),
        root_class: None,
        baseline_status: None,
        size_bytes: Some(128),
        content_digest: Some("sha256:stale".into()),
        max_bytes_applied: Some(10 * 1024 * 1024),
        aggregate_bytes_after_acceptance: None,
        accepted_payload_ref: None,
        accepted_bytes_sha256: None,
        generated_by: None,
        diagnostics: BTreeMap::from([(
            "agent_execution_id".to_string(),
            agent_execution_id.to_string(),
        )]),
        decision_at: Utc::now(),
    }
}

pub(crate) fn discovery_payload(
    agent_execution_id: AgentExecutionId,
    decisions: Vec<OutputDiscoveryDecision>,
    now: chrono::DateTime<Utc>,
) -> DiscoveryDiagnosticsV1 {
    DiscoveryDiagnosticsV1 {
        schema_version: DISCOVERY_DIAGNOSTICS_V1_SCHEMA_VERSION.to_string(),
        agent_execution_id: agent_execution_id.to_string(),
        decisions,
        pre_prompt_expected_outputs: Vec::new(),
        legacy_broad_discovery_used: false,
        bounded_meta_root_discovery: None,
        git_manifest_status: None,
        resume_warnings: Vec::new(),
        warnings: Vec::new(),
        generated_at: now,
        acp_pre_initialize_local_latency_ms: None,
        acp_initialize_latency_ms: None,
        acp_session_new_latency_ms: None,
        acp_prompt_duration_ms: None,
        acp_pre_prompt_metadata_latency_ms: None,
        acp_pre_prompt_metadata_timeout: None,
        acp_pre_prompt_metadata_digest_bytes: None,
        acp_expected_output_spec_count: None,
        acp_control_plane_manifest_latency_ms: None,
        acp_exact_output_acceptance_latency_ms: None,
        acp_meta_root_discovery_latency_ms: None,
        acp_git_changed_files_latency_ms: None,
        acp_expected_outputs_found_count: None,
        acp_expected_outputs_missing_count: None,
        acp_expected_outputs_stale_count: None,
        acp_expected_outputs_rejected_count: None,
        acp_meta_discovery_truncated: None,
        acp_meta_discovery_truncation_reason: None,
        acp_legacy_broad_discovery_policy: None,
        acp_legacy_broad_discovery_used: None,
        acp_git_manifest_status: None,
        acp_resume_discovery_warning: None,
        acp_discovery_schema_version: None,
        acp_discovery_override_status: None,
        acp_missing_required_output_count: None,
        acp_rejected_output_count: None,
        acp_stale_output_count: None,
        acp_exact_output_acceptance_timeout: None,
        acp_exact_output_aggregate_bytes: None,
        acp_exact_output_aggregate_cap_hit: None,
        acp_cap_validation_sample_size: None,
        acp_cap_validation_p90_output_bytes: None,
        acp_cap_validation_p90_aggregate_bytes: None,
        acp_legacy_broad_discovery_timeout_ms: None,
        acp_legacy_broad_discovery_truncation_reason: None,
        acp_reconciliation_pending: None,
    }
}
