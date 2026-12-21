#[path = "fixtures/artifact_generation.rs"]
mod generation;
#[path = "../../domain/test-support/records.rs"]
mod test_records;
#[path = "fixtures/workflow_records.rs"]
mod workflow;

use chrono::Utc;
use db::repos::{
    agent_execution_runtime_facts, agent_executions, agent_retry_budget_ledger, artifact_contracts,
    artifacts, escalation, ideas, runs, stages, work_items,
};
use db::work_item::{WorkItem, WorkItemKind, WorkItemStatus};
use domain::agent::{
    AgentExecution, AgentExecutionRuntimeFacts, AgentFailureKind, AgentOutputSettlement,
    ArtifactSourceClaimState, OperatorActionHint,
};
use domain::artifact::Artifact;
use domain::artifact_contracts::{
    ActiveArtifactGenerationInput, ArtifactSourceGenerationClaim, ArtifactSourceGenerationClaimKey,
    SourceGenerationImportDecision,
};
use domain::escalation::{EscalationEvent, EscalationExecutionMetadata, EscalationLedger};
use domain::idea::Idea;
use domain::ids::{AgentExecutionId, ArtifactId, IdeaId, RunId, StageExecutionId};
use domain::mediation::OwnerKind;
use domain::run::Run;

async fn test_pool() -> sqlx::PgPool {
    let pool = crate::pg_fixture::open("").await.unwrap();
    let writer = std::sync::Arc::new(db::writer::DbWriter::new(pool.clone()));
    db::writer::register_shared_writer(&pool, writer)
        .await
        .expect("test shared DbWriter registration failed");
    pool
}

fn make_run(run_id: RunId, idea_id: IdeaId) -> Run {
    Run {
        artifact_root: "/tmp/artifacts".into(),
        current_state: Some("state_1".into()),
        ..workflow::running_run(run_id, idea_id, "wf", "Workflow", Utc::now())
    }
}

async fn seed_execution(
    pool: &sqlx::PgPool,
) -> (RunId, StageExecutionId, AgentExecutionId, String) {
    use db::writer::{register_shared_writer, DbWriter};
    use std::sync::Arc;
    // P075 DbWriter must be registered before calling repos that use execute_repository_write!.
    let writer = Arc::new(DbWriter::new(pool.clone()));
    register_shared_writer(pool, writer).await.unwrap();
    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let stage_execution_id = StageExecutionId::new();
    let agent_execution_id = AgentExecutionId::new();
    let source_work_item_id = uuid::Uuid::new_v4().to_string();
    ideas::insert(
        pool,
        &Idea {
            body: "Body".into(),
            ..workflow::active_idea(idea_id, "Idea", Utc::now())
        },
    )
    .await
    .unwrap();
    runs::insert(pool, &make_run(run_id, idea_id))
        .await
        .unwrap();
    stages::insert(
        pool,
        &workflow::running_stage(stage_execution_id, run_id, "state_1", "State 1", Utc::now()),
    )
    .await
    .unwrap();
    agent_executions::insert(
        pool,
        &AgentExecution {
            id: agent_execution_id,
            owner_execution_lineage_id: Some(stage_execution_id.to_string()),
            session_lineage_id: Some("lineage-1".into()),
            session_generation_id: Some("generation-1".into()),
            invocation_owner_key: Some("owner-key".into()),
            session_reuse_scope: Some("same_agent_family_within_run".into()),
            session_family_id: Some("family-1".into()),
            session_reuse_disposition: Some("fresh".into()),
            ..crate::test_records::test_execution(Some(stage_execution_id))
        },
    )
    .await
    .unwrap();
    (
        run_id,
        stage_execution_id,
        agent_execution_id,
        source_work_item_id,
    )
}

