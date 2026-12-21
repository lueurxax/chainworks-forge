use chrono::{Duration, Utc};
use db::repos::side_effects::{
    executor_settle_cas, executor_start_cas, insert, list_unresolved, list_unresolved_for_run,
    list_unresolved_for_stage, mark_external_write_started, reaper_transition_cas,
    DispositionOutcome, ExecutorSettleCasParams, ExecutorStartCasParams, ReaperTransitionCasParams,
};
use domain::ids::{RunId, StageExecutionId};
use domain::side_effect::{
    EffectKind, SideEffect, SideEffectAttemptId, SideEffectId, SideEffectStatus,
};

async fn test_pool() -> sqlx::PgPool {
    crate::pg_fixture::registered("")
        .await
        .expect("in-memory pool")
}

async fn load_effect(pool: &sqlx::PgPool, id: &SideEffectId) -> SideEffect {
    db::repos::side_effects::find_by_id(pool, id)
        .await
        .unwrap()
        .unwrap()
}

async fn start_effect(
    pool: &sqlx::PgPool,
    effect_id: &SideEffectId,
    owner_instance_id: &str,
    attempt_id: &SideEffectAttemptId,
    now: chrono::DateTime<Utc>,
    lease_secs: i64,
) -> bool {
    let params = ExecutorStartCasParams {
        effect_id,
        owner_instance_id,
        attempt_id,
        lease_acquired_at: now,
        lease_expires_at: now + Duration::seconds(lease_secs),
        deadline_at: None,
        now,
    };
    executor_start_cas(pool, &params).await.unwrap()
}

fn settle_params<'a>(
    effect_id: &'a SideEffectId,
    owner_instance_id: &'a str,
    settlement_attempt_id: &'a SideEffectAttemptId,
    observed_lease_renewed_at: chrono::DateTime<Utc>,
    settlement_txn_id: &'a str,
    now: chrono::DateTime<Utc>,
) -> ExecutorSettleCasParams<'a> {
    ExecutorSettleCasParams {
        effect_id,
        owner_instance_id,
        settlement_attempt_id,
        observed_lease_renewed_at,
        new_status: SideEffectStatus::Settled,
        observed_evidence_summary_json: None,
        settlement_txn_id,
        last_error_kind: None,
        last_error: None,
        now,
        settlement_source: "executor",
        receipt_artifact_id: None,
        decision_json: None,
        decision_json_hash: None,
        disposition_id: None,
    }
}

fn reaper_params<'a>(
    effect_id: &'a SideEffectId,
    owner: &'a str,
    loaded: &SideEffect,
    now: chrono::DateTime<Utc>,
    last_error: &'a str,
) -> ReaperTransitionCasParams<'a> {
    ReaperTransitionCasParams {
        effect_id,
        observed_status: SideEffectStatus::Executing,
        observed_owner: Some(owner),
        observed_lease_renewed_at: loaded.lease_renewed_at,
        observed_updated_at: loaded.updated_at,
        now,
        last_error_kind: "lease_expired",
        last_error,
    }
}

fn decision_hash(decision: &str) -> String {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};
    let mut h = DefaultHasher::new();
    decision.hash(&mut h);
    format!("{:016x}", h.finish())
}

async fn apply_disposition(
    pool: &sqlx::PgPool,
    effect_id: &SideEffectId,
    disposition_id: &str,
    decision: &str,
    hash: &str,
    operator: &str,
) -> DispositionOutcome {
    db::repos::side_effects::apply_operator_disposition(
        pool,
        effect_id,
        SideEffectStatus::Reconciled,
        "mcp_operator",
        disposition_id,
        decision,
        hash,
        operator,
        Utc::now(),
    )
    .await
    .unwrap()
}

