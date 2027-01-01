//! The start check must accept every stage retry that the handler can commit.
use super::*;
use db::session_store::Execution;

const ORDINARY: &str = "implementation";

impl Fixture {
    /// Turn the seeded failed gate attempt into an ordinary stage attempt.
    async fn ordinary() -> Self {
        let fixture = Self::new().await;
        fixture.change("UPDATE stage_executions SET stage_type = $2 WHERE id = $1", fixture.old_stage_id, ORDINARY).await;
        fixture
    }

    async fn change(&self, sql: &'static str, stage: StageExecutionId, value: &str) {
        let mut tx = db::writer::begin_repository_transaction(&self.pool, "test.retry_restart").await.unwrap();
        let rows = sqlx::query(sql).bind(stage.to_string()).bind(value).execute(&mut **tx).await.unwrap();
        assert_eq!(rows.rows_affected(), 1);
        tx.commit().await.unwrap();
    }

    fn retry_with(&self, edit: impl FnOnce(&mut RetryStageCmd)) -> Command {
        let mut command = self.retry();
        let Command::RetryStage(ref mut retry) = command else { unreachable!() };
        edit(retry);
        command
    }

    /// The new attempt ran and failed, so the run waits for the operator again.
    async fn fail_attempt(&self, attempt: i32) {
        let stage = stages::list_by_run(&self.pool, self.run_id).await.unwrap().into_iter()
            .find(|stage| i64::from(stage.attempt_number) == i64::from(attempt)).unwrap();
        self.change("UPDATE stage_executions SET status = 'failed', completed_at = $2 WHERE id = $1", stage.id, &Utc::now().to_rfc3339()).await;
        runs::update_status(&self.pool, self.run_id, RunStatus::Blocked).await.unwrap();
    }

    async fn attempts(&self) -> Vec<(i64, StageStatus)> {
        let mut rows: Vec<_> = stages::list_by_run(&self.pool, self.run_id).await.unwrap().into_iter()
            .map(|stage| (i64::from(stage.attempt_number), stage.status)).collect();
        rows.sort_by_key(|row| row.0);
        rows
    }

    async fn run(&self, command: Command) { self.handler.handle(command, CallerContext::test_fixture()).await.unwrap(); }

    async fn opens_again(self) {
        let checked = Execution::verify_startup(&self.pool).await;
        self.close().await;
        checked.expect("the database must open after this retry");
    }
}

#[tokio::test]
async fn database_opens_after_an_ordinary_stage_retry() {
    let fixture = Fixture::ordinary().await;
    fixture.run(fixture.retry()).await;
    assert_eq!(fixture.attempts().await, [(1, StageStatus::Skipped), (2, StageStatus::Pending)]);
    fixture.opens_again().await;
}

#[tokio::test]
async fn database_opens_after_a_second_retry_of_the_same_stage() {
    let fixture = Fixture::ordinary().await;
    fixture.run(fixture.retry()).await;
    fixture.fail_attempt(2).await;
    fixture.run(fixture.retry_with(|retry| retry.consume_quota_budget_now = true)).await;
    assert_eq!(fixture.attempts().await, [(1, StageStatus::Skipped), (2, StageStatus::Skipped), (3, StageStatus::Pending)]);
    fixture.opens_again().await;
}

#[tokio::test]
async fn database_opens_after_a_retry_with_an_operator_instruction() {
    let fixture = Fixture::ordinary().await;
    fixture.run(fixture.retry_with(|retry| retry.operator_instruction = Some("Check the failed step first.".into()))).await;
    fixture.opens_again().await;
}

#[tokio::test]
async fn database_opens_after_a_retry_that_took_over_an_expired_request() {
    let fixture = Fixture::ordinary().await;
    let command = fixture.retry();
    let Command::RetryStage(ref retry) = command else { unreachable!() };
    let null = serde_json::Value::Null;
    let intent = canonical_intent_hash(&[("command", "stages.retry".into()), ("run_id", retry.run_id.to_string().into()),
        ("stage_id", retry.stage_id.clone().into()), ("consume_quota_budget_now", false.into()), ("legacy_discovery_override_policy", null.clone()),
        ("legacy_discovery_override_reason", null.clone()), ("operator_instruction", null)]);
    let caller = CallerContext::test_fixture();
    assert!(command_idempotency::acquire(&fixture.pool, &caller.principal_id, retry.request_id.as_deref().unwrap(), "stages.retry",
        &intent, 1, "2020-01-01T00:00:00+00:00").await.unwrap());
    fixture.run(command).await;
    assert_eq!(fixture.attempts().await, [(1, StageStatus::Skipped), (2, StageStatus::Pending)]);
    fixture.opens_again().await;
}
