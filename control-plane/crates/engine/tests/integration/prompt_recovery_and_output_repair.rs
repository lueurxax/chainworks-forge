#[derive(Default)]
struct ActivePromptCloseOnceAdapter {
    attempts: AtomicUsize,
}

#[async_trait::async_trait]
impl acp::adapters::AcpAdapter for ActivePromptCloseOnceAdapter {
    fn provider_name(&self) -> &str {
        "active_prompt_close_once"
    }

    async fn execute(&self, req: acp::ExecutionRequest) -> anyhow::Result<acp::ExecutionResult> {
        let attempt = self.attempts.fetch_add(1, Ordering::SeqCst);
        if attempt == 0 {
            anyhow::bail!("ACP session closed during active prompt");
        }
        Ok(acp::ExecutionResult {
            discovered_artifacts: vec![acp::DiscoveredArtifact {
                name: "prompt_recovery_report".into(),
                content: br#"{"summary":"fresh retry completed"}"#.to_vec(),
                source_path: None,
                source_kind: acp::DiscoveredArtifactSourceKind::ProviderEnvelope,
            }],
            transcript_text: Some("recovered".into()),
            provider_session_id: Some("recovered-provider-session".into()),
            session_generation_id: req.session_generation_id.clone(),
            ..acp::ExecutionResult::new(
                req.agent_execution_id
                    .expect("test request should carry agent execution id"),
                AgentStatus::Completed,
            )
        })
    }
}

struct P088StaleImplementationActiveAdapter;

#[async_trait::async_trait]
impl acp::adapters::AcpAdapter for P088StaleImplementationActiveAdapter {
    fn provider_name(&self) -> &str {
        "p088_stale_implementation_active"
    }

    async fn execute(&self, req: acp::ExecutionRequest) -> anyhow::Result<acp::ExecutionResult> {
        let worktree_root = req
            .worktree_root
            .as_deref()
            .unwrap_or(req.workspace_root.as_str());
        let changed_path = std::path::Path::new(worktree_root)
            .join("control-plane/crates/engine/src/p088_probe.rs");
        if let Some(parent) = changed_path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(
            &changed_path,
            "pub fn p088_probe() -> &'static str { \"current-attempt-diff\" }\n",
        )?;

        let now = chrono::Utc::now().to_rfc3339();
        let receipt = acp::AcpRuntimeReceipt {
            schema_version: 1,
            transport_family: "acp".into(),
            provider: req.provider.clone(),
            model: req.model.clone(),
            provider_session_id: Some("p088-stale-active-session".into()),
            session_generation_id: req.session_generation_id.clone(),
            status: "failed".into(),
            failure_phase: Some("read_poll_elapsed_without_message".into()),
            jsonrpc_error_code: None,
            provider_error_message_redacted: None,
            started_at: now.clone(),
            completed_at: Some(now),
            xcode_shim_injected: false,
            requires_xcode_host_execution: false,
            handshake: acp::AcpRuntimeReceiptHandshake::default(),
            counters: acp::AcpRuntimeReceiptCounters {
                total_messages: 8,
                session_update_count: 5,
                permission_request_count: 1,
                permission_grant_sent_count: 1,
                permission_grant_failed_count: 0,
                agent_message_chunk_count: 0,
                agent_thought_chunk_count: 0,
                tool_call_count: 0,
                tool_call_update_count: 0,
                plan_update_count: 0,
                meaningful_progress_count: 4,
                unknown_notification_count: 0,
            },
            permission_roundtrips: Vec::new(),
            first_events: Vec::new(),
            last_events: vec![
                acp::AcpRuntimeReceiptEvent {
                    at_ms: 1250,
                    kind: "session_update:text_chunk".into(),
                    detail: Some("editing implementation".into()),
                },
                acp::AcpRuntimeReceiptEvent {
                    at_ms: 2400,
                    kind: "session_update:other".into(),
                    detail: Some("com.agentclientprotocol.rpc.JsonRpcNotification,diff".into()),
                },
            ],
            claude_diagnostics: None,
            p079_unsafe_continuation: false,
        };

        Err(acp::AcpExecutionError::new(
            "ACP session closed during active prompt after provider diff",
            Some(receipt),
        )
        .into())
    }
}

#[tokio::test]
async fn test_invoke_agent_active_prompt_close_auto_requeues_with_fresh_attempt() {
    assert_ordinary_active_prompt_recovery(false).await;
}

#[tokio::test]
async fn test_active_prompt_close_at_limit_does_not_trust_host_retry_marker() {
    assert_ordinary_active_prompt_recovery(true).await;
}

async fn assert_ordinary_active_prompt_recovery(at_limit_with_untrusted_marker: bool) {
    use acp::AcpRuntimeManager;

    let pool = test_pool().await;
    let workspace_root = tempfile::tempdir().unwrap();
    let workspace_root = workspace_root.path().display().to_string();
    let (idea_id, run_id, stage_exec_id) = new_stage_ids();
    let now = Utc::now();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    let mut run = make_run(run_id, idea_id, RunStatus::Running);
    run.workspace_root = workspace_root.clone();
    run.artifact_root = workspace_root.clone();
    runs::insert(&pool, &run).await.unwrap();

    let mut stage = make_stage(stage_exec_id, run_id, StageStatus::Running);
    stage.stage_id = "active_prompt_recovery_stage".into();
    stage.started_at = now;
    stages::insert(&pool, &stage).await.unwrap();

    let (events, work_queue, orchestrator) = runtime_parts(&pool);
    let acp = Arc::new(AcpRuntimeManager::new_with_adapters(vec![Arc::new(
        ActivePromptCloseOnceAdapter::default(),
    )]));
    let executor =
        BackgroundExecutor::new(pool.clone(), work_queue.clone(), orchestrator, acp, events);

    work_queue
        .enqueue(
            db::work_item::WorkItemKind::InvokeAgent,
            Some(run_id),
            Some("active_prompt_recovery_stage".into()),
            serde_json::json!({
                "run_id": run_id.to_string(),
                "stage_id": "active_prompt_recovery_stage",
                "stage_execution_id": stage_exec_id.to_string(),
                "agent_id": "recovery-agent",
                "provider": "active_prompt_close_once",
                "prompt": "recover after active prompt close",
                "legacy_broad_discovery_policy": "workflow_opt_in",
                "session_reuse_scope": "same_agent_family_within_run",
                "session_family_id": "recovery-family",
                "declared_outputs": [{
                    "output_name": "prompt_recovery_report",
                    "target_path": std::path::Path::new(&workspace_root).join("prompt_recovery_report.json"),
                    "schema": {
                        "contract_id": "prompt_recovery_report_v1", "format": "json",
                        "machine_format": "json", "validation_mode": "strict_structured",
                        "normalized_artifact_name": "prompt_recovery_report", "required_fields": ["summary"]
                    }
                }]
            }),
        )
        .await
        .unwrap();

    // The scheduler's indexed legacy timestamp cutoff is one second behind now.
    sqlx::query("UPDATE work_items SET scheduled_at = ?1, attempt_count = ?2 WHERE run_id = ?3")
        .bind((Utc::now() - chrono::Duration::seconds(2)).to_rfc3339())
        .bind(if at_limit_with_untrusted_marker { 2 } else { 0 })
        .bind(run_id.to_string())
        .execute(&pool)
        .await
        .unwrap();
    if at_limit_with_untrusted_marker {
        sqlx::query("UPDATE work_items SET payload_json = json_set(payload_json, '$.host_interruption_retry', json(?1)) WHERE run_id = ?2")
            .bind(serde_json::json!({"stage_execution_id": stage_exec_id, "scheduled_at": Utc::now()}).to_string())
            .bind(run_id.to_string()).execute(&pool).await.unwrap();
        assert!(executor.process_next_item().await.is_err());
        let items = work_items::list_by_run(&pool, run_id).await.unwrap();
        assert_eq!(
            items
                .iter()
                .find(|item| item.kind == WorkItemKind::InvokeAgent)
                .unwrap()
                .status,
            WorkItemStatus::Failed
        );
        assert_eq!(
            items
                .iter()
                .filter(|item| item.id.starts_with("advance-after-invoke:"))
                .count(),
            1
        );
        return;
    }
    assert!(executor.process_next_item().await.unwrap());
    let items = work_items::list_by_run(&pool, run_id).await.unwrap();
    let invoke = items
        .iter()
        .find(|item| item.kind == db::work_item::WorkItemKind::InvokeAgent)
        .expect("InvokeAgent work item should exist after first attempt");
    assert_eq!(invoke.status, db::work_item::WorkItemStatus::Pending);
    let requeued_payload: serde_json::Value = serde_json::from_str(&invoke.payload_json).unwrap();
    assert!(
        requeued_payload.get("p058_claimed").is_none(),
        "auto recovery must clear the failed preclaim so retry gets a new agent execution"
    );
    assert_eq!(
        requeued_payload
            .pointer("/acp_active_prompt_recovery/reason")
            .and_then(|value| value.as_str()),
        Some("active_prompt_transport_closed")
    );

    let executions_after_first = agent_executions::find_by_stage(&pool, stage_exec_id)
        .await
        .unwrap();
    assert_eq!(executions_after_first.len(), 1);
    assert_eq!(executions_after_first[0].status, AgentStatus::Failed);

    sqlx::query("UPDATE work_items SET scheduled_at = ?1 WHERE id = ?2")
        .bind((Utc::now() - chrono::Duration::seconds(2)).to_rfc3339())
        .bind(&invoke.id)
        .execute(&pool)
        .await
        .unwrap();
    assert!(executor.process_next_item().await.unwrap());
    let executions_after_second = agent_executions::find_by_stage(&pool, stage_exec_id)
        .await
        .unwrap();
    assert_eq!(executions_after_second.len(), 2);
    assert!(
        executions_after_second
            .iter()
            .any(|execution| execution.status == AgentStatus::Completed),
        "second attempt should complete after automatic requeue"
    );
    let items = work_items::list_by_run(&pool, run_id).await.unwrap();
    let invoke = items
        .iter()
        .find(|item| item.kind == db::work_item::WorkItemKind::InvokeAgent)
        .expect("InvokeAgent work item should exist after recovery");
    assert_eq!(invoke.status, db::work_item::WorkItemStatus::Completed);
}

