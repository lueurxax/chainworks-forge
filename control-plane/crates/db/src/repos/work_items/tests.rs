use super::fixtures::*;
use super::*;
use chrono::Duration;

async fn test_pool() -> SqlitePool {
    let pool = crate::pool::create_pool("sqlite::memory:")
        .await
        .expect("in-memory pool");
    crate::writer::register_shared_writer(
        &pool,
        std::sync::Arc::new(crate::writer::DbWriter::new(pool.clone())),
    )
    .await
    .expect("register shared writer");
    pool
}

#[tokio::test]
async fn terminal_invoke_recovery_short_circuits_without_running_invoke_items() {
    let pool = test_pool().await;

    let completed = complete_running_invoke_agents_with_terminal_valid_outputs_on_startup(
        &pool,
        "test_empty_running_invoke_recovery",
    )
    .await
    .expect("empty running-invoke recovery should succeed");

    assert_eq!(completed, 0);
}

#[tokio::test]
async fn terminal_preclaim_settlement_short_circuits_without_running_agent_execution() {
    let pool = test_pool().await;

    let settled = settle_terminal_preclaimed_invoke_agent_executions(&pool, Utc::now())
        .await
        .expect("empty terminal preclaim settlement should succeed");

    assert_eq!(settled, 0);
}

#[tokio::test]
async fn pending_invoke_selection_keeps_fractional_due_items_and_defers_future_items() {
    let pool = test_pool().await;
    let now = DateTime::parse_from_rfc3339("2026-08-10T06:30:10.500Z")
        .expect("fixed timestamp")
        .with_timezone(&Utc);
    let items = [
        ("due-fractional", now - Duration::milliseconds(1_100)),
        ("future-fractional", now + Duration::milliseconds(500)),
    ];

    for (id, scheduled_at) in items {
        enqueue(
            &pool,
            &WorkItem {
                id: id.to_string(),
                kind: WorkItemKind::InvokeAgent,
                payload_json: "{}".to_string(),
                status: WorkItemStatus::Pending,
                run_id: None,
                stage_id: None,
                created_at: now,
                scheduled_at,
                attempt_count: 0,
                last_error: None,
            },
        )
        .await
        .expect("enqueue pending invoke item");
    }

    let selected = select_pending_invoke_agents_for_start(&pool, now, 16)
        .await
        .expect("select due InvokeAgent work items");
    assert_eq!(
        selected
            .iter()
            .map(|item| item.id.as_str())
            .collect::<Vec<_>>(),
        vec!["due-fractional"]
    );
}

#[tokio::test]
async fn invoke_agent_failure_enqueues_advance_run_for_fan_in() {
    let pool = test_pool().await;
    let run_id = RunId::new();
    let now = Utc::now();
    enqueue(
        &pool,
        &running_invoke(
            "invoke-startup-failed",
            run_id,
            "review",
            now,
            serde_json::json!({
                "run_id": run_id.to_string(),
                "stage_id": "review",
            })
            .to_string(),
        ),
    )
    .await
    .expect("insert running invoke work item");

    fail(&pool, "invoke-startup-failed", "xcode_target_not_found")
        .await
        .expect("fail invoke work item");

    let items = list_by_run(&pool, run_id).await.expect("list by run");
    let failed = items
        .iter()
        .find(|item| item.id == "invoke-startup-failed")
        .expect("failed invoke item");
    assert_eq!(failed.status, WorkItemStatus::Failed);
    assert_eq!(failed.last_error.as_deref(), Some("xcode_target_not_found"));

    let advance = items
        .iter()
        .find(|item| item.id == "advance-after-invoke:invoke-startup-failed")
        .expect("post-failure advance");
    assert_eq!(advance.kind, WorkItemKind::AdvanceRun);
    assert_eq!(advance.status, WorkItemStatus::Pending);
    assert_eq!(advance.stage_id, None);

    let payload: serde_json::Value =
        serde_json::from_str(&advance.payload_json).expect("advance payload");
    assert_eq!(payload["run_id"], run_id.to_string());
    assert_eq!(payload["reason"], "invoke_agent_failed");
    assert_eq!(
        payload["failed_invoke_work_item_id"],
        "invoke-startup-failed"
    );
}

#[tokio::test]
async fn complete_running_invoke_requires_valid_runtime_facts_before_mutation() {
    let pool = test_pool().await;
    let run_id = RunId::new();
    let stage_execution_id = StageExecutionId::new();
    let agent_execution_id = AgentExecutionId::new();
    let now = Utc::now();
    let now_str = now.to_rfc3339();

    RunSeed::new("idea-complete-guard", "complete guard")
        .insert(&pool, run_id, &now_str)
        .await;
    insert_running_stage(
        &pool,
        run_id,
        stage_execution_id,
        ("implement", "Implement"),
        1_i64,
        1_i64,
        &now_str,
    )
    .await;
    insert_codex_agent(
        &pool,
        agent_execution_id,
        stage_execution_id,
        "code_writer",
        AgentStatus::Running,
        &now_str,
    )
    .await;

    let claim_key = domain::artifact_contracts::ArtifactSourceGenerationClaimKey {
        run_id,
        owner_kind: domain::mediation::OwnerKind::StageExecution,
        owner_id: stage_execution_id.to_string(),
        stage_execution_id: Some(stage_execution_id),
        agent_execution_id,
        source_work_item_id: "invoke-no-valid-facts".to_string(),
    };
    crate::repos::artifact_contracts::insert_source_generation_claim(
        &pool,
        domain::artifact_contracts::ArtifactSourceGenerationClaim {
            key: claim_key.clone(),
            current_session_generation_id: Some(uuid::Uuid::new_v4().to_string()),
            claim_state: ArtifactSourceClaimState::Active,
            superseding_work_item_id: None,
            superseded_by_agent_execution_id: None,
            supersession_journal_id: None,
            superseded_at: None,
            closed_at: None,
            created_at: now,
            updated_at: now,
        },
    )
    .await
    .expect("insert active source claim");
    enqueue(
        &pool,
        &running_invoke(
            "invoke-no-valid-facts",
            run_id,
            "implement",
            now,
            serde_json::json!({
                "run_id": run_id.to_string(),
                "stage_id": "implement",
                "stage_execution_id": stage_execution_id.to_string(),
                "p058_claimed": {
                    "agent_execution_id": agent_execution_id.to_string(),
                    "session_generation_id": uuid::Uuid::new_v4().to_string()
                }
            })
            .to_string(),
        ),
    )
    .await
    .expect("insert running invoke work item");

    let error = complete(&pool, "invoke-no-valid-facts").await.unwrap_err();
    assert!(error
        .to_string()
        .contains("do not prove the same run owner with valid required outputs"));

    let item = find_by_id(&pool, "invoke-no-valid-facts")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(item.status, WorkItemStatus::Running);
    assert!(
        find_by_id(&pool, "advance-after-invoke:invoke-no-valid-facts")
            .await
            .unwrap()
            .is_none()
    );
    let agent_status: String =
        sqlx::query_scalar("SELECT status FROM agent_executions WHERE id = ?1")
            .bind(agent_execution_id.to_string())
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(agent_status, AgentStatus::Running.to_string());
    let claim = crate::repos::artifact_contracts::load_source_generation_claim(&pool, &claim_key)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(claim.claim_state, ArtifactSourceClaimState::Active);
    assert!(claim.closed_at.is_none());
}

#[tokio::test]
async fn complete_running_invoke_accepts_valid_runtime_facts_with_closed_source_claim() {
    let pool = test_pool().await;
    let run_id = RunId::new();
    let stage_execution_id = StageExecutionId::new();
    let agent_execution_id = AgentExecutionId::new();
    let now = Utc::now();
    let now_str = now.to_rfc3339();

    RunSeed::new("idea-complete-closed-claim", "complete closed claim")
        .insert(&pool, run_id, &now_str)
        .await;
    insert_running_stage(
        &pool,
        run_id,
        stage_execution_id,
        ("implement", "Implement"),
        1_i64,
        1_i64,
        &now_str,
    )
    .await;
    insert_codex_agent(
        &pool,
        agent_execution_id,
        stage_execution_id,
        "code_writer",
        AgentStatus::Running,
        &now_str,
    )
    .await;

    let mut facts =
        domain::agent::AgentExecutionRuntimeFacts::defaults_for(agent_execution_id, now);
    facts.output_settlement =
        domain::agent::AgentOutputSettlement::ValidOutputsFromCompletedExecution;
    facts.valid_required_outputs = true;
    crate::repos::agent_execution_runtime_facts::upsert(&pool, &facts)
        .await
        .expect("insert runtime facts");

    let claim_key = domain::artifact_contracts::ArtifactSourceGenerationClaimKey {
        run_id,
        owner_kind: domain::mediation::OwnerKind::StageExecution,
        owner_id: stage_execution_id.to_string(),
        stage_execution_id: Some(stage_execution_id),
        agent_execution_id,
        source_work_item_id: "invoke-valid-closed-claim".to_string(),
    };
    crate::repos::artifact_contracts::insert_source_generation_claim(
        &pool,
        closed_claim(claim_key.clone(), uuid::Uuid::new_v4().to_string(), now),
    )
    .await
    .expect("insert closed source claim");
    enqueue(
        &pool,
        &running_invoke(
            "invoke-valid-closed-claim",
            run_id,
            "implement",
            now,
            serde_json::json!({
                "run_id": run_id.to_string(),
                "stage_id": "implement",
                "stage_execution_id": stage_execution_id.to_string(),
                "p058_claimed": {
                    "agent_execution_id": agent_execution_id.to_string(),
                    "session_generation_id": uuid::Uuid::new_v4().to_string()
                }
            })
            .to_string(),
        ),
    )
    .await
    .expect("insert running invoke work item");

    complete(&pool, "invoke-valid-closed-claim")
        .await
        .expect("closed same-owner source claim with valid facts completes");

    let item = find_by_id(&pool, "invoke-valid-closed-claim")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(item.status, WorkItemStatus::Completed);
    assert!(
        find_by_id(&pool, "advance-after-invoke:invoke-valid-closed-claim")
            .await
            .unwrap()
            .is_some()
    );
    let agent_status: String =
        sqlx::query_scalar("SELECT status FROM agent_executions WHERE id = ?1")
            .bind(agent_execution_id.to_string())
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(agent_status, AgentStatus::Completed.to_string());
    let claim = crate::repos::artifact_contracts::load_source_generation_claim(&pool, &claim_key)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(claim.claim_state, ArtifactSourceClaimState::Closed);
    assert!(claim.closed_at.is_some());
}

