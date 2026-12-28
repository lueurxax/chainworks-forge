// boundary-no-op: waveaf-af3 test-only consolidation; APIs and boundaries unchanged
/// P058 Phase 0-1: Escalation schema, persistence, and domain type validation.
/// Table-driven and scenario-grouped coverage preserving every constraint,
/// metric, redaction rule, byte cap, ambiguity axis, and drift invariant.
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use chrono::{DateTime, Utc};
use db::repos::{agent_execution_runtime_facts, agent_executions, escalation, ideas, runs, stages};
use db::writer::{register_shared_writer, DbWriter};
use domain::agent::{AgentExecution, AgentExecutionRuntimeFacts, AgentStatus};
use domain::escalation::{
    EscalationEvent, EscalationExecutionMetadata, EscalationLedger, EscalationPauseReason,
    EscalationTierKind,
};
use domain::idea::Idea;
use domain::ids::{AgentExecutionId, RunId, StageExecutionId};
use domain::run::Run;
use domain::stage::{StageExecution, StageStatus};
use workflow::escalation_policy::{
    validate_policies_for_ambiguous_bindings, validate_policies_for_unsafe_stage_bindings,
    validate_policy_structure, AppliesToYaml, EscalationPolicyYaml, EscalationTierYaml,
    EscalationTriggerYaml,
};

async fn seed_minimal_run() -> (sqlx::PgPool, RunId) {
    let pool = crate::pg_fixture::open("").await.unwrap();
    register_shared_writer(&pool, Arc::new(DbWriter::new(pool.clone())))
        .await
        .unwrap();
    let idea = Idea {
        title: "P058 escalation".into(),
        body: "schema test".into(),
        ..test_records::test_idea()
    };
    let run = Run {
        workspace_root: "/tmp".into(),
        artifact_root: "/tmp".into(),
        current_state: Some("implementation".into()),
        ..test_records::test_run(idea.id)
    };
    ideas::insert(&pool, &idea).await.unwrap();
    runs::insert(&pool, &run).await.unwrap();
    (pool, run.id)
}

fn base_ledger(
    id: &str,
    run_id: RunId,
    policy_id: &str,
    policy_hash: &str,
    now: DateTime<Utc>,
) -> EscalationLedger {
    EscalationLedger {
        id: id.into(),
        run_id,
        stage_id: "state_3".into(),
        agent_id: "code_writer".into(),
        policy_id: policy_id.into(),
        policy_hash: policy_hash.into(),
        status_raw: "active".into(),
        created_at: now,
        updated_at: now,
        ..test_records::escalation_ledger()
    }
}

fn base_event(id: &str, ledger_id: &str, now: DateTime<Utc>) -> EscalationEvent {
    EscalationEvent {
        id: id.into(),
        escalation_ledger_id: ledger_id.into(),
        event_kind_raw: "escalation.tier_selected".into(),
        redaction_version: Some("redaction_v1".into()),
        created_at: now,
        ..Default::default()
    }
}

fn base_metadata(
    exec_id: AgentExecutionId,
    ledger_id: &str,
    now: DateTime<Utc>,
) -> EscalationExecutionMetadata {
    EscalationExecutionMetadata {
        agent_execution_id: exec_id,
        escalation_ledger_id: ledger_id.into(),
        tier_id: "primary_retry".into(),
        tier_kind_raw: EscalationTierKind::SameBackendRetry.to_string(),
        tier_attempt_index: 1,
        created_at: now,
        updated_at: now,
        ..Default::default()
    }
}

fn base_stage(id: StageExecutionId, run_id: RunId, now: DateTime<Utc>) -> StageExecution {
    StageExecution {
        id,
        run_id,
        stage_id: "state_3".into(),
        label: "Impl".into(),
        status: StageStatus::Running,
        iteration: 1,
        attempt_number: 1,
        started_at: now,
        ..test_records::stage_execution()
    }
}

fn base_exec(
    id: AgentExecutionId,
    stage_execution_id: Option<StageExecutionId>,
    now: DateTime<Utc>,
) -> AgentExecution {
    AgentExecution {
        id,
        started_at: now,
        status: AgentStatus::Running,
        invocation_owner_key: Some("owner".into()),
        ..test_records::test_execution(stage_execution_id)
    }
}

async fn seed_stage_and_exec(
    pool: &sqlx::PgPool,
    run_id: RunId,
    stage_name: &str,
    label: &str,
    now: DateTime<Utc>,
) -> (StageExecutionId, AgentExecutionId) {
    let (stage_id, exec_id) = (StageExecutionId::new(), AgentExecutionId::new());
    stages::insert(
        pool,
        &StageExecution {
            stage_id: stage_name.into(),
            label: label.into(),
            ..base_stage(stage_id, run_id, now)
        },
    )
    .await
    .unwrap();
    agent_executions::insert(pool, &base_exec(exec_id, Some(stage_id), now))
        .await
        .unwrap();
    (stage_id, exec_id)
}