#[derive(Default)]
struct HostInterruptedPromptAdapter {
    complete_old_prompt: bool,
    started: tokio::sync::Notify,
    return_closed: tokio::sync::Notify,
    retry_started: tokio::sync::Notify,
    finish_retry: tokio::sync::Notify,
    requests: std::sync::Mutex<Vec<acp::ExecutionRequest>>,
}

#[async_trait::async_trait]
impl acp::adapters::AcpAdapter for HostInterruptedPromptAdapter {
    fn provider_name(&self) -> &str {
        "claude"
    }

    async fn execute(&self, req: acp::ExecutionRequest) -> anyhow::Result<acp::ExecutionResult> {
        let attempt = {
            let mut requests = self.requests.lock().unwrap();
            requests.push(req.clone());
            requests.len()
        };
        if attempt == 1 {
            self.started.notify_one();
            self.return_closed.notified().await;
            if !self.complete_old_prompt {
                anyhow::bail!("ACP session closed during active prompt");
            }
        } else {
            self.retry_started.notify_one();
            self.finish_retry.notified().await;
        }
        let mut result = ActivePromptCloseOnceAdapter {
            attempts: AtomicUsize::new(1),
        }
        .execute(req)
        .await?;
        if self.complete_old_prompt {
            result.discovered_artifacts[0].content = br#"{"implementation_complete":true,"verification_green":true,"remaining_code_tasks":[],"handoff_tasks":[],"known_risks":[],"tests_run":["fixture"],"docs_impacted":[]}"#.to_vec();
        }
        Ok(result)
    }
}

#[derive(Default)]
struct HostInterruptedPromptCleanup {
    closed_generations: std::sync::Mutex<Vec<String>>,
    fail: bool,
    close_before_settlement: bool,
    close_requested: tokio::sync::Notify,
    finish_cleanup: tokio::sync::Notify,
}

#[async_trait::async_trait]
impl engine::host_interruption::HostInterruptionRuntimeCleanup for HostInterruptedPromptCleanup {
    async fn close_session_generation(&self, generation_id: &str) -> anyhow::Result<()> {
        self.closed_generations
            .lock()
            .unwrap()
            .push(generation_id.to_owned());
        if self.close_before_settlement {
            self.close_requested.notify_one();
            self.finish_cleanup.notified().await;
        }
        if self.fail {
            anyhow::bail!("fixture session cleanup failed");
        }
        Ok(())
    }
}

#[tokio::test]
async fn host_interruption_pending_retry_survives_old_active_prompt_close() {
    assert_host_interruption_prompt_race(HostRetryProgress::Pending, 0, false).await;
}

#[tokio::test]
async fn host_interruption_running_retry_survives_old_active_prompt_close() {
    assert_host_interruption_prompt_race(HostRetryProgress::Running, 0, false).await;
}

#[tokio::test]
async fn host_interruption_retry_survives_old_active_prompt_close_at_retry_limit() {
    assert_host_interruption_prompt_race(HostRetryProgress::Pending, 2, false).await;
}

#[tokio::test]
async fn host_interruption_completed_retry_survives_old_active_prompt_close() {
    assert_host_interruption_prompt_race(HostRetryProgress::Completed, 0, false).await;
}

#[tokio::test]
async fn host_interruption_retry_survives_old_worker_error_finalizer() {
    assert_host_interruption_prompt_race(HostRetryProgress::Running, 0, true).await;
}

#[tokio::test]
async fn host_interruption_cleanup_hold_survives_old_active_prompt_close() {
    assert_host_interruption_prompt_race(HostRetryProgress::CleanupFailed, 0, false).await;
}

#[tokio::test]
async fn host_interruption_cleanup_hold_survives_old_active_prompt_close_at_limit() {
    assert_host_interruption_prompt_race(HostRetryProgress::CleanupFailed, 2, false).await;
}

#[tokio::test]
async fn host_interruption_cleanup_hold_survives_old_worker_error_finalizer() {
    assert_host_interruption_prompt_race(HostRetryProgress::CleanupFailed, 0, true).await;
}

#[tokio::test]
async fn host_interruption_close_before_settlement_preserves_retry() {
    assert_host_interruption_prompt_order(HostRetryProgress::Pending, 0, false, true).await;
}

#[tokio::test]
async fn host_interruption_close_before_settlement_preserves_retry_at_limit() {
    assert_host_interruption_prompt_order(HostRetryProgress::Pending, 2, false, true).await;
}

#[tokio::test]
async fn host_interruption_close_before_settlement_preserves_cleanup_hold() {
    assert_host_interruption_prompt_order(HostRetryProgress::CleanupFailed, 0, false, true).await;
}

#[tokio::test]
async fn host_interruption_close_before_settlement_preserves_cleanup_hold_at_limit() {
    assert_host_interruption_prompt_order(HostRetryProgress::CleanupFailed, 2, false, true).await;
}

#[tokio::test]
async fn host_interruption_close_before_settlement_survives_diagnostic_failure() {
    assert_host_interruption_prompt_order(HostRetryProgress::Pending, 2, true, true).await;
}

#[tokio::test]
async fn host_interruption_interrupted_cleanup_recovers_via_startup_repair() {
    assert_host_interruption_prompt_order(HostRetryProgress::InterruptedCleanup, 0, false, true)
        .await;
}

#[tokio::test]
async fn host_interruption_interrupted_cleanup_recovers_via_startup_replay() {
    assert_host_interruption_prompt_order(
        HostRetryProgress::InterruptedCleanupReplay,
        0,
        false,
        true,
    )
    .await;
}

#[tokio::test]
async fn host_interruption_completed_result_before_settlement_preserves_retry() {
    assert_host_interruption_prompt_result(HostRetryProgress::Pending, 0, false, true, true).await;
}

#[tokio::test]
async fn host_interruption_completed_result_before_settlement_preserves_cleanup_hold() {
    assert_host_interruption_prompt_result(HostRetryProgress::CleanupFailed, 0, false, true, true)
        .await;
}

