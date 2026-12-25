#![cfg(test)]
//! Scheduling guards around the actual frozen-plan compiler and RetryStage path.
//! The controller is a native thread so an old synchronous compile cannot prevent
//! its own release. These watchdogs test progress while a resource is held; they
//! are not native load latency criteria.
use super::*;
use domain::approval::Approval;
use domain::commands::{ApproveStageCmd, ResolveApprovalCmd, RetryStageCmd};
use domain::idea::{Idea, IdeaStatus};
use domain::ids::IdeaId;
use std::collections::HashMap;
use std::sync::{mpsc, Condvar, Mutex, MutexGuard, OnceLock};
use tokio::sync::Notify;

fn lock<T>(value: &Mutex<T>) -> MutexGuard<'_, T> {
    value.lock().unwrap_or_else(|error| error.into_inner())
}

#[derive(Default)]
struct CompilePhase {
    calls: usize,
    active: usize,
    entered: bool,
    released: bool,
    caller_threads: Vec<thread::ThreadId>,
}

#[derive(Default)]
struct CompileProbe {
    phase: Mutex<CompilePhase>,
    changed: Condvar,
    entered_async: Notify,
}

impl CompileProbe {
    async fn wait_for_entry_async(&self) -> bool {
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let entered = self.entered_async.notified();
                if lock(&self.phase).entered {
                    return;
                }
                entered.await;
            }
        })
        .await
        .is_ok()
    }

    fn wait_for_entry(&self) -> bool {
        let (phase, _) = self
            .changed
            .wait_timeout_while(lock(&self.phase), Duration::from_secs(5), |p| !p.entered)
            .unwrap_or_else(|error| error.into_inner());
        phase.entered
    }

    fn release(&self) {
        lock(&self.phase).released = true;
        self.changed.notify_all();
    }

    fn wait_for_physical_finish(&self) -> bool {
        let (phase, _) = self
            .changed
            .wait_timeout_while(lock(&self.phase), Duration::from_secs(10), |p| {
                p.active != 0
            })
            .unwrap_or_else(|error| error.into_inner());
        phase.active == 0
    }

    fn drain_physical(&self) {
        // The controller has already released the gate. The real compiler is
        // synchronous native work, so it can finish independently of Tokio.
        let mut phase = lock(&self.phase);
        while phase.active != 0 {
            phase = self
                .changed
                .wait(phase)
                .unwrap_or_else(|error| error.into_inner());
        }
    }
}

fn probes() -> &'static Mutex<HashMap<RunId, Arc<CompileProbe>>> {
    static PROBES: OnceLock<Mutex<HashMap<RunId, Arc<CompileProbe>>>> = OnceLock::new();
    PROBES.get_or_init(|| Mutex::new(HashMap::new()))
}

pub(super) struct CompileObservation {
    probe: Option<Arc<CompileProbe>>,
}

impl Drop for CompileObservation {
    fn drop(&mut self) {
        if let Some(probe) = self.probe.as_ref() {
            lock(&probe.phase).active -= 1;
            probe.changed.notify_all();
        }
    }
}

/// No compile result, snapshots, writer identity or command outcome is replaced.
/// Only the selected real run's call is paused, before executing the real body.
pub(super) fn observe_compile(run_id: RunId) -> CompileObservation {
    let probe = lock(probes()).get(&run_id).cloned();
    if let Some(probe) = probe.as_ref() {
        let mut phase = lock(&probe.phase);
        phase.calls += 1;
        phase.caller_threads.push(thread::current().id());
        phase.active += 1;
        phase.entered = true;
        probe.changed.notify_all();
        probe.entered_async.notify_one();
        while !phase.released {
            phase = probe
                .changed
                .wait(phase)
                .unwrap_or_else(|error| error.into_inner());
        }
    }
    CompileObservation { probe }
}

struct Registration {
    run_id: RunId,
    probe: Arc<CompileProbe>,
}

impl Registration {
    fn install(run_id: RunId) -> Self {
        let probe = Arc::new(CompileProbe::default());
        assert!(lock(probes()).insert(run_id, probe.clone()).is_none());
        Self { run_id, probe }
    }
}

impl Drop for Registration {
    fn drop(&mut self) {
        self.probe.release();
        lock(probes()).remove(&self.run_id);
    }
}

struct ReleaseOnExit {
    probe: Arc<CompileProbe>,
    kick: Arc<Notify>,
}

impl Drop for ReleaseOnExit {
    fn drop(&mut self) {
        // Also release a waiting observer if controller setup ever unwinds.
        self.kick.notify_one();
        self.probe.release();
    }
}

#[derive(Debug)]
struct ControllerReport {
    entered_compile: bool,
    progress_before_release: bool,
    physical_compile_finished: bool,
    progress_error: Option<String>,
}

fn controller(
    probe: Arc<CompileProbe>,
    kick: Arc<Notify>,
    progress: mpsc::Receiver<std::result::Result<(), String>>,
) -> thread::JoinHandle<ControllerReport> {
    thread::spawn(move || {
        let _release = ReleaseOnExit {
            probe: probe.clone(),
            kick: kick.clone(),
        };
        let entered_compile = probe.wait_for_entry();
        kick.notify_one();
        // Class A's real command deadline is 2s. The watchdog deliberately
        // releases the old implementation well before that original deadline.
        let progress = progress.recv_timeout(Duration::from_millis(500));
        let progress_before_release = matches!(&progress, Ok(Ok(())));
        let progress_error = match progress {
            Ok(Err(error)) => Some(error),
            Err(error) => Some(error.to_string()),
            Ok(Ok(())) => None,
        };
        probe.release();
        let physical_compile_finished = probe.wait_for_physical_finish();
        ControllerReport {
            entered_compile,
            progress_before_release,
            physical_compile_finished,
            progress_error,
        }
    })
}

struct Fixture {
    _root: tempfile::TempDir,
    pool: PgPool,
    handler: Arc<CommandHandler>,
    writer: Arc<DbWriter>,
    run_id: RunId,
    old_stage_id: StageExecutionId,
    other_idea_id: IdeaId,
}

impl Fixture {
    async fn new() -> Self {
        Self::with_post_tasks(false).await
    }

    async fn with_post_tasks(post_tasks: bool) -> Self {
        Self::with_task_agent(post_tasks.then_some("worker")).await
    }

    async fn with_task_agent(task_agent: Option<&str>) -> Self {
        let root = tempfile::tempdir().unwrap();
        let pool = crate::pg_fixture::open(&format!(
            "{}",
            root.path().join("commands.sqlite").display()
        ))
        .await
        .unwrap();
        let events = crate::event_bus::new_bus(64);
        let handler = Arc::new(CommandHandler::new(
            pool.clone(),
            events,
            WorkQueue::new(pool.clone()),
        ));
        let writer = handler.db_writer();
        db::writer::register_shared_writer(&pool, writer.clone())
            .await
            .unwrap();
        let now = Utc::now();
        let idea_id = IdeaId::new();
        let other_idea_id = IdeaId::new();
        for id in [idea_id, other_idea_id] {
            ideas::insert(
                &pool,
                &Idea {
                    id,
                    title: "Compile preparation fixture".into(),
                    body: "Fixture".into(),
                    workspace_root_path: None,
                    project_key: None,
                    status: IdeaStatus::Active,
                    created_at: now,
                    archived_at: None,
                },
            )
            .await
            .unwrap();
        }
        // Build format2 using the real new-run compiler and pinned policy.
        // Neither the compiler-owned extension nor its permissions are forged.
        let mut workflow = serde_json::json!({
            "schema_version": 1, "workflow": {"id": "compile-preparation-fixture"},
            "initial_state": "gate", "states": {
                "gate": {"type": "manual_gate", "label": "Gate", "owner": "worker",
                    "approval": "required", "transitions": [{"to": "done", "when": "approval.granted == true"}]},
                "done": {"type": "end", "label": "Done", "owner": "worker"}
            }
        });
        if let Some(task_agent) = task_agent {
            workflow["states"]["gate"]["run_after_approval"] = serde_json::json!({
                "sequence": [{"agent": task_agent, "task": "after_approval_fixture"}]
            });
        }
        let workflow = workflow.to_string();
        let mut catalog = serde_json::json!({
            "schema_version": 1,
            "backend_profiles": {"worker": {"provider": "claude", "model": "fixture"}},
            "permission_profiles": {"ORCH": {}},
            "contracts": {"LeadResolutionContract": {"format": "json", "required_fields": ["resolution_mode"]}},
            "agents": [{"id": "worker", "backend_profile": "worker", "system_role": "lead",
                "permission_profile": "ORCH", "lead_resolution_contract": "LeadResolutionContract", "prompt": "Fixture"}]
        });
        if let Some(agent) = task_agent.filter(|agent| *agent != "worker") {
            let mut binding = catalog["agents"][0].clone();
            binding["id"] = serde_json::json!(agent);
            binding.as_object_mut().unwrap().remove("system_role");
            binding
                .as_object_mut()
                .unwrap()
                .remove("lead_resolution_contract");
            catalog["agents"].as_array_mut().unwrap().push(binding);
        }
        let policy_bytes = include_bytes!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../examples/agents/codex-model-variant-matrix.v1.json"
        ));
        let policy: serde_json::Value = serde_json::from_slice(policy_bytes).unwrap();
        for profile in policy["production_profiles"].as_array().unwrap() {
            let id = profile["backend_profile_id"].as_str().unwrap();
            catalog["backend_profiles"][id] = serde_json::json!({
                "provider": domain::codex_model_variant_policy::AUTHORED_CODEX_PROVIDER,
                "model": profile["model_id"], "effort": profile["effort"]
            });
        }
        let workflow_path = root.path().join("workflow.yaml");
        let catalog_path = root.path().join("agents.yaml");
        std::fs::write(&workflow_path, &workflow).unwrap();
        std::fs::write(&catalog_path, catalog.to_string()).unwrap();
        std::fs::write(
            root.path()
                .join(domain::codex_model_variant_policy::CODEX_MODEL_VARIANT_POLICY_FILE_V1),
            policy_bytes,
        )
        .unwrap();
        let plan = workflow::compiler::compile_for_new_run_v1(
            workflow_path.to_str().unwrap(),
            catalog_path.to_str().unwrap(),
        )
        .unwrap()
        .into_plan();
        let workflow = plan.workflow_snapshot_json;
        let catalog = plan.catalog_snapshot_json;
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&catalog).unwrap()
                ["catalog_snapshot_format_version"],
            2
        );
        assert!(catalog_path.is_absolute() && catalog_path.as_os_str().len() <= 4096);
        assert!(
            workflow.len() + catalog.len() + catalog_path.as_os_str().len() + 128 + "gate".len()
                <= 128 * 1024
        );
        let run_id = RunId::new();
        let run = Run {
            id: run_id,
            idea_id,
            status: RunStatus::Blocked,
            workflow_id: "compile-preparation-fixture".into(),
            workflow_title: "Compile preparation".into(),
            workspace_root: root.path().to_string_lossy().into_owned(),
            artifact_root: root.path().join("artifacts").to_string_lossy().into_owned(),
            started_at: now,
            completed_at: None,
            cancellation_requested_at: None,
            cancellation_settled_at: None,
            cancellation_settlement_log: None,
            current_state: Some("gate".into()),
            workflow_yaml_path: Some(workflow_path.to_string_lossy().into_owned()),
            agent_catalog_yaml_path: Some(catalog_path.to_string_lossy().into_owned()),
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
            workflow_snapshot_hash: Some(format!("{:x}", Sha256::digest(workflow.as_bytes()))),
            catalog_snapshot_hash: Some(format!("{:x}", Sha256::digest(catalog.as_bytes()))),
            workflow_snapshot_json: Some(workflow),
            catalog_snapshot_json: Some(catalog),
            drift_detected_at: None,
            drift_details_json: None,
            chainworks_meta_root: Some(root.path().join("meta").to_string_lossy().into_owned()),
            review_routing_json: None,
            closeout_readiness_mode: None,
        };
        runs::insert(&pool, &run).await.unwrap();
        let old_stage_id = StageExecutionId::new();
        stages::insert(
            &pool,
            &StageExecution {
                id: old_stage_id,
                run_id,
                stage_id: "gate".into(),
                label: "Gate".into(),
                status: StageStatus::Failed,
                iteration: 1,
                attempt_number: 1,
                settlement_kind: None,
                started_at: now,
                completed_at: Some(now),
                owner_agent: Some("worker".into()),
                provider: Some("claude".into()),
                model: Some("fixture".into()),
                stage_type: Some("manual_gate".into()),
                validation_failure_json: None,
                evidence_packet_json: None,
                recovery_snapshot_json: None,
                retry_reason: None,
            },
        )
        .await
        .unwrap();
        Self {
            _root: root,
            pool,
            handler,
            writer,
            run_id,
            old_stage_id,
            other_idea_id,
        }
    }

    fn retry(&self) -> Command {
        Command::RetryStage(RetryStageCmd {
            run_id: self.run_id,
            stage_id: "gate".into(),
            consume_quota_budget_now: false,
            agent_execution_id: None,
            legacy_discovery_override_policy: None,
            legacy_discovery_override_reason: None,
            operator_instruction: None,
            request_id: Some(uuid::Uuid::new_v4().to_string()),
        })
    }

    async fn close(self) {
        self.writer.shutdown().await;
        self.pool.close().await;
    }
}