async fn insert_raw_effect(pool: &sqlx::PgPool, effect_kind: &str, status: &str) -> Result<(), sqlx::Error> {
    let now = Utc::now().to_rfc3339();
    sqlx::query(
        r#"INSERT INTO side_effects
           (id, run_id, stage_execution_id, effect_kind, target_key,
            idempotency_key, idempotency_key_version, request_fingerprint,
            request_fingerprint_version, status, external_write_attempted,
            attempt_budget_remaining, created_at, updated_at)
           VALUES ('x', 'r', 's', $1, 'key', 'idem', 1, 'fp', 1,
                   $2, 0, 3, $3, $4)"#,
    )
    .bind(effect_kind)
    .bind(status)
    .bind(&now)
    .bind(&now)
    .execute(pool)
    .await
    .map(|_| ())
}

async fn insert_needs_reconciliation(pool: &sqlx::PgPool, base: &SideEffect) {
    let now = Utc::now();
    let mut e = base.clone();
    e.status = SideEffectStatus::NeedsReconciliation;
    e.created_at = now;
    e.updated_at = now;
    insert(pool, &e).await.unwrap();
}

fn make_effect(
    pool_placeholder: &str,
    run_id: RunId,
    stage_id: StageExecutionId,
    kind: EffectKind,
    target_key: &str,
) -> SideEffect {
    let now = Utc::now();
    SideEffect {
        id: SideEffectId::from_str(&format!("eff-{pool_placeholder}")),
        run_id,
        stage_execution_id: stage_id,
        agent_execution_id: None,
        effect_kind: kind,
        target_key: target_key.to_owned(),
        idempotency_key: format!("idem-{pool_placeholder}"),
        idempotency_key_version: 1,
        request_fingerprint: format!("fp-{pool_placeholder}"),
        request_fingerprint_version: 1,
        status: SideEffectStatus::Prepared,
        owner_instance_id: None,
        lease_acquired_at: None,
        lease_renewed_at: None,
        lease_expires_at: None,
        deadline_at: Some(now + Duration::seconds(120)),
        external_write_started_at: None,
        external_write_attempted: false,
        attempt_budget_remaining: 3,
        expected_evidence_json: None,
        observed_evidence_summary_json: None,
        evidence_root: None,
        last_error_kind: None,
        last_error: None,
        settlement_txn_id: None,
        created_at: now,
        updated_at: now,
    }
}

#[tokio::test]
async fn proposal_078_migration_049_creates_tables() {
    let pool = test_pool().await;
    // Verify tables exist by querying the sqlite schema
    let tables: Vec<String> = sqlx::query_scalar(
        "SELECT viewname::text AS name FROM pg_catalog.pg_views WHERE schemaname='forge' AND viewname LIKE 'side_effect%' ORDER BY name"
    )
    .fetch_all(&pool)
    .await
    .unwrap();

    assert!(
        tables.contains(&"side_effects".to_string()),
        "side_effects table must exist; found: {:?}",
        tables
    );
    assert!(
        tables.contains(&"side_effect_attempts".to_string()),
        "side_effect_attempts table must exist"
    );
    assert!(
        tables.contains(&"side_effect_settlements".to_string()),
        "side_effect_settlements table must exist"
    );
}

#[tokio::test]
async fn proposal_078_migration_additive_existing_tables_unaffected() {
    let pool = test_pool().await;
    // Insert a run and verify it's still readable (migration was additive)
    let run_count: i64 = pg_test_support::scalar!(&pool, "SELECT COUNT(*) FROM runs");
    assert_eq!(run_count, 0, "runs table must be intact");
}

#[tokio::test]
async fn proposal_078_check_constraint_rejects_unknown_effect_kind() {
    let pool = test_pool().await;
    let result = insert_raw_effect(&pool, "unknown_kind_xyz", "prepared").await;
    assert!(
        result.is_err(),
        "CHECK constraint must reject unknown effect_kind"
    );
}

#[tokio::test]
async fn proposal_078_check_constraint_rejects_unknown_status() {
    let pool = test_pool().await;
    let result = insert_raw_effect(&pool, "git_push", "invalid_status_xyz").await;
    assert!(
        result.is_err(),
        "CHECK constraint must reject unknown status"
    );
}