async fn insert_runtime_facts_row(pool: &sqlx::PgPool, exec_id: AgentExecutionId) {
    agent_execution_runtime_facts::upsert(
        pool,
        &AgentExecutionRuntimeFacts::defaults_for(exec_id, Utc::now()),
    )
    .await
    .unwrap();
}

async fn update_shadow(
    pool: &sqlx::PgPool,
    exec_id: AgentExecutionId,
    tier_id: Option<&str>,
    trigger_raw: Option<&str>,
    decision_json: Option<&str>,
) -> anyhow::Result<()> {
    let mut tx = pool.begin().await.unwrap();
    let res = escalation::update_shadow_escalation_columns_tx(
        &mut tx,
        &exec_id.to_string(),
        tier_id,
        trigger_raw,
        decision_json,
    )
    .await;
    if res.is_ok() {
        tx.commit().await.unwrap();
    }
    res
}

fn tier_yaml(tier_id: &str, kind: &str, max_attempts: Option<u32>) -> EscalationTierYaml {
    EscalationTierYaml {
        tier_id: tier_id.into(),
        kind: kind.into(),
        backend_profile_id: None,
        max_attempts,
    }
}

fn retry_tier(tier_id: &str, max_attempts: Option<u32>) -> EscalationTierYaml {
    tier_yaml(tier_id, "same_backend_retry", max_attempts)
}

fn base_policy(
    policy_id: &str,
    agent_id: Option<&str>,
    backend_profile_id: Option<&str>,
    stage_id: Option<&str>,
    max_chain_attempts: u32,
    tiers: Vec<EscalationTierYaml>,
) -> EscalationPolicyYaml {
    EscalationPolicyYaml {
        policy_id: policy_id.into(),
        schema_version: "escalation_policy_v1".into(),
        enabled_default: false,
        applies_to: AppliesToYaml {
            agent_id: agent_id.map(Into::into),
            backend_profile_id: backend_profile_id.map(Into::into),
            stage_id: stage_id.map(Into::into),
        },
        max_chain_attempts,
        max_chain_wall_clock_seconds: 3600,
        triggers: vec![EscalationTriggerYaml::ContractOutputFailure],
        tiers,
    }
}

fn assert_err_contains_any(err: anyhow::Error, expected: &[&str], label: &str) {
    let msg = err.to_string();
    assert!(
        expected.iter().any(|needle| msg.contains(needle)),
        "{label}: expected one of {expected:?}, got: {msg}"
    );
}

