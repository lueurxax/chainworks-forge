//! An operator retry follows the active escalation ledger. The payload it leaves
//! behind must also be accepted by the next retry, whoever makes it.
use super::*;
use domain::commands::{CallerContext, Command, RetryStageCmd};

#[derive(Clone, Copy, Debug)]
enum By {
    Operator,
    Service,
}

struct Ladder {
    pool: sqlx::PgPool,
    orchestrator: Orchestrator,
    plan: RunPlan,
    run: Run,
    stage_id: String,
    _workspace: tempfile::TempDir,
}

impl Ladder {
    /// Queue one task of the shipped preset with its real frozen mission.
    async fn start(stage_id: &str, agent_id: &str) -> Self {
        let pool = test_pool().await;
        let plan = compile_full_mvp_live_plan();
        let state = &plan.states[stage_id];
        let task = state.tasks.iter().find(|task| task.agent.agent_id == agent_id).unwrap();
        let workspace = tempfile::tempdir().unwrap();
        let mut run = test_run(RunId::new());
        run.workspace_root = workspace.path().to_string_lossy().into_owned();
        run.artifact_root = workspace.path().join("artifacts").to_string_lossy().into_owned();
        run.current_state = Some(state.id.clone());
        run.workflow_family = plan.workflow_family.clone();
        set_snapshot_quartet(&mut run, &plan.workflow_snapshot_json, &plan.catalog_snapshot_json);
        let idea = test_idea(run.idea_id);
        ideas::insert(&pool, &idea).await.unwrap();
        runs::insert(&pool, &run).await.unwrap();
        let stage = test_stage(run.id, &state.id, &state.label, StageStatus::Running);
        stages::insert(&pool, &stage).await.unwrap();
        let prompt = crate::agent_mission_context::finalize_task_prompt_v1(
            &plan, &run, state, task, &idea, "Do the task.",
        )
        .unwrap();
        let mut payload = serde_json::json!({
            "run_id": run.id.to_string(), "stage_id": stage.stage_id, "stage_execution_id": stage.id.to_string(),
            "task_name": task.task_name, "task_outputs": task.outputs, "task_index": 0, "total_tasks": 1,
            "output_contract": task.agent.output_contract, "prompt": prompt, "declared_outputs": [],
        });
        replace_invoke_payload_agent_authority(payload.as_object_mut().unwrap(), &task.agent);
        payload["worktree_strategy"] =
            serde_json::json!(crate::worktree::effective_worktree_strategy_for_task(task));
        work_items::enqueue(
            &pool,
            &WorkItem {
                id: format!("p058-invoke:{}:0", stage.id),
                kind: WorkItemKind::InvokeAgent,
                payload_json: payload.to_string(),
                status: WorkItemStatus::Pending,
                run_id: Some(run.id),
                stage_id: Some(state.id.clone()),
                created_at: Utc::now(),
                scheduled_at: Utc::now(),
                attempt_count: 0,
                last_error: None,
            },
        )
        .await
        .unwrap();
        Self {
            orchestrator: test_orchestrator(&pool),
            stage_id: state.id.clone(),
            _workspace: workspace,
            pool,
            plan,
            run,
        }
    }

    /// Start the queued attempt and check the claim it leaves for the next retry.
    async fn dispatch(&self) -> AgentExecution {
        sqlx::query("UPDATE work_items SET scheduled_at = $1 WHERE run_id = $2 AND status = 'pending' AND kind = 'invoke_agent'")
            .bind((Utc::now() - Duration::seconds(3)).to_rfc3339())
            .bind(self.run.id.to_string())
            .execute(&self.pool)
            .await
            .unwrap();
        let claimed = crate::executor::claim_next_invoke_agent_with_start(&self.pool)
            .await
            .unwrap()
            .expect("the retry must be dispatchable");
        agent_executions::find_by_id(&self.pool, claimed.agent_execution_id)
            .await
            .unwrap()
            .unwrap()
    }

    async fn fail(&self, execution: &AgentExecution, kind: AgentFailureKind) {
        let now = Utc::now();
        agent_executions::update_completed(&self.pool, execution.id, AgentStatus::Failed, now)
            .await
            .unwrap();
        let mut facts = AgentExecutionRuntimeFacts::defaults_for(execution.id, now);
        facts.failure_kind = Some(kind);
        facts.output_settlement = AgentOutputSettlement::MissingRequiredOutputs;
        agent_execution_runtime_facts::upsert(&self.pool, &facts).await.unwrap();
        crate::shadow_escalation::try_write_shadow_escalation_from_runtime_facts(
            &self.pool, execution.id, &facts, now,
        )
        .await;
        let source = work_items::list_by_run(&self.pool, self.run.id)
            .await
            .unwrap()
            .into_iter()
            .find(|item| item.kind == WorkItemKind::InvokeAgent && item.status == WorkItemStatus::Running)
            .unwrap();
        work_items::fail(&self.pool, &source.id, "the provider failed").await.unwrap();
    }