#[tokio::test]
async fn complete_running_invoke_repairs_valid_required_outputs_from_verified_generation() {
    let pool = test_pool().await;
    let run_id = RunId::new();
    let stage_execution_id = StageExecutionId::new();
    let agent_execution_id = AgentExecutionId::new();
    let artifact_id = domain::ids::ArtifactId::new();
    let now = Utc::now();
    let now_str = now.to_rfc3339();
    let work_item_id = "invoke-valid-generation-repairs-facts";

    RunSeed::new("idea-valid-generation-repair", "valid generation repair")
        .insert(&pool, run_id, &now_str)
        .await;
    insert_running_stage(
        &pool,
        run_id,
        stage_execution_id,
        ("implementation_review", "Implementation Review"),
        1_i64,
        1_i64,
        &now_str,
    )
    .await;
    insert_codex_agent(
        &pool,
        agent_execution_id,
        stage_execution_id,
        "lead_orchestrator",
        AgentStatus::Completed,
        &now_str,
    )
    .await;

    let mut facts =
        domain::agent::AgentExecutionRuntimeFacts::defaults_for(agent_execution_id, now);
    facts.output_settlement =
        domain::agent::AgentOutputSettlement::ValidOutputsFromCompletedExecution;
    facts.valid_required_outputs = false;
    crate::repos::agent_execution_runtime_facts::upsert(&pool, &facts)
        .await
        .expect("insert contradictory runtime facts");

    sqlx::query(
        r#"INSERT INTO artifacts
           (id, run_id, stage_id, agent_id, name, contract_id, format, file_path,
            provider, created_at, report_kind, report_version, agent_execution_id)
           VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)"#,
    )
    .bind(artifact_id.to_string())
    .bind(run_id.to_string())
    .bind("implementation_review")
    .bind("lead_orchestrator")
    .bind("implementation_review_summary")
    .bind("implementation_review_summary_v1")
    .bind("json")
    .bind("/tmp/artifacts/review/implementation-summary.json")
    .bind("codex")
    .bind(&now_str)
    .bind("implementation_review_summary")
    .bind(1_i64)
    .bind(agent_execution_id.to_string())
    .execute(&pool)
    .await
    .expect("insert artifact");
    sqlx::query(
        r#"INSERT INTO artifact_contract_generations
           (generation_id, run_id, artifact_id, contract_id, canonical_path, raw_path,
            raw_status, canonical_status, source_agent_execution_id, source_stage_execution_id,
            source_session_generation_id, source_work_item_id, output_settlement,
            source_generation_verified, valid, partial, warnings_json,
            validation_errors_json, canonical_dimensions_json, created_at)
           VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20)"#,
    )
    .bind(format!("{agent_execution_id}:{artifact_id}"))
    .bind(run_id.to_string())
    .bind(artifact_id.to_string())
    .bind("implementation_review_summary_v1")
    .bind("implementation_review_summary")
    .bind("/tmp/artifacts/review/implementation-summary.json")
    .bind("release_evidence_blocked")
    .bind("release_evidence_blocked")
    .bind(agent_execution_id.to_string())
    .bind(stage_execution_id.to_string())
    .bind("session-generation")
    .bind(work_item_id)
    .bind(domain::agent::AgentOutputSettlement::ValidOutputsFromCompletedExecution.to_string())
    .bind(1_i64)
    .bind(1_i64)
    .bind(0_i64)
    .bind("[]")
    .bind("[]")
    .bind("{}")
    .bind(&now_str)
    .execute(&pool)
    .await
    .expect("insert verified contract generation");

    let claim_key = domain::artifact_contracts::ArtifactSourceGenerationClaimKey {
        run_id,
        owner_kind: domain::mediation::OwnerKind::StageExecution,
        owner_id: stage_execution_id.to_string(),
        stage_execution_id: Some(stage_execution_id),
        agent_execution_id,
        source_work_item_id: work_item_id.to_string(),
    };
    crate::repos::artifact_contracts::insert_source_generation_claim(
        &pool,
        closed_claim(claim_key, "session-generation".to_string(), now),
    )
    .await
    .expect("insert closed source claim");
    enqueue(
        &pool,
        &running_invoke(
            work_item_id,
            run_id,
            "implementation_review",
            now,
            serde_json::json!({
                "run_id": run_id.to_string(),
                "stage_id": "implementation_review",
                "stage_execution_id": stage_execution_id.to_string(),
                "p058_claimed": {
                    "agent_execution_id": agent_execution_id.to_string(),
                    "session_generation_id": "session-generation"
                }
            })
            .to_string(),
        ),
    )
    .await
    .expect("insert running invoke work item");

    complete(&pool, work_item_id)
        .await
        .expect("verified generation repairs facts and completes work item");

    let item = find_by_id(&pool, work_item_id).await.unwrap().unwrap();
    assert_eq!(item.status, WorkItemStatus::Completed);
    let valid_required_outputs: i64 = sqlx::query_scalar(
        "SELECT valid_required_outputs FROM agent_execution_runtime_facts WHERE agent_execution_id = ?1",
    )
    .bind(agent_execution_id.to_string())
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(valid_required_outputs, 1);
}

#[tokio::test]
async fn p082_complete_running_invoke_rejects_valid_facts_from_foreign_run_owner() {
    let pool = test_pool().await;
    let foreign_run_id = RunId::new();
    let local_run_id = RunId::new();
    let foreign_stage_execution_id = StageExecutionId::new();
    let local_stage_execution_id = StageExecutionId::new();
    let foreign_agent_execution_id = AgentExecutionId::new();
    let now = Utc::now();
    let now_str = now.to_rfc3339();

    for (idea_id, run_id) in [
        ("idea-foreign-owner", foreign_run_id),
        ("idea-local-owner", local_run_id),
    ] {
        RunSeed::new(idea_id, idea_id)
            .insert(&pool, run_id, &now_str)
            .await;
    }

    for (stage_execution_id, run_id) in [
        (foreign_stage_execution_id, foreign_run_id),
        (local_stage_execution_id, local_run_id),
    ] {
        insert_running_stage(
            &pool,
            run_id,
            stage_execution_id,
            ("implement", "Implement"),
            1_i64,
            1_i64,
            &now_str,
        )
        .await;
    }

    insert_codex_agent(
        &pool,
        foreign_agent_execution_id,
        foreign_stage_execution_id,
        "code_writer",
        AgentStatus::Completed,
        &now_str,
    )
    .await;

    let mut facts =
        domain::agent::AgentExecutionRuntimeFacts::defaults_for(foreign_agent_execution_id, now);
    facts.output_settlement =
        domain::agent::AgentOutputSettlement::ValidOutputsFromCompletedExecution;
    facts.valid_required_outputs = true;
    crate::repos::agent_execution_runtime_facts::upsert(&pool, &facts)
        .await
        .expect("insert foreign runtime facts");

    enqueue(
        &pool,
        &running_invoke(
            "invoke-foreign-owner-spoof",
            local_run_id,
            "implement",
            now,
            serde_json::json!({
                "run_id": local_run_id.to_string(),
                "stage_id": "implement",
                "stage_execution_id": local_stage_execution_id.to_string(),
                "p058_claimed": {
                    "agent_execution_id": foreign_agent_execution_id.to_string()
                }
            })
            .to_string(),
        ),
    )
    .await
    .expect("insert local running invoke item");

    let err = complete(&pool, "invoke-foreign-owner-spoof")
        .await
        .expect_err("foreign execution facts must not complete local work item");
    assert!(
        err.to_string().contains("same run owner"),
        "completion guard must name owner mismatch; got: {err}"
    );
    let item = find_by_id(&pool, "invoke-foreign-owner-spoof")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(item.status, WorkItemStatus::Running);
}

#[tokio::test]
async fn p082_startup_failure_recovery_rejects_terminal_failed_foreign_run_owner() {
    let pool = test_pool().await;
    let foreign_run_id = RunId::new();
    let local_run_id = RunId::new();
    let foreign_stage_execution_id = StageExecutionId::new();
    let local_stage_execution_id = StageExecutionId::new();
    let foreign_agent_execution_id = AgentExecutionId::new();
    let now = Utc::now();
    let now_str = now.to_rfc3339();

    for (idea_id, run_id) in [
        ("idea-foreign-failed-owner", foreign_run_id),
        ("idea-local-failed-owner", local_run_id),
    ] {
        RunSeed::new(idea_id, idea_id)
            .insert(&pool, run_id, &now_str)
            .await;
    }

    for (stage_execution_id, run_id) in [
        (foreign_stage_execution_id, foreign_run_id),
        (local_stage_execution_id, local_run_id),
    ] {
        insert_running_stage(
            &pool,
            run_id,
            stage_execution_id,
            ("implement", "Implement"),
            1_i64,
            1_i64,
            &now_str,
        )
        .await;
    }

    insert_codex_agent(
        &pool,
        foreign_agent_execution_id,
        foreign_stage_execution_id,
        "code_writer",
        AgentStatus::Failed,
        &now_str,
    )
    .await;

    let mut facts =
        domain::agent::AgentExecutionRuntimeFacts::defaults_for(foreign_agent_execution_id, now);
    facts.output_settlement = domain::agent::AgentOutputSettlement::MissingRequiredOutputs;
    facts.valid_required_outputs = false;
    crate::repos::agent_execution_runtime_facts::upsert(&pool, &facts)
        .await
        .expect("insert foreign runtime facts");

    enqueue(
        &pool,
        &running_invoke(
            "invoke-foreign-failed-owner-spoof",
            local_run_id,
            "implement",
            now,
            serde_json::json!({
                "run_id": local_run_id.to_string(),
                "stage_id": "implement",
                "stage_execution_id": local_stage_execution_id.to_string(),
                "p058_claimed": {
                    "agent_execution_id": foreign_agent_execution_id.to_string()
                }
            })
            .to_string(),
        ),
    )
    .await
    .expect("insert local running invoke item");

    let failed = fail_running_invoke_agents_with_terminal_failed_outputs_on_startup(
        &pool,
        "startup_repair_terminal_agent_missing_outputs",
    )
    .await
    .expect("startup failure recovery should ignore foreign owner");
    assert_eq!(
        failed, 0,
        "P082: foreign failed agent execution must not fail local running InvokeAgent work"
    );
    assert!(
        !running_invoke_agent_has_terminal_failed_outputs(
            &pool,
            "invoke-foreign-failed-owner-spoof"
        )
        .await
        .expect("check terminal failed foreign owner"),
        "P082: single-item terminal failed check must also reject foreign owner evidence"
    );

    let item = find_by_id(&pool, "invoke-foreign-failed-owner-spoof")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(item.status, WorkItemStatus::Running);
    assert!(
        find_by_id(
            &pool,
            "advance-after-invoke:invoke-foreign-failed-owner-spoof"
        )
        .await
        .unwrap()
        .is_none(),
        "P082: ignored foreign owner evidence must not enqueue AdvanceRun"
    );
}