#[tokio::test]
async fn p058_escalation_ledger_roundtrip_caps_uniqueness_and_drift() {
    let (pool, run_id) = seed_minimal_run().await;
    let now = Utc::now();

    // Insert/read roundtrip.
    let ledger = EscalationLedger {
        stage_id: "state_3_implementation".into(),
        current_tier_id: Some("primary_retry".into()),
        current_tier_kind_raw: Some(EscalationTierKind::SameBackendRetry.to_string()),
        ..base_ledger(
            "ledger-test-001",
            run_id,
            "code_writer_default_escalation",
            "sha256:testpolicyhash",
            now,
        )
    };
    escalation::insert_ledger(&pool, &ledger).await.unwrap();
    let rows = escalation::find_ledgers_by_run(&pool, run_id).await.unwrap();
    assert_eq!(rows.len(), 1);
    let r = &rows[0];
    assert_eq!(
        (
            r.id.as_str(),
            r.run_id,
            r.agent_id.as_str(),
            r.policy_id.as_str(),
            r.status_raw.as_str(),
            r.current_tier_id.as_deref(),
            r.current_tier_kind_raw.as_deref(),
        ),
        (
            "ledger-test-001",
            run_id,
            "code_writer",
            "code_writer_default_escalation",
            "active",
            Some("primary_retry"),
            Some("same_backend_retry"),
        )
    );

    // Paused chain + unknown future raw values roundtrip unchanged.
    let pause_reason = EscalationPauseReason::EscalationChainExhausted.to_string();
    let paused = EscalationLedger {
        stage_execution_id: Some("stage-exec-idempotent".into()),
        status_raw: "exhausted".into(),
        chain_attempt_index: 6,
        trigger_raw: Some("repeated_same_blocker_digest".into()),
        pause_reason_raw: Some(pause_reason.clone()),
        operator_action_hint: Some("Extend the chain or accept terminal pause.".into()),
        runbook_anchor: Some("escalation/chain-exhausted".into()),
        ..base_ledger("ledger-paused-001", run_id, "policy-x", "sha256:test", now)
    };
    let future = EscalationLedger {
        stage_id: "state_x".into(),
        agent_id: "future_agent_v99".into(),
        status_raw: "future_unknown_status".into(),
        current_tier_id: Some("future_tier".into()),
        current_tier_kind_raw: Some("future_tier_kind_v99".into()),
        chain_attempt_index: 99,
        trigger_raw: Some("future_unknown_trigger_v99".into()),
        pause_reason_raw: Some("future_unknown_pause_reason".into()),
        ..base_ledger("ledger-future-001", run_id, "policy-future", "sha256:future", now)
    };
    for candidate in [&paused, &future] {
        escalation::insert_ledger(&pool, candidate).await.unwrap();
        let row = escalation::find_ledger_by_id(&pool, &candidate.id)
            .await
            .unwrap()
            .expect("roundtripped ledger");
        assert_eq!(
            (
                row.status_raw.as_str(),
                row.current_tier_kind_raw.as_deref(),
                row.chain_attempt_index,
                row.trigger_raw.as_deref(),
                row.pause_reason_raw.as_deref(),
            ),
            (
                candidate.status_raw.as_str(),
                candidate.current_tier_kind_raw.as_deref(),
                candidate.chain_attempt_index,
                candidate.trigger_raw.as_deref(),
                candidate.pause_reason_raw.as_deref(),
            )
        );
    }

    // SEC-004: update_ledger_tx enforces byte caps on status_raw and operator_action_hint.
    for (label, candidate, field) in [
        (
            "oversized status_raw",
            EscalationLedger { status_raw: "x".repeat(300), ..ledger.clone() },
            "status_raw",
        ),
        (
            "oversized operator_action_hint",
            EscalationLedger { operator_action_hint: Some("x".repeat(1100)), ..paused.clone() },
            "operator_action_hint",
        ),
    ] {
        let mut tx = pool.begin().await.unwrap();
        let msg = escalation::update_ledger_tx(&mut tx, &candidate)
            .await
            .expect_err(label)
            .to_string();
        assert!(msg.contains(field) && msg.contains("exceeds maximum"), "{label}: {msg}");
    }

    // BLOCK-6: unique chain per concrete stage execution and policy_id.
    let unique_a = EscalationLedger {
        stage_execution_id: Some("stage-exec-001".into()),
        ..base_ledger("ledger-unique-001", run_id, "policy-u", "sha256:u1", now)
    };
    escalation::insert_ledger(&pool, &unique_a).await.unwrap();
    let unique_dup = EscalationLedger {
        stage_execution_id: Some("stage-exec-001".into()),
        ..base_ledger("ledger-unique-002", run_id, "policy-u", "sha256:u2", now)
    };
    assert!(escalation::insert_ledger(&pool, &unique_dup).await.is_err());
    escalation::insert_ledger(
        &pool,
        &EscalationLedger {
            id: "ledger-unique-003".into(),
            stage_execution_id: Some("stage-exec-002".into()),
            ..unique_a
        },
    )
    .await
    .expect("distinct stage execution must own separate chain");
    for (id, policy_id) in [
        ("ledger-diff-policy-001", "policy-a"),
        ("ledger-diff-policy-002", "policy-b"),
    ] {
        escalation::insert_ledger(&pool, &base_ledger(id, run_id, policy_id, "sha256:hash", now))
            .await
            .expect("distinct policy_id must own separate chain");
    }

    // insert_or_ignore_ledger idempotency on matching hash + durable pause on drift.
    let idem = EscalationLedger {
        stage_id: "idempotent_stage".into(),
        stage_execution_id: Some("stage-exec-matching".into()),
        current_tier_id: Some("tier_a".into()),
        current_tier_kind_raw: Some("same_backend_retry".into()),
        ..base_ledger("idempotent-ledger-001", run_id, "idempotent_policy", "sha256:cccccccccccccccc", now)
    };
    let id1 = escalation::insert_or_ignore_ledger(&pool, &idem).await.unwrap();
    let id2 = escalation::insert_or_ignore_ledger(
        &pool,
        &EscalationLedger { id: "idempotent-ledger-002".into(), ..idem.clone() },
    )
    .await
    .unwrap();
    assert_eq!((id1.as_str(), id2.as_str()), ("idempotent-ledger-001", "idempotent-ledger-001"));

    let drift_orig = EscalationLedger {
        stage_id: "impl_stage".into(),
        stage_execution_id: Some("stage-exec-drift".into()),
        current_tier_id: Some("retry_tier".into()),
        current_tier_kind_raw: Some("same_backend_retry".into()),
        ..base_ledger(
            &uuid::Uuid::new_v4().to_string(),
            run_id,
            "drift_test_policy",
            "sha256:aaaaaaaaaaaaaaaa",
            now,
        )
    };
    assert_eq!(escalation::insert_or_ignore_ledger(&pool, &drift_orig).await.unwrap(), drift_orig.id);
    let drift_err = escalation::insert_or_ignore_ledger(
        &pool,
        &EscalationLedger {
            id: uuid::Uuid::new_v4().to_string(),
            policy_hash: "sha256:bbbbbbbbbbbbbbbb".into(),
            ..drift_orig.clone()
        },
    )
    .await
    .expect_err("drifted policy_hash must fail");
    assert_err_contains_any(drift_err, &["escalation_policy_drift"], "policy hash drift");
    let (status, pause_reason): (String, Option<String>) =
        sqlx::query_as("SELECT status_raw, pause_reason_raw FROM escalation_ledger WHERE id = $1")
            .bind(&drift_orig.id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!((status.as_str(), pause_reason.as_deref()), ("paused", Some("escalation_policy_drift")));
}

#[tokio::test]
async fn p058_escalation_event_journal_metrics_fk_and_validation_matrix() {
    let (pool, run_id) = seed_minimal_run().await;
    let now = Utc::now();
    let ledger = EscalationLedger {
        current_tier_id: Some("primary_retry".into()),
        current_tier_kind_raw: Some("same_backend_retry".into()),
        ..base_ledger("ledger-events-001", run_id, "policy-y", "sha256:y", now)
    };
    escalation::insert_ledger(&pool, &ledger).await.unwrap();

    // Valid events increment both counters and verify JSON payload + valid sha256 ref.
    let before_exhausted =
        db::metrics::get_counter("chain_exhausted_total_by_terminal_tier_kind:same_backend_retry");
    let before_repeated = db::metrics::get_counter("escalation_repeated_digest_no_progress_total");
    let valid_sha = "sha256:a3f1b2c4d5e6f7890123456789abcdef0123456789abcdef0123456789abcdef";
    let mut tx = pool.begin().await.unwrap();
    for ev in [
        EscalationEvent {
            event_kind_raw: "escalation.chain_exhausted".into(),
            tier_id: Some("primary_retry".into()),
            tier_kind_raw: Some("same_backend_retry".into()),
            trigger_raw: Some("contract_output_failure".into()),
            pause_reason_raw: Some("escalation_repeated_digest_no_progress".into()),
            ..base_event("event-001", "ledger-events-001", now)
        },
        EscalationEvent {
            event_kind_raw: "escalation.tier_advanced".into(),
            tier_id: Some("frontier_profile".into()),
            tier_kind_raw: Some("backend_profile".into()),
            trigger_raw: Some("contract_output_failure".into()),
            payload_json: Some(r#"{"tier_id":"primary_retry","event_kind_raw":"escalation.tier_advanced","trigger_raw":"contract_output_failure"}"#.into()),
            ..base_event("event-good-json", "ledger-events-001", now)
        },
        EscalationEvent {
            payload_json: Some(format!(r#"{{"redacted_evidence_ref":"{valid_sha}"}}"#)),
            ..base_event("event-sec003-good", "ledger-events-001", now)
        },
    ] {
        escalation::insert_event_tx(&mut tx, &ev).await.unwrap();
    }
    tx.commit().await.unwrap();

    assert_eq!(
        db::metrics::get_counter("chain_exhausted_total_by_terminal_tier_kind:same_backend_retry"),
        before_exhausted + 1
    );
    assert_eq!(
        db::metrics::get_counter("escalation_repeated_digest_no_progress_total"),
        before_repeated + 1
    );
    let events = escalation::find_events_by_ledger(&pool, "ledger-events-001")
        .await
        .unwrap();
    assert_eq!(events.len(), 3);
    assert_eq!(
        (events[0].event_kind_raw.as_str(), events[0].redaction_version.as_deref()),
        ("escalation.chain_exhausted", Some("redaction_v1"))
    );

    // Rejections matrix: malformed JSON, redaction_version rules, byte caps, SEC-003 bypasses.
    let kind_cap = "x".repeat(300);
    let trigger_cap = "t".repeat(300);
    let cases: [(&str, &str, Option<&str>, Option<&str>, Option<&str>, Option<&str>, &[&str]); 8] = [
        ("malformed payload_json", "evt-bad-json", None, None, Some("{ not valid json ]]]"), None, &["payload_json"]),
        ("missing redaction_version", "evt-no-redact", None, None, Some(r#"{"tier_id":"primary_retry"}"#), None, &["redaction_version"]),
        ("unknown redaction_version", "evt-bad-redact", None, None, None, Some("arbitrary_unknown_stamp"), &["redaction_version", "allowlist"]),
        ("oversized event_kind_raw", "evt-cap-kind", Some(&kind_cap), None, None, Some("redaction_v1"), &["event_kind_raw"]),
        ("oversized trigger_raw", "evt-cap-trigger", None, Some(&trigger_cap), None, Some("redaction_v1"), &["trigger_raw"]),
        ("sec003 credential bypass", "evt-sec003-cred", None, None, Some(r#"{"redacted_evidence_ref":"sha256:sk-abcdefghijklmnopqrstuvwxyz01234"}"#), Some("redaction_v1"), &[]),
        ("sec003 url bypass", "evt-sec003-url", None, None, Some(r#"{"redacted_evidence_ref":"sha256:https://evil.example.com/path"}"#), Some("redaction_v1"), &[]),
        ("sec003 abs path bypass", "evt-sec003-path", None, None, Some(r#"{"redacted_evidence_ref":"sha256:/Users/attacker/secret.txt"}"#), Some("redaction_v1"), &[]),
    ];
    for (label, id, kind, trigger, payload, redaction, expected) in cases {
        let mut ev = base_event(id, "ledger-events-001", now);
        if let Some(k) = kind {
            ev.event_kind_raw = k.into();
        }
        ev.trigger_raw = trigger.map(Into::into);
        ev.payload_json = payload.map(Into::into);
        ev.redaction_version = redaction.map(Into::into);
        let mut tx = pool.begin().await.unwrap();
        let err = escalation::insert_event_tx(&mut tx, &ev)
            .await
            .expect_err(label);
        if !expected.is_empty() {
            assert_err_contains_any(err, expected, label);
        }
    }

    // FK violation on orphan ledger_id + direct SQL NOT NULL / CHECK enforcement.
    let mut tx = pool.begin().await.unwrap();
    assert!(escalation::insert_event_tx(&mut tx, &base_event("evt-orphan", "nonexistent-ledger-id", now)).await.is_err());
    for sql in [
        "INSERT INTO escalation_events (id, escalation_ledger_id, event_kind_raw, created_at) VALUES ('evt-b4', 'ledger-events-001', 'escalation.tier_selected', $1)",
        "INSERT INTO escalation_events (id, escalation_ledger_id, event_kind_raw, redaction_version, created_at) VALUES ('evt-b4b', 'ledger-events-001', 'escalation.tier_selected', 'v99_unreviewed', $1)",
    ] {
        assert!(sqlx::query(sql).bind(now.to_rfc3339()).execute(&pool).await.is_err());
    }
}

#[tokio::test]
async fn p058_execution_metadata_shadow_join_idempotency_and_attempts() {
    let (pool, run_id) = seed_minimal_run().await;
    let now = Utc::now();
    escalation::insert_ledger(&pool, &base_ledger("ledger-meta-001", run_id, "policy-z", "sha256:z", now))
        .await
        .unwrap();

    // Agent execution escalation_* columns roundtrip.
    let stage_id = StageExecutionId::new();
    stages::insert(&pool, &base_stage(stage_id, run_id, now))
        .await
        .unwrap();
    let exec_id = AgentExecutionId::new();
    agent_executions::insert(
        &pool,
        &AgentExecution {
            session_reuse_scope: Some("same_agent_family_within_run".into()),
            session_family_id: Some("code_writer".into()),
            escalation_policy_id: Some("code_writer_default_escalation".into()),
            escalation_policy_hash: Some("sha256:abc123".into()),
            escalation_tier_id: Some("primary_retry".into()),
            escalation_tier_kind_raw: Some("same_backend_retry".into()),
            escalation_trigger_raw: Some("contract_output_failure".into()),
            escalation_digest_version: Some("escalation_blocker_digest_v1".into()),
            escalation_ledger_id: Some("ledger-meta-001".into()),
            ..base_exec(exec_id, Some(stage_id), now)
        },
    )
    .await
    .unwrap();
    let found = agent_executions::find_by_id(&pool, exec_id)
        .await
        .unwrap()
        .expect("agent_execution");
    assert_eq!(
        (
            found.escalation_policy_id.as_deref(),
            found.escalation_policy_hash.as_deref(),
            found.escalation_tier_id.as_deref(),
            found.escalation_tier_kind_raw.as_deref(),
            found.escalation_trigger_raw.as_deref(),
            found.escalation_digest_version.as_deref(),
            found.escalation_ledger_id.as_deref(),
        ),
        (
            Some("code_writer_default_escalation"),
            Some("sha256:abc123"),
            Some("primary_retry"),
            Some("same_backend_retry"),
            Some("contract_output_failure"),
            Some("escalation_blocker_digest_v1"),
            Some("ledger-meta-001"),
        )
    );

    // Metadata insert/read with null shadow cols before runtime_facts row exists.
    let mut tx = pool.begin().await.unwrap();
    escalation::insert_execution_metadata_tx(
        &mut tx,
        &EscalationExecutionMetadata {
            trigger_raw: Some("contract_output_failure".into()),
            digest_version: Some("escalation_blocker_digest_v1".into()),
            ..base_metadata(exec_id, "ledger-meta-001", now)
        },
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    let rows = escalation::find_execution_metadata_by_ledger(&pool, "ledger-meta-001")
        .await
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(
        (
            rows[0].agent_execution_id,
            rows[0].tier_id.as_str(),
            rows[0].tier_attempt_index,
            rows[0].digest_version.as_deref(),
            rows[0].would_select_tier_id.as_deref(),
            rows[0].would_select_trigger_raw.as_deref(),
        ),
        (
            exec_id,
            "primary_retry",
            1,
            Some("escalation_blocker_digest_v1"),
            None,
            None,
        )
    );

    // Phase 1b: LEFT JOIN surfaces shadow values once runtime_facts row exists.
    insert_runtime_facts_row(&pool, exec_id).await;
    update_shadow(&pool, exec_id, Some("frontier_profile"), Some("contract_output_failure"), None)
        .await
        .unwrap();
    let rows = escalation::find_execution_metadata_by_ledger(&pool, "ledger-meta-001")
        .await
        .unwrap();
    assert_eq!(
        (rows[0].would_select_tier_id.as_deref(), rows[0].would_select_trigger_raw.as_deref()),
        (Some("frontier_profile"), Some("contract_output_failure"))
    );

    // Duplicate (ledger_id, tier_id, tier_attempt_index) fails idempotency constraint.
    let dup_exec = AgentExecutionId::new();
    agent_executions::insert(&pool, &base_exec(dup_exec, Some(stage_id), now))
        .await
        .unwrap();
    let mut tx = pool.begin().await.unwrap();
    assert!(escalation::insert_execution_metadata_tx(&mut tx, &base_metadata(dup_exec, "ledger-meta-001", now)).await.is_err());

    // Monotonic next_tier_attempt_index_tx per (ledger_id, tier_id).
    escalation::insert_ledger(&pool, &base_ledger("ledger-retry-idx", run_id, "test_policy", "sha256:aaaa", now))
        .await
        .unwrap();
    for (tier, expected_idx) in [
        ("primary_retry", 0),
        ("primary_retry", 1),
        ("primary_retry", 2),
        ("frontier_profile", 0),
    ] {
        let eid = AgentExecutionId::new();
        agent_executions::insert(&pool, &base_exec(eid, Some(stage_id), now))
            .await
            .unwrap();
        let mut tx = pool.begin().await.unwrap();
        let idx = escalation::next_tier_attempt_index_tx(&mut tx, "ledger-retry-idx", tier)
            .await
            .unwrap();
        assert_eq!(idx, expected_idx);
        escalation::insert_execution_metadata_tx(
            &mut tx,
            &EscalationExecutionMetadata {
                tier_id: tier.into(),
                tier_attempt_index: idx,
                ..base_metadata(eid, "ledger-retry-idx", now)
            },
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
    }
    assert_eq!(escalation::find_execution_metadata_by_ledger(&pool, "ledger-retry-idx").await.unwrap().len(), 4);
}

#[test]
fn p058_vocabularies_roundtrip() {
    use EscalationPauseReason::*;
    let reasons = [
        EscalationPolicyUnknownBackendProfile,
        EscalationPolicyAmbiguousAtCompile,
        EscalationPolicyUnsafeForSideEffectStage,
        EscalationPolicyDisabled,
        EscalationKillSwitchEngaged,
        EscalationChainExhausted,
        CapacityProbeFailed,
        ProviderSessionForceDetached,
        EscalationRecoveryInconsistent,
        EscalationRepeatedDigestNoProgress,
        EscalationDeadlineElapsed,
        HumanTierDeadlineElapsed,
        EscalationPolicyDrift,
    ];
    assert_eq!(reasons.len(), 13);
    for reason in &reasons {
        assert_eq!(reason, &reason.to_string().parse().unwrap());
    }
    for kind in [
        EscalationTierKind::SameBackendRetry,
        EscalationTierKind::BackendProfile,
        EscalationTierKind::LeadMediation,
        EscalationTierKind::Pause,
    ] {
        assert_eq!(kind, kind.to_string().parse().unwrap());
    }
}

#[tokio::test]
async fn p058_shadow_validation_matrix() {
    let (pool, run_id) = seed_minimal_run().await;
    let (_, exec_id) = seed_stage_and_exec(&pool, run_id, "state_3", "Impl", Utc::now()).await;
    insert_runtime_facts_row(&pool, exec_id).await;

    // Missing runtime_facts row fails closed.
    let err = update_shadow(&pool, AgentExecutionId::new(), Some("primary_retry"), Some("contract_output_failure"), None)
        .await
        .unwrap_err();
    assert_err_contains_any(err, &["no agent_execution_runtime_facts"], "missing row");

    // Valid JSON decision + valid column identifiers succeed.
    let valid_json = r#"{"tier_id": "primary_retry", "tier_kind_raw": "same_backend_retry", "policy_id": "code_writer_default", "redaction_version": "redaction_v1"}"#;
    update_shadow(&pool, exec_id, Some("primary_retry"), Some("contract_output_failure"), Some(valid_json))
        .await
        .unwrap();

    let cases: [(&str, Option<&str>, Option<&str>, Option<&str>, &[&str]); 14] = [
        ("malformed json", Some("primary_retry"), Some("contract_output_failure"), Some("{ not valid json ]]]"), &["malformed JSON"]),
        ("unknown key", Some("primary_retry"), Some("contract_output_failure"), Some(r#"{"tier_id": "t1", "secret": "sk-abc"}"#), &["unknown key"]),
        ("json sk tier_id", None, None, Some(r#"{"tier_id": "sk-abcdef1234567890", "policy_id": "p1"}"#), &["credential", "P058-SEC-M1"]),
        ("json bearer trigger", None, None, Some(r#"{"trigger_raw": "Bearer eyJhbGciOiJIUzI1NiJ9", "policy_id": "p1"}"#), &["whitespace", "credential", "P058-SEC-M1"]),
        ("json abs path tier_id", None, None, Some(r#"{"tier_kind_raw": "same_backend_retry", "tier_id": "/Users/user/secret.txt"}"#), &["credential", "path", "P058-SEC-M1"]),
        ("json string attempt idx", None, None, Some(r#"{"chain_attempt_index": "two", "policy_id": "p1"}"#), &["chain_attempt_index", "number"]),
        ("json unknown redaction", None, None, Some(r#"{"redaction_version": "arbitrary_v99", "policy_id": "p1"}"#), &["redaction_version", "allowlist"]),
        ("json prose timestamp", None, None, Some(r#"{"timestamp_utc": "Bearer sk-abc not a timestamp", "policy_id": "p1"}"#), &["timestamp_utc", "ISO 8601", "P058-SEC-M1"]),
        ("col sk tier_id", Some("sk-abcdef1234567890"), None, None, &["credential", "P058-SEC-M1"]),
        ("col abs path trigger", None, Some("/Users/user/tokens.json"), None, &["credential", "path", "P058-SEC-M1"]),
        ("col prose trigger", None, Some("This is a raw agent transcript line with prose"), None, &["whitespace", "identifier", "P058-SEC-M1"]),
        ("col /tmp path", None, Some("/tmp/token"), None, &["credential", "path", "P058-SEC-MEDIUM"]),
        ("col /private/tmp path", None, Some("/private/tmp/key"), None, &["credential", "path", "P058-SEC-MEDIUM"]),
        ("col /opt path", None, Some("/opt/secret"), None, &["credential", "path", "P058-SEC-MEDIUM"]),
    ];
    for (label, tier_id, trigger_raw, decision_json, expected) in cases {
        let err = update_shadow(&pool, exec_id, tier_id, trigger_raw, decision_json)
            .await
            .expect_err(label);
        assert_err_contains_any(err, expected, label);
    }
}

#[test]
fn p058_compile_policy_ambiguity_and_unsafe_bindings() {
    let tier = || vec![retry_tier("retry", Some(2))];
    let mapped = HashMap::from([("code_writer", "claude_builder")]);
    let empty = HashMap::new();
    let p = |id, a, b, s, m, t| base_policy(id, a, b, s, m, t);

    let ambiguity_cases: [(&str, Vec<EscalationPolicyYaml>, &HashMap<&str, &str>, &[&str]); 6] = [
        ("same agent_id", vec![p("policy_a", Some("code_writer"), None, None, 3, tier()), p("policy_b", Some("code_writer"), None, None, 3, tier())], &empty, &["policy_a", "policy_b"]),
        ("distinct agent_id", vec![p("policy_a", Some("code_writer"), None, None, 3, tier()), p("policy_b", Some("reviewer"), None, None, 3, tier())], &empty, &[]),
        ("cross-axis same profile", vec![p("by_agent", Some("code_writer"), None, None, 3, tier()), p("by_profile", None, Some("claude_builder"), None, 3, tier())], &mapped, &["by_agent", "by_profile"]),
        ("cross-axis different profile", vec![p("by_agent", Some("code_writer"), None, None, 3, tier()), p("by_other", None, Some("some_other_profile"), None, 3, tier())], &mapped, &[]),
        ("stage-scoped cross-axis same stage", vec![p("stage_agent_policy", Some("code_writer"), None, Some("state_3"), 3, tier()), p("stage_profile_policy", None, Some("claude_builder"), Some("state_3"), 3, tier())], &mapped, &["stage_agent_policy", "stage_profile_policy"]),
        ("stage-scoped different stages", vec![p("stage_a_agent", Some("code_writer"), None, Some("state_3"), 3, tier()), p("stage_b_profile", None, Some("claude_builder"), Some("state_5"), 3, tier())], &mapped, &[]),
    ];
    for (label, policies, agent_to_profile, expected_ids) in ambiguity_cases {
        let diags = validate_policies_for_ambiguous_bindings(&policies, agent_to_profile);
        if expected_ids.is_empty() {
            assert!(diags.is_empty(), "{label}: {diags:?}");
        } else {
            assert!(
                diags.iter().all(|d| d.pause_reason_code == "escalation_policy_ambiguous_at_compile"),
                "{label}: {diags:?}"
            );
            let ids: Vec<&str> = diags.iter().map(|d| d.policy_id.as_str()).collect();
            for expected in expected_ids {
                assert!(ids.contains(expected), "{label}: missing {expected} in {ids:?}");
            }
        }
    }

    let unsafe_stages = HashSet::from(["state_11_manual_release".to_string()]);
    let unsafe_agents = HashSet::from(["release_agent".to_string()]);
    let unsafe_profiles = HashSet::from(["release_backend_profile".to_string()]);
    let empty_set: HashSet<String> = HashSet::new();
    let unsafe_cases = [
        ("unsafe stage_id", p("unsafe_release_policy", None, None, Some("state_11_manual_release"), 3, tier()), &unsafe_stages, &empty_set, &empty_set, Some(("unsafe_release_policy", ""))),
        ("safe agent", p("safe_impl_policy", Some("code_writer"), None, None, 3, tier()), &unsafe_stages, &unsafe_agents, &empty_set, None),
        ("unsafe agent_id", p("agent_unsafe_policy", Some("release_agent"), None, None, 2, vec![retry_tier("retry", Some(1))]), &empty_set, &unsafe_agents, &empty_set, Some(("agent_unsafe_policy", "release_agent"))),
        ("unsafe backend_profile_id", p("profile_unsafe_policy", None, Some("release_backend_profile"), None, 2, vec![retry_tier("retry", Some(1))]), &empty_set, &empty_set, &unsafe_profiles, Some(("profile_unsafe_policy", "release_backend_profile"))),
    ];
    for (label, policy, stages, agents, profiles, expected) in unsafe_cases {
        let diags = validate_policies_for_unsafe_stage_bindings(&[policy], stages, agents, profiles);
        match expected {
            None => assert!(diags.is_empty(), "{label}: {diags:?}"),
            Some((policy_id, needle)) => {
                assert_eq!(diags[0].pause_reason_code, "escalation_policy_unsafe_for_side_effect_stage", "{label}");
                assert_eq!(diags[0].policy_id, policy_id, "{label}");
                if !needle.is_empty() {
                    assert!(diags[0].detail.contains(needle), "{label}: {}", diags[0].detail);
                }
            }
        }
    }
}

#[test]
fn p058_validate_policy_structure_matrix() {
    let base = base_policy("base_policy", Some("code_writer"), None, None, 3, vec![retry_tier("t1", Some(2))]);
    validate_policy_structure(&base).expect("valid base policy");

    let cases: [(&str, &str, fn(&mut EscalationPolicyYaml)); 8] = [
        ("wrong schema_version", "schema_version", |p| p.schema_version = "wrong_version".into()),
        ("future schema_version", "schema_version", |p| p.schema_version = "escalation_policy_v99_future".into()),
        ("empty tiers", "tiers", |p| p.tiers.clear()),
        ("empty triggers", "triggers", |p| p.triggers.clear()),
        ("empty applies_to", "applies_to", |p| p.applies_to = AppliesToYaml { agent_id: None, backend_profile_id: None, stage_id: None }),
        ("unknown kind", "unknown kind", |p| p.tiers = vec![tier_yaml("bad_tier", "totally_unknown_kind_v99", Some(1))]),
        ("missing backend_profile_id", "backend_profile_id", |p| p.tiers = vec![tier_yaml("bp_tier", "backend_profile", Some(1))]),
        ("missing max_attempts", "max_attempts", |p| p.tiers = vec![tier_yaml("retry_tier", "same_backend_retry", None)]),
    ];
    for (label, needle, mutate) in cases {
        let mut policy = base.clone();
        mutate(&mut policy);
        let err = validate_policy_structure(&policy).expect_err(label);
        assert!(err.to_string().contains(needle), "{label}: {err}");
    }
}

#[path = "../../domain/test-support/records.rs"]
mod test_records;

#[cfg(test)]
mod pg_fixture {
    include!(concat!(env!("CARGO_MANIFEST_DIR"), "/../db/src/test_postgres.rs"));
}