#[derive(Clone, Copy)]
enum ProgressProbe {
    Heartbeat,
    UnrelatedWriter,
}

async fn run_retry_probe(mode: ProgressProbe) {
    let _serial = test_serial().lock().await;
    let fixture = Fixture::new().await;
    let registration = Registration::install(fixture.run_id);
    let kick = Arc::new(Notify::new());
    let (progress_tx, progress_rx) = mpsc::channel();
    let observer_pool = fixture.pool.clone();
    let observer_idea = fixture.other_idea_id;
    let observer_kick = kick.clone();
    let observer = tokio::spawn(async move {
        observer_kick.notified().await;
        let outcome: Result<()> = async {
            match mode {
                ProgressProbe::Heartbeat => tokio::task::yield_now().await,
                ProgressProbe::UnrelatedWriter => {
                    let mut tx = db::writer::begin_repository_transaction(
                        &observer_pool,
                        "test.post_approval_preparation.unrelated_writer",
                    )
                    .await?;
                    let changed = sqlx::query(
                        "UPDATE ideas SET title = 'Independent writer completed' WHERE id = $1",
                    )
                    .bind(observer_idea.to_string())
                    .execute(&mut **tx)
                    .await?;
                    anyhow::ensure!(
                        changed.rows_affected() == 1,
                        "real unrelated idea was not updated"
                    );
                    tx.commit().await?;
                }
            }
            Ok(())
        }
        .await;
        let _ = progress_tx.send(outcome.as_ref().map(|_| ()).map_err(ToString::to_string));
        outcome
    });
    let control = controller(registration.probe.clone(), kick, progress_rx);
    let handler = fixture.handler.clone();
    let command = fixture.retry();
    let command =
        tokio::spawn(async move { handler.handle(command, CallerContext::test_fixture()).await })
            .await;
    let observer = observer.await;
    let report = control.join();
    // Both futures have finished; wait for any physical compile child as well.
    // No assert/unwrap occurs between controller launch and these drains.
    registration.probe.drain_physical();
    let physical_drained = lock(&registration.probe.phase).active == 0;
    let calls = lock(&registration.probe.phase).calls;
    let independent_title = ideas::find_by_id(&fixture.pool, fixture.other_idea_id).await;
    let run_id = fixture.run_id;
    let old_stage_id = fixture.old_stage_id;
    let committed_stages = stages::list_by_run(&fixture.pool, run_id).await;
    let committed_authorities =
        retry_stage_execution_authorities::list_by_run(&fixture.pool, run_id).await;
    let committed_work = work_items::list_by_run(&fixture.pool, run_id).await;
    let committed_run = runs::find_by_id(&fixture.pool, run_id).await;
    fixture.close().await;
    drop(registration);

    let command = command
        .expect("real RetryStage task panicked")
        .expect("real RetryStage setup or persistence failed");
    assert!(matches!(
        command.result,
        CommandResult::StageRetryScheduled { .. }
    ));
    observer
        .expect("progress observer task panicked")
        .expect("real progress observer failed");
    let report = report.expect("native controller panicked after releasing the compile");
    assert!(
        report.entered_compile && calls > 0,
        "real RetryStage never entered its actual compiler: {report:?}"
    );
    assert!(
        physical_drained && report.physical_compile_finished,
        "physical compile did not drain before cleanup: {report:?}"
    );
    if matches!(mode, ProgressProbe::UnrelatedWriter) {
        assert_eq!(
            independent_title.unwrap().unwrap().title,
            "Independent writer completed"
        );
    }
    let stages = committed_stages.unwrap();
    assert_eq!(stages.len(), 2);
    let old = stages
        .iter()
        .find(|stage| stage.id == old_stage_id)
        .unwrap();
    assert_eq!(old.status, StageStatus::Skipped);
    assert_eq!(old.settlement_kind, Some(StageSettlementKind::Skipped));
    let new = stages
        .iter()
        .find(|stage| stage.id != old_stage_id)
        .unwrap();
    assert_eq!(new.status, StageStatus::Pending);
    assert_eq!(new.attempt_number, 2);
    let authorities = committed_authorities.unwrap();
    assert_eq!(authorities.len(), 1);
    let authority = &authorities[0];
    assert_eq!(authority.target_stage_execution_id, new.id);
    assert_eq!(authority.authority_state, RetryAuthorityState::Active);
    assert_eq!(
        authority.entry_kind,
        RetryAuthorityEntryKind::FullStageRetry
    );
    let work = committed_work.unwrap();
    assert_eq!(work.len(), 1);
    assert_eq!(work[0].kind, WorkItemKind::AdvanceRun);
    assert_eq!(work[0].status, WorkItemStatus::Pending);
    assert_eq!(
        authority.source_retry_work_item_id.as_deref(),
        Some(work[0].id.as_str())
    );
    let payload: serde_json::Value = serde_json::from_str(&work[0].payload_json).unwrap();
    assert_eq!(payload["run_id"], run_id.to_string());
    assert_eq!(payload["target_stage_execution_id"], new.id.to_string());
    assert_eq!(payload["retry_authority_id"], authority.id);
    let run = committed_run.unwrap().unwrap();
    assert_eq!(run.status, RunStatus::Running);
    assert_eq!(run.current_state.as_deref(), Some("gate"));
    assert!(
        report.progress_before_release,
        "progress waited for actual compile release: {report:?}; observer error: {:?}",
        report.progress_error
    );
}

#[tokio::test(flavor = "current_thread")]
async fn retry_frozen_compile_keeps_current_thread_heartbeat_alive() {
    run_retry_probe(ProgressProbe::Heartbeat).await;
}

#[tokio::test(flavor = "current_thread")]
async fn retry_frozen_compile_allows_unrelated_writer_before_release() {
    run_retry_probe(ProgressProbe::UnrelatedWriter).await;
}

fn test_serial() -> &'static tokio::sync::Mutex<()> {
    static SERIAL: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();
    SERIAL.get_or_init(|| tokio::sync::Mutex::new(()))
}

struct DurableState {
    stages: Vec<StageExecution>,
    authorities: Vec<RetryStageExecutionAuthority>,
    work: Vec<WorkItem>,
    run: Run,
    approvals: Vec<Approval>,
}

async fn durable(fixture: &Fixture) -> Result<DurableState> {
    Ok(DurableState {
        stages: stages::list_by_run(&fixture.pool, fixture.run_id).await?,
        authorities: retry_stage_execution_authorities::list_by_run(&fixture.pool, fixture.run_id)
            .await?,
        work: work_items::list_by_run(&fixture.pool, fixture.run_id).await?,
        run: runs::find_by_id(&fixture.pool, fixture.run_id)
            .await?
            .ok_or_else(|| anyhow!("fixture run disappeared"))?,
        approvals: approvals::list_by_run(&fixture.pool, fixture.run_id).await?,
    })
}

fn assert_retry_published(state: &DurableState, original: StageExecutionId) {
    assert_eq!(state.stages.len(), 2);
    let old = state.stages.iter().find(|row| row.id == original).unwrap();
    let new = state.stages.iter().find(|row| row.id != original).unwrap();
    assert_eq!(old.status, StageStatus::Skipped);
    assert_eq!(old.settlement_kind, Some(StageSettlementKind::Skipped));
    assert_eq!(new.status, StageStatus::Pending);
    assert_eq!(new.attempt_number, 2);
    assert_eq!(state.authorities.len(), 1);
    let authority = &state.authorities[0];
    assert_eq!(authority.target_stage_execution_id, new.id);
    assert_eq!(authority.authority_state, RetryAuthorityState::Active);
    assert_eq!(
        authority.entry_kind,
        RetryAuthorityEntryKind::FullStageRetry
    );
    assert_eq!(state.work.len(), 1);
    let work = &state.work[0];
    assert_eq!(work.kind, WorkItemKind::AdvanceRun);
    assert_eq!(work.status, WorkItemStatus::Pending);
    assert_eq!(
        authority.source_retry_work_item_id.as_deref(),
        Some(work.id.as_str())
    );
    let payload: serde_json::Value = serde_json::from_str(&work.payload_json).unwrap();
    assert_eq!(payload["run_id"], state.run.id.to_string());
    assert_eq!(payload["target_stage_execution_id"], new.id.to_string());
    assert_eq!(payload["retry_authority_id"], authority.id);
    assert_eq!(state.run.status, RunStatus::Running);
    assert_eq!(state.run.current_state.as_deref(), Some("gate"));
}

fn spawn_retry(fixture: &Fixture) -> tokio::task::JoinHandle<Result<Commanded>> {
    let handler = fixture.handler.clone();
    let command = fixture.retry();
    tokio::spawn(async move { handler.handle(command, CallerContext::test_fixture()).await })
}

