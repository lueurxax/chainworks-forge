use super::*;
use db::writer::owner::{AdvanceClaim, AdvanceClaims, ClaimKey, OwnerPermit, WriteOwner};
use std::sync::atomic::{AtomicBool, Ordering};
use tracing::Instrument;

fn trace_advance_phase(
    run_id: Option<RunId>,
    item_id_hash: &str,
    attempt: i64,
    phase: &'static str,
    outcome: &'static str,
    started_mono_us: u64,
) {
    let event_mono_us = db::writer::owner::trace_mono_us();
    info!(
        advance_event = phase,
        event_version = 1,
        run_id = %run_id.map(|id| id.to_string()).unwrap_or_default(),
        work_item_id_hash = item_id_hash,
        work_item_attempt = attempt,
        outcome,
        event_mono_us,
        elapsed_us = event_mono_us.saturating_sub(started_mono_us),
        "AdvanceRun ownership phase"
    );
}

#[cfg(test)]
#[derive(Default)]
pub(super) struct QueueWakeAfterProcess {
    pub(super) entered: tokio::sync::Notify,
    pub(super) proceed: tokio::sync::Notify,
}
#[cfg(test)]
tokio::task_local! {
    pub(super) static QUEUE_WAKE_AFTER_PROCESS: Arc<QueueWakeAfterProcess>;
}

#[cfg(test)]
pub(super) fn queue_wake_test_owner(
    executor: &BackgroundExecutor,
    id: &str,
    attempt: i64,
) -> Option<WriteOwner> {
    executor.advance_runtime.claims.find(id, attempt).map(|claim| claim.owner.clone())
}


#[derive(Default)]
pub(super) struct AdvanceRuntime {
    claims: AdvanceClaims,
    gate: tokio::sync::Mutex<()>,
    // Serializes provider admission with global repair and shutdown. Advance
    // claims only take gate, so they never wait for provider capacity checks.
    pub(super) provider: tokio::sync::Mutex<()>,
    // A provider can release its launch permit before the queue receipt is
    // durable. Keep a separate drain guard until its reconciler returns.
    pub(super) invocations: Arc<tokio::sync::RwLock<()>>,
    tasks: Mutex<HashMap<ClaimKey, Arc<AdvanceTask>>>,
    stopping: AtomicBool,
}
pub(super) struct ProcessingItem {
    pub item: WorkItem,
    pub advance: Option<Arc<AdvanceTask>>,
}
pub(super) enum RuntimeClaim {
    Advances,
    Other(WorkItem),
}

#[derive(Debug, thiserror::Error)]
#[error("p114_file_export_pending")]
pub(super) struct FileExportPending;

pub(super) struct AdvanceTask {
    run_id: Option<RunId>,
    owner: WriteOwner,
    abort: tokio::task::AbortHandle,
    join: tokio::sync::Mutex<(
        Option<tokio::task::JoinHandle<Result<()>>>,
        Option<Result<(), String>>,
    )>,
}
impl AdvanceTask {
    pub async fn join(&self) -> Result<()> {
        let mut state = self.join.lock().await;
        if let Some(handle) = state.0.as_mut() {
            let result = match handle.await {
                Ok(result) => result.map_err(|e| e.to_string()),
                Err(error) if error.is_cancelled() && self.owner.cancelled() => Ok(()),
                Err(error) => Err(error.to_string()),
            };
            state.0 = None;
            state.1 = Some(result);
        }
        state
            .1
            .as_ref()
            .expect("advance join result")
            .clone()
            .map_err(anyhow::Error::msg)
    }
    fn finished(&self) -> bool {
        self.abort.is_finished() && self.owner.drained()
    }
    fn cancel(&self) {
        self.owner.cancel();
        self.abort.abort();
    }
    async fn drain(&self) -> Result<()> {
        let drain_started_mono_us = db::writer::owner::trace_mono_us();
        let joined = self.join().await;
        self.owner.wait_drained().await;
        trace_advance_phase(
            self.run_id,
            &db::writer::owner::trace_item_id(&self.owner.key().item_id),
            self.owner.key().attempt,
            "owner_drained",
            if joined.is_ok() { "ok" } else { "join_error" },
            drain_started_mono_us,
        );
        joined
    }
}
impl BackgroundExecutor {
    pub(super) fn stop_queue_admission(&self) {
        self.advance_runtime.stopping.store(true, Ordering::Release);
        self.work_queue.notify_ready();
    }

