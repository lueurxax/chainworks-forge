use chrono::Utc;
use db::pool::create_pool;
use db::repos::{ideas, output_contract_repair as ocr_repo, runs, stages};
use domain::idea::{Idea, IdeaStatus};
use domain::ids::{AgentExecutionId, IdeaId, RunId, StageExecutionId};
use domain::output_contract_repair::{
    LeaseKind, LeaseState, OutputContractRepairEventRow, OutputContractRepairLeaseRow,
};
use domain::run::{Run, RunStatus};
use domain::stage::{StageExecution, StageStatus};

async fn setup_db() -> sqlx::SqlitePool {
    let pool = create_pool("sqlite::memory:")
        .await
        .expect("in-memory pool failed");
    let writer = std::sync::Arc::new(db::writer::DbWriter::new(pool.clone()));
    db::writer::register_shared_writer(&pool, writer)
        .await
        .expect("test shared DbWriter registration failed");
    pool
}

async fn seed_run(pool: &sqlx::SqlitePool) -> (RunId, StageExecutionId) {
    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let stage_id = StageExecutionId::new();

    ideas::insert(
        pool,
        &Idea {
            id: idea_id,
            title: "P079 test".into(),
            body: "body".into(),
            workspace_root_path: None,
            project_key: None,
            status: IdeaStatus::Active,
            created_at: Utc::now(),
            archived_at: None,
        },
    )
    .await
    .unwrap();

    runs::insert(
        pool,
        &Run {
            id: run_id,
            idea_id,
            status: RunStatus::Running,
            workflow_id: "wf-p079".into(),
            workflow_title: "P079".into(),
            workspace_root: "/tmp/ws".into(),
            artifact_root: "/tmp/art".into(),
            started_at: Utc::now(),
            completed_at: None,
            cancellation_requested_at: None,
            cancellation_settled_at: None,
            cancellation_settlement_log: None,
            current_state: None,
            workflow_yaml_path: None,
            agent_catalog_yaml_path: None,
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
            workflow_snapshot_hash: None,
            catalog_snapshot_hash: None,
            workflow_snapshot_json: None,
            catalog_snapshot_json: None,
            drift_detected_at: None,
            drift_details_json: None,
            chainworks_meta_root: None,
            review_routing_json: None,
            closeout_readiness_mode: None,
        },
    )
    .await
    .unwrap();

    stages::insert(
        pool,
        &StageExecution {
            id: stage_id,
            run_id,
            stage_id: "state_test".into(),
            label: "Test".into(),
            status: StageStatus::Running,
            iteration: 1,
            attempt_number: 1,
            settlement_kind: None,
            started_at: Utc::now(),
            completed_at: None,
            owner_agent: None,
            provider: None,
            model: None,
            stage_type: None,
            validation_failure_json: None,
            evidence_packet_json: None,
            recovery_snapshot_json: None,
            retry_reason: None,
        },
    )
    .await
    .unwrap();

    (run_id, stage_id)
}

fn make_event_row(
    run_id: RunId,
    stage_id: StageExecutionId,
    agent_exec_id: AgentExecutionId,
) -> OutputContractRepairEventRow {
    let now = Utc::now().to_rfc3339();
    OutputContractRepairEventRow {
        repair_attempt_id: uuid::Uuid::new_v4().to_string(),
        schema_version: "output_contract_repair.v1".into(),
        run_id: run_id.to_string(),
        stage_execution_id: stage_id.to_string(),
        agent_execution_id: agent_exec_id.to_string(),
        session_generation_id: uuid::Uuid::new_v4().to_string(),
        role: "lead_orchestrator".into(),
        provider_family: "gemini".into(),
        adapter_family: "gemini".into(),
        required_output_mode: "chainworks_output".into(),
        initial_failure_class: "missing_required_outputs".into(),
        initial_failure_subtype: None,
        status: "in_progress".into(),
        presentation_category: "informational".into(),
        recommended_next_action: "continue".into(),
        final_output_settlement: None,
        same_session_repair_json: None,
        transcript_recovery_json: None,
        provider_fallback_json: None,
        provider_plan_evidence_json: None,
        required_outputs_json: "[]".into(),
        permission_decisions_json: "[]".into(),
        repair_budget_consumed: false,
        fallback_budget_consumed: false,
        repair_prompt_template_version: Some("p079_repair_v1".into()),
        recovery_parser_version: Some("p079_recovery_v1".into()),
        policy_feature_flags_json: "[]".into(),
        evidence_artifact_path: None,
        lease_id: None,
        evidence_version: 1,
        projection_integrity: "fresh".into(),
        projection_stale_since: None,
        projection_schema_version: "output_contract_repair_events_v1".into(),
        projection_rebuild_attempts: 0,
        recorded_at: now.clone(),
        created_at: now.clone(),
        updated_at: now,
    }
}

