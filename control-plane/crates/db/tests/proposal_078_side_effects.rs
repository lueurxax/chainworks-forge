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

async fn setup_effect(
    tag: &str,
    kind: EffectKind,
    target: &str,
) -> (sqlx::PgPool, RunId, StageExecutionId, SideEffect) {
    let (pool, run_id, stage_id) = (test_pool().await, RunId::new(), StageExecutionId::new());
    let eff = make_effect(tag, run_id, stage_id, kind, target);
    insert(&pool, &eff).await.unwrap();
    (pool, run_id, stage_id, eff)
}

async fn setup_needs_recon(
    tag: &str,
    kind: EffectKind,
    target: &str,
) -> (sqlx::PgPool, RunId, StageExecutionId, SideEffect) {
    let (pool, run_id, stage_id) = (test_pool().await, RunId::new(), StageExecutionId::new());
    let eff = make_effect(tag, run_id, stage_id, kind, target);
    insert_needs_reconciliation(&pool, &eff).await;
    (pool, run_id, stage_id, eff)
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
    let tables: Vec<String> = sqlx::query_scalar(
        "SELECT viewname::text AS name FROM pg_catalog.pg_views WHERE schemaname='forge' AND viewname LIKE 'side_effect%' ORDER BY name",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    for expected in ["side_effects", "side_effect_attempts", "side_effect_settlements"] {
        assert!(tables.iter().any(|t| t == expected), "{expected} missing; found: {tables:?}");
    }
}

#[tokio::test]
async fn proposal_078_migration_additive_existing_tables_unaffected() {
    let pool = test_pool().await;
    let run_count: i64 = pg_test_support::scalar!(&pool, "SELECT COUNT(*) FROM runs");
    assert_eq!(run_count, 0, "runs table must be intact");
}

#[tokio::test]
async fn proposal_078_check_constraint_rejects_unknown_effect_kind() {
    let pool = test_pool().await;
    assert!(insert_raw_effect(&pool, "unknown_kind_xyz", "prepared").await.is_err());
}

#[tokio::test]
async fn proposal_078_check_constraint_rejects_unknown_status() {
    let pool = test_pool().await;
    assert!(insert_raw_effect(&pool, "git_push", "invalid_status_xyz").await.is_err());
}

#[tokio::test]
async fn proposal_078_idempotency_key_unique_constraint() {
    let (pool, run_id, stage_id) = (test_pool().await, RunId::new(), StageExecutionId::new());
    let mut eff1 = make_effect("001", run_id, stage_id, EffectKind::GitCommit, "target-1");
    eff1.idempotency_key = "shared-idem-key".to_owned();
    insert(&pool, &eff1).await.unwrap();

    let mut eff2 = make_effect("002", run_id, stage_id, EffectKind::GitPush, "target-2");
    eff2.idempotency_key = "shared-idem-key".to_owned();
    assert!(insert(&pool, &eff2).await.is_err(), "unique constraint on idempotency_key must be enforced");
}

#[tokio::test]
async fn proposal_078_insert_and_find_roundtrip() {
    let (pool, _run, _stage, eff) = setup_effect("rtrip", EffectKind::GitPush, "refs/heads/main").await;
    let loaded = load_effect(&pool, &eff.id).await;
    assert_eq!(loaded.id.to_string(), eff.id.to_string());
    assert_eq!(loaded.status, SideEffectStatus::Prepared);
    assert_eq!(loaded.effect_kind, EffectKind::GitPush);
}

#[tokio::test]
async fn proposal_078_list_unresolved_for_run() {
    let (pool, run_id, other_run_id, stage_id) =
        (test_pool().await, RunId::new(), RunId::new(), StageExecutionId::new());
    for (tag, run, kind, target) in [
        ("lr1", run_id, EffectKind::GitCommit, "t1"),
        ("lr2", run_id, EffectKind::GitPush, "t2"),
        ("lro", other_run_id, EffectKind::BuildArchive, "t3"),
    ] {
        insert(&pool, &make_effect(tag, run, stage_id, kind, target)).await.unwrap();
    }
    assert_eq!(list_unresolved_for_run(&pool, &run_id.to_string()).await.unwrap().len(), 2);
    assert_eq!(list_unresolved_for_run(&pool, &other_run_id.to_string()).await.unwrap().len(), 1);
}

#[tokio::test]
async fn proposal_078_executor_start_cas_prepared_to_executing() {
    let (pool, _run, _stage, eff) = setup_effect("cas-start", EffectKind::GitCommit, "target").await;
    let attempt_id = SideEffectAttemptId::new();
    assert!(start_effect(&pool, &eff.id, "inst-1", &attempt_id, Utc::now(), 30).await);
    let loaded = load_effect(&pool, &eff.id).await;
    assert_eq!(loaded.status, SideEffectStatus::Executing);
    assert_eq!(loaded.owner_instance_id.as_deref(), Some("inst-1"));
}

#[tokio::test]
async fn proposal_078_executor_start_cas_race_one_winner() {
    let (pool, _run, _stage, eff) = setup_effect("cas-race", EffectKind::GitPush, "race-target").await;
    let now = Utc::now();
    let won_a = start_effect(&pool, &eff.id, "inst-a", &SideEffectAttemptId::new(), now, 30).await;
    let won_b = start_effect(&pool, &eff.id, "inst-b", &SideEffectAttemptId::new(), now, 30).await;
    let winners = [won_a, won_b].into_iter().filter(|&w| w).count();
    assert_eq!(winners, 1, "exactly one executor_start_cas must win; won_a={won_a} won_b={won_b}");
}

#[tokio::test]
async fn proposal_078_external_write_attempted_at_most_once() {
    let (pool, _run, _stage, eff) = setup_effect("ext-write", EffectKind::GitPush, "ext-write-target").await;
    let now = Utc::now();
    assert!(start_effect(&pool, &eff.id, "inst-ext-write", &SideEffectAttemptId::new(), now, 30).await);
    assert!(mark_external_write_started(&pool, &eff.id, "inst-ext-write", now).await.unwrap());
    assert!(!mark_external_write_started(&pool, &eff.id, "inst-ext-write", now).await.unwrap());
    assert!(load_effect(&pool, &eff.id).await.external_write_attempted);
}

#[tokio::test]
async fn proposal_078_mark_external_write_started_requires_executing_state() {
    let (pool, _run, _stage, eff) = setup_effect("ext-write-state", EffectKind::GitPush, "ext-write-state-target").await;
    assert!(!mark_external_write_started(&pool, &eff.id, "inst-any", Utc::now()).await.unwrap());
}

#[tokio::test]
async fn proposal_078_reaper_transition_cas_executing_to_needs_reconciliation() {
    let (pool, _run, _stage, eff) = setup_effect("reaper", EffectKind::GitCommit, "reaper-tgt").await;
    let now = Utc::now();
    start_effect(&pool, &eff.id, "inst-reaper", &SideEffectAttemptId::new(), now, -1).await;
    let loaded = load_effect(&pool, &eff.id).await;
    let params = reaper_params(&eff.id, "inst-reaper", &loaded, now, "watchdog: lease expired");
    assert!(reaper_transition_cas(&pool, &params).await.unwrap());
    assert_eq!(load_effect(&pool, &eff.id).await.status, SideEffectStatus::NeedsReconciliation);
}

#[tokio::test]
async fn proposal_078_reaper_and_executor_settle_are_mutually_exclusive() {
    let (pool, _run, _stage, eff) = setup_effect("mutex", EffectKind::GitPush, "mutex-target").await;
    let (now, attempt_id) = (Utc::now(), SideEffectAttemptId::new());
    assert!(start_effect(&pool, &eff.id, "inst-mutex", &attempt_id, now, 30).await);
    let loaded = load_effect(&pool, &eff.id).await;
    let settle = settle_params(&eff.id, "inst-mutex", &attempt_id, loaded.lease_renewed_at.unwrap(), "txn-settle", now);
    let reaper = reaper_params(&eff.id, "inst-mutex", &loaded, now, "watchdog: simulated race");
    assert!(executor_settle_cas(&pool, &settle).await.unwrap());
    assert!(!reaper_transition_cas(&pool, &reaper).await.unwrap());
    assert_eq!(load_effect(&pool, &eff.id).await.status, SideEffectStatus::Settled);
}

#[tokio::test]
async fn proposal_078_settle_blocks_second_settlement() {
    let (pool, _run, _stage, eff) = setup_effect("double-settle", EffectKind::ConnectUpload, "ds-target").await;
    let (now, attempt_id) = (Utc::now(), SideEffectAttemptId::new());
    start_effect(&pool, &eff.id, "inst-ds", &attempt_id, now, 30).await;
    let lrn = load_effect(&pool, &eff.id).await.lease_renewed_at.unwrap();
    let settle1 = settle_params(&eff.id, "inst-ds", &attempt_id, lrn, "txn-1", now);
    let settle2 = settle_params(&eff.id, "inst-ds", &attempt_id, lrn, "txn-2", now);
    assert!(executor_settle_cas(&pool, &settle1).await.unwrap());
    assert!(!executor_settle_cas(&pool, &settle2).await.unwrap());
}

#[tokio::test]
async fn proposal_078_disposition_id_idempotency() {
    let (pool, _run, _stage, eff) = setup_needs_recon("disp-idem", EffectKind::GitPush, "disp-target").await;
    let decision = r#"{"verified": true, "note": "manual check"}"#;
    let hash = decision_hash(decision);
    assert_eq!(
        apply_disposition(&pool, &eff.id, "disp-abc-123", decision, &hash, "operator-1").await,
        DispositionOutcome::Applied
    );
    assert_eq!(
        apply_disposition(&pool, &eff.id, "disp-abc-123", decision, &hash, "operator-1").await,
        DispositionOutcome::AlreadyApplied
    );
}

#[tokio::test]
async fn proposal_078_disposition_id_mismatch_rejected() {
    let (pool, run_id, stage_id, eff) = setup_needs_recon("disp-mm", EffectKind::GitCommit, "mm-target").await;
    let decision1 = r#"{"verified": true}"#;
    apply_disposition(&pool, &eff.id, "disp-shared-id", decision1, &decision_hash(decision1), "op").await;

    let decision2 = r#"{"verified": false, "changed": "payload"}"#;
    let eff2 = make_effect("disp-mm2", run_id, stage_id, EffectKind::GitPush, "mm2");
    insert_needs_reconciliation(&pool, &eff2).await;
    assert_eq!(
        apply_disposition(&pool, &eff2.id, "disp-shared-id", decision2, &decision_hash(decision2), "op").await,
        DispositionOutcome::PayloadMismatch
    );
}

fn decision(value: &str) -> String {
    serde_json::json!({"schema_version": "side_effect_decision_v1", "decision": value, "operator_notes": "Checked by hand."}).to_string()
}

/// The key a versioned release derives for one logical step.
async fn insert_native_needs_recon(pool: &sqlx::PgPool, tag: &str, kind: EffectKind) -> SideEffect {
    let mut effect = make_effect(tag, RunId::new(), StageExecutionId::new(), kind, "native-target");
    effect.idempotency_key = format!("forge-release-v1:{tag}");
    effect.external_write_attempted = true;
    insert_needs_reconciliation(pool, &effect).await;
    effect
}

#[tokio::test]
async fn proposal_078_only_not_performed_frees_the_key_of_a_versioned_commit_or_archive() {
    let pool = test_pool().await;
    for kind in [EffectKind::GitCommit, EffectKind::BuildArchive] {
        for value in ["manual_verified", "reconciled", "cleared", "not_performed"] {
            let tag = format!("{kind}-{value}");
            let effect = insert_native_needs_recon(&pool, &tag, kind.clone()).await;
            let text = decision(value);
            for expected in [DispositionOutcome::Applied, DispositionOutcome::AlreadyApplied] {
                let outcome = apply_disposition(&pool, &effect.id, &tag, &text, &decision_hash(&text), "op").await;
                assert_eq!(outcome, expected, "{kind} {value}");
            }

            let resolved = load_effect(&pool, &effect.id).await;
            assert_eq!(resolved.status, SideEffectStatus::Reconciled);
            let freed = value == "not_performed";
            let key = if freed { format!("released:{}:{}", effect.id, effect.idempotency_key) } else { effect.idempotency_key.clone() };
            assert_eq!(resolved.idempotency_key, key, "{kind} {value}");

            let mut next = make_effect(&format!("{tag}-next"), effect.run_id, StageExecutionId::new(), kind.clone(), "native-target");
            next.idempotency_key = effect.idempotency_key.clone();
            assert_eq!(insert(&pool, &next).await.is_ok(), freed, "{kind} {value}");
        }
    }
}

/// A push or an upload has a receiver to check, and a file run never reuses a key.
#[tokio::test]
async fn proposal_078_not_performed_is_refused_where_it_cannot_free_a_key() {
    let pool = test_pool().await;
    for (kind, key, status) in [
        (EffectKind::GitPush, "forge-release-v1:push", SideEffectStatus::Reconciled),
        (EffectKind::ConnectUpload, "forge-release-v1:upload", SideEffectStatus::Reconciled),
        (EffectKind::GitCommit, "p078:v1:file-run", SideEffectStatus::Reconciled),
        (EffectKind::GitCommit, "forge-release-v1:conflict", SideEffectStatus::Conflict),
        (EffectKind::BuildArchive, "forge-release-v1:unrecoverable", SideEffectStatus::Unrecoverable),
    ] {
        let mut effect = make_effect(key, RunId::new(), StageExecutionId::new(), kind.clone(), "native-target");
        effect.idempotency_key = key.into();
        insert_needs_reconciliation(&pool, &effect).await;
        let text = decision("not_performed");
        let refused = db::repos::side_effects::apply_operator_disposition(
            &pool, &effect.id, status.clone(), "mcp_operator", key, &text, &decision_hash(&text), "op", Utc::now(),
        )
        .await;
        assert!(refused.is_err_and(|e| e.to_string().contains("not_performed")), "{kind} {key} {status}");

        let kept = load_effect(&pool, &effect.id).await;
        assert_eq!((kept.status, kept.idempotency_key.as_str()), (SideEffectStatus::NeedsReconciliation, key));
        let settlements: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM side_effect_settlements").fetch_one(&pool).await.unwrap();
        assert_eq!(settlements, 0);
    }
}

async fn decide(pool: &sqlx::PgPool, id: &SideEffectId, status: SideEffectStatus, disposition: &str, value: &str) -> anyhow::Result<DispositionOutcome> {
    let text = decision(value);
    db::repos::side_effects::apply_operator_disposition(pool, id, status, "mcp_operator", disposition, &text, &decision_hash(&text), "op", Utc::now()).await
}

async fn settlement_rows(pool: &sqlx::PgPool, id: &SideEffectId) -> Vec<(String, String, Option<String>, Option<String>, Option<String>)> {
    sqlx::query_as("SELECT settlement_status,settlement_source,disposition_id,receipt_artifact_id,settlement_attempt_id FROM side_effect_settlements WHERE side_effect_id=$1")
        .bind(id.as_ref()).fetch_all(pool).await.unwrap()
}

async fn replaced_rows(pool: &sqlx::PgPool, id: &SideEffectId) -> Vec<serde_json::Value> {
    let rows: Vec<(String, String)> = sqlx::query_as("SELECT result_status,payload_json FROM command_journal WHERE command_type='SideEffectSettlementReplaced' ORDER BY created_at,id")
        .fetch_all(pool).await.unwrap();
    rows.into_iter().map(|(status, payload)| {
        assert_eq!(status, "completed");
        serde_json::from_str::<serde_json::Value>(&payload).unwrap()
    }).filter(|payload| payload["effect_id"] == id.as_ref()).collect()
}

/// The ledger keeps the last decision and the journal keeps every one before it.
/// A replay of a replaced decision neither applies it again nor claims it holds.
#[tokio::test]
async fn proposal_078_a_new_decision_replaces_an_interim_one_and_journals_it() {
    use SideEffectStatus::{Conflict, Reconciled, Unrecoverable};
    let (pool, _, _, effect) = setup_needs_recon("interim", EffectKind::GitCommit, "tgt").await;
    for (status, id) in [(Conflict, "first"), (Unrecoverable, "second"), (Unrecoverable, "third")] {
        let value = status.to_string();
        assert_eq!(decide(&pool, &effect.id, status, id, &value).await.unwrap(), DispositionOutcome::Applied, "{id}");
    }
    assert_eq!(decide(&pool, &effect.id, Unrecoverable, "third", "unrecoverable").await.unwrap(), DispositionOutcome::AlreadyApplied);
    assert_eq!(decide(&pool, &effect.id, Unrecoverable, "second", "unrecoverable").await.unwrap(), DispositionOutcome::NotApplicable, "a replaced decision must not come back");
    assert_eq!(decide(&pool, &effect.id, Reconciled, "final", "manual_verified").await.unwrap(), DispositionOutcome::Applied);
    assert_eq!(decide(&pool, &effect.id, Conflict, "late", "conflict").await.unwrap(), DispositionOutcome::NotApplicable, "a final decision stays");

    assert_eq!(load_effect(&pool, &effect.id).await.status, Reconciled);
    assert_eq!(settlement_rows(&pool, &effect.id).await, [("reconciled".into(), "mcp_operator".into(), Some("final".into()), None, None)]);
    let history: Vec<_> = replaced_rows(&pool, &effect.id).await.iter().map(|entry| (
        entry["settlement"]["disposition_id"].as_str().unwrap().to_owned(),
        entry["replaced_by_disposition_id"].as_str().unwrap().to_owned(),
        entry["settlement"]["decision_json"].as_str().unwrap().to_owned(),
    )).collect();
    assert_eq!(history, [
        ("first".into(), "second".into(), decision("conflict")),
        ("second".into(), "third".into(), decision("unrecoverable")),
        ("third".into(), "final".into(), decision("unrecoverable")),
    ]);
}

/// An executor settled the effect and its evidence failed later. The operator can
/// clear it, but not by saying that the operation never happened.
#[tokio::test]
async fn proposal_078_an_effect_with_failed_evidence_can_be_cleared_but_not_released() {
    let pool = test_pool().await;
    let effect = insert_native_needs_recon(&pool, "evidence", EffectKind::GitCommit).await;
    let now = Utc::now().to_rfc3339();
    sqlx::query("INSERT INTO side_effect_attempts(id,side_effect_id,attempt_number,owner_instance_id,started_at) VALUES('attempt',$1,1,'executor',$2)")
        .bind(effect.id.as_ref()).bind(&now).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO side_effect_settlements(id,side_effect_id,settlement_status,settlement_source,receipt_artifact_id,applied_at,settlement_attempt_id) VALUES('settled',$1,'settled','executor','receipt',$2,'attempt')")
        .bind(effect.id.as_ref()).bind(&now).execute(&pool).await.unwrap();
    sqlx::query("UPDATE side_effects SET settlement_txn_id='txn',status='settled' WHERE id=$1").bind(effect.id.as_ref()).execute(&pool).await.unwrap();
    let settled = load_effect(&pool, &effect.id).await;
    assert!(db::repos::side_effects::mark_settled_evidence_failed(&pool, &effect.id, settled.updated_at, "bad_evidence", "gone", Utc::now()).await.unwrap());

    let refused = decide(&pool, &effect.id, SideEffectStatus::Reconciled, "release", "not_performed").await;
    assert!(refused.is_err_and(|e| e.to_string().contains("settled as performed")));
    assert_eq!(load_effect(&pool, &effect.id).await.idempotency_key, effect.idempotency_key);

    assert_eq!(decide(&pool, &effect.id, SideEffectStatus::Reconciled, "clear", "manual_verified").await.unwrap(), DispositionOutcome::Applied);
    assert_eq!(settlement_rows(&pool, &effect.id).await, [(
        "reconciled".into(), "mcp_operator".into(), Some("clear".into()), Some("receipt".into()), Some("attempt".into()),
    )]);
    let history = replaced_rows(&pool, &effect.id).await;
    assert!(matches!(&history[..], [entry] if entry["settlement"]["settlement_source"] == "executor"), "{history:?}");
}

#[tokio::test]
async fn proposal_078_list_unresolved_bounded_by_100() {
    let (pool, run_id, stage_id) = (test_pool().await, RunId::new(), StageExecutionId::new());
    for i in 0..5 {
        let eff = make_effect(&format!("bound-{i}"), run_id, stage_id, EffectKind::GitCommit, &format!("tgt-{i}"));
        insert(&pool, &eff).await.unwrap();
    }
    assert_eq!(list_unresolved(&pool, 100).await.unwrap().len(), 5);
    assert_eq!(list_unresolved(&pool, 3).await.unwrap().len(), 3);
}

/// HIGH-001 regression: reusing a disposition_id across distinct effects must return PayloadMismatch.
#[tokio::test]
async fn proposal_078_disposition_id_cross_effect_replay_returns_payload_mismatch() {
    let (pool, run_id, stage_id, eff_a) = setup_needs_recon("cross-a", EffectKind::GitCommit, "tgt-a").await;
    let hash = "deadbeef0123456789abcdef01234567";
    let decision_a = r#"{"schema_version":"side_effect_decision_v1","decision":"reconciled","operator_notes":"ok"}"#;
    assert_eq!(
        apply_disposition(&pool, &eff_a.id, "shared-disp-id", decision_a, hash, "op").await,
        DispositionOutcome::Applied
    );

    let eff_b = make_effect("cross-b", run_id, stage_id, EffectKind::GitPush, "tgt-b");
    insert_needs_reconciliation(&pool, &eff_b).await;
    let decision_b = r#"{"schema_version":"side_effect_decision_v1","decision":"reconciled","operator_notes":"same decision"}"#;
    assert_eq!(
        apply_disposition(&pool, &eff_b.id, "shared-disp-id", decision_b, hash, "op").await,
        DispositionOutcome::PayloadMismatch
    );
}

#[cfg(test)]
mod pg_fixture {
    include!(concat!(env!("CARGO_MANIFEST_DIR"), "/../db/src/test_postgres.rs"));
}