async fn seed_escalation_launch(
    pool: &sqlx::PgPool,
    run_id: RunId,
    agent_execution_id: AgentExecutionId,
    now: chrono::DateTime<Utc>,
    ledger: &str,
    policy: &str,
) {
    escalation::insert_ledger(
        pool,
        &EscalationLedger {
            id: ledger.into(),
            stage_id: "state_1".into(),
            agent_id: "code_writer".into(),
            policy_id: "policy-p058".into(),
            policy_hash: policy.into(),
            status_raw: "active".into(),
            current_tier_id: Some("primary_retry".into()),
            current_tier_kind_raw: Some("same_backend_retry".into()),
            trigger_raw: Some("contract_output_failure".into()),
            created_at: now,
            updated_at: now,
            ..crate::test_records::test_escalation_ledger(run_id)
        },
    )
    .await
    .unwrap();
    escalation::insert_execution_metadata(
        pool,
        &EscalationExecutionMetadata {
            agent_execution_id,
            escalation_ledger_id: ledger.into(),
            created_at: now,
            updated_at: now,
            ..crate::test_records::test_escalation_metadata()
        },
    )
    .await
    .unwrap();
}

fn stage_claim_key(
    run_id: RunId,
    stage_execution_id: StageExecutionId,
    agent_execution_id: AgentExecutionId,
    source_work_item_id: &str,
) -> ArtifactSourceGenerationClaimKey {
    ArtifactSourceGenerationClaimKey {
        run_id,
        owner_kind: OwnerKind::StageExecution,
        owner_id: stage_execution_id.to_string(),
        stage_execution_id: Some(stage_execution_id),
        agent_execution_id,
        source_work_item_id: source_work_item_id.to_owned(),
    }
}

fn active_claim(
    key: ArtifactSourceGenerationClaimKey,
    created_at: chrono::DateTime<Utc>,
    updated_at: chrono::DateTime<Utc>,
) -> ArtifactSourceGenerationClaim {
    ArtifactSourceGenerationClaim {
        key,
        current_session_generation_id: Some("generation-1".into()),
        claim_state: ArtifactSourceClaimState::Active,
        superseding_work_item_id: None,
        superseded_by_agent_execution_id: None,
        supersession_journal_id: None,
        superseded_at: None,
        closed_at: None,
        created_at,
        updated_at,
    }
}