fn release_watchdog(
    probes: Vec<Arc<CompileProbe>>,
) -> (mpsc::Sender<()>, thread::JoinHandle<Vec<bool>>) {
    let (done, wait) = mpsc::channel();
    let controller = thread::spawn(move || {
        let _ = wait.recv_timeout(Duration::from_secs(20));
        for probe in &probes {
            probe.release();
        }
        probes
            .iter()
            .map(|probe| probe.wait_for_physical_finish())
            .collect()
    });
    (done, controller)
}

#[tokio::test(flavor = "current_thread")]
async fn retry_cancelled_caller_retains_two_physical_preparation_slots() {
    let _serial = test_serial().lock().await;
    let a = Fixture::new().await;
    let b = Fixture::new().await;
    let c = Fixture::new().await;
    let registrations = [
        Registration::install(a.run_id),
        Registration::install(b.run_id),
        Registration::install(c.run_id),
    ];
    let probes = registrations
        .iter()
        .map(|r| r.probe.clone())
        .collect::<Vec<_>>();
    let (done, watchdog) = release_watchdog(probes.clone());
    let first = spawn_retry(&a);
    let second = spawn_retry(&b);
    let first_entered = probes[0].wait_for_entry_async().await;
    let second_entered = probes[1].wait_for_entry_async().await;
    first.abort();
    let first_result = first.await;
    let first_still_physical = lock(&probes[0].phase).active == 1;
    let third = spawn_retry(&c);
    let third_waited_for_physical_owner =
        tokio::time::timeout(Duration::from_millis(250), probes[2].wait_for_entry_async())
            .await
            .is_err();
    let selected_active_before_release =
        probes.iter().map(|p| lock(&p.phase).active).sum::<usize>();
    probes[0].release();
    let first_physically_finished = probes[0].wait_for_physical_finish();
    let third_entered_after_physical_release = probes[2].wait_for_entry_async().await;
    let first_drained_before_third = lock(&probes[0].phase).active == 0;
    let _ = done.send(());
    let physical = watchdog.join();
    let second_result = second.await;
    let third_result = third.await;
    for probe in &probes {
        probe.drain_physical();
    }
    let states = [durable(&a).await, durable(&b).await, durable(&c).await];
    let originals = [a.old_stage_id, b.old_stage_id, c.old_stage_id];
    a.close().await;
    b.close().await;
    c.close().await;
    drop(registrations);

    assert!(first_entered && second_entered);
    assert!(matches!(first_result, Err(ref error) if error.is_cancelled()));
    assert!(
        first_still_physical,
        "cancelled waiter released physical compiler ownership"
    );
    assert!(
        third_waited_for_physical_owner,
        "a third preparation entered before a physical slot was released"
    );
    assert_eq!(selected_active_before_release, 2);
    assert!(
        first_physically_finished
            && first_drained_before_third
            && third_entered_after_physical_release
    );
    assert!(physical.unwrap().into_iter().all(|finished| finished));
    assert!(matches!(
        second_result.unwrap().unwrap().result,
        CommandResult::StageRetryScheduled { .. }
    ));
    assert!(matches!(
        third_result.unwrap().unwrap().result,
        CommandResult::StageRetryScheduled { .. }
    ));
    let [a_state, b_state, c_state] = states.map(Result::unwrap);
    assert_eq!(a_state.stages.len(), 1);
    assert_eq!(a_state.stages[0].id, originals[0]);
    assert_eq!(a_state.stages[0].status, StageStatus::Failed);
    assert_eq!(a_state.run.status, RunStatus::Blocked);
    assert!(a_state.authorities.is_empty() && a_state.work.is_empty());
    assert_retry_published(&b_state, originals[1]);
    assert_retry_published(&c_state, originals[2]);
}

async fn run_retry_drift(corrupt_hash: bool) {
    let _serial = test_serial().lock().await;
    let fixture = Fixture::new().await;
    let original = fixture.old_stage_id;
    let before = runs::find_by_id(&fixture.pool, fixture.run_id)
        .await
        .unwrap()
        .unwrap();
    // Compile a second genuine format2 quartet which flips release=false to
    // release=true. A stale prepared false would wrongly publish a retry.
    let replacement = Fixture::with_task_agent(Some("commit_and_push_to_github")).await;
    let changed = runs::find_by_id(&replacement.pool, replacement.run_id)
        .await
        .unwrap()
        .unwrap();
    let changed_release = retry_state_has_release_post_approval_tasks(&changed, "gate");
    let catalog_hash = if corrupt_hash {
        before.catalog_snapshot_hash.clone()
    } else {
        changed.catalog_snapshot_hash.clone()
    };
    let registration = Registration::install(fixture.run_id);
    let (done, watchdog) = release_watchdog(vec![registration.probe.clone()]);
    let command = spawn_retry(&fixture);
    let entered = registration.probe.wait_for_entry_async().await;
    let mutation: Result<()> = async {
        let mut tx = db::writer::begin_repository_transaction(&fixture.pool, "test.post_approval_preparation.context_drift").await?;
        let changed_rows = sqlx::query("UPDATE runs SET workflow_snapshot_json = $1, workflow_snapshot_hash = $2, catalog_snapshot_json = $3, catalog_snapshot_hash = $4, agent_catalog_yaml_path = $5 WHERE id = $6")
            .bind(&changed.workflow_snapshot_json).bind(&changed.workflow_snapshot_hash)
            .bind(&changed.catalog_snapshot_json).bind(&catalog_hash).bind(&changed.agent_catalog_yaml_path)
            .bind(fixture.run_id.to_string()).execute(&mut **tx).await?;
        anyhow::ensure!(changed_rows.rows_affected() == 1, "fixture run was not changed");
        tx.commit().await?;
        Ok(())
    }.await;
    let _ = done.send(());
    let physical = watchdog.join();
    let command = command.await;
    registration.probe.drain_physical();
    let calls = lock(&registration.probe.phase).calls;
    let state = if corrupt_hash {
        // Direct execution readback must deny a mismatched digest. Inspect
        // the actual command rows through the transactional repository to
        // independently verify RetryStage's canonical warning path.
        let error = runs::find_by_id(&fixture.pool, fixture.run_id).await.unwrap_err();
        assert_eq!(error.to_string(), "run_snapshot_digest_mismatch");
        let mut tx = fixture.pool.begin().await.unwrap();
        let run = runs::find_by_id_tx(&mut tx, fixture.run_id).await.unwrap().unwrap();
        tx.rollback().await.unwrap();
        Ok(DurableState {
            run,
            stages: stages::list_by_run(&fixture.pool, fixture.run_id).await.unwrap(),
            authorities: retry_stage_execution_authorities::list_by_run(&fixture.pool, fixture.run_id).await.unwrap(),
            work: work_items::list_by_run(&fixture.pool, fixture.run_id).await.unwrap(),
            approvals: approvals::list_by_run(&fixture.pool, fixture.run_id).await.unwrap(),
        })
    } else {
        durable(&fixture).await
    };
    fixture.close().await;
    replacement.close().await;
    drop(registration);

    mutation.unwrap();
    assert!(entered && physical.unwrap().into_iter().all(|finished| finished));
    assert!(
        changed_release.unwrap(),
        "replacement did not change the consumed release fact"
    );
    assert_eq!(
        calls, 2,
        "stale prepared facts bypassed the canonical compiler fallback"
    );
    let state = state.unwrap();
    assert_eq!(
        state.run.workflow_snapshot_json,
        changed.workflow_snapshot_json
    );
    assert_eq!(
        state.run.catalog_snapshot_json,
        changed.catalog_snapshot_json
    );
    assert_eq!(
        state.run.workflow_snapshot_hash,
        changed.workflow_snapshot_hash
    );
    assert_eq!(state.run.catalog_snapshot_hash, catalog_hash);
    assert_eq!(
        state.run.agent_catalog_yaml_path,
        changed.agent_catalog_yaml_path
    );
    if corrupt_hash {
        // The existing RetryStage inspector warns and uses false on an invalid
        // quartet. Preparation must not silently turn it into a verified pair.
        assert!(verified_run_snapshot_pair(&state.run).is_err());
        assert!(matches!(
            command.unwrap().unwrap().result,
            CommandResult::StageRetryScheduled { .. }
        ));
        assert_retry_published(&state, original);
    } else {
        assert!(verified_run_snapshot_pair(&state.run).unwrap().is_some());
        let error = command.unwrap().err().unwrap().to_string();
        assert!(
            error
                .to_lowercase()
                .contains("requires_effect_reconciliation"),
            "unexpected canonical release guard: {error}"
        );
        assert_eq!(state.stages.len(), 1);
        assert_eq!(state.stages[0].id, original);
        assert_eq!(state.stages[0].status, StageStatus::Failed);
        assert!(state.authorities.is_empty() && state.work.is_empty());
        assert_eq!(state.run.status, RunStatus::Blocked);
    }
}

#[tokio::test(flavor = "current_thread")]
async fn retry_valid_exact_context_drift_rechecks_canonical_snapshot() {
    run_retry_drift(false).await;
}

#[tokio::test(flavor = "current_thread")]
async fn retry_corrupt_context_drift_preserves_canonical_warning_fallback() {
    run_retry_drift(true).await;
}

#[tokio::test(flavor = "current_thread")]
async fn retry_p083_replays_and_validation_short_circuit_before_preparation() {
    let _serial = test_serial().lock().await;
    let fixture = Fixture::new().await;
    let original = fixture.old_stage_id;
    let command = fixture.retry();
    let first = fixture
        .handler
        .handle(command.clone(), CallerContext::test_fixture())
        .await;
    let first_state = durable(&fixture).await;
    let registration = Registration::install(fixture.run_id);
    registration.probe.release();
    let replay = fixture
        .handler
        .handle(command.clone(), CallerContext::test_fixture())
        .await;
    let mut alias = command.clone();
    if let Command::RetryStage(ref mut retry) = alias {
        retry.request_id = Some(uuid::Uuid::new_v4().to_string());
    }
    let alias = fixture
        .handler
        .handle(alias, CallerContext::test_fixture())
        .await;
    let mut missing = command.clone();
    if let Command::RetryStage(ref mut retry) = missing {
        retry.request_id = None;
    }
    let missing = fixture
        .handler
        .handle(missing, CallerContext::test_fixture())
        .await;
    let mut mismatch = command;
    if let Command::RetryStage(ref mut retry) = mismatch {
        retry.consume_quota_budget_now = true;
    }
    let mismatch = fixture
        .handler
        .handle(mismatch, CallerContext::test_fixture())
        .await;
    registration.probe.drain_physical();
    let calls = lock(&registration.probe.phase).calls;
    let final_state = durable(&fixture).await;
    fixture.close().await;
    drop(registration);

    for outcome in [first, replay, alias] {
        assert!(matches!(
            outcome.unwrap().result,
            CommandResult::StageRetryScheduled { .. }
        ));
    }
    assert!(missing
        .err()
        .unwrap()
        .to_string()
        .contains("MISSING_REQUEST_ID"));
    assert!(mismatch
        .err()
        .unwrap()
        .to_string()
        .contains("REQUEST_INTENT_MISMATCH"));
    assert_eq!(calls, 0, "P083 replay or early validation ran preparation");
    let before = first_state.unwrap();
    let after = final_state.unwrap();
    assert_retry_published(&before, original);
    assert_retry_published(&after, original);
    assert_eq!(
        before.stages.iter().map(|row| row.id).collect::<Vec<_>>(),
        after.stages.iter().map(|row| row.id).collect::<Vec<_>>()
    );
    assert_eq!(before.authorities[0].id, after.authorities[0].id);
    assert_eq!(before.work[0].id, after.work[0].id);
}