#[tokio::test]
async fn p082_non_host_cancel_at_provider_result_gate_preserves_late_output_quarantine() {
    assert_host_interruption_prompt_result(
        HostRetryProgress::NonHostCancelledAtResultGate,
        0,
        false,
        false,
        true,
    )
    .await;
}

#[derive(Clone, Copy, PartialEq)]
enum HostRetryProgress {
    Pending,
    Running,
    Completed,
    CleanupFailed,
    InterruptedCleanup,
    InterruptedCleanupReplay,
    NonHostCancelledAtResultGate,
}

async fn assert_host_interruption_prompt_race(
    progress: HostRetryProgress,
    initial_attempt_count: i64,
    fail_diagnostic_read: bool,
) {
    assert_host_interruption_prompt_order(
        progress,
        initial_attempt_count,
        fail_diagnostic_read,
        false,
    )
    .await;
}

async fn assert_host_interruption_prompt_order(
    progress: HostRetryProgress,
    initial_attempt_count: i64,
    fail_diagnostic_read: bool,
    close_before_settlement: bool,
) {
    assert_host_interruption_prompt_result(
        progress,
        initial_attempt_count,
        fail_diagnostic_read,
        close_before_settlement,
        false,
    )
    .await;
}

async fn assert_host_interruption_prompt_result(
    progress: HostRetryProgress,
    initial_attempt_count: i64,
    fail_diagnostic_read: bool,
    close_before_settlement: bool,
    complete_old_prompt: bool,
) {
    use engine::host_interruption::{
        HostInterruptionEvent, HostInterruptionKind, HostInterruptionService,
    };

    let workspace = tempfile::tempdir().unwrap();
    let pool = if progress == HostRetryProgress::NonHostCancelledAtResultGate {
        file_backed_test_pool(&workspace.path().join("result-gate.sqlite")).await
    } else {
        test_pool().await
    };
    let (idea_id, run_id, stage_execution_id) = new_stage_ids();
    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    let mut run = make_run(run_id, idea_id, RunStatus::Running);
    run.workspace_root = workspace.path().display().to_string();
    run.artifact_root = run.workspace_root.clone();
    runs::insert(&pool, &run).await.unwrap();
    let mut stage = make_stage(stage_execution_id, run_id, StageStatus::Running);
    stage.stage_id = "host_interruption_prompt_race".into();
    stages::insert(&pool, &stage).await.unwrap();

    let adapter = Arc::new(HostInterruptedPromptAdapter {
        complete_old_prompt,
        ..Default::default()
    });
    let acp = Arc::new(acp::AcpRuntimeManager::new_with_adapters(vec![
        adapter.clone()
    ]));
    let (events, work_queue, orchestrator) = runtime_parts(&pool);
    let executor = Arc::new(
        if progress == HostRetryProgress::NonHostCancelledAtResultGate {
            engine::executor::BackgroundExecutor::new_with_steward_runtime_inputs_and_db_writer(
                pool.clone(),
                work_queue.clone(),
                orchestrator,
                acp,
                events,
                Arc::new(steward_test_runtime_inputs()),
                db::writer::shared_writer_for(&pool).await,
            )
        } else {
            engine::executor::BackgroundExecutor::new(
                pool.clone(),
                work_queue.clone(),
                orchestrator,
                acp,
                events,
            )
        },
    );
    work_items::enqueue(
        &pool,
        &db::work_item::WorkItem {
            id: format!("p058-targeted-retry:{stage_execution_id}:host-race"),
            kind: WorkItemKind::InvokeAgent,
            run_id: Some(run_id),
            stage_id: Some(stage.stage_id.clone()),
            status: WorkItemStatus::Pending,
            created_at: Utc::now(),
            scheduled_at: Utc::now() - chrono::Duration::seconds(2),
            attempt_count: initial_attempt_count,
            last_error: None,
            payload_json: serde_json::json!({
                "run_id": run_id.to_string(),
                "stage_id": stage.stage_id,
                "stage_execution_id": stage_execution_id.to_string(),
                "agent_id": "host-interrupted-agent",
                "provider": "claude",
                "prompt": "continue after wake",
                "legacy_broad_discovery_policy": "workflow_opt_in",
                "session_reuse_scope": "same_agent_family_within_run",
                "session_family_id": "host-interrupted-agent",
                "declared_outputs": [{
                    "output_name": "prompt_recovery_report",
                    "target_path": workspace.path().join("prompt_recovery_report.json"),
                    "schema": {
                        "contract_id": if complete_old_prompt { "implementation_self_assessment_v2" } else { "prompt_recovery_report_v1" },
                        "format": "json",
                        "machine_format": "json",
                        "validation_mode": "strict_structured",
                        "normalized_artifact_name": "prompt_recovery_report",
                        "required_fields": if complete_old_prompt {
                            vec!["implementation_complete", "verification_green", "remaining_code_tasks", "handoff_tasks", "known_risks", "tests_run", "docs_impacted"]
                        } else { vec!["summary"] }
                    }
                }],
            })
            .to_string(),
        },
    )
    .await
    .unwrap();
    let old_executor = executor.clone();
    let mut processing = tokio::spawn(async move { old_executor.process_next_item().await });
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        tokio::select! {
            _ = adapter.started.notified() => {},
            outcome = &mut processing => panic!("worker ended before fixture prompt: {outcome:?}"),
        }
    })
    .await
    .expect("fixture prompt must start before host interruption");
    let execution = agent_executions::find_by_stage(&pool, stage_execution_id)
        .await
        .unwrap()
        .into_iter()
        .next()
        .unwrap();
    let old_generation = execution.session_generation_id.as_ref().unwrap();
    let running = work_items::list_by_run(&pool, run_id).await.unwrap();
    let claimed: serde_json::Value = serde_json::from_str(&running[0].payload_json).unwrap();
    let claim_key =
        serde_json::from_value(claimed["p058_claimed"]["artifact_claim_key"].clone()).unwrap();
    if progress == HostRetryProgress::NonHostCancelledAtResultGate {
        let writer = db::writer::shared_writer_for(&pool).await.unwrap();
        let mut cancellation_tx = writer
            .begin_immediate_transaction(
                db::writer::class_a_operation(
                    "fixture.cancel_at_result_gate",
                    db::write_class::WriteLane::CriticalBarrier,
                    "fixture.cancel_at_result_gate",
                ),
                "fixture cancellation barrier",
            )
            .await
            .unwrap();
        adapter.return_closed.notify_one();
        // WAL permits the old Running read while this transaction holds the writer.
        // The queued result gate proves cancellation commits after that read.
        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            while writer
                .heartbeat
                .lane_pending_count
                .iter()
                .map(|count| count.load(Ordering::SeqCst))
                .sum::<i64>()
                <= 1
            {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("provider-result ownership gate must wait behind cancellation");
        agent_executions::update_completed_tx(
            &mut cancellation_tx,
            execution.id,
            AgentStatus::Cancelled,
            Utc::now(),
        )
        .await
        .unwrap();
        artifact_contracts::close_source_generation_claim_tx(&mut cancellation_tx, &claim_key)
            .await
            .unwrap();
        cancellation_tx.commit().await.unwrap();
        assert!(
            tokio::time::timeout(std::time::Duration::from_secs(10), processing)
                .await
                .unwrap()
                .unwrap()
                .unwrap()
        );
        let facts = agent_execution_runtime_facts::find_by_execution_id(&pool, execution.id)
            .await
            .unwrap();
        assert_eq!(
            facts.as_ref().map(|facts| facts.output_settlement.clone()),
            Some(AgentOutputSettlement::IgnoredLateOutputs),
            "non-host cancellation must still reach P082 claim-CAS quarantine"
        );
        assert_eq!(
            stored_work_item(&pool, &running[0].id).await.status,
            WorkItemStatus::Failed
        );
        assert_eq!(
            stored_agent_execution(&pool, execution.id).await.status,
            AgentStatus::Cancelled
        );
        assert_eq!(
            sqlite_fixture::scalar!(
                i64;
                &pool,
                "SELECT COUNT(*) FROM active_artifact_contracts WHERE run_id = ?1",
                run_id.to_string(),
            ),
            0
        );
        return;
    }
    let mut processing = Some(processing);
    let mut old_outcome = None;
    let cleanup = Arc::new(HostInterruptedPromptCleanup {
        fail: progress == HostRetryProgress::CleanupFailed,
        close_before_settlement,
        ..Default::default()
    });
    let service = HostInterruptionService::with_capacity_config_and_runtime_cleanup(
        pool.clone(),
        work_queue,
        domain::provider::InvokeAgentCapacityConfig::default(),
        cleanup.clone(),
    );
    let event = HostInterruptionEvent {
        kind: HostInterruptionKind::SystemSleep,
        started_at: execution.started_at,
        ended_at: Some(Utc::now()),
        monotonic_gap_ms: None,
        wall_clock_gap_ms: Some(70_120),
        details_json: Some(r#"{"source":"deterministic_prompt_close_fixture"}"#.into()),
    };
    let summary = if close_before_settlement {
        let mut recovering = tokio::spawn(async move { service.record_and_requeue(event).await });
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            tokio::select! {
                _ = cleanup.close_requested.notified() => {},
                outcome = &mut recovering => panic!("host recovery ended before close request: {outcome:?}"),
            }
        }).await.unwrap();
        if fail_diagnostic_read {
            sqlite_fixture::execute!(
                &pool,
                "ALTER TABLE host_interruption_affected_executions RENAME TO fixture_host_evidence",
            );
        }
        adapter.return_closed.notify_one();
        old_outcome = Some(
            tokio::time::timeout(
                std::time::Duration::from_secs(10),
                processing.take().unwrap(),
            )
            .await
            .expect("old finalizer must finish while host cleanup is paused")
            .unwrap(),
        );
        if fail_diagnostic_read {
            sqlite_fixture::execute!(
                &pool,
                "ALTER TABLE fixture_host_evidence RENAME TO host_interruption_affected_executions",
            );
        }
        let before_settlement = stored_work_item(&pool, &running[0].id).await;
        let before_execution = stored_agent_execution(&pool, execution.id).await;
        let epochs = scheduler::list_host_interruption_epochs_by_run(&pool, &run_id.to_string())
            .await
            .unwrap();
        assert_eq!(epochs.len(), 1);
        assert_eq!(
            epochs[0].affected_executions[0].settlement_status,
            "cleanup_pending"
        );
        assert!(epochs[0].affected_executions[0].retry_enqueued_at.is_none());
        if complete_old_prompt {
            let active_generations: i64 = sqlite_fixture::scalar!(
                &pool,
                "SELECT COUNT(*) FROM active_artifact_contracts a JOIN artifact_contract_generations g ON g.generation_id = a.generation_id WHERE g.source_agent_execution_id = ?1",
                execution.id.to_string(),
            );
            let source_claim = artifact_contracts::load_source_generation_claim(&pool, &claim_key)
                .await
                .unwrap()
                .unwrap();
            let current_stage = stored_stage(&pool, stage_execution_id).await;
            let work_items = work_items::list_by_run(&pool, run_id).await.unwrap();
            assert_eq!(
                (
                    active_generations,
                    source_claim.claim_state,
                    before_execution.status.clone(),
                    current_stage.status,
                    work_items.len()
                ),
                (
                    0,
                    ArtifactSourceClaimState::Active,
                    AgentStatus::Running,
                    StageStatus::Running,
                    1
                ),
                "host pre-close fence must reject the entire late successful settlement"
            );
            assert!(source_claim.closed_at.is_none());
            assert!(before_execution.completed_at.is_none());
            assert_eq!(
                sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM artifacts WHERE run_id = ?1")
                    .bind(run_id.to_string())
                    .fetch_one(&pool)
                    .await
                    .unwrap(),
                0,
                "old provider output must not be imported while cleanup is pending"
            );
        }
        if matches!(
            progress,
            HostRetryProgress::InterruptedCleanup | HostRetryProgress::InterruptedCleanupReplay
        ) {
            recovering.abort();
            assert!(recovering.await.unwrap_err().is_cancelled());
            assert!(old_outcome.take().unwrap().unwrap());
            if progress == HostRetryProgress::InterruptedCleanupReplay {
                let journal_id = uuid::Uuid::new_v4().to_string();
                let repair_id = format!("p082-requeue:{journal_id}:{}:1", running[0].id);
                sqlx::query("INSERT INTO command_journal (id, command_type, payload_json, result_status, run_id, created_at, completed_at) VALUES (?1, 'retry_stage', '{}', 'completed', ?2, ?3, ?3)")
                    .bind(&journal_id).bind(run_id.to_string()).bind(Utc::now().to_rfc3339())
                    .execute(&pool).await.unwrap();
                db::repos::startup_repairs::record(
                    &pool,
                    &repair_id,
                    &run_id.to_string(),
                    "p082_requeue_once",
                    Utc::now(),
                    Some("{}"),
                )
                .await
                .unwrap();
                let mut payload: serde_json::Value =
                    serde_json::from_str(&running[0].payload_json).unwrap();
                payload["source_command_journal_id"] = serde_json::json!(journal_id);
                payload["p061_startup_recovery"] = serde_json::json!({
                    "startup_repair_id": repair_id, "source_work_item_id": running[0].id, "requeue_generation": 1,
                });
                sqlx::query("UPDATE work_items SET payload_json = ?1 WHERE id = ?2")
                    .bind(payload.to_string())
                    .bind(&running[0].id)
                    .execute(&pool)
                    .await
                    .unwrap();
            }
            let recovery = test_recovery_service(&pool, 16);
            recovery.run_startup_repair().await.unwrap();
            let recovered = stored_work_item(&pool, &running[0].id).await;
            assert_eq!(recovered.status, WorkItemStatus::Pending);
            assert!(
                serde_json::from_str::<serde_json::Value>(&recovered.payload_json)
                    .unwrap()
                    .get("p058_claimed")
                    .is_none()
            );
            assert_eq!(
                sessions::find_generation_by_id(&pool, old_generation)
                    .await
                    .unwrap()
                    .unwrap()
                    .status,
                domain::session::SessionGenerationStatus::Invalidated,
                "startup recovery must not reuse a generation left behind a cleanup fence"
            );
            let epochs =
                scheduler::list_host_interruption_epochs_by_run(&pool, &run_id.to_string())
                    .await
                    .unwrap();
            assert_eq!(
                epochs[0].affected_executions[0].settlement_status,
                "retry_recovered_on_startup"
            );
            assert_eq!(
                epochs[0].affected_executions[0].cleanup_status,
                "unknown_after_restart"
            );
            sqlx::query("UPDATE work_items SET scheduled_at = ?1 WHERE id = ?2")
                .bind((Utc::now() - chrono::Duration::seconds(2)).to_rfc3339())
                .bind(&recovered.id)
                .execute(&pool)
                .await
                .unwrap();
            adapter.finish_retry.notify_one();
            assert!(executor.process_next_item().await.unwrap());
            assert_eq!(
                stored_work_item(&pool, &recovered.id).await.status,
                WorkItemStatus::Completed
            );
            let requests = adapter.requests.lock().unwrap();
            assert_eq!(requests.len(), 2);
            assert_ne!(
                requests[0].session_generation_id,
                requests[1].session_generation_id
            );
            assert!(!requests[1].reuse_existing_session);
            return;
        }
        cleanup.finish_cleanup.notify_one();
        let summary = recovering.await.unwrap().unwrap();
        assert_eq!(
            summary.affected_executions, 1,
            "host ownership must precede its close signal"
        );
        assert_eq!(before_settlement.status, WorkItemStatus::Running);
        assert_eq!(before_settlement.payload_json, running[0].payload_json);
        assert_eq!(
            before_execution.status,
            AgentStatus::Running,
            "pending cleanup must retain its active capacity slot"
        );
        summary
    } else {
        service.record_and_requeue(event).await.unwrap()
    };
    if progress == HostRetryProgress::CleanupFailed {
        assert_eq!(summary.runtime_cleanup_failed, 1);
        assert_eq!(summary.retries_deferred_cleanup_failed, 1);
        assert_eq!(summary.retries_enqueued, 0);
        let held = stored_work_item(&pool, &running[0].id).await;
        assert_eq!(held.status, WorkItemStatus::Running);
        if fail_diagnostic_read {
            sqlite_fixture::execute!(
                &pool,
                "ALTER TABLE host_interruption_affected_executions RENAME TO fixture_host_evidence",
            );
        }
        let outcome = if let Some(outcome) = old_outcome.take() {
            outcome
        } else {
            adapter.return_closed.notify_one();
            tokio::time::timeout(
                std::time::Duration::from_secs(10),
                processing.take().unwrap(),
            )
            .await
            .unwrap()
            .unwrap()
        };
        if fail_diagnostic_read {
            sqlite_fixture::execute!(
                &pool,
                "ALTER TABLE fixture_host_evidence RENAME TO host_interruption_affected_executions",
            );
            assert!(format!("{:#}", outcome.unwrap_err()).contains("no such table"));
        } else {
            assert!(outcome.unwrap());
        }
        let capacity = domain::provider::InvokeAgentCapacityConfig::default();
        work_items::complete_attempt_with_capacity(&pool, &held.id, Some(execution.id), &capacity)
            .await
            .unwrap();
        work_items::fail_attempt_with_capacity(
            &pool,
            &held.id,
            "late error",
            Some(execution.id),
            &capacity,
        )
        .await
        .unwrap();
        assert!(
            !work_items::requeue_attempt_after_transient_persistence_contention(
                &pool,
                &held.id,
                Utc::now(),
                "database is locked",
                Some(execution.id),
            )
            .await
            .unwrap()
        );
        let after = work_items::list_by_run(&pool, run_id).await.unwrap();
        assert_eq!(
            after.len(),
            1,
            "cleanup hold must not enqueue failure advance"
        );
        assert_eq!(
            after[0].status, held.status,
            "late completion must preserve cleanup hold"
        );
        assert_eq!(after[0].payload_json, held.payload_json);
        assert_eq!(after[0].scheduled_at, held.scheduled_at);
        assert_eq!(after[0].attempt_count, held.attempt_count);
        assert_eq!(after[0].last_error, held.last_error);
        assert_eq!(
            stored_agent_execution(&pool, execution.id).await.status,
            AgentStatus::Cancelled
        );
        assert_eq!(
            stored_stage(&pool, stage_execution_id).await.status,
            StageStatus::Running
        );
        assert_eq!(
            artifact_contracts::load_source_generation_claim(&pool, &claim_key)
                .await
                .unwrap()
                .unwrap()
                .claim_state,
            ArtifactSourceClaimState::Active
        );
        assert_eq!(
            sessions::find_generation_by_id(&pool, old_generation)
                .await
                .unwrap()
                .unwrap()
                .status,
            domain::session::SessionGenerationStatus::Active
        );
        let epochs = scheduler::list_host_interruption_epochs_by_run(&pool, &run_id.to_string())
            .await
            .unwrap();
        assert_eq!(epochs.len(), 1);
        let evidence = &epochs[0].affected_executions[0];
        assert_eq!(evidence.cleanup_status, "failed");
        assert_eq!(evidence.settlement_status, "retry_deferred_cleanup_failed");
        assert_eq!(evidence.quota_budget_effect, "not_consumed");
        assert!(evidence.retry_enqueued_at.is_none());
        assert_eq!(adapter.requests.lock().unwrap().len(), 1);
        return;
    }
    assert_eq!(summary.runtime_cleanup_succeeded, 1);
    assert_eq!(summary.retries_enqueued, 1);
    assert_eq!(
        cleanup.closed_generations.lock().unwrap().as_slice(),
        [old_generation.clone()]
    );
    let pending = work_items::list_by_run(&pool, run_id).await.unwrap();
    assert_eq!(pending.len(), 1);
    let pending = &pending[0];
    assert_eq!(pending.status, WorkItemStatus::Pending);
    let pending_payload: serde_json::Value = serde_json::from_str(&pending.payload_json).unwrap();
    assert!(pending_payload.get("p058_claimed").is_none());
    assert_eq!(
        pending_payload["host_interruption_retry"]["stage_execution_id"],
        stage_execution_id.to_string()
    );
    assert_eq!(
        sessions::find_generation_by_id(&pool, old_generation)
            .await
            .unwrap()
            .unwrap()
            .status,
        domain::session::SessionGenerationStatus::Invalidated,
        "host recovery must retire the closed generation before its retry is eligible"
    );

    let mut retry_processing = if progress != HostRetryProgress::Pending {
        // Make only the fixture's jittered retry eligible; Notify controls the race.
        sqlx::query("UPDATE work_items SET scheduled_at = ?1 WHERE id = ?2")
            .bind((Utc::now() - chrono::Duration::seconds(2)).to_rfc3339())
            .bind(&pending.id)
            .execute(&pool)
            .await
            .unwrap();
        let retry_executor = executor.clone();
        let mut task = tokio::spawn(async move { retry_executor.process_next_item().await });
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            tokio::select! {
                _ = adapter.retry_started.notified() => {},
                outcome = &mut task => panic!("retry ended before fixture prompt: {outcome:?}"),
            }
        })
        .await
        .expect("retry prompt must start");
        Some(task)
    } else {
        None
    };
    if progress == HostRetryProgress::Completed {
        adapter.finish_retry.notify_one();
        assert!(tokio::time::timeout(
            std::time::Duration::from_secs(10),
            retry_processing.take().unwrap()
        )
        .await
        .unwrap()
        .unwrap()
        .unwrap());
    }
    let owned_retry = stored_work_item(&pool, &pending.id).await;
    let owned_item_count = work_items::list_by_run(&pool, run_id).await.unwrap().len();
    let owned_stage_status = stored_stage(&pool, stage_execution_id).await.status;
    if fail_diagnostic_read {
        // Force the old worker's generic error finalizer after host ownership
        // transferred, without a production-only test hook or live DB access.
        sqlite_fixture::execute!(
            &pool,
            "ALTER TABLE host_interruption_affected_executions RENAME TO fixture_host_evidence",
        );
    }

    // The host transaction has committed before the old prompt can return.
    let outcome = if let Some(outcome) = old_outcome.take() {
        outcome
    } else {
        adapter.return_closed.notify_one();
        tokio::time::timeout(
            std::time::Duration::from_secs(10),
            processing.take().unwrap(),
        )
        .await
        .expect("old invocation must settle")
        .unwrap()
    };
    if fail_diagnostic_read {
        sqlite_fixture::execute!(
            &pool,
            "ALTER TABLE fixture_host_evidence RENAME TO host_interruption_affected_executions",
        );
    }
    let after = work_items::list_by_run(&pool, run_id).await.unwrap();
    let retry = after.iter().find(|item| item.id == pending.id).unwrap();
    assert_eq!(
        retry.status, owned_retry.status,
        "stale prompt must not change host retry ownership"
    );
    assert_eq!(
        after.len(),
        owned_item_count,
        "stale prompt must not enqueue failure advance work"
    );
    assert_eq!(retry.payload_json, owned_retry.payload_json);
    assert_eq!(retry.scheduled_at, owned_retry.scheduled_at);
    assert_eq!(retry.attempt_count, owned_retry.attempt_count);
    assert!(retry.last_error.is_none());
    if fail_diagnostic_read {
        assert!(format!("{:#}", outcome.unwrap_err()).contains("no such table"));
    } else {
        assert!(outcome.unwrap());
    }
    assert_eq!(
        stored_agent_execution(&pool, execution.id).await.status,
        AgentStatus::Cancelled
    );
    assert_eq!(
        stored_stage(&pool, stage_execution_id).await.status,
        owned_stage_status
    );
    let claim = artifact_contracts::load_source_generation_claim(&pool, &claim_key)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        claim.superseding_work_item_id.as_deref(),
        Some(pending.id.as_str())
    );
    assert_eq!(
        claim.claim_state,
        if progress != HostRetryProgress::Pending {
            ArtifactSourceClaimState::Superseded
        } else {
            ArtifactSourceClaimState::SupersededPendingRetry
        }
    );
    let readback = scheduler::list_host_interruption_epochs_by_run(&pool, &run_id.to_string())
        .await
        .unwrap();
    assert_eq!(readback.len(), 1);
    assert_eq!(
        readback[0].affected_executions[0].quota_budget_effect,
        "not_consumed"
    );
    assert_eq!(
        readback[0].affected_executions[0].retry_enqueued_at,
        Some(pending.scheduled_at)
    );

    if let Some(task) = retry_processing {
        adapter.finish_retry.notify_one();
        assert!(
            tokio::time::timeout(std::time::Duration::from_secs(10), task)
                .await
                .unwrap()
                .unwrap()
                .unwrap()
        );
    } else if progress == HostRetryProgress::Pending {
        sqlx::query("UPDATE work_items SET scheduled_at = ?1 WHERE id = ?2")
            .bind((Utc::now() - chrono::Duration::seconds(2)).to_rfc3339())
            .bind(&pending.id)
            .execute(&pool)
            .await
            .unwrap();
        adapter.finish_retry.notify_one();
        assert!(tokio::time::timeout(
            std::time::Duration::from_secs(10),
            executor.process_next_item()
        )
        .await
        .unwrap()
        .unwrap());
    }
    let requests = adapter.requests.lock().unwrap();
    assert_eq!(requests.len(), 2);
    assert_ne!(
        requests[1].session_generation_id,
        requests[0].session_generation_id
    );
    assert!(!requests[1].reuse_existing_session);
    assert!(requests[1].provider_session_id.is_none());
    drop(requests);
    let final_items = work_items::list_by_run(&pool, run_id).await.unwrap();
    if complete_old_prompt {
        let active_sources: Vec<String> = sqlx::query_scalar(
            "SELECT g.source_agent_execution_id FROM active_artifact_contracts a JOIN artifact_contract_generations g ON g.generation_id = a.generation_id WHERE a.run_id = ?1",
        )
        .bind(run_id.to_string())
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(
            active_sources.len(),
            1,
            "only the fresh retry output is active"
        );
        assert_ne!(active_sources[0], execution.id.to_string());
    }
    assert_eq!(
        final_items
            .iter()
            .find(|item| item.id == pending.id)
            .unwrap()
            .status,
        WorkItemStatus::Completed
    );
    assert_eq!(
        final_items
            .iter()
            .filter(|item| item.id.starts_with("advance-after-invoke:"))
            .count(),
        1
    );
}