fn make_lease_row(
    event_id: &str,
    run_id: RunId,
    stage_id: StageExecutionId,
    agent_exec_id: AgentExecutionId,
) -> OutputContractRepairLeaseRow {
    let now_ts = Utc::now();
    let expires = now_ts + chrono::Duration::seconds(180);
    let lease_key = format!("lk-{}", uuid::Uuid::new_v4());
    OutputContractRepairLeaseRow {
        lease_key,
        schema_version: "output_contract_repair_leases_v1".into(),
        repair_event_id: event_id.into(),
        run_id: run_id.to_string(),
        stage_execution_id: stage_id.to_string(),
        parent_agent_execution_id: agent_exec_id.to_string(),
        lease_kind: LeaseKind::Repair,
        lease_state: LeaseState::Reserved,
        settled_result: None,
        reclamation_reason: None,
        frozen_fallback_policy_hash: None,
        idempotency_token: uuid::Uuid::new_v4().to_string(),
        lease_owner_principal_id: "test-principal".into(),
        lease_acquired_at: now_ts.to_rfc3339(),
        lease_expires_at: expires.to_rfc3339(),
        lease_seconds: 180,
        dispatch_committed_at: None,
        version: 0,
        infra_retry_count: 0,
        created_at: now_ts.to_rfc3339(),
        updated_at: now_ts.to_rfc3339(),
    }
}

#[tokio::test]
async fn proposal_079_event_row_insert_and_fetch() {
    let pool = setup_db().await;
    let (run_id, stage_id) = seed_run(&pool).await;
    let agent_exec_id = AgentExecutionId::new();

    let event = make_event_row(run_id, stage_id, agent_exec_id);
    let attempt_id = event.repair_attempt_id.clone();

    ocr_repo::insert_repair_event(&pool, &event)
        .await
        .expect("insert_repair_event should succeed");

    let fetched =
        ocr_repo::get_repair_event_by_agent_execution_id(&pool, &agent_exec_id.to_string())
            .await
            .expect("get by agent_execution_id should succeed")
            .expect("row should be present");

    assert_eq!(fetched.repair_attempt_id, attempt_id);
    assert_eq!(fetched.status, "in_progress");
    assert_eq!(fetched.provider_family, "gemini");
    assert_eq!(fetched.initial_failure_class, "missing_required_outputs");
    // recorded_at is required by the approved v1 schema (DEFECT-006).
    assert!(!fetched.recorded_at.is_empty(), "recorded_at must be set");
}

#[tokio::test]
async fn proposal_079_lease_reserved_to_prompt_sent() {
    // REL-r2-1: reserved->prompt_sent transition commits dispatch_committed_at.
    let pool = setup_db().await;
    let (run_id, stage_id) = seed_run(&pool).await;
    let agent_exec_id = AgentExecutionId::new();

    let event = make_event_row(run_id, stage_id, agent_exec_id);
    let attempt_id = event.repair_attempt_id.clone();
    ocr_repo::insert_repair_event(&pool, &event).await.unwrap();

    let lease = make_lease_row(&attempt_id, run_id, stage_id, agent_exec_id);
    let lease_key = lease.lease_key.clone();
    ocr_repo::insert_lease(&pool, &lease).await.unwrap();

    let fetched = ocr_repo::get_lease_by_key(&pool, &lease_key)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(fetched.lease_state, LeaseState::Reserved);
    assert!(fetched.dispatch_committed_at.is_none());

    let dispatch_ts = Utc::now().to_rfc3339();
    ocr_repo::transition_lease_to_prompt_sent(&pool, &lease_key, &dispatch_ts, &dispatch_ts)
        .await
        .expect("reserved->prompt_sent should succeed");

    let after = ocr_repo::get_lease_by_key(&pool, &lease_key)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(after.lease_state, LeaseState::PromptSent);
    assert!(
        after.dispatch_committed_at.is_some(),
        "dispatch_committed_at must be set after prompt_sent"
    );
}

