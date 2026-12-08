use super::*;
// boundary-no-op: Test fixtures preserve API authority and independently asserted retry outcomes.
#[derive(Clone, Copy)]
pub(super) enum ReviewCase<'a> {
    AutoContract,
    DurableTier { input_preflight_failure: bool },
    PausedTier,
    Budget(&'a reviewer_retry::EscalationPauseCase),
}

/// A frozen review attempt and its durable retry lineage, before scheduling.
/// Assertions and scheduler calls stay with each independent scenario.
pub(super) struct ReviewerScenario {
    pub(super) run: Run,
    pub(super) stage: StageExecution,
    pub(super) execution_id: AgentExecutionId,
}

impl ReviewerScenario {
    pub(super) async fn seed(pool: &SqlitePool, workflow_id: &str, case: ReviewCase<'_>) -> Self {
        let rich = matches!(
            case,
            ReviewCase::AutoContract | ReviewCase::DurableTier { .. }
        );
        let paused = matches!(case, ReviewCase::PausedTier);
        let budget = match &case {
            ReviewCase::Budget(case) => Some(*case),
            _ => None,
        };
        let workflow = serde_json::json!({
            "workflow": {"id": workflow_id},
            "initial_state": "review",
            "states": {"review": {"label": "Review", "owner": "proposal_reviewer_product_owner", "type": "end"}}
        });
        let mut profiles = serde_json::json!({
            "claude_product_high": {"provider": "claude_acp", "model": "sonnet"},
            "lead_profile": {"provider": "claude_acp", "model": "sonnet"}
        });
        if !paused {
            profiles["codex_architect_high"] =
                serde_json::json!({"provider": "codex_acp", "model": "gpt-5.6"});
        }
        if rich {
            profiles["claude_product_high"]["effort"] = serde_json::json!("medium");
            profiles["claude_product_high"]["max_turns"] = serde_json::json!(12);
            profiles["codex_architect_high"]["effort"] = serde_json::json!("xhigh");
            profiles["codex_architect_high"]["max_turns"] = serde_json::json!(16);
        }
        if matches!(case, ReviewCase::DurableTier { .. }) {
            profiles["lead_profile"]["effort"] = serde_json::json!("medium");
        }
        let mut catalog = serde_json::json!({
            "backend_profiles": profiles,
            "permission_profiles": {"lead_perm": {}},
            "contracts": {"lead_contract": {"format": "json"}},
            "agents": [
                {"id": "proposal_reviewer_product_owner", "backend_profile": "claude_product_high", "output_contract": "proposal_review_v1"},
                {"id": "lead_orchestrator", "system_role": "lead", "backend_profile": "lead_profile", "permission_profile": "lead_perm", "lead_resolution_contract": "lead_contract"}
            ]
        });
        if !matches!(case, ReviewCase::AutoContract) {
            let target = if paused {
                serde_json::json!({"tier_id": "human_pause", "kind": "pause"})
            } else {
                serde_json::json!({"tier_id": "codex_tier", "kind": "backend_profile", "backend_profile_id": "codex_architect_high", "max_attempts": 1})
            };
            catalog["escalation_policies"] = serde_json::json!([{
                "policy_id": "reviewer_escalation",
                "schema_version": "escalation_policy_v1",
                "enabled_default": true,
                "applies_to": {"backend_profile_id": "claude_product_high"},
                "max_chain_attempts": if paused {2} else {3},
                "max_chain_wall_clock_seconds": budget.map_or(1800, |case| case.deadline_seconds),
                "triggers": ["contract_output_failure"],
                "tiers": [{"tier_id": "primary_retry", "kind": "same_backend_retry", "max_attempts": 1}, target]
            }]);
        }
        let mut run = test_run(RunId::new());
        set_snapshot_quartet(&mut run, &workflow.to_string(), &catalog.to_string());
        ideas::insert(pool, &test_idea(run.idea_id)).await.unwrap();
        runs::insert(pool, &run).await.unwrap();
        if matches!(case, ReviewCase::DurableTier { .. }) {
            stages::insert(pool, &StageExecution {
                id: StageExecutionId::new(),
                run_id: run.id,
                stage_id: "review".into(),
                label: "review".into(),
                status: StageStatus::Failed,
                iteration: 1,
                attempt_number: 1,
                settlement_kind: Some(StageSettlementKind::Failed),
                started_at: Utc::now(),
                completed_at: Some(Utc::now()),
                retry_reason: Some("p058_escalation_retry:proposal_reviewer_product_owner:codex_tier:ledger-prior".into()),
                ..crate::test_records::stage_execution()
            }).await.unwrap();
        }
        let stage = StageExecution {
            id: StageExecutionId::new(),
            run_id: run.id,
            stage_id: "review".into(),
            label: "review".into(),
            status: StageStatus::Running,
            iteration: 1,
            attempt_number: if matches!(case, ReviewCase::DurableTier { .. }) {
                2
            } else {
                1
            },
            started_at: Utc::now(),
            ..crate::test_records::stage_execution()
        };
        stages::insert(pool, &stage).await.unwrap();
        let execution_id = AgentExecutionId::new();
        let ledger = match &case {
            ReviewCase::AutoContract => None,
            ReviewCase::DurableTier { .. } => Some((
                "ledger-p058-scheduler".to_owned(),
                "sha256:p058-test".to_owned(),
            )),
            ReviewCase::PausedTier => Some((
                "ledger-p058-pause".to_owned(),
                "sha256:p058-pause".to_owned(),
            )),
            ReviewCase::Budget(case) => Some((
                format!("ledger-p058-{}", case.key),
                format!("sha256:p058-{}", case.key),
            )),
        };
        let tier_id = if paused {
            "human_pause"
        } else {
            "primary_retry"
        };
        let tier_kind = if paused {
            "pause"
        } else {
            "same_backend_retry"
        };
        sqlx::query(
            "INSERT INTO agent_executions
             (id, stage_execution_id, agent_id, provider, provider_family, model, status,
              started_at, completed_at, owner_kind, owner_id,
              escalation_policy_id, escalation_policy_hash, escalation_tier_id,
              escalation_tier_kind_raw, escalation_trigger_raw, escalation_digest_version,
              escalation_ledger_id)
             VALUES (?1, ?2, 'proposal_reviewer_product_owner', 'claude_acp', 'claude',
                     'sonnet', 'failed', ?3, ?4, 'stage_execution', ?2,
                     ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
        )
        .bind(execution_id.to_string())
        .bind(stage.id.to_string())
        .bind(Utc::now().to_rfc3339())
        .bind(Utc::now().to_rfc3339())
        .bind(ledger.as_ref().map(|_| "reviewer_escalation"))
        .bind(ledger.as_ref().map(|(_, hash)| hash.as_str()))
        .bind(ledger.as_ref().map(|_| tier_id))
        .bind(ledger.as_ref().map(|_| tier_kind))
        .bind(ledger.as_ref().map(|_| "contract_output_failure"))
        .bind(ledger.as_ref().map(|_| "escalation_blocker_digest_v1"))
        .bind(ledger.as_ref().map(|(id, _)| id.as_str()))
        .execute(pool)
        .await
        .unwrap();
        if rich {
            let mut facts = AgentExecutionRuntimeFacts::defaults_for(execution_id, Utc::now());
            facts.failure_kind = Some(AgentFailureKind::MissingRequiredOutputs);
            facts.output_settlement = AgentOutputSettlement::MissingRequiredOutputs;
            if matches!(
                case,
                ReviewCase::DurableTier {
                    input_preflight_failure: true
                }
            ) {
                facts.failure_kind = Some(AgentFailureKind::Unknown);
                facts.output_settlement = AgentOutputSettlement::None;
                facts.supervision_classification = Some("input_context_preflight_failed".into());
                facts.runtime_preflight_provider_launched = Some(false);
            }
            agent_execution_runtime_facts::upsert(pool, &facts)
                .await
                .unwrap();
        }
        let fixed_time = budget
            .and_then(|case| case.fixed_age_seconds)
            .map(|age| Utc::now() - Duration::seconds(age));
        if let Some((id, hash)) = &ledger {
            let at = fixed_time.unwrap_or_else(Utc::now);
            escalation::insert_ledger(
                pool,
                &domain::escalation::EscalationLedger {
                    id: id.clone(),
                    run_id: run.id,
                    stage_id: "review".into(),
                    agent_id: "proposal_reviewer_product_owner".into(),
                    policy_id: "reviewer_escalation".into(),
                    policy_hash: hash.clone(),
                    status_raw: if paused { "paused" } else { "active" }.into(),
                    current_tier_id: Some(if paused { "human_pause" } else { "codex_tier" }.into()),
                    current_tier_kind_raw: Some(
                        if paused { "pause" } else { "backend_profile" }.into(),
                    ),
                    chain_attempt_index: if paused { 2 } else { 1 },
                    trigger_raw: Some("contract_output_failure".into()),
                    pause_reason_raw: paused.then(|| "escalation_chain_exhausted".into()),
                    operator_action_hint: paused
                        .then(|| "Extend the chain or accept terminal pause.".into()),
                    runbook_anchor: paused.then(|| "escalation/chain-exhausted".into()),
                    created_at: at,
                    updated_at: at,
                    ..crate::test_records::escalation_ledger()
                },
            )
            .await
            .unwrap();
            escalation::insert_execution_metadata(
                pool,
                &domain::escalation::EscalationExecutionMetadata {
                    agent_execution_id: execution_id,
                    escalation_ledger_id: id.clone(),
                    tier_id: tier_id.into(),
                    tier_kind_raw: tier_kind.into(),
                    tier_attempt_index: if paused { 1 } else { 0 },
                    trigger_raw: Some("contract_output_failure".into()),
                    digest_version: Some("escalation_blocker_digest_v1".into()),
                    capacity_probe_counter: budget.map_or(0, |case| case.capacity_probes),
                    created_at: at,
                    updated_at: at,
                    would_select_tier_id: None,
                    would_select_trigger_raw: None,
                    would_select_decision_json: None,
                },
            )
            .await
            .unwrap();
        }
        if !paused {
            let mut payload = serde_json::json!({
                "run_id": run.id.to_string(),
                "stage_id": "review",
                "stage_execution_id": stage.id.to_string(),
                "agent_id": "proposal_reviewer_product_owner",
                "provider": "claude_acp",
                "backend_profile_id": "claude_product_high",
                "model": "sonnet",
                "p058_claimed": {"agent_execution_id": execution_id.to_string()}
            });
            if rich {
                let stale = serde_json::json!({
                    "target_stage_execution_id": "stale-target-stage",
                    "source_stage_execution_id": "stale-source-stage",
                    "source_agent_execution_id": "stale-source-agent",
                    "source_work_item_id": "stale-source-work-item",
                    "retry_authority_id": "stale-retry-authority",
                    "effort": "medium",
                    "max_turns": 12,
                    "output_contract": "proposal_review_v1",
                    "task_outputs": ["proposal_review_po"]
                });
                payload
                    .as_object_mut()
                    .unwrap()
                    .extend(stale.as_object().unwrap().clone());
            }
            if matches!(case, ReviewCase::AutoContract) {
                payload["targeted_retry"] = serde_json::json!({"escalation": {"ledger_id": "ledger-p058-auto", "tier_id": "claude_writer_fallback"}});
            }
            let id = budget.map_or_else(
                || format!("p058-invoke:{}:0", stage.id),
                |case| format!("p058-{}-invoke:{}:0", case.key, stage.id),
            );
            work_items::enqueue(
                pool,
                &WorkItem {
                    id,
                    kind: WorkItemKind::InvokeAgent,
                    payload_json: payload.to_string(),
                    status: WorkItemStatus::Completed,
                    run_id: Some(run.id),
                    stage_id: Some("review".into()),
                    created_at: fixed_time.unwrap_or_else(Utc::now),
                    scheduled_at: fixed_time.unwrap_or_else(Utc::now),
                    attempt_count: 1,
                    last_error: None,
                },
            )
            .await
            .unwrap();
        }
        Self {
            run,
            stage,
            execution_id,
        }
    }
}