#[tokio::test]
async fn superseded_targeted_retry_invoke_falls_back_to_run_scoped_advance_payload() {
    let pool = test_pool().await;
    let run_id = RunId::new();
    let stage_execution_id = StageExecutionId::new();
    let agent_execution_id = AgentExecutionId::new();
    let retry_authority_id = format!("p091-retry-authority:{stage_execution_id}");
    let now = Utc::now();

    let idea_id = format!("idea-superseded-targeted-{run_id}");
    RunSeed {
        body: "Regression fixture",
        workflow_id: "wf-superseded-targeted",
        workflow_title: "Superseded Targeted",
        ..RunSeed::new(&idea_id, "Superseded targeted retry")
    }
    .insert(&pool, run_id, &now.to_rfc3339())
    .await;
    insert_running_stage(
        &pool,
        run_id,
        stage_execution_id,
        ("proposal_review", "Proposal Review"),
        1,
        1,
        &now.to_rfc3339(),
    )
    .await;
    sqlx::query(
        r#"INSERT INTO agent_executions
           (id, stage_execution_id, agent_id, provider, model, status, started_at)
           VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)"#,
    )
    .bind(agent_execution_id.to_string())
    .bind(stage_execution_id.to_string())
    .bind("proposal_reviewer_macos")
    .bind("claude_acp")
    .bind("opus")
    .bind(AgentStatus::Failed.to_string())
    .bind(now.to_rfc3339())
    .execute(&pool)
    .await
    .expect("insert agent execution");
    sqlx::query(
        r#"INSERT INTO retry_stage_execution_authorities
           (id, run_id, stage_id, target_stage_execution_id, entry_kind,
            source_invoke_work_item_id, source_agent_execution_id, authority_state,
            created_at, updated_at, terminal_reason)
           VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)"#,
    )
    .bind(&retry_authority_id)
    .bind(run_id.to_string())
    .bind("proposal_review")
    .bind(stage_execution_id.to_string())
    .bind("targeted_agent_retry")
    .bind("source-invoke")
    .bind(agent_execution_id.to_string())
    .bind("superseded")
    .bind(now.to_rfc3339())
    .bind(now.to_rfc3339())
    .bind("superseded_by_new_targeted_retry")
    .execute(&pool)
    .await
    .expect("insert superseded retry authority");

    let source_payload = serde_json::json!({
        "run_id": run_id.to_string(),
        "stage_id": "proposal_review",
        "stage_execution_id": stage_execution_id.to_string(),
        "retry_authority_id": retry_authority_id,
        "targeted_retry": {
            "retry_authority_id": retry_authority_id,
            "target_stage_execution_id": stage_execution_id.to_string()
        },
        "p058_claimed": {
            "agent_execution_id": agent_execution_id.to_string(),
            "artifact_claim_key": {
                "stage_execution_id": stage_execution_id.to_string()
            }
        }
    });
    let mut tx =
        crate::pool::begin_immediate_with_retry(&pool, "test.superseded_targeted_retry_fallback")
            .await
            .unwrap();
    let (payload_json, target_stage_id) = build_post_invoke_advance_payload_tx(
        &mut tx,
        &run_id.to_string(),
        "invoke_agent_failed",
        "failed_invoke_work_item_id",
        "obsolete-targeted-invoke",
        &source_payload.to_string(),
    )
    .await
    .expect("build post-invoke advance payload");
    tx.commit().await.unwrap();

    assert_eq!(target_stage_id, None);
    let payload: serde_json::Value = serde_json::from_str(&payload_json).expect("advance payload");
    assert_eq!(payload["run_id"], run_id.to_string());
    assert_eq!(payload["reason"], "invoke_agent_failed");
    assert!(payload.get("retry_authority_id").is_none());
    assert!(payload.get("target_stage_execution_id").is_none());
    assert_eq!(
        payload["failed_invoke_work_item_id"],
        "obsolete-targeted-invoke"
    );

    enqueue(
        &pool,
        &running_invoke(
            "obsolete-targeted-invoke",
            run_id,
            "proposal_review",
            now,
            source_payload.to_string(),
        ),
    )
    .await
    .expect("insert obsolete running invoke");

    let failed = fail_running_invoke_agents_with_terminal_failed_outputs_on_startup(
        &pool,
        "startup_repair_terminal_agent_missing_outputs",
    )
    .await
    .expect("fail obsolete running invoke");

    assert_eq!(failed, 1);
    let item = find_by_id(&pool, "obsolete-targeted-invoke")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(item.status, WorkItemStatus::Failed);
    let advance = find_by_id(&pool, "advance-after-invoke:obsolete-targeted-invoke")
        .await
        .unwrap()
        .expect("post-failure advance");
    assert_eq!(advance.status, WorkItemStatus::Pending);
    assert_eq!(advance.stage_id, None);
}