#[tokio::test]
async fn proposal_079_settle_terminal_event_and_lease_atomic() {
    // DEFECT-004 fix: settle_terminal_event_and_lease uses a single transaction.
    let pool = setup_db().await;
    let (run_id, stage_id) = seed_run(&pool).await;
    let agent_exec_id = AgentExecutionId::new();

    let event = make_event_row(run_id, stage_id, agent_exec_id);
    let attempt_id = event.repair_attempt_id.clone();
    ocr_repo::insert_repair_event(&pool, &event).await.unwrap();

    let lease = make_lease_row(&attempt_id, run_id, stage_id, agent_exec_id);
    let lease_key = lease.lease_key.clone();
    ocr_repo::insert_lease(&pool, &lease).await.unwrap();

    let now = Utc::now().to_rfc3339();
    // EXTRA-003 fix: unsafe_continuation maps to blocked_missing_required_outputs (approved schema)
    // with initial_failure_subtype=unsafe_continuation for classification. blocked_unsafe_continuation
    // is not in the approved final_output_settlement enum.
    ocr_repo::settle_terminal_event_and_lease(
        &pool,
        &attempt_id,
        &lease_key,
        "failed",
        "failed",
        "inspect_repair_evidence",
        Some("blocked_missing_required_outputs"),
        "rejected_invalid",
        &now,
    )
    .await
    .expect("settle_terminal_event_and_lease should succeed");

    let event_after = ocr_repo::get_repair_event_by_repair_attempt_id(&pool, &attempt_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(event_after.status, "failed");
    assert_eq!(
        event_after.final_output_settlement.as_deref(),
        Some("blocked_missing_required_outputs")
    );

    let lease_after = ocr_repo::get_lease_by_key(&pool, &lease_key)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(lease_after.lease_state, LeaseState::Settled);
    assert_eq!(
        lease_after.settled_result.as_deref(),
        Some("rejected_invalid")
    );
}

#[tokio::test]
async fn proposal_079_reclamation_reason_enum_values() {
    // Verify that the approved reclamation reason values are accepted.
    let pool = setup_db().await;
    let (run_id, stage_id) = seed_run(&pool).await;
    let agent_exec_id = AgentExecutionId::new();

    let event = make_event_row(run_id, stage_id, agent_exec_id);
    let attempt_id = event.repair_attempt_id.clone();
    ocr_repo::insert_repair_event(&pool, &event).await.unwrap();

    let lease = make_lease_row(&attempt_id, run_id, stage_id, agent_exec_id);
    let lease_key = lease.lease_key.clone();
    ocr_repo::insert_lease(&pool, &lease).await.unwrap();

    let mut tx = pool.begin().await.unwrap();
    // The approved proposal vocabulary is ttl_expired_reserved / ttl_expired_prompt_sent.
    ocr_repo::settle_lease_tx(
        &mut tx,
        &lease_key,
        "unavailable",
        Some("ttl_expired_reserved"),
        &Utc::now().to_rfc3339(),
    )
    .await
    .expect("ttl_expired_reserved must be a valid reclamation_reason value (DEFECT-006)");
    tx.commit().await.unwrap();

    let lease_after = ocr_repo::get_lease_by_key(&pool, &lease_key)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        lease_after.reclamation_reason.as_deref(),
        Some("ttl_expired_reserved")
    );
}