async fn failed_code_writer_invocation(
    provider: &str,
    acp: Arc<acp::AcpRuntimeManager>,
) -> (
    tempfile::TempDir,
    sqlx::SqlitePool,
    RunId,
    StageExecutionId,
    anyhow::Error,
) {
    let tmp = tempfile::tempdir().unwrap();
    let db_path = tmp.path().join("p088-stale-implementation-active.sqlite");
    let pool = file_backed_test_pool(&db_path).await;
    db::writer::register_shared_writer(&pool, Arc::new(db::writer::DbWriter::new(pool.clone())))
        .await
        .expect("test shared DbWriter registration failed");
    let workspace_root = tmp.path().to_string_lossy().into_owned();
    std::process::Command::new("git")
        .args(["init"])
        .current_dir(tmp.path())
        .output()
        .expect("git init should run");

    let (idea_id, run_id, stage_exec_id) = new_stage_ids();
    let output_path = tmp
        .path()
        .join(".chainworks/review/implementation-summary.json");
    std::fs::create_dir_all(output_path.parent().unwrap()).unwrap();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    let mut run = make_run(run_id, idea_id, RunStatus::Running);
    run.workspace_root = workspace_root.clone();
    run.worktree_root = Some(workspace_root.clone());
    run.artifact_root = workspace_root.clone();
    runs::insert(&pool, &run).await.unwrap();

    let mut stage = make_stage(stage_exec_id, run_id, StageStatus::Running);
    stage.stage_id = "implementation_active".into();
    stage.label = "Implementation Active".into();
    stage.owner_agent = Some("code_writer".into());
    stages::insert(&pool, &stage).await.unwrap();

    let (events, work_queue, orchestrator) = runtime_parts(&pool);
    let executor =
        BackgroundExecutor::new(pool.clone(), work_queue.clone(), orchestrator, acp, events);

    work_queue
        .enqueue(
            db::work_item::WorkItemKind::InvokeAgent,
            Some(run_id),
            Some("implementation_active".into()),
            serde_json::json!({
                "run_id": run_id.to_string(),
                "stage_id": "implementation_active",
                "stage_execution_id": stage_exec_id.to_string(),
                "agent_id": "code_writer",
                "provider": provider,
                "prompt": "implement and write required summary",
                "legacy_broad_discovery_policy": "workflow_opt_in",
                "session_reuse_scope": "same_agent_family_within_run",
                "session_family_id": "code_writer",
                "worktree_write_enabled": true,
                "worktree_strategy": "shared_implementation_worktree",
                "declared_outputs": [{
                    "output_name": "implementation_review_summary",
                    "target_path": output_path.to_string_lossy(),
                    "schema": {
                        "contract_id": "implementation_review_summary_v1",
                        "format": "json",
                        "human_format": serde_json::Value::Null,
                        "machine_format": "json",
                        "validation_mode": "strict_structured",
                        "normalized_artifact_name": "implementation_review_summary",
                        "raw_artifact_name": serde_json::Value::Null,
                        "required_fields": ["status", "open_blockers", "must_fix", "recommended_next_step"]
                    },
                    "companion_output_name": serde_json::Value::Null,
                    "companion_path": serde_json::Value::Null
                }]
            }),
        )
        .await
        .unwrap();

    // The indexed scheduler cutoff intentionally admits newly enqueued work
    // after the current whole-second window has elapsed.
    tokio::time::sleep(std::time::Duration::from_millis(1_100)).await;

    let error = executor
        .process_next_item()
        .await
        .expect_err("code_writer launch failure must return after persisting its receipt");
    (tmp, pool, run_id, stage_exec_id, error)
}