impl Fixture {
    async fn request_approval(&self) -> Result<ApprovalId> {
        let id = ApprovalId::new();
        let mut tx = db::writer::begin_repository_transaction(
            &self.pool,
            "test.post_approval_preparation.request_approval",
        )
        .await?;
        sqlx::query("UPDATE stage_executions SET status = 'waiting_approval', completed_at = NULL, settlement_kind = NULL WHERE id = $1")
            .bind(self.old_stage_id.to_string()).execute(&mut **tx).await?;
        sqlx::query("UPDATE runs SET status = 'running' WHERE id = $1")
            .bind(self.run_id.to_string())
            .execute(&mut **tx)
            .await?;
        approvals::insert_tx(
            &mut tx,
            &Approval {
                id,
                run_id: self.run_id,
                stage_id: "gate".into(),
                decision: ApprovalDecision::Pending,
                requested_at: Utc::now(),
                decided_at: None,
                comment: None,
                expires_at: None,
            },
        )
        .await?;
        tx.commit().await?;
        Ok(id)
    }
}

async fn grant_waiting_gate(resolve: bool, post_tasks: bool, other_wait: bool) {
    let _serial = test_serial().lock().await;
    let fixture = Fixture::with_post_tasks(post_tasks).await;
    let approval_id = fixture.request_approval().await.unwrap();
    let run_id = fixture.run_id;
    runs::update_status(&fixture.pool, run_id, RunStatus::WaitingApproval)
        .await
        .unwrap();
    if other_wait {
        approvals::insert(
            &fixture.pool,
            &Approval {
                id: ApprovalId::new(),
                run_id,
                stage_id: "other".into(),
                decision: ApprovalDecision::Requested,
                requested_at: Utc::now(),
                decided_at: None,
                comment: None,
                expires_at: None,
            },
        )
        .await
        .unwrap();
    }
    let mut notifications = fixture.handler.events.subscribe();
    let command = if resolve {
        Command::ResolveApproval(ResolveApprovalCmd {
            approval_id,
            decision: ApprovalResolutionDecision::Approved,
            rationale: None,
            run_id,
            stage_id: "gate".into(),
            idempotency_key: None,
            request_id: Some(uuid::Uuid::new_v4().to_string()),
        })
    } else {
        Command::ApproveStage(ApproveStageCmd {
            run_id,
            stage_id: "gate".into(),
            comment: None,
        })
    };
    fixture
        .handler
        .handle(command.clone(), CallerContext::test_fixture())
        .await
        .unwrap();
    let initial = durable(&fixture).await.unwrap();
    if resolve {
        fixture
            .handler
            .handle(command, CallerContext::test_fixture())
            .await
            .unwrap();
    }
    let after = durable(&fixture).await.unwrap();
    let mut resumed = 0;
    while let Ok(event) = notifications.try_recv() {
        if matches!(event, DomainEvent::RunStatusChanged { run_id: id, status: RunStatus::Running } if id == run_id)
        {
            resumed += 1;
        }
    }
    if post_tasks {
        let orchestrator = crate::orchestrator::Orchestrator::new_with_db_writer(
            fixture.pool.clone(),
            fixture.handler.events.clone(),
            fixture.handler.work_queue.clone(),
            fixture.writer.clone(),
        );
        orchestrator.advance_run(run_id).await.unwrap();
        orchestrator.advance_run(run_id).await.unwrap();
        let advanced = durable(&fixture).await.unwrap();
        assert_eq!(
            advanced.run.status,
            if other_wait { RunStatus::WaitingApproval } else { RunStatus::Running }
        );
        assert_eq!(
            advanced.work.iter().filter(|w| w.kind == WorkItemKind::InvokeAgent).count(),
            usize::from(!other_wait),
        );
        assert_eq!(advanced.approvals.len(), after.approvals.len());
    }
    fixture.close().await;
    let resume = !post_tasks && !other_wait;
    assert_eq!(
        initial.run.status,
        if resume {
            RunStatus::Running
        } else {
            RunStatus::WaitingApproval
        }
    );
    assert_eq!(after.run.status, initial.run.status);
    assert_eq!(after.run.current_state.as_deref(), Some("gate"));
    assert_eq!(after.work.len(), 1);
    assert_eq!(initial.work[0].id, after.work[0].id);
    assert_eq!(after.work[0].kind, WorkItemKind::AdvanceRun);
    assert_eq!(
        after.stages[0].status,
        if post_tasks {
            StageStatus::Running
        } else {
            StageStatus::Completed
        }
    );
    assert_eq!(resumed, usize::from(resume));
}

#[tokio::test]
async fn manual_grant_resumes_once_with_exact_command_replay() {
    grant_waiting_gate(true, false, false).await;
}

#[tokio::test]
async fn manual_grant_resumes_with_stage_approval() {
    grant_waiting_gate(false, false, false).await;
}

#[tokio::test]
async fn manual_grant_preserves_other_waits_and_post_approval_tasks() {
    grant_waiting_gate(true, false, true).await;
}

#[tokio::test]
async fn p117_resume_post_approval_tasks_only_after_the_last_wait() {
    grant_waiting_gate(true, true, false).await;
    grant_waiting_gate(true, true, true).await;
}

#[tokio::test]
async fn manual_grant_requires_live_attempt_and_rolls_back_with_decision() {
    let _serial = test_serial().lock().await;
    let fixture = Fixture::new().await;
    let approval = fixture.request_approval().await.unwrap();
    let run = fixture.run_id;
    let stage = fixture.old_stage_id;
    runs::update_status(&fixture.pool, run, RunStatus::WaitingApproval)
        .await
        .unwrap();
    let mut tx = db::writer::begin_repository_transaction(
        &fixture.pool,
        "test.post_approval_preparation.live_grant",
    )
    .await
    .unwrap();
    let now = Utc::now();
    approvals::resolve_tx(&mut tx, approval, ApprovalDecision::Granted, now, None)
        .await
        .unwrap();
    assert!(
        !runs::resume_granted_gate_tx(&mut tx, run, stage, approval)
            .await
            .unwrap()
    );
    stages::settle_tx(&mut tx, stage, StageSettlementKind::Completed, now)
        .await
        .unwrap();
    for change in [
        "UPDATE runs SET current_state = 'other' WHERE id=$1",
        "UPDATE runs SET cancellation_requested_at = started_at WHERE id=$1",
        "UPDATE runs SET status = 'blocked' WHERE id=$1",
        "UPDATE runs SET completed_at = started_at WHERE id=$1",
    ] {
        let mut nested = sqlx::Acquire::begin(&mut *tx).await.unwrap();
        sqlx::query(sqlx::AssertSqlSafe(change))
            .bind(run.to_string())
            .execute(&mut *nested)
            .await
            .unwrap();
        assert!(
            !runs::resume_granted_gate_tx(&mut nested, run, stage, approval)
                .await
                .unwrap()
        );
        nested.rollback().await.unwrap();
    }
    let mut other = stages::list_by_run_tx(&mut tx, run)
        .await
        .unwrap()
        .remove(0);
    other.id = StageExecutionId::new();
    other.stage_id = "earlier".to_string();
    stages::insert_tx(&mut tx, &other).await.unwrap();
    sqlx::query(
        "INSERT INTO workflow_gate_approval_attempts(approval_id,stage_execution_id) VALUES($1,$2)",
    )
    .bind(approval.to_string())
    .bind(other.id.to_string())
    .execute(&mut **tx)
    .await
    .unwrap();
    assert!(
        !runs::resume_granted_gate_tx(&mut tx, run, stage, approval)
            .await
            .unwrap()
    );
    sqlx::query(
        "UPDATE workflow_gate_approval_attempts SET stage_execution_id=$1 WHERE approval_id=$2",
    )
    .bind(stage.to_string())
    .bind(approval.to_string())
    .execute(&mut **tx)
    .await
    .unwrap();
    assert!(
        runs::resume_granted_gate_tx(&mut tx, run, stage, approval)
            .await
            .unwrap()
    );
    assert!(
        !runs::resume_granted_gate_tx(&mut tx, run, stage, approval)
            .await
            .unwrap()
    );
    tx.rollback().await.unwrap();
    let state = durable(&fixture).await.unwrap();
    fixture.close().await;
    assert_eq!(state.run.status, RunStatus::WaitingApproval);
    assert_eq!(state.stages.len(), 1);
    assert_eq!(state.stages[0].status, StageStatus::WaitingApproval);
    assert_eq!(state.approvals[0].decision, ApprovalDecision::Pending);
    assert!(state.work.is_empty());
}

