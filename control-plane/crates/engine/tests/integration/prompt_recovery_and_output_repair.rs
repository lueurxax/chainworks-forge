// boundary-no-op: waveah-ah2 test-only consolidation; APIs and boundaries unchanged
async fn pr_set_host_evidence_hidden (pool : &sqlx::PgPool, hidden : bool) { let sql = if hidden {
"ALTER TABLE host_interruption_affected_executions RENAME TO fixture_host_evidence" } else {
"ALTER TABLE fixture_host_evidence RENAME TO host_interruption_affected_executions" } ; pg_test_support::execute !(pool, sql); } async fn pr_generation_status
(pool : &sqlx::PgPool, generation_id : &str) -> domain::session::SessionGenerationStatus { sessions::find_generation_by_id (pool, generation_id).await.unwrap
().unwrap ().status } async fn pr_make_item_due_now (pool : &sqlx::PgPool, item_id : &str) { sqlx::query (
"UPDATE work_items SET scheduled_at = $1 WHERE id = $2").bind ((Utc::now () - chrono::Duration::seconds (2)).to_rfc3339 ()).bind (item_id).execute (pool).
await.unwrap (); } async fn pr_wait_notify < T : std::fmt::Debug > (notify : &tokio::sync::Notify, task : &mut tokio::task::JoinHandle < T >, msg : &str) {
tokio::time::timeout (std::time::Duration::from_secs (10), async { tokio::select ! { _ = notify.notified () => { } , outcome = task => panic !(
"{msg}: {outcome:?}"), } } ).await.expect (msg); }
#[derive (Default)] struct ActivePromptCloseOnceAdapter { attempts : AtomicUsize, } #[async_trait::
async_trait] impl acp::adapters::AcpAdapter for ActivePromptCloseOnceAdapter { fn provider_name (&self) -> &str { "active_prompt_close_once" } async
fn execute (&self, req : acp::ExecutionRequest) -> anyhow::Result < acp::ExecutionResult > { if self.attempts.fetch_add (1, Ordering::SeqCst) == 0 { anyhow::
bail !("ACP session closed during active prompt"); } Ok (acp::ExecutionResult { discovered_artifacts : vec ![acp::DiscoveredArtifact { name :
"prompt_recovery_report".into (), content : br#"{"summary":"fresh retry completed"}"#.to_vec (), source_path : None, source_kind : acp::
DiscoveredArtifactSourceKind::ProviderEnvelope, } ], transcript_text : Some ("recovered".into ()), session_generation_id : req.session_generation_id.clone (), .. acp::ExecutionResult::new (req.agent_execution_id.expect (
"test request should carry agent execution id"), AgentStatus::Completed, ) } ) } } #[tokio::test] async
fn test_invoke_agent_active_prompt_close_auto_requeues_with_fresh_attempt () { assert_ordinary_active_prompt_recovery (false).await; } #[tokio::test] async
fn test_active_prompt_close_at_limit_does_not_trust_host_retry_marker () { assert_ordinary_active_prompt_recovery (true).await; } async
fn assert_ordinary_active_prompt_recovery (at_limit_with_untrusted_marker : bool) { let pool = test_pool ().await; let workspace_root = tempfile::tempdir ().
unwrap (); let workspace_root = workspace_root.path ().display ().to_string (); let (run_id, stage_exec_id, _) = seed_api_invocation (&pool, &workspace_root, ("active_prompt_recovery_stage", "recovery-agent"), Some ((
"prompt_recovery_report", "prompt_recovery_report_v1", & ["summary"])), serde_json::json !({ "provider" : "active_prompt_close_once", "prompt" :
"recover after active prompt close", "session_reuse_scope" : "same_agent_family_within_run", "session_family_id" : "recovery-family" } ), ).await; let (events, work_queue, orchestrator) = runtime_parts (&pool); let acp = Arc::new (acp::
AcpRuntimeManager::new_with_adapters (vec ![Arc::new (ActivePromptCloseOnceAdapter::default ())])); let executor = BackgroundExecutor::new (pool.clone (),
work_queue.clone (), orchestrator, acp, events); sqlx::query ("UPDATE work_items SET scheduled_at = $1, attempt_count = $2 WHERE run_id = $3").bind ((Utc::now () - chrono::Duration::seconds (2)).to_rfc3339 (
)).bind (if at_limit_with_untrusted_marker { 2 } else { 0 } ).bind (run_id.to_string ()).execute (&pool).await.unwrap (); if at_limit_with_untrusted_marker {
sqlx::query ("UPDATE work_items SET payload_json = jsonb_set(payload_json::jsonb, '{host_interruption_retry}', $1::jsonb)::text WHERE run_id = $2").bind (
serde_json::json !({ "stage_execution_id" : stage_exec_id, "scheduled_at" : Utc::now () } ).to_string ()).bind (run_id.to_string ()).execute (&pool).await.
unwrap (); assert !(executor.process_next_item ().await.is_err ()); let items = work_items::list_by_run (&pool, run_id).await.unwrap (); assert_eq !((items.
iter ().find (| i | i.kind == WorkItemKind::InvokeAgent).unwrap ().status.clone (), items.iter ().filter (| i | i.id.starts_with ("advance-after-invoke:")).
count ()), (WorkItemStatus::Failed, 1)); return; } assert !(executor.process_next_item ().await.unwrap ()); let items = work_items::list_by_run (&pool, run_id
).await.unwrap (); let invoke = items.iter ().find (| item | item.kind == WorkItemKind::InvokeAgent).expect (
"InvokeAgent work item should exist after first attempt"); assert_eq !(invoke.status, WorkItemStatus::Pending); let requeued_payload : serde_json::Value =
serde_json::from_str (&invoke.payload_json).unwrap (); assert !(requeued_payload.get ("p058_claimed").is_none (),
"auto recovery must clear the failed preclaim so retry gets a new agent execution"); assert_eq !(requeued_payload.pointer (
"/acp_active_prompt_recovery/reason").and_then (| v | v.as_str ()), Some ("active_prompt_transport_closed")); let executions_after_first = agent_executions::
find_by_stage (&pool, stage_exec_id).await.unwrap (); assert_eq !((executions_after_first.len (), executions_after_first [0].status.clone ()), (1, AgentStatus
::Failed)); pr_make_item_due_now (&pool, &invoke.id).await; assert !(executor.process_next_item ().await.unwrap ()); let executions_after_second =
agent_executions::find_by_stage (&pool, stage_exec_id).await.unwrap (); assert_eq !(executions_after_second.len (), 2); assert !(executions_after_second.iter
().any (| e | e.status == AgentStatus::Completed), "second attempt should complete after automatic requeue"); let items = work_items::list_by_run (&pool,
run_id).await.unwrap (); assert_eq !(items.iter ().find (| item | item.kind == WorkItemKind::InvokeAgent).expect (
"InvokeAgent work item should exist after recovery").status, WorkItemStatus::Completed); } #[derive (Default)] struct HostInterruptedPromptAdapter {
complete_old_prompt : bool, started : tokio::sync::Notify, return_closed : tokio::sync::Notify, retry_started : tokio::sync::Notify, finish_retry : tokio::
sync::Notify, requests : std::sync::Mutex < Vec < acp::ExecutionRequest >>, } #[async_trait::async_trait] impl acp::adapters::AcpAdapter for
HostInterruptedPromptAdapter { fn provider_name (&self) -> &str { "claude" } async fn execute (&self, req : acp::ExecutionRequest) -> anyhow::Result < acp::
ExecutionResult > { let attempt = { let mut requests = self.requests.lock ().unwrap (); requests.push (req.clone ()); requests.len () } ; if attempt == 1 {
self.started.notify_one (); self.return_closed.notified ().await; if !self.complete_old_prompt { anyhow::bail !("ACP session closed during active prompt"); }
} else { self.retry_started.notify_one (); self.finish_retry.notified ().await; } let mut result = ActivePromptCloseOnceAdapter { attempts : AtomicUsize::new
(1) } .execute (req).await?; if self.complete_old_prompt { result.discovered_artifacts [0].content =
br#"{"implementation_complete":true,"verification_green":true,"remaining_code_tasks":[],"handoff_tasks":[],"known_risks":[],"tests_run":["fixture"],"docs_impacted":[]}"#
.to_vec (); } Ok (result) } } #[derive (Default)] struct HostInterruptedPromptCleanup { closed_generations : std::sync::Mutex < Vec < String >>, fail : bool,
close_before_settlement : bool, close_requested : tokio::sync::Notify, finish_cleanup : tokio::sync::Notify, } #[async_trait::async_trait] impl engine::
host_interruption::HostInterruptionRuntimeCleanup for HostInterruptedPromptCleanup { async fn close_session_generation (&self, generation_id : &str) -> anyhow
::Result < () > { self.closed_generations.lock ().unwrap ().push (generation_id.to_owned ()); if self.close_before_settlement { self.close_requested.
notify_one (); self.finish_cleanup.notified ().await; } if self.fail { anyhow::bail !("fixture session cleanup failed"); } Ok (()) } } #[tokio::test] async
fn host_interruption_prompt_race_and_settlement_matrix () { for (progress, attempts, fail_diag, close_before, complete_old) in [(HostRetryProgress::Pending, 0
, false, false, false), (HostRetryProgress::Running, 0, false, false, false), (HostRetryProgress::Pending, 2, false, false, false), (HostRetryProgress::
Completed, 0, false, false, false), (HostRetryProgress::Running, 0, true, false, false), (HostRetryProgress::CleanupFailed, 0, false, false, false), (
HostRetryProgress::CleanupFailed, 2, false, false, false), (HostRetryProgress::CleanupFailed, 0, true, false, false), (HostRetryProgress::Pending, 0, false,
true, false), (HostRetryProgress::Pending, 2, false, true, false), (HostRetryProgress::CleanupFailed, 0, false, true, false), (HostRetryProgress::
CleanupFailed, 2, false, true, false), (HostRetryProgress::Pending, 2, true, true, false), (HostRetryProgress::InterruptedCleanup, 0, false, true, false), (
HostRetryProgress::InterruptedCleanupReplay, 0, false, true, false), (HostRetryProgress::Pending, 0, false, true, true), (HostRetryProgress::CleanupFailed, 0,
false, true, true), ] { assert_host_interruption_prompt_result (progress, attempts, fail_diag, close_before, complete_old).await; } } #[tokio::test] async
fn p082_non_host_cancel_at_provider_result_gate_refuses_the_late_answer () { assert_host_interruption_prompt_result (HostRetryProgress::
NonHostCancelledAtResultGate, 0, false, false, true).await; } #[derive (Clone, Copy, PartialEq)] enum HostRetryProgress { Pending, Running, Completed,
CleanupFailed, InterruptedCleanup, InterruptedCleanupReplay, NonHostCancelledAtResultGate, } async fn pr_settle_old_prompt (pool : &sqlx::PgPool,
fail_diagnostic_read : bool, old_outcome : &mut Option < anyhow::Result < bool >>, adapter : &HostInterruptedPromptAdapter, processing : &mut Option < tokio::
task::JoinHandle < anyhow::Result < bool >> >, expect_msg : &str, ) -> anyhow::Result < bool > { if fail_diagnostic_read { pr_set_host_evidence_hidden (pool,
true).await; } let outcome = if let Some (outcome) = old_outcome.take () { outcome } else { adapter.return_closed.notify_one (); tokio::time::timeout (std::
time::Duration::from_secs (10), processing.take ().unwrap ()).await.expect (expect_msg).unwrap () } ; if fail_diagnostic_read { pr_set_host_evidence_hidden (
pool, false).await; } outcome } async fn assert_host_interruption_prompt_result (progress : HostRetryProgress, initial_attempt_count : i64,
fail_diagnostic_read : bool, close_before_settlement : bool, complete_old_prompt : bool, ) {
    let workspace = tempfile::tempdir().unwrap();
    let pool = if progress == HostRetryProgress::NonHostCancelledAtResultGate { file_backed_test_pool(&workspace.path().join("result-gate.sqlite")).await } else { test_pool().await };
    Box::pin(check_host_interruption_prompt_result(pool.clone(), &workspace, progress, initial_attempt_count, fail_diagnostic_read, close_before_settlement, complete_old_prompt)).await;
    // The matrix runs many cases in one test, and each must give its connections back.
    pool.close().await;
}

