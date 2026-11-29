use chrono::Utc;
use db::repos::{closeout, ideas, runs};
use domain::closeout_readiness::{
    CloseoutFingerprint, CloseoutReadiness, CloseoutReadinessDecision, CloseoutReadinessStatus,
};
use domain::idea::{Idea, IdeaStatus};
use domain::ids::{IdeaId, RunId};
use domain::proposal_gate_result::{ProposalGateResult, ProposalGateStatus};
use domain::run::{Run, RunStatus};

#[path = "pool.rs"]
mod pool;
use pool::test_pool;

#[path = "../../crates/domain/test-support/records.rs"]
mod test_records;

fn make_run(run_id: RunId, idea_id: IdeaId) -> Run {
    Run {
        id: run_id,
        idea_id,
        status: RunStatus::Ready,
        workflow_id: "proposal-077".into(),
        workflow_title: "P077".into(),
        workspace_root: "/tmp/ws".into(),
        artifact_root: "/tmp/artifacts".into(),
        started_at: Utc::now(),
        current_state: Some("state_9".into()),
        closeout_readiness_mode: Some("enforcement".into()),
        ..test_records::run()
    }
}

pub(crate) async fn seed_run_with_closeout_summary() -> (sqlx::SqlitePool, RunId, String) {
    let pool = test_pool().await;
    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    ideas::insert(
        &pool,
        &Idea {
            id: idea_id,
            title: "P077 idea".into(),
            body: "Body".into(),
            status: IdeaStatus::Active,
            created_at: Utc::now(),
            ..test_records::idea()
        },
    )
    .await
    .unwrap();
    runs::insert(&pool, &make_run(run_id, idea_id))
        .await
        .unwrap();

    let fingerprint = CloseoutFingerprint {
        proposal_or_freeze_digest: "sha256:proposal".into(),
        run_id: run_id.to_string(),
        stage_id: "state_9".into(),
        workflow_digest: "sha256:workflow".into(),
        worktree_head: "abc123".into(),
        dirty_or_changed_file_digest: "sha256:dirty".into(),
        upstream_active_generation_ids: vec!["upstream-gen".into()],
        contract_version: "v1".into(),
        computed_at: Utc::now(),
        latency_ms: 7,
    };
    let fingerprint_hash = fingerprint.short_hash();
    let gate = ProposalGateResult {
        gate_id: "p077:077".into(),
        proposal_id: "077".into(),
        run_id: run_id.to_string(),
        stage_id: "state_9".into(),
        status: ProposalGateStatus::Passed,
        generation_id: "gate-gen-p077".into(),
        diagnostic_reason: None,
        executor_version: Some("test".into()),
        evidence_digest: None,
        exit_code: Some(0),
        elapsed_ms: Some(12),
        settled_at: Utc::now(),
        authorization_lineage: None,
        failure_classification: None,
    };
    let readiness = CloseoutReadiness {
        run_id: run_id.to_string(),
        stage_id: "state_9".into(),
        status: CloseoutReadinessStatus::Ready,
        decision: CloseoutReadinessDecision::EnterManualRelease,
        generation_id: "readiness-gen-p077".into(),
        readiness_mode: "enforcement".into(),
        diagnostic_reason: None,
        primary_unblock: Some("proposal gate passed".into()),
        code_blocker_count: 0,
        handoff_owner: None,
        risk_settlement_required: false,
        fingerprint: Some(fingerprint),
        synthesized_at: Utc::now(),
    };
    closeout::execute_closeout_transaction(
        &pool,
        closeout::CloseoutTransactionInputs {
            gate_result: &gate,
            readiness: &readiness,
            accepted_risks: &[],
            blocker_digest: None,
        },
    )
    .await
    .unwrap();

    (pool, run_id, fingerprint_hash)
}