#[tokio::test]
async fn proposal_078_idempotency_key_unique_constraint() {
    let pool = test_pool().await;
    let run_id = RunId::new();
    let stage_id = StageExecutionId::new();

    let mut eff1 = make_effect("001", run_id, stage_id, EffectKind::GitCommit, "target-1");
    eff1.idempotency_key = "shared-idem-key".to_owned();
    insert(&pool, &eff1).await.unwrap();

    let mut eff2 = make_effect("002", run_id, stage_id, EffectKind::GitPush, "target-2");
    eff2.idempotency_key = "shared-idem-key".to_owned(); // same key
    let result = insert(&pool, &eff2).await;
    assert!(
        result.is_err(),
        "unique constraint on idempotency_key must be enforced"
    );
}

#[tokio::test]
async fn proposal_078_insert_and_find_roundtrip() {
    let pool = test_pool().await;
    let run_id = RunId::new();
    let stage_id = StageExecutionId::new();
    let eff = make_effect(
        "rtrip",
        run_id,
        stage_id,
        EffectKind::GitPush,
        "refs/heads/main",
    );

    insert(&pool, &eff).await.unwrap();
    let loaded = db::repos::side_effects::find_by_id(&pool, &eff.id)
        .await
        .unwrap()
        .expect("effect must be findable");

    assert_eq!(loaded.id.to_string(), eff.id.to_string());
    assert_eq!(loaded.status, SideEffectStatus::Prepared);
    assert_eq!(loaded.effect_kind, EffectKind::GitPush);
}

#[tokio::test]
async fn proposal_078_list_unresolved_for_run() {
    let pool = test_pool().await;
    let run_id = RunId::new();
    let other_run_id = RunId::new();
    let stage_id = StageExecutionId::new();

    let eff1 = make_effect("lr1", run_id, stage_id, EffectKind::GitCommit, "t1");
    let eff2 = make_effect("lr2", run_id, stage_id, EffectKind::GitPush, "t2");
    let eff_other = make_effect(
        "lro",
        other_run_id,
        stage_id,
        EffectKind::BuildArchive,
        "t3",
    );

    insert(&pool, &eff1).await.unwrap();
    insert(&pool, &eff2).await.unwrap();
    insert(&pool, &eff_other).await.unwrap();

    let unresolved = list_unresolved_for_run(&pool, &run_id.to_string())
        .await
        .unwrap();
    assert_eq!(unresolved.len(), 2, "must return 2 effects for run");

    let other_unresolved = list_unresolved_for_run(&pool, &other_run_id.to_string())
        .await
        .unwrap();
    assert_eq!(
        other_unresolved.len(),
        1,
        "must return 1 effect for other run"
    );
}

#[tokio::test]
async fn proposal_078_executor_start_cas_prepared_to_executing() {
    let pool = test_pool().await;
    let run_id = RunId::new();
    let stage_id = StageExecutionId::new();
    let eff = make_effect(
        "cas-start",
        run_id,
        stage_id,
        EffectKind::GitCommit,
        "target",
    );
    insert(&pool, &eff).await.unwrap();

    let now = Utc::now();
    let attempt_id = SideEffectAttemptId::new();
    let won = start_effect(&pool, &eff.id, "inst-1", &attempt_id, now, 30).await;
    assert!(won, "first executor_start_cas must succeed");

    let loaded = load_effect(&pool, &eff.id).await;
    assert_eq!(loaded.status, SideEffectStatus::Executing);
    assert_eq!(loaded.owner_instance_id.as_deref(), Some("inst-1"));
}