#[tokio::test]
async fn p091_authority_scoped_advance_cancel_does_not_touch_siblings() {
    let pool = test_pool().await;
    let run_id = RunId::new();
    let target = StageExecutionId::new();
    let sibling_target = StageExecutionId::new();
    let now = Utc::now();
    for (id, authority, stage_execution_id) in [
        ("advance-target", "auth-target", target),
        ("advance-sibling", "auth-sibling", sibling_target),
    ] {
        enqueue(
            &pool,
            &WorkItem {
                status: WorkItemStatus::Running,
                stage_id: Some("implement".to_string()),
                ..advance_item(
                    id,
                    run_id,
                    now,
                    serde_json::json!({
                        "schema_version": "advance_run_payload.v1",
                        "run_id": run_id.to_string(),
                        "stage_id": "implement",
                        "target_stage_execution_id": stage_execution_id.to_string(),
                        "retry_authority_id": authority,
                        "enqueue_reason": "retry_stage",
                        "reason": "operator_full_stage_retry",
                    })
                    .to_string(),
                )
            },
        )
        .await
        .expect("insert advance");
    }
    enqueue(
        &pool,
        &WorkItem {
            stage_id: Some("implement".to_string()),
            ..advance_item(
                "advance-malformed-targeted",
                run_id,
                now,
                serde_json::json!({
                    "schema_version": "advance_run_payload.v1",
                    "run_id": run_id.to_string(),
                    "stage_id": "implement",
                    "retry_authority_id": "auth-target",
                    "enqueue_reason": "retry_stage",
                    "reason": "operator_full_stage_retry",
                })
                .to_string(),
            )
        },
    )
    .await
    .expect("insert malformed targeted advance");

    let mut tx = crate::pool::begin_immediate_with_retry(&pool, "p091-test-cancel")
        .await
        .unwrap();
    let cancelled = cancel_pending_or_running_advance_by_retry_authority_tx(
        &mut tx,
        run_id,
        "auth-target",
        target,
        now,
        "targeted_cancel",
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();

    assert_eq!(cancelled, 1);
    assert_eq!(
        find_by_id(&pool, "advance-target")
            .await
            .unwrap()
            .unwrap()
            .status,
        WorkItemStatus::Cancelled
    );
    assert_eq!(
        find_by_id(&pool, "advance-sibling")
            .await
            .unwrap()
            .unwrap()
            .status,
        WorkItemStatus::Running
    );
    let malformed = find_by_id(&pool, "advance-malformed-targeted")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(malformed.status, WorkItemStatus::Failed);
    assert_eq!(
        malformed.last_error.as_deref(),
        Some("advance_run_payload_missing_target_for_authority")
    );
}

#[tokio::test]
async fn p091_claim_next_quarantines_malformed_typed_advance_and_claims_next() {
    let pool = test_pool().await;
    let run_id = RunId::new();
    let now = DateTime::parse_from_rfc3339("2024-01-01T00:00:00Z")
        .unwrap()
        .with_timezone(&Utc);
    enqueue(
        &pool,
        &WorkItem {
            stage_id: Some("implement".to_string()),
            ..advance_item(
                "advance-malformed-first",
                run_id,
                now,
                serde_json::json!({
                    "schema_version": "advance_run_payload.v1",
                    "run_id": run_id.to_string(),
                    "stage_id": "implement",
                    "retry_authority_id": "auth-target",
                    "enqueue_reason": "retry_stage",
                })
                .to_string(),
            )
        },
    )
    .await
    .unwrap();
    enqueue(
        &pool,
        &advance_item(
            "advance-valid-next",
            run_id,
            now + Duration::milliseconds(1),
            serde_json::json!({
                "run_id": run_id.to_string(),
                "reason": "startup_catchup",
            })
            .to_string(),
        ),
    )
    .await
    .unwrap();

    let claimed = claim_next(&pool).await.unwrap().unwrap();
    assert_eq!(claimed.id, "advance-valid-next");
    assert_eq!(claimed.status, WorkItemStatus::Running);
    let malformed = find_by_id(&pool, "advance-malformed-first")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(malformed.status, WorkItemStatus::Failed);
    assert_eq!(
        malformed.last_error.as_deref(),
        Some("advance_run_payload_missing_target_for_authority")
    );
}

#[tokio::test]
async fn p091_claim_next_quarantines_source_work_item_only_retry_advance() {
    let pool = test_pool().await;
    let run_id = RunId::new();
    let now = DateTime::parse_from_rfc3339("2024-01-01T00:00:00Z")
        .unwrap()
        .with_timezone(&Utc);
    enqueue(
        &pool,
        &WorkItem {
            stage_id: Some("implement".to_string()),
            ..advance_item(
                "advance-source-only-first",
                run_id,
                now,
                serde_json::json!({
                    "schema_version": "advance_run_payload.v1",
                    "run_id": run_id.to_string(),
                    "stage_id": "implement",
                    "source_work_item_id": "advance-source-only-first",
                    "enqueue_reason": "retry_stage",
                })
                .to_string(),
            )
        },
    )
    .await
    .unwrap();
    enqueue(
        &pool,
        &advance_item(
            "advance-legacy-after-source-only",
            run_id,
            now + Duration::milliseconds(1),
            serde_json::json!({
                "run_id": run_id.to_string(),
                "reason": "startup_catchup",
            })
            .to_string(),
        ),
    )
    .await
    .unwrap();

    let claimed = claim_next(&pool).await.unwrap().unwrap();
    assert_eq!(claimed.id, "advance-legacy-after-source-only");
    let malformed = find_by_id(&pool, "advance-source-only-first")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(malformed.status, WorkItemStatus::Failed);
    assert_eq!(
        malformed.last_error.as_deref(),
        Some("advance_run_payload_target_required")
    );
}

#[tokio::test]
async fn p091_run_scoped_requeue_skips_targeted_and_quarantines_malformed() {
    let pool = test_pool().await;
    let run_id = RunId::new();
    let target = StageExecutionId::new();
    let now = Utc::now();
    for item in [
        WorkItem {
            status: WorkItemStatus::Running,
            ..advance_item(
                "advance-legacy",
                run_id,
                now,
                serde_json::json!({
                    "run_id": run_id.to_string(),
                    "reason": "startup_catchup",
                })
                .to_string(),
            )
        },
        WorkItem {
            status: WorkItemStatus::Running,
            stage_id: Some("implement".to_string()),
            ..advance_item(
                "advance-targeted",
                run_id,
                now,
                serde_json::json!({
                    "schema_version": "advance_run_payload.v1",
                    "run_id": run_id.to_string(),
                    "stage_id": "implement",
                    "target_stage_execution_id": target.to_string(),
                    "retry_authority_id": "auth-target",
                    "enqueue_reason": "retry_stage",
                })
                .to_string(),
            )
        },
        WorkItem {
            status: WorkItemStatus::Running,
            stage_id: Some("implement".to_string()),
            ..advance_item(
                "advance-malformed",
                run_id,
                now,
                serde_json::json!({
                    "schema_version": "advance_run_payload.v1",
                    "run_id": run_id.to_string(),
                    "stage_id": "implement",
                    "retry_authority_id": "auth-target",
                    "enqueue_reason": "retry_stage",
                })
                .to_string(),
            )
        },
    ] {
        enqueue(&pool, &item).await.unwrap();
    }

    let mut tx = crate::pool::begin_immediate_with_retry(&pool, "p091-test-requeue")
        .await
        .unwrap();
    let requeued = requeue_running_advance_by_run_tx(
        &mut tx,
        run_id,
        now + Duration::seconds(1),
        "startup_repair_abandoned_advance_run",
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();

    assert_eq!(requeued, 1);
    assert_eq!(
        find_by_id(&pool, "advance-legacy")
            .await
            .unwrap()
            .unwrap()
            .status,
        WorkItemStatus::Pending
    );
    assert_eq!(
        find_by_id(&pool, "advance-targeted")
            .await
            .unwrap()
            .unwrap()
            .status,
        WorkItemStatus::Running
    );
    let malformed = find_by_id(&pool, "advance-malformed")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(malformed.status, WorkItemStatus::Failed);
    assert_eq!(
        malformed.last_error.as_deref(),
        Some("advance_run_payload_missing_target_for_authority")
    );
}

#[tokio::test]
async fn watchdog_requeues_stale_legacy_and_targeted_advance_items() {
    let pool = test_pool().await;
    let run_id = RunId::new();
    let target = StageExecutionId::new();
    let stale = Utc::now() - Duration::minutes(10);
    let fresh = Utc::now();
    RunSeed {
        body: "Watchdog",
        workflow_id: "wf-watchdog",
        workflow_title: "Watchdog",
        ..RunSeed::new("idea-watchdog-advance", "Watchdog advance")
    }
    .insert(&pool, run_id, &stale.to_rfc3339())
    .await;
    insert_running_stage(
        &pool,
        run_id,
        target,
        ("implement", "Implement"),
        0_i64,
        1_i64,
        &stale.to_rfc3339(),
    )
    .await;
    sqlx::query(
        r#"INSERT INTO retry_stage_execution_authorities
           (id, run_id, stage_id, target_stage_execution_id, entry_kind,
            source_invoke_work_item_id, authority_state, created_at, updated_at)
           VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)"#,
    )
    .bind("auth-watchdog-targeted")
    .bind(run_id.to_string())
    .bind("implement")
    .bind(target.to_string())
    .bind("targeted_agent_retry")
    .bind("invoke-watchdog-targeted")
    .bind("active")
    .bind(stale.to_rfc3339())
    .bind(stale.to_rfc3339())
    .execute(&pool)
    .await
    .unwrap();

    for item in [
        WorkItem {
            status: WorkItemStatus::Running,
            ..advance_item(
                "advance-watchdog-legacy",
                run_id,
                stale,
                serde_json::json!({
                    "run_id": run_id.to_string(),
                    "reason": "startup_catchup",
                })
                .to_string(),
            )
        },
        WorkItem {
            status: WorkItemStatus::Running,
            stage_id: Some("implement".to_string()),
            attempt_count: 2,
            ..advance_item(
                "advance-watchdog-targeted",
                run_id,
                stale,
                serde_json::json!({
                    "schema_version": "advance_run_payload.v1",
                    "run_id": run_id.to_string(),
                    "stage_id": "implement",
                    "target_stage_execution_id": target.to_string(),
                    "retry_authority_id": "auth-watchdog-targeted",
                    "enqueue_reason": "retry_stage",
                })
                .to_string(),
            )
        },
        WorkItem {
            status: WorkItemStatus::Running,
            ..advance_item(
                "advance-watchdog-fresh",
                run_id,
                fresh,
                serde_json::json!({
                    "run_id": run_id.to_string(),
                    "reason": "fresh",
                })
                .to_string(),
            )
        },
    ] {
        enqueue(&pool, &item).await.unwrap();
        sqlx::query("UPDATE work_items SET started_at = ?1 WHERE id = ?2")
            .bind(item.scheduled_at.to_rfc3339())
            .bind(&item.id)
            .execute(&pool)
            .await
            .unwrap();
    }

    let requeued = requeue_stale_running_advance_items(
        &pool,
        Utc::now() - Duration::minutes(5),
        Utc::now(),
        "watchdog_stale_advance_run",
    )
    .await
    .unwrap();

    assert_eq!(requeued, 2);
    let legacy = find_by_id(&pool, "advance-watchdog-legacy")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(legacy.status, WorkItemStatus::Pending);
    assert_eq!(legacy.attempt_count, 1);
    assert_eq!(
        legacy.last_error.as_deref(),
        Some("watchdog_stale_advance_run")
    );
    let targeted = find_by_id(&pool, "advance-watchdog-targeted")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(targeted.status, WorkItemStatus::Pending);
    assert_eq!(targeted.attempt_count, 3);
    assert_eq!(
        targeted.last_error.as_deref(),
        Some("watchdog_stale_advance_run")
    );
    assert_eq!(
        find_by_id(&pool, "advance-watchdog-fresh")
            .await
            .unwrap()
            .unwrap()
            .status,
        WorkItemStatus::Running
    );
}

#[tokio::test]
async fn p091_targeted_advance_with_existing_invoke_completes_instead_of_requeue() {
    let pool = test_pool().await;
    let run_id = RunId::new();
    let target = StageExecutionId::new();
    let now = Utc::now();
    seed_watchdog_targeted_retry_run(&pool, run_id, target, now).await;

    enqueue(
        &pool,
        &WorkItem {
            status: WorkItemStatus::Running,
            stage_id: Some("implement".to_string()),
            attempt_count: 1,
            ..advance_item(
                "advance-existing-invoke",
                run_id,
                now - Duration::minutes(5),
                serde_json::json!({
                    "schema_version": "advance_run_payload.v1",
                    "run_id": run_id.to_string(),
                    "stage_id": "implement",
                    "target_stage_execution_id": target.to_string(),
                    "retry_authority_id": "auth-watchdog-targeted",
                    "enqueue_reason": "retry_stage",
                })
                .to_string(),
            )
        },
    )
    .await
    .unwrap();
    enqueue(
        &pool,
        &WorkItem {
            id: "p058-invoke-existing-target:0".to_string(),
            kind: WorkItemKind::InvokeAgent,
            payload_json: serde_json::json!({
                "run_id": run_id.to_string(),
                "stage_id": "implement",
                "stage_execution_id": target.to_string(),
            })
            .to_string(),
            status: WorkItemStatus::Pending,
            run_id: Some(run_id),
            stage_id: Some("implement".to_string()),
            created_at: now,
            scheduled_at: now,
            attempt_count: 0,
            last_error: None,
        },
    )
    .await
    .unwrap();

    let completed = complete_targeted_advance_runs_with_existing_invokes(
        &pool,
        now,
        "targeted_advance_existing_invoke",
    )
    .await
    .unwrap();

    assert_eq!(completed, 1);
    let advance = find_by_id(&pool, "advance-existing-invoke")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(advance.status, WorkItemStatus::Completed);
    assert_eq!(
        advance.last_error.as_deref(),
        Some("targeted_advance_existing_invoke")
    );
}

#[tokio::test]
async fn p091_short_watchdog_requeues_only_stale_targeted_advance_items() {
    let pool = test_pool().await;
    let run_id = RunId::new();
    let target = StageExecutionId::new();
    let now = Utc::now();
    let stale = now - Duration::seconds(90);
    let fresh = now - Duration::seconds(10);
    seed_watchdog_targeted_retry_run(&pool, run_id, target, now).await;

    for item in [
        WorkItem {
            status: WorkItemStatus::Running,
            stage_id: Some("implement".to_string()),
            attempt_count: 1,
            ..advance_item(
                "advance-short-targeted",
                run_id,
                stale,
                serde_json::json!({
                    "schema_version": "advance_run_payload.v1",
                    "run_id": run_id.to_string(),
                    "stage_id": "implement",
                    "target_stage_execution_id": target.to_string(),
                    "retry_authority_id": "auth-watchdog-targeted",
                    "enqueue_reason": "retry_stage",
                })
                .to_string(),
            )
        },
        WorkItem {
            status: WorkItemStatus::Running,
            attempt_count: 1,
            ..advance_item(
                "advance-short-legacy",
                run_id,
                stale,
                serde_json::json!({
                    "run_id": run_id.to_string(),
                    "reason": "legacy",
                })
                .to_string(),
            )
        },
        WorkItem {
            status: WorkItemStatus::Running,
            stage_id: Some("implement".to_string()),
            attempt_count: 1,
            ..advance_item(
                "advance-short-fresh-targeted",
                run_id,
                fresh,
                serde_json::json!({
                    "schema_version": "advance_run_payload.v1",
                    "run_id": run_id.to_string(),
                    "stage_id": "implement",
                    "target_stage_execution_id": target.to_string(),
                    "retry_authority_id": "auth-watchdog-targeted",
                    "enqueue_reason": "retry_stage",
                })
                .to_string(),
            )
        },
    ] {
        enqueue(&pool, &item).await.unwrap();
        sqlx::query("UPDATE work_items SET started_at = ?1 WHERE id = ?2")
            .bind(item.scheduled_at.to_rfc3339())
            .bind(&item.id)
            .execute(&pool)
            .await
            .unwrap();
    }

    let requeued = requeue_stale_running_targeted_advance_items(
        &pool,
        now - Duration::seconds(60),
        now,
        "watchdog_stale_targeted_advance_run",
    )
    .await
    .unwrap();

    assert_eq!(requeued, 1);
    assert_eq!(
        find_by_id(&pool, "advance-short-targeted")
            .await
            .unwrap()
            .unwrap()
            .status,
        WorkItemStatus::Pending
    );
    assert_eq!(
        find_by_id(&pool, "advance-short-legacy")
            .await
            .unwrap()
            .unwrap()
            .status,
        WorkItemStatus::Running
    );
    assert_eq!(
        find_by_id(&pool, "advance-short-fresh-targeted")
            .await
            .unwrap()
            .unwrap()
            .status,
        WorkItemStatus::Running
    );
}

async fn seed_watchdog_targeted_retry_run(
    pool: &SqlitePool,
    run_id: RunId,
    target: StageExecutionId,
    now: DateTime<Utc>,
) {
    let idea_id = format!("idea-watchdog-targeted-{run_id}");
    RunSeed {
        body: "Watchdog",
        workflow_id: "wf-watchdog",
        workflow_title: "Watchdog",
        ..RunSeed::new(&idea_id, "Watchdog targeted")
    }
    .insert(pool, run_id, &now.to_rfc3339())
    .await;
    insert_running_stage(
        pool,
        run_id,
        target,
        ("implement", "Implement"),
        0_i64,
        2_i64,
        &now.to_rfc3339(),
    )
    .await;
    sqlx::query(
        r#"INSERT INTO retry_stage_execution_authorities
           (id, run_id, stage_id, target_stage_execution_id, entry_kind,
            source_invoke_work_item_id, authority_state, created_at, updated_at)
           VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)"#,
    )
    .bind("auth-watchdog-targeted")
    .bind(run_id.to_string())
    .bind("implement")
    .bind(target.to_string())
    .bind("full_stage_retry")
    .bind("invoke-watchdog-targeted")
    .bind("active")
    .bind(now.to_rfc3339())
    .bind(now.to_rfc3339())
    .execute(pool)
    .await
    .unwrap();
}