async fn run_approval_probe(post_tasks: bool, mode: ProgressProbe) {
    let _serial = test_serial().lock().await;
    let fixture = Fixture::with_post_tasks(post_tasks).await;
    let approval_id = fixture.request_approval().await.unwrap();
    let original = fixture.old_stage_id;
    let command = if post_tasks {
        Command::ResolveApproval(ResolveApprovalCmd {
            approval_id,
            decision: ApprovalResolutionDecision::Approved,
            rationale: Some("Fixture approval".into()),
            run_id: fixture.run_id,
            stage_id: "gate".into(),
            idempotency_key: None,
            request_id: Some(uuid::Uuid::new_v4().to_string()),
        })
    } else {
        Command::ApproveStage(ApproveStageCmd {
            run_id: fixture.run_id,
            stage_id: "gate".into(),
            comment: Some("Fixture approval".into()),
        })
    };
    let registration = Registration::install(fixture.run_id);
    let kick = Arc::new(Notify::new());
    let (progress_tx, progress_rx) = mpsc::channel();
    let observer_pool = fixture.pool.clone();
    let observer_idea = fixture.other_idea_id;
    let observer_kick = kick.clone();
    let observer = tokio::spawn(async move {
        observer_kick.notified().await;
        let outcome: Result<()> = async {
            match mode {
                ProgressProbe::Heartbeat => tokio::task::yield_now().await,
                ProgressProbe::UnrelatedWriter => {
                    let mut tx = db::writer::begin_repository_transaction(&observer_pool, "test.post_approval_preparation.approval_unrelated_writer").await?;
                    let updated = sqlx::query("UPDATE ideas SET title = 'Approval independent writer completed' WHERE id = $1")
                        .bind(observer_idea.to_string()).execute(&mut **tx).await?;
                    anyhow::ensure!(updated.rows_affected() == 1, "unrelated fixture idea was not updated");
                    tx.commit().await?;
                }
            }
            Ok(())
        }.await;
        let _ = progress_tx.send(outcome.as_ref().map(|_| ()).map_err(ToString::to_string));
        outcome
    });
    let control = controller(registration.probe.clone(), kick, progress_rx);
    let handler = fixture.handler.clone();
    let command =
        tokio::spawn(async move { handler.handle(command, CallerContext::test_fixture()).await })
            .await;
    let observer = observer.await;
    let report = control.join();
    registration.probe.drain_physical();
    let calls = lock(&registration.probe.phase).calls;
    let state = durable(&fixture).await;
    let independent_title = ideas::find_by_id(&fixture.pool, fixture.other_idea_id).await;
    fixture.close().await;
    drop(registration);

    let command = command.unwrap().unwrap();
    assert!(
        matches!(command.result, CommandResult::StageApproved { approval_id: actual } if actual == approval_id)
    );
    observer.unwrap().unwrap();
    let report = report.unwrap();
    assert!(report.entered_compile && report.physical_compile_finished);
    assert_eq!(calls, 1, "approval did not reuse its exact prepared facts");
    assert!(
        report.progress_before_release,
        "approval progress waited for compile release: {report:?}"
    );
    if matches!(mode, ProgressProbe::UnrelatedWriter) {
        assert_eq!(
            independent_title.unwrap().unwrap().title,
            "Approval independent writer completed"
        );
    }
    let state = state.unwrap();
    assert_eq!(state.stages.len(), 1);
    assert_eq!(state.stages[0].id, original);
    assert_eq!(
        state.stages[0].status,
        if post_tasks {
            StageStatus::Running
        } else {
            StageStatus::Completed
        }
    );
    assert_eq!(
        state.stages[0].settlement_kind,
        if post_tasks {
            None
        } else {
            Some(StageSettlementKind::Completed)
        }
    );
    assert_eq!(state.approvals.len(), 1);
    assert_eq!(state.approvals[0].id, approval_id);
    assert_eq!(state.approvals[0].decision, ApprovalDecision::Granted);
    assert!(state.approvals[0].decided_at.is_some());
    assert_eq!(state.work.len(), 1);
    assert_eq!(state.work[0].kind, WorkItemKind::AdvanceRun);
    assert_eq!(state.work[0].status, WorkItemStatus::Pending);
    let payload: serde_json::Value = serde_json::from_str(&state.work[0].payload_json).unwrap();
    assert_eq!(payload["run_id"], state.run.id.to_string());
    assert!(state.authorities.is_empty());
}

#[tokio::test(flavor = "current_thread")]
async fn resolve_approval_with_tasks_keeps_heartbeat_and_runs_stage() {
    run_approval_probe(true, ProgressProbe::Heartbeat).await;
}

#[tokio::test(flavor = "current_thread")]
async fn approve_without_tasks_allows_unrelated_writer_and_completes_stage() {
    run_approval_probe(false, ProgressProbe::UnrelatedWriter).await;
}

#[tokio::test(flavor = "current_thread")]
async fn unsupported_preparation_contexts_keep_actual_canonical_retry_behavior() {
    let _serial = test_serial().lock().await;
    let runtime_thread = thread::current().id();
    for case in [
        "relative_path",
        "default_path",
        "root_path",
        "long_path",
        "large_input",
        "legacy_catalog",
    ] {
        let fixture = Fixture::new().await;
        let original = fixture.old_stage_id;
        let mut run = runs::find_by_id(&fixture.pool, fixture.run_id)
            .await
            .unwrap()
            .unwrap();
        match case {
            "relative_path" => run.agent_catalog_yaml_path = Some("agents.yaml".into()),
            "default_path" => run.agent_catalog_yaml_path = None,
            "root_path" => run.agent_catalog_yaml_path = Some("/".into()),
            "long_path" => run.agent_catalog_yaml_path = Some(format!("/{}", "x".repeat(4096))),
            "large_input" => {
                let mut workflow: serde_json::Value =
                    serde_json::from_str(run.workflow_snapshot_json.as_deref().unwrap()).unwrap();
                workflow["states"]["gate"]["label"] = serde_json::json!("x".repeat(128 * 1024));
                let raw = workflow.to_string();
                run.workflow_snapshot_hash = Some(format!("{:x}", Sha256::digest(raw.as_bytes())));
                run.workflow_snapshot_json = Some(raw);
            }
            "legacy_catalog" => {
                // This is the actual authored source, not a forged format2 body.
                let raw = std::fs::read_to_string(run.agent_catalog_yaml_path.as_deref().unwrap())
                    .unwrap();
                let authored: serde_json::Value = serde_json::from_str(&raw).unwrap();
                assert!(authored.get("catalog_snapshot_format_version").is_none());
                run.catalog_snapshot_hash = Some(format!("{:x}", Sha256::digest(raw.as_bytes())));
                run.catalog_snapshot_json = Some(raw);
            }
            _ => unreachable!(),
        }
        let mut tx = db::writer::begin_repository_transaction(
            &fixture.pool,
            "test.post_approval_preparation.unsupported_context",
        )
        .await
        .unwrap();
        sqlx::query("UPDATE runs SET workflow_snapshot_json = $1, workflow_snapshot_hash = $2, catalog_snapshot_json = $3, catalog_snapshot_hash = $4, agent_catalog_yaml_path = $5 WHERE id = $6")
            .bind(&run.workflow_snapshot_json).bind(&run.workflow_snapshot_hash)
            .bind(&run.catalog_snapshot_json).bind(&run.catalog_snapshot_hash).bind(&run.agent_catalog_yaml_path)
            .bind(fixture.run_id.to_string()).execute(&mut **tx).await.unwrap();
        tx.commit().await.unwrap();
        let registration = Registration::install(fixture.run_id);
        registration.probe.release();
        let outcome = fixture
            .handler
            .handle(fixture.retry(), CallerContext::test_fixture())
            .await;
        registration.probe.drain_physical();
        let calls = lock(&registration.probe.phase).calls;
        let caller_threads = lock(&registration.probe.phase).caller_threads.clone();
        let state = durable(&fixture).await;
        fixture.close().await;
        drop(registration);

        assert!(
            matches!(
                outcome.unwrap().result,
                CommandResult::StageRetryScheduled { .. }
            ),
            "{case}"
        );
        assert_eq!(
            calls, 1,
            "{case}: canonical fallback was skipped or duplicated"
        );
        assert_eq!(
            caller_threads,
            vec![runtime_thread],
            "{case}: unsupported context entered background preparation"
        );
        let state = state.unwrap();
        assert!(
            verified_run_snapshot_pair(&state.run).unwrap().is_some(),
            "{case}"
        );
        assert_retry_published(&state, original);
    }
}

// Trace correlation guards use real committed command/queue state. The original
// nine preparation oracles above remain unchanged.
#[derive(Clone, Default)]
struct AdvanceTraceCapture {
    events: Arc<Mutex<Vec<std::collections::BTreeMap<String, String>>>>,
    next_span: Arc<std::sync::atomic::AtomicU64>,
}

#[derive(Default)]
struct AdvanceTraceFields(std::collections::BTreeMap<String, String>);

impl tracing::field::Visit for AdvanceTraceFields {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        self.0.insert(field.name().into(), format!("{value:?}"));
    }
    fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
        self.0.insert(field.name().into(), value.into());
    }
    fn record_u64(&mut self, field: &tracing::field::Field, value: u64) {
        self.0.insert(field.name().into(), value.to_string());
    }
    fn record_i64(&mut self, field: &tracing::field::Field, value: i64) {
        self.0.insert(field.name().into(), value.to_string());
    }
}

impl tracing::Subscriber for AdvanceTraceCapture {
    fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
        true
    }
    fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(
            self.next_span
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
                + 1,
        )
    }
    fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
    fn event(&self, event: &tracing::Event<'_>) {
        let mut fields = AdvanceTraceFields::default();
        event.record(&mut fields);
        if fields.0.contains_key("advance_event") {
            lock(&self.events).push(fields.0);
        }
    }
    fn enter(&self, _: &tracing::span::Id) {}
    fn exit(&self, _: &tracing::span::Id) {}
}

fn advance_trace_rows(
    capture: &AdvanceTraceCapture,
) -> Vec<std::collections::BTreeMap<String, String>> {
    lock(&capture.events).clone()
}

fn assert_safe_advance_trace(rows: &[std::collections::BTreeMap<String, String>]) {
    let allowed = [
        "message",
        "advance_event",
        "event_version",
        "run_id",
        "work_item_id_hash",
        "work_item_attempt",
        "origin",
        "command_journal_id_hash",
        "submitted_mono_us",
        "event_mono_us",
        "enqueue_elapsed_us",
        "admission_wait_us",
        "claim_call_elapsed_us",
        "item_id",
        "kind",
        "attempt",
        "outcome",
        "elapsed_us",
    ];
    for row in rows {
        assert!(
            row.keys().all(|key| allowed.contains(&key.as_str())),
            "unexpected trace field names"
        );
        assert_eq!(row["event_version"], "1");
        assert_eq!(row["work_item_id_hash"].len(), 16);
        assert!(row["work_item_id_hash"]
            .bytes()
            .all(|c| c.is_ascii_hexdigit()));
        row["event_mono_us"].parse::<u64>().unwrap();
    }
}

fn independent_trace_hash(id: &str) -> String {
    format!("{:x}", Sha256::digest(id.as_bytes()))[..16].to_owned()
}

#[tokio::test(flavor = "current_thread")]
async fn advance_trace_retry_commit_links_durable_work_and_replay_stays_silent() {
    let _serial = test_serial().lock().await;
    let fixture = Fixture::new().await;
    let capture = AdvanceTraceCapture::default();
    // A dispatcher guard on a current-thread runtime is not an entered span.
    let dispatcher = tracing::subscriber::set_default(capture.clone());
    let command = fixture.retry();
    let first = fixture
        .handler
        .handle(command.clone(), CallerContext::test_fixture())
        .await;
    let replay = fixture
        .handler
        .handle(command, CallerContext::test_fixture())
        .await;
    let state = durable(&fixture).await;
    fixture.close().await;
    drop(dispatcher);
    let rows = advance_trace_rows(&capture);
    let first = first.unwrap();
    replay.unwrap();
    let state = state.unwrap();
    let enqueued: Vec<_> = rows
        .iter()
        .filter(|row| row["advance_event"] == "enqueue_committed")
        .collect();
    assert_eq!(
        enqueued.len(),
        1,
        "replay fabricated another durable enqueue trace"
    );
    assert_eq!(state.work.len(), 1);
    let row = enqueued[0];
    assert_eq!(row["origin"], "command.RetryStage");
    assert_eq!(row["run_id"], state.run.id.to_string());
    assert_eq!(
        row["work_item_id_hash"],
        independent_trace_hash(&state.work[0].id)
    );
    assert_eq!(
        row["command_journal_id_hash"],
        independent_trace_hash(&first.journal_id)
    );
    assert_eq!(row["work_item_attempt"], "0");
    assert!(
        row["event_mono_us"].parse::<u64>().unwrap()
            >= row["submitted_mono_us"].parse::<u64>().unwrap()
    );
    assert_safe_advance_trace(&rows);
}