#[tokio::test]
async fn proposal_088_code_writer_stale_implementation_active_enters_receipt_path_not_auto_requeue()
{
    use acp::AcpRuntimeManager;

    let (_tmp, pool, run_id, stage_exec_id, error) = failed_code_writer_invocation(
        "p088_stale_implementation_active",
        Arc::new(AcpRuntimeManager::new_with_adapters(vec![Arc::new(
            P088StaleImplementationActiveAdapter,
        )])),
    )
    .await;
    assert!(
        error
            .to_string()
            .contains("ACP session closed during active prompt"),
        "unexpected error: {error}"
    );

    let executions = agent_executions::find_by_stage(&pool, stage_exec_id)
        .await
        .unwrap();
    assert_eq!(executions.len(), 1);
    let execution = &executions[0];
    assert_eq!(execution.agent_id, "code_writer");
    assert_eq!(execution.status, AgentStatus::Failed);
    assert!(execution.completed_at.is_some());

    let facts = agent_execution_runtime_facts::find_by_execution_id(&pool, execution.id)
        .await
        .unwrap()
        .expect("runtime facts should be persisted");
    assert_eq!(
        facts.supervision_classification.as_deref(),
        Some("recoverable_handoff_gap_after_provider_progress")
    );
    assert_eq!(
        facts.transport_error_code.as_deref(),
        Some("ACP_HANDOFF_IDLE_AFTER_DIFF")
    );

    let receipts = code_writer_completion_receipts::list_canonical_by_run(&pool, run_id)
        .await
        .unwrap();
    assert_eq!(receipts.len(), 1);
    let receipt = &receipts[0].receipt;
    assert_eq!(receipt.agent_execution_id, execution.id);
    assert_eq!(receipt.activation_source, "p037_idle_terminalization");
    assert_eq!(
        receipt.work_change_kind.as_deref(),
        Some("current_attempt_diff")
    );
    assert_eq!(receipt.missing_required_output_count, 1);
    assert_eq!(
        receipt.failure_class.as_deref(),
        Some("work_completed_missing_current_attempt_outputs")
    );
    assert_eq!(
        receipt.completion_turn_result.as_deref(),
        Some("skipped_no_live_session")
    );

    let items = work_items::list_by_run(&pool, run_id).await.unwrap();
    let invoke = items
        .iter()
        .find(|item| item.kind == db::work_item::WorkItemKind::InvokeAgent)
        .expect("InvokeAgent work item should remain readable");
    assert_eq!(invoke.status, db::work_item::WorkItemStatus::Failed);
    let failed_payload: serde_json::Value = serde_json::from_str(&invoke.payload_json).unwrap();
    assert!(
        failed_payload.get("acp_active_prompt_recovery").is_none(),
        "P088 candidates must not bypass receipt persistence via active-prompt auto-requeue"
    );
}