    pub fn advance_admission_stopped(&self) -> bool {
        self.advance_runtime.stopping.load(Ordering::Acquire)
    }
    pub(super) async fn claim_next_processing_item(&self) -> Result<Option<ProcessingItem>> {
        db::writer::owner::trace_queue_event("claim_enter", "none", "none");
        let admission_started_mono_us = db::writer::owner::trace_mono_us();
        let _admission = self.advance_runtime.gate.lock().await;
        let admission_acquired_mono_us = db::writer::owner::trace_mono_us();
        db::writer::owner::trace_queue_event("admission_acquired", "none", "none");
        if self.advance_runtime.stopping.load(Ordering::Acquire) {
            db::writer::owner::trace_queue_event("claim_return", "admission_stopped", "none");
            return Ok(None);
        }
        db::writer::owner::trace_queue_event("reap_begin", "none", "none");
        let finished: Vec<_> = self
            .advance_runtime
            .tasks
            .lock()
            .unwrap()
            .iter()
            .filter(|(_, task)| task.finished())
            .map(|(key, task)| (key.clone(), task.clone()))
            .collect();
        for (key, task) in finished {
            if let Err(error) = task.join().await {
                warn!(item_id=%key.item_id,error=%error,"Advance owner exited unsuccessfully");
            }
            self.advance_runtime.tasks.lock().unwrap().remove(&key);
            self.advance_runtime.claims.remove(&key);
        }
        db::writer::owner::trace_queue_event("reap_end", "none", "none");
        let claim_started_mono_us = db::writer::owner::trace_mono_us();
        db::writer::owner::trace_queue_event("claim_call_begin", "none", "none");
        let item = self
            .advance_runtime
            .claims
            .capture(self.claim_next_queue_item())
            .await;
        let diagnostic_item = item.as_ref().ok().and_then(Option::as_ref);
        let diagnostic_item_hash = diagnostic_item.map(|item| db::writer::owner::trace_item_id(&item.id));
        let diagnostic_kind = diagnostic_item.map(|item| item.kind.to_string());
        let turn = db::writer::owner::diagnostic_queue_turn();
        tracing::trace!(target: "chainworks_queue_diagnostic",
            diagnostic_event = "claim_call_return", event_version = 1,
            worker_seq = turn.as_ref().map(|t| t.worker_seq), turn_seq = turn.as_ref().map(|t| t.turn_seq),
            queue_family_seq = turn.as_ref().map(|t| t.queue_family_seq),
            store_hash = turn.as_ref().and_then(|t| t.store_hash.as_deref()).unwrap_or("unknown"),
            event_mono_us = db::writer::owner::trace_mono_us(),
            work_item_id_hash = diagnostic_item_hash.as_deref(), work_item_attempt = diagnostic_item.map(|item| item.attempt_count),
            kind = diagnostic_kind.as_deref(),
            outcome = match &item { Ok(Some(_)) => "some", Ok(None) => "none", Err(_) => "error" },
            "Queue turn diagnostic");
        let item = item?;
        let Some(item) = item else {
            return Ok(None);
        };
        let advance = if item.kind == WorkItemKind::AdvanceRun {
            let claim = self
                .advance_runtime
                .claims
                .find(&item.id, item.attempt_count)
                .context("claimed AdvanceRun has no ownership reservation")?;
            let key = claim.owner.key().clone();
            let claim_returned_mono_us = db::writer::owner::trace_mono_us();
            info!(
                advance_event = "claim_returned",
                event_version = 1,
                run_id = %item.run_id.map(|id| id.to_string()).unwrap_or_default(),
                work_item_id_hash = %db::writer::owner::trace_item_id(&item.id),
                work_item_attempt = item.attempt_count,
                event_mono_us = claim_returned_mono_us,
                admission_wait_us = admission_acquired_mono_us.saturating_sub(admission_started_mono_us),
                claim_call_elapsed_us = claim_returned_mono_us.saturating_sub(claim_started_mono_us),
                "AdvanceRun claim returned"
            );
            let task = self.spawn_owned_advance(item.clone(), claim);
            self.advance_runtime
                .tasks
                .lock()
                .unwrap()
                .insert(key, task.clone());
            Some(task)
        } else {
            None
        };
        Ok(Some(ProcessingItem { item, advance }))
    }
    pub(super) async fn claim_next_runtime_prefix(&self) -> Result<Option<RuntimeClaim>> {
        self.claim_runtime_prefix(None).await
    }
    pub(super) async fn claim_runtime_prefix(
        &self,
        provider: Option<&tokio::sync::watch::Sender<ProviderTurn>>,
    ) -> Result<Option<RuntimeClaim>> {
        db::writer::owner::trace_queue_event("claim_enter", "none", "none");
        let admission_started = db::writer::owner::trace_mono_us();
        let _admission = self.advance_runtime.gate.lock().await;
        let admission_acquired = db::writer::owner::trace_mono_us();
        db::writer::owner::trace_queue_event("admission_acquired", "none", "none");
        if self.advance_runtime.stopping.load(Ordering::Acquire) {
            if let Some(turns) = provider {
                turns.send_replace(ProviderTurn::Blocked);
            }
            db::writer::owner::trace_queue_event("claim_return", "admission_stopped", "none");
            return Ok(None);
        }
        db::writer::owner::trace_queue_event("reap_begin", "none", "none");
        let finished: Vec<_> = self.advance_runtime.tasks.lock().unwrap().iter()
            .filter(|(_, task)| task.finished()).map(|(key, task)| (key.clone(), task.clone())).collect();
        for (key, task) in finished {
            if let Err(error) = task.join().await { warn!(item_id=%key.item_id,error=%error,"Advance owner exited unsuccessfully"); }
            self.advance_runtime.tasks.lock().unwrap().remove(&key);
            self.advance_runtime.claims.remove(&key);
        }
        db::writer::owner::trace_queue_event("reap_end", "none", "none");
        let claim_started = db::writer::owner::trace_mono_us();
        db::writer::owner::trace_queue_event("claim_call_begin", "none", "none");
        let selected = self.work_queue.claim_noninvoke_prefix(&self.advance_runtime.claims,
            || self.advance_runtime.stopping.load(Ordering::Acquire)).await;
        if let Some(turns) = provider {
            let eligible = matches!(&selected, Ok(work_items::NoninvokeClaimPrefix::Empty))
                && !self.advance_admission_stopped();
            turns.send_replace(if eligible {
                ProviderTurn::Ready
            } else {
                ProviderTurn::Blocked
            });
        }
        let selected = match selected {
            Err(error) => { self.trace_runtime_claim_return(None, 0, "error"); return Err(error); }
            Ok(selected) => selected,
        };
        match selected {
            work_items::NoninvokeClaimPrefix::AdmissionStopped => {
                db::writer::owner::trace_queue_event("claim_return", "admission_stopped", "none");
                self.trace_runtime_claim_return(None, 0, "none");
                Ok(None)
            }
            work_items::NoninvokeClaimPrefix::Empty if provider.is_some() => {
                self.trace_runtime_claim_return(None, 0, "none");
                Ok(None)
            }
            work_items::NoninvokeClaimPrefix::Empty => {
                let item = self.claim_next_invoke_queue_item().await;
                self.trace_runtime_claim_return(item.as_ref().ok().and_then(Option::as_ref), 0,
                    match &item { Ok(Some(_)) => "some", Ok(None) => "none", Err(_) => "error" });
                Ok(item?.map(RuntimeClaim::Other))
            }
            work_items::NoninvokeClaimPrefix::Other(item) => {
                self.trace_runtime_claim_return(Some(&item), 0, "some");
                Ok(Some(RuntimeClaim::Other(item)))
            }
            work_items::NoninvokeClaimPrefix::Advance(prepared) => {
                self.trace_runtime_claim_return(prepared.first().map(work_items::PreparedAdvanceClaim::item), prepared.len(), "some");
                let registered = self.advance_runtime.claims.all();
                let tasks = self.advance_runtime.tasks.lock().unwrap();
                let mut unique = std::collections::HashSet::new();
                let valid = !prepared.is_empty() && prepared.len() <= work_items::MAX_ADVANCE_CLAIM_PREFIX
                    && prepared.iter().all(|member| {
                        let item = member.item(); let key = member.claim().owner.key();
                        member.matches_store(&self.pool) && item.kind == WorkItemKind::AdvanceRun
                            && item.id == key.item_id && item.attempt_count == key.attempt && key.attempt > 0
                            && unique.insert(key.clone()) && !tasks.contains_key(key)
                            && registered.iter().any(|actual| Arc::ptr_eq(actual, member.claim()))
                    });
                drop(tasks);
                #[cfg(test)]
                let valid = valid && !PREFIX_REJECT_PREPARED.try_with(|reject| *reject).unwrap_or(false);
                if !valid {
                    let count = prepared.len();
                    let owners: Vec<_> = prepared.iter().map(|member| member.claim().clone()).collect();
                    for owner in &owners { owner.owner.cancel(); }
                    drop(prepared);
                    let mut retained = false;
                    for owner in owners {
                        if owner.owner.drained() { retained |= !self.advance_runtime.claims.remove_if_same(owner.owner.key(), &owner); }
                        else { retained = true; }
                    }
                    self.trace_runtime_prefix_rejection(count, retained);
                    anyhow::bail!(if retained {
                        "Advance prefix handoff rejected after commit; owner hold retained and durable Running rows require recovery"
                    } else {
                        "Advance prefix handoff rejected after commit; no producer started and durable Running rows require recovery"
                    });
                }
                let count = prepared.len();
                for (index, member) in prepared.into_iter().enumerate() {
                    let (item, claim, root) = member.into_parts();
                    self.trace_runtime_prefix_member(&item, index, count);
                    let returned = db::writer::owner::trace_mono_us();
                    info!(advance_event="claim_returned",event_version=1,
                        run_id=%item.run_id.map(|id|id.to_string()).unwrap_or_default(),
                        work_item_id_hash=%db::writer::owner::trace_item_id(&item.id),
                        work_item_attempt=item.attempt_count,event_mono_us=returned,
                        admission_wait_us=admission_acquired.saturating_sub(admission_started),
                        claim_call_elapsed_us=returned.saturating_sub(claim_started),"AdvanceRun claim returned");
                    let key = claim.owner.key().clone();
                    let task = self.spawn_owned_advance_with_root(item, claim, root);
                    self.advance_runtime.tasks.lock().unwrap().insert(key, task);
                }
                Ok(Some(RuntimeClaim::Advances))
            }
        }
    }
    fn trace_runtime_claim_return(&self, item: Option<&WorkItem>, count: usize, outcome: &'static str) {
        let hash = item.map(|item| db::writer::owner::trace_item_id(&item.id));
        let kind = item.map(|item| item.kind.to_string());
        let turn = db::writer::owner::diagnostic_queue_turn();
        tracing::trace!(target: "chainworks_queue_diagnostic",
            diagnostic_event="claim_call_return",event_version=1,
            worker_seq=turn.as_ref().map(|t|t.worker_seq),turn_seq=turn.as_ref().map(|t|t.turn_seq),
            queue_family_seq=turn.as_ref().map(|t|t.queue_family_seq),
            store_hash=turn.as_ref().and_then(|t|t.store_hash.as_deref()).unwrap_or("unknown"),
            event_mono_us=db::writer::owner::trace_mono_us(),work_item_id_hash=hash.as_deref(),
            work_item_attempt=item.map(|item|item.attempt_count),kind=kind.as_deref(),
            claim_prefix_count=count,outcome,"Queue turn diagnostic");
    }
    fn trace_runtime_prefix_member(&self, item: &WorkItem, index: usize, count: usize) {
        let turn = db::writer::owner::diagnostic_queue_turn();
        tracing::trace!(target: "chainworks_queue_diagnostic",
            diagnostic_event="claim_prefix_member",event_version=1,
            worker_seq=turn.as_ref().map(|t|t.worker_seq),turn_seq=turn.as_ref().map(|t|t.turn_seq),
            queue_family_seq=turn.as_ref().map(|t|t.queue_family_seq),
            store_hash=turn.as_ref().and_then(|t|t.store_hash.as_deref()).unwrap_or("unknown"),
            event_mono_us=db::writer::owner::trace_mono_us(),work_item_id_hash=%db::writer::owner::trace_item_id(&item.id),
            work_item_attempt=item.attempt_count,kind=%item.kind,
            claim_prefix_index=index,claim_prefix_count=count,outcome="some","Queue turn diagnostic");
    }
    fn trace_runtime_prefix_rejection(&self, count: usize, retained: bool) {
        let turn = db::writer::owner::diagnostic_queue_turn();
        tracing::trace!(target: "chainworks_queue_diagnostic",
            diagnostic_event="claim_prefix_handoff_rejected",event_version=1,
            worker_seq=turn.as_ref().map(|t|t.worker_seq),turn_seq=turn.as_ref().map(|t|t.turn_seq),
            queue_family_seq=turn.as_ref().map(|t|t.queue_family_seq),
            store_hash=turn.as_ref().and_then(|t|t.store_hash.as_deref()).unwrap_or("unknown"),
            event_mono_us=db::writer::owner::trace_mono_us(),claim_prefix_count=count,outcome="error",
            reason=if retained {"owner_hold_retained"} else {"unstarted_orphans"},"Queue turn diagnostic");
    }
    fn spawn_owned_advance(&self, item: WorkItem, claim: Arc<AdvanceClaim>) -> Arc<AdvanceTask> {
        let permit = claim.take_root();
        self.spawn_owned_advance_with_root(item, claim, permit)
    }
    fn spawn_owned_advance_with_root(&self, item: WorkItem, claim: Arc<AdvanceClaim>, permit: OwnerPermit) -> Arc<AdvanceTask> {
        let executor = self.clone();
        let run_id = item.run_id;
        let owner = claim.owner.clone();
        let task_owner = owner.clone();
        // The existing root was transferred before spawn; an abort before the
        // first poll releases this same permit.
        let item_id_hash = db::writer::owner::trace_item_id(&item.id);
        let diagnostic_turn = db::writer::owner::diagnostic_queue_turn();
        let span = tracing::info_span!(
            "advance_run",
            run_id = %item.run_id.map(|id| id.to_string()).unwrap_or_default(),
            work_item_id_hash = %item_id_hash,
            work_item_attempt = item.attempt_count,
        );
        #[cfg(test)]
        let queue_wake_phase = QUEUE_WAKE_AFTER_PROCESS.try_with(Arc::clone).ok();
        let handle = tokio::spawn(db::writer::owner::diagnostic_queue_scope(diagnostic_turn, async move {
            let result = task_owner.scope(async {
                let _producer=permit;
                let process_started_mono_us = db::writer::owner::trace_mono_us();
                info!(item_id=%item.id,kind=%item.kind,attempt=item.attempt_count,
                    advance_event="process_started",event_version=1,
                    run_id=%item.run_id.map(|id|id.to_string()).unwrap_or_default(),
                    work_item_id_hash=%item_id_hash,work_item_attempt=item.attempt_count,
                    event_mono_us=process_started_mono_us,"Processing work item");
                let outcome=Box::pin(executor.process_item(item.clone())).await;
                let (process_outcome, finish) = classify_attempt(&outcome);
                trace_advance_phase(item.run_id, &item_id_hash, item.attempt_count,
                    "process_returned", process_outcome, process_started_mono_us);
                #[cfg(test)]
                if let Some(phase) = queue_wake_phase.as_ref() {
                    phase.entered.notify_one();
                    phase.proceed.notified().await;
                }
                // A timeout/caller drop may leave already-started writer work or
                // a dedicated projection worker. Never settle before they finish.
                let drain_started_mono_us = db::writer::owner::trace_mono_us();
                task_owner.wait_children().await;
                trace_advance_phase(item.run_id, &item_id_hash, item.attempt_count,
                    "children_drained", process_outcome, drain_started_mono_us);
                let Some(finish) = finish else { return Ok(()) };
                if let work_items::AdvanceAttemptFinish::Failed(message) = &finish {
                    error!(item_id=%item.id,error=%message,"Owned AdvanceRun failed");
                }
                let settle_started_mono_us = db::writer::owner::trace_mono_us();
                let changed=work_items::finish_advance_attempt(&executor.pool,&item.id,item.attempt_count,finish).await?;
                trace_advance_phase(item.run_id, &item_id_hash, item.attempt_count,
                    "attempt_settled", if changed { "changed" } else { "unchanged" }, settle_started_mono_us);
                Ok(())
            }).await;
            // Only a hint after the original root/children have physically
            // drained. The ordinary durable claim still checks every fence.
            let diagnostic_result_ok = result.is_ok();
            let mut diagnostic_drained = None;
            let diagnostic_hint_sent = diagnostic_result_ok && {
                let drained = task_owner.drained();
                diagnostic_drained = Some(drained);
                drained
            };
            if diagnostic_hint_sent {
                executor.work_queue.notify_ready();
            }
            let turn = db::writer::owner::diagnostic_queue_turn();
            tracing::trace!(target: "chainworks_queue_diagnostic",
                diagnostic_event = "advance_hint_decision", event_version = 1,
                worker_seq = turn.as_ref().map(|t| t.worker_seq), turn_seq = turn.as_ref().map(|t| t.turn_seq),
                queue_family_seq = turn.as_ref().map(|t| t.queue_family_seq),
                store_hash = turn.as_ref().and_then(|t| t.store_hash.as_deref()).unwrap_or("unknown"),
                event_mono_us = db::writer::owner::trace_mono_us(),
                result_ok = diagnostic_result_ok, drained = diagnostic_drained, hint_sent = diagnostic_hint_sent,
                outcome = if diagnostic_hint_sent { "hint_sent" } else if diagnostic_result_ok { "skipped_undrained" } else { "skipped_error" },
                "Queue turn diagnostic");
            result
        }).instrument(span));
        Arc::new(AdvanceTask {
            run_id,
            owner,
            abort: handle.abort_handle(),
            join: tokio::sync::Mutex::new((Some(handle), None)),
        })
    }
    /// Cancel live owners and await physical work before the DB watchdog can
    /// release a running fence. A timed-out drain retains ownership for next tick.
    pub async fn recover_stale_advances(
        &self,
        stale_before: chrono::DateTime<chrono::Utc>,
        scheduled_at: chrono::DateTime<chrono::Utc>,
        budget: Duration,
    ) -> Result<u64> {
        let _admission = self.advance_runtime.gate.lock().await;
        let keys: Vec<_> = self
            .advance_runtime
            .claims
            .all()
            .into_iter()
            .filter(|claim| claim.claimed_at <= stale_before)
            .map(|claim| claim.owner.key().clone())
            .collect();
        let tasks: Vec<_> = {
            let tasks = self.advance_runtime.tasks.lock().unwrap();
            keys.iter()
                .filter_map(|key| tasks.get(key).cloned())
                .collect()
        };
        for task in &tasks {
            task.cancel();
        }
        let deadline = tokio::time::Instant::now() + budget;
        for task in tasks {
            match tokio::time::timeout_at(deadline, task.drain()).await {
                Err(_) => {
                    warn!(item_id=%task.owner.key().item_id,"Advance owner drain pending; retained running fence");
                    return Ok(0);
                }
                Ok(Err(error)) => {
                    warn!(error=%error,"Cancelled advance owner join failed after drain")
                }
                Ok(Ok(())) => {}
            }
        }
        let requeued = work_items::requeue_stale_running_advance_items(
            &self.pool,
            stale_before,
            scheduled_at,
            "watchdog_stale_advance_run",
        )
        .await?;
        if requeued > 0 {
            self.work_queue.notify_ready();
        }
        Ok(requeued)
    }
    /// Stop admission first, then cancel and retain every owner until physical
    /// work drains. On timeout callers must report incomplete shutdown.
    pub async fn shutdown_advances(&self, budget: Duration) -> bool {
        self.stop_queue_admission();
        let deadline = tokio::time::Instant::now() + budget;
        let Ok(_admission) = tokio::time::timeout_at(deadline, self.advance_runtime.gate.lock()).await
        else {
            return false;
        };
        let tasks: Vec<_> = self
            .advance_runtime
            .tasks
            .lock()
            .unwrap()
            .values()
            .cloned()
            .collect();
        for task in &tasks {
            task.cancel();
        }
        for task in tasks {
            if tokio::time::timeout_at(deadline, task.drain())
                .await
                .is_err()
            {
                return false;
            }
        }
        let Ok(_provider) = tokio::time::timeout_at(deadline, self.advance_runtime.provider.lock()).await
        else {
            return false;
        };
        let Ok(_settled) = tokio::time::timeout_at(deadline, self.advance_runtime.invocations.write()).await
        else {
            return false;
        };
        self.advance_runtime.claims.all().iter().all(|claim| claim.owner.drained())
    }
}
fn classify_attempt(
    outcome: &Result<()>,
) -> (&'static str, Option<work_items::AdvanceAttemptFinish>) {
    use work_items::AdvanceAttemptFinish as Finish;
    match outcome {
        Ok(()) => ("ok", Some(Finish::Completed)),
        Err(error) if is_work_item_requeued(error) => ("owned_requeue", None),
        Err(error) if error.is::<FileExportPending>() => {
            ("file_export_pending", Some(Finish::DeferFileExport))
        }
        // A transition may already have committed its child and progress.
        // Keep the original claim key for reconciliation before any republish.
        Err(error) if error.is::<db::session_store::transition::PublicationPending>() => {
            let reason = "transition_publication_pending";
            (reason, Some(Finish::Retry(reason.to_owned())))
        }
        Err(error) if error.is::<db::session_store::ProgressPublicationPending>() => (
            "progress_publication_pending",
            Some(Finish::Retry(
                db::session_store::ProgressPublicationPending.to_string(),
            )),
        ),
        Err(error) if is_transient_persistence_contention_error(error) => (
            "transient_persistence_contention",
            Some(Finish::Retry(format!(
                "transient_persistence_contention: {error}"
            ))),
        ),
        Err(error) => ("failed", Some(Finish::Failed(error.to_string()))),
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
tokio::task_local! { pub(super) static PREFIX_REJECT_PREPARED: bool; }
#[cfg(test)]
pub(super) fn prefix_test_claims(executor: &BackgroundExecutor) -> AdvanceClaims { executor.advance_runtime.claims.clone() }
#[cfg(test)]
pub(super) fn prefix_test_task_count(executor: &BackgroundExecutor) -> usize { executor.advance_runtime.tasks.lock().unwrap().len() }
