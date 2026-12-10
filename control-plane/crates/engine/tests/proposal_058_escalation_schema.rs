//! P058 native persistence and escalation integration proof.
//! Schema, catalog and vocabulary contracts live in workflow/domain tests.
//!
// boundary-no-op: consolidate pure test contracts without changing runtime/auth behavior.
use chrono::Utc;
use db::pool::create_pool;
use db::repos::{agent_execution_runtime_facts, agent_executions, escalation, ideas, runs, stages};
use db::writer::{register_shared_writer, DbWriter};
use domain::agent::{AgentExecution, AgentExecutionRuntimeFacts};
use domain::escalation::{
    EscalationEvent, EscalationExecutionMetadata, EscalationLedger, EscalationPauseReason,
    EscalationTierKind,
};
use domain::idea::Idea;
use domain::ids::{AgentExecutionId, IdeaId, RunId, StageExecutionId};
use domain::run::Run;
use std::sync::Arc;

async fn schema_run() -> (sqlx::SqlitePool, RunId) {
    let (pool, run_id, idea_id) = (
        create_pool("sqlite::memory:").await.unwrap(),
        RunId::new(),
        IdeaId::new(),
    );
    register_shared_writer(&pool, Arc::new(DbWriter::new(pool.clone())))
        .await
        .unwrap();
    ideas::insert(
        &pool,
        &Idea {
            id: idea_id,
            title: "P058 escalation".into(),
            body: "schema test".into(),
            ..crate::test_records::test_idea()
        },
    )
    .await
    .unwrap();
    runs::insert(
        &pool,
        &Run {
            id: run_id,
            workspace_root: "/tmp".into(),
            artifact_root: "/tmp".into(),
            current_state: Some("implementation".into()),
            ..crate::test_records::test_run(idea_id)
        },
    )
    .await
    .unwrap();
    (pool, run_id)
}

fn active_ledger(
    run_id: RunId,
    now: chrono::DateTime<Utc>,
    id: impl Into<String>,
    policy: &str,
    hash: &str,
) -> EscalationLedger {
    EscalationLedger {
        id: id.into(),
        stage_id: "state_3".into(),
        agent_id: "code_writer".into(),
        policy_id: policy.into(),
        policy_hash: hash.into(),
        status_raw: "active".into(),
        created_at: now,
        updated_at: now,
        ..crate::test_records::test_escalation_ledger(run_id)
    }
}

fn tier_event(id: &str, ledger_id: &str, now: chrono::DateTime<Utc>) -> EscalationEvent {
    EscalationEvent {
        id: id.into(),
        escalation_ledger_id: ledger_id.into(),
        tier_id: None,
        tier_kind_raw: None,
        trigger_raw: None,
        created_at: now,
        ..crate::test_records::test_escalation_event()
    }
}

fn running_stage(
    run_id: RunId,
    id: StageExecutionId,
    now: chrono::DateTime<Utc>,
    stage_id: &str,
    label: &str,
) -> domain::stage::StageExecution {
    domain::stage::StageExecution {
        id,
        stage_id: stage_id.into(),
        label: label.into(),
        started_at: now,
        ..crate::test_records::test_stage(run_id)
    }
}

fn code_writer_execution(
    id: AgentExecutionId,
    stage: StageExecutionId,
    now: chrono::DateTime<Utc>,
) -> AgentExecution {
    AgentExecution {
        id,
        started_at: now,
        model: crate::test_records::agent_execution().model,
        ..crate::test_records::test_execution(Some(stage))
    }
}

fn retry_metadata(
    agent_execution_id: AgentExecutionId,
    ledger_id: impl Into<String>,
    tier_attempt_index: i64,
    now: chrono::DateTime<Utc>,
) -> EscalationExecutionMetadata {
    EscalationExecutionMetadata {
        agent_execution_id,
        escalation_ledger_id: ledger_id.into(),
        tier_kind_raw: EscalationTierKind::SameBackendRetry.to_string(),
        tier_attempt_index,
        trigger_raw: None,
        digest_version: None,
        created_at: now,
        updated_at: now,
        ..crate::test_records::test_escalation_metadata()
    }
}

async fn insert_runtime_facts_row(pool: &sqlx::SqlitePool, exec_id: AgentExecutionId) {
    agent_execution_runtime_facts::upsert(
        pool,
        &AgentExecutionRuntimeFacts::defaults_for(exec_id, Utc::now()),
    )
    .await
    .unwrap();
}

async fn seed_stage_exec(
    pool: &sqlx::SqlitePool,
    run_id: RunId,
    stage_code: &str,
    label: &str,
    with_facts: bool,
) -> (StageExecutionId, AgentExecutionId, chrono::DateTime<Utc>) {
    let (now, stage_id, exec_id) = (Utc::now(), StageExecutionId::new(), AgentExecutionId::new());
    stages::insert(
        pool,
        &running_stage(run_id, stage_id, now, stage_code, label),
    )
    .await
    .unwrap();
    agent_executions::insert(
        pool,
        &AgentExecution {
            model: Some("sonnet".into()),
            invocation_owner_key: Some("owner".into()),
            ..code_writer_execution(exec_id, stage_id, now)
        },
    )
    .await
    .unwrap();
    if with_facts {
        insert_runtime_facts_row(pool, exec_id).await;
    }
    (stage_id, exec_id, now)
}