#[tokio::test]
async fn proposal_088_startup_repair_recovers_receipt_artifact_without_db_row() {
    use domain::code_writer_completion::{
        CodeWriterCompletionOutputDecisionRecord, CodeWriterCompletionReceiptRecord,
        CodeWriterCompletionTextCaptureRecord,
    };

    let tmp = tempfile::tempdir().unwrap();
    let db_path = tmp.path().join("p088-startup-recovery.sqlite");
    let pool = file_backed_test_pool(&db_path).await;
    db::writer::register_shared_writer(&pool, Arc::new(db::writer::DbWriter::new(pool.clone())))
        .await
        .expect("test shared DbWriter registration failed");

    let (idea_id, run_id, stage_exec_id) = new_stage_ids();
    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    let mut run = make_run(run_id, idea_id, RunStatus::Running);
    run.artifact_root = tmp.path().to_string_lossy().into_owned();
    runs::insert(&pool, &run).await.unwrap();
    let mut stage = make_stage(stage_exec_id, run_id, StageStatus::Running);
    stage.owner_agent = Some("code_writer".into());
    stages::insert(&pool, &stage).await.unwrap();
    let mut execution = make_agent_execution(stage_exec_id, AgentStatus::Failed);
    execution.agent_id = "code_writer".into();
    execution.completed_at = Some(Utc::now());
    agent_executions::insert(&pool, &execution).await.unwrap();

    let receipt = CodeWriterCompletionReceiptRecord {
        id: format!("{}:code_writer_completion_receipt_v1", execution.id),
        run_id,
        stage_execution_id: stage_exec_id,
        agent_execution_id: execution.id,
        session_generation_id: Some("generation-recovered".into()),
        original_runtime_receipt_id: Some(format!("{}:original:0", execution.id)),
        completion_repair_runtime_receipt_id: None,
        provider: "codex".into(),
        model: Some("gpt-5".into()),
        completion_mode: None,
        published_at: None,
        activation_source: "p037_idle_terminalization".into(),
        ingestion_boundary_failure: Some("chainworks_output_not_extracted".into()),
        work_change_kind: Some("current_attempt_diff".into()),
        pre_prompt_worktree_fingerprint_path: None,
        post_prompt_worktree_fingerprint_path: None,
        pre_prompt_worktree_fingerprint_sha256: None,
        post_prompt_worktree_fingerprint_sha256: None,
        current_attempt_changed_path_count: 1,
        preexisting_dirty_path_count: 0,
        completion_status: "missing_required_outputs".into(),
        failure_class: None,
        provider_runtime_family: Some("codex_acp".into()),
        completion_boundary_subtype: Some("none".into()),
        final_payload_status: Some("missing".into()),
        progress_before_handoff: Some("none".into()),
        runtime_preflight_phase: Some("ready".into()),
        runtime_tool_path_preflight_json: None,
        final_completion_payload_capture_json: None,
        engine_failure_envelope_json: None,
        repair_failure_envelope_json: None,
        repair_materialization_summary_json: None,
        repair_materialization_mode: Some("legacy_all_or_nothing".into()),
        strict_final_payload_enabled: false,
        staged_repair_settlement_enabled: false,
        terminal_response_status: Some("completed".into()),
        completion_turn_attempted: false,
        completion_turn_result: Some("not_attempted".into()),
        completion_text_capture_count: 1,
        completion_text_absence_count: 0,
        completion_repair_text_status: None,
        completion_repair_raw_text_artifact_path: None,
        completion_repair_redacted_text_artifact_path: None,
        completion_repair_text_absence_reason: None,
        fresh_required_output_count: 0,
        stale_required_output_count: 0,
        missing_required_output_count: 1,
        control_plane_output_count: 0,
        completion_repair_turn_count: 0,
        generic_repair_turn_count: 0,
        missing_outputs: vec!["implementation_progress".into()],
        stale_outputs: Vec::new(),
        transcript_status: Some("unavailable".into()),
        transcript_absence_reason: Some("provider_did_not_supply".into()),
        receipt_artifact_path: None,
        failed_stage_evidence_path: None,
        created_at: Utc::now(),
    };
    let capture = CodeWriterCompletionTextCaptureRecord {
        receipt_id: receipt.id.clone(),
        prompt_kind: "original".into(),
        turn_index: 0,
        terminal_response_status: Some("completed".into()),
        completion_text_status: "captured".into(),
        completion_text_capture_source: Some("terminal_final_response".into()),
        completion_text_raw_byte_limit: Some(262144),
        completion_text_captured_byte_count: Some(64),
        completion_text_truncated: false,
        extraction_input_truncated: false,
        extraction_input_sha256: Some("sha256:recovered".into()),
        raw_text_artifact_path: None,
        redacted_text_artifact_path: None,
        text_absence_reason: None,
        created_at: receipt.created_at,
    };
    let decision = CodeWriterCompletionOutputDecisionRecord {
        receipt_id: receipt.id.clone(),
        output_name: "implementation_progress".into(),
        contract_id: Some("implementation_progress_v1".into()),
        canonical_path: "implementation/progress.md".into(),
        pre_prompt_sha256: None,
        post_prompt_sha256: None,
        content_sha256: None,
        settlement_source: Some("missing".into()),
        validation_status: Some("missing".into()),
        rejection_reason: Some("missing_required_output".into()),
    };
    let artifact_path = tmp
        .path()
        .join("evidence")
        .join("p088")
        .join(execution.id.to_string())
        .join("code-writer-completion-receipt-v1.json");
    std::fs::create_dir_all(artifact_path.parent().unwrap()).unwrap();
    std::fs::write(
        &artifact_path,
        serde_json::to_vec_pretty(&serde_json::json!({
            "schema_version": "code_writer_completion_receipt_v1",
            "receipt": receipt,
            "text_captures": [capture],
            "output_decisions": [decision],
        }))
        .unwrap(),
    )
    .unwrap();

    let recovery = RecoveryService::new_with_db_writer(
        pool.clone(),
        WorkQueue::new(pool.clone()),
        event_bus::new_bus(64),
        Arc::new(db::writer::DbWriter::new(pool.clone())),
    );
    let summary = recovery.run_startup_repair().await.unwrap();
    assert_eq!(summary.runs_repaired, 1);

    let receipts = code_writer_completion_receipts::list_canonical_by_run(&pool, run_id)
        .await
        .unwrap();
    assert_eq!(receipts.len(), 1);
    let recovered = &receipts[0].receipt;
    assert_eq!(recovered.agent_execution_id, execution.id);
    assert_eq!(
        recovered.failure_class.as_deref(),
        Some("completion_receipt_partial_write")
    );
    assert_eq!(
        recovered.receipt_artifact_path.as_deref(),
        Some(artifact_path.to_string_lossy().as_ref())
    );
}