#[tokio::test]
async fn proposal_078_executor_start_cas_race_one_winner() {
    let pool = test_pool().await;
    let run_id = RunId::new();
    let stage_id = StageExecutionId::new();
    let eff = make_effect(
        "cas-race",
        run_id,
        stage_id,
        EffectKind::GitPush,
        "race-target",
    );
    insert(&pool, &eff).await.unwrap();

    let now = Utc::now();
    let attempt_a = SideEffectAttemptId::new();
    let attempt_b = SideEffectAttemptId::new();

    let won_a = start_effect(&pool, &eff.id, "inst-a", &attempt_a, now, 30).await;
    let won_b = start_effect(&pool, &eff.id, "inst-b", &attempt_b, now, 30).await;

    // Exactly one must win
    let winners = [won_a, won_b].into_iter().filter(|&w| w).count();
    assert_eq!(
        winners, 1,
        "exactly one executor_start_cas must win; won_a={won_a} won_b={won_b}"
    );
}

#[tokio::test]
async fn proposal_078_external_write_attempted_at_most_once() {
    let pool = test_pool().await;
    let run_id = RunId::new();
    let stage_id = StageExecutionId::new();
    let eff = make_effect(
        "ext-write",
        run_id,
        stage_id,
        EffectKind::GitPush,
        "ext-write-target",
    );
    insert(&pool, &eff).await.unwrap();

    let now = Utc::now();
    let attempt_id = SideEffectAttemptId::new();

    // Must be in executing state before mark_external_write_started is valid.
    let started = start_effect(&pool, &eff.id, "inst-ext-write", &attempt_id, now, 30).await;
    assert!(
        started,
        "executor_start_cas must succeed before external write"
    );

    // First mark: succeeds (status=executing, correct owner, not yet attempted)
    let ok1 = mark_external_write_started(&pool, &eff.id, "inst-ext-write", now)
        .await
        .unwrap();
    assert!(ok1, "first mark_external_write_started must succeed");

    // Second mark: fails (already attempted)
    let ok2 = mark_external_write_started(&pool, &eff.id, "inst-ext-write", now)
        .await
        .unwrap();
    assert!(
        !ok2,
        "second mark_external_write_started must fail — at most one write attempt allowed"
    );

    let loaded = load_effect(&pool, &eff.id).await;
    assert!(
        loaded.external_write_attempted,
        "external_write_attempted must be true"
    );
}

#[tokio::test]
async fn proposal_078_mark_external_write_started_requires_executing_state() {
    let pool = test_pool().await;
    let run_id = RunId::new();
    let stage_id = StageExecutionId::new();
    let eff = make_effect(
        "ext-write-state",
        run_id,
        stage_id,
        EffectKind::GitPush,
        "ext-write-state-target",
    );
    insert(&pool, &eff).await.unwrap();

    let now = Utc::now();
    // Effect is still in prepared state — must fail closed.
    let ok = mark_external_write_started(&pool, &eff.id, "inst-any", now)
        .await
        .unwrap();
    assert!(
        !ok,
        "mark_external_write_started must fail when effect is in prepared (not executing) state"
    );
}

#[tokio::test]
async fn proposal_078_reaper_transition_cas_executing_to_needs_reconciliation() {
    let pool = test_pool().await;
    let run_id = RunId::new();
    let stage_id = StageExecutionId::new();
    let eff = make_effect(
        "reaper",
        run_id,
        stage_id,
        EffectKind::GitCommit,
        "reaper-tgt",
    );
    insert(&pool, &eff).await.unwrap();

    let now = Utc::now();
    let attempt_id = SideEffectAttemptId::new();
    // Start with an already-expired lease
    start_effect(&pool, &eff.id, "inst-reaper", &attempt_id, now, -1).await;

    let loaded = load_effect(&pool, &eff.id).await;
    let params = reaper_params(&eff.id, "inst-reaper", &loaded, now, "watchdog: lease expired");

    let transitioned = reaper_transition_cas(&pool, &params).await.unwrap();
    assert!(
        transitioned,
        "reaper_transition_cas must succeed for expired lease"
    );

    let after = load_effect(&pool, &eff.id).await;
    assert_eq!(
        after.status,
        SideEffectStatus::NeedsReconciliation,
        "status must be needs_reconciliation after watchdog reaper"
    );
}