#[tokio::test(flavor = "current_thread")]
async fn advance_trace_rolled_back_retry_never_claims_committed_enqueue() {
    let _serial = test_serial().lock().await;
    let mut fixture = Fixture::new().await;
    Arc::get_mut(&mut fixture.handler)
        .unwrap()
        .retry_stage_failure_injection = Some(Arc::new(|phase| {
        if phase == "enqueue_retry_wake" {
            anyhow::bail!("trace fixture rollback after staging");
        }
        Ok(())
    }));
    let capture = AdvanceTraceCapture::default();
    let dispatcher = tracing::subscriber::set_default(capture.clone());
    let outcome = fixture
        .handler
        .handle(fixture.retry(), CallerContext::test_fixture())
        .await;
    let state = durable(&fixture).await;
    fixture.close().await;
    drop(dispatcher);
    let rows = advance_trace_rows(&capture);
    assert!(outcome
        .err()
        .unwrap()
        .to_string()
        .contains("trace fixture rollback after staging"));
    let state = state.unwrap();
    assert_eq!(state.stages.len(), 1);
    assert_eq!(state.stages[0].status, StageStatus::Failed);
    assert!(state.work.is_empty() && state.authorities.is_empty());
    assert_eq!(state.run.status, RunStatus::Blocked);
    assert!(
        !rows
            .iter()
            .any(|row| row["advance_event"] == "enqueue_committed"),
        "rolled-back row was logged as committed"
    );
    assert_safe_advance_trace(&rows);
}

#[tokio::test(flavor = "current_thread")]
async fn advance_trace_approval_and_followup_correlate_real_durable_attempts() {
    let _serial = test_serial().lock().await;
    let fixture = Fixture::new().await;
    let approval_id = fixture.request_approval().await.unwrap();
    let queue = fixture.handler.work_queue.clone();
    let events = crate::event_bus::new_bus(64);
    let orchestrator = Arc::new(crate::orchestrator::Orchestrator::new_with_db_writer(
        fixture.pool.clone(),
        events.clone(),
        queue.clone(),
        fixture.writer.clone(),
    ));
    let executor = crate::executor::BackgroundExecutor::new(
        fixture.pool.clone(),
        queue,
        orchestrator,
        Arc::new(AcpRuntimeManager::new_with_adapters(vec![])),
        events,
    );
    let capture = AdvanceTraceCapture::default();
    let dispatcher = tracing::subscriber::set_default(capture.clone());
    let command = fixture
        .handler
        .handle(
            Command::ApproveStage(ApproveStageCmd {
                run_id: fixture.run_id,
                stage_id: "gate".into(),
                comment: None,
            }),
            CallerContext::test_fixture(),
        )
        .await;
    let initial = durable(&fixture).await;
    let first = executor.process_next_item().await;
    let after_transition = durable(&fixture).await;
    let second = executor.process_next_item().await;
    let finished = durable(&fixture).await;
    let owners_drained = executor.shutdown_advances(Duration::from_secs(5)).await;
    fixture.close().await;
    drop(dispatcher);
    let rows = advance_trace_rows(&capture);
    assert!(
        matches!(command.unwrap().result, CommandResult::StageApproved { approval_id: actual } if actual == approval_id)
    );
    assert!(first.unwrap() && second.unwrap());
    assert!(
        owners_drained,
        "actual advance owners did not drain before cleanup"
    );
    let initial = initial.unwrap();
    let transitioned = after_transition.unwrap();
    let finished = finished.unwrap();
    assert_eq!(initial.work.len(), 1);
    assert_eq!(transitioned.work.len(), 2);
    assert_eq!(finished.run.status, RunStatus::Completed);
    let advance_work: Vec<_> = finished
        .work
        .iter()
        .filter(|item| item.kind == WorkItemKind::AdvanceRun)
        .collect();
    assert_eq!(advance_work.len(), 2);
    assert!(advance_work
        .iter()
        .all(|item| item.status == WorkItemStatus::Completed));
    let enqueued: Vec<_> = rows
        .iter()
        .filter(|row| row["advance_event"] == "enqueue_committed")
        .collect();
    assert_eq!(enqueued.len(), 2);
    assert_eq!(enqueued[0]["origin"], "command.ApproveStage");
    assert_eq!(enqueued[1]["origin"], "workflow.transition.commit");
    for item in advance_work {
        let hash = independent_trace_hash(&item.id);
        let linked: Vec<_> = rows
            .iter()
            .filter(|row| row["work_item_id_hash"] == hash)
            .collect();
        assert!(linked
            .iter()
            .all(|row| row["run_id"] == finished.run.id.to_string()));
        assert_eq!(
            linked
                .iter()
                .filter(|row| row["advance_event"] == "enqueue_committed")
                .count(),
            1
        );
        for phase in [
            "claim_returned",
            "process_started",
            "process_returned",
            "children_drained",
            "attempt_settled",
        ] {
            let events: Vec<_> = linked
                .iter()
                .filter(|row| row["advance_event"] == phase)
                .collect();
            assert_eq!(events.len(), 1, "missing or duplicate phase {phase}");
            assert_eq!(events[0]["work_item_attempt"], "1");
        }
        assert_eq!(
            linked
                .iter()
                .find(|row| row["advance_event"] == "attempt_settled")
                .unwrap()["outcome"],
            "changed"
        );
    }
    assert_safe_advance_trace(&rows);
}

#[tokio::test(flavor = "current_thread")]
async fn advance_trace_resolve_approval_matches_exact_persisted_uuid() {
    let _serial = test_serial().lock().await;
    let fixture = Fixture::with_post_tasks(true).await;
    let approval_id = fixture.request_approval().await.unwrap();
    let capture = AdvanceTraceCapture::default();
    let dispatcher = tracing::subscriber::set_default(capture.clone());
    let command = fixture
        .handler
        .handle(
            Command::ResolveApproval(ResolveApprovalCmd {
                approval_id,
                decision: ApprovalResolutionDecision::Approved,
                rationale: None,
                run_id: fixture.run_id,
                stage_id: "gate".into(),
                idempotency_key: None,
                request_id: Some(uuid::Uuid::new_v4().to_string()),
            }),
            CallerContext::test_fixture(),
        )
        .await;
    let state = durable(&fixture).await;
    fixture.close().await;
    drop(dispatcher);
    let rows = advance_trace_rows(&capture);
    let command = command.unwrap();
    let state = state.unwrap();
    assert_eq!(state.work.len(), 1);
    let enqueued: Vec<_> = rows
        .iter()
        .filter(|row| row["advance_event"] == "enqueue_committed")
        .collect();
    assert_eq!(enqueued.len(), 1);
    let row = enqueued[0];
    assert_eq!(row["origin"], "command.ResolveApproval");
    assert_eq!(row["run_id"], state.run.id.to_string());
    assert_eq!(
        row["work_item_id_hash"],
        independent_trace_hash(&state.work[0].id)
    );
    assert_eq!(
        row["command_journal_id_hash"],
        independent_trace_hash(&command.journal_id)
    );
    assert_eq!(state.stages[0].status, StageStatus::Running);
    assert_eq!(state.approvals[0].decision, ApprovalDecision::Granted);
    assert_safe_advance_trace(&rows);
}

// Prepared fault-injection regressions for adjacent canonical domain writes.
// Existing scheduling/trace oracles above remain a byte-exact prefix.
#[derive(Clone, Copy)]
enum AtomicAdvanceFault {
    Transition,
    BareEnd,
}

impl AtomicAdvanceFault {
    fn marker(self) -> &'static str {
        match self {
            Self::Transition => "atomic_current_state_abort",
            Self::BareEnd => "atomic_run_completed_abort",
        }
    }
    async fn inject(self,pool:&sqlx::PgPool) -> anyhow::Result<crate::pg_fixture::WriteProbe> {
        let (cond,action)=match self {
            Self::Transition=>("NEW.relation='control_runs' AND NEW.facts->>'current_state'='done'",
                "RAISE EXCEPTION 'atomic_current_state_abort'"),
            Self::BareEnd=>("NEW.relation='control_runs' AND NEW.facts->>'status'='completed'",
                "RAISE EXCEPTION 'atomic_run_completed_abort'"),
        };
        crate::pg_fixture::WriteProbe::install(pool,"publication_guards","UPDATE",cond,action).await
    }
}

fn atomic_advance_executor(fixture: &Fixture) -> crate::executor::BackgroundExecutor {
    let queue = fixture.handler.work_queue.clone();
    let events = crate::event_bus::new_bus(64);
    let orchestrator = Arc::new(crate::orchestrator::Orchestrator::new_with_db_writer(
        fixture.pool.clone(),
        events.clone(),
        queue.clone(),
        fixture.writer.clone(),
    ));
    crate::executor::BackgroundExecutor::new(
        fixture.pool.clone(),
        queue,
        orchestrator,
        Arc::new(AcpRuntimeManager::new_with_adapters(vec![])),
        events,
    )
}

#[derive(Debug, PartialEq)]
struct AtomicDomainSnapshot {
    run: String,
    stages: String,
    cursor: Option<String>,
    projection: Option<String>,
    progress: Option<(i64, i64, String, String, bool)>,
    terminal_invalidations: String,
    terminal_watermark: Option<String>,
}

async fn atomic_domain_snapshot(fixture: &Fixture) -> Result<AtomicDomainSnapshot> {
    let id = fixture.run_id.to_string();
    Ok(AtomicDomainSnapshot {
        run: sqlx::query_scalar("SELECT json_build_array(id,status,current_state,completed_at)::text FROM runs WHERE id=$1").bind(&id).fetch_one(&fixture.pool).await?,
        stages: sqlx::query_scalar("SELECT COALESCE(json_agg(json_build_array(id,stage_id,status,iteration,attempt_number,settlement_kind,started_at,completed_at))::text,'[]') FROM (SELECT * FROM stage_executions WHERE run_id=$1 ORDER BY rowid) AS items").bind(&id).fetch_one(&fixture.pool).await?,
        cursor: sqlx::query_scalar("SELECT record_json FROM workflow_transition_cursors WHERE run_id=$1").bind(&id).fetch_optional(&fixture.pool).await?,
        projection: sqlx::query_scalar("SELECT json_build_array(active_index_json,run_state_json,exported_active_index_path,exported_run_state_path,updated_at)::text FROM run_state_projections WHERE run_id=$1").bind(&id).fetch_optional(&fixture.pool).await?,
        progress: sqlx::query_as(
            "SELECT revision, applied_revision, run_status, current_state, completed_at IS NULL
               FROM public.run_progress WHERE store_id=current_setting('chainworks.store_id')
                 AND run_id=$1",
        )
        .bind(&id)
        .fetch_optional(&fixture.pool)
        .await?,
        terminal_invalidations: sqlx::query_scalar("SELECT COALESCE(json_agg(json_build_array(id,projection_name,source_name,primary_key,invalidation_kind,payload_json,size_bytes,created_at_ms))::text,'[]') FROM (SELECT * FROM projection_invalidation_log WHERE projection_name='run_summaries' AND source_name='runs' AND primary_key=$1 ORDER BY id) AS items").bind(&id).fetch_one(&fixture.pool).await?,
        terminal_watermark: sqlx::query_scalar("SELECT json_build_array(watermark_ms,is_poisoned,last_error,updated_at_ms,first_healthy_at_ms)::text FROM projection_cursors WHERE projection_name='run_summaries' AND source_name='runs'").fetch_optional(&fixture.pool).await?,
    })
}