async fn shadow_execution() -> (sqlx::SqlitePool, AgentExecutionId) {
    let (pool, run_id) = schema_run().await;
    let (_, exec_id, _) = seed_stage_exec(&pool, run_id, "state_3", "Impl", true).await;
    (pool, exec_id)
}

async fn event_transaction(
    ledger_id: &str,
    policy: &str,
    hash: &str,
) -> (
    sqlx::SqlitePool,
    sqlx::Transaction<'static, sqlx::Sqlite>,
    chrono::DateTime<Utc>,
) {
    let (pool, run_id) = schema_run().await;
    let now = Utc::now();
    let mut tx = pool.begin().await.unwrap();
    escalation::insert_ledger_tx(
        &mut tx,
        &active_ledger(run_id, now, ledger_id, policy, hash),
    )
    .await
    .unwrap();
    (pool, tx, now)
}

async fn assert_event_insert_err(
    ledger_id: &str,
    policy: &str,
    hash: &str,
    mutate: impl FnOnce(EscalationEvent) -> EscalationEvent,
    event_id: &str,
    expected: &[&str],
) {
    let (_pool, mut tx, now) = event_transaction(ledger_id, policy, hash).await;
    let event = mutate(tier_event(event_id, ledger_id, now));
    let err = escalation::insert_event_tx(&mut tx, &event)
        .await
        .expect_err("insert_event_tx must reject invalid event")
        .to_string();
    assert!(
        expected.iter().any(|s| err.contains(s)),
        "expected {expected:?} in {err}"
    );
}

#[tokio::test]
async fn p058_escalation_ledger_insert_and_read_roundtrip() {
    let (pool, run_id) = schema_run().await;
    let mut ledger = active_ledger(
        run_id,
        Utc::now(),
        "ledger-test-001",
        "code_writer_default_escalation",
        "sha256:testpolicyhash",
    );
    ledger.stage_id = "state_3_implementation".into();
    ledger.current_tier_id = Some("primary_retry".into());
    ledger.current_tier_kind_raw = Some(EscalationTierKind::SameBackendRetry.to_string());
    escalation::insert_ledger(&pool, &ledger).await.unwrap();
    let rows = escalation::find_ledgers_by_run(&pool, run_id)
        .await
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].id, "ledger-test-001");
    assert_eq!(rows[0].run_id, run_id);
    assert_eq!(rows[0].agent_id, "code_writer");
    assert_eq!(rows[0].policy_id, "code_writer_default_escalation");
    assert_eq!(rows[0].status_raw, "active");
    assert_eq!(rows[0].current_tier_id.as_deref(), Some("primary_retry"));
    assert_eq!(
        rows[0].current_tier_kind_raw.as_deref(),
        Some("same_backend_retry")
    );
}

#[tokio::test]
async fn p058_escalation_ledger_paused_chain_persists_pause_reason() {
    let (pool, run_id) = schema_run().await;
    let reason = EscalationPauseReason::EscalationChainExhausted.to_string();
    let mut ledger = active_ledger(
        run_id,
        Utc::now(),
        "ledger-paused-001",
        "policy-x",
        "sha256:test",
    );
    ledger.stage_execution_id = Some("stage-exec-idempotent".into());
    ledger.status_raw = "exhausted".into();
    ledger.chain_attempt_index = 6;
    ledger.trigger_raw = Some("repeated_same_blocker_digest".into());
    ledger.pause_reason_raw = Some(reason.clone());
    ledger.operator_action_hint = Some("Extend the chain or accept terminal pause.".into());
    ledger.runbook_anchor = Some("escalation/chain-exhausted".into());
    escalation::insert_ledger(&pool, &ledger).await.unwrap();
    let row = escalation::find_ledger_by_id(&pool, "ledger-paused-001")
        .await
        .unwrap()
        .expect("ledger should be found");
    assert_eq!(row.status_raw, "exhausted");
    assert_eq!(row.pause_reason_raw.as_deref(), Some(reason.as_str()));
    assert_eq!(row.chain_attempt_index, 6);
    assert_eq!(
        row.trigger_raw.as_deref(),
        Some("repeated_same_blocker_digest")
    );
}

#[tokio::test]
async fn p058_escalation_event_journal_insert_and_read() {
    let (pool, mut tx, now) = event_transaction("ledger-events-001", "policy-y", "sha256:y").await;
    let mut event = tier_event("event-001", "ledger-events-001", now);
    event.event_kind_raw = "escalation.chain_exhausted".into();
    event.tier_id = Some("primary_retry".into());
    event.tier_kind_raw = Some("same_backend_retry".into());
    event.trigger_raw = Some("contract_output_failure".into());
    event.pause_reason_raw = Some("escalation_repeated_digest_no_progress".into());
    let k1 = "chain_exhausted_total_by_terminal_tier_kind:same_backend_retry";
    let k2 = "escalation_repeated_digest_no_progress_total";
    let (b1, b2) = (db::metrics::get_counter(k1), db::metrics::get_counter(k2));
    escalation::insert_event_tx(&mut tx, &event).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(db::metrics::get_counter(k1), b1 + 1);
    assert_eq!(db::metrics::get_counter(k2), b2 + 1);
    let events = escalation::find_events_by_ledger(&pool, "ledger-events-001")
        .await
        .unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].event_kind_raw, "escalation.chain_exhausted");
    assert_eq!(events[0].tier_id.as_deref(), Some("primary_retry"));
    assert_eq!(
        events[0].trigger_raw.as_deref(),
        Some("contract_output_failure")
    );
    assert_eq!(events[0].redaction_version.as_deref(), Some("redaction_v1"));
}