#[tokio::test]
async fn proposal_078_reaper_and_executor_settle_are_mutually_exclusive() {
    let pool = test_pool().await;
    let run_id = RunId::new();
    let stage_id = StageExecutionId::new();
    let eff = make_effect(
        "mutex",
        run_id,
        stage_id,
        EffectKind::GitPush,
        "mutex-target",
    );
    insert(&pool, &eff).await.unwrap();

    let now = Utc::now();
    let attempt_id = SideEffectAttemptId::new();

    let won = start_effect(&pool, &eff.id, "inst-mutex", &attempt_id, now, 30).await;
    assert!(won);

    let loaded = load_effect(&pool, &eff.id).await;
    let settle = settle_params(
        &eff.id,
        "inst-mutex",
        &attempt_id,
        loaded.lease_renewed_at.unwrap(),
        "txn-settle",
        now,
    );
    let reaper = reaper_params(&eff.id, "inst-mutex", &loaded, now, "watchdog: simulated race");

    // Apply settle first
    let settled = executor_settle_cas(&pool, &settle).await.unwrap();
    assert!(settled, "executor settle must succeed");

    // Reaper trying the same row must lose
    let reaped = reaper_transition_cas(&pool, &reaper).await.unwrap();
    assert!(
        !reaped,
        "reaper_transition_cas must fail after executor already settled"
    );

    let after = load_effect(&pool, &eff.id).await;
    assert_eq!(
        after.status,
        SideEffectStatus::Settled,
        "status must remain settled"
    );
}

#[tokio::test]
async fn proposal_078_settle_blocks_second_settlement() {
    let pool = test_pool().await;
    let run_id = RunId::new();
    let stage_id = StageExecutionId::new();
    let eff = make_effect(
        "double-settle",
        run_id,
        stage_id,
        EffectKind::ConnectUpload,
        "ds-target",
    );
    insert(&pool, &eff).await.unwrap();

    let now = Utc::now();
    let attempt_id = SideEffectAttemptId::new();
    start_effect(&pool, &eff.id, "inst-ds", &attempt_id, now, 30).await;

    let loaded = load_effect(&pool, &eff.id).await;
    let lrn = loaded.lease_renewed_at.unwrap();
    let settle1 = settle_params(&eff.id, "inst-ds", &attempt_id, lrn, "txn-1", now);
    let ok1 = executor_settle_cas(&pool, &settle1).await.unwrap();
    assert!(ok1, "first settle must succeed");

    let settle2 = settle_params(&eff.id, "inst-ds", &attempt_id, lrn, "txn-2", now);
    let ok2 = executor_settle_cas(&pool, &settle2).await.unwrap();
    assert!(!ok2, "second settle must fail (settlement already exists)");
}

#[tokio::test]
async fn proposal_078_disposition_id_idempotency() {
    let pool = test_pool().await;
    let run_id = RunId::new();
    let stage_id = StageExecutionId::new();
    let eff = make_effect(
        "disp-idem",
        run_id,
        stage_id,
        EffectKind::GitPush,
        "disp-target",
    );
    // Manually insert as needs_reconciliation
    insert_needs_reconciliation(&pool, &eff).await;

    let decision = r#"{"verified": true, "note": "manual check"}"#;
    let hash = decision_hash(decision);

    // First apply: should succeed
    let outcome1 = apply_disposition(&pool, &eff.id, "disp-abc-123", decision, &hash, "operator-1").await;
    assert_eq!(outcome1, DispositionOutcome::Applied);

    // Second apply with same id + same payload: idempotent success
    let outcome2 = apply_disposition(&pool, &eff.id, "disp-abc-123", decision, &hash, "operator-1").await;
    assert_eq!(
        outcome2,
        DispositionOutcome::AlreadyApplied,
        "same disposition_id + same payload must be idempotent"
    );
}