#[derive(Clone, Default)]
struct AtomicAdvanceErrors(Arc<Mutex<Vec<std::collections::BTreeMap<String, String>>>>);
impl tracing::Subscriber for AtomicAdvanceErrors {
    fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
        true
    }
    fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }
    fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
    fn enter(&self, _: &tracing::span::Id) {}
    fn exit(&self, _: &tracing::span::Id) {}
    fn event(&self, event: &tracing::Event<'_>) {
        if *event.metadata().level() == tracing::Level::ERROR {
            let mut fields = AdvanceTraceFields::default();
            event.record(&mut fields);
            lock(&self.0).push(fields.0);
        }
    }
}

struct AtomicAdvanceObservation {
    fault: AtomicAdvanceFault,
    injection_chain: Vec<String>,
    before_probe: AtomicDomainSnapshot,
    after_probe: AtomicDomainSnapshot,
    before_advance: AtomicDomainSnapshot,
    after_advance: AtomicDomainSnapshot,
    failed: DurableState,
    original_work: Vec<WorkItem>,
    failed_work_id: String,
    errors_before_recovery: Vec<std::collections::BTreeMap<String, String>>,
    errors_after_recovery: Vec<std::collections::BTreeMap<String, String>>,
    recovery_request: String,
    before_recovery: DurableState,
    recovered: DurableState,
    recovered_projection: Option<String>,
}

async fn observe_atomic_advance(
    fixture: &Fixture,
    executor: &crate::executor::BackgroundExecutor,
    fault: AtomicAdvanceFault,
) -> Result<AtomicAdvanceObservation> {
    fixture.request_approval().await?;
    fixture
        .handler
        .handle(
            Command::ApproveStage(ApproveStageCmd {
                run_id: fixture.run_id,
                stage_id: "gate".into(),
                comment: None,
            }),
            CallerContext::test_fixture(),
        )
        .await?;
    if matches!(fault, AtomicAdvanceFault::BareEnd) {
        anyhow::ensure!(
            executor.process_next_item().await?,
            "first real AdvanceRun was not processed"
        );
    }
    let original = durable(fixture).await?;
    let pending = original
        .work
        .iter()
        .filter(|item| {
            item.kind == WorkItemKind::AdvanceRun && item.status == WorkItemStatus::Pending
        })
        .collect::<Vec<_>>();
    anyhow::ensure!(
        pending.len() == 1,
        "expected one real pending AdvanceRun before fault"
    );
    let failed_work_id = pending[0].id.clone();
    let probe_fault=fault.inject(&fixture.pool).await?;
    // Validate the exact static trigger with the SAME registered repository
    // helper first. This is injection validation, not the actual queue result.
    let before_probe = atomic_domain_snapshot(fixture).await?;
    let probe = match fault {
        AtomicAdvanceFault::Transition => {
            runs::update_current_state(&fixture.pool, fixture.run_id, "done").await
        }
        AtomicAdvanceFault::BareEnd => {
            runs::mark_completed(&fixture.pool, fixture.run_id, Utc::now()).await
        }
    };
    let injection_chain = match probe {
        Err(error) => error.chain().map(ToString::to_string).collect(),
        Ok(()) => anyhow::bail!("static atomicity fault was not injected"),
    };
    let after_probe = atomic_domain_snapshot(fixture).await?;
    let errors = AtomicAdvanceErrors::default();
    let dispatcher = tracing::subscriber::set_default(errors.clone());
    // An export successor delivers its parent's committed running state
    // before attempting the terminal stage. Wait for that exact delivery
    // on the real worker, then snapshot both sides of the faulted write.
    let mut worker = executor.clone();
    let (arrived, mut exported) = tokio::sync::mpsc::channel(1);
    worker.after_transition_export = Some(arrived);
    let baseline = async {
        let release = tokio::time::timeout(Duration::from_secs(5), exported.recv())
            .await?
            .context("advance did not reach the post-export boundary")?;
        db::session_store::flush_execution(&fixture.pool).await?;
        let snapshot = atomic_domain_snapshot(fixture).await;
        drop(release);
        snapshot
    };
    let (processed, before_advance) = tokio::join!(worker.process_next_item(), baseline);
    let failed = durable(fixture).await;
    let after_advance = async {
        db::session_store::flush_execution(&fixture.pool).await?;
        atomic_domain_snapshot(fixture).await
    }
    .await;
    let errors_before_recovery = lock(&errors.0).clone();
    // Remove the test trigger even if processing/readback failed. Any remaining
    // task is drained by the caller before assertions and fixture removal.
    probe_fault.remove().await?;
    anyhow::ensure!(processed?, "faulted real AdvanceRun was not processed");
    let failed = failed?;
    let before_advance = before_advance?;
    let after_advance = after_advance?;
    let recovery_request = uuid::Uuid::new_v4().to_string();
    fixture
        .handler
        .handle(
            Command::RetryRun(RetryRunCmd {
                run_id: fixture.run_id,
                request_id: recovery_request.clone(),
            }),
            CallerContext::test_fixture(),
        )
        .await?;
    let before_recovery = durable(fixture).await?;
    if matches!(fault, AtomicAdvanceFault::BareEnd) {
        // The export was acknowledged before the later run update failed.
        // Old failed rows and a receipt for a different attempt both fence
        // RetryRun. Neither may dispatch even though the same run is due.
        let receipt: String = sqlx::query_scalar(
            "SELECT transition_export_sha256 FROM public.work_items
             WHERE store_id=current_setting('chainworks.store_id') AND id=$1
               AND starts_with(id,'transition-export:') AND status='failed'"
        ).bind(&failed_work_id).fetch_one(&fixture.pool).await?;
        let stale = db::evidence_spool::sha256_hex(format!("{receipt}/other").as_bytes());
        for value in [None, Some(stale.as_str()), Some(receipt.as_str())] {
            let count = sqlx::query(
                "UPDATE public.work_items SET transition_export_sha256=$2
                 WHERE store_id=current_setting('chainworks.store_id') AND id=$1 AND status='failed'"
            ).bind(&failed_work_id).bind(value).execute(&fixture.pool).await?.rows_affected();
            anyhow::ensure!(count == 1, "failed export changed during recovery");
            if value != Some(receipt.as_str()) {
                anyhow::ensure!(!executor.process_next_item().await?,
                    "unconfirmed export released a sibling");
            }
        }
    }
    anyhow::ensure!(
        executor.process_next_item().await?,
        "ordinary RetryRun work was not processed"
    );
    if matches!(fault, AtomicAdvanceFault::Transition) {
        anyhow::ensure!(
            executor.process_next_item().await?,
            "natural post-transition AdvanceRun was not processed"
        );
    }
    let recovered = durable(fixture).await?;
    let recovered_projection =
        sqlx::query_scalar("SELECT run_state_json FROM run_state_projections WHERE run_id=$1")
            .bind(fixture.run_id.to_string())
            .fetch_optional(&fixture.pool)
            .await?;
    let all_errors = lock(&errors.0).clone();
    let errors_after_recovery = all_errors[errors_before_recovery.len()..].to_vec();
    drop(dispatcher);
    Ok(AtomicAdvanceObservation {
        fault,
        injection_chain,
        before_probe,
        after_probe,
        before_advance,
        after_advance,
        failed,
        original_work: original.work,
        failed_work_id,
        errors_before_recovery,
        errors_after_recovery,
        recovery_request,
        before_recovery,
        recovered,
        recovered_projection,
    })
}

