use super::*;

pub(super) struct EscalationPauseCase {
    pub(super) key: &'static str,
    pub(super) workflow_id: &'static str,
    pub(super) deadline_seconds: i64,
    pub(super) fixed_age_seconds: Option<i64>,
    pub(super) capacity_probes: i64,
    pub(super) expected_reason: &'static str,
}

pub(super) async fn check_escalation_pause(
    pool: &sqlx::SqlitePool,
    orchestrator: &Orchestrator,
    case: EscalationPauseCase,
) {
    let fixture = ReviewerScenario::seed(pool, case.workflow_id, ReviewCase::Budget(&case)).await;
    let run_id = fixture.run.id;
    let run = fixture.run;
    let stage = fixture.stage;
    let ledger_id = format!("ledger-p058-{}", case.key);

    let handled = orchestrator
        .schedule_p058_escalation_retry_for_stage(run_id, &run, &stage)
        .await
        .unwrap();

    assert!(handled);
    let refreshed_run = runs::find_by_id(pool, run_id)
        .await
        .unwrap()
        .expect("run must remain readable");
    assert_eq!(refreshed_run.status, RunStatus::Blocked);
    let refreshed_ledger = escalation::find_ledger_by_id(pool, &ledger_id)
        .await
        .unwrap()
        .expect("ledger must remain readable");
    assert_eq!(refreshed_ledger.status_raw, "paused");
    assert_eq!(
        refreshed_ledger.pause_reason_raw.as_deref(),
        Some(case.expected_reason)
    );
    let pending_invokes = db::repos::work_items::list_by_run(pool, run_id)
        .await
        .unwrap()
        .into_iter()
        .filter(|item| {
            item.kind == db::work_item::WorkItemKind::InvokeAgent
                && item.status == db::work_item::WorkItemStatus::Pending
        })
        .count();
    assert_eq!(pending_invokes, 0);
}
