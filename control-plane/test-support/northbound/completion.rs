use chrono::Utc;
use db::repos::{code_writer_completion_receipts, ideas, runs, stages};
use domain::agent::{AgentExecution, AgentStatus};
use domain::code_writer_completion::{
    CodeWriterCompletionOutputDecisionRecord, CodeWriterCompletionReceiptRecord,
    CodeWriterCompletionTextCaptureRecord, CodeWriterOutputSettlementRow,
};
use domain::idea::{Idea, IdeaStatus};
use domain::ids::{AgentExecutionId, IdeaId, RunId, StageExecutionId};
use domain::run::{Run, RunStatus};
use domain::stage::{StageExecution, StageStatus};

#[path = "../../crates/domain/test-support/records.rs"]
mod test_records;

fn make_run(run_id: RunId, idea_id: IdeaId) -> Run {
    Run {
        id: run_id,
        idea_id,
        status: RunStatus::Ready,
        workflow_id: "wf-p088".into(),
        workflow_title: "P088".into(),
        workspace_root: "/tmp/ws".into(),
        artifact_root: "/tmp/artifacts".into(),
        started_at: Utc::now(),
        current_state: Some("state_code".into()),
        ..test_records::run()
    }
}

pub(crate) async fn seed_receipt(
    pool: &sqlx::SqlitePool,
    receipt_id: &str,
    ingestion_boundary_failure: &str,
    preexisting_dirty_path_count: i64,
) -> (RunId, StageExecutionId, AgentExecutionId, String) {
    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let stage_execution_id = StageExecutionId::new();
    let agent_execution_id = AgentExecutionId::new();
    let receipt_id = receipt_id.to_owned();

    ideas::insert(
        pool,
        &Idea {
            id: idea_id,
            title: "P088 idea".into(),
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
            stage_id: "state_code".into(),
            label: "Code".into(),
            status: StageStatus::Failed,
            iteration: 1,
            attempt_number: 1,
            started_at: Utc::now(),
            completed_at: Some(Utc::now()),
            owner_agent: Some("code_writer".into()),
            provider: Some("junie".into()),
            model: Some("junie-default".into()),
            ..test_records::stage_execution()
        },
    )
    .await
    .unwrap();
    db::repos::agent_executions::insert(
        pool,
        &AgentExecution {
            id: agent_execution_id,
            stage_execution_id: Some(stage_execution_id),
            agent_id: "code_writer".into(),
            provider: "junie".into(),
            model: Some("junie-default".into()),
            started_at: Utc::now(),
            completed_at: Some(Utc::now()),
            status: AgentStatus::Failed,
            session_generation_id: Some("session-generation-p088".into()),
            ..test_records::agent_execution()
        },
    )
    .await
    .unwrap();

    let receipt = CodeWriterCompletionReceiptRecord {
        id: receipt_id.clone(),
        run_id,
        stage_execution_id,
        agent_execution_id,
        session_generation_id: Some("session-generation-p088".into()),
        original_runtime_receipt_id: Some("runtime-original".into()),
        completion_repair_runtime_receipt_id: Some("runtime-repair".into()),
        provider: "junie".into(),
        model: Some("junie-default".into()),
        completion_mode: Some("code_writer_completion_repair_turn".into()),
        published_at: None,
        activation_source: "p037_idle_terminalization".into(),
        ingestion_boundary_failure: Some(ingestion_boundary_failure.into()),
        work_change_kind: Some("current_attempt_diff".into()),
        pre_prompt_worktree_fingerprint_path: Some(".chainworks/p088/pre.json".into()),
        post_prompt_worktree_fingerprint_path: Some(".chainworks/p088/post.json".into()),
        pre_prompt_worktree_fingerprint_sha256: Some("sha256:pre".into()),
        post_prompt_worktree_fingerprint_sha256: Some("sha256:post".into()),
        current_attempt_changed_path_count: 2,
        preexisting_dirty_path_count,
        completion_status: "missing_required_outputs".into(),
        failure_class: Some("terminal_response_completed_missing_required_outputs".into()),
        provider_runtime_family: Some("junie_acp".into()),
        completion_boundary_subtype: Some("junie_repair_outputs_partially_materialized".into()),
        final_payload_status: Some("present".into()),
        progress_before_handoff: Some("worktree_diff_detected".into()),
        runtime_preflight_phase: Some("passed".into()),
        runtime_tool_path_preflight_json: Some(
            serde_json::json!({"status": "passed", "provider_launched": true}).to_string(),
        ),
        final_completion_payload_capture_json: Some(
            serde_json::json!({
                "schema": "p090_final_completion_payload_capture_v1",
                "status": "captured",
                "capture_record_ref": "original:0",
                "redacted_text_artifact_path": ".chainworks/p090/final-payload.redacted.txt",
                "failure_envelope_authority": "provider_claim_rejected"
            })
            .to_string(),
        ),
        engine_failure_envelope_json: Some(
            serde_json::json!({
                "schema_version": "code_writer_engine_failure.v1",
                "source": "engine_synthesized",
                "completion_boundary_subtype": "provider_authored_engine_failure_spoof_rejected"
            })
            .to_string(),
        ),
        repair_failure_envelope_json: Some(
            serde_json::json!({
                "schema_version": "code_writer_repair_failure.v1",
                "source": "engine_synthesized",
                "completion_boundary_subtype": "junie_repair_outputs_partially_materialized"
            })
            .to_string(),
        ),
        repair_materialization_summary_json: Some(
            serde_json::json!({
                "schema": "p090_repair_materialization_summary_v1",
                "fresh_count": 1,
                "malformed_count": 1
            })
            .to_string(),
        ),
        repair_materialization_mode: Some("staged_per_output".into()),
        strict_final_payload_enabled: true,
        staged_repair_settlement_enabled: true,
        terminal_response_status: Some("completed".into()),
        completion_turn_attempted: true,
        completion_turn_result: Some("unknown_future_completion_result".into()),
        completion_text_capture_count: 1,
        completion_text_absence_count: 0,
        completion_repair_text_status: Some("captured".into()),
        completion_repair_raw_text_artifact_path: Some(".chainworks/p088/raw.txt".into()),
        completion_repair_redacted_text_artifact_path: Some(".chainworks/p088/redacted.txt".into()),
        completion_repair_text_absence_reason: None,
        fresh_required_output_count: 1,
        stale_required_output_count: 1,
        missing_required_output_count: 1,
        control_plane_output_count: 1,
        completion_repair_turn_count: 1,
        generic_repair_turn_count: 0,
        missing_outputs: vec!["implementation_progress".into()],
        stale_outputs: vec!["implementation_self_assessment".into()],
        transcript_status: Some("unavailable".into()),
        transcript_absence_reason: Some("session_reuse_without_terminal_capture".into()),
        receipt_artifact_path: Some(".chainworks/p088/receipt.json".into()),
        failed_stage_evidence_path: Some(".chainworks/p088/failed-stage.json".into()),
        created_at: Utc::now(),
    };
    let text_capture = CodeWriterCompletionTextCaptureRecord {
        receipt_id: receipt_id.clone(),
        prompt_kind: "completion_repair".into(),
        turn_index: 1,
        terminal_response_status: Some("completed".into()),
        completion_text_status: "captured".into(),
        completion_text_capture_source: Some("streamed_update_tail".into()),
        completion_text_raw_byte_limit: Some(65536),
        completion_text_captured_byte_count: Some(128),
        completion_text_truncated: false,
        extraction_input_truncated: true,
        extraction_input_sha256: Some("sha256:input".into()),
        raw_text_artifact_path: Some(".chainworks/p090/final-payload.raw.txt".into()),
        redacted_text_artifact_path: Some(".chainworks/p090/final-payload.redacted.txt".into()),
        text_absence_reason: None,
        created_at: Utc::now(),
    };
    let output_decision = CodeWriterCompletionOutputDecisionRecord {
        receipt_id: receipt_id.clone(),
        output_name: "implementation_self_assessment".into(),
        contract_id: Some("implementation_self_assessment_v2".into()),
        canonical_path: "implementation/self-assessment.json".into(),
        pre_prompt_sha256: Some("sha256:stale".into()),
        post_prompt_sha256: Some("sha256:fresh".into()),
        content_sha256: Some("sha256:fresh".into()),
        settlement_source: Some("provider_envelope".into()),
        validation_status: Some("fresh".into()),
        rejection_reason: Some("unknown_future_rejection".into()),
    };
    let rows = vec![
        CodeWriterOutputSettlementRow {
            id: format!("{receipt_id}:implementation_progress"),
            receipt_id: receipt_id.clone(),
            run_id,
            stage_id: "state_code".into(),
            stage_execution_id,
            agent_execution_id,
            session_generation_id: Some("session-generation-p088".into()),
            repair_attempt: 1,
            output_name: "implementation_progress".into(),
            contract_id: "implementation_progress".into(),
            source_kind: "chainworks_output".into(),
            source_generation_owner: "agent".into(),
            candidate_digest: Some("sha256:progress".into()),
            staging_path: Some(".chainworks/p090/staged/progress.md".into()),
            canonical_path: "implementation/progress.md".into(),
            canonical_before_sha256: None,
            canonical_after_sha256: Some("sha256:progress".into()),
            decision: "accepted".into(),
            rejection_reason: None,
            materialization_state: "committed".into(),
            active_pointer_generation_id: Some("session-generation-p090".into()),
            created_at: Utc::now(),
            committed_at: Some(Utc::now()),
        },
        CodeWriterOutputSettlementRow {
            id: format!("{receipt_id}:implementation_self_assessment"),
            receipt_id: receipt_id.clone(),
            run_id,
            stage_id: "state_code".into(),
            stage_execution_id,
            agent_execution_id,
            session_generation_id: Some("session-generation-p088".into()),
            repair_attempt: 1,
            output_name: "implementation_self_assessment".into(),
            contract_id: "implementation_self_assessment_v2".into(),
            source_kind: "chainworks_output".into(),
            source_generation_owner: "agent".into(),
            candidate_digest: Some("sha256:malformed".into()),
            staging_path: Some(".chainworks/p090/staged/self-assessment.json".into()),
            canonical_path: "implementation/self-assessment.json".into(),
            canonical_before_sha256: Some("sha256:old".into()),
            canonical_after_sha256: None,
            decision: "rejected".into(),
            rejection_reason: Some("malformed_json".into()),
            materialization_state: "not_materialized".into(),
            active_pointer_generation_id: None,
            created_at: Utc::now(),
            committed_at: None,
        },
    ];
    code_writer_completion_receipts::upsert_with_runtime_receipts_and_settlement_rows(
        pool,
        &receipt,
        &[text_capture],
        &[output_decision],
        &rows,
        None,
        None,
    )
    .await
    .unwrap();

    (run_id, stage_execution_id, agent_execution_id, receipt_id)
}
