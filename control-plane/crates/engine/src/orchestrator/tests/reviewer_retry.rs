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
    let ledger_id = format!("ledger-p058-{}", case.key);
    let policy_hash = format!("sha256:p058-{}", case.key);
    let run_id = RunId::new();
    let workflow_json = serde_json::json!({
        "workflow": {"id": case.workflow_id},
        "initial_state": "review",
        "states": {
            "review": {
                "label": "Review",
                "owner": "proposal_reviewer_product_owner",
                "type": "end"
            }
        }
    })
    .to_string();
    let catalog_json = serde_json::json!({
            "backend_profiles": {
                "claude_product_high": {"provider": "claude_acp", "model": "sonnet"},
                "lead_profile": {"provider": "claude_acp", "model": "sonnet"},
                "codex_architect_high": {"provider": "codex_acp", "model": "gpt-5.6"}
            },
            "permission_profiles": {"lead_perm": {}},
            "contracts": {"lead_contract": {"format": "json"}},
            "agents": [
                {
                    "id": "proposal_reviewer_product_owner",
                    "backend_profile": "claude_product_high",
                    "output_contract": "proposal_review_v1"
                },
                {
                    "id": "lead_orchestrator",
                    "system_role": "lead",
                    "backend_profile": "lead_profile",
                    "permission_profile": "lead_perm",
                    "lead_resolution_contract": "lead_contract"
                }
            ],
            "escalation_policies": [
                {
                    "policy_id": "reviewer_escalation",
                    "schema_version": "escalation_policy_v1",
                    "enabled_default": true,
                    "applies_to": {"backend_profile_id": "claude_product_high"},
                    "max_chain_attempts": 3,
                    "max_chain_wall_clock_seconds": case.deadline_seconds,
                    "triggers": ["contract_output_failure"],
                    "tiers": [
                        {"tier_id": "primary_retry", "kind": "same_backend_retry", "max_attempts": 1},
                        {"tier_id": "codex_tier", "kind": "backend_profile", "backend_profile_id": "codex_architect_high", "max_attempts": 1}
                    ]
                }
            ]
        }).to_string();
    let mut run = test_run(run_id);
    set_snapshot_quartet(&mut run, &workflow_json, &catalog_json);
    ideas::insert(pool, &test_idea(run.idea_id)).await.unwrap();
    runs::insert(pool, &run).await.unwrap();

    let stage_id = StageExecutionId::new();
    let stage = StageExecution {
        id: stage_id,
        run_id,
        stage_id: "review".into(),
        label: "review".into(),
        status: StageStatus::Running,
        iteration: 1,
        attempt_number: 1,
        started_at: Utc::now(),
        ..crate::test_records::stage_execution()
    };
    stages::insert(pool, &stage).await.unwrap();

    let failed_exec_id = AgentExecutionId::new();
    sqlx::query(
        r#"INSERT INTO agent_executions
               (id, stage_execution_id, agent_id, provider, provider_family, model, status,
                started_at, completed_at, owner_kind, owner_id,
                escalation_policy_id, escalation_policy_hash, escalation_tier_id,
                escalation_tier_kind_raw, escalation_trigger_raw, escalation_digest_version,
                escalation_ledger_id)
               VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'failed', ?7, ?8, 'stage_execution', ?2,
                       'reviewer_escalation', ?9, 'primary_retry',
                       'same_backend_retry', 'contract_output_failure',
                       'escalation_blocker_digest_v1', ?10)"#,
    )
    .bind(failed_exec_id.to_string())
    .bind(stage_id.to_string())
    .bind("proposal_reviewer_product_owner")
    .bind("claude_acp")
    .bind("claude")
    .bind("sonnet")
    .bind(Utc::now().to_rfc3339())
    .bind(Utc::now().to_rfc3339())
    .bind(&policy_hash)
    .bind(&ledger_id)
    .execute(pool)
    .await
    .unwrap();

    let now = Utc::now();
    let fixed_time = case
        .fixed_age_seconds
        .map(|age| now - Duration::seconds(age));
    let ledger_time = fixed_time.unwrap_or(now);
    escalation::insert_ledger(
        pool,
        &domain::escalation::EscalationLedger {
            id: ledger_id.clone(),
            run_id,
            stage_id: "review".into(),
            agent_id: "proposal_reviewer_product_owner".into(),
            policy_id: "reviewer_escalation".into(),
            policy_hash: policy_hash,
            status_raw: "active".into(),
            current_tier_id: Some("codex_tier".into()),
            current_tier_kind_raw: Some("backend_profile".into()),
            chain_attempt_index: 1,
            trigger_raw: Some("contract_output_failure".into()),
            created_at: ledger_time,
            updated_at: ledger_time,
            ..crate::test_records::escalation_ledger()
        },
    )
    .await
    .unwrap();
    escalation::insert_execution_metadata(
        pool,
        &domain::escalation::EscalationExecutionMetadata {
            agent_execution_id: failed_exec_id,
            escalation_ledger_id: ledger_id.clone(),
            tier_id: "primary_retry".into(),
            tier_kind_raw: "same_backend_retry".into(),
            tier_attempt_index: 0,
            trigger_raw: Some("contract_output_failure".into()),
            digest_version: Some("escalation_blocker_digest_v1".into()),
            capacity_probe_counter: case.capacity_probes,
            created_at: ledger_time,
            updated_at: ledger_time,
            would_select_tier_id: None,
            would_select_trigger_raw: None,
            would_select_decision_json: None,
        },
    )
    .await
    .unwrap();
    db::repos::work_items::enqueue(
        pool,
        &db::work_item::WorkItem {
            id: format!("p058-{}-invoke:{stage_id}:0", case.key),
            kind: db::work_item::WorkItemKind::InvokeAgent,
            payload_json: serde_json::json!({
                "run_id": run_id.to_string(),
                "stage_id": "review",
                "stage_execution_id": stage_id.to_string(),
                "agent_id": "proposal_reviewer_product_owner",
                "provider": "claude_acp",
                "backend_profile_id": "claude_product_high",
                "model": "sonnet",
                "p058_claimed": {
                    "agent_execution_id": failed_exec_id.to_string()
                }
            })
            .to_string(),
            status: db::work_item::WorkItemStatus::Completed,
            run_id: Some(run_id),
            stage_id: Some("review".into()),
            created_at: fixed_time.unwrap_or_else(Utc::now),
            scheduled_at: fixed_time.unwrap_or_else(Utc::now),
            attempt_count: 1,
            last_error: None,
        },
    )
    .await
    .unwrap();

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