#[tokio::test]
async fn p058_escalation_event_rejects_malformed_payload_json() {
    assert_event_insert_err(
        "ledger-json-bad-001",
        "policy-j",
        "sha256:j",
        |mut e| {
            e.payload_json = Some("{ not valid json ]]]".into());
            e.redaction_version = None;
            e
        },
        "event-bad-json",
        &["payload_json"],
    )
    .await;
}

#[tokio::test]
async fn p058_escalation_event_accepts_valid_payload_json() {
    let (pool, mut tx, now) =
        event_transaction("ledger-json-good-001", "policy-jg", "sha256:jg").await;
    let mut ev = tier_event("event-good-json", "ledger-json-good-001", now);
    ev.event_kind_raw = "escalation.tier_advanced".into();
    ev.tier_id = Some("frontier_profile".into());
    ev.tier_kind_raw = Some("backend_profile".into());
    ev.trigger_raw = Some("contract_output_failure".into());
    ev.payload_json = Some(r#"{"tier_id":"primary_retry","event_kind_raw":"escalation.tier_advanced","trigger_raw":"contract_output_failure"}"#.into());
    escalation::insert_event_tx(&mut tx, &ev).await.unwrap();
    tx.commit().await.unwrap();
    let events = escalation::find_events_by_ledger(&pool, "ledger-json-good-001")
        .await
        .unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].id, "event-good-json");
    assert_eq!(events[0].redaction_version.as_deref(), Some("redaction_v1"));
}

#[tokio::test]
async fn p058_escalation_execution_metadata_insert_and_read() {
    let (pool, run_id) = schema_run().await;
    let (_, exec_id, now) =
        seed_stage_exec(&pool, run_id, "state_3", "Implementation", false).await;
    let mut tx = pool.begin().await.unwrap();
    escalation::insert_ledger_tx(
        &mut tx,
        &active_ledger(run_id, now, "ledger-meta-001", "policy-z", "sha256:z"),
    )
    .await
    .unwrap();
    let mut meta = retry_metadata(exec_id, "ledger-meta-001", 1, now);
    meta.trigger_raw = Some("contract_output_failure".into());
    meta.digest_version = Some("escalation_blocker_digest_v1".into());
    escalation::insert_execution_metadata_tx(&mut tx, &meta)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let rows = escalation::find_execution_metadata_by_ledger(&pool, "ledger-meta-001")
        .await
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].agent_execution_id, exec_id);
    assert_eq!(rows[0].tier_id, "primary_retry");
    assert_eq!(rows[0].tier_kind_raw, "same_backend_retry");
    assert_eq!(rows[0].tier_attempt_index, 1);
    assert_eq!(
        rows[0].digest_version.as_deref(),
        Some("escalation_blocker_digest_v1")
    );
    assert_eq!(rows[0].would_select_tier_id.as_deref(), None);
    assert_eq!(rows[0].would_select_trigger_raw.as_deref(), None);
}

