use anyhow::Result;
use sqlx::PgPool;
use std::sync::Arc;
use uuid::Uuid;
use tokio::sync::{Notify, futures::Notified};

use chrono::Utc;
use db::repos::{scheduler, work_items};
use db::work_item::{WorkItem, WorkItemKind, WorkItemStatus};
use domain::events::DomainEvent;
use domain::ids::RunId;
use domain::provider::InvokeAgentCapacityConfig;

use crate::event_bus::EventSender;

/// Observe only a successful durable enqueue acknowledgment, never row staging.
/// The clock is process-local elapsed wall time, not CPU time or SQL commit time.
pub(crate) fn trace_advance_enqueued(
    run_id: Option<RunId>,
    work_item_id: &str,
    origin: &'static str,
    command_journal_id: Option<&str>,
    requested_mono_us: u64,
    acknowledged_mono_us: u64,
) {
    tracing::info!(
        advance_event = "enqueue_committed",
        event_version = 1,
        run_id = %run_id.map(|id| id.to_string()).unwrap_or_default(),
        work_item_id_hash = %db::writer::owner::trace_item_id(work_item_id),
        work_item_attempt = 0,
        origin,
        command_journal_id_hash = %command_journal_id.map(db::writer::owner::trace_item_id).unwrap_or_default(),
        submitted_mono_us = requested_mono_us,
        event_mono_us = acknowledged_mono_us,
        enqueue_elapsed_us = acknowledged_mono_us.saturating_sub(requested_mono_us),
        "AdvanceRun enqueue committed"
    );
}

#[derive(Default)]
pub(crate) struct StartupProjectionJobs {
    // Each run submits a fan-out of projection writes to this queue's writer.
    // Wait here, before any write is timed or any connection is reserved.
    pub(crate) rebuild: Arc<tokio::sync::Mutex<()>>,
    pub(crate) handles: Vec<tokio::task::JoinHandle<()>>,
    // Sticky across cancelled/resumed drains, including after a failed job was removed.
    pub(crate) join_failure: Option<String>,
    // Closing admission also ends the pauses of a rebuild that waits for its turn.
    pub(crate) closed: tokio::sync::watch::Sender<bool>,
}

#[derive(Clone)]
pub struct WorkQueue {
    startup_projection_jobs: Arc<tokio::sync::Mutex<StartupProjectionJobs>>,
    pool: PgPool,
    events: Option<EventSender>,
    capacity_config: Arc<InvokeAgentCapacityConfig>,
    ready: Arc<Notify>,
    diagnostic_family_seq: u64,
    diagnostic_hint_generation: Arc<std::sync::atomic::AtomicU64>,
    diagnostic_store_hash: Option<String>,
}

fn next_queue_diagnostic_family() -> u64 {
    static SEQUENCE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    SEQUENCE.fetch_add(1, std::sync::atomic::Ordering::Relaxed).wrapping_add(1)
}

impl WorkQueue {
    pub fn new(pool: PgPool) -> Self {
        let diagnostic_store_hash = db::writer::owner::diagnostic_store_hash(&pool);
        Self {
            pool,
            events: None,
            capacity_config: Arc::new(InvokeAgentCapacityConfig::default()),
            ready: Arc::new(Notify::new()),
            diagnostic_family_seq: next_queue_diagnostic_family(),
            diagnostic_hint_generation: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            diagnostic_store_hash,
            startup_projection_jobs: Arc::new(tokio::sync::Mutex::new(StartupProjectionJobs::default())),
        }
    }

    pub fn with_events(pool: PgPool, events: EventSender) -> Self {
        Self::with_events_and_capacity(pool, events, InvokeAgentCapacityConfig::default())
    }

    pub fn with_events_and_capacity(
        pool: PgPool,
        events: EventSender,
        capacity_config: InvokeAgentCapacityConfig,
    ) -> Self {
        let diagnostic_store_hash = db::writer::owner::diagnostic_store_hash(&pool);
        Self {
            pool,
            events: Some(events),
            capacity_config: Arc::new(capacity_config),
            ready: Arc::new(Notify::new()),
            diagnostic_family_seq: next_queue_diagnostic_family(),
            diagnostic_hint_generation: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            diagnostic_store_hash,
            startup_projection_jobs: Arc::new(tokio::sync::Mutex::new(StartupProjectionJobs::default())),
        }
    }

    pub(crate) fn startup_projection_jobs(&self) -> &tokio::sync::Mutex<StartupProjectionJobs> {
        &self.startup_projection_jobs
    }