async fn seed_p091_post_invoke_rows(
    pool: &SqlitePool,
    run_id: RunId,
    target: StageExecutionId,
    agent_execution_id: AgentExecutionId,
    source_invoke_work_item_id: &str,
) {
    let now = Utc::now().to_rfc3339();
    RunSeed {
        body: "P091",
        workflow_id: "wf-p091",
        workflow_title: "P091",
        ..RunSeed::new("idea-p091-post-invoke", "P091 post invoke")
    }
    .insert(pool, run_id, &now)
    .await;
    insert_running_stage(
        pool,
        run_id,
        target,
        ("implement", "Implement"),
        0_i64,
        2_i64,
        &now,
    )
    .await;
    sqlx::query(
        r#"INSERT INTO retry_stage_execution_authorities
           (id, run_id, stage_id, target_stage_execution_id, entry_kind,
            source_invoke_work_item_id, authority_state, created_at, updated_at)
           VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)"#,
    )
    .bind("auth-post-invoke")
    .bind(run_id.to_string())
    .bind("implement")
    .bind(target.to_string())
    .bind("targeted_agent_retry")
    .bind(source_invoke_work_item_id)
    .bind("active")
    .bind(&now)
    .bind(&now)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        r#"INSERT INTO agent_executions
           (id, stage_execution_id, agent_id, provider, status, started_at)
           VALUES (?1, ?2, ?3, ?4, ?5, ?6)"#,
    )
    .bind(agent_execution_id.to_string())
    .bind(target.to_string())
    .bind("code_writer")
    .bind("junie")
    .bind("completed")
    .bind(&now)
    .execute(pool)
    .await
    .unwrap();
}