#[tokio::test]
async fn proposal_079_unsafe_continuation_maps_to_approved_settlement() {
    // EXTRA-003 fix: blocked_unsafe_continuation is NOT in the approved final_output_settlement
    // enum (api-contract-r3-001). Unsafe continuation must settle as blocked_missing_required_outputs
    // with initial_failure_subtype=unsafe_continuation. This test verifies the approved mapping
    // is accepted and that the old (rejected) value would fail the CHECK constraint.
    let pool = setup_db().await;
    let (run_id, stage_id) = seed_run(&pool).await;
    let agent_exec_id = AgentExecutionId::new();

    let event = make_event_row(run_id, stage_id, agent_exec_id);
    let attempt_id = event.repair_attempt_id.clone();
    ocr_repo::insert_repair_event(&pool, &event).await.unwrap();

    let now = Utc::now().to_rfc3339();
    // Verify the approved settlement value for unsafe_continuation is accepted.
    ocr_repo::update_repair_event_status(
        &pool,
        &attempt_id,
        "failed",
        "failed",
        "inspect_repair_evidence",
        Some("blocked_missing_required_outputs"),
        &now,
    )
    .await
    .expect(
        "blocked_missing_required_outputs must be accepted for unsafe_continuation (EXTRA-003)",
    );

    let fetched = ocr_repo::get_repair_event_by_repair_attempt_id(&pool, &attempt_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        fetched.final_output_settlement.as_deref(),
        Some("blocked_missing_required_outputs"),
        "unsafe_continuation must settle as blocked_missing_required_outputs per approved schema"
    );
}

#[tokio::test]
async fn proposal_079_blocked_unsafe_continuation_rejected_by_schema() {
    // EXTRA-003 fix: blocked_unsafe_continuation is NOT an approved final_output_settlement value.
    // This regression test proves the DB CHECK constraint rejects it.
    let pool = setup_db().await;
    let (run_id, stage_id) = seed_run(&pool).await;
    let agent_exec_id = AgentExecutionId::new();

    let event = make_event_row(run_id, stage_id, agent_exec_id);
    let attempt_id = event.repair_attempt_id.clone();
    ocr_repo::insert_repair_event(&pool, &event).await.unwrap();

    let now = Utc::now().to_rfc3339();
    let result = ocr_repo::update_repair_event_status(
        &pool,
        &attempt_id,
        "failed",
        "failed",
        "inspect_repair_evidence",
        Some("blocked_unsafe_continuation"),
        &now,
    )
    .await;
    assert!(
        result.is_err(),
        "blocked_unsafe_continuation must be rejected by final_output_settlement CHECK constraint (EXTRA-003)"
    );
}

fn antigravity_event(run_id: RunId, stage_id: StageExecutionId) -> OutputContractRepairEventRow {
    let mut event = make_event_row(run_id, stage_id, AgentExecutionId::new());
    event.provider_family = "antigravity".into();
    event.adapter_family = "antigravity".into();
    event
}

async fn insert_and_read_antigravity_repair(
    pool: &sqlx::SqlitePool,
    run_id: RunId,
    stage_id: StageExecutionId,
) {
    let mut event = antigravity_event(run_id, stage_id);
    let agent_id: AgentExecutionId = event.agent_execution_id.parse().unwrap();
    let lease = make_lease_row(&event.repair_attempt_id, run_id, stage_id, agent_id);
    event.lease_id = Some(lease.lease_key.clone());

    ocr_repo::insert_repair_event_and_lease(pool, &event, &lease)
        .await
        .expect("atomic Antigravity event and lease insert");

    let stored = ocr_repo::get_repair_event_by_repair_attempt_id(pool, &event.repair_attempt_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stored.provider_family, "antigravity");
    assert_eq!(stored.adapter_family, "antigravity");
    assert_eq!(stored.lease_id.as_deref(), Some(lease.lease_key.as_str()));
    let stored_lease = ocr_repo::get_lease_by_key(pool, &lease.lease_key)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stored_lease.repair_event_id, stored.repair_attempt_id);
    assert_eq!(
        stored_lease.parent_agent_execution_id,
        stored.agent_execution_id
    );

    // Reusing an existing lease key fails on the second insert and rolls back
    // the new event. The previous event+lease pair remains intact.
    let mut conflicting_event = antigravity_event(run_id, stage_id);
    let mut conflicting_lease = lease;
    conflicting_lease.repair_event_id = conflicting_event.repair_attempt_id.clone();
    conflicting_lease.parent_agent_execution_id = conflicting_event.agent_execution_id.clone();
    conflicting_event.lease_id = Some(conflicting_lease.lease_key.clone());
    assert!(
        ocr_repo::insert_repair_event_and_lease(pool, &conflicting_event, &conflicting_lease)
            .await
            .is_err()
    );
    assert!(ocr_repo::get_repair_event_by_repair_attempt_id(
        pool,
        &conflicting_event.repair_attempt_id
    )
    .await
    .unwrap()
    .is_none());
}