fn assert_atomic_advance_observation(observation: AtomicAdvanceObservation) {
    let o = observation;
    assert!(
        o.injection_chain
            .iter()
            .any(|message| message.contains(o.fault.marker())),
        "wrong injection cause: {:?}",
        o.injection_chain
    );
    assert_eq!(
        o.before_probe, o.after_probe,
        "fault helper probe changed canonical or projection state"
    );
    assert_eq!(o.after_probe.stages, o.before_advance.stages);
    assert_eq!(o.after_probe.run, o.before_advance.run);
    assert_eq!(o.after_probe.cursor, o.before_advance.cursor);
    assert_eq!(o.after_probe.terminal_watermark, o.before_advance.terminal_watermark);
    assert_eq!(o.before_advance.progress, o.after_advance.progress);
    if matches!(o.fault, AtomicAdvanceFault::BareEnd) {
        assert!(o.failed_work_id.starts_with("transition-export:"));
        assert_eq!(o.after_probe.progress, None);
        assert_eq!(o.after_probe.terminal_invalidations, "[]");
        assert_eq!(
            o.before_advance.progress,
            Some((1, 1, "running".into(), "done".into(), true))
        );
        let rows: Vec<serde_json::Value> =
            serde_json::from_str(&o.before_advance.terminal_invalidations).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0][4], "upsert");
    }
    let failed = o
        .failed
        .work
        .iter()
        .find(|item| item.id == o.failed_work_id)
        .unwrap();
    assert_eq!(failed.status, WorkItemStatus::Failed);
    assert_eq!(failed.attempt_count, 1);
    // The trigger is on the physical PostgreSQL relation. The native
    // transaction reports the injected SQL error, including the failing row.
    assert!(failed.last_error.as_deref().is_some_and(|e| e.contains(o.fault.marker())),
            "unexpected failed attempt: {:?}", failed.last_error);
    assert_eq!(
        o.failed
            .work
            .iter()
            .filter(|item| item.status == WorkItemStatus::Failed)
            .count(),
        1
    );
    let owner_errors = o
        .errors_before_recovery
        .iter()
        .filter(|row| {
            row.get("message")
                .is_some_and(|s| s.contains("Owned AdvanceRun failed"))
        })
        .collect::<Vec<_>>();
    assert_eq!(owner_errors.len(), 1);
    assert_eq!(owner_errors[0].get("item_id"), Some(&failed.id));
    assert_eq!(
        owner_errors[0].get("error").map(String::as_str),
        failed.last_error.as_deref()
    );
    for row in &o.errors_before_recovery {
        if row
            .get("message")
            .is_some_and(|s| s.contains("Owned AdvanceRun failed"))
        {
            continue;
        }
        assert!(
            row.get("message")
                .is_some_and(|s| s.contains("DbWriter: write failed")),
            "unrelated error output: {row:?}"
        );
        assert_eq!(
            row.get("work_item_id_hash"),
            Some(&independent_trace_hash(&failed.id))
        );
        assert_eq!(row.get("work_item_attempt").map(String::as_str), Some("1"));
    }
    assert!(
        o.errors_after_recovery.is_empty(),
        "recovery emitted errors: {:?}",
        o.errors_after_recovery
    );
    assert_eq!(o.failed.run.status, RunStatus::Running);
    assert_eq!(o.failed.run.completed_at, None);
    let prior_ids = o
        .original_work
        .iter()
        .map(|item| (&item.id, &item.payload_json))
        .collect::<Vec<_>>();
    for (id, payload) in prior_ids {
        let after = o.recovered.work.iter().find(|item| &item.id == id).unwrap();
        assert_eq!(&after.payload_json, payload);
    }
    let retry = o
        .before_recovery
        .work
        .iter()
        .filter(|item| !o.original_work.iter().any(|old| old.id == item.id))
        .collect::<Vec<_>>();
    assert_eq!(retry.len(), 1);
    let retry = retry[0];
    assert_eq!(
        uuid::Uuid::parse_str(&retry.id).unwrap().get_version_num(),
        4
    );
    assert_eq!(retry.kind, WorkItemKind::AdvanceRun);
    assert_eq!(retry.status, WorkItemStatus::Pending);
    assert_eq!(retry.attempt_count, 0);
    let payload: serde_json::Value = serde_json::from_str(&retry.payload_json).unwrap();
    assert_eq!(
        payload,
        serde_json::json!({"schema_version":"advance_run_payload.v1","run_id":o.recovered.run.id.to_string(),"enqueue_reason":"retry_run","request_id":o.recovery_request})
    );
    let retried = o
        .recovered
        .work
        .iter()
        .find(|item| item.id == retry.id)
        .unwrap();
    assert_eq!(retried.status, WorkItemStatus::Completed);
    assert_eq!(retried.attempt_count, 1);
    let original_failed = o
        .recovered
        .work
        .iter()
        .find(|item| item.id == failed.id)
        .unwrap();
    assert_eq!(original_failed.status, WorkItemStatus::Failed);
    assert_eq!(original_failed.attempt_count, failed.attempt_count);
    assert_eq!(original_failed.last_error, failed.last_error);
    assert!(o
        .recovered
        .work
        .iter()
        .all(|item| item.id == failed.id || item.status == WorkItemStatus::Completed));
    assert_eq!(o.recovered.run.status, RunStatus::Completed);
    assert_eq!(o.recovered.run.current_state.as_deref(), Some("done"));
    assert!(o.recovered.run.completed_at.is_some());
    let projection: serde_json::Value =
        serde_json::from_str(&o.recovered_projection.unwrap()).unwrap();
    assert_eq!(projection["status"], "completed");
    assert_eq!(projection["current_state"], "done");
    let done = o
        .recovered
        .stages
        .iter()
        .filter(|stage| stage.stage_id == "done")
        .collect::<Vec<_>>();
    assert_eq!(done.len(), 1);
    assert_eq!(done[0].status, StageStatus::Completed);
    assert_eq!(
        done[0].settlement_kind,
        Some(StageSettlementKind::Completed)
    );
    assert_eq!(done[0].iteration, 1);
    assert_eq!(done[0].attempt_number, 1);
    assert!(done[0].completed_at.is_some());

    // These are the final intended RED oracles. All cause/cleanup/recovery
    // checks above must succeed first; an arbitrary processing Err is not RED.
    match o.fault {
        AtomicAdvanceFault::Transition => {
            assert_eq!(o.failed.run.current_state.as_deref(), Some("gate"));
            assert_eq!(
                o.after_advance.cursor, o.before_advance.cursor,
                "advance_atomic_transition_rollback_left_partial_cursor"
            );
        }
        AtomicAdvanceFault::BareEnd => {
            assert_eq!(o.failed.run.current_state.as_deref(), Some("done"));
            assert_eq!(
                o.after_advance.terminal_invalidations,
                o.before_advance.terminal_invalidations
            );
            assert_eq!(
                o.after_advance.terminal_watermark,
                o.before_advance.terminal_watermark
            );
            assert_eq!(
                o.after_advance.stages, o.before_advance.stages,
                "advance_atomic_empty_end_rollback_left_partial_stage"
            );
        }
    }
}

async fn run_atomic_advance_fault(fault: AtomicAdvanceFault) {
    let _serial = test_serial().lock().await;
    let fixture = Fixture::new().await;
    let executor = atomic_advance_executor(&fixture);
    let observation = observe_atomic_advance(&fixture, &executor, fault).await;
    let owners_drained = executor.shutdown_advances(Duration::from_secs(5)).await;
    fixture.close().await;
    assert!(
        owners_drained,
        "actual Advance owners did not drain before cleanup"
    );
    assert_atomic_advance_observation(
        observation.expect("atomic fault fixture/real queue recovery failed"),
    );
}

#[tokio::test(flavor = "current_thread")]
async fn advance_atomic_transition_cursor_rolls_back_with_current_state() {
    run_atomic_advance_fault(AtomicAdvanceFault::Transition).await;
}

#[tokio::test(flavor = "current_thread")]
async fn advance_atomic_bare_end_stage_rolls_back_with_run_completion() {
    run_atomic_advance_fault(AtomicAdvanceFault::BareEnd).await;
}

#[tokio::test(flavor = "current_thread")]
async fn advance_retry_run_public_typed_payload_is_claimed_and_completed() {
    use domain::retry_authority::{
        AdvanceRunPayloadError, AdvanceRunPayloadV1, AdvanceRunTargetMode,
    };

    let _serial = test_serial().lock().await;
    let fixture = Fixture::new().await;
    let executor = atomic_advance_executor(&fixture);
    let observed: Result<_> = async {
        let approval_id = fixture.request_approval().await?;
        let approved = fixture
            .handler
            .handle(
                Command::ApproveStage(ApproveStageCmd {
                    run_id: fixture.run_id,
                    stage_id: "gate".into(),
                    comment: None,
                }),
                CallerContext::test_fixture(),
            )
            .await?;
        anyhow::ensure!(
            matches!(approved.result, CommandResult::StageApproved { approval_id: actual } if actual == approval_id),
            "real gate was not approved"
        );
        let original = durable(&fixture).await?;
        anyhow::ensure!(
            original.run.status == RunStatus::Running && original.work.len() == 1,
            "expected the actual approval AdvanceRun before retry"
        );
        let request_id = uuid::Uuid::new_v4().to_string();
        let retried = fixture
            .handler
            .handle(
                Command::RetryRun(RetryRunCmd {
                    run_id: fixture.run_id,
                    request_id: request_id.clone(),
                }),
                CallerContext::test_fixture(),
            )
            .await?;
        anyhow::ensure!(
            matches!(retried.result, CommandResult::RunRetried { run_id, idempotency_request_id, .. }
                if run_id == fixture.run_id && idempotency_request_id == request_id),
            "public RetryRun did not acknowledge the actual request"
        );
        let queued = durable(&fixture).await?;
        let added = queued
            .work
            .iter()
            .filter(|item| !original.work.iter().any(|old| old.id == item.id))
            .collect::<Vec<_>>();
        anyhow::ensure!(added.len() == 1, "RetryRun did not publish exactly one new item");
        let parsed = AdvanceRunPayloadV1::parse_json(&added[0].payload_json);
        let mut processed = Vec::new();
        // The real approval, RetryRun and natural followup are the only three
        // possible items. A fourth claim observes quiescence without a sleep.
        for _ in 0..4 {
            let next = executor.process_next_item().await?;
            processed.push(next);
            if !next {
                break;
            }
        }
        let finished = durable(&fixture).await?;
        let projection: Option<String> =
            sqlx::query_scalar("SELECT run_state_json FROM run_state_projections WHERE run_id=$1")
                .bind(fixture.run_id.to_string())
                .fetch_optional(&fixture.pool)
                .await?;
        Ok((original, queued, parsed, request_id, processed, finished, projection))
    }
    .await;
    let owners_drained = executor.shutdown_advances(Duration::from_secs(5)).await;
    fixture.close().await;
    assert!(
        owners_drained,
        "actual Advance owners did not drain before cleanup"
    );
    let (original, queued, parsed, request_id, processed, finished, projection) =
        observed.expect("public RetryRun fixture/actual queue execution failed");
    let retry = queued
        .work
        .iter()
        .find(|item| !original.work.iter().any(|old| old.id == item.id))
        .unwrap();
    assert_eq!(
        uuid::Uuid::parse_str(&retry.id).unwrap().get_version_num(),
        4
    );
    assert_eq!(retry.kind, WorkItemKind::AdvanceRun);
    assert_eq!(retry.run_id, Some(finished.run.id));
    assert_eq!(retry.stage_id, None);
    assert_eq!(retry.status, WorkItemStatus::Pending);
    assert_eq!(retry.attempt_count, 0);
    assert_eq!(retry.last_error, None);
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&retry.payload_json).unwrap(),
        serde_json::json!({"schema_version":"advance_run_payload.v1",
            "run_id":finished.run.id.to_string(),"enqueue_reason":"retry_run",
            "request_id":request_id})
    );
    assert_eq!(
        processed.last(),
        Some(&false),
        "actual queue did not become idle"
    );
    assert!(processed.iter().filter(|value| **value).count() >= 2);
    assert_eq!(finished.work.len(), 3);
    let actual = finished
        .work
        .iter()
        .find(|item| item.id == retry.id)
        .unwrap();
    assert_eq!(actual.payload_json, retry.payload_json);
    for old in &original.work {
        let current = finished.work.iter().find(|item| item.id == old.id).unwrap();
        assert_eq!(current.payload_json, old.payload_json);
        assert_eq!(current.status, WorkItemStatus::Completed);
        assert_eq!(current.attempt_count, 1);
    }
    assert!(finished.work.iter().all(|item| {
        item.id == retry.id || (item.status == WorkItemStatus::Completed && item.attempt_count == 1)
    }));
    assert_eq!(finished.run.status, RunStatus::Completed);
    assert_eq!(finished.run.current_state.as_deref(), Some("done"));
    assert!(finished.run.completed_at.is_some());
    let projection: serde_json::Value = serde_json::from_str(&projection.unwrap()).unwrap();
    assert_eq!(projection["status"], "completed");
    assert_eq!(projection["current_state"], "done");
    let done = finished
        .stages
        .iter()
        .filter(|stage| stage.stage_id == "done")
        .collect::<Vec<_>>();
    assert_eq!(done.len(), 1);
    assert_eq!(done[0].status, StageStatus::Completed);
    assert_eq!(
        done[0].settlement_kind,
        Some(StageSettlementKind::Completed)
    );
    let parsed_ok = match &parsed {
        Ok(payload) => {
            assert_eq!(payload.run_id, finished.run.id);
            assert_eq!(payload.target_mode(), AdvanceRunTargetMode::LegacyRunScoped);
            assert_eq!(
                payload
                    .enqueue_reason
                    .as_ref()
                    .map(ToString::to_string)
                    .as_deref(),
                Some("retry_run")
            );
            true
        }
        Err(error) => {
            assert_eq!(error, &AdvanceRunPayloadError::InvalidEnqueueReason);
            assert_eq!(actual.status, WorkItemStatus::Failed);
            assert_eq!(actual.attempt_count, 0);
            assert_eq!(
                actual.last_error.as_deref(),
                Some("advance_run_payload_invalid_enqueue_reason")
            );
            false
        }
    };
    assert!(
        parsed_ok
            && actual.status == WorkItemStatus::Completed
            && actual.attempt_count == 1
            && actual.last_error.is_none(),
        "public_retry_run_typed_payload_was_quarantined: parsed={parsed:?}, actual={actual:?}"
    );
}