#[tokio::test]
async fn proposal_078_disposition_id_mismatch_rejected() {
    let pool = test_pool().await;
    let run_id = RunId::new();
    let stage_id = StageExecutionId::new();
    let eff = make_effect(
        "disp-mm",
        run_id,
        stage_id,
        EffectKind::GitCommit,
        "mm-target",
    );
    insert_needs_reconciliation(&pool, &eff).await;

    let decision1 = r#"{"verified": true}"#;
    let hash1 = decision_hash(decision1);
    apply_disposition(&pool, &eff.id, "disp-shared-id", decision1, &hash1, "op").await;

    // Now try to reuse disposition_id with different payload
    let decision2 = r#"{"verified": false, "changed": "payload"}"#;
    let hash2 = decision_hash(decision2);

    // Need a new effect in needs_reconciliation since first is now reconciled
    let eff2 = make_effect("disp-mm2", run_id, stage_id, EffectKind::GitPush, "mm2");
    insert_needs_reconciliation(&pool, &eff2).await;

    let outcome = apply_disposition(&pool, &eff2.id, "disp-shared-id", decision2, &hash2, "op").await;

    assert_eq!(
        outcome,
        DispositionOutcome::PayloadMismatch,
        "changed decision_json for same disposition_id must be rejected"
    );
}

#[tokio::test]
async fn proposal_078_list_unresolved_bounded_by_100() {
    let pool = test_pool().await;
    let run_id = RunId::new();
    let stage_id = StageExecutionId::new();
    // Insert 5 effects
    for i in 0..5 {
        let eff = make_effect(
            &format!("bound-{i}"),
            run_id,
            stage_id,
            EffectKind::GitCommit,
            &format!("tgt-{i}"),
        );
        insert(&pool, &eff).await.unwrap();
    }

    let all = list_unresolved(&pool, 100).await.unwrap();
    assert_eq!(all.len(), 5);

    let limited = list_unresolved(&pool, 3).await.unwrap();
    assert_eq!(limited.len(), 3, "list_unresolved must respect limit");
}

/// HIGH-001 regression: a disposition_id used for effect A must return PayloadMismatch
/// (not AlreadyApplied) when replayed against a different effect B.
/// AlreadyApplied for the wrong effect would falsify reconciliation audit trail.
#[tokio::test]
async fn proposal_078_disposition_id_cross_effect_replay_returns_payload_mismatch() {
    let pool = test_pool().await;
    let run_id = RunId::new();
    let stage_id = StageExecutionId::new();

    let hash = "deadbeef0123456789abcdef01234567";

    // Effect A: settle with disposition_id="shared-disp-id"
    let eff_a = make_effect("cross-a", run_id, stage_id, EffectKind::GitCommit, "tgt-a");
    insert_needs_reconciliation(&pool, &eff_a).await;
    let decision_a = r#"{"schema_version":"side_effect_decision_v1","decision":"reconciled","operator_notes":"ok"}"#;
    let outcome_a = apply_disposition(&pool, &eff_a.id, "shared-disp-id", decision_a, hash, "op").await;
    assert_eq!(outcome_a, DispositionOutcome::Applied);

    // Effect B: attempt to reuse "shared-disp-id" — must NOT return AlreadyApplied.
    let eff_b = make_effect("cross-b", run_id, stage_id, EffectKind::GitPush, "tgt-b");
    insert_needs_reconciliation(&pool, &eff_b).await;
    let decision_b = r#"{"schema_version":"side_effect_decision_v1","decision":"reconciled","operator_notes":"same decision"}"#;
    let outcome_b = apply_disposition(&pool, &eff_b.id, "shared-disp-id", decision_b, hash, "op").await;
    assert_eq!(
        outcome_b,
        DispositionOutcome::PayloadMismatch,
        "disposition_id already used for effect A must return PayloadMismatch for effect B, not AlreadyApplied"
    );
}

#[cfg(test)]
mod pg_fixture {
    include!(concat!(env!("CARGO_MANIFEST_DIR"), "/../db/src/test_postgres.rs"));
}