#[tokio::test]
async fn p111_fresh_schema_records_true_antigravity_identity_atomically() {
    let pool = setup_db().await;
    let (run_id, stage_id) = seed_run(&pool).await;
    insert_and_read_antigravity_repair(&pool, run_id, stage_id).await;

    for (provider, adapter) in [("unknown", "antigravity"), ("antigravity", "unknown")] {
        let mut event = antigravity_event(run_id, stage_id);
        event.provider_family = provider.into();
        event.adapter_family = adapter.into();
        assert!(ocr_repo::insert_repair_event(&pool, &event).await.is_err());
    }
}

async fn repair_indexes_and_triggers(pool: &sqlx::SqlitePool) -> Vec<(String, Option<String>)> {
    sqlx::query_as(
        "SELECT name, sql FROM sqlite_schema WHERE tbl_name GLOB 'output_contract_repair_*' \
         AND type IN ('index', 'trigger') ORDER BY name",
    )
    .fetch_all(pool)
    .await
    .unwrap()
}

async fn p111_assert_linked_history_survives_upgrade(use_production_preflight: bool) {
    use db::migrate::{binary_schema_version, run_preflight, MIGRATOR};
    use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions};

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("p111-upgrade.sqlite");
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(
            SqliteConnectOptions::new()
                .filename(&path)
                .create_if_missing(true)
                .foreign_keys(true)
                .journal_mode(SqliteJournalMode::Wal),
        )
        .await
        .unwrap();
    MIGRATOR.run_to(102, &pool).await.unwrap();
    let writer = std::sync::Arc::new(db::writer::DbWriter::new(pool.clone()));
    db::writer::register_shared_writer(&pool, writer)
        .await
        .unwrap();

    let (run_id, stage_id) = seed_run(&pool).await;
    let parent_id = AgentExecutionId::new();
    let mut event = make_event_row(run_id, stage_id, parent_id);
    let mut lease = make_lease_row(&event.repair_attempt_id, run_id, stage_id, parent_id);
    lease.lease_kind = LeaseKind::Fallback;
    event.lease_id = Some(lease.lease_key.clone());
    ocr_repo::insert_repair_event_and_lease(&pool, &event, &lease)
        .await
        .unwrap();
    let child_id = AgentExecutionId::new().to_string();
    ocr_repo::insert_fallback_parent_link(
        &pool,
        &domain::output_contract_repair::FallbackParentLink {
            fallback_agent_execution_id: child_id.clone(),
            parent_failed_agent_execution_id: parent_id.to_string(),
            repair_event_id: event.repair_attempt_id.clone(),
            lease_key: lease.lease_key.clone(),
            fallback_packet_hash: "original-packet-hash".into(),
            fallback_principal_id: "original-principal".into(),
            fallback_principal_capability_hash: "original-capability-hash".into(),
            fallback_result: Some("accepted".into()),
            created_at: event.created_at.clone(),
            updated_at: event.updated_at.clone(),
        },
    )
    .await
    .unwrap();
    let schema_objects = repair_indexes_and_triggers(&pool).await;

    if use_production_preflight {
        let outcome = run_preflight(&format!("sqlite://{}", path.display()), None)
            .await
            .unwrap();
        assert_eq!(outcome.schema_version, binary_schema_version());
        assert!(outcome.backup_path.unwrap().is_file());
    } else {
        MIGRATOR.run(&pool).await.unwrap();
    }

    assert_eq!(repair_indexes_and_triggers(&pool).await, schema_objects);
    let linked: (String, String, String, String, String, String, String) = sqlx::query_as(
        "SELECT e.repair_attempt_id, e.provider_family, e.adapter_family, l.lease_key, \
                f.fallback_agent_execution_id, f.parent_failed_agent_execution_id, f.fallback_packet_hash \
         FROM output_contract_repair_events e \
         JOIN output_contract_repair_leases l ON l.repair_event_id=e.repair_attempt_id AND l.lease_key=e.lease_id \
         JOIN output_contract_repair_fallback_parent_links f ON f.repair_event_id=e.repair_attempt_id AND f.lease_key=l.lease_key",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        linked,
        (
            event.repair_attempt_id,
            "gemini".into(),
            "gemini".into(),
            lease.lease_key,
            child_id,
            parent_id.to_string(),
            "original-packet-hash".into()
        )
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("PRAGMA foreign_keys")
            .fetch_one(&pool)
            .await
            .unwrap(),
        1
    );
    assert!(sqlx::query("PRAGMA foreign_key_check")
        .fetch_all(&pool)
        .await
        .unwrap()
        .is_empty());
    assert_eq!(
        sqlx::query_scalar::<_, String>("PRAGMA integrity_check")
            .fetch_one(&pool)
            .await
            .unwrap(),
        "ok"
    );

    // Reuse the pool that was open at v102, including for the production
    // path where the schema change is made by a different connection.
    insert_and_read_antigravity_repair(&pool, run_id, stage_id).await;
}