#[tokio::test]
async fn p091_post_invoke_advance_preserves_target_from_agent_execution_stage() {
    let pool = test_pool().await;
    let run_id = RunId::new();
    let target = StageExecutionId::new();
    let agent_execution_id = AgentExecutionId::new();
    seed_p091_post_invoke_rows(
        &pool,
        run_id,
        target,
        agent_execution_id,
        "invoke-post-invoke",
    )
    .await;

    let mut tx = crate::pool::begin_immediate_with_retry(&pool, "p091-post-invoke")
        .await
        .unwrap();
    let (payload_json, stage_id) = build_post_invoke_advance_payload_tx(
        &mut tx,
        &run_id.to_string(),
        "invoke_agent_completed",
        "completed_invoke_work_item_id",
        "invoke-post-invoke",
        &serde_json::json!({
            "run_id": run_id.to_string(),
            "stage_id": "implement",
            "targeted_retry": {
                "retry_authority_id": "auth-post-invoke",
                "source_agent_execution_id": agent_execution_id.to_string()
            }
        })
        .to_string(),
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();

    let payload = AdvanceRunPayloadV1::parse_json(&payload_json).unwrap();
    assert_eq!(stage_id.as_deref(), Some("implement"));
    assert_eq!(
        payload.target_stage_execution_id.map(|id| id.to_string()),
        Some(target.to_string())
    );
    assert_eq!(
        payload.retry_authority_id.as_deref(),
        Some("auth-post-invoke")
    );
    assert_eq!(
        payload.source_work_item_id.as_deref(),
        Some("invoke-post-invoke")
    );
    assert_eq!(
        payload.source_stage_execution_id.map(|id| id.to_string()),
        Some(target.to_string())
    );
}

#[tokio::test]
async fn p091_normal_post_invoke_terminalizes_stale_targeted_authority_from_prior_retry() {
    let pool = test_pool().await;
    let run_id = RunId::new();
    let target = StageExecutionId::new();
    let agent_execution_id = AgentExecutionId::new();
    seed_p091_post_invoke_rows(
        &pool,
        run_id,
        target,
        agent_execution_id,
        "auto-contract-output-retry:old-source",
    )
    .await;

    let mut tx =
        crate::pool::begin_immediate_with_retry(&pool, "p091-post-invoke-stale-targeted-authority")
            .await
            .unwrap();
    let (payload_json, stage_id) = build_post_invoke_advance_payload_tx(
        &mut tx,
        &run_id.to_string(),
        "invoke_agent_completed",
        "completed_invoke_work_item_id",
        "p058-invoke:normal-fanout",
        &serde_json::json!({
            "run_id": run_id.to_string(),
            "stage_id": "implement",
            "stage_execution_id": target.to_string(),
            "p058_claimed": {
                "agent_execution_id": agent_execution_id.to_string()
            }
        })
        .to_string(),
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();

    assert_eq!(stage_id, None);
    let payload: serde_json::Value = serde_json::from_str(&payload_json).unwrap();
    assert_eq!(
        payload["completed_invoke_work_item_id"],
        serde_json::json!("p058-invoke:normal-fanout")
    );
    assert!(payload.get("retry_authority_id").is_none());
    assert!(payload.get("target_stage_execution_id").is_none());

    let authority =
        crate::repos::retry_stage_execution_authorities::find_by_id(&pool, "auth-post-invoke")
            .await
            .unwrap()
            .unwrap();
    assert_eq!(
        authority.authority_state,
        domain::retry_authority::RetryAuthorityState::Terminalized
    );
    assert_eq!(
        authority.terminal_reason.as_deref(),
        Some("stale_targeted_authority_superseded_by_normal_invoke")
    );
}

#[tokio::test]
async fn p091_post_invoke_authority_hint_without_source_stage_fails_closed() {
    let pool = test_pool().await;
    let run_id = RunId::new();
    let target = StageExecutionId::new();
    seed_p091_post_invoke_rows(
        &pool,
        run_id,
        target,
        AgentExecutionId::new(),
        "invoke-post-invoke",
    )
    .await;

    let mut tx = crate::pool::begin_immediate_with_retry(&pool, "p091-post-invoke-missing-stage")
        .await
        .unwrap();
    let error = build_post_invoke_advance_payload_tx(
        &mut tx,
        &run_id.to_string(),
        "invoke_agent_completed",
        "completed_invoke_work_item_id",
        "invoke-post-invoke",
        &serde_json::json!({
            "run_id": run_id.to_string(),
            "stage_id": "implement",
            "retry_authority_id": "auth-post-invoke"
        })
        .to_string(),
    )
    .await
    .unwrap_err();
    assert!(error
        .to_string()
        .contains("advance_run_source_target_mismatch"));
}

#[tokio::test]
async fn p091_post_invoke_authority_target_mismatch_fails_closed() {
    let pool = test_pool().await;
    let run_id = RunId::new();
    let target = StageExecutionId::new();
    let wrong_target = StageExecutionId::new();
    seed_p091_post_invoke_rows(
        &pool,
        run_id,
        target,
        AgentExecutionId::new(),
        "invoke-post-invoke",
    )
    .await;

    let mut tx = crate::pool::begin_immediate_with_retry(&pool, "p091-post-invoke-mismatch")
        .await
        .unwrap();
    let error = build_post_invoke_advance_payload_tx(
        &mut tx,
        &run_id.to_string(),
        "invoke_agent_failed",
        "failed_invoke_work_item_id",
        "invoke-post-invoke",
        &serde_json::json!({
            "run_id": run_id.to_string(),
            "stage_id": "implement",
            "target_stage_execution_id": wrong_target.to_string(),
            "retry_authority_id": "auth-post-invoke"
        })
        .to_string(),
    )
    .await
    .unwrap_err();
    assert!(error
        .to_string()
        .contains("advance_run_source_target_mismatch"));
}

#[tokio::test]
async fn p058_post_invoke_rejects_spoofed_source_agent_when_claimed_agent_is_durable_truth() {
    let pool = test_pool().await;
    let run_id = RunId::new();
    let target = StageExecutionId::new();
    let claimed_agent_execution_id = AgentExecutionId::new();
    seed_p091_post_invoke_rows(
        &pool,
        run_id,
        target,
        claimed_agent_execution_id,
        "invoke-post-invoke",
    )
    .await;

    let mut tx =
        crate::pool::begin_immediate_with_retry(&pool, "p058-post-invoke-spoofed-source-agent")
            .await
            .unwrap();
    let error = build_post_invoke_advance_payload_tx(
        &mut tx,
        &run_id.to_string(),
        "invoke_agent_completed",
        "completed_invoke_work_item_id",
        "invoke-post-invoke",
        &serde_json::json!({
            "run_id": run_id.to_string(),
            "stage_id": "implement",
            "target_stage_execution_id": target.to_string(),
            "retry_authority_id": "auth-post-invoke",
            "source_agent_execution_id": AgentExecutionId::new().to_string(),
            "p058_claimed": {
                "agent_execution_id": claimed_agent_execution_id.to_string()
            }
        })
        .to_string(),
    )
    .await
    .unwrap_err();
    assert!(error
        .to_string()
        .contains("advance_run_source_agent_mismatch"));
}

#[tokio::test]
async fn proposal_061_host_interruption_requeue_strips_preclaim_and_reschedules() {
    let pool = test_pool().await;
    let run_id = RunId::new();
    let stage_execution_id = StageExecutionId::new();
    let now = Utc::now();
    let retry_at = now + Duration::seconds(17);
    let item = WorkItem {
        id: "invoke-host-retry".to_string(),
        kind: WorkItemKind::InvokeAgent,
        payload_json: serde_json::json!({
            "run_id": run_id.to_string(),
            "stage_id": "code",
            "stage_execution_id": stage_execution_id.to_string(),
            "p058_claimed": {
                "agent_execution_id": domain::ids::AgentExecutionId::new().to_string()
            }
        })
        .to_string(),
        status: WorkItemStatus::Running,
        run_id: Some(run_id),
        stage_id: Some("code".to_string()),
        created_at: now,
        scheduled_at: now,
        attempt_count: 1,
        last_error: Some("stale transport".to_string()),
    };
    enqueue(&pool, &item)
        .await
        .expect("insert running work item");

    let requeued = requeue_running_invoke_agent_by_stage_for_host_interruption(
        &pool,
        run_id,
        "code",
        stage_execution_id,
        retry_at,
    )
    .await
    .expect("requeue host interruption work");

    assert_eq!(requeued, vec!["invoke-host-retry".to_string()]);
    let items = list_by_run(&pool, run_id).await.expect("list by run");
    let requeued_item = items
        .iter()
        .find(|item| item.id == "invoke-host-retry")
        .expect("requeued item");
    assert_eq!(requeued_item.status, WorkItemStatus::Pending);
    assert_eq!(requeued_item.scheduled_at, retry_at);
    assert_eq!(requeued_item.last_error, None);
    let payload: serde_json::Value =
        serde_json::from_str(&requeued_item.payload_json).expect("payload json");
    assert!(payload.get("p058_claimed").is_none());
    assert_eq!(
        payload
            .pointer("/host_interruption_retry/stage_execution_id")
            .and_then(|value| value.as_str())
            .map(str::to_string),
        Some(stage_execution_id.to_string())
    );
}

#[tokio::test]
async fn attempt_finalizers_preserve_replaced_invoke_owner() {
    let pool = test_pool().await;
    let writer = std::sync::Arc::new(crate::writer::DbWriter::new(pool.clone()));
    crate::writer::register_shared_writer(&pool, writer.clone())
        .await
        .unwrap();
    let capacity = InvokeAgentCapacityConfig::default();
    let old_execution = AgentExecutionId::new();
    let replacement = AgentExecutionId::new();
    for status in [
        WorkItemStatus::Pending,
        WorkItemStatus::Running,
        WorkItemStatus::Completed,
    ] {
        let item = WorkItem {
            id: format!("replaced-attempt-{status}"),
            kind: WorkItemKind::InvokeAgent,
            payload_json:
                serde_json::json!({ "p058_claimed": { "agent_execution_id": replacement } })
                    .to_string(),
            status: status.clone(),
            run_id: None,
            stage_id: None,
            created_at: Utc::now(),
            scheduled_at: Utc::now(),
            attempt_count: 2,
            last_error: None,
        };
        enqueue(&pool, &item).await.unwrap();
        fail_attempt_with_capacity(
            &pool,
            &item.id,
            "stale close",
            Some(old_execution),
            &capacity,
        )
        .await
        .unwrap();
        assert_eq!(
            writer.heartbeat.snapshot().total_queued,
            0,
            "fail no-op must explicitly finish its writer transaction"
        );
        complete_attempt_with_capacity(&pool, &item.id, Some(old_execution), &capacity)
            .await
            .unwrap();
        assert_eq!(
            writer.heartbeat.snapshot().total_queued,
            0,
            "complete no-op must explicitly finish its writer transaction"
        );
        assert!(!requeue_attempt_after_transient_persistence_contention(
            &pool,
            &item.id,
            Utc::now(),
            "database is locked",
            Some(old_execution)
        )
        .await
        .unwrap());
        assert_eq!(
            writer.heartbeat.snapshot().total_queued,
            0,
            "requeue no-op must explicitly finish its writer transaction"
        );
        let after = find_by_id(&pool, &item.id).await.unwrap().unwrap();
        assert_eq!(after.status, status);
        assert_eq!(after.payload_json, item.payload_json);
        assert_eq!(after.scheduled_at, item.scheduled_at);
        assert_eq!(after.attempt_count, 2);
        assert!(after.last_error.is_none());
        if status == WorkItemStatus::Running {
            fail_attempt_with_capacity(
                &pool,
                &item.id,
                "current failure",
                Some(replacement),
                &capacity,
            )
            .await
            .unwrap();
            assert_eq!(
                find_by_id(&pool, &item.id).await.unwrap().unwrap().status,
                WorkItemStatus::Failed
            );
        } else if status == WorkItemStatus::Pending {
            // General pending failure remains an intentional, separate API.
            fail_with_capacity(&pool, &item.id, "operator failure", &capacity)
                .await
                .unwrap();
            assert_eq!(
                find_by_id(&pool, &item.id).await.unwrap().unwrap().status,
                WorkItemStatus::Failed
            );
        }
    }
}

#[tokio::test]
async fn startup_requeue_strips_preclaim_so_retry_gets_new_execution() {
    let pool = test_pool().await;
    let run_id = RunId::new();
    let stage_execution_id = StageExecutionId::new();
    let now = Utc::now();
    let item = WorkItem {
        id: "invoke-startup-retry".to_string(),
        kind: WorkItemKind::InvokeAgent,
        payload_json: serde_json::json!({
            "run_id": run_id.to_string(),
            "stage_id": "review",
            "stage_execution_id": stage_execution_id.to_string(),
            "p058_claimed": {
                "agent_execution_id": domain::ids::AgentExecutionId::new().to_string(),
                "session_generation_id": uuid::Uuid::new_v4().to_string()
            }
        })
        .to_string(),
        status: WorkItemStatus::Running,
        run_id: Some(run_id),
        stage_id: Some("review".to_string()),
        created_at: now,
        scheduled_at: now,
        attempt_count: 1,
        last_error: Some("old runtime vanished".to_string()),
    };
    enqueue(&pool, &item)
        .await
        .expect("insert running work item");

    let requeued = {
        let mut tx =
            crate::pool::begin_immediate_with_retry(&pool, "test.startup_requeue_strips_preclaim")
                .await
                .unwrap();
        let count = requeue_running_invoke_agent_on_startup_tx(
            &mut tx,
            now + Duration::seconds(5),
            "startup_repair_abandoned_invoke_agent",
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
        count
    };

    assert_eq!(requeued, 1);
    let items = list_by_run(&pool, run_id).await.expect("list by run");
    let requeued_item = items
        .iter()
        .find(|item| item.id == "invoke-startup-retry")
        .expect("requeued item");
    assert_eq!(requeued_item.status, WorkItemStatus::Pending);
    assert_eq!(
        requeued_item.last_error.as_deref(),
        Some("startup_repair_abandoned_invoke_agent")
    );
    let payload: serde_json::Value =
        serde_json::from_str(&requeued_item.payload_json).expect("payload json");
    assert!(payload.get("p058_claimed").is_none());
    assert_eq!(
        payload
            .pointer("/p061_startup_recovery/reason")
            .and_then(|value| value.as_str()),
        Some("startup_repair_abandoned_invoke_agent")
    );
}

#[tokio::test]
async fn startup_recovery_completes_running_invoke_when_agent_already_has_valid_outputs() {
    let pool = test_pool().await;
    let run_id = RunId::new();
    let stage_execution_id = StageExecutionId::new();
    let agent_execution_id = AgentExecutionId::new();
    let artifact_id = domain::ids::ArtifactId::new();
    let now = Utc::now();

    let idea_id = domain::ids::IdeaId::new();
    crate::repos::ideas::insert(
        &pool,
        &domain::idea::Idea {
            id: idea_id,
            title: "stale close recovery".to_string(),
            body: "agent output already settled".to_string(),
            workspace_root_path: Some("/tmp/chainworks-test".to_string()),
            status: domain::idea::IdeaStatus::Active,
            created_at: now,
            ..crate::test_records::idea()
        },
    )
    .await
    .expect("insert idea");
    crate::repos::runs::insert(
        &pool,
        &domain::run::Run {
            id: run_id,
            idea_id,
            status: domain::run::RunStatus::Running,
            workflow_id: "test-workflow".to_string(),
            workflow_title: "Test Workflow".to_string(),
            workspace_root: "/tmp/chainworks-test".to_string(),
            artifact_root: "/tmp/chainworks-test/.chainworks".to_string(),
            started_at: now,
            current_state: Some("implementation_review".to_string()),
            ..crate::test_records::run()
        },
    )
    .await
    .expect("insert run");
    crate::repos::stages::insert(
        &pool,
        &domain::stage::StageExecution {
            id: stage_execution_id,
            run_id,
            stage_id: "implementation_review".to_string(),
            label: "Implementation Review".to_string(),
            status: domain::stage::StageStatus::Running,
            iteration: 1,
            attempt_number: 1,
            started_at: now,
            owner_agent: Some("proposal_implementation_auditor".to_string()),
            provider: Some("codex".to_string()),
            model: Some("gpt-5.6".to_string()),
            ..crate::test_records::stage_execution()
        },
    )
    .await
    .expect("insert stage execution");
    crate::repos::agent_executions::insert(
        &pool,
        &domain::agent::AgentExecution {
            id: agent_execution_id,
            stage_execution_id: Some(stage_execution_id),
            agent_id: "proposal_implementation_auditor".to_string(),
            provider: "codex".to_string(),
            model: Some("gpt-5.6".to_string()),
            started_at: now - Duration::minutes(30),
            completed_at: Some(now - Duration::minutes(1)),
            status: AgentStatus::Completed,
            session_reuse_scope: Some("none".to_string()),
            ..crate::test_records::agent_execution()
        },
    )
    .await
    .expect("insert completed agent execution");
    let mut facts =
        domain::agent::AgentExecutionRuntimeFacts::defaults_for(agent_execution_id, now);
    facts.output_settlement =
        domain::agent::AgentOutputSettlement::ValidOutputsFromCompletedExecution;
    facts.valid_required_outputs = false;
    crate::repos::agent_execution_runtime_facts::upsert(&pool, &facts)
        .await
        .expect("insert runtime facts");
    sqlx::query(
        r#"INSERT INTO artifact_contract_generations
           (generation_id, run_id, artifact_id, contract_id, canonical_path, raw_path,
            raw_status, canonical_status, source_agent_execution_id, source_stage_execution_id,
            source_session_generation_id, source_work_item_id, output_settlement,
            source_generation_verified, valid, partial, warnings_json,
            validation_errors_json, canonical_dimensions_json, created_at)
           VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20)"#,
    )
    .bind(format!("{agent_execution_id}:{artifact_id}"))
    .bind(run_id.to_string())
    .bind(artifact_id.to_string())
    .bind("audit_report_v1")
    .bind("audit_report")
    .bind("/tmp/artifacts/audit/proposal-vs-implementation.json")
    .bind("implemented")
    .bind("implemented")
    .bind(agent_execution_id.to_string())
    .bind(stage_execution_id.to_string())
    .bind("session-generation")
    .bind("invoke-close-hung-after-output")
    .bind(domain::agent::AgentOutputSettlement::ValidOutputsFromCompletedExecution.to_string())
    .bind(1_i64)
    .bind(1_i64)
    .bind(0_i64)
    .bind("[]")
    .bind("[]")
    .bind("{}")
    .bind(now.to_rfc3339())
    .execute(&pool)
    .await
    .expect("insert verified contract generation");
    enqueue(
        &pool,
        &running_invoke(
            "invoke-close-hung-after-output",
            run_id,
            "implementation_review",
            now,
            serde_json::json!({
                "run_id": run_id.to_string(),
                "stage_id": "implementation_review",
                "stage_execution_id": stage_execution_id.to_string(),
                "p058_claimed": {
                    "agent_execution_id": agent_execution_id.to_string(),
                    "session_generation_id": uuid::Uuid::new_v4().to_string()
                }
            })
            .to_string(),
        ),
    )
    .await
    .expect("insert targeted running work item");
    let claim_key = domain::artifact_contracts::ArtifactSourceGenerationClaimKey {
        run_id,
        owner_kind: domain::mediation::OwnerKind::StageExecution,
        owner_id: stage_execution_id.to_string(),
        stage_execution_id: Some(stage_execution_id),
        agent_execution_id,
        source_work_item_id: "invoke-close-hung-after-output".to_string(),
    };
    crate::repos::artifact_contracts::insert_source_generation_claim(
        &pool,
        closed_claim(claim_key, "session-generation".to_string(), now),
    )
    .await
    .expect("insert closed source claim");

    let completed = complete_running_invoke_agents_with_terminal_valid_outputs_on_startup(
        &pool,
        "startup_repair_completed_agent_valid_outputs",
    )
    .await
    .expect("complete stale running invoke");

    assert_eq!(completed, 1);
    let item = find_by_id(&pool, "invoke-close-hung-after-output")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(item.status, WorkItemStatus::Completed);
    let advance = find_by_id(&pool, "advance-after-invoke:invoke-close-hung-after-output")
        .await
        .unwrap()
        .expect("post-invoke advance");
    assert_eq!(advance.status, WorkItemStatus::Pending);
}

#[tokio::test]
async fn startup_recovery_completes_failed_invoke_when_failed_execution_has_valid_outputs() {
    let pool = test_pool().await;
    let run_id = RunId::new();
    let stage_execution_id = StageExecutionId::new();
    let agent_execution_id = AgentExecutionId::new();
    let now = Utc::now();
    let now_str = now.to_rfc3339();
    let work_item_id = "invoke-failed-with-valid-outputs";

    RunSeed::new("idea-failed-valid-output", "failed valid output recovery")
        .insert(&pool, run_id, &now_str)
        .await;
    insert_running_stage(
        &pool,
        run_id,
        stage_execution_id,
        ("implementation_review", "Implementation Review"),
        1_i64,
        1_i64,
        &now_str,
    )
    .await;
    insert_codex_agent(
        &pool,
        agent_execution_id,
        stage_execution_id,
        "prepush_code_reviewer",
        AgentStatus::Failed,
        &now_str,
    )
    .await;

    let mut facts =
        domain::agent::AgentExecutionRuntimeFacts::defaults_for(agent_execution_id, now);
    facts.output_settlement = domain::agent::AgentOutputSettlement::ValidOutputsFromFailedExecution;
    facts.valid_required_outputs = true;
    crate::repos::agent_execution_runtime_facts::upsert(&pool, &facts)
        .await
        .expect("insert valid failed-output facts");

    enqueue(
        &pool,
        &running_invoke(
            work_item_id,
            run_id,
            "implementation_review",
            now,
            serde_json::json!({
                "run_id": run_id.to_string(),
                "stage_id": "implementation_review",
                "stage_execution_id": stage_execution_id.to_string(),
                "p058_claimed": {
                    "agent_execution_id": agent_execution_id.to_string(),
                    "session_generation_id": "generation-failed-valid-output"
                }
            })
            .to_string(),
        ),
    )
    .await
    .expect("insert running failed-valid InvokeAgent work item");

    let claim_key = domain::artifact_contracts::ArtifactSourceGenerationClaimKey {
        run_id,
        owner_kind: domain::mediation::OwnerKind::StageExecution,
        owner_id: stage_execution_id.to_string(),
        stage_execution_id: Some(stage_execution_id),
        agent_execution_id,
        source_work_item_id: work_item_id.to_string(),
    };
    crate::repos::artifact_contracts::insert_source_generation_claim(
        &pool,
        closed_claim(claim_key, "generation-failed-valid-output".to_string(), now),
    )
    .await
    .expect("insert closed source claim for failed-valid execution");

    let completed = complete_running_invoke_agents_with_terminal_valid_outputs_on_startup(
        &pool,
        "startup_repair_failed_agent_valid_outputs",
    )
    .await
    .expect("complete failed execution with valid outputs");
    assert_eq!(
        completed, 1,
        "P082: failed terminal execution with valid outputs must complete its source work item"
    );

    let failed = fail_running_invoke_agents_with_terminal_failed_outputs_on_startup(
        &pool,
        "startup_repair_terminal_agent_missing_outputs",
    )
    .await
    .expect("failed-output recovery should have nothing left to fail");
    assert_eq!(failed, 0);
    let requeued = requeue_running_invoke_agent_on_startup(
        &pool,
        now,
        "startup_repair_abandoned_invoke_agent",
    )
    .await
    .expect("abandoned recovery should not duplicate valid failed output work");
    assert_eq!(requeued, 0);

    let item = find_by_id(&pool, work_item_id).await.unwrap().unwrap();
    assert_eq!(item.status, WorkItemStatus::Completed);
    assert!(
        find_by_id(
            &pool,
            "advance-after-invoke:invoke-failed-with-valid-outputs"
        )
        .await
        .unwrap()
        .is_some(),
        "P082: completion recovery must enqueue exactly the normal post-invoke AdvanceRun"
    );
}

#[tokio::test]
async fn startup_recovery_completes_failed_invoke_when_discovery_accepted_outputs() {
    let pool = test_pool().await;
    let run_id = RunId::new();
    let stage_execution_id = StageExecutionId::new();
    let agent_execution_id = AgentExecutionId::new();
    let now = Utc::now();
    let now_str = now.to_rfc3339();
    let work_item_id = "invoke-failed-with-accepted-discovery";

    RunSeed::new(
        "idea-failed-accepted-discovery",
        "failed accepted discovery recovery",
    )
    .insert(&pool, run_id, &now_str)
    .await;
    insert_running_stage(
        &pool,
        run_id,
        stage_execution_id,
        ("proposal_refinement", "Proposal Refinement"),
        1_i64,
        1_i64,
        &now_str,
    )
    .await;
    insert_codex_agent(
        &pool,
        agent_execution_id,
        stage_execution_id,
        "proposal_writer",
        AgentStatus::Failed,
        &now_str,
    )
    .await;

    let mut facts =
        domain::agent::AgentExecutionRuntimeFacts::defaults_for(agent_execution_id, now);
    facts.output_settlement = domain::agent::AgentOutputSettlement::InvalidRequiredOutputs;
    facts.valid_required_outputs = false;
    crate::repos::agent_execution_runtime_facts::upsert(&pool, &facts)
        .await
        .expect("insert invalid-output runtime facts");
    sqlx::query(
        r#"INSERT INTO agent_execution_discovery_diagnostics
           (agent_execution_id, discovery_diagnostics_json, discovery_schema_version,
            legacy_broad_discovery_used, missing_required_output_count, rejected_output_count,
            stale_output_count, meta_discovery_truncated, git_manifest_status,
            resume_warning_count, created_at, updated_at)
           VALUES (?1, ?2, ?3, 0, 0, 0, 0, 0, ?4, 0, ?5, ?5)"#,
    )
    .bind(agent_execution_id.to_string())
    .bind(
        serde_json::json!({
            "schema_version": "discovery_diagnostics_v1",
            "agent_execution_id": agent_execution_id.to_string(),
            "decisions": [],
            "legacy_broad_discovery_used": false,
            "generated_at": now,
        })
        .to_string(),
    )
    .bind("discovery_diagnostics_v1")
    .bind("clean")
    .bind(&now_str)
    .execute(&pool)
    .await
    .expect("insert accepted discovery diagnostics");

    enqueue(
        &pool,
        &running_invoke(
            work_item_id,
            run_id,
            "proposal_refinement",
            now,
            serde_json::json!({
                "run_id": run_id.to_string(),
                "stage_id": "proposal_refinement",
                "stage_execution_id": stage_execution_id.to_string(),
                "p058_claimed": {
                    "agent_execution_id": agent_execution_id.to_string(),
                    "session_generation_id": "generation-accepted-discovery"
                }
            })
            .to_string(),
        ),
    )
    .await
    .expect("insert running accepted-discovery InvokeAgent work item");

    let claim_key = domain::artifact_contracts::ArtifactSourceGenerationClaimKey {
        run_id,
        owner_kind: domain::mediation::OwnerKind::StageExecution,
        owner_id: stage_execution_id.to_string(),
        stage_execution_id: Some(stage_execution_id),
        agent_execution_id,
        source_work_item_id: work_item_id.to_string(),
    };
    crate::repos::artifact_contracts::insert_source_generation_claim(
        &pool,
        closed_claim(claim_key, "generation-accepted-discovery".to_string(), now),
    )
    .await
    .expect("insert closed source claim for accepted discovery execution");

    let completed = complete_running_invoke_agents_with_terminal_valid_outputs_on_startup(
        &pool,
        "startup_repair_failed_agent_accepted_discovery",
    )
    .await
    .expect("complete failed execution with accepted discovery outputs");
    assert_eq!(
        completed, 1,
        "accepted discovery diagnostics should recover the stale source work item"
    );
    let failed = fail_running_invoke_agents_with_terminal_failed_outputs_on_startup(
        &pool,
        "startup_repair_terminal_agent_missing_outputs",
    )
    .await
    .expect("failed-output recovery should ignore accepted-discovery execution");
    assert_eq!(failed, 0);
    assert!(
        !running_invoke_agent_has_terminal_failed_outputs(&pool, work_item_id)
            .await
            .expect("accepted discovery should not look like terminal failed outputs")
    );

    let item = find_by_id(&pool, work_item_id).await.unwrap().unwrap();
    assert_eq!(item.status, WorkItemStatus::Completed);
    assert!(
        find_by_id(
            &pool,
            "advance-after-invoke:invoke-failed-with-accepted-discovery"
        )
        .await
        .unwrap()
        .is_some(),
        "accepted-discovery recovery must enqueue normal post-invoke AdvanceRun"
    );
}

#[tokio::test]
async fn complete_running_invoke_rejects_missing_output_execution_without_mutation() {
    let pool = test_pool().await;
    let run_id = RunId::new();
    let stage_execution_id = StageExecutionId::new();
    let agent_execution_id = AgentExecutionId::new();
    let now = Utc::now();

    let idea_id = domain::ids::IdeaId::new();
    crate::repos::ideas::insert(
        &pool,
        &domain::idea::Idea {
            id: idea_id,
            title: "missing output completion backstop".to_string(),
            body: "work item complete must not publish incomplete execution".to_string(),
            workspace_root_path: Some("/tmp/chainworks-test".to_string()),
            status: domain::idea::IdeaStatus::Active,
            created_at: now,
            ..crate::test_records::idea()
        },
    )
    .await
    .expect("insert idea");
    crate::repos::runs::insert(
        &pool,
        &domain::run::Run {
            id: run_id,
            idea_id,
            status: domain::run::RunStatus::Running,
            workflow_id: "test-workflow".to_string(),
            workflow_title: "Test Workflow".to_string(),
            workspace_root: "/tmp/chainworks-test".to_string(),
            artifact_root: "/tmp/chainworks-test/.chainworks".to_string(),
            started_at: now,
            current_state: Some("implementation_review".to_string()),
            ..crate::test_records::run()
        },
    )
    .await
    .expect("insert run");
    crate::repos::stages::insert(
        &pool,
        &domain::stage::StageExecution {
            id: stage_execution_id,
            run_id,
            stage_id: "implementation_review".to_string(),
            label: "Implementation Review".to_string(),
            status: domain::stage::StageStatus::Running,
            iteration: 1,
            attempt_number: 1,
            started_at: now,
            owner_agent: Some("code_writer".to_string()),
            provider: Some("claude".to_string()),
            model: Some("sonnet".to_string()),
            ..crate::test_records::stage_execution()
        },
    )
    .await
    .expect("insert stage execution");
    crate::repos::agent_executions::insert(
        &pool,
        &domain::agent::AgentExecution {
            id: agent_execution_id,
            stage_execution_id: Some(stage_execution_id),
            agent_id: "code_writer".to_string(),
            provider: "claude".to_string(),
            model: Some("sonnet".to_string()),
            started_at: now - Duration::minutes(30),
            status: AgentStatus::Running,
            session_generation_id: Some("generation-missing-output".to_string()),
            session_reuse_scope: Some("same_agent_family_within_run".to_string()),
            session_reuse_disposition: Some("reused".to_string()),
            ..crate::test_records::agent_execution()
        },
    )
    .await
    .expect("insert running agent execution");
    let mut facts =
        domain::agent::AgentExecutionRuntimeFacts::defaults_for(agent_execution_id, now);
    facts.output_settlement = domain::agent::AgentOutputSettlement::MissingRequiredOutputs;
    facts.valid_required_outputs = false;
    crate::repos::agent_execution_runtime_facts::upsert(&pool, &facts)
        .await
        .expect("insert runtime facts");
    enqueue(
        &pool,
        &running_invoke(
            "invoke-missing-output",
            run_id,
            "implementation_review",
            now,
            serde_json::json!({
                "run_id": run_id.to_string(),
                "stage_id": "implementation_review",
                "stage_execution_id": stage_execution_id.to_string(),
                "p058_claimed": {
                    "agent_execution_id": agent_execution_id.to_string(),
                    "session_generation_id": "generation-missing-output"
                }
            })
            .to_string(),
        ),
    )
    .await
    .expect("insert running work item");

    let error = complete(&pool, "invoke-missing-output")
        .await
        .expect_err("missing output facts must not complete work item");
    assert!(
        error
            .to_string()
            .contains("do not prove the same run owner with valid required outputs"),
        "completion guard must reject missing outputs before mutation; got: {error}"
    );

    let item = find_by_id(&pool, "invoke-missing-output")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(item.status, WorkItemStatus::Running);

    let execution = crate::repos::agent_executions::find_by_id(&pool, agent_execution_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(execution.status, AgentStatus::Running);
}

#[tokio::test]
async fn terminal_failed_invoke_without_valid_outputs_can_fail_settle_work_item() {
    let pool = test_pool().await;
    let run_id = RunId::new();
    let stage_execution_id = StageExecutionId::new();
    let agent_execution_id = AgentExecutionId::new();
    let now = Utc::now();
    let now_str = now.to_rfc3339();

    RunSeed::new("idea-terminal-failed-invoke", "terminal failed invoke")
        .insert(&pool, run_id, &now_str)
        .await;
    insert_running_stage(
        &pool,
        run_id,
        stage_execution_id,
        ("implementation_review", "Implementation Review"),
        1_i64,
        1_i64,
        &now_str,
    )
    .await;
    insert_codex_agent(
        &pool,
        agent_execution_id,
        stage_execution_id,
        "prepush_code_reviewer",
        AgentStatus::Failed,
        &now_str,
    )
    .await;

    let mut facts =
        domain::agent::AgentExecutionRuntimeFacts::defaults_for(agent_execution_id, now);
    facts.output_settlement = domain::agent::AgentOutputSettlement::MissingRequiredOutputs;
    facts.valid_required_outputs = false;
    crate::repos::agent_execution_runtime_facts::upsert(&pool, &facts)
        .await
        .expect("insert runtime facts");
    enqueue(
        &pool,
        &running_invoke(
            "invoke-terminal-failed-no-outputs",
            run_id,
            "implementation_review",
            now,
            serde_json::json!({
                "run_id": run_id.to_string(),
                "stage_id": "implementation_review",
                "stage_execution_id": stage_execution_id.to_string(),
                "p058_claimed": {
                    "agent_execution_id": agent_execution_id.to_string(),
                    "session_generation_id": "generation-terminal-failed"
                }
            })
            .to_string(),
        ),
    )
    .await
    .expect("insert running work item");

    assert!(running_invoke_agent_has_terminal_failed_outputs(
        &pool,
        "invoke-terminal-failed-no-outputs"
    )
    .await
    .expect("detect terminal failed invoke"));
    fail(
        &pool,
        "invoke-terminal-failed-no-outputs",
        "terminal_failed_without_valid_outputs",
    )
    .await
    .expect("fail terminal failed invoke work item");

    let item = find_by_id(&pool, "invoke-terminal-failed-no-outputs")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(item.status, WorkItemStatus::Failed);
    assert_eq!(
        item.last_error.as_deref(),
        Some("terminal_failed_without_valid_outputs")
    );
    let advance = find_by_id(
        &pool,
        "advance-after-invoke:invoke-terminal-failed-no-outputs",
    )
    .await
    .unwrap()
    .expect("post-failure advance");
    assert_eq!(advance.kind, WorkItemKind::AdvanceRun);
    assert_eq!(advance.status, WorkItemStatus::Pending);
}

#[tokio::test]
async fn startup_recovery_completes_targeted_retry_invoke_when_identity_matches_and_outputs_valid()
{
    let pool = test_pool().await;
    let run_id = RunId::new();
    let stage_execution_id = StageExecutionId::new();
    let agent_execution_id = AgentExecutionId::new();
    let retry_authority_id = format!("p091-retry-authority:{stage_execution_id}");
    let now = Utc::now();

    let idea_id = domain::ids::IdeaId::new();
    crate::repos::ideas::insert(
        &pool,
        &domain::idea::Idea {
            id: idea_id,
            title: "targeted stale close recovery".to_string(),
            body: "targeted retry output already settled".to_string(),
            workspace_root_path: Some("/tmp/chainworks-test".to_string()),
            status: domain::idea::IdeaStatus::Active,
            created_at: now,
            ..crate::test_records::idea()
        },
    )
    .await
    .expect("insert idea");
    crate::repos::runs::insert(
        &pool,
        &domain::run::Run {
            id: run_id,
            idea_id,
            status: domain::run::RunStatus::Running,
            workflow_id: "test-workflow".to_string(),
            workflow_title: "Test Workflow".to_string(),
            workspace_root: "/tmp/chainworks-test".to_string(),
            artifact_root: "/tmp/chainworks-test/.chainworks".to_string(),
            started_at: now,
            current_state: Some("implementation_review".to_string()),
            ..crate::test_records::run()
        },
    )
    .await
    .expect("insert run");
    crate::repos::stages::insert(
        &pool,
        &domain::stage::StageExecution {
            id: stage_execution_id,
            run_id,
            stage_id: "implementation_review".to_string(),
            label: "Implementation Review".to_string(),
            status: domain::stage::StageStatus::Running,
            iteration: 1,
            attempt_number: 2,
            started_at: now,
            owner_agent: Some("prepush_code_reviewer".to_string()),
            provider: Some("codex".to_string()),
            model: Some("gpt-5.6".to_string()),
            retry_reason: Some("operator_targeted_retry:prepush_code_reviewer".to_string()),
            ..crate::test_records::stage_execution()
        },
    )
    .await
    .expect("insert stage execution");
    crate::repos::agent_executions::insert(
        &pool,
        &domain::agent::AgentExecution {
            id: agent_execution_id,
            stage_execution_id: Some(stage_execution_id),
            agent_id: "prepush_code_reviewer".to_string(),
            provider: "codex".to_string(),
            model: Some("gpt-5.6".to_string()),
            started_at: now - Duration::minutes(30),
            completed_at: Some(now - Duration::minutes(1)),
            status: AgentStatus::Completed,
            session_reuse_scope: Some("none".to_string()),
            ..crate::test_records::agent_execution()
        },
    )
    .await
    .expect("insert completed agent execution");
    let mut facts =
        domain::agent::AgentExecutionRuntimeFacts::defaults_for(agent_execution_id, now);
    facts.output_settlement =
        domain::agent::AgentOutputSettlement::ValidOutputsFromCompletedExecution;
    facts.valid_required_outputs = true;
    crate::repos::agent_execution_runtime_facts::upsert(&pool, &facts)
        .await
        .expect("insert runtime facts");
    sqlx::query(
        r#"INSERT INTO retry_stage_execution_authorities
           (id, run_id, stage_id, target_stage_execution_id, entry_kind,
            source_invoke_work_item_id, source_agent_execution_id, authority_state, created_at, updated_at)
           VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)"#,
    )
    .bind(&retry_authority_id)
    .bind(run_id.to_string())
    .bind("implementation_review")
    .bind(stage_execution_id.to_string())
    .bind("targeted_agent_retry")
    .bind("p058-targeted-retry:source-invoke")
    .bind(agent_execution_id.to_string())
    .bind("active")
    .bind(now.to_rfc3339())
    .bind(now.to_rfc3339())
    .execute(&pool)
    .await
    .expect("insert active retry authority");
    enqueue(
        &pool,
        &running_invoke(
            "targeted-invoke-close-hung-after-output",
            run_id,
            "implementation_review",
            now,
            serde_json::json!({
                "run_id": run_id.to_string(),
                "stage_id": "implementation_review",
                "stage_execution_id": stage_execution_id.to_string(),
                "target_stage_execution_id": stage_execution_id.to_string(),
                "retry_authority_id": retry_authority_id,
                "targeted_retry": {
                    "retry_authority_id": retry_authority_id,
                    "target_stage_execution_id": stage_execution_id.to_string(),
                    "reason": "operator_targeted_retry",
                    "source_stage_execution_id": StageExecutionId::new().to_string(),
                    "source_agent_execution_id": AgentExecutionId::new().to_string(),
                    "source_work_item_id": "p060-dynamic:source-stage:plan:4",
                    "provider_fallback": {
                        "from_backend_profile_id": "claude_design_medium",
                        "from_provider": "claude_acp",
                        "reason": "current_catalog_binding_changed",
                        "to_backend_profile_id": "gemini_review_pro",
                        "to_provider": "gemini_acp"
                    }
                },
                "p058_claimed": {
                    "agent_execution_id": agent_execution_id.to_string(),
                    "session_generation_id": uuid::Uuid::new_v4().to_string(),
                    "artifact_claim_key": {
                        "agent_execution_id": agent_execution_id.to_string(),
                        "owner_id": stage_execution_id.to_string(),
                        "owner_kind": "stage_execution",
                        "run_id": run_id.to_string(),
                        "source_work_item_id": "targeted-invoke-close-hung-after-output",
                        "stage_execution_id": stage_execution_id.to_string()
                    }
                }
            })
            .to_string(),
        ),
    )
    .await
    .expect("insert running targeted work item");
    let claim_key = domain::artifact_contracts::ArtifactSourceGenerationClaimKey {
        run_id,
        owner_kind: domain::mediation::OwnerKind::StageExecution,
        owner_id: stage_execution_id.to_string(),
        stage_execution_id: Some(stage_execution_id),
        agent_execution_id,
        source_work_item_id: "targeted-invoke-close-hung-after-output".to_string(),
    };
    crate::repos::artifact_contracts::insert_source_generation_claim(
        &pool,
        closed_claim(claim_key, uuid::Uuid::new_v4().to_string(), now),
    )
    .await
    .expect("insert closed source claim");

    let completed = complete_running_invoke_agents_with_terminal_valid_outputs_on_startup(
        &pool,
        "startup_repair_completed_agent_valid_outputs",
    )
    .await
    .expect("complete stale running targeted invoke");

    assert_eq!(completed, 1);
    let item = find_by_id(&pool, "targeted-invoke-close-hung-after-output")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(item.status, WorkItemStatus::Completed);
    let advance = find_by_id(
        &pool,
        "advance-after-invoke:targeted-invoke-close-hung-after-output",
    )
    .await
    .unwrap()
    .expect("post-invoke advance");
    assert_eq!(advance.status, WorkItemStatus::Pending);
}

#[tokio::test]
async fn proposal_061_host_interruption_requeue_ignores_other_stage_attempts() {
    let pool = test_pool().await;
    let run_id = RunId::new();
    let stage_execution_id = StageExecutionId::new();
    let other_stage_execution_id = StageExecutionId::new();
    let now = Utc::now();
    enqueue(
        &pool,
        &running_invoke(
            "invoke-other-attempt",
            run_id,
            "code",
            now,
            serde_json::json!({
                "stage_id": "code",
                "stage_execution_id": other_stage_execution_id.to_string(),
                "p058_claimed": {
                    "agent_execution_id": domain::ids::AgentExecutionId::new().to_string()
                }
            })
            .to_string(),
        ),
    )
    .await
    .expect("insert other attempt");

    let requeued = requeue_running_invoke_agent_by_stage_for_host_interruption(
        &pool,
        run_id,
        "code",
        stage_execution_id,
        now + Duration::seconds(5),
    )
    .await
    .expect("requeue host interruption work");

    assert!(requeued.is_empty());
    let items = list_by_run(&pool, run_id).await.expect("list by run");
    assert_eq!(items[0].status, WorkItemStatus::Running);
}