    /// Lossy latency hint only: durable claim and timer remain authoritative.
    pub(crate) fn notify_ready(&self) {
        let hint_generation = self.diagnostic_hint_generation.fetch_add(1, std::sync::atomic::Ordering::Relaxed).wrapping_add(1);
        self.ready.notify_one();
        tracing::trace!(target: "chainworks_queue_diagnostic",
            diagnostic_event = "queue_hint", event_version = 1,
            queue_family_seq = self.diagnostic_family_seq, hint_generation,
            store_hash = self.diagnostic_store_hash.as_deref().unwrap_or("unknown"),
            event_mono_us = db::writer::owner::trace_mono_us(), "Queue turn diagnostic");
    }

    pub(crate) fn diagnostic_family_seq(&self) -> u64 { self.diagnostic_family_seq }
    pub(crate) fn diagnostic_hint_generation(&self) -> u64 {
        self.diagnostic_hint_generation.load(std::sync::atomic::Ordering::Relaxed)
    }

    pub(crate) fn ready_notified(&self) -> Notified<'_> {
        self.ready.notified()
    }

    pub async fn enqueue(
        &self,
        kind: WorkItemKind,
        run_id: Option<RunId>,
        stage_id: Option<String>,
        payload: serde_json::Value,
    ) -> Result<()> {
        let now = Utc::now();
        let item = WorkItem {
            id: Uuid::new_v4().to_string(),
            kind,
            payload_json: serde_json::to_string(&payload)?,
            status: WorkItemStatus::Pending,
            run_id,
            stage_id,
            created_at: now,
            scheduled_at: now,
            attempt_count: 0,
            last_error: None,
        };
        let requested_mono_us = db::writer::owner::trace_mono_us();
        work_items::enqueue(&self.pool, &item).await?;
        let acknowledged_mono_us = db::writer::owner::trace_mono_us();
        self.notify_ready();
        if item.kind == WorkItemKind::AdvanceRun {
            trace_advance_enqueued(item.run_id, &item.id, "work_queue.enqueue", None,
                requested_mono_us, acknowledged_mono_us);
        }
        Ok(())
    }

    pub async fn enqueue_with_id(
        &self,
        id: String,
        kind: WorkItemKind,
        run_id: Option<RunId>,
        stage_id: Option<String>,
        payload: serde_json::Value,
    ) -> Result<()> {
        let now = Utc::now();
        let item = WorkItem {
            id,
            kind,
            payload_json: serde_json::to_string(&payload)?,
            status: WorkItemStatus::Pending,
            run_id,
            stage_id,
            created_at: now,
            scheduled_at: now,
            attempt_count: 0,
            last_error: None,
        };
        let requested_mono_us = db::writer::owner::trace_mono_us();
        work_items::enqueue(&self.pool, &item).await?;
        let acknowledged_mono_us = db::writer::owner::trace_mono_us();
        self.notify_ready();
        if item.kind == WorkItemKind::AdvanceRun {
            trace_advance_enqueued(item.run_id, &item.id, "work_queue.enqueue_with_id", None,
                requested_mono_us, acknowledged_mono_us);
        }
        Ok(())
    }

    pub async fn claim_next(&self) -> Result<Option<WorkItem>> {
        work_items::claim_next_non_invoke(&self.pool).await
    }

    pub(crate) async fn claim_noninvoke_prefix(
        &self, claims: &db::writer::owner::AdvanceClaims,
        is_stopping: impl FnMut() -> bool + Send,
    ) -> Result<work_items::NoninvokeClaimPrefix> {
        work_items::claim_noninvoke_prefix(&self.pool, claims, is_stopping).await
    }

    pub fn invoke_agent_capacity_config(&self) -> InvokeAgentCapacityConfig {
        (*self.capacity_config).clone()
    }

    pub async fn complete(&self, id: &str) -> Result<()> {
        self.complete_attempt(id, None).await
    }

    pub async fn complete_attempt(
        &self,
        id: &str,
        expected: Option<domain::ids::AgentExecutionId>,
    ) -> Result<()> {
        let result = work_items::complete_attempt_with_capacity(
            &self.pool,
            id,
            expected,
            &self.capacity_config,
        )
        .await?;
        self.notify_ready();
        self.publish_scheduler_notification(result);
        Ok(())
    }

    pub(crate) async fn complete_accepted_output_attempt(
        &self,
        id: &str,
        expected: Option<domain::ids::AgentExecutionId>,
    ) -> Result<bool> {
        let Some(expected) = expected else {
            return Ok(false);
        };
        let Some(refresh) = work_items::complete_accepted_workflow_output_attempt(
            &self.pool,
            id,
            expected,
            &self.capacity_config,
        )
        .await?
        else {
            return Ok(false);
        };
        self.notify_ready();
        self.publish_scheduler_notification(refresh);
        Ok(true)
    }

    pub async fn fail(&self, id: &str, error: &str) -> Result<()> {
        self.fail_attempt(id, error, None).await
    }

    pub async fn fail_attempt(
        &self,
        id: &str,
        error: &str,
        expected: Option<domain::ids::AgentExecutionId>,
    ) -> Result<()> {
        let result = work_items::fail_attempt_with_capacity(
            &self.pool,
            id,
            error,
            expected,
            &self.capacity_config,
        )
        .await?;
        self.notify_ready();
        self.publish_scheduler_notification(result);
        Ok(())
    }

    pub async fn requeue_after_transient_persistence_contention(
        &self,
        id: &str,
        error: &str,
    ) -> Result<bool> {
        self.requeue_attempt_after_transient_persistence_contention(id, error, None)
            .await
    }

    pub async fn requeue_attempt_after_transient_persistence_contention(
        &self,
        id: &str,
        error: &str,
        expected: Option<domain::ids::AgentExecutionId>,
    ) -> Result<bool> {
        let requeued = work_items::requeue_attempt_after_transient_persistence_contention(
            &self.pool,
            id,
            Utc::now(),
            error,
            expected,
        )
        .await?;
        if requeued {
            self.notify_ready();
            self.refresh_scheduler_projection().await?;
        }
        Ok(requeued)
    }

    /// Whether the claimed attempt went back to the queue. The projection only
    /// follows that write, so its failure does not take the answer back.
    pub(crate) async fn requeue_claimed_attempt(
        &self,
        claimed: &WorkItem,
        error: &str,
        expected: Option<domain::ids::AgentExecutionId>,
    ) -> Result<bool> {
        let requeued =
            work_items::requeue_claimed_attempt(&self.pool, claimed, Utc::now(), error, expected)
                .await?;
        if requeued {
            self.notify_ready();
            if let Err(error) = self.refresh_scheduler_projection().await {
                tracing::warn!(item_id = %claimed.id, %error, "Requeued attempt awaits the next scheduler projection refresh");
            }
        }
        Ok(requeued)
    }

    /// `false` when the item has moved on to another attempt.
    pub(crate) async fn fail_claimed_attempt(
        &self,
        claimed: &WorkItem,
        error: &str,
        expected: Option<domain::ids::AgentExecutionId>,
    ) -> Result<bool> {
        let Some(result) =
            work_items::fail_claimed_attempt(&self.pool, claimed, error, expected, &self.capacity_config)
                .await?
        else {
            return Ok(false);
        };
        self.notify_ready();
        self.publish_scheduler_notification(result);
        Ok(true)
    }

    pub async fn requeue_running_advance_item(&self, id: &str, reason: &str) -> Result<bool> {
        let requeued =
            work_items::requeue_running_advance_work_item_by_id(&self.pool, id, Utc::now(), reason)
                .await?;
        if requeued > 0 {
            self.notify_ready();
            self.refresh_scheduler_projection().await?;
        }
        Ok(requeued > 0)
    }

    pub async fn refresh_scheduler_projection(&self) -> Result<()> {
        self.refresh_scheduler_projection_with_capacity(&self.capacity_config)
            .await
    }

    pub async fn refresh_scheduler_projection_with_capacity(
        &self,
        capacity: &InvokeAgentCapacityConfig,
    ) -> Result<()> {
        let result =
            scheduler::refresh_queue_summaries_for_notification(&self.pool, capacity).await?;
        self.publish_scheduler_notification(result);
        Ok(())
    }

    pub(crate) fn publish_scheduler_notification(
        &self,
        result: scheduler::RefreshQueueSummariesResult,
    ) {
        if let (Some(events), Some(notification)) = (&self.events, result.notification) {
            let _ = events.send(DomainEvent::SchedulerBackpressureChanged {
                run_id: notification.run_id,
                stage_execution_id: notification.stage_execution_id,
                provider_family: notification.provider_family,
                top_reason: notification.top_reason,
                queued_count: notification.queued_count,
                oldest_queued_age_ms: notification.oldest_queued_age_ms,
                global_queue_depth: notification.global_queue_depth,
                state: notification.state,
                updated_at: notification.updated_at,
                stale_after_ms: notification.stale_after_ms,
            });
        }
    }
}