    async fn hand_off(&self, execution: &AgentExecution, by: By) -> anyhow::Result<()> {
        let stage = self.stage(execution).await;
        match by {
            By::Service => {
                let scheduled = self
                    .orchestrator
                    .schedule_p058_escalation_retry_for_stage(self.run.id, &self.run, &stage)
                    .await?;
                anyhow::ensure!(scheduled, "the service did not hand the task over");
            }
            By::Operator => {
                stages::update_status(&self.pool, stage.id, StageStatus::Failed).await?;
                runs::update_status(&self.pool, self.run.id, RunStatus::Blocked).await?;
                crate::command_handler::CommandHandler::new(
                    self.pool.clone(),
                    crate::event_bus::new_bus(16),
                    crate::work_queue::WorkQueue::new(self.pool.clone()),
                )
                .handle(
                    Command::RetryStage(RetryStageCmd {
                        run_id: self.run.id,
                        stage_id: self.stage_id.clone(),
                        consume_quota_budget_now: true,
                        agent_execution_id: Some(execution.id),
                        legacy_discovery_override_policy: None,
                        legacy_discovery_override_reason: None,
                        operator_instruction: None,
                        request_id: Some(uuid::Uuid::new_v4().to_string()),
                    }),
                    CallerContext::test_fixture(),
                )
                .await?;
            }
        }
        // The queued copy names its provider truthfully before the executor touches it.
        self.accepts(&self.queued().await)
    }

    async fn stage(&self, execution: &AgentExecution) -> StageExecution {
        stages::find_by_id(&self.pool, execution.stage_execution_id.unwrap()).await.unwrap().unwrap()
    }

    /// Let the service handle a disconnect, which it does by pausing the chain.
    async fn pause(&self, execution: &AgentExecution) -> bool {
        let stage = self.stage(execution).await;
        self.orchestrator
            .schedule_p058_escalation_retry_for_stage(self.run.id, &self.run, &stage)
            .await
            .unwrap()
    }

    async fn queued(&self) -> serde_json::Value {
        let items = work_items::list_by_run(&self.pool, self.run.id).await.unwrap();
        let queued = items
            .into_iter()
            .find(|item| item.kind == WorkItemKind::InvokeAgent && item.status == WorkItemStatus::Pending)
            .unwrap();
        serde_json::from_str(&queued.payload_json).unwrap()
    }

    fn accepts(&self, payload: &serde_json::Value) -> anyhow::Result<()> {
        crate::agent_mission_context::validate_persisted_v1_payload_prompt(&self.plan, payload)
    }
}

async fn climb(stage: &str, agent: &str, failures: [(AgentFailureKind, By); 2], expected: [&str; 3]) {
    let ladder = Ladder::start(stage, agent).await;
    for (index, profile) in expected.into_iter().enumerate() {
        let execution = ladder.dispatch().await;
        assert_eq!(execution.backend_profile_id.as_deref(), Some(profile), "{stage} attempt {index}");
        if let Some((kind, by)) = failures.get(index) {
            ladder.fail(&execution, kind.clone()).await;
            if let Err(error) = ladder.hand_off(&execution, *by).await {
                panic!("{stage} {agent}: handoff {index} by {by:?} after {kind:?} was refused: {error:#}");
            }
        } else {
            assert_eq!(execution.escalation_tier_id.as_deref(), Some(format!("tier_2_{profile}").as_str()));
        }
    }
}

const WRITER: [&str; 3] = ["codex_writer_high", "claude_writer_high", "astra_orchestrator_critical"];

#[tokio::test]
async fn p117_operator_retries_reach_the_third_provider() {
    use AgentFailureKind::{MissingRequiredOutputs, ProviderQuota};
    for (stage, agent, expected) in [
        ("state_2_proposal_drafted", "proposal_writer", WRITER),
        (
            "state_7_implementation_started",
            "lead_orchestrator",
            ["codex_orchestrator_high", "claude_orchestrator_high", "astra_orchestrator_critical"],
        ),
        (
            "state_9_implementation_reviewed",
            "security_checker",
            ["claude_security_high", "codex_architect_high", "astra_audit_critical"],
        ),
        // The fixed route table knows no substitute for this agent, only its policy does.
        (
            "state_9_implementation_reviewed",
            "proposal_implementation_auditor",
            ["codex_audit_high", "claude_auditor_medium", "astra_audit_critical"],
        ),
    ] {
        for kind in [ProviderQuota, MissingRequiredOutputs] {
            climb(stage, agent, [(kind.clone(), By::Operator), (kind, By::Operator)], expected).await;
        }
    }
}