#[tokio::test]
async fn p058_phase1b_shadow_readback_via_left_join() {
    let (pool, run_id) = schema_run().await;
    let (_, exec_id, now) = seed_stage_exec(&pool, run_id, "state_impl", "Impl", true).await;
    let mut ledger = active_ledger(
        run_id,
        now,
        "ledger-shadow-1b-001",
        "p_shadow_test",
        "sha256:shadow",
    );
    ledger.stage_id = "state_impl".into();
    ledger.current_tier_id = Some("primary_retry".into());
    ledger.current_tier_kind_raw = Some("same_backend_retry".into());
    escalation::insert_ledger(&pool, &ledger).await.unwrap();
    let mut tx = pool.begin().await.unwrap();
    escalation::insert_execution_metadata_tx(
        &mut tx,
        &retry_metadata(exec_id, "ledger-shadow-1b-001", 0, now),
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    let mut shadow_tx = pool.begin().await.unwrap();
    escalation::update_shadow_escalation_columns_tx(
        &mut shadow_tx,
        &exec_id.to_string(),
        Some("frontier_profile"),
        Some("contract_output_failure"),
        None,
    )
    .await
    .unwrap();
    shadow_tx.commit().await.unwrap();
    let rows = escalation::find_execution_metadata_by_ledger(&pool, "ledger-shadow-1b-001")
        .await
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(
        rows[0].would_select_tier_id.as_deref(),
        Some("frontier_profile")
    );
    assert_eq!(
        rows[0].would_select_trigger_raw.as_deref(),
        Some("contract_output_failure")
    );
}

#[tokio::test]
async fn p058_escalation_tables_accept_unknown_future_raw_values() {
    let (pool, run_id) = schema_run().await;
    let mut ledger = active_ledger(
        run_id,
        Utc::now(),
        "ledger-future-001",
        "policy-future",
        "sha256:future",
    );
    ledger.stage_id = "state_x".into();
    ledger.agent_id = "future_agent_v99".into();
    ledger.status_raw = "future_unknown_status".into();
    ledger.current_tier_id = Some("future_tier".into());
    ledger.current_tier_kind_raw = Some("future_tier_kind_v99".into());
    ledger.chain_attempt_index = 99;
    ledger.trigger_raw = Some("future_unknown_trigger_v99".into());
    ledger.pause_reason_raw = Some("future_unknown_pause_reason".into());
    escalation::insert_ledger(&pool, &ledger).await.unwrap();
    let row = escalation::find_ledger_by_id(&pool, "ledger-future-001")
        .await
        .unwrap()
        .expect("ledger should be found");
    assert_eq!(row.status_raw, "future_unknown_status");
    assert_eq!(
        row.current_tier_kind_raw.as_deref(),
        Some("future_tier_kind_v99")
    );
    assert_eq!(
        row.trigger_raw.as_deref(),
        Some("future_unknown_trigger_v99")
    );
    assert_eq!(
        row.pause_reason_raw.as_deref(),
        Some("future_unknown_pause_reason")
    );
}

#[tokio::test]
async fn p058_escalation_event_rejects_missing_redaction_version() {
    assert_event_insert_err(
        "ledger-no-redact-001",
        "policy-nr",
        "sha256:nr",
        |mut e| {
            e.tier_id = Some("primary_retry".into());
            e.tier_kind_raw = Some("same_backend_retry".into());
            e.trigger_raw = Some("contract_output_failure".into());
            e.payload_json = Some(r#"{"tier_id":"primary_retry"}"#.into());
            e.redaction_version = None;
            e
        },
        "event-no-redact",
        &["redaction_version"],
    )
    .await;
}

#[tokio::test]
async fn p058_shadow_update_rejects_malformed_decision_json() {
    let (pool, exec_id) = shadow_execution().await;
    let mut tx = pool.begin().await.unwrap();
    let msg = escalation::update_shadow_escalation_columns_tx(
        &mut tx,
        &exec_id.to_string(),
        Some("primary_retry"),
        Some("contract_output_failure"),
        Some("{ not valid json ]]]"),
    )
    .await
    .unwrap_err()
    .to_string();
    assert!(msg.contains("malformed JSON"), "{msg}");
}

#[tokio::test]
async fn p058_shadow_update_fails_for_missing_runtime_facts_row() {
    let (pool, _) = schema_run().await;
    let mut tx = pool.begin().await.unwrap();
    let msg = escalation::update_shadow_escalation_columns_tx(
        &mut tx,
        &AgentExecutionId::new().to_string(),
        Some("primary_retry"),
        Some("contract_output_failure"),
        None,
    )
    .await
    .unwrap_err()
    .to_string();
    assert!(msg.contains("no agent_execution_runtime_facts"), "{msg}");
}

#[tokio::test]
async fn p058_escalation_event_rejects_unknown_redaction_version() {
    assert_event_insert_err(
        "ledger-bad-redact-001",
        "policy-br",
        "sha256:br",
        |mut e| {
            e.tier_id = Some("primary_retry".into());
            e.tier_kind_raw = Some("same_backend_retry".into());
            e.redaction_version = Some("arbitrary_unknown_stamp".into());
            e
        },
        "event-bad-redact",
        &["redaction_version", "allowlist"],
    )
    .await;
}

#[tokio::test]
async fn p058_agent_execution_escalation_columns_roundtrip() {
    let (pool, run_id) = schema_run().await;
    let (now, stage_id, exec_id) = (Utc::now(), StageExecutionId::new(), AgentExecutionId::new());
    stages::insert(
        &pool,
        &running_stage(run_id, stage_id, now, "state_3", "Implementation"),
    )
    .await
    .unwrap();
    let mut ex = code_writer_execution(exec_id, stage_id, now);
    ex.model = Some("sonnet".into());
    ex.invocation_owner_key = Some("owner-key".into());
    ex.escalation_policy_id = Some("code_writer_default_escalation".into());
    ex.escalation_policy_hash = Some("sha256:abc123".into());
    ex.escalation_tier_id = Some("primary_retry".into());
    ex.escalation_tier_kind_raw = Some("same_backend_retry".into());
    ex.escalation_trigger_raw = Some("contract_output_failure".into());
    ex.escalation_digest_version = Some("escalation_blocker_digest_v1".into());
    ex.escalation_ledger_id = Some("ledger-test-esc-roundtrip".into());
    agent_executions::insert(&pool, &ex).await.unwrap();
    let found = agent_executions::find_by_id(&pool, exec_id)
        .await
        .unwrap()
        .expect("agent_execution must be found");
    assert_eq!(
        found.escalation_policy_id.as_deref(),
        Some("code_writer_default_escalation")
    );
    assert_eq!(
        found.escalation_policy_hash.as_deref(),
        Some("sha256:abc123")
    );
    assert_eq!(found.escalation_tier_id.as_deref(), Some("primary_retry"));
    assert_eq!(
        found.escalation_tier_kind_raw.as_deref(),
        Some("same_backend_retry")
    );
    assert_eq!(
        found.escalation_trigger_raw.as_deref(),
        Some("contract_output_failure")
    );
    assert_eq!(
        found.escalation_digest_version.as_deref(),
        Some("escalation_blocker_digest_v1")
    );
    assert_eq!(
        found.escalation_ledger_id.as_deref(),
        Some("ledger-test-esc-roundtrip")
    );
}

#[tokio::test]
async fn p058_escalation_event_fk_rejects_orphan_insert() {
    let pool = create_pool("sqlite::memory:").await.unwrap();
    let mut tx = pool.begin().await.unwrap();
    assert!(escalation::insert_event_tx(
        &mut tx,
        &tier_event("event-orphan", "nonexistent-ledger-id", Utc::now())
    )
    .await
    .is_err());
}

async fn assert_oversized_ledger_field(
    ledger_id: &str,
    policy_id: &str,
    mutate: impl FnOnce(&mut EscalationLedger),
    field_name: &str,
) {
    let (pool, run_id) = schema_run().await;
    let ledger = active_ledger(
        run_id,
        Utc::now(),
        ledger_id,
        policy_id,
        &format!("sha256:{policy_id}"),
    );
    escalation::insert_ledger(&pool, &ledger).await.unwrap();
    let mut bad = ledger;
    mutate(&mut bad);
    let mut tx = pool.begin().await.unwrap();
    let err = escalation::update_ledger_tx(&mut tx, &bad)
        .await
        .expect_err(field_name)
        .to_string();
    assert!(
        err.contains(field_name) && err.contains("exceeds maximum"),
        "{field_name}: {err}"
    );
}

#[tokio::test]
async fn p058_update_ledger_tx_rejects_oversized_status_raw() {
    assert_oversized_ledger_field(
        "ledger-update-cap-001",
        "policy-cap",
        |l| l.status_raw = "x".repeat(300),
        "status_raw",
    )
    .await;
}

#[tokio::test]
async fn p058_update_ledger_tx_rejects_oversized_hint_fields() {
    assert_oversized_ledger_field(
        "ledger-update-cap-002",
        "policy-cap2",
        |l| {
            l.status_raw = "paused".into();
            l.operator_action_hint = Some("x".repeat(1100));
        },
        "operator_action_hint",
    )
    .await;
}

#[tokio::test]
async fn p058_escalation_ledger_unique_chain_constraint_rejects_duplicate() {
    let ((pool, run_id), now) = (schema_run().await, Utc::now());
    let ledger_a = EscalationLedger {
        stage_execution_id: Some("stage-exec-001".into()),
        ..active_ledger(run_id, now, "ledger-unique-001", "policy-u", "sha256:u1")
    };
    escalation::insert_ledger(&pool, &ledger_a).await.unwrap();
    let ledger_b = EscalationLedger {
        stage_execution_id: Some("stage-exec-001".into()),
        ..active_ledger(run_id, now, "ledger-unique-002", "policy-u", "sha256:u2")
    };
    assert!(escalation::insert_ledger(&pool, &ledger_b).await.is_err());
    escalation::insert_ledger(
        &pool,
        &EscalationLedger {
            id: "ledger-unique-003".into(),
            stage_execution_id: Some("stage-exec-002".into()),
            ..ledger_a
        },
    )
    .await
    .expect("distinct stage execution must own distinct chain");
}

async fn assert_oversized_event_field(
    slug: &str,
    mutate: impl FnOnce(&mut EscalationEvent),
    field_name: &str,
) {
    let ledger_id = format!("ledger-evt-{slug}");
    let (_, mut tx, now) = event_transaction(
        &ledger_id,
        &format!("policy-evt-{slug}"),
        &format!("sha256:{slug}"),
    )
    .await;
    let mut bad = tier_event(&format!("event-evt-{slug}"), &ledger_id, now);
    mutate(&mut bad);
    let err = escalation::insert_event_tx(&mut tx, &bad)
        .await
        .expect_err(field_name)
        .to_string();
    assert!(
        err.contains(field_name) && err.contains("exceeds maximum"),
        "{field_name}: {err}"
    );
}

#[tokio::test]
async fn p058_insert_event_tx_rejects_oversized_event_kind_raw() {
    assert_oversized_event_field(
        "cap-001",
        |e| e.event_kind_raw = "x".repeat(300),
        "event_kind_raw",
    )
    .await;
}

#[tokio::test]
async fn p058_insert_event_tx_rejects_oversized_tier_and_trigger_fields() {
    assert_oversized_event_field(
        "cap-002",
        |e| e.trigger_raw = Some("t".repeat(300)),
        "trigger_raw",
    )
    .await;
}

#[tokio::test]
async fn p058_execution_metadata_idempotency_key_rejects_duplicate_attempt() {
    use db::repos::{agent_executions, escalation, stages};
    use domain::ids::StageExecutionId;

    let ((pool, run_id), now, stage_id) = (schema_run().await, Utc::now(), StageExecutionId::new());
    stages::insert(
        &pool,
        &running_stage(run_id, stage_id, now, "state_3", "Implementation"),
    )
    .await
    .unwrap();
    escalation::insert_ledger(
        &pool,
        &active_ledger(run_id, now, "ledger-idem-001", "policy-idem", "sha256:idem"),
    )
    .await
    .unwrap();
    let (exec_id_1, exec_id_2) = (AgentExecutionId::new(), AgentExecutionId::new());
    for exec_id in [exec_id_1, exec_id_2] {
        agent_executions::insert(
            &pool,
            &AgentExecution {
                model: Some("sonnet".into()),
                ..code_writer_execution(exec_id, stage_id, now)
            },
        )
        .await
        .unwrap();
    }
    let mut tx = pool.begin().await.unwrap();
    escalation::insert_execution_metadata_tx(
        &mut tx,
        &EscalationExecutionMetadata {
            trigger_raw: Some("contract_output_failure".into()),
            ..retry_metadata(exec_id_1, "ledger-idem-001", 1, now)
        },
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    let mut tx2 = pool.begin().await.unwrap();
    assert!(escalation::insert_execution_metadata_tx(
        &mut tx2,
        &retry_metadata(exec_id_2, "ledger-idem-001", 1, now),
    )
    .await
    .is_err());
}

#[tokio::test]
async fn p058_escalation_ledger_unique_chain_allows_different_policy() {
    let ((pool, run_id), now) = (schema_run().await, Utc::now());
    for (ledger_id, policy_id) in [
        ("ledger-diff-policy-001", "policy-a"),
        ("ledger-diff-policy-002", "policy-b"),
    ] {
        escalation::insert_ledger(
            &pool,
            &active_ledger(run_id, now, ledger_id, policy_id, "sha256:hash"),
        )
        .await
        .unwrap();
    }
}

async fn assert_sec003_event_rejected(slug: &str, bad_ref: &str) {
    let ledger_id = format!("ledger-sec003-{slug}");
    let (_, mut tx, now) = event_transaction(
        &ledger_id,
        &format!("policy-sec003-{slug}"),
        &format!("sha256:{slug}"),
    )
    .await;
    let bad = EscalationEvent {
        payload_json: Some(format!(r#"{{"redacted_evidence_ref":"{bad_ref}"}}"#)),
        ..tier_event(&format!("event-sec003-{slug}"), &ledger_id, now)
    };
    assert!(
        escalation::insert_event_tx(&mut tx, &bad).await.is_err(),
        "rejected {bad_ref}"
    );
}

#[tokio::test]
async fn p058_sec003_event_rejects_credential_bypass_in_ref_field() {
    assert_sec003_event_rejected("cred", "sha256:sk-abcdefghijklmnopqrstuvwxyz01234").await;
}

#[tokio::test]
async fn p058_sec003_event_rejects_url_bypass_in_ref_field() {
    assert_sec003_event_rejected("url", "sha256:https://evil.example.com/path").await;
}

#[tokio::test]
async fn p058_sec003_event_rejects_absolute_path_bypass_in_ref_field() {
    assert_sec003_event_rejected("path", "sha256:/Users/attacker/secret.txt").await;
}

#[tokio::test]
async fn p058_sec003_event_accepts_valid_sha256_ref() {
    let ((pool, run_id), now) = (schema_run().await, Utc::now());
    escalation::insert_ledger(
        &pool,
        &active_ledger(
            run_id,
            now,
            "ledger-sec003-good",
            "policy-sec003-good",
            "sha256:good",
        ),
    )
    .await
    .unwrap();
    let ev = EscalationEvent {
        payload_json: Some(r#"{"redacted_evidence_ref":"sha256:a3f1b2c4d5e6f7890123456789abcdef0123456789abcdef0123456789abcdef"}"#.into()),
        ..tier_event("event-sec003-good", "ledger-sec003-good", now)
    };
    let mut tx = pool.begin().await.unwrap();
    escalation::insert_event_tx(&mut tx, &ev).await.unwrap();
}

#[tokio::test]
async fn p058_shadow_decision_json_rejects_unknown_keys() {
    assert_shadow_rejected(
        Some("primary_retry"),
        Some("contract_output_failure"),
        Some(r#"{"tier_id": "t1", "secret": "sk-abc"}"#),
        &["unknown key"],
    )
    .await;
}

#[tokio::test]
async fn p058_shadow_decision_json_accepts_valid_tier_metadata() {
    write_shadow_columns(
        Some("primary_retry"),
        Some("contract_output_failure"),
        Some(r#"{"tier_id": "primary_retry", "tier_kind_raw": "same_backend_retry", "policy_id": "code_writer_default", "redaction_version": "redaction_v1"}"#),
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn p058_insert_or_ignore_ledger_idempotent() {
    let (pool, run_id) = schema_run().await;
    let ledger = EscalationLedger {
        stage_execution_id: Some("stage-exec-idempotent".into()),
        current_tier_id: Some("primary_retry".into()),
        current_tier_kind_raw: Some("same_backend_retry".into()),
        ..active_ledger(
            run_id,
            Utc::now(),
            "ledger-idempotent-1",
            "policy_a",
            "sha256:abcdef1234",
        )
    };
    assert_eq!(
        escalation::insert_or_ignore_ledger(&pool, &ledger)
            .await
            .unwrap(),
        "ledger-idempotent-1"
    );
    let ledger2 = EscalationLedger {
        id: "ledger-idempotent-2".into(),
        ..ledger
    };
    assert_eq!(
        escalation::insert_or_ignore_ledger(&pool, &ledger2)
            .await
            .unwrap(),
        "ledger-idempotent-1"
    );
}

async fn write_shadow_columns(
    tier_id: Option<&str>,
    trigger_raw: Option<&str>,
    decision_json: Option<&str>,
) -> anyhow::Result<()> {
    let (pool, exec_id) = shadow_execution().await;
    let mut tx = pool.begin().await.unwrap();
    escalation::update_shadow_escalation_columns_tx(
        &mut tx,
        &exec_id.to_string(),
        tier_id,
        trigger_raw,
        decision_json,
    )
    .await
}

async fn assert_shadow_rejected(
    tier_id: Option<&str>,
    trigger_raw: Option<&str>,
    decision_json: Option<&str>,
    expected_any: &[&str],
) {
    let err = write_shadow_columns(tier_id, trigger_raw, decision_json)
        .await
        .expect_err("invalid shadow input must be rejected")
        .to_string();
    assert!(
        expected_any.iter().any(|needle| err.contains(needle)),
        "expected {expected_any:?}; got: {err}"
    );
}

#[tokio::test]
async fn p058_shadow_json_rejects_sk_credential_in_tier_id() {
    assert_shadow_rejected(
        None,
        None,
        Some(r#"{"tier_id": "sk-abcdef1234567890", "policy_id": "p1"}"#),
        &["credential", "P058-SEC-M1"],
    )
    .await;
}

#[tokio::test]
async fn p058_shadow_json_rejects_bearer_token_in_trigger_raw() {
    assert_shadow_rejected(
        None,
        None,
        Some(r#"{"trigger_raw": "Bearer eyJhbGciOiJIUzI1NiJ9", "policy_id": "p1"}"#),
        &["whitespace", "credential", "P058-SEC-M1"],
    )
    .await;
}

#[tokio::test]
async fn p058_shadow_json_rejects_absolute_path_in_tier_kind_raw() {
    assert_shadow_rejected(
        None,
        None,
        Some(r#"{"tier_kind_raw": "same_backend_retry", "tier_id": "/Users/user/secret.txt"}"#),
        &["credential", "path", "P058-SEC-M1"],
    )
    .await;
}

#[tokio::test]
async fn p058_shadow_json_rejects_string_chain_attempt_index() {
    assert_shadow_rejected(
        None,
        None,
        Some(r#"{"chain_attempt_index": "two", "policy_id": "p1"}"#),
        &["chain_attempt_index", "number"],
    )
    .await;
}

#[tokio::test]
async fn p058_shadow_json_rejects_unknown_redaction_version() {
    assert_shadow_rejected(
        None,
        None,
        Some(r#"{"redaction_version": "arbitrary_v99", "policy_id": "p1"}"#),
        &["redaction_version", "allowlist"],
    )
    .await;
}

#[tokio::test]
async fn p058_shadow_json_rejects_prose_in_timestamp_utc() {
    assert_shadow_rejected(
        None,
        None,
        Some(r#"{"timestamp_utc": "Bearer sk-abc not a timestamp", "policy_id": "p1"}"#),
        &["timestamp_utc", "ISO 8601", "P058-SEC-M1"],
    )
    .await;
}

#[tokio::test]
async fn p058_shadow_column_tier_id_rejects_credential_prefix() {
    assert_shadow_rejected(
        Some("sk-abcdef1234567890"),
        None,
        None,
        &["credential", "P058-SEC-M1"],
    )
    .await;
}

#[tokio::test]
async fn p058_shadow_column_trigger_raw_rejects_absolute_path() {
    assert_shadow_rejected(
        None,
        Some("/Users/user/tokens.json"),
        None,
        &["credential", "path", "P058-SEC-M1"],
    )
    .await;
}

#[tokio::test]
async fn p058_shadow_column_trigger_raw_rejects_prose() {
    assert_shadow_rejected(
        None,
        Some("This is a raw agent transcript line with prose"),
        None,
        &["whitespace", "identifier", "P058-SEC-M1"],
    )
    .await;
}

#[tokio::test]
async fn p058_shadow_column_inputs_accept_valid_identifiers() {
    write_shadow_columns(Some("primary_retry"), Some("contract_output_failure"), None)
        .await
        .unwrap();
}

#[tokio::test]
async fn p058_shadow_column_rejects_tmp_and_opt_absolute_paths() {
    for bad_path in ["/tmp/token", "/private/tmp/key", "/opt/secret"] {
        assert_shadow_rejected(
            None,
            Some(bad_path),
            None,
            &["credential", "path", "P058-SEC-MEDIUM"],
        )
        .await;
    }
}

async fn assert_direct_event_sql_fails(
    ledger_id: &str,
    stage_id: &str,
    policy: &str,
    hash: &str,
    sql: &'static str,
) {
    let ((pool, run_id), now) = (schema_run().await, Utc::now());
    let ledger = EscalationLedger {
        stage_id: stage_id.into(),
        ..active_ledger(run_id, now, ledger_id, policy, hash)
    };
    escalation::insert_ledger(&pool, &ledger).await.unwrap();
    assert!(sqlx::query(sql)
        .bind(now.to_rfc3339())
        .execute(&pool)
        .await
        .is_err());
}

#[tokio::test]
async fn p058_escalation_events_direct_insert_without_redaction_version_fails() {
    assert_direct_event_sql_fails(
        "ledger-block4-001",
        "state_block4",
        "policy-block4",
        "sha256:block4",
        "INSERT INTO escalation_events (id, escalation_ledger_id, event_kind_raw, created_at) VALUES ('evt-block4', 'ledger-block4-001', 'escalation.tier_selected', ?1)",
    )
    .await;
}

#[tokio::test]
async fn p058_escalation_events_direct_insert_with_invalid_redaction_version_fails() {
    assert_direct_event_sql_fails(
        "ledger-block4-002",
        "state_block4b",
        "policy-block4b",
        "sha256:block4b",
        "INSERT INTO escalation_events (id, escalation_ledger_id, event_kind_raw, redaction_version, created_at) VALUES ('evt-block4b', 'ledger-block4-002', 'escalation.tier_selected', 'v99_unreviewed', ?1)",
    )
    .await;
}

#[tokio::test]
async fn p058_insert_or_ignore_ledger_rejects_policy_hash_drift() {
    let ((pool, run_id), now) = (schema_run().await, Utc::now());
    let orig = EscalationLedger {
        stage_id: "impl_stage".into(),
        stage_execution_id: Some("stage-exec-drift".into()),
        current_tier_id: Some("retry_tier".into()),
        current_tier_kind_raw: Some("same_backend_retry".into()),
        ..active_ledger(
            run_id,
            now,
            uuid::Uuid::new_v4().to_string(),
            "drift_test_policy",
            "sha256:aaaaaaaaaaaaaaaa",
        )
    };
    assert_eq!(
        escalation::insert_or_ignore_ledger(&pool, &orig)
            .await
            .unwrap(),
        orig.id
    );
    let drifted = EscalationLedger {
        id: uuid::Uuid::new_v4().to_string(),
        policy_hash: "sha256:bbbbbbbbbbbbbbbb".into(),
        ..orig.clone()
    };
    let err_msg = escalation::insert_or_ignore_ledger(&pool, &drifted)
        .await
        .unwrap_err()
        .to_string();
    assert!(err_msg.contains("escalation_policy_drift"), "{err_msg}");
    let row: (String, Option<String>) =
        sqlx::query_as("SELECT status_raw, pause_reason_raw FROM escalation_ledger WHERE id = ?")
            .bind(&orig.id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(
        (&*row.0, row.1.as_deref()),
        ("paused", Some("escalation_policy_drift"))
    );
}

#[tokio::test]
async fn p058_insert_or_ignore_ledger_returns_existing_id_on_matching_hash() {
    let (pool, run_id) = schema_run().await;
    let ledger = EscalationLedger {
        stage_id: "idempotent_stage".into(),
        stage_execution_id: Some("stage-exec-matching".into()),
        current_tier_id: Some("tier_a".into()),
        current_tier_kind_raw: Some("same_backend_retry".into()),
        ..active_ledger(
            run_id,
            Utc::now(),
            "idempotent-ledger-001",
            "idempotent_policy",
            "sha256:cccccccccccccccc",
        )
    };
    let id1 = escalation::insert_or_ignore_ledger(&pool, &ledger)
        .await
        .unwrap();
    let id2 = escalation::insert_or_ignore_ledger(
        &pool,
        &EscalationLedger {
            id: "idempotent-ledger-002".into(),
            ..ledger
        },
    )
    .await
    .unwrap();
    assert_eq!(
        (&*id1, &*id2),
        ("idempotent-ledger-001", "idempotent-ledger-001")
    );
}

#[tokio::test]
async fn p058_next_tier_attempt_index_increments_per_tier_prevents_idempotency_violation() {
    let ((pool, run_id), now, stage_id) = (schema_run().await, Utc::now(), StageExecutionId::new());
    escalation::insert_ledger(
        &pool,
        &EscalationLedger {
            stage_id: "state_impl".into(),
            current_tier_id: Some("primary_retry".into()),
            current_tier_kind_raw: Some("same_backend_retry".into()),
            ..active_ledger(
                run_id,
                now,
                "ledger-retry-idx-001",
                "test_policy",
                "sha256:aaaa",
            )
        },
    )
    .await
    .unwrap();
    stages::insert(
        &pool,
        &running_stage(run_id, stage_id, now, "state_impl", "Impl"),
    )
    .await
    .unwrap();
    for (tier, expected_idx) in [
        ("primary_retry", 0),
        ("primary_retry", 1),
        ("primary_retry", 2),
        ("frontier_profile", 0),
    ] {
        let exec_id = AgentExecutionId::new();
        agent_executions::insert(&pool, &code_writer_execution(exec_id, stage_id, now))
            .await
            .unwrap();
        let mut tx = pool.begin().await.unwrap();
        let idx = escalation::next_tier_attempt_index_tx(&mut tx, "ledger-retry-idx-001", tier)
            .await
            .unwrap();
        assert_eq!(idx, expected_idx);
        escalation::insert_execution_metadata_tx(
            &mut tx,
            &EscalationExecutionMetadata {
                tier_id: tier.into(),
                ..retry_metadata(exec_id, "ledger-retry-idx-001", idx, now)
            },
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
    }
    assert_eq!(
        escalation::find_execution_metadata_by_ledger(&pool, "ledger-retry-idx-001")
            .await
            .unwrap()
            .len(),
        4
    );
}

#[path = "../../domain/test-support/records.rs"]
mod test_records;