#[tokio::test]
async fn p111_upgrade_preserves_linked_gemini_history_with_foreign_keys_enabled() {
    p111_assert_linked_history_survives_upgrade(false).await;
}

#[tokio::test]
async fn p111_preflight_upgrade_preserves_linked_gemini_history() {
    p111_assert_linked_history_survives_upgrade(true).await;
}

#[tokio::test]
async fn p111_upgrade_rejects_an_unrecognized_original_family_constraint() {
    use db::migrate::MIGRATOR;

    let pool = sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .unwrap();
    MIGRATOR.run_to(102, &pool).await.unwrap();

    // Simulate a v102 database with a locally modified CHECK and a normal
    // SQLx tracker. Migration 103 must fail instead of recording a no-op.
    sqlx::raw_sql(
        "PRAGMA writable_schema = ON; \
         UPDATE sqlite_schema SET sql = replace(sql, \
            'adapter_family IN (''codex'',''claude'',''gemini'',''junie'',''auggie'',''fixture'')', \
            'adapter_family IN (''codex'',''claude'',''gemini'',''junie'',''auggie'',''fixture'',''custom'')') \
         WHERE type = 'table' AND name = 'output_contract_repair_events'; \
         PRAGMA writable_schema = RESET;",
    )
    .execute(&pool)
    .await
    .unwrap();

    let table_sql = "SELECT sql FROM sqlite_schema WHERE name = 'output_contract_repair_events'";
    let original: String = sqlx::query_scalar(table_sql)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert!(original.contains("'custom'"));

    let err = MIGRATOR.run(&pool).await.unwrap_err();
    assert!(
        err.to_string().contains("expected_p079_family_checks"),
        "{err}"
    );
    assert_eq!(
        sqlx::query_scalar::<_, String>(table_sql)
            .fetch_one(&pool)
            .await
            .unwrap(),
        original
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT max(version) FROM _sqlx_migrations")
            .fetch_one(&pool)
            .await
            .unwrap(),
        102
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("PRAGMA writable_schema")
            .fetch_one(&pool)
            .await
            .unwrap(),
        0
    );
}

#[test]
fn p111_p079_metrics_record_antigravity_as_a_bounded_provider_label() {
    use db::metrics::{get_counter_with_label, record_p079_output_repair_attempt};

    let metric = "p079_output_repair_attempt_total";
    record_p079_output_repair_attempt("unknown-provider", "output_contract_mismatch");
    record_p079_output_repair_attempt("antigravity", "output_contract_mismatch");
    assert_eq!(
        get_counter_with_label(
            metric,
            "provider_family=antigravity,initial_failure_class=output_contract_mismatch"
        ),
        1
    );
    assert_eq!(
        get_counter_with_label(
            metric,
            "provider_family=other,initial_failure_class=output_contract_mismatch"
        ),
        1
    );
}