#[tokio::test]
async fn proposal_090_startup_repair_publishes_recovered_committed_active_pointer() {
    use domain::code_writer_completion::{
        CodeWriterCompletionReceiptRecord, CodeWriterOutputSettlementRow,
    };
    use sha2::{Digest, Sha256};

    let tmp = tempfile::tempdir().unwrap();
    let db_path = tmp.path().join("p090-startup-recovery.sqlite");
    let pool = file_backed_test_pool(&db_path).await;

    let (idea_id, run_id, stage_exec_id) = new_stage_ids();
    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    let mut run = make_run(run_id, idea_id, RunStatus::Running);
    run.artifact_root = tmp.path().to_string_lossy().into_owned();
    runs::insert(&pool, &run).await.unwrap();
    let mut stage = make_stage(stage_exec_id, run_id, StageStatus::Running);
    stage.owner_agent = Some("code_writer".into());
    stages::insert(&pool, &stage).await.unwrap();
    let mut execution = make_agent_execution(stage_exec_id, AgentStatus::Failed);
    execution.agent_id = "code_writer".into();
    execution.provider = "junie".into();
    execution.completed_at = Some(Utc::now());
    agent_executions::insert(&pool, &execution).await.unwrap();

    let canonical_path = tmp.path().join("tests_result.json");
    let canonical_bytes = br#"{"status":"green"}"#;
    std::fs::write(&canonical_path, canonical_bytes).unwrap();
    let canonical_sha = format!("{:x}", Sha256::digest(canonical_bytes));
    let receipt = CodeWriterCompletionReceiptRecord {
        id: format!("{}:code_writer_completion_receipt_v1", execution.id),
        run_id,
        stage_execution_id: stage_exec_id,
        agent_execution_id: execution.id,
        session_generation_id: Some("session-generation-p090".into()),
        original_runtime_receipt_id: Some(format!("{}:original:0", execution.id)),
        completion_repair_runtime_receipt_id: Some(format!("{}:repair:1", execution.id)),
        provider: "junie".into(),
        model: Some("junie-default".into()),
        completion_mode: Some("acp_final_text_chainworks_output".into()),
        published_at: Some(Utc::now()),
        activation_source: "declared_output_settlement_failed".into(),
        ingestion_boundary_failure: None,
        work_change_kind: Some("current_attempt_diff".into()),
        pre_prompt_worktree_fingerprint_path: None,
        post_prompt_worktree_fingerprint_path: None,
        pre_prompt_worktree_fingerprint_sha256: None,
        post_prompt_worktree_fingerprint_sha256: None,
        current_attempt_changed_path_count: 1,
        preexisting_dirty_path_count: 0,
        completion_status: "complete".into(),
        failure_class: None,
        provider_runtime_family: Some("junie_acp".into()),
        completion_boundary_subtype: Some("none".into()),
        final_payload_status: Some("present".into()),
        progress_before_handoff: Some("meaningful_progress".into()),
        runtime_preflight_phase: Some("passed".into()),
        runtime_tool_path_preflight_json: None,
        final_completion_payload_capture_json: None,
        engine_failure_envelope_json: None,
        repair_failure_envelope_json: None,
        repair_materialization_summary_json: None,
        repair_materialization_mode: Some("staged_per_output".into()),
        strict_final_payload_enabled: true,
        staged_repair_settlement_enabled: true,
        terminal_response_status: Some("completed".into()),
        completion_turn_attempted: true,
        completion_turn_result: Some("succeeded".into()),
        completion_text_capture_count: 1,
        completion_text_absence_count: 0,
        completion_repair_text_status: Some("captured".into()),
        completion_repair_raw_text_artifact_path: None,
        completion_repair_redacted_text_artifact_path: None,
        completion_repair_text_absence_reason: None,
        fresh_required_output_count: 1,
        stale_required_output_count: 0,
        missing_required_output_count: 0,
        control_plane_output_count: 0,
        completion_repair_turn_count: 1,
        generic_repair_turn_count: 0,
        missing_outputs: vec![],
        stale_outputs: vec![],
        transcript_status: Some("captured".into()),
        transcript_absence_reason: None,
        receipt_artifact_path: None,
        failed_stage_evidence_path: None,
        created_at: Utc::now(),
    };
    let settlement_row = CodeWriterOutputSettlementRow {
        id: format!("{}:tests_result", receipt.id),
        receipt_id: receipt.id.clone(),
        run_id,
        stage_id: "implementation".into(),
        stage_execution_id: stage_exec_id,
        agent_execution_id: execution.id,
        session_generation_id: Some("session-generation-p090".into()),
        repair_attempt: 1,
        output_name: "tests_result".into(),
        contract_id: "tests_result_v1".into(),
        source_kind: "completion_chainworks_output".into(),
        source_generation_owner: "agent".into(),
        candidate_digest: Some(canonical_sha.clone()),
        staging_path: Some(
            tmp.path()
                .join("repair-staging/tests_result.json")
                .to_string_lossy()
                .into_owned(),
        ),
        canonical_path: canonical_path.to_string_lossy().into_owned(),
        canonical_before_sha256: None,
        canonical_after_sha256: None,
        decision: "accepted".into(),
        rejection_reason: None,
        materialization_state: "staged".into(),
        active_pointer_generation_id: Some("recovered-tests-generation".into()),
        created_at: Utc::now(),
        committed_at: None,
    };
    code_writer_completion_receipts::upsert_with_settlement_rows(
        &pool,
        &receipt,
        &[],
        &[],
        &[settlement_row],
    )
    .await
    .unwrap();

    let recovery = RecoveryService::new_with_db_writer(
        pool.clone(),
        WorkQueue::new(pool.clone()),
        event_bus::new_bus(64),
        Arc::new(db::writer::DbWriter::new(pool.clone())),
    );
    let summary = recovery.run_startup_repair().await.unwrap();
    assert_eq!(summary.runs_repaired, 1);

    let active_generation: String = sqlx::query_scalar(
        "SELECT generation_id FROM active_artifact_contracts WHERE run_id = ?1 AND contract_id = 'tests_result_v1'",
    )
    .bind(run_id.to_string())
    .fetch_one(&pool)
    .await
    .expect("startup recovery must publish accepted active pointer");
    assert_eq!(active_generation, "recovered-tests-generation");
}