async fn check_host_interruption_prompt_result (pool : sqlx::PgPool, workspace : &tempfile::TempDir, progress : HostRetryProgress, initial_attempt_count : i64,
fail_diagnostic_read : bool, close_before_settlement : bool, complete_old_prompt : bool, ) { use engine::host_interruption::{ HostInterruptionEvent,
HostInterruptionKind, HostInterruptionService } ; let root =
workspace.path ().display ().to_string (); let output : ApiOutput < '_ > = if complete_old_prompt { ("prompt_recovery_report", "implementation_self_assessment_v2", & ["implementation_complete",
"verification_green", "remaining_code_tasks", "handoff_tasks", "known_risks", "tests_run", "docs_impacted"]) } else { ("prompt_recovery_report",
"prompt_recovery_report_v1", & ["summary"]) } ; let (run_id, stage_execution_id, queued_item_id) = seed_api_invocation (&pool, &root, (
"host_interruption_prompt_race", "host-interrupted-agent"), Some (output), serde_json::json !({ "prompt" : "continue after wake", "session_reuse_scope" :
"same_agent_family_within_run", "session_family_id" : "host-interrupted-agent" } ), ).await; if initial_attempt_count != 0 { sqlx::query (
"UPDATE work_items SET attempt_count = $1 WHERE id = $2").bind (initial_attempt_count).bind (&queued_item_id).execute (&pool).await.unwrap (); } let adapter = Arc::new (HostInterruptedPromptAdapter { complete_old_prompt, .. Default::default () } ); let acp = Arc::new (acp::
AcpRuntimeManager::new_with_adapters (vec ![adapter.clone ()])); let (events, work_queue, orchestrator) = runtime_parts (&pool); let executor = Arc::new (if
progress == HostRetryProgress::NonHostCancelledAtResultGate { engine::executor::BackgroundExecutor::new_with_steward_runtime_inputs (pool.clone (), work_queue
.clone (), orchestrator, acp, events, Arc::new (steward_test_runtime_inputs ()), ) } else { engine::executor::BackgroundExecutor::new (pool.clone (),
work_queue.clone (), orchestrator, acp, events) } ); let old_executor = executor.clone (); let mut processing = tokio::spawn (async move {
old_executor.process_next_item ().await } ); pr_wait_notify (&adapter.started, &mut processing, "fixture prompt must start before host interruption").await;
let execution = agent_executions::find_by_stage (&pool, stage_execution_id).await.unwrap ().into_iter ().next ().unwrap (); let old_generation = execution.
session_generation_id.as_ref ().unwrap (); let running = work_items::list_by_run (&pool, run_id).await.unwrap (); let claimed : serde_json::Value = serde_json
::from_str (&running [0].payload_json).unwrap (); let claim_key = serde_json::from_value (claimed ["p058_claimed"] ["artifact_claim_key"].clone ()).unwrap ();
if progress == HostRetryProgress::NonHostCancelledAtResultGate {
    // The turn is still running when its execution and source claim are cancelled; the answer comes after that.
    let mut cancellation_tx = db::writer::begin_repository_transaction(&pool, "fixture.cancel_at_result_gate").await.unwrap();
    agent_executions::update_completed_tx(&mut cancellation_tx, execution.id, AgentStatus::Cancelled, Utc::now()).await.unwrap();
    artifact_contracts::close_source_generation_claim_tx(&mut cancellation_tx, &claim_key).await.unwrap();
    cancellation_tx.commit().await.unwrap();
    adapter.return_closed.notify_one();
    assert!(tokio::time::timeout(std::time::Duration::from_secs(10), processing).await.unwrap().unwrap().unwrap());
    let facts = agent_execution_runtime_facts::find_by_execution_id(&pool, execution.id).await.unwrap();
    assert!(!facts.is_some_and(|facts| facts.valid_required_outputs), "a cancelled turn has no valid outputs");
    let active_contracts = pg_test_support::scalar!(i64; &pool, "SELECT COUNT(*) FROM active_artifact_contracts WHERE run_id = $1", run_id.to_string());
    assert_eq!((stored_agent_execution(&pool, execution.id).await.status, active_contracts,
            db::repos::workflow_outputs::current_generation(&pool, run_id).await.unwrap(), artifacts::list_by_run(&pool, run_id).await.unwrap().len()),
        (AgentStatus::Cancelled, 0, 0, 0), "an answer after the cancellation must not be accepted");
    let items = work_items::list_by_run(&pool, run_id).await.unwrap();
    assert_eq!(items.len(), 1, "a discarded answer starts no further work: {items:?}");
    assert_ne!(items[0].status, WorkItemStatus::Completed);
    return;
}
let mut processing = Some (processing); let mut old_outcome = None; let cleanup = Arc::new (HostInterruptedPromptCleanup { fail : progress ==
HostRetryProgress::CleanupFailed, close_before_settlement, .. Default::default () } ); let service = HostInterruptionService::
with_capacity_config_and_runtime_cleanup (pool.clone (), work_queue, domain::provider::InvokeAgentCapacityConfig::default (), cleanup.clone (), ); let event =
HostInterruptionEvent { kind : HostInterruptionKind::SystemSleep, started_at : execution.started_at, ended_at : Some (Utc::now ()), monotonic_gap_ms : None,
wall_clock_gap_ms : Some (70_120), details_json : Some (r#"{"source":"deterministic_prompt_close_fixture"}"#.into ()), } ; let summary = if
close_before_settlement { let mut recovering = tokio::spawn (async move { service.record_and_requeue (event).await } ); pr_wait_notify (&cleanup.
close_requested, &mut recovering, "host recovery ended before close request").await; old_outcome = Some (pr_settle_old_prompt (&pool, fail_diagnostic_read, &
mut old_outcome, &adapter, &mut processing, "old finalizer must finish while host cleanup is paused", ).await); let (before_settlement, before_execution) = (
stored_work_item (&pool, &running [0].id).await, stored_agent_execution (&pool, execution.id).await); let epochs = scheduler::
list_host_interruption_epochs_by_run (&pool, &run_id.to_string ()).await.unwrap (); assert_eq !((epochs.len (), epochs [0].affected_executions [0].
settlement_status.as_str (), epochs [0].affected_executions [0].retry_enqueued_at.is_none ()), (1, "cleanup_pending", true)); if complete_old_prompt { let
active_generations : i64 = pg_test_support::scalar !(&pool,
"SELECT COUNT(*) FROM active_artifact_contracts a JOIN artifact_contract_generations g ON g.generation_id = a.generation_id WHERE g.source_agent_execution_id = $1"
, execution.id.to_string (), ); let source_claim = artifact_contracts::load_source_generation_claim (&pool, &claim_key).await.unwrap ().unwrap (); let
current_stage = stored_stage (&pool, stage_execution_id).await; let items = work_items::list_by_run (&pool, run_id).await.unwrap (); assert_eq !((
active_generations, source_claim.claim_state, before_execution.status.clone (), current_stage.status, items.len ()), (0, ArtifactSourceClaimState::Active,
AgentStatus::Running, StageStatus::Running, 1), "host pre-close fence must reject the entire late successful settlement"); assert !(source_claim.closed_at.
is_none () && before_execution.completed_at.is_none ()); assert_eq !(sqlx::query_scalar::< _, i64 > ("SELECT COUNT(*) FROM artifacts WHERE run_id = $1").bind
(run_id.to_string ()).fetch_one (&pool).await.unwrap (), 0, "old provider output must not be imported while cleanup is pending"); } if matches !(progress,
HostRetryProgress::InterruptedCleanup | HostRetryProgress::InterruptedCleanupReplay) { recovering.abort (); assert !(recovering.await.unwrap_err ().
is_cancelled ()); assert !(old_outcome.take ().unwrap ().unwrap ()); if progress == HostRetryProgress::InterruptedCleanupReplay { let journal_id = uuid::Uuid
::new_v4 ().to_string (); let repair_id = format !("p082-requeue:{journal_id}:{}:1", running [0].id); sqlx::query (
"INSERT INTO command_journal (id, command_type, payload_json, result_status, run_id, created_at, completed_at) VALUES ($1, 'retry_stage', '{}', 'completed', $2, $3, $3)"
).bind (&journal_id).bind (run_id.to_string ()).bind (Utc::now ().to_rfc3339 ()).execute (&pool).await.unwrap (); db::repos::startup_repairs::record (&pool, &
repair_id, &run_id.to_string (), "p082_requeue_once", Utc::now (), Some ("{}")).await.unwrap (); let mut payload : serde_json::Value = serde_json::from_str (&
running [0].payload_json).unwrap (); payload ["source_command_journal_id"] = serde_json::json !(journal_id); payload ["p061_startup_recovery"] = serde_json::
json !({ "startup_repair_id" : repair_id, "source_work_item_id" : running [0].id, "requeue_generation" : 1, } ); sqlx::query (
"UPDATE work_items SET payload_json = $1 WHERE id = $2").bind (payload.to_string ()).bind (&running [0].id).execute (&pool).await.unwrap (); }
test_recovery_service (&pool, 16).run_startup_repair ().await.unwrap (); let recovered = stored_work_item (&pool, &running [0].id).await; assert_eq !(
recovered.status, WorkItemStatus::Pending); assert !(serde_json::from_str::< serde_json::Value > (&recovered.payload_json).unwrap ().get ("p058_claimed").
is_none ()); assert_eq !(pr_generation_status (&pool, old_generation).await, domain::session::SessionGenerationStatus::Invalidated,
"startup recovery must not reuse a generation left behind a cleanup fence"); let epochs = scheduler::list_host_interruption_epochs_by_run (&pool, &run_id.
to_string ()).await.unwrap (); assert_eq !((epochs [0].affected_executions [0].settlement_status.as_str (), epochs [0].affected_executions [0].cleanup_status.
as_str ()), ("retry_recovered_on_startup", "unknown_after_restart")); pr_make_item_due_now (&pool, &recovered.id).await; adapter.finish_retry.notify_one ();
assert !(executor.process_next_item ().await.unwrap ()); assert_eq !(stored_work_item (&pool, &recovered.id).await.status, WorkItemStatus::Completed); let
requests = adapter.requests.lock ().unwrap (); assert_eq !(requests.len (), 2); assert_ne !(requests [0].session_generation_id, requests [1].
session_generation_id); assert !(!requests [1].reuse_existing_session); return; } cleanup.finish_cleanup.notify_one (); let summary = recovering.await.unwrap
().unwrap (); assert_eq !(summary.affected_executions, 1, "host ownership must precede its close signal"); assert_eq !((before_settlement.status,
before_settlement.payload_json.as_str ()), (WorkItemStatus::Running, running [0].payload_json.as_str ())); assert_eq !(before_execution.status, AgentStatus::
Running, "pending cleanup must retain its active capacity slot"); summary } else { service.record_and_requeue (event).await.unwrap () } ; if progress ==
HostRetryProgress::CleanupFailed { assert_eq !((summary.runtime_cleanup_failed, summary.retries_deferred_cleanup_failed, summary.retries_enqueued), (1, 1, 0))
; let held = stored_work_item (&pool, &running [0].id).await; assert_eq !(held.status, WorkItemStatus::Running); let outcome = pr_settle_old_prompt (&pool,
fail_diagnostic_read, &mut old_outcome, &adapter, &mut processing, "old invocation must settle").await; if fail_diagnostic_read { assert !(format !("{:#}",
outcome.unwrap_err ()).contains ("host_interruption_affected_executions")); } else { assert !(outcome.unwrap ()); } let capacity = domain::provider::InvokeAgentCapacityConfig::
default (); work_items::complete_attempt_with_capacity (&pool, &held.id, Some (execution.id), &capacity).await.unwrap (); work_items::
fail_attempt_with_capacity (&pool, &held.id, "late error", Some (execution.id), &capacity).await.unwrap (); assert !(!work_items::
requeue_attempt_after_transient_persistence_contention (&pool, &held.id, Utc::now (), "database is locked", Some (execution.id)).await.unwrap ()); let after =
work_items::list_by_run (&pool, run_id).await.unwrap (); assert_eq !(after.len (), 1, "cleanup hold must not enqueue failure advance"); assert_eq !(after [0].
status, held.status, "late completion must preserve cleanup hold"); assert_eq !((after [0].payload_json.as_str (), after [0].scheduled_at, after [0].
attempt_count, after [0].last_error.as_deref ()), (held.payload_json.as_str (), held.scheduled_at, held.attempt_count, held.last_error.as_deref ()));
assert_eq !((stored_agent_execution (&pool, execution.id).await.status, stored_stage (&pool, stage_execution_id).await.status, artifact_contracts::
load_source_generation_claim (&pool, &claim_key).await.unwrap ().unwrap ().claim_state, pr_generation_status (&pool, old_generation).await, ), (AgentStatus::
Cancelled, StageStatus::Running, ArtifactSourceClaimState::Active, domain::session::SessionGenerationStatus::Active)); let epochs = scheduler::
list_host_interruption_epochs_by_run (&pool, &run_id.to_string ()).await.unwrap (); assert_eq !(epochs.len (), 1); let ev = &epochs [0].affected_executions [0
]; assert_eq !((ev.cleanup_status.as_str (), ev.settlement_status.as_str (), ev.quota_budget_effect.as_str (), ev.retry_enqueued_at.is_none (), adapter.
requests.lock ().unwrap ().len ()), ("failed", "retry_deferred_cleanup_failed", "not_consumed", true, 1)); return; } assert_eq !((summary.
runtime_cleanup_succeeded, summary.retries_enqueued), (1, 1)); assert_eq !(cleanup.closed_generations.lock ().unwrap ().as_slice (), [old_generation.clone ()]
); let pending = work_items::list_by_run (&pool, run_id).await.unwrap (); assert_eq !(pending.len (), 1); let pending = &pending [0]; assert_eq !(pending.
status, WorkItemStatus::Pending); let pending_payload : serde_json::Value = serde_json::from_str (&pending.payload_json).unwrap (); assert !(pending_payload.
get ("p058_claimed").is_none ()); assert_eq !(pending_payload ["host_interruption_retry"] ["stage_execution_id"], stage_execution_id.to_string ()); assert_eq
!(pr_generation_status (&pool, old_generation).await, domain::session::SessionGenerationStatus::Invalidated,
"host recovery must retire the closed generation before its retry is eligible"); let mut retry_processing = if progress != HostRetryProgress::Pending {
pr_make_item_due_now (&pool, &pending.id).await; let retry_executor = executor.clone (); let mut task = tokio::spawn (async move { retry_executor.
process_next_item ().await } ); pr_wait_notify (&adapter.retry_started, &mut task, "retry prompt must start").await; Some (task) } else { None } ; if progress
== HostRetryProgress::Completed { adapter.finish_retry.notify_one (); assert !(tokio::time::timeout (std::time::Duration::from_secs (10), retry_processing.
take ().unwrap ()).await.unwrap ().unwrap ().unwrap ()); } let owned_retry = stored_work_item (&pool, &pending.id).await; let owned_item_count = work_items::
list_by_run (&pool, run_id).await.unwrap ().len (); let owned_stage_status = stored_stage (&pool, stage_execution_id).await.status; let outcome =
pr_settle_old_prompt (&pool, fail_diagnostic_read, &mut old_outcome, &adapter, &mut processing, "old invocation must settle").await; let after = work_items::
list_by_run (&pool, run_id).await.unwrap (); let retry = after.iter ().find (| item | item.id == pending.id).unwrap (); assert_eq !(retry.status, owned_retry.
status, "stale prompt must not change host retry ownership"); assert_eq !(after.len (), owned_item_count, "stale prompt must not enqueue failure advance work"
); assert_eq !((retry.payload_json.as_str (), retry.scheduled_at, retry.attempt_count, retry.last_error.is_none ()), (owned_retry.payload_json.as_str (),
owned_retry.scheduled_at, owned_retry.attempt_count, true)); if fail_diagnostic_read { assert !(format !("{:#}", outcome.unwrap_err ()).contains (
"host_interruption_affected_executions")); } else { assert !(outcome.unwrap ()); } assert_eq !((stored_agent_execution (&pool, execution.id).await.status, stored_stage (&pool,
stage_execution_id).await.status), (AgentStatus::Cancelled, owned_stage_status)); let claim = artifact_contracts::load_source_generation_claim (&pool, &
claim_key).await.unwrap ().unwrap (); assert_eq !((claim.superseding_work_item_id.as_deref (), claim.claim_state), (Some (pending.id.as_str ()), if progress
!= HostRetryProgress::Pending { ArtifactSourceClaimState::Superseded } else { ArtifactSourceClaimState::SupersededPendingRetry } )); let readback = scheduler
::list_host_interruption_epochs_by_run (&pool, &run_id.to_string ()).await.unwrap (); assert_eq !((readback.len (), readback [0].affected_executions [0].
quota_budget_effect.as_str (), readback [0].affected_executions [0].retry_enqueued_at), (1, "not_consumed", Some (pending.scheduled_at))); if let Some (task)
= retry_processing { adapter.finish_retry.notify_one (); assert !(tokio::time::timeout (std::time::Duration::from_secs (10), task).await.unwrap ().unwrap ().
unwrap ()); } else if progress == HostRetryProgress::Pending { pr_make_item_due_now (&pool, &pending.id).await; adapter.finish_retry.notify_one (); assert !(
tokio::time::timeout (std::time::Duration::from_secs (10), executor.process_next_item ()).await.unwrap ().unwrap ()); } let requests = adapter.requests.lock (
).unwrap (); assert_eq !(requests.len (), 2); assert_ne !(requests [1].session_generation_id, requests [0].session_generation_id); assert !(!requests [1].
reuse_existing_session && requests [1].provider_session_id.is_none ()); drop (requests); let final_items = work_items::list_by_run (&pool, run_id).await.
unwrap (); if complete_old_prompt { let active_sources : Vec < String > = sqlx::query_scalar (
"SELECT g.source_agent_execution_id FROM active_artifact_contracts a JOIN artifact_contract_generations g ON g.generation_id = a.generation_id WHERE a.run_id = $1"
, ).bind (run_id.to_string ()).fetch_all (&pool).await.unwrap (); assert_eq !(active_sources.len (), 1, "only the fresh retry output is active"); assert_ne !(
active_sources [0], execution.id.to_string ()); } assert_eq !((final_items.iter ().find (| i | i.id == pending.id).unwrap ().status.clone (), final_items.iter
().filter (| i | i.id.starts_with ("advance-after-invoke:")).count ()), (WorkItemStatus::Completed, 1)); }

#[tokio::test]
async fn legacy_queued_junie_startup_error_stays_terminal() {
    let pool = test_pool().await; let tmp = tempfile::tempdir().unwrap();
    let (run_id, stage_exec_id, item_id) = seed_api_invocation(&pool, &tmp.path().to_string_lossy(), ("implementation_active", "code_writer"),
        Some(("implementation_review_summary", "implementation_review_summary_v1", &["status", "open_blockers", "must_fix", "recommended_next_step"])),
        serde_json::json!({ "provider": "junie", "session_reuse_scope": "same_agent_family_within_run", "session_family_id": "code_writer" }),).await;
    let (_work_queue, executor) = executor_and_queue(&pool, Arc::new(acp::AcpRuntimeManager::new()));
    let error = process_due_item(&executor).await.expect_err("a queued junie invocation has no adapter");
    assert_eq!(error.to_string(), "No adapter registered for provider 'junie'");
    let executions = agent_executions::find_by_stage(&pool, stage_exec_id).await.unwrap();
    assert_eq!(executions.len(), 1);
    let facts = agent_execution_runtime_facts::find_by_execution_id(&pool, executions[0].id).await.unwrap().expect("the startup error is recorded");
    let items = work_items::list_by_run(&pool, run_id).await.unwrap(); let invoke = items.iter().find(|item| item.id == item_id).unwrap();
    let payload: serde_json::Value = serde_json::from_str(&invoke.payload_json).unwrap();
    assert_eq!(
        (executions[0].status.clone(), executions[0].provider.as_str(), executions[0].completed_at.is_some(), facts.failure_kind.is_some(), facts.valid_required_outputs,
            invoke.status.clone(), payload.get("acp_active_prompt_recovery").is_none(), items.iter().filter(|item| item.kind == WorkItemKind::InvokeAgent).count(),
            accepted_record(&pool, run_id, "implementation_review_summary").await),
        (AgentStatus::Failed, "junie", true, true, false, WorkItemStatus::Failed, true, 1, None));
}