#[tokio::test]
async fn p117_operator_and_service_handoffs_can_alternate() {
    use AgentFailureKind::{ProviderInternalError, ProviderQuota};
    let stage = "state_2_proposal_drafted";
    climb(
        stage,
        "proposal_writer",
        [(ProviderQuota, By::Operator), (ProviderInternalError, By::Service)],
        WRITER,
    )
    .await;
    climb(
        stage,
        "proposal_writer",
        [(ProviderInternalError, By::Service), (ProviderQuota, By::Operator)],
        WRITER,
    )
    .await;
}

/// A disconnect pauses the ledger on purpose, so the operator's retry leaves the chain.
/// The attempt it starts can still be retried, by the operator or once by the service.
#[tokio::test]
async fn p117_a_retry_outside_a_paused_chain_can_be_retried_again() {
    for second in [By::Operator, By::Service] {
        let ladder = Ladder::start("state_2_proposal_drafted", "proposal_writer").await;
        for (index, (profile, tier)) in [
            ("codex_writer_high", Some("tier_0_codex_writer_high")),
            ("claude_writer_high", None),
            ("codex_writer_high", Some("tier_0_codex_writer_high")),
        ]
        .into_iter()
        .enumerate()
        {
            let execution = ladder.dispatch().await;
            assert_eq!(
                (execution.backend_profile_id.as_deref(), execution.escalation_tier_id.as_deref()),
                (Some(profile), tier),
                "attempt {index}, then {second:?}"
            );
            if index == 2 {
                break;
            }
            ladder.fail(&execution, AgentFailureKind::TransportClosed).await;
            // Only the first attempt belongs to a chain, which the service pauses.
            assert_eq!(ladder.pause(&execution).await, index == 0);
            let retried = match (index, second) {
                (1, By::Service) => {
                    let stage = ladder.stage(&execution).await;
                    ladder
                        .orchestrator
                        .schedule_auto_contract_output_retry_for_stage(ladder.run.id, &ladder.run, &stage)
                        .await
                        .map(|scheduled| assert!(scheduled))
                }
                _ => ladder.hand_off(&execution, By::Operator).await,
            };
            if let Err(error) = retried {
                panic!("retry {index} after a disconnect was refused, then {second:?}: {error:#}");
            }
            ladder.accepts(&ladder.queued().await).unwrap();
        }
    }
}

/// Accepting the operator's record does not let a payload pick its own provider.
#[tokio::test]
async fn p117_operator_handoff_records_are_checked_against_the_frozen_plan() {
    for (kind, reason, other_reasons) in [
        (
            AgentFailureKind::ProviderQuota,
            "p058_backend_profile_tier",
            ["p058_same_backend_retry", "source_contract_outputs_missing"],
        ),
        (
            AgentFailureKind::TransportClosed,
            "source_provider_failed_without_required_output",
            ["p058_backend_profile_tier", "source_contract_outputs_missing"],
        ),
    ] {
        let ladder = Ladder::start("state_2_proposal_drafted", "proposal_writer").await;
        let execution = ladder.dispatch().await;
        ladder.fail(&execution, kind.clone()).await;
        if kind == AgentFailureKind::TransportClosed {
            assert!(ladder.pause(&execution).await);
        }
        ladder.hand_off(&execution, By::Operator).await.unwrap();
        let queued = ladder.queued().await;
        assert_eq!(queued["targeted_retry"]["reason"], "operator_targeted_retry");
        assert_eq!(queued["targeted_retry"]["provider_fallback"]["reason"], reason);

        // Another profile of the catalog, described consistently.
        let mut elsewhere = queued.clone();
        elsewhere["backend_profile_id"] = serde_json::json!("claude_product_high");
        elsewhere["max_turns"] = serde_json::json!(14);
        elsewhere["targeted_retry"]["provider_fallback"]["to_backend_profile_id"] =
            serde_json::json!("claude_product_high");
        let error = ladder.accepts(&elsewhere).unwrap_err().to_string();
        assert!(error.contains("differs from frozen tier") || error.contains("outside the frozen task"), "{error}");

        let mut altered = vec![
            ("/targeted_retry/reason", "auto_contract_output_retry"),
            ("/targeted_retry/reason", "p058_escalation_deadline_resume"),
            ("/targeted_retry/provider_fallback/from_provider", "antigravity"),
            ("/provider", "codex"),
            ("/model", "other"),
        ];
        altered.extend(other_reasons.map(|other| ("/targeted_retry/provider_fallback/reason", other)));
        if reason == "p058_backend_profile_tier" {
            altered.push(("/targeted_retry/escalation/tier_id", "tier_2_astra_orchestrator_critical"));
            altered.push(("/targeted_retry/escalation/policy_id", "claude_reviewer_quota_escalation"));
        }
        for (path, value) in altered {
            let mut payload = queued.clone();
            *payload.pointer_mut(path).unwrap() = serde_json::json!(value);
            assert!(ladder.accepts(&payload).is_err(), "{reason}: {path} = {value}");
        }
    }
}
