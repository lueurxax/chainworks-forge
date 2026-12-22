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
use domain::idea::{Idea, IdeaStatus};
use domain::ids::{AgentExecutionId, IdeaId, RunId, StageExecutionId};
use domain::run::{Run, RunStatus};
use domain::stage::{StageExecution, StageStatus};
use workflow::escalation_policy::{
    validate_policies_for_ambiguous_bindings, validate_policies_for_unsafe_stage_bindings,
    validate_policy_structure, AppliesToYaml, EscalationPolicyYaml, EscalationTierYaml,
    EscalationTriggerYaml,
};

async fn insert_minimal_run(pool: &sqlx::PgPool, run_id: RunId) {
    let writer = Arc::new(DbWriter::new(pool.clone()));
    register_shared_writer(pool, writer).await.unwrap();
    let idea_id = IdeaId::new();
    ideas::insert(
        pool,
        &Idea {
            id: idea_id,
            title: "P058 escalation".into(),
            body: "schema test".into(),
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
            workflow_id: "wf".into(),
            workflow_title: "Workflow".into(),
            workspace_root: "/tmp".into(),
            artifact_root: "/tmp".into(),
            started_at: Utc::now(),
            completed_at: None,
            cancellation_requested_at: None,
            cancellation_settled_at: None,
            cancellation_settlement_log: None,
            current_state: Some("implementation".into()),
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
}

async fn seed_minimal_run() -> (sqlx::PgPool, RunId) {
    let pool = crate::pg_fixture::open("").await.unwrap();
    let run_id = RunId::new();
    insert_minimal_run(&pool, run_id).await;
    (pool, run_id)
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
        stage_execution_id: None,
        agent_id: "code_writer".into(),
        policy_id: policy_id.into(),
        policy_hash: policy_hash.into(),
        status_raw: "active".into(),
        current_tier_id: None,
        current_tier_kind_raw: None,
        chain_attempt_index: 0,
        trigger_raw: None,
        pause_reason_raw: None,
        operator_action_hint: None,
        runbook_anchor: None,
        created_at: now,
        updated_at: now,
    }
}

fn base_event(id: &str, ledger_id: &str, now: DateTime<Utc>) -> EscalationEvent {
    EscalationEvent {
        id: id.into(),
        escalation_ledger_id: ledger_id.into(),
        event_kind_raw: "escalation.tier_selected".into(),
        tier_id: None,
        tier_kind_raw: None,
        trigger_raw: None,
        pause_reason_raw: None,
        payload_json: None,
        redaction_version: Some("redaction_v1".into()),
        created_at: now,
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
        trigger_raw: None,
        digest_version: None,
        capacity_probe_counter: 0,
        created_at: now,
        updated_at: now,
        would_select_tier_id: None,
        would_select_trigger_raw: None,
        would_select_decision_json: None,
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
        settlement_kind: None,
        started_at: now,
        completed_at: None,
        owner_agent: None,
        provider: None,
        model: None,
        stage_type: None,
        validation_failure_json: None,
        evidence_packet_json: None,
        recovery_snapshot_json: None,
        retry_reason: None,
    }
}

fn base_exec(
    id: AgentExecutionId,
    stage_execution_id: Option<StageExecutionId>,
    now: DateTime<Utc>,
) -> AgentExecution {
    AgentExecution {
        id,
        stage_execution_id,
        agent_id: "code_writer".into(),
        provider: "claude".into(),
        model: Some("sonnet".into()),
        started_at: now,
        completed_at: None,
        status: AgentStatus::Running,
        owner_execution_lineage_id: None,
        session_lineage_id: None,
        session_generation_id: None,
        rehydrated_from_checkpoint_artifact_id: None,
        invocation_owner_key: Some("owner".into()),
        session_reuse_scope: None,
        session_family_id: None,
        session_reuse_disposition: None,
        session_reset_reason: None,
        backend_profile_id: None,
        requested_mcp_extensions_json: None,
        predicted_mcp_extensions_json: None,
        predicted_mcp_runtime_ids_json: None,
        actual_mcp_extensions_json: None,
        actual_mcp_runtime_ids_json: None,
        denied_mcp_extensions_json: None,
        mcp_blocking_issues_json: None,
        actual_mcp_observation_json: None,
        actual_xcode_runtime_observation_json: None,
        mcp_session_startup_latency_ms: None,
        owner_kind: None,
        owner_id: None,
        lead_mediation_record_id: None,
        origin_stage_execution_id: None,
        total_cost_cents: None,
        input_tokens: None,
        output_tokens: None,
        cached_input_tokens: None,
        transcript_artifact_id: None,
        actual_toolchain_mapping_diagnostics_json: None,
        escalation_policy_id: None,
        escalation_policy_hash: None,
        escalation_tier_id: None,
        escalation_tier_kind_raw: None,
        escalation_trigger_raw: None,
        escalation_digest_version: None,
        escalation_ledger_id: None,
    }
}

async fn seed_stage_and_exec(
    pool: &sqlx::PgPool,
    run_id: RunId,
    stage_name: &str,
    label: &str,
    now: DateTime<Utc>,
) -> (StageExecutionId, AgentExecutionId) {
    let stage_id = StageExecutionId::new();
    let exec_id = AgentExecutionId::new();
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

fn retry_tier(tier_id: &str, max_attempts: Option<u32>) -> EscalationTierYaml {
    EscalationTierYaml {
        tier_id: tier_id.into(),
        kind: "same_backend_retry".into(),
        backend_profile_id: None,
        max_attempts,
    }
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

    // Paused chain + pause_reason roundtrip.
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
    escalation::insert_ledger(&pool, &paused).await.unwrap();
    let row = escalation::find_ledger_by_id(&pool, "ledger-paused-001")
        .await
        .unwrap()
        .expect("paused ledger");
    assert_eq!(row.status_raw, "exhausted");
    assert_eq!(row.pause_reason_raw.as_deref(), Some(pause_reason.as_str()));
    assert_eq!(row.chain_attempt_index, 6);
    assert_eq!(
        row.trigger_raw.as_deref(),
        Some("repeated_same_blocker_digest")
    );

    // Unknown future raw values roundtrip unchanged.
    let future = EscalationLedger {
        stage_id: "state_x".into(),
        agent_id: "future_agent_v99".into(),
        status_raw: "future_unknown_status".into(),
        current_tier_id: Some("future_tier".into()),
        current_tier_kind_raw: Some("future_tier_kind_v99".into()),
        chain_attempt_index: 99,
        trigger_raw: Some("future_unknown_trigger_v99".into()),
        pause_reason_raw: Some("future_unknown_pause_reason".into()),
        ..base_ledger(
            "ledger-future-001",
            run_id,
            "policy-future",
            "sha256:future",
            now,
        )
    };
    escalation::insert_ledger(&pool, &future).await.unwrap();
    let row = escalation::find_ledger_by_id(&pool, "ledger-future-001")
        .await
        .unwrap()
        .expect("future ledger");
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

    // SEC-004: update_ledger_tx enforces byte caps on status_raw and operator_action_hint.
    let mut bad_status = ledger.clone();
    bad_status.status_raw = "x".repeat(300);
    let mut bad_hint = paused.clone();
    bad_hint.operator_action_hint = Some("x".repeat(1100));
    for (label, candidate, field) in [
        ("oversized status_raw", bad_status, "status_raw"),
        (
            "oversized operator_action_hint",
            bad_hint,
            "operator_action_hint",
        ),
    ] {
        let mut tx = pool.begin().await.unwrap();
        let err = escalation::update_ledger_tx(&mut tx, &candidate)
            .await
            .expect_err(label);
        let msg = err.to_string();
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
        escalation::insert_ledger(
            &pool,
            &base_ledger(id, run_id, policy_id, "sha256:hash", now),
        )
        .await
        .expect("distinct policy_id must own separate chain");
    }

    // insert_or_ignore_ledger idempotency on matching hash + durable pause on drift.
    let idem = EscalationLedger {
        stage_id: "idempotent_stage".into(),
        stage_execution_id: Some("stage-exec-matching".into()),
        current_tier_id: Some("tier_a".into()),
        current_tier_kind_raw: Some("same_backend_retry".into()),
        ..base_ledger(
            "idempotent-ledger-001",
            run_id,
            "idempotent_policy",
            "sha256:cccccccccccccccc",
            now,
        )
    };
    let id1 = escalation::insert_or_ignore_ledger(&pool, &idem).await.unwrap();
    let id2 = escalation::insert_or_ignore_ledger(
        &pool,
        &EscalationLedger {
            id: "idempotent-ledger-002".into(),
            ..idem.clone()
        },
    )
    .await
    .unwrap();
    assert_eq!(id1, "idempotent-ledger-001");
    assert_eq!(id2, id1);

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
    assert_eq!(
        escalation::insert_or_ignore_ledger(&pool, &drift_orig)
            .await
            .unwrap(),
        drift_orig.id
    );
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
    assert_eq!(status, "paused");
    assert_eq!(pause_reason.as_deref(), Some("escalation_policy_drift"));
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

    // Valid event increments both counters.
    let before_exhausted =
        db::metrics::get_counter("chain_exhausted_total_by_terminal_tier_kind:same_backend_retry");
    let before_repeated = db::metrics::get_counter("escalation_repeated_digest_no_progress_total");
    let mut tx = pool.begin().await.unwrap();
    escalation::insert_event_tx(
        &mut tx,
        &EscalationEvent {
            event_kind_raw: "escalation.chain_exhausted".into(),
            tier_id: Some("primary_retry".into()),
            tier_kind_raw: Some("same_backend_retry".into()),
            trigger_raw: Some("contract_output_failure".into()),
            pause_reason_raw: Some("escalation_repeated_digest_no_progress".into()),
            ..base_event("event-001", "ledger-events-001", now)
        },
    )
    .await
    .unwrap();
    // Valid JSON payload + valid sha256 ref must succeed.
    escalation::insert_event_tx(
        &mut tx,
        &EscalationEvent {
            event_kind_raw: "escalation.tier_advanced".into(),
            tier_id: Some("frontier_profile".into()),
            tier_kind_raw: Some("backend_profile".into()),
            trigger_raw: Some("contract_output_failure".into()),
            payload_json: Some(r#"{"tier_id":"primary_retry","event_kind_raw":"escalation.tier_advanced","trigger_raw":"contract_output_failure"}"#.into()),
            ..base_event("event-good-json", "ledger-events-001", now)
        },
    )
    .await
    .unwrap();
    let valid_sha = "sha256:a3f1b2c4d5e6f7890123456789abcdef0123456789abcdef0123456789abcdef";
    escalation::insert_event_tx(
        &mut tx,
        &EscalationEvent {
            payload_json: Some(format!(r#"{{"redacted_evidence_ref":"{valid_sha}"}}"#)),
            ..base_event("event-sec003-good", "ledger-events-001", now)
        },
    )
    .await
    .unwrap();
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
    assert_eq!(events[0].event_kind_raw, "escalation.chain_exhausted");
    assert_eq!(events[0].redaction_version.as_deref(), Some("redaction_v1"));

    // Rejections matrix: malformed JSON, redaction_version rules, byte caps, SEC-003 bypasses.
    let cases: [(&str, EscalationEvent, &[&str]); 8] = [
        (
            "malformed payload_json",
            EscalationEvent {
                payload_json: Some("{ not valid json ]]]".into()),
                redaction_version: None,
                ..base_event("evt-bad-json", "ledger-events-001", now)
            },
            &["payload_json"],
        ),
        (
            "missing redaction_version",
            EscalationEvent {
                payload_json: Some(r#"{"tier_id":"primary_retry"}"#.into()),
                redaction_version: None,
                ..base_event("evt-no-redact", "ledger-events-001", now)
            },
            &["redaction_version"],
        ),
        (
            "unknown redaction_version",
            EscalationEvent {
                redaction_version: Some("arbitrary_unknown_stamp".into()),
                ..base_event("evt-bad-redact", "ledger-events-001", now)
            },
            &["redaction_version", "allowlist"],
        ),
        (
            "oversized event_kind_raw",
            EscalationEvent {
                event_kind_raw: "x".repeat(300),
                ..base_event("evt-cap-kind", "ledger-events-001", now)
            },
            &["event_kind_raw"],
        ),
        (
            "oversized trigger_raw",
            EscalationEvent {
                trigger_raw: Some("t".repeat(300)),
                ..base_event("evt-cap-trigger", "ledger-events-001", now)
            },
            &["trigger_raw"],
        ),
        (
            "sec003 credential bypass",
            EscalationEvent {
                payload_json: Some(
                    r#"{"redacted_evidence_ref":"sha256:sk-abcdefghijklmnopqrstuvwxyz01234"}"#
                        .into(),
                ),
                ..base_event("evt-sec003-cred", "ledger-events-001", now)
            },
            &[],
        ),
        (
            "sec003 url bypass",
            EscalationEvent {
                payload_json: Some(
                    r#"{"redacted_evidence_ref":"sha256:https://evil.example.com/path"}"#.into(),
                ),
                ..base_event("evt-sec003-url", "ledger-events-001", now)
            },
            &[],
        ),
        (
            "sec003 abs path bypass",
            EscalationEvent {
                payload_json: Some(
                    r#"{"redacted_evidence_ref":"sha256:/Users/attacker/secret.txt"}"#.into(),
                ),
                ..base_event("evt-sec003-path", "ledger-events-001", now)
            },
            &[],
        ),
    ];
    for (label, bad_event, expected) in cases {
        let mut tx = pool.begin().await.unwrap();
        let err = escalation::insert_event_tx(&mut tx, &bad_event)
            .await
            .expect_err(label);
        if !expected.is_empty() {
            assert_err_contains_any(err, expected, label);
        }
    }

    // FK violation on orphan ledger_id + direct SQL NOT NULL / CHECK enforcement.
    let mut tx = pool.begin().await.unwrap();
    assert!(escalation::insert_event_tx(
        &mut tx,
        &base_event("evt-orphan", "nonexistent-ledger-id", now),
    )
    .await
    .is_err());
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
    escalation::insert_ledger(
        &pool,
        &base_ledger("ledger-meta-001", run_id, "policy-z", "sha256:z", now),
    )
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
        found.escalation_policy_id.as_deref(),
        Some("code_writer_default_escalation")
    );
    assert_eq!(found.escalation_policy_hash.as_deref(), Some("sha256:abc123"));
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
        Some("ledger-meta-001")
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
    assert_eq!(rows[0].agent_execution_id, exec_id);
    assert_eq!(rows[0].tier_id, "primary_retry");
    assert_eq!(rows[0].tier_attempt_index, 1);
    assert_eq!(
        rows[0].digest_version.as_deref(),
        Some("escalation_blocker_digest_v1")
    );
    assert!(rows[0].would_select_tier_id.is_none());
    assert!(rows[0].would_select_trigger_raw.is_none());

    // Phase 1b: LEFT JOIN surfaces shadow values once runtime_facts row exists.
    insert_runtime_facts_row(&pool, exec_id).await;
    update_shadow(
        &pool,
        exec_id,
        Some("frontier_profile"),
        Some("contract_output_failure"),
        None,
    )
    .await
    .unwrap();
    let rows = escalation::find_execution_metadata_by_ledger(&pool, "ledger-meta-001")
        .await
        .unwrap();
    assert_eq!(
        rows[0].would_select_tier_id.as_deref(),
        Some("frontier_profile")
    );
    assert_eq!(
        rows[0].would_select_trigger_raw.as_deref(),
        Some("contract_output_failure")
    );

    // Duplicate (ledger_id, tier_id, tier_attempt_index) fails idempotency constraint.
    let dup_exec = AgentExecutionId::new();
    agent_executions::insert(&pool, &base_exec(dup_exec, Some(stage_id), now))
        .await
        .unwrap();
    let mut tx = pool.begin().await.unwrap();
    assert!(escalation::insert_execution_metadata_tx(
        &mut tx,
        &base_metadata(dup_exec, "ledger-meta-001", now),
    )
    .await
    .is_err());

    // Monotonic next_tier_attempt_index_tx per (ledger_id, tier_id).
    escalation::insert_ledger(
        &pool,
        &base_ledger("ledger-retry-idx", run_id, "test_policy", "sha256:aaaa", now),
    )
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
    assert_eq!(
        escalation::find_execution_metadata_by_ledger(&pool, "ledger-retry-idx")
            .await
            .unwrap()
            .len(),
        4
    );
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
    let err = update_shadow(
        &pool,
        AgentExecutionId::new(),
        Some("primary_retry"),
        Some("contract_output_failure"),
        None,
    )
    .await
    .unwrap_err();
    assert_err_contains_any(err, &["no agent_execution_runtime_facts"], "missing row");

    // Valid JSON decision + valid column identifiers succeed.
    let valid_json = r#"{"tier_id": "primary_retry", "tier_kind_raw": "same_backend_retry", "policy_id": "code_writer_default", "redaction_version": "redaction_v1"}"#;
    update_shadow(
        &pool,
        exec_id,
        Some("primary_retry"),
        Some("contract_output_failure"),
        Some(valid_json),
    )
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

    let ambiguity_cases: [(&str, Vec<EscalationPolicyYaml>, &HashMap<&str, &str>, &[&str]); 6] = [
        (
            "same agent_id",
            vec![
                base_policy("policy_a", Some("code_writer"), None, None, 3, tier()),
                base_policy("policy_b", Some("code_writer"), None, None, 3, tier()),
            ],
            &empty,
            &["policy_a", "policy_b"],
        ),
        (
            "distinct agent_id",
            vec![
                base_policy("policy_a", Some("code_writer"), None, None, 3, tier()),
                base_policy("policy_b", Some("reviewer"), None, None, 3, tier()),
            ],
            &empty,
            &[],
        ),
        (
            "cross-axis same profile",
            vec![
                base_policy("by_agent", Some("code_writer"), None, None, 3, tier()),
                base_policy("by_profile", None, Some("claude_builder"), None, 3, tier()),
            ],
            &mapped,
            &["by_agent", "by_profile"],
        ),
        (
            "cross-axis different profile",
            vec![
                base_policy("by_agent", Some("code_writer"), None, None, 3, tier()),
                base_policy("by_other", None, Some("some_other_profile"), None, 3, tier()),
            ],
            &mapped,
            &[],
        ),
        (
            "stage-scoped cross-axis same stage",
            vec![
                base_policy("stage_agent_policy", Some("code_writer"), None, Some("state_3"), 3, tier()),
                base_policy("stage_profile_policy", None, Some("claude_builder"), Some("state_3"), 3, tier()),
            ],
            &mapped,
            &["stage_agent_policy", "stage_profile_policy"],
        ),
        (
            "stage-scoped different stages",
            vec![
                base_policy("stage_a_agent", Some("code_writer"), None, Some("state_3"), 3, tier()),
                base_policy("stage_b_profile", None, Some("claude_builder"), Some("state_5"), 3, tier()),
            ],
            &mapped,
            &[],
        ),
    ];
    for (label, policies, agent_to_profile, expected_ids) in ambiguity_cases {
        let diags = validate_policies_for_ambiguous_bindings(&policies, agent_to_profile);
        if expected_ids.is_empty() {
            assert!(diags.is_empty(), "{label}: {diags:?}");
        } else {
            assert!(
                diags
                    .iter()
                    .all(|d| d.pause_reason_code == "escalation_policy_ambiguous_at_compile"),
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
        (
            "unsafe stage_id",
            base_policy("unsafe_release_policy", None, None, Some("state_11_manual_release"), 3, tier()),
            &unsafe_stages,
            &empty_set,
            &empty_set,
            Some(("unsafe_release_policy", "")),
        ),
        (
            "safe agent",
            base_policy("safe_impl_policy", Some("code_writer"), None, None, 3, tier()),
            &unsafe_stages,
            &unsafe_agents,
            &empty_set,
            None,
        ),
        (
            "unsafe agent_id",
            base_policy("agent_unsafe_policy", Some("release_agent"), None, None, 2, vec![retry_tier("retry", Some(1))]),
            &empty_set,
            &unsafe_agents,
            &empty_set,
            Some(("agent_unsafe_policy", "release_agent")),
        ),
        (
            "unsafe backend_profile_id",
            base_policy("profile_unsafe_policy", None, Some("release_backend_profile"), None, 2, vec![retry_tier("retry", Some(1))]),
            &empty_set,
            &empty_set,
            &unsafe_profiles,
            Some(("profile_unsafe_policy", "release_backend_profile")),
        ),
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
    let base = base_policy(
        "base_policy",
        Some("code_writer"),
        None,
        None,
        3,
        vec![retry_tier("t1", Some(2))],
    );
    validate_policy_structure(&base).expect("valid base policy");

    let mut wrong_ver = base.clone();
    wrong_ver.schema_version = "wrong_version".into();
    let mut future_ver = base.clone();
    future_ver.schema_version = "escalation_policy_v99_future".into();
    let mut empty_tiers = base.clone();
    empty_tiers.tiers = vec![];
    let mut empty_triggers = base.clone();
    empty_triggers.triggers = vec![];
    let mut empty_applies = base.clone();
    empty_applies.applies_to = AppliesToYaml {
        agent_id: None,
        backend_profile_id: None,
        stage_id: None,
    };
    let mut unknown_kind = base.clone();
    unknown_kind.tiers = vec![EscalationTierYaml {
        tier_id: "bad_tier".into(),
        kind: "totally_unknown_kind_v99".into(),
        backend_profile_id: None,
        max_attempts: Some(1),
    }];
    let mut missing_profile = base.clone();
    missing_profile.tiers = vec![EscalationTierYaml {
        tier_id: "bp_tier".into(),
        kind: "backend_profile".into(),
        backend_profile_id: None,
        max_attempts: Some(1),
    }];
    let mut missing_attempts = base.clone();
    missing_attempts.tiers = vec![EscalationTierYaml {
        tier_id: "retry_tier".into(),
        kind: "same_backend_retry".into(),
        backend_profile_id: None,
        max_attempts: None,
    }];

    for (label, policy, needle) in [
        ("wrong schema_version", wrong_ver, "schema_version"),
        ("future schema_version", future_ver, "schema_version"),
        ("empty tiers", empty_tiers, "tiers"),
        ("empty triggers", empty_triggers, "triggers"),
        ("empty applies_to", empty_applies, "applies_to"),
        ("unknown kind", unknown_kind, "unknown kind"),
        ("missing backend_profile_id", missing_profile, "backend_profile_id"),
        ("missing max_attempts", missing_attempts, "max_attempts"),
    ] {
        let err = validate_policy_structure(&policy).expect_err(label);
        assert!(err.to_string().contains(needle), "{label}: {err}");
    }
}

#[cfg(test)]
mod pg_fixture {
    include!(concat!(env!("CARGO_MANIFEST_DIR"), "/../db/src/test_postgres.rs"));
}