#[tokio::test]
async fn proposal_058_runtime_facts_upsert_preserves_unknown_raw_debug() {
    let pool = test_pool().await;
    let (run_id, stage_execution_id, agent_execution_id, _work_item_id) =
        seed_execution(&pool).await;
    let ledger = agent_retry_budget_ledger::upsert_quota_failure(
        &pool,
        run_id,
        stage_execution_id,
        agent_execution_id,
        Some(Utc::now() + chrono::Duration::minutes(30)),
    )
    .await
    .unwrap();
    let now = Utc::now();
    let mut facts = AgentExecutionRuntimeFacts::defaults_for(agent_execution_id, now);
    facts.failure_kind = Some(AgentFailureKind::ProviderQuota);
    facts.failure_kind_raw_debug = Some("future_provider_quota_variant".into());
    facts.failure_message_redacted = Some("limit resets 10pm Asia/Nicosia".into());
    facts.retry_after = Some(now);
    facts.operator_action_hint = Some(OperatorActionHint::WaitUntilRetryAfter);
    facts.output_settlement = AgentOutputSettlement::MissingRequiredOutputs;
    facts.quota_ledger_id = Some(ledger.id.clone());
    agent_execution_runtime_facts::upsert(&pool, &facts)
        .await
        .unwrap();

    let read = agent_execution_runtime_facts::find_by_execution_id(&pool, agent_execution_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(read.failure_kind, Some(AgentFailureKind::ProviderQuota));
    assert_eq!(
        read.failure_kind_raw_debug.as_deref(),
        Some("future_provider_quota_variant")
    );
    assert_eq!(
        read.operator_action_hint,
        Some(OperatorActionHint::WaitUntilRetryAfter)
    );
    assert_eq!(
        read.output_settlement,
        AgentOutputSettlement::MissingRequiredOutputs
    );
    assert_eq!(read.quota_ledger_id.as_deref(), Some(ledger.id.as_str()));
}

#[tokio::test]
async fn proposal_058_session_reuse_update_preserves_valid_output_settlement_for_completion_guard()
{
    let pool = test_pool().await;
    let (run_id, stage_execution_id, agent_execution_id, source_work_item_id) =
        seed_execution(&pool).await;
    let now = Utc::now();
    let claim_key = stage_claim_key(
        run_id,
        stage_execution_id,
        agent_execution_id,
        &source_work_item_id,
    );
    artifact_contracts::insert_source_generation_claim(
        &pool,
        ArtifactSourceGenerationClaim {
            claim_state: ArtifactSourceClaimState::Closed,
            closed_at: Some(now),
            ..active_claim(claim_key.clone(), now, now)
        },
    )
    .await
    .unwrap();
    agent_executions::update_completed(
        &pool,
        agent_execution_id,
        domain::agent::AgentStatus::Completed,
        now,
    )
    .await
    .unwrap();

    let mut facts = AgentExecutionRuntimeFacts::defaults_for(agent_execution_id, now);
    facts.output_settlement = AgentOutputSettlement::ValidOutputsFromCompletedExecution;
    facts.valid_required_outputs = true;
    agent_execution_runtime_facts::upsert(&pool, &facts)
        .await
        .unwrap();

    agent_execution_runtime_facts::update_session_reuse_reason(
        &pool,
        agent_execution_id,
        "same_family_within_run",
        now + chrono::Duration::seconds(1),
    )
    .await
    .unwrap();

    let read = agent_execution_runtime_facts::find_by_execution_id(&pool, agent_execution_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        read.output_settlement,
        AgentOutputSettlement::ValidOutputsFromCompletedExecution
    );
    assert!(read.valid_required_outputs);
    assert_eq!(
        read.session_reuse_reason.as_deref(),
        Some("same_family_within_run")
    );

    work_items::enqueue(
        &pool,
        &WorkItem {
            id: source_work_item_id.clone(),
            kind: WorkItemKind::InvokeAgent,
            payload_json: serde_json::json!({
                "run_id": run_id.to_string(),
                "stage_execution_id": stage_execution_id.to_string(),
                "p058_claimed": {
                    "agent_execution_id": agent_execution_id.to_string(),
                    "artifact_claim_key": claim_key
                }
            })
            .to_string(),
            status: WorkItemStatus::Running,
            run_id: Some(run_id),
            stage_id: Some("state_1".into()),
            created_at: now,
            scheduled_at: now,
            attempt_count: 1,
            last_error: None,
        },
    )
    .await
    .unwrap();

    work_items::complete(&pool, &source_work_item_id)
        .await
        .expect("preserved valid runtime facts should satisfy InvokeAgent completion guard");
}

#[tokio::test]
async fn proposal_058_counts_recent_escalation_launches_for_storm_detection() {
    let pool = test_pool().await;
    let (run_id, _stage_execution_id, agent_execution_id, _work_item_id) =
        seed_execution(&pool).await;
    let now = Utc::now();
    seed_escalation_launch(
        &pool,
        run_id,
        agent_execution_id,
        now,
        "ledger-p058-recent-launches",
        "sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
    )
    .await;

    let recent = escalation::count_recent_metas_by_ledger(
        &pool,
        "ledger-p058-recent-launches",
        now - chrono::Duration::seconds(300),
    )
    .await
    .unwrap();
    let future = escalation::count_recent_metas_by_ledger(
        &pool,
        "ledger-p058-recent-launches",
        now + chrono::Duration::seconds(1),
    )
    .await
    .unwrap();

    assert_eq!(recent, 1);
    assert_eq!(future, 0);
}

#[tokio::test]
async fn proposal_058_late_frame_event_and_runtime_facts_share_transaction() {
    let pool = test_pool().await;
    let (run_id, _stage_execution_id, agent_execution_id, _work_item_id) =
        seed_execution(&pool).await;
    let now = Utc::now();
    seed_escalation_launch(
        &pool,
        run_id,
        agent_execution_id,
        now,
        "ledger-p058-late-frame",
        "sha256:abcdefabcdefabcdefabcdefabcdefabcdefabcdefabcdefabcdefabcdefabcd",
    )
    .await;

    let before_late_frame =
        db::metrics::get_counter("escalation_provider_late_frame_after_detach_total");
    let before_pause =
        db::metrics::get_counter("escalation_pause_total:provider_session_force_detached");
    let mut rollback_tx = pool.begin().await.unwrap();
    let mut facts = AgentExecutionRuntimeFacts::defaults_for(agent_execution_id, now);
    facts.output_settlement = AgentOutputSettlement::IgnoredLateOutputs;
    facts.late_output_count = 1;
    facts.ignored_late_output_count = 1;
    agent_execution_runtime_facts::upsert_tx(&mut rollback_tx, &facts)
        .await
        .unwrap();
    escalation::insert_event_tx(
        &mut rollback_tx,
        &EscalationEvent {
            id: "p058-late-frame-rollback".into(),
            event_kind_raw: "escalation.provider_late_frame_after_detach".into(),
            pause_reason_raw: Some("provider_session_force_detached".into()),
            payload_json: Some(r#"{"event_kind_raw":"escalation.provider_late_frame_after_detach","tier_id":"primary_retry","tier_kind_raw":"same_backend_retry","trigger_raw":"contract_output_failure","digest_version":"escalation_blocker_digest_v1","redacted_evidence_ref":"sha256:abcdefabcdefabcdefabcdefabcdefabcdefabcdefabcdefabcdefabcdefabcd"}"#.into()),
            created_at: now,
            ..crate::test_records::test_escalation_event()
        },
    )
    .await
    .unwrap();
    rollback_tx.rollback().await.unwrap();

    assert!(
        agent_execution_runtime_facts::find_by_execution_id(&pool, agent_execution_id)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        escalation::find_events_by_ledger(&pool, "ledger-p058-late-frame")
            .await
            .unwrap()
            .is_empty()
    );

    let mut commit_tx = pool.begin().await.unwrap();
    let meta = escalation::find_execution_metadata_for_agent_tx(
        &mut commit_tx,
        &agent_execution_id.to_string(),
    )
    .await
    .unwrap()
    .expect("escalation metadata must be visible inside the commit transaction");
    assert_eq!(meta.escalation_ledger_id, "ledger-p058-late-frame");
    agent_execution_runtime_facts::upsert_tx(&mut commit_tx, &facts)
        .await
        .unwrap();
    escalation::insert_event_tx(
        &mut commit_tx,
        &EscalationEvent {
            id: "p058-late-frame-commit".into(),
            event_kind_raw: "escalation.provider_late_frame_after_detach".into(),
            tier_id: Some(meta.tier_id),
            tier_kind_raw: Some(meta.tier_kind_raw),
            trigger_raw: meta.trigger_raw,
            pause_reason_raw: Some("provider_session_force_detached".into()),
            payload_json: Some(r#"{"event_kind_raw":"escalation.provider_late_frame_after_detach","tier_id":"primary_retry","tier_kind_raw":"same_backend_retry","trigger_raw":"contract_output_failure","digest_version":"escalation_blocker_digest_v1","redacted_evidence_ref":"sha256:abcdefabcdefabcdefabcdefabcdefabcdefabcdefabcdefabcdefabcdefabcd"}"#.into()),
            created_at: now,
            ..crate::test_records::test_escalation_event()
        },
    )
    .await
    .unwrap();
    commit_tx.commit().await.unwrap();

    let events = escalation::find_events_by_ledger(&pool, "ledger-p058-late-frame")
        .await
        .unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(
        events[0].event_kind_raw,
        "escalation.provider_late_frame_after_detach"
    );
    assert_eq!(
        db::metrics::get_counter("escalation_provider_late_frame_after_detach_total"),
        before_late_frame + 2,
        "metrics emit when the authoritative event is written"
    );
    assert_eq!(
        db::metrics::get_counter("escalation_pause_total:provider_session_force_detached"),
        before_pause + 2,
        "pause metric is labeled by durable pause reason"
    );
}

#[tokio::test]
async fn proposal_058_unknown_failure_kind_backfills_raw_debug_from_stored_value() {
    let pool = test_pool().await;
    let (_run_id, _stage_id, agent_execution_id, _work_item_id) = seed_execution(&pool).await;
    let now = Utc::now().to_rfc3339();
    pg_test_support::execute!(
        &pool,
        r#"INSERT INTO agent_execution_runtime_facts
           (agent_execution_id, failure_kind, failure_kind_raw_debug, failure_kind_version,
            failure_message_redacted, failure_message_redaction_version, retry_after,
            operator_action_hint, provider_exit_status, transport_error_code,
            supervision_classification, output_settlement, valid_required_outputs,
            late_output_count, ignored_late_output_count, session_reuse_reason,
            quota_ledger_id, created_at, updated_at)
           VALUES ($1, 'future_provider_shape', NULL, 1, NULL, 1, NULL, NULL,
                   NULL, NULL, NULL, 'none', 0, 0, 0, NULL, NULL, $2, $2)"#,
        agent_execution_id.to_string(),
        now,
    );

    let read = agent_execution_runtime_facts::find_by_execution_id(&pool, agent_execution_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(read.failure_kind, Some(AgentFailureKind::Unknown));
    assert_eq!(
        read.failure_kind_raw_debug.as_deref(),
        Some("future_provider_shape")
    );
}

#[tokio::test]
async fn proposal_058_runtime_facts_quota_ledger_id_is_schema_foreign_key() {
    let pool = test_pool().await;
    let (_run_id, _stage_execution_id, agent_execution_id, _work_item_id) =
        seed_execution(&pool).await;

    let catalog:serde_json::Value=serde_json::from_str(include_str!(
        "../src/session_store/relational/catalog.json")).unwrap();
    let schema=catalog.as_array().unwrap().iter().find(|r|r["name"]=="agent_execution_runtime_facts").unwrap();
    assert!(schema["references"].as_array().unwrap().contains(&serde_json::json!({
        "local":["quota_ledger_id"],"target":"agent_retry_budget_ledger","foreign":["id"],"on_delete":"restrict"
    })));

    let now = Utc::now();
    let mut facts = AgentExecutionRuntimeFacts::defaults_for(agent_execution_id, now);
    facts.quota_ledger_id = Some("missing-ledger-id".into());
    let error = agent_execution_runtime_facts::upsert(&pool, &facts)
        .await
        .expect_err("dangling quota_ledger_id should violate the FK");
    assert!(
        error.downcast_ref::<sqlx::Error>().and_then(|e|e.as_database_error())
            .is_some_and(|db|db.code().as_deref()==Some("23503") && db.message().contains("agent_retry_budget_ledger")),
        "unexpected FK error: {error:#}"
    );
}

#[tokio::test]
async fn proposal_058_quota_ledger_idempotency_key_is_execution_scoped() {
    let pool = test_pool().await;
    let (run_id, stage_execution_id, agent_execution_id, _work_item_id) =
        seed_execution(&pool).await;
    let retry_after = Utc::now() + chrono::Duration::minutes(30);

    let first = agent_retry_budget_ledger::upsert_quota_failure(
        &pool,
        run_id,
        stage_execution_id,
        agent_execution_id,
        Some(retry_after),
    )
    .await
    .unwrap();
    let second = agent_retry_budget_ledger::upsert_quota_failure(
        &pool,
        run_id,
        stage_execution_id,
        agent_execution_id,
        Some(retry_after),
    )
    .await
    .unwrap();

    assert_eq!(first.id, second.id);
    assert_eq!(first.failure_kind, AgentFailureKind::ProviderQuota);
    assert_eq!(first.retry_after, Some(retry_after));
    assert_eq!(first.normal_budget_consumed, false);
    assert_eq!(first.state, "waiting_for_reset");
    assert!(first.idempotency_key.contains(&run_id.to_string()));
    assert!(first
        .idempotency_key
        .contains(&stage_execution_id.to_string()));
    assert!(first
        .idempotency_key
        .contains(&agent_execution_id.to_string()));
    assert!(first.idempotency_key.contains("provider_quota"));
}

#[tokio::test]
async fn proposal_058_retry_enqueue_pending_supersession_blocks_late_import() {
    let pool = test_pool().await;
    let (run_id, stage_execution_id, agent_execution_id, source_work_item_id) =
        seed_execution(&pool).await;
    let key = stage_claim_key(
        run_id,
        stage_execution_id,
        agent_execution_id,
        &source_work_item_id,
    );
    artifact_contracts::insert_source_generation_claim(
        &pool,
        active_claim(key.clone(), Utc::now(), Utc::now()),
    )
    .await
    .unwrap();
    let retry_work_item = WorkItem {
        id: "retry-work-item-1".into(),
        kind: WorkItemKind::InvokeAgent,
        payload_json: "{}".into(),
        status: WorkItemStatus::Pending,
        run_id: Some(run_id),
        stage_id: Some("state_1".into()),
        created_at: Utc::now(),
        scheduled_at: Utc::now(),
        attempt_count: 0,
        last_error: None,
    };
    work_items::enqueue(&pool, &retry_work_item).await.unwrap();
    artifact_contracts::mark_claim_superseded_pending_retry(
        &pool,
        &key,
        &retry_work_item.id,
        "journal-1",
    )
    .await
    .unwrap();

    let decision = artifact_contracts::import_generation_with_claim_cas(
        &pool,
        &key,
        "generation-1",
        ActiveArtifactGenerationInput {
            source_agent_execution_id: Some(agent_execution_id.to_string()),
            source_stage_execution_id: Some(stage_execution_id.to_string()),
            source_session_generation_id: Some("generation-1".into()),
            source_work_item_id: Some(source_work_item_id),
            ..generation::prepush_generation(
                run_id,
                ArtifactId::new(),
                "artifact-generation-old",
                "PASS",
            )
        },
    )
    .await
    .unwrap();

    assert_eq!(decision, SourceGenerationImportDecision::IgnoredLateOutputs);
    let active = artifact_contracts::canonical_contract_field(
        &pool,
        run_id,
        "prepush_review_report",
        "status",
    )
    .await
    .unwrap();
    assert_eq!(active, None);
    let projection = artifact_contracts::find_run_state_projection(&pool, run_id)
        .await
        .unwrap()
        .expect("ignored-late evidence rebuilds projection");
    let invalid_required = projection
        .active_index_json
        .get("invalid_required_artifacts")
        .and_then(|value| value.as_array())
        .expect("invalid required artifact evidence array");
    assert!(
        invalid_required.iter().any(|entry| {
            entry
                .get("output_settlement")
                .and_then(|value| value.as_str())
                == Some("ignored_late_outputs")
                && entry.get("raw_status").and_then(|value| value.as_str()) == Some("PASS")
        }),
        "ignored-late generation should be present in projection evidence: {invalid_required:?}"
    );
    let claim = artifact_contracts::load_source_generation_claim(&pool, &key)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        claim.claim_state,
        ArtifactSourceClaimState::SupersededPendingRetry
    );
    assert_eq!(
        claim.superseding_work_item_id.as_deref(),
        Some("retry-work-item-1")
    );
}

#[tokio::test]
async fn proposal_058_import_before_supersession_keeps_accepted_active_truth() {
    let pool = test_pool().await;
    let (run_id, stage_execution_id, agent_execution_id, source_work_item_id) =
        seed_execution(&pool).await;
    let key = stage_claim_key(
        run_id,
        stage_execution_id,
        agent_execution_id,
        &source_work_item_id,
    );
    artifact_contracts::insert_source_generation_claim(
        &pool,
        active_claim(key.clone(), Utc::now(), Utc::now()),
    )
    .await
    .unwrap();

    let decision = artifact_contracts::import_generation_with_claim_cas(
        &pool,
        &key,
        "generation-1",
        ActiveArtifactGenerationInput {
            source_agent_execution_id: Some(agent_execution_id.to_string()),
            source_stage_execution_id: Some(stage_execution_id.to_string()),
            source_session_generation_id: Some("generation-1".into()),
            source_work_item_id: Some(source_work_item_id.clone()),
            ..generation::prepush_generation(
                run_id,
                ArtifactId::new(),
                "accepted-before-retry",
                "PASS",
            )
        },
    )
    .await
    .unwrap();
    assert_eq!(decision, SourceGenerationImportDecision::Activated);

    artifact_contracts::mark_claim_superseded_pending_retry(
        &pool,
        &key,
        "retry-work-item-after-accept",
        "journal-after-accept",
    )
    .await
    .unwrap();

    let active = artifact_contracts::canonical_contract_field(
        &pool,
        run_id,
        "prepush_review_report",
        "status",
    )
    .await
    .unwrap();
    assert_eq!(active, Some(serde_json::json!("pass")));
    let claim = artifact_contracts::load_source_generation_claim(&pool, &key)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        claim.claim_state,
        ArtifactSourceClaimState::SupersededPendingRetry
    );
}

#[tokio::test]
async fn proposal_058_ignored_late_projection_and_runtime_facts_commit_or_rollback_together() {
    let pool = test_pool().await;
    let (run_id, stage_execution_id, agent_execution_id, source_work_item_id) =
        seed_execution(&pool).await;
    let key = stage_claim_key(
        run_id,
        stage_execution_id,
        agent_execution_id,
        &source_work_item_id,
    );
    artifact_contracts::insert_source_generation_claim(
        &pool,
        ArtifactSourceGenerationClaim {
            claim_state: ArtifactSourceClaimState::SupersededPendingRetry,
            superseding_work_item_id: Some("retry-work-item-1".into()),
            supersession_journal_id: Some("journal-1".into()),
            superseded_at: Some(Utc::now()),
            ..active_claim(key.clone(), Utc::now(), Utc::now())
        },
    )
    .await
    .unwrap();

    let input = ActiveArtifactGenerationInput {
        source_agent_execution_id: Some(agent_execution_id.to_string()),
        source_stage_execution_id: Some(stage_execution_id.to_string()),
        source_session_generation_id: Some("generation-1".into()),
        source_work_item_id: Some(source_work_item_id),
        ..generation::prepush_generation(
            run_id,
            ArtifactId::new(),
            "ignored-late-commit-or-rollback",
            "PASS",
        )
    };
    let mut facts = AgentExecutionRuntimeFacts::defaults_for(agent_execution_id, Utc::now());
    facts.output_settlement = AgentOutputSettlement::IgnoredLateOutputs;
    facts.ignored_late_output_count = 1;
    facts.late_output_count = 1;

    let import_late_output = async |tx: &mut sqlx::Transaction<'_, sqlx::Postgres>, input| {
        let decision = artifact_contracts::import_generation_with_claim_cas_tx(
            tx,
            &key,
            "generation-1",
            input,
        )
        .await
        .unwrap();
        assert_eq!(decision, SourceGenerationImportDecision::IgnoredLateOutputs);
        agent_execution_runtime_facts::upsert_tx(tx, &facts)
            .await
            .unwrap();
    };

    let mut rollback_tx = pool.begin().await.unwrap();
    import_late_output(&mut rollback_tx, input.clone()).await;
    rollback_tx.rollback().await.unwrap();

    assert!(artifact_contracts::find_run_state_projection(&pool, run_id)
        .await
        .unwrap()
        .is_none());
    assert!(
        agent_execution_runtime_facts::find_by_execution_id(&pool, agent_execution_id)
            .await
            .unwrap()
            .is_none()
    );

    let mut commit_tx = pool.begin().await.unwrap();
    import_late_output(&mut commit_tx, input).await;
    commit_tx.commit().await.unwrap();

    let projection = artifact_contracts::find_run_state_projection(&pool, run_id)
        .await
        .unwrap()
        .expect("ignored-late projection commits with runtime facts");
    assert!(projection
        .active_index_json
        .get("invalid_required_artifacts")
        .and_then(|value| value.as_array())
        .unwrap()
        .iter()
        .any(|entry| entry
            .get("output_settlement")
            .and_then(|value| value.as_str())
            == Some("ignored_late_outputs")));
    let read = agent_execution_runtime_facts::find_by_execution_id(&pool, agent_execution_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        read.output_settlement,
        AgentOutputSettlement::IgnoredLateOutputs
    );
    assert_eq!(read.ignored_late_output_count, 1);
}

#[tokio::test]
async fn proposal_058_import_cas_and_runtime_facts_share_transaction_boundary() {
    let pool = test_pool().await;
    let (run_id, stage_execution_id, agent_execution_id, source_work_item_id) =
        seed_execution(&pool).await;
    let key = stage_claim_key(
        run_id,
        stage_execution_id,
        agent_execution_id,
        &source_work_item_id,
    );
    artifact_contracts::insert_source_generation_claim(
        &pool,
        active_claim(key.clone(), Utc::now(), Utc::now()),
    )
    .await
    .unwrap();

    let artifact_id = ArtifactId::new();
    let artifact = Artifact {
        id: artifact_id,
        stage_id: "state_1".into(),
        agent_id: "code_writer".into(),
        name: "prepush_review_report".into(),
        contract_id: "prepush_review_v1".into(),
        file_path: "review/prepush.json".into(),
        size_bytes: Some(128),
        provider: "claude".into(),
        model: Some("sonnet".into()),
        ..crate::test_records::test_artifact(run_id)
    };
    let input = ActiveArtifactGenerationInput {
        source_agent_execution_id: Some(agent_execution_id.to_string()),
        source_stage_execution_id: Some(stage_execution_id.to_string()),
        source_session_generation_id: Some("generation-1".into()),
        source_work_item_id: Some(source_work_item_id),
        ..generation::prepush_generation(
            run_id,
            artifact_id,
            "artifact-generation-commit-or-rollback",
            "PASS",
        )
    };
    let mut facts = AgentExecutionRuntimeFacts::defaults_for(agent_execution_id, Utc::now());
    facts.output_settlement = AgentOutputSettlement::ValidOutputsFromCompletedExecution;
    facts.valid_required_outputs = true;

    let import_artifact = async |tx: &mut sqlx::Transaction<'_, sqlx::Postgres>, input| {
        artifacts::insert_tx(tx, &artifact).await.unwrap();
        let decision = artifact_contracts::import_generation_with_claim_cas_tx(
            tx,
            &key,
            "generation-1",
            input,
        )
        .await
        .unwrap();
        assert_eq!(decision, SourceGenerationImportDecision::Activated);
        agent_execution_runtime_facts::upsert_tx(tx, &facts)
            .await
            .unwrap();
        artifact_contracts::close_source_generation_claim_tx(tx, &key)
            .await
            .unwrap();
    };

    let mut rollback_tx = pool.begin().await.unwrap();
    import_artifact(&mut rollback_tx, input.clone()).await;
    rollback_tx.rollback().await.unwrap();

    assert_eq!(
        artifact_contracts::canonical_contract_field(
            &pool,
            run_id,
            "prepush_review_report",
            "status"
        )
        .await
        .unwrap(),
        None
    );
    assert!(
        agent_execution_runtime_facts::find_by_execution_id(&pool, agent_execution_id)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        artifacts::find_by_id(&pool, artifact_id)
            .await
            .unwrap()
            .is_none(),
        "declared artifact row must roll back with contract import"
    );
    let claim = artifact_contracts::load_source_generation_claim(&pool, &key)
        .await
        .unwrap()
        .expect("claim should survive rolled-back import");
    assert_eq!(claim.claim_state, ArtifactSourceClaimState::Active);

    let mut commit_tx = pool.begin().await.unwrap();
    import_artifact(&mut commit_tx, input).await;
    commit_tx.commit().await.unwrap();
    artifact_contracts::export_projection_files(&pool, run_id)
        .await
        .unwrap();

    assert_eq!(
        artifact_contracts::canonical_contract_field(
            &pool,
            run_id,
            "prepush_review_report",
            "status"
        )
        .await
        .unwrap(),
        Some(serde_json::json!("pass"))
    );
    let read = agent_execution_runtime_facts::find_by_execution_id(&pool, agent_execution_id)
        .await
        .unwrap()
        .unwrap();
    assert!(read.valid_required_outputs);
    let artifact_read = artifacts::find_by_id(&pool, artifact_id)
        .await
        .unwrap()
        .expect("declared artifact row should commit with accepted import");
    assert_eq!(artifact_read.contract_id, "prepush_review_v1");
    let claim = artifact_contracts::load_source_generation_claim(&pool, &key)
        .await
        .unwrap()
        .expect("claim should commit closed with accepted import");
    assert_eq!(claim.claim_state, ArtifactSourceClaimState::Closed);
}

#[cfg(test)]
mod pg_fixture {
    include!(concat!(env!("CARGO_MANIFEST_DIR"), "/../db/src/test_postgres.rs"));
}