#[tokio::test]
async fn legacy_queued_junie_preserves_startup_error_receipt_in_db_and_file() {
    let (_tmp, pool, run_id, stage_exec_id, error) =
        failed_code_writer_invocation("junie", Arc::new(acp::AcpRuntimeManager::new())).await;
    assert_eq!(
        error.to_string(),
        "No adapter registered for provider 'junie'"
    );
    let rows = code_writer_completion_receipts::list_canonical_by_run(&pool, run_id)
        .await
        .unwrap();
    assert_eq!(rows.len(), 1);
    let receipt = &rows[0].receipt;
    let executions = agent_executions::find_by_stage(&pool, stage_exec_id)
        .await
        .unwrap();
    assert_eq!(executions.len(), 1);
    assert_eq!(executions[0].status, AgentStatus::Failed);
    assert_eq!(receipt.stage_execution_id, stage_exec_id);
    assert_eq!(receipt.agent_execution_id, executions[0].id);
    assert_eq!(receipt.provider, "junie");
    assert_eq!(
        receipt.completion_boundary_subtype.as_deref(),
        Some("junie_final_response_missing")
    );
    assert_eq!(
        receipt.runtime_preflight_phase.as_deref(),
        Some("not_recorded")
    );
    assert!(receipt.strict_final_payload_enabled);
    assert!(!receipt.completion_turn_attempted);
    assert!(!receipt.staged_repair_settlement_enabled);
    assert!(receipt.repair_failure_envelope_json.is_none());
    let envelope: serde_json::Value =
        serde_json::from_str(receipt.engine_failure_envelope_json.as_deref().unwrap()).unwrap();
    assert_eq!(
        envelope,
        serde_json::json!({
            "schema_version": "code_writer_engine_failure.v1",
            "source": "engine_synthesized",
            "run_id": run_id.to_string(),
            "stage_execution_id": receipt.stage_execution_id.to_string(),
            "agent_execution_id": receipt.agent_execution_id.to_string(),
            "session_generation_id": receipt.session_generation_id,
            "completion_boundary_subtype": "junie_final_response_missing",
            "reason": "completion_boundary_subtype"
        })
    );
    let capture: serde_json::Value = serde_json::from_str(
        receipt
            .final_completion_payload_capture_json
            .as_deref()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(capture["failure_envelope_authority"], "engine_synthesized");
    let file: serde_json::Value = serde_json::from_slice(
        &std::fs::read(receipt.receipt_artifact_path.as_deref().unwrap()).unwrap(),
    )
    .unwrap();
    let mut snapshot = serde_json::to_value(receipt).unwrap();
    // The artifact precedes its own path and failed-evidence path assignment.
    snapshot["receipt_artifact_path"] = serde_json::Value::Null;
    snapshot["failed_stage_evidence_path"] = serde_json::Value::Null;
    assert_eq!(file["receipt"], snapshot);
    assert_eq!(
        file["text_captures"],
        serde_json::to_value(&rows[0].text_captures).unwrap()
    );
    assert_eq!(
        file["output_decisions"],
        serde_json::to_value(&rows[0].output_decisions).unwrap()
    );
}
