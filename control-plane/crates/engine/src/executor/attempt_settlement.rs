//! Takes a claimed attempt out of `running`. Until the next startup nothing
//! else does that for it, so a step PostgreSQL left unanswered is repeated
//! instead of being dropped. Each decision then rests on an answer, never on
//! what an outage happened to look like.
// boundary-no-op: queue settlement only; GraphQL/MCP callers, capabilities and wire contracts are unchanged.
use super::*;
use db::writer::QueuedTransactionAborted as Aborted;
use std::future::Future;

const FIRST_PAUSE: Duration = Duration::from_millis(500);
const LONGEST_PAUSE: Duration = Duration::from_secs(5);
const STOP_CHECK: Duration = Duration::from_millis(250);

/// The executor stopped before PostgreSQL answered. The attempt stays Running
/// with its exact claim, which startup reconciles under the owner lock.
#[derive(Debug, thiserror::Error)]
#[error("attempt_settlement_interrupted")]
pub(super) struct SettlementInterrupted;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Patience {
    Once,
    UntilAnswered,
}

/// Waiting helps only while PostgreSQL can still answer: a closed writer or
/// pool does not reopen in this process. An unconfirmed commit is repeated too.
/// Every step here is a no-op once it has landed, and an outcome that only a
/// restart can establish makes the repeat fail with the owner's own answer.
fn unanswered(error: &Error) -> Option<&'static str> {
    if matches!(error.downcast_ref(), Some(Aborted::Rejected { .. }))
        || matches!(error.downcast_ref(), Some(sqlx::Error::PoolClosed))
    {
        return None;
    }
    db::review_storage::unanswered_reason(error)
}

impl BackgroundExecutor {
    pub(super) async fn answered<T, Fut>(
        &self,
        patience: Patience,
        item_id: &str,
        step: &'static str,
        mut attempt: impl FnMut() -> Fut,
    ) -> Result<T>
    where
        Fut: Future<Output = Result<T>>,
    {
        let mut pause = FIRST_PAUSE;
        let mut tries = 1u32;
        loop {
            let error = match attempt().await {
                Ok(value) => return Ok(value),
                Err(error) => error,
            };
            let Some(reason) = unanswered(&error).filter(|_| patience == Patience::UntilAnswered) else {
                return Err(error);
            };
            if tries.is_power_of_two() {
                warn!(item_id, step, reason, tries, "Attempt settlement got no answer from PostgreSQL; repeating");
            }
            if self.stops_within(pause).await {
                return Err(error.context(SettlementInterrupted));
            }
            pause = (pause * 2).min(LONGEST_PAUSE);
            tries = tries.saturating_add(1);
        }
    }

    async fn stops_within(&self, pause: Duration) -> bool {
        let deadline = tokio::time::Instant::now() + pause;
        while !self.advance_admission_stopped() {
            let left = deadline.saturating_duration_since(tokio::time::Instant::now());
            if left.is_zero() {
                return false;
            }
            sleep(left.min(STOP_CHECK)).await;
        }
        true
    }

    /// Settles what processing a claimed item returned. The caller keeps its
    /// admission until this returns, so a stop waits for the step in flight.
    pub(super) async fn settle_claimed(&self, item: &WorkItem, outcome: Result<()>) {
        let (item_id, kind) = (&item.id, &item.kind);
        let expected = matches!(kind, WorkItemKind::InvokeAgent)
            .then(|| claimed_agent_execution_id_from_invoke_item(item))
            .flatten();
        let mut completing = false;
        let mut settled = self
            .reconcile_processing_result(item, expected, outcome, Patience::UntilAnswered)
            .await;
        if settled.is_ok() {
            completing = true;
            let completion = self
                .answered(Patience::UntilAnswered, item_id, "complete", || {
                    self.work_queue.complete_attempt(item_id, expected)
                })
                .await;
            settled = self
                .reconcile_processing_result(item, expected, completion, Patience::UntilAnswered)
                .await;
        }
        let Err(error) = settled else { return };
        if error.is::<SettlementInterrupted>() {
            return self.leave_to_startup(item, &error);
        }
        if error.is::<accepted_output_result::AcceptedOutputCompletionPending>() {
            warn!(item_id, %error, "Accepted workflow outcome retained; queue completion awaits terminal recovery");
            return;
        }
        if error.is::<crate::execution_source_dispatch::DispatchStopping>() {
            // A read-only, empty-output invocation interrupted by our own stop
            // stays Running with its exact claim. Startup supersedes that
            // abandoned attempt under the owner lock.
            info!(item_id, attempt_count = item.attempt_count, agent_execution_id = ?expected,
                "Retained interrupted source invocation for startup reconciliation");
            return;
        }
        if error.is::<ReleaseOwnershipLost>() {
            warn!(item_id, %error, "Leaving release work for its current owner or recovery");
            return;
        }
        if error.is::<record_release::AwaitingNativeReceipt>() {
            warn!(item_id, "Leaving ambiguous native release with its original execution for operator verification");
            return;
        }
        if is_work_item_requeued(&error) {
            info!(item_id, %kind, reason = %error, "Work item requeued");
            return;
        }
        let message = error.to_string();
        if is_transient_persistence_contention_error(&error) {
            let requeued = self
                .answered(Patience::UntilAnswered, item_id, "requeue", || {
                    self.work_queue.requeue_claimed_attempt(item, &message, expected)
                })
                .await;
            match requeued {
                Ok(true) => {
                    warn!(item_id, %kind, error = %message, completing, "Work item requeued after transient storage contention");
                    return;
                }
                Ok(false) if completing => {
                    error!(item_id, error = %message, "Transient PostgreSQL contention during completion but work item was no longer running");
                    return;
                }
                Ok(false) => {}
                Err(error) if error.is::<SettlementInterrupted>() => return self.leave_to_startup(item, &error),
                Err(error) => {
                    error!(item_id, %error, completing, "Failed to requeue work item after transient storage contention");
                    return;
                }
            }
        } else {
            error!(item_id, %kind, error = %message, completing, "Work item failed");
        }
        let failed = self
            .answered(Patience::UntilAnswered, item_id, "fail", || {
                self.work_queue.fail_claimed_attempt(item, &message, expected)
            })
            .await;
        match failed {
            Ok(true) => {
                if let Some(execution) = expected.filter(|_| !completing) {
                    self.mark_agent_execution_failed_if_running(
                        execution, item_id, &message, Patience::UntilAnswered,
                    )
                    .await;
                }
            }
            Ok(false) => info!(item_id, "Work item already belongs to a later attempt"),
            Err(error) if error.is::<SettlementInterrupted>() => self.leave_to_startup(item, &error),
            Err(error) => error!(item_id, %error, completing, "Failed to mark work item failed"),
        }
    }

    fn leave_to_startup(&self, item: &WorkItem, error: &Error) {
        warn!(item_id = %item.id, attempt_count = item.attempt_count, error = %format!("{error:#}"),
            "Stopped before PostgreSQL answered; startup recovery owns this attempt");
    }
}
