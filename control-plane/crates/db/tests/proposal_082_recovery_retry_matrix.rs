//! P082: DB-layer recovery/retry state-machine matrix proof.
//!
//! Durable storage, restart replay and fail-closed readback are proved here.
//! Pure wire/schema contracts belong to domain/tests/proposal_082_recovery_retry_matrix.rs.

use chrono::{DateTime, Duration, Utc};
use db::repos::{command_journal, side_effects, startup_repairs, work_items};
use domain::ids::RunId;
use domain::recovery_matrix;
use serde_json::{json, Value};

#[path = "fixtures/p082_recovery.rs"]
mod fixtures;
use fixtures::*;

fn str_field<'a>(row: &'a Value, key: &str) -> Option<&'a str> {
    row.get(key).and_then(Value::as_str)
}

fn ptr_str<'a>(row: &'a Value, ptr: &str) -> Option<&'a str> {
    row.pointer(ptr).and_then(Value::as_str)
}

fn ptr_bool(row: &Value, ptr: &str) -> Option<bool> {
    row.pointer(ptr).and_then(Value::as_bool)
}

fn ptr_i64(row: &Value, ptr: &str) -> Option<i64> {
    row.pointer(ptr).and_then(Value::as_i64)
}

fn is_non_null_field(row: &Value, key: &str) -> bool {
    row.get(key).is_some_and(|v| !v.is_null())
}

fn repair_key(journal_id: &str, work_item_id: &str) -> String {
    format!("p082-requeue:{journal_id}:{work_item_id}:1")
}

async fn query_opt_str(pool: &sqlx::PgPool, sql: &'static str, bind: &str) -> Option<String> {
    sqlx::query_scalar(sql)
        .bind(bind)
        .fetch_optional(pool)
        .await
        .expect("query optional string")
}

async fn query_count(pool: &sqlx::PgPool, sql: &'static str, bind: &str) -> i64 {
    sqlx::query_scalar(sql)
        .bind(bind)
        .fetch_one(pool)
        .await
        .expect("query count")
}

async fn repair_notes_opt(pool: &sqlx::PgPool, repair_id: &str) -> Option<String> {
    query_opt_str(pool, "SELECT notes FROM startup_repairs WHERE id = $1", repair_id).await
}

async fn repair_notes_json(pool: &sqlx::PgPool, repair_id: &str) -> Value {
    let raw = repair_notes_opt(pool, repair_id)
        .await
        .expect("startup_repairs.notes must be non-null");
    serde_json::from_str(&raw).expect("startup_repairs.notes must be valid JSON")
}

async fn work_payload_json(pool: &sqlx::PgPool, work_item_id: &str) -> Value {
    let raw = work_payload(pool, work_item_id)
        .await
        .expect("fetch work item payload");
    serde_json::from_str(&raw).expect("work_items.payload_json must be valid JSON")
}

async fn fail_cmd(pool: &sqlx::PgPool, journal_id: &str, now: DateTime<Utc>, err: &str) {
    command_journal::fail_entry(pool, journal_id, now, err)
        .await
        .expect("fail command journal entry");
}

#[allow(clippy::too_many_arguments)]
async fn record_cmd_raw(
    pool: &sqlx::PgPool,
    id: &str,
    command: &str,
    payload: &str,
    run_id: &str,
    now: DateTime<Utc>,
    principal: Option<&str>,
    tool: &str,
) {
    command_journal::record(
        pool,
        id,
        command,
        payload,
        Some(run_id),
        now,
        Some("mcp"),
        principal,
        Some("operator"),
        Some(tool),
        None,
        None,
        None,
        None,
    )
    .await
    .expect("record command journal");
}

async fn insert_agent_exec(
    pool: &sqlx::PgPool,
    id: &str,
    agent_id: &str,
    started_at: &str,
) {
    sqlx::query(
        r#"INSERT INTO agent_executions
           (id, agent_id, provider, status, started_at,
            session_generation_id, session_lineage_id,
            owner_kind, owner_id)
           VALUES ($1, $2, 'claude', 'running', $3,
                   NULL, NULL, 'lead_conflict_mediation', $1)"#,
    )
    .bind(id)
    .bind(agent_id)
    .bind(started_at)
    .execute(pool)
    .await
    .expect("insert pre-session agent execution");
}

async fn insert_pending_invoke(
    pool: &sqlx::PgPool,
    id: &str,
    run_id: &str,
    payload: &str,
    created_at: &str,
    scheduled_at: &str,
) {
    sqlx::query(
        r#"INSERT INTO work_items
           (id, kind, payload_json, status, run_id, stage_id, created_at, scheduled_at, started_at, attempt_count)
           VALUES ($1, 'invoke_agent', $2, 'pending', $3, 'implement', $4, $5, NULL, 2)"#,
    )
    .bind(id)
    .bind(payload)
    .bind(run_id)
    .bind(created_at)
    .bind(scheduled_at)
    .execute(pool)
    .await
    .expect("insert pending work item");
}

async fn insert_running_stage_work(
    pool: &sqlx::PgPool,
    id: &str,
    run_id: &str,
    stage_id: &str,
    status: &str,
    payload: &str,
    ts: &str,
) {
    let sql = if status == "pending" {
        r#"INSERT INTO work_items
           (id, kind, payload_json, status, run_id, stage_id, created_at, scheduled_at,
            attempt_count, last_error)
           VALUES ($1, 'invoke_agent', $2, 'pending', $3, $4, $5, $5, 1, NULL)"#
    } else {
        r#"INSERT INTO work_items
           (id, kind, payload_json, status, run_id, stage_id, created_at, scheduled_at, started_at,
            attempt_count, last_error)
           VALUES ($1, 'invoke_agent', $2, 'running', $3, $4, $5, $5, $5, 1, NULL)"#
    };
    sqlx::query(sql)
        .bind(id)
        .bind(payload)
        .bind(run_id)
        .bind(stage_id)
        .bind(ts)
        .execute(pool)
        .await
        .expect("insert stage work item");
}

async fn insert_prepared_side_effect(
    pool: &sqlx::PgPool,
    effect_id: &str,
    run_id: &str,
    idem_key: &str,
    fp: &str,
    ts: &str,
) {
    let stage_execution_id = uuid::Uuid::new_v4().to_string();
    sqlx::query(
        r#"INSERT INTO side_effects
           (id, run_id, stage_execution_id, effect_kind, target_key,
            idempotency_key, idempotency_key_version, request_fingerprint,
            request_fingerprint_version, status, external_write_attempted,
            attempt_budget_remaining, created_at, updated_at)
           VALUES ($1, $2, $3, 'git_commit', 'main',
                   $4, 1, $5, 1, 'prepared', 0, 3, $6, $6)"#,
    )
    .bind(effect_id)
    .bind(run_id)
    .bind(&stage_execution_id)
    .bind(idem_key)
    .bind(fp)
    .bind(ts)
    .execute(pool)
    .await
    .expect("insert prepared side effect");
}

async fn insert_stage_rb(case: &RecoveryRun, stage_exec_id: &str, status: &str, readback: Value) {
    let snapshot = json!({ "p082_recovery_matrix_readback": readback });
    case.insert_stage_snapshot(stage_exec_id, status, snapshot.to_string())
        .await
        .expect("insert stage_execution with recovery_snapshot_json");
}

async fn seed_journal_and_invoke(
    case: &RecoveryRun,
    prefix: &str,
    origin: RecoveryJournalOrigin,
    stage: Option<&str>,
    payload: Value,
    row: RunningInvokeRow,
) -> (String, String, String) {
    let run_id_str = case.id.to_string();
    let journal_id = format!("cj-{prefix}-{run_id_str}");
    let work_item_id = format!("wi-{prefix}-{run_id_str}");
    let repair_id = repair_key(&journal_id, &work_item_id);
    case.journal_command(&journal_id, origin, stage)
        .await
        .expect("record command journal entry");
    insert_running_invoke(
        &case.pool,
        &work_item_id,
        &run_id_str,
        payload.to_string(),
        &case.now.to_rfc3339(),
        row,
    )
    .await
    .expect("insert running work item");
    (journal_id, work_item_id, repair_id)
}

async fn setup_tampered_run_owner(
    now: DateTime<Utc>,
    journal_prefix: &str,
) -> (sqlx::PgPool, RunId, String, RunId, String, String, String) {
    let pool = setup_db().await;
    let owner_run_id = RunId::new();
    let owner_str = owner_run_id.to_string();
    let payload_run_id = RunId::new();
    let payload_str = payload_run_id.to_string();
    let owner_journal_id = format!("{journal_prefix}-owner-{owner_str}");
    let payload_journal_id = format!("{journal_prefix}-payload-{payload_str}");
    insert_test_run(&pool, &owner_str, &now.to_rfc3339()).await;
    insert_test_run(&pool, &payload_str, &now.to_rfc3339()).await;
    for (jid, rid) in [
        (&owner_journal_id, &owner_str),
        (&payload_journal_id, &payload_str),
    ] {
        record_recovery_journal(
            &pool,
            jid,
            rid,
            now,
            &json!({ "run_id": rid }).to_string(),
            RecoveryJournalOrigin::EngineInvoke,
        )
        .await
        .expect("record command journal");
    }
    (
        pool,
        owner_run_id,
        owner_str,
        payload_run_id,
        payload_str,
        owner_journal_id,
        payload_journal_id,
    )
}

fn late_output_settlement(
    prefix: &str,
    gen_from: &str,
    gen_to: &str,
    claim_state: &str,
    cancelled: bool,
) -> Value {
    recovery_matrix::build_late_output_settlement(
        &format!("ae-{prefix}-test"),
        &format!("wi-{prefix}-test"),
        gen_from,
        gen_to,
        claim_state,
        "ignored",
        1,
        "completed",
        cancelled,
    )
}

fn r03_readback(stage_exec_id: &str, ts: &str, with_settlement: bool) -> Value {
    let rb = late_output_readback(stage_exec_id, ts);
    if with_settlement {
        let s = late_output_settlement("r03", "sg-gen1", "sg-gen2", "superseded", false);
        recovery_matrix::set_readback_late_output_settlement(rb, s)
    } else {
        rb
    }
}

fn assert_xcode_msg(row: &Value, context: &str) {
    let msg = str_field(row, "recovery_operator_message")
        .unwrap_or_else(|| panic!("{context}: must include Xcode operator message"));
    assert!(msg.contains("Xcode startup grace"), "{context}: {msg}");
    assert!(
        msg.contains("cutoff:") || msg.contains("cutoff_at") || msg.contains("(cutoff"),
        "{context}: missing cutoff timestamp: {msg}"
    );
    assert!(
        msg.contains("Next check") || msg.contains("next check") || msg.contains("backoff"),
        "{context}: missing next check/backoff state: {msg}"
    );
}

fn assert_tamper_fallback_shape(row: &Value, required_subcontract: Option<&str>, ctx: &str) {
    assert_text_fields!(row, "recovery_projection_integrity" => "tamper_detected");
    assert!(
        recovery_matrix::validate_readback_v1_shape(row),
        "{ctx}: fallback must validate against readback_v1 shape: {row}"
    );
    if let Some(field) = required_subcontract {
        assert!(
            is_non_null_field(row, field),
            "{ctx}: tamper fallback must include {field}"
        );
    }
}

async fn run_stale_session_requeue(pool: &sqlx::PgPool, now: DateTime<Utc>, reason: &str) -> u64 {
    work_items::requeue_stale_starting_invoke_agent_sessions(
        pool,
        now,
        now - Duration::minutes(3),
        now - Duration::minutes(12),
        reason,
    )
    .await
    .expect("stale startup repair must succeed")
}

async fn run_pre_session_requeue(pool: &sqlx::PgPool, now: DateTime<Utc>, reason: &str) -> u64 {
    work_items::requeue_stale_pre_session_invoke_agents(
        pool,
        now,
        now - Duration::minutes(3),
        now - Duration::minutes(12),
        reason,
    )
    .await
    .expect("pre-session repair must succeed")
}

async fn assert_readbacks_idempotent(case: &RecoveryRun, scenario: &str, reason: &str) {
    let first = case
        .readbacks_expecting("readbacks_for_run (first read)")
        .await;
    assert!(!first.is_empty(), "expected non-empty readbacks for {scenario}");
    let row = find_scenario(&first, scenario)
        .unwrap_or_else(|| panic!("expected {scenario} readback"));
    assert_text_fields!(row, "recovery_reason_code" => reason);
    let second = case
        .readbacks_expecting("readbacks_for_run (second read)")
        .await;
    assert_eq!(first.len(), second.len(), "readbacks_for_run must be idempotent");
}

// ── P082-R02 / legacy command_journal envelopes ──────────────────────────────

#[tokio::test]
async fn p082_r02_rejected_command_writes_typed_envelope_to_error_column() {
    let pool = setup_db().await;
    let now = Utc::now();
    let journal_id = "p082-r02-journal-1";
    let payload_in = r#"{"run_id":"run-1","stage_id":"implement"}"#;

    record_recovery_journal(&pool, journal_id, "run-1", now, payload_in, RecoveryJournalOrigin::McpRetry)
        .await
        .expect("record command journal entry");

    let readback = recovery_matrix::build_readback_v1(
        "P082-R02",
        "rejected",
        "no_mutation",
        recovery_matrix::REASON_INVALID_STAGE_FOR_RETRY,
        "Stage is not in a retryable status. No mutation was performed.",
        "command_journal",
        "command_journal, stages",
        journal_id,
        Some("command_journal.error.p082_recovery_matrix_readback"),
        "valid",
        &now.to_rfc3339(),
    );
    let envelope = recovery_matrix::build_rejected_command_error_envelope(
        recovery_matrix::REASON_INVALID_STAGE_FOR_RETRY,
        "RetryStage",
        "Stage is not in a retryable status.",
        readback,
    );
    fail_cmd(&pool, journal_id, now, &envelope).await;

    let error_str = query_opt_str(&pool, "SELECT error FROM command_journal WHERE id = $1", journal_id)
        .await
        .expect("error column must be set");
    let v = recovery_matrix::parse_command_journal_error_envelope(&error_str)
        .expect("P082-R02: command_journal.error must parse as p082_rejected_command_error_v1");
    assert_text_fields!(
        v,
        "reason_code" => recovery_matrix::REASON_INVALID_STAGE_FOR_RETRY,
        "schema_version" => recovery_matrix::SCHEMA_REJECTED_COMMAND_ERROR_V1,
    );

    let payload = query_opt_str(&pool, "SELECT payload_json FROM command_journal WHERE id = $1", journal_id).await;
    assert_eq!(payload.as_deref(), Some(payload_in), "payload_json must not be mutated");
}

#[tokio::test]
async fn p082_legacy_plain_text_command_journal_error_is_safe() {
    let pool = setup_db().await;
    let now = Utc::now();
    let journal_id = "p082-legacy-journal-1";
    record_recovery_journal(
        &pool,
        journal_id,
        "run-2",
        now,
        r#"{"run_id":"run-2"}"#,
        RecoveryJournalOrigin::LegacyRetry,
    )
    .await
    .expect("record command journal entry");
    fail_cmd(&pool, journal_id, now, "Stage is not retryable: status=completed").await;

    let error_str = query_opt_str(&pool, "SELECT error FROM command_journal WHERE id = $1", journal_id)
        .await
        .expect("error column must be set");
    assert!(
        recovery_matrix::parse_command_journal_error_envelope(&error_str).is_none(),
        "legacy plain-text error must return None"
    );
}

#[tokio::test]
async fn p082_generic_failed_command_journal_error_does_not_create_r02_readback() {
    let case = RecoveryRun::persisted().await;
    let run_id_str = case.id.to_string();
    let journal_id = format!("generic-failed-command-{run_id_str}");
    record_cmd_raw(
        &case.pool,
        &journal_id,
        "RunsGet",
        &format!(r#"{{"run_id":"{run_id_str}"}}"#),
        &run_id_str,
        case.now,
        Some("operator-1"),
        "runs.get",
    )
    .await;
    fail_cmd(&case.pool, &journal_id, case.now, "generic readback failure unrelated to retry recovery").await;
    assert!(
        case.readbacks_expecting("ignore generic failed commands").await.is_empty(),
        "generic command_journal failures must not be over-classified as P082-R02"
    );
}

// ── P082-R01: startup_repairs idempotency & notes ────────────────────────────

#[tokio::test]
async fn p082_r01_startup_repair_record_is_idempotent() {
    let pool = setup_db().await;
    let now = Utc::now();
    let repair_id = "p082-requeue:journal-001:work-001:1";
    startup_repairs::record(
        &pool,
        repair_id,
        "run-p082-r01",
        "requeue_once",
        now,
        Some(r#"{"requeue_generation":1,"max_requeue_generation":1}"#),
    )
    .await
    .expect("record startup repair");
    assert!(
        startup_repairs::record(&pool, repair_id, "run-p082-r01", "requeue_once", now, None)
            .await
            .is_err(),
        "duplicate startup_repairs idempotency key must be rejected"
    );
}

#[tokio::test]
async fn p082_startup_repairs_notes_stores_readback_json() {
    let pool = setup_db().await;
    let now = Utc::now();
    let repair_id = "p082-requeue:cj-notes-test:wi-notes-test:1";
    let readback = startup_repair_notes(
        repair_id,
        &now.to_rfc3339(),
        "Startup requeue scheduled; startup_repairs row created with requeue_generation=1.",
    );
    let notes = json!({
        "requeue_generation": 1,
        "max_requeue_generation": 1,
        "p082_recovery_matrix_readback": readback,
    })
    .to_string();
    startup_repairs::record(&pool, repair_id, "run-p082-notes-test", "requeue_once", now, Some(&notes))
        .await
        .expect("record startup repair with P082 readback");

    let notes_json = repair_notes_json(&pool, repair_id).await;
    let rb = notes_json
        .get("p082_recovery_matrix_readback")
        .expect("notes must contain p082_recovery_matrix_readback");
    assert_text_fields!(
        rb,
        "schema_version" => recovery_matrix::SCHEMA_READBACK_V1,
        "scenario_id" => "P082-R01",
        "scenario_status" => "repaired",
        "recovery_decision" => "retry",
        "recovery_reason_code" => "startup_requeue_once",
        "recovery_projection_integrity" => "valid",
    );
    assert!(!str_field(rb, "recovery_next_action").unwrap_or("").is_empty());
}

#[tokio::test]
async fn p082_legacy_plain_text_error_produces_unavailable_fallback_row() {
    let case = RecoveryRun::unpersisted().await;
    let journal_id = format!("p082-legacy-fallback-{}", case.id);
    case.journal_command(&journal_id, RecoveryJournalOrigin::LegacyRetry, Some("deploy"))
        .await
        .expect("record command journal");
    fail_cmd(&case.pool, &journal_id, case.now, "Stage not retryable: status=completed").await;

    let readbacks = case.readbacks_expecting("legacy plain-text fallback").await;
    assert_eq!(readbacks.len(), 1);
    let row = &readbacks[0];
    assert_text_fields!(
        row,
        "schema_version" => recovery_matrix::SCHEMA_READBACK_V1,
        "recovery_projection_integrity" => "unavailable",
        "scenario_status" => "held",
        "recovery_decision" => "wait",
        "source_table" => "command_journal",
    );
    assert_redacted(&row.to_string(), &["not retryable", "status=completed"]);
}

// ── P082 SEC-P082-001 / allowlist / redaction / tamper fallbacks ─────────────

#[tokio::test]
async fn p082_allowlist_strips_injected_keys_from_startup_repair_notes() {
    let case = RecoveryRun::unpersisted().await;
    let key = format!("p082-requeue:cj-sec:{}:1", case.id);
    let mut readback = case.scheduled_repair_readback(&key, "wi-sec", "cj-sec", "startup");
    let obj = readback.as_object_mut().expect("readback object");
    obj.insert("access_token".into(), json!("secret-bearer-token"));
    obj.insert("raw_stderr".into(), json!("provider error output"));
    obj.insert("absolute_path".into(), json!("/Users/user/.ssh/id_rsa"));

    case.record_projection_notes(&key, RepairNotes::FirstGeneration(readback))
        .await
        .expect("record injected readback");
    let readbacks = case.readbacks().await;
    assert_eq!(readbacks.len(), 1);
    let row = &readbacks[0];
    assert_redacted(
        &row.to_string(),
        &["access_token", "secret-bearer-token", "raw_stderr", "absolute_path"],
    );
    assert_text_fields!(row, "scenario_id" => "P082-R01", "diagnostic_redaction" => "partial");
}

#[tokio::test]
async fn p082_omitted_optional_subcontract_keys_do_not_reach_readback_lanes() {
    let case = RecoveryRun::persisted().await;
    let key = format!("p082-requeue:cj-missing-subcontracts:{}:1", case.id);
    let mut readback = case.scheduled_repair_readback(
        &key,
        "wi-missing-subcontracts",
        "cj-missing-subcontracts",
        "startup",
    );
    readback
        .as_object_mut()
        .expect("readback object")
        .remove("recovery_retry_identifier_guidance");
    assert!(!recovery_matrix::validate_readback_v1_shape(&readback));

    case.record_projection_notes(&key, RepairNotes::Readback(readback))
        .await
        .expect("record malformed readback");
    let readbacks = case.readbacks().await;
    assert_eq!(readbacks.len(), 1);
    let row = &readbacks[0];
    for field in [
        "recovery_retry_identifier_guidance",
        "recovery_late_output_settlement",
        "recovery_startup_repair_summary",
        "source_json_key",
    ] {
        assert!(
            row.as_object().is_some_and(|o| o.contains_key(field)),
            "lane row must include explicit top-level field {field}: {row}"
        );
    }
    assert_text_fields!(row, "recovery_projection_integrity" => "tamper_detected");
}

#[tokio::test]
async fn p082_sec_p082_001_oversized_string_field_is_capped() {
    let case = RecoveryRun::unpersisted().await;
    let key = format!("p082-requeue:cj-sec-cap:{}:1", case.id);
    let oversized = "X".repeat(3000);
    let summary = startup_summary(&key, "wi-sec-cap", "cj-sec-cap", false, &case.now.to_rfc3339(), "startup");
    let readback = recovery_matrix::set_readback_startup_repair(
        recovery_matrix::build_readback_v1(
            "P082-R05",
            "held",
            "wait",
            recovery_matrix::REASON_STARTUP_STALLED,
            "Stale ACP startup detected.",
            "startup_repairs, work_items, session_generations",
            "work_items, sessions, startup_repairs",
            &key,
            Some("work_items.payload_json.p061_startup_recovery"),
            "valid",
            &case.now.to_rfc3339(),
        ),
        summary,
        Some(&oversized),
    );
    case.record_projection_notes(&key, RepairNotes::FirstGeneration(readback))
        .await
        .expect("record oversized message");
    let readbacks = case.readbacks().await;
    assert_eq!(readbacks.len(), 1);
    let msg = str_field(&readbacks[0], "recovery_operator_message").unwrap_or("");
    assert!(!msg.starts_with('X') && msg.contains("[redacted:"), "must cap oversized string: {msg}");
    assert_text_fields!(readbacks[0], "scenario_id" => "P082-R05");
}

#[tokio::test]
async fn p082_r07_db_held_state_readback_has_non_null_blocking_status() {
    let case = RecoveryRun::unpersisted().await;
    let journal_id = format!("p082-r07-db-journal-{}", case.id);
    case.journal_command(&journal_id, RecoveryJournalOrigin::McpRetry, Some("release"))
        .await
        .expect("record command journal entry");

    let readback = recovery_matrix::set_readback_side_effect_hold(
        recovery_matrix::build_readback_v1(
            "P082-R07",
            "held",
            "reconcile_side_effects",
            recovery_matrix::REASON_REQUIRES_EFFECT_RECONCILIATION,
            "Reconcile unresolved side effects before retrying this stage.",
            "side_effects, command_journal",
            "side_effects, command_journal",
            &journal_id,
            Some("command_journal.error.p082_recovery_matrix_readback"),
            "valid",
            &case.now.to_rfc3339(),
        ),
        "unresolved_side_effect_entries",
        "Retry blocked: unresolved side-effect ledger entries exist. Reconcile side effects before retrying.",
    );
    let envelope = recovery_matrix::build_rejected_command_error_envelope(
        recovery_matrix::REASON_REQUIRES_EFFECT_RECONCILIATION,
        "RetryStage",
        "Retry blocked: unresolved side-effect ledger entries exist. No mutation was performed.",
        readback,
    );
    fail_cmd(&case.pool, &journal_id, case.now, &envelope).await;

    let readbacks = case.readbacks().await;
    assert_eq!(readbacks.len(), 1);
    let row = &readbacks[0];
    assert_text_fields!(
        row,
        "scenario_id" => "P082-R07",
        "scenario_status" => "held",
        "recovery_side_effect_blocking_status" => "unresolved_side_effect_entries",
    );
    assert!(is_non_null_field(row, "recovery_operator_message"));
}

#[tokio::test]
async fn p082_sec_high1_nested_subcontract_injection_is_stripped() {
    let case = RecoveryRun::unpersisted().await;
    let key = format!("p082-requeue:cj-nested-sec:{}:1", case.id);
    let mut readback = retry_identifier_readback(&key, &case.now.to_rfc3339(), "Wrong identifier kind; use stage_execution_uuid.");
    if let Some(obj) = readback.as_object_mut() {
        obj.insert(
            "recovery_retry_identifier_guidance".into(),
            json!({
                "schema_version": recovery_matrix::SCHEMA_RETRY_IDENTIFIER_GUIDANCE_V1,
                "command": "RetryStage",
                "provided_identifier": "bad-id",
                "provided_identifier_kind": "unknown",
                "expected_identifier_kind": "stage_execution_uuid",
                "valid_identifier_examples": ["exec-uuid-1234"],
                "no_mutation": true,
                "access_token": "injected-secret-token",
                "raw_stderr": "provider stderr content",
                "absolute_path": "/Users/test/.ssh/id_rsa",
            }),
        );
    }
    case.record_projection_notes(&key, RepairNotes::FirstGeneration(readback))
        .await
        .expect("record nested injection");
    let readbacks = case.readbacks().await;
    assert_eq!(readbacks.len(), 1);
    let guidance_str = readbacks[0]
        .get("recovery_retry_identifier_guidance")
        .expect("guidance present")
        .to_string();
    assert_redacted(
        &guidance_str,
        &["access_token", "injected-secret-token", "raw_stderr", "absolute_path"],
    );
    assert!(guidance_str.contains("no_mutation") && guidance_str.contains("stage_execution_uuid"));
    assert_text_fields!(readbacks[0], "diagnostic_redaction" => "partial");
}

#[tokio::test]
async fn p082_sec_medium1_nested_allowed_strings_redact_token_query_params() {
    let case = RecoveryRun::unpersisted().await;
    let key = format!("p082-requeue:cj-nested-query-redact:{}:1", case.id);
    let readback = case.scheduled_repair_readback(
        &key,
        "wi-query-redact",
        "cj-query-redact",
        "scope=https://example.test/retry?token=secret-token&ok=1 password=hunter2",
    );
    case.record_projection_notes(&key, RepairNotes::FirstGeneration(readback))
        .await
        .expect("record nested token query");
    let readbacks = case.readbacks().await;
    let row = readbacks.first().expect("readback row");
    let row_str = row.to_string();
    assert_redacted(&row_str, &["secret-token", "hunter2"]);
    assert!(row_str.contains("token=[redacted]") && row_str.contains("password=[redacted]"));
    assert_text_fields!(row, "diagnostic_redaction" => "partial");
}

#[tokio::test]
async fn p082_sec_001_allowed_string_arrays_are_recursively_redacted() {
    let case = RecoveryRun::unpersisted().await;
    let key = format!("p082-requeue:cj-array-redact:{}:1", case.id);
    let guidance = recovery_matrix::build_retry_identifier_guidance(
        "RetryStage",
        "bad-stage",
        "unknown",
        "stage_execution_uuid",
        &[
            "/Users/user/.ssh/id_rsa",
            "Bearer sk-test-secret-token",
            "stage-exec-safe-example",
        ],
    );
    let mut readback = recovery_matrix::set_readback_identifier_guidance(
        retry_identifier_readback(&key, &case.now.to_rfc3339(), "Wrong identifier kind; use stage_execution_uuid."),
        guidance,
    );
    if let Some(obj) = readback.as_object_mut() {
        obj.insert(
            "recovery_hold_conditions".into(),
            json!(["Inspect /Users/user/.chainworks/runs/run-1", "safe hold"]),
        );
    }
    case.record_projection_notes(&key, RepairNotes::Readback(readback))
        .await
        .expect("record array secrets");
    let readbacks = case.readbacks().await;
    let row_str = readbacks.first().expect("row").to_string();
    assert_redacted(&row_str, &["/Users/", "sk-test", "Bearer"]);
    assert!(row_str.contains("stage-exec-safe-example"));
}

#[tokio::test]
async fn p082_sec_001_objects_inside_allowed_arrays_fail_closed() {
    let case = RecoveryRun::unpersisted().await;
    let key = format!("p082-requeue:cj-array-object:{}:1", case.id);
    let mut readback = startup_repair_notes(&key, &case.now.to_rfc3339(), "Startup requeue scheduled.");
    if let Some(obj) = readback.as_object_mut() {
        obj.insert("recovery_hold_conditions".into(), json!([{ "raw_stderr": "Bearer sk-test-secret" }]));
    }
    case.record_projection_notes(&key, RepairNotes::Readback(readback))
        .await
        .expect("record object inside array");
    let readbacks = case.readbacks().await;
    let row = readbacks.first().expect("fallback row");
    assert_text_fields!(row, "recovery_projection_integrity" => "tamper_detected");
    assert_redacted(&row.to_string(), &["sk-test-secret"]);
}

#[tokio::test]
async fn p082_sec_medium1_tampered_startup_repair_readback_produces_tamper_detected_row() {
    let case = RecoveryRun::unpersisted().await;
    let key = format!("p082-requeue:cj-tampered:{}:1", case.id);
    let mut readback = recovery_matrix::build_readback_v1(
        "P082-R01",
        "repaired",
        "retry",
        recovery_matrix::REASON_STARTUP_REQUEUE_ONCE,
        "Startup requeue scheduled.",
        "startup_repairs",
        "startup_repairs",
        &key,
        Some("startup_repairs.notes.p082_recovery_matrix_readback"),
        "valid",
        &case.now.to_rfc3339(),
    );
    if let Some(obj) = readback.as_object_mut() {
        obj.insert("scenario_id".into(), json!("P082-TAMPERED-ID"));
    }
    case.record_projection_notes(&key, RepairNotes::FirstGeneration(readback))
        .await
        .expect("record tampered readback");
    let readbacks = case.readbacks_expecting("tampered row").await;
    assert_eq!(readbacks.len(), 1);
    assert_tamper_fallback_shape(&readbacks[0], Some("recovery_startup_repair_summary"), "SEC-MEDIUM-1");
    assert_redacted(&readbacks[0].to_string(), &["TAMPERED"]);
}

// ── P082-R09 / R10 / R04 / R05 / R06 derived readbacks ───────────────────────

#[tokio::test]
async fn p082_r09_pending_approval_accessor_derives_operator_action_readback() {
    let case = RecoveryRun::persisted().await;
    sqlx::query(
        r#"INSERT INTO approvals (id, run_id, stage_id, decision, requested_at, decided_at, comment, expires_at)
           VALUES ('p082-r09-approval', $1, 'approval-stage', 'pending', $2, NULL, NULL, NULL)"#,
    )
    .bind(case.id.to_string())
    .bind(case.now.to_rfc3339())
    .execute(&case.pool)
    .await
    .expect("insert pending approval");

    let readbacks = case.readbacks_expecting("read P082 readbacks").await;
    let row = find_scenario(&readbacks, "P082-R09").expect("P082-R09 readback");
    assert_text_fields!(
        row,
        "recovery_decision" => "operator_approval_required",
        "recovery_reason_code" => recovery_matrix::REASON_APPROVAL_PENDING_OPERATOR_ACTION_REQUIRED,
        "source_json_key" => "stage_executions.recovery_snapshot_json.p082_recovery_matrix_readback",
    );
}

#[tokio::test]
async fn p082_r10_duplicate_mediation_accessor_derives_rejected_owner_readback() {
    let case = RecoveryRun::persisted().await;
    let run_id_str = case.id.to_string();
    for (id, status) in [
        ("p082-r10-mediation-active", "pending"),
        ("p082-r10-mediation-duplicate", "superseded"),
    ] {
        sqlx::query(
            r#"INSERT INTO lead_conflict_mediations
               (id, run_id, conflict_id, conflict_fingerprint, lead_agent_id, status,
                created_at, updated_at)
               VALUES ($1, $2, 'conflict-r10', 'fingerprint-r10', 'lead-a', $3, $4, $4)"#,
        )
        .bind(id)
        .bind(&run_id_str)
        .bind(status)
        .bind(case.now.to_rfc3339())
        .execute(&case.pool)
        .await
        .expect("insert mediation row");
    }

    let readbacks = case.readbacks_expecting("read P082 readbacks").await;
    let row = find_scenario(&readbacks, "P082-R10").expect("P082-R10 readback");
    assert_text_fields!(
        row,
        "recovery_decision" => "inspect_duplicate_owner",
        "recovery_reason_code" => recovery_matrix::REASON_DUPLICATE_MEDIATION_OWNER_REJECTED,
        "source_json_key" => "lead_conflict_mediations.validation_errors_json.p082_recovery_matrix_readback",
    );
}

#[tokio::test]
async fn p082_r04_duplicate_session_owner_accessor_reads_repaired_event() {
    let case = RecoveryRun::persisted().await;
    let run_id_str = case.id.to_string();
    let ts = case.now.to_rfc3339();
    for index in 1..=2 {
        let lineage_id = format!("p082-r04-lineage-{index}");
        let generation_id = format!("p082-r04-generation-{index}");
        sqlx::query(
            r#"INSERT INTO session_lineages
               (id, run_id, agent_id, lineage_id, session_reuse_scope, session_family_id,
                active_generation_id, created_at, closed_at)
               VALUES ($1, $2, 'agent-r04', $1, 'run', NULL, $3, $4, NULL)"#,
        )
        .bind(&lineage_id)
        .bind(&run_id_str)
        .bind(&generation_id)
        .bind(&ts)
        .execute(&case.pool)
        .await
        .expect("insert session lineage");
        sqlx::query(
            r#"INSERT INTO session_generations
               (id, lineage_id, generation, invocation_owner_key, provider_session_id,
                binding_fingerprint, rehydrated_from_checkpoint_artifact_id, working_directory,
                workspace_mode, runtime_provider, runtime_model, status, created_at)
               VALUES ($1, $2, $3, 'duplicate-owner-r04', NULL, 'binding-r04', NULL, '/',
                       'read_write', 'codex', 'gpt-test', 'active', $4)"#,
        )
        .bind(&generation_id)
        .bind(&lineage_id)
        .bind(index)
        .bind(&ts)
        .execute(&case.pool)
        .await
        .expect("insert session generation");
    }
    sqlx::query(
        r#"UPDATE session_generations
           SET status = 'invalidated', ended_at = $1, end_reason = 'p082_duplicate_owner_repaired'
           WHERE id = 'p082-r04-generation-1'"#,
    )
    .bind(&ts)
    .execute(&case.pool)
    .await
    .expect("invalidate duplicate generation");
    sqlx::query("UPDATE session_lineages SET active_generation_id = NULL WHERE id = 'p082-r04-lineage-1'")
        .execute(&case.pool)
        .await
        .expect("clear duplicate active lineage");

    let readback = recovery_matrix::build_readback_v1(
        "P082-R04",
        "repaired",
        "inspect_duplicate_owner",
        recovery_matrix::REASON_DUPLICATE_OWNER_REPAIRED,
        "Duplicate active session owner repaired; one active generation remains.",
        "session_events",
        "session_lineages, session_generations, session_events, work_items",
        "p082-r04-duplicate-owner-repair:p082-r04-generation-1",
        Some("session_events.details_json.p082_recovery_matrix_readback"),
        "valid",
        &ts,
    );
    let details = json!({
        "schema_version": "p082_duplicate_session_owner_repair_v1",
        "run_id": run_id_str,
        "invocation_owner_key": "duplicate-owner-r04",
        "surviving_generation_id": "p082-r04-generation-2",
        "invalidated_generation_id": "p082-r04-generation-1",
        "p082_recovery_matrix_readback": readback,
    });
    sqlx::query(
        r#"INSERT INTO session_events
           (id, lineage_id, generation_id, event_type, recorded_at, details_json)
           VALUES ('p082-r04-duplicate-owner-repair:p082-r04-generation-1',
                   'p082-r04-lineage-1', 'p082-r04-generation-1', 'invalidated', $1, $2)"#,
    )
    .bind(&ts)
    .bind(details.to_string())
    .execute(&case.pool)
    .await
    .expect("insert repaired duplicate owner event");

    assert_eq!(
        query_count(
            &case.pool,
            "SELECT COUNT(*) FROM session_generations WHERE invocation_owner_key = $1 AND status = 'active'",
            "duplicate-owner-r04",
        )
        .await,
        1
    );
    assert_eq!(
        query_count(
            &case.pool,
            "SELECT COUNT(*) FROM session_generations WHERE invocation_owner_key = $1 AND status = 'invalidated' AND end_reason = 'p082_duplicate_owner_repaired'",
            "duplicate-owner-r04",
        )
        .await,
        1
    );
    let readbacks = case.readbacks_expecting("read P082 readbacks").await;
    let row = find_scenario(&readbacks, "P082-R04").expect("P082-R04 readback");
    assert_text_fields!(
        row,
        "scenario_status" => "repaired",
        "recovery_projection_integrity" => "valid",
        "source_json_key" => "session_events.details_json.p082_recovery_matrix_readback",
    );
}

#[tokio::test]
async fn p082_r05_stale_xcode_startup_accessor_derives_operator_message() {
    let case = RecoveryRun::persisted().await;
    let stale_at = case.now - Duration::minutes(13);
    let run_id_str = case.id.to_string();
    RunningSession {
        agent: "agent-r05",
        execution: "p082-r05-ae",
        lineage: "p082-r05-lineage",
        generation: "p082-r05-generation",
        invocation_owner: "invocation-owner-r05",
        binding: "binding-r05",
        provider: "xcode",
        model: "xcode-test",
    }
    .insert(&case.pool, &run_id_str, &stale_at.to_rfc3339())
    .await;
    insert_running_invoke(
        &case.pool,
        "work-item-r05",
        &run_id_str,
        json!({
            "run_id": run_id_str,
            "xcode_broker_required": true,
            "p061_startup_recovery": { "reason": "startup_stalled" },
            "p058_claimed": { "agent_execution_id": "p082-r05-ae" }
        })
        .to_string(),
        &stale_at.to_rfc3339(),
        RunningInvokeRow::Started,
    )
    .await
    .expect("insert running work item owner");

    let readbacks = case.readbacks_expecting("read P082 readbacks").await;
    let row = find_scenario(&readbacks, "P082-R05").expect("P082-R05 readback");
    assert_text_fields!(
        row,
        "recovery_reason_code" => recovery_matrix::REASON_STARTUP_STALLED,
        "source_json_key" => "work_items.payload_json.p061_startup_recovery",
        "source_identifier" => "work-item-r05",
        "updated_at" => stale_at.to_rfc3339().as_str(),
    );
    assert_eq!(ptr_str(row, "/recovery_startup_repair_summary/source_work_item_id"), Some("work-item-r05"));
    assert_xcode_msg(row, "P082-R05");
}

#[tokio::test]
async fn p082_r06_stale_scheduler_without_side_effect_evidence_does_not_infer_hold() {
    let case = RecoveryRun::persisted().await;
    let stale_at = case.now - Duration::minutes(4);
    insert_running_stage_work(&case.pool, "p082-r06-work", &case.id.to_string(), "stage-r06", "running", "{}", &stale_at.to_rfc3339()).await;
    let readbacks = case.readbacks_expecting("read P082 readbacks").await;
    assert!(find_scenario(&readbacks, "P082-R06").is_none());
}

#[tokio::test]
async fn p082_r06_stale_scheduler_owner_accessor_derives_repaired_readback_from_work_item_owner() {
    let case = RecoveryRun::persisted().await;
    let ts = case.now.to_rfc3339();
    let readback = recovery_matrix::build_readback_v1(
        "P082-R06",
        "repaired",
        "retry",
        recovery_matrix::REASON_STALE_REPAIRED,
        "Stale scheduler ownership repaired through explicit work item transition.",
        "work_items",
        "work_items",
        "p082-r06-repaired-work",
        Some("work_items.payload_json.p061_startup_recovery"),
        "valid",
        &ts,
    );
    let payload = json!({
        "p061_startup_recovery": {
            "reason": "stale_scheduler_owner_repaired",
            "p082_recovery_matrix_readback": readback,
        }
    })
    .to_string();
    insert_running_stage_work(&case.pool, "p082-r06-repaired-work", &case.id.to_string(), "stage-r06", "pending", &payload, &ts).await;
    let readbacks = case.readbacks_expecting("read P082 readbacks").await;
    let row = find_scenario(&readbacks, "P082-R06").expect("P082-R06 repaired readback");
    assert_text_fields!(
        row,
        "recovery_reason_code" => recovery_matrix::REASON_STALE_REPAIRED,
        "scenario_status" => "repaired",
        "source_json_key" => "work_items.payload_json.p061_startup_recovery",
    );
}

#[tokio::test]
async fn p082_r06_stale_scheduler_owner_held_requires_unresolved_side_effect_evidence() {
    let case = RecoveryRun::persisted().await;
    let stale_at = case.now - Duration::minutes(4);
    let run_id_str = case.id.to_string();
    let effect_id = format!("se-r06-hold-{run_id_str}");
    insert_running_stage_work(&case.pool, "p082-r06-held-work", &run_id_str, "stage-r06", "running", "{}", &stale_at.to_rfc3339()).await;
    insert_prepared_side_effect(
        &case.pool,
        &effect_id,
        &run_id_str,
        &format!("idem-key-r06-hold-{run_id_str}"),
        "fp-r06-hold",
        &case.now.to_rfc3339(),
    )
    .await;

    let readbacks = case.readbacks_expecting("read P082 readbacks").await;
    let row = find_scenario(&readbacks, "P082-R06").expect("P082-R06 held readback");
    assert_text_fields!(
        row,
        "recovery_reason_code" => recovery_matrix::REASON_NEEDS_EFFECT_RECONCILIATION,
        "source_identifier" => effect_id.as_str(),
        "source_json_key" => "work_items.payload_json.p061_startup_recovery",
        "updated_at" => stale_at.to_rfc3339().as_str(),
    );
}

// ── P082-R15: crash replay / crash loop ──────────────────────────────────────

#[tokio::test]
async fn p082_r15_replayed_startup_repair_accessor_derives_crash_resume_readback() {
    let case = RecoveryRun::unpersisted().await;
    let repair_id = format!("p082-requeue:cj-r15:{}:1", case.id);
    let ts = case.now.to_rfc3339();
    let summary = startup_summary(&repair_id, "work-r15", "cj-r15", true, &ts, "startup");
    let readback = recovery_matrix::set_readback_startup_repair(
        startup_repair_notes(&repair_id, &ts, "Startup requeue replayed after crash."),
        summary,
        None,
    );
    case.record_readback_notes(&repair_id, "p082_requeue_once", case.now, RepairNotes::Readback(readback))
        .await
        .expect("insert replayed startup repair");

    let readbacks = case.readbacks_expecting("read P082 readbacks").await;
    let row = find_scenario(&readbacks, "P082-R15").expect("P082-R15 readback");
    assert_text_fields!(row, "recovery_reason_code" => recovery_matrix::REASON_REPAIR_CRASH_RESUME_IDEMPOTENT);
    assert_eq!(ptr_bool(row, "/recovery_startup_repair_summary/replayed"), Some(true));
}

#[tokio::test]
async fn p082_r15_crash_after_idempotency_row_insert_replays_idempotently() {
    let case = RecoveryRun::persisted().await;
    let run_id_str = case.id.to_string();
    let (journal_id, work_item_id, repair_id) = seed_journal_and_invoke(
        &case,
        "r15-crash",
        RecoveryJournalOrigin::McpRetry,
        None,
        json!({
            "run_id": run_id_str,
            "stage_id": "implement",
            "stage_execution_id": "se-r15-crash",
            "p058_claimed": { "agent_execution_id": "ae-r15-crash" },
            "source_command_journal_id": format!("cj-r15-crash-{run_id_str}"),
        }),
        RunningInvokeRow::StartedImplementation,
    )
    .await;
    let r01 = case.first_invoke_readback(&repair_id, &work_item_id, &journal_id);
    case.record_readback_notes(&repair_id, "p082_requeue_once", case.now, RepairNotes::Readback(r01))
        .await
        .expect("insert pre-crash startup_repairs row");

    assert_eq!(work_status(&case.pool, &work_item_id).await.unwrap(), "running");
    assert_eq!(case.restart_after_seconds(5).await.unwrap(), 1);
    assert_eq!(work_status(&case.pool, &work_item_id).await.unwrap(), "pending");

    let payload = work_payload_json(&case.pool, &work_item_id).await;
    assert_eq!(ptr_str(&payload, "/p061_startup_recovery/startup_repair_id"), Some(repair_id.as_str()));
    assert_eq!(ptr_bool(&payload, "/p061_startup_recovery/replayed"), Some(true));
    assert_eq!(count_repairs_for_key(&case.pool, &repair_id).await.unwrap(), 1);

    let readbacks = case.readbacks_expecting("readbacks after restart").await;
    let r01_row = readbacks
        .iter()
        .find(|rb| str_field(rb, "source_identifier") == Some(repair_id.as_str()))
        .expect("readback row must reference repair key");
    assert_text_fields!(r01_row, "scenario_id" => "P082-R01");
    assert!(readbacks.iter().all(|r| str_field(r, "recovery_reason_code") != Some(recovery_matrix::REASON_STARTUP_REQUEUE_EXHAUSTED)));
}

#[tokio::test]
async fn p082_r15_crash_loop_replay_repeated_restarts_converge_on_single_owner() {
    let case = RecoveryRun::persisted().await;
    let run_id_str = case.id.to_string();
    let (journal_id, _work_item_id, repair_id) = seed_journal_and_invoke(
        &case,
        "r15-loop",
        RecoveryJournalOrigin::McpRetry,
        None,
        json!({
            "run_id": run_id_str,
            "stage_id": "implement",
            "stage_execution_id": "se-r15-loop",
            "p058_claimed": { "agent_execution_id": "ae-r15-loop" },
            "source_command_journal_id": format!("cj-r15-loop-{run_id_str}"),
        }),
        RunningInvokeRow::StartedImplementation,
    )
    .await;
    let _ = journal_id;
    startup_repairs::record(
        &case.pool,
        &repair_id,
        &run_id_str,
        "p082_requeue_once",
        case.now,
        Some(r#"{"requeue_generation":1,"max_requeue_generation":1}"#),
    )
    .await
    .expect("seed consumed generation 1");

    assert_eq!(case.restart_after_seconds(5).await.unwrap(), 0);
    assert_eq!(count_repairs_for_key(&case.pool, &repair_id).await.unwrap(), 1);
    let notes_json = repair_notes_json(&case.pool, &repair_id).await;
    assert_eq!(ptr_str(&notes_json, "/p082_recovery_matrix_readback/scenario_id"), Some("P082-R16"));

    assert_eq!(case.restart_after_seconds(10).await.unwrap(), 0);
    assert_eq!(count_repairs_for_key(&case.pool, &repair_id).await.unwrap(), 1);
    assert_eq!(
        query_count(&case.pool, "SELECT COUNT(*) FROM work_items WHERE run_id = $1 AND status = 'failed'", &run_id_str).await,
        1
    );
    assert_eq!(
        query_count(&case.pool, "SELECT COUNT(*) FROM work_items WHERE run_id = $1 AND status = 'pending'", &run_id_str).await,
        0
    );
}

// ── P082 malformed / oversized JSON guards ───────────────────────────────────

#[tokio::test]
async fn p082_malformed_typed_command_error_produces_tamper_fallback_row() {
    let case = RecoveryRun::unpersisted().await;
    let journal_id = format!("p082-malformed-typed-{}", case.id);
    case.journal_command(&journal_id, RecoveryJournalOrigin::LegacyRetry, Some("deploy"))
        .await
        .expect("record command journal");
    let malformed = json!({
        "schema_version": recovery_matrix::SCHEMA_REJECTED_COMMAND_ERROR_V1,
        "reason_code": recovery_matrix::REASON_INVALID_STAGE_FOR_RETRY,
        "command_type": "RetryStage",
        "redaction": "partial",
        "operator_safe_summary": "Stage not retryable.",
        "p082_recovery_matrix_readback": null,
    })
    .to_string();
    fail_cmd(&case.pool, &journal_id, case.now, &malformed).await;

    let readbacks = case.readbacks_expecting("malformed typed envelope").await;
    assert_eq!(readbacks.len(), 1);
    assert_tamper_fallback_shape(&readbacks[0], None, "malformed typed command error");
    assert_text_fields!(readbacks[0], "source_json_key" => "command_journal.error.p082_recovery_matrix_readback");
    assert_redacted(&readbacks[0].to_string(), &["p082_rejected_command_error_v1"]);
}

#[tokio::test]
async fn p082_tampered_stage_snapshot_fallback_row_validates_readback_shape() {
    let case = RecoveryRun::persisted().await;
    let stage_exec_id = format!("se-r03-tampered-{}", case.id);
    let mut readback = r03_readback(&stage_exec_id, &case.now.to_rfc3339(), true);
    if let Some(obj) = readback.as_object_mut() {
        obj.insert("scenario_id".into(), json!("P082-TAMPERED-ID"));
    }
    insert_stage_rb(&case, &stage_exec_id, "completed", readback).await;

    let readbacks = case.readbacks_expecting("tampered stage snapshot").await;
    assert_eq!(readbacks.len(), 1);
    assert_tamper_fallback_shape(&readbacks[0], Some("recovery_late_output_settlement"), "tampered stage snapshot");
}

#[tokio::test]
async fn p082_readback_accessor_tolerates_malformed_mutable_json_columns() {
    let case = RecoveryRun::persisted().await;
    let stale_at = case.now - Duration::minutes(4);
    let run_id_str = case.id.to_string();
    let lineage_id = format!("p082-json-valid-lineage-{run_id_str}");
    let generation_id = format!("p082-json-valid-generation-{run_id_str}");
    RunningSession {
        agent: "agent-json-valid",
        execution: "p082-json-valid-ae",
        lineage: &lineage_id,
        generation: &generation_id,
        invocation_owner: "p082-json-valid-owner-work",
        binding: "binding-json-valid",
        provider: "codex",
        model: "gpt-5.6",
    }
    .insert(&case.pool, &run_id_str, &stale_at.to_rfc3339())
    .await;
    insert_running_invoke(
        &case.pool,
        "p082-json-valid-owner-work",
        &run_id_str,
        json!({
            "run_id": run_id_str,
            "p061_startup_recovery": { "reason": "startup_stalled" },
            "p058_claimed": { "agent_execution_id": "p082-json-valid-ae" }
        })
        .to_string(),
        &stale_at.to_rfc3339(),
        RunningInvokeRow::Started,
    )
    .await
    .expect("insert valid work item");
    sqlx::query(
        r#"INSERT INTO session_events
           (id, lineage_id, generation_id, event_type, recorded_at, details_json)
           VALUES ('p082-json-valid-event', $1, $2, 'created', $3, '{')"#,
    )
    .bind(&lineage_id)
    .bind(&generation_id)
    .bind(case.now.to_rfc3339())
    .execute(&case.pool)
    .await
    .expect("insert malformed session event");
    insert_running_invoke(&case.pool, "p082-json-valid-work", &run_id_str, "{", &stale_at.to_rfc3339(), RunningInvokeRow::Started)
        .await
        .expect("insert malformed work item");

    let readbacks = case.readbacks_expecting("tolerate malformed mutable JSON").await;
    assert!(!readbacks.is_empty());
    for row in &readbacks {
        assert!(recovery_matrix::validate_readback_v1_shape(row), "invalid row: {row}");
    }
}

#[tokio::test]
async fn p082_readback_accessor_ignores_oversized_work_item_payload_json_claims() {
    let case = RecoveryRun::persisted().await;
    let stale_at = case.now - Duration::minutes(4);
    let run_id_str = case.id.to_string();
    let ae_id = format!("p082-json-size-ae-{run_id_str}");
    let wi_id = format!("p082-json-size-work-{run_id_str}");
    RunningSession {
        agent: "agent-json-size",
        execution: &ae_id,
        lineage: &format!("p082-json-size-lineage-{run_id_str}"),
        generation: &format!("p082-json-size-generation-{run_id_str}"),
        invocation_owner: "p082-json-size-owner",
        binding: "binding-json-size",
        provider: "codex",
        model: "gpt-5.6",
    }
    .insert(&case.pool, &run_id_str, &stale_at.to_rfc3339())
    .await;
    let oversized = json!({
        "run_id": run_id_str,
        "p058_claimed": { "agent_execution_id": ae_id },
        "padding": "X".repeat(70 * 1024),
    })
    .to_string();
    assert!(oversized.len() > 64 * 1024);
    insert_running_invoke(&case.pool, &wi_id, &run_id_str, &oversized, &stale_at.to_rfc3339(), RunningInvokeRow::Started)
        .await
        .expect("insert oversized work item payload");

    let readbacks = case.readbacks_expecting("ignore oversized work_items payload_json").await;
    assert!(readbacks.iter().all(|row| {
        str_field(row, "scenario_id") != Some("P082-R05")
            && str_field(row, "source_identifier") != Some(wi_id.as_str())
    }));
}

#[tokio::test]
async fn p082_stale_startup_requeue_ignores_malformed_work_item_payload_json() {
    let case = RecoveryRun::persisted().await;
    let stale_at = case.now - Duration::minutes(13);
    let run_id_str = case.id.to_string();
    RunningSession {
        agent: "agent-json-valid-requeue",
        execution: &format!("p082-json-valid-requeue-ae-{run_id_str}"),
        lineage: &format!("p082-json-valid-requeue-lineage-{run_id_str}"),
        generation: &format!("p082-json-valid-requeue-generation-{run_id_str}"),
        invocation_owner: "json-valid-requeue-owner",
        binding: "binding-json-valid-requeue",
        provider: "codex",
        model: "gpt-5.6",
    }
    .insert(&case.pool, &run_id_str, &stale_at.to_rfc3339())
    .await;
    insert_running_invoke(&case.pool, "p082-json-valid-requeue-work", &run_id_str, "{", &stale_at.to_rfc3339(), RunningInvokeRow::Started)
        .await
        .expect("insert malformed work item payload");
    assert_eq!(run_stale_session_requeue(&case.pool, case.now, "p082_json_valid_requeue_test").await, 0);
}

// ── P082-R08: Retry identifier guidance ──────────────────────────────────────

#[tokio::test]
async fn p082_r08_identifier_guidance_stored_in_command_journal_error() {
    let case = RecoveryRun::unpersisted().await;
    let run_id_str = case.id.to_string();
    let journal_id = format!("p082-r08-{}", case.id);
    record_cmd_raw(
        &case.pool,
        &journal_id,
        "RetryAgentExecution",
        &json!({ "run_id": run_id_str, "agent_execution_id": "stale-ae-uuid" }).to_string(),
        &run_id_str,
        case.now,
        None,
        "runs.retry",
    )
    .await;
    let guidance = recovery_matrix::build_retry_identifier_guidance(
        "RetryAgentExecution",
        "stale-ae-uuid",
        "stage_execution_uuid",
        "stage_execution_uuid",
        &["latest-stage-exec-uuid"],
    );
    let readback = recovery_matrix::set_readback_identifier_guidance(
        recovery_matrix::build_readback_v1(
            "P082-R08",
            "rejected",
            "no_mutation",
            recovery_matrix::REASON_VALID_IDENTIFIER_GUIDANCE,
            "Provide a valid targeted retry UUID from the latest stage execution attempt.",
            "command_journal",
            "command_journal, agent_executions, stage_executions",
            &journal_id,
            Some("command_journal.error.p082_recovery_matrix_readback"),
            "valid",
            &case.now.to_rfc3339(),
        ),
        guidance,
    );
    let envelope = recovery_matrix::build_rejected_command_error_envelope(
        recovery_matrix::REASON_VALID_IDENTIFIER_GUIDANCE,
        "RetryAgentExecution",
        "Identifier mismatch: provided agent_execution_id references a stale stage execution.",
        readback,
    );
    fail_cmd(&case.pool, &journal_id, case.now, &envelope).await;

    let readbacks = case.readbacks().await;
    assert_eq!(readbacks.len(), 1);
    let row = &readbacks[0];
    assert_text_fields!(
        row,
        "scenario_id" => "P082-R08",
        "scenario_status" => "rejected",
        "recovery_decision" => "no_mutation",
        "recovery_reason_code" => recovery_matrix::REASON_VALID_IDENTIFIER_GUIDANCE,
    );
    let g = row
        .get("recovery_retry_identifier_guidance")
        .and_then(Value::as_object)
        .expect("guidance object must be present");
    assert_eq!(g.get("no_mutation").and_then(Value::as_bool), Some(true));
    assert_text_fields!(g, "expected_identifier_kind" => "stage_execution_uuid");
}

// ── P082-R11: runs.cancellation_settlement_log ───────────────────────────────

#[tokio::test]
async fn p082_r11_cancellation_settlement_log_accessor_reads_readback() {
    let case = RecoveryRun::persisted().await;
    let ts = case.now.to_rfc3339();
    let action_id = format!("cancellation_settlement:{}:{ts}", case.id);
    let entry = cancelled_agent_entry(Some(&action_id), "ae-r11-test", "agent-1", case.now, cancelled_stage_readback(&action_id, &ts));
    case.set_cancellation_log(&json!([entry]).to_string()).await.expect("update cancellation log");

    let readbacks = case.readbacks().await;
    assert_eq!(readbacks.len(), 1);
    assert_text_fields!(
        readbacks[0],
        "scenario_id" => "P082-R11",
        "source_identifier" => action_id.as_str(),
        "scenario_status" => "cancelled",
        "source_table" => "runs, work_items, session_generations, session_events",
    );
}

#[tokio::test]
async fn p082_r11_cancellation_settlement_log_allows_parallel_entries_with_shared_action_id() {
    let case = RecoveryRun::persisted().await;
    let ts = case.now.to_rfc3339();
    let action_id = format!("cancellation_settlement:{}:{ts}", case.id);
    let entries: Vec<_> = ["ae-r11-parallel-1", "ae-r11-parallel-2"]
        .into_iter()
        .map(|ae| {
            let rb = cancelled_stage_readback(&format!("{action_id}:agent_execution:{ae}"), &ts);
            cancelled_agent_entry(Some(&action_id), ae, "agent-1", case.now, rb)
        })
        .collect();
    case.set_cancellation_log(&Value::Array(entries).to_string()).await.expect("update cancellation log");

    let readbacks = case.readbacks().await;
    let r11: Vec<_> = readbacks.iter().filter(|r| str_field(r, "scenario_id") == Some("P082-R11")).collect();
    assert_eq!(r11.len(), 2);
    let prefix = format!("{action_id}:agent_execution:");
    assert!(r11.iter().all(|r| str_field(r, "recovery_projection_integrity") == Some("valid")));
    assert!(r11.iter().all(|r| str_field(r, "source_identifier").is_some_and(|v| v.starts_with(&prefix))));
}

#[tokio::test]
async fn p082_r11_cancellation_settlement_log_missing_or_duplicate_action_id_tampers() {
    let case = RecoveryRun::persisted().await;
    let ts = case.now.to_rfc3339();
    let action_id = format!("cancellation_settlement:{}:{ts}", case.id);
    let rb = cancelled_stage_readback(&action_id, &ts);
    let log = json!([
        cancelled_agent_entry(None, "ae-r11-missing-action", "agent-1", case.now, rb.clone()),
        cancelled_agent_entry(Some(&action_id), "ae-r11-dup-1", "agent-1", case.now, rb.clone()),
        cancelled_agent_entry(Some(&action_id), "ae-r11-dup-2", "agent-2", case.now, rb),
    ])
    .to_string();
    case.set_cancellation_log(&log).await.expect("update cancellation log");

    let readbacks = case.readbacks().await;
    assert!(readbacks.iter().any(|r| str_field(r, "recovery_projection_integrity") == Some("tamper_detected")));
    assert!(readbacks.iter().all(|r| {
        str_field(r, "source_identifier") != Some(action_id.as_str())
            || str_field(r, "recovery_projection_integrity") != Some("valid")
    }));
}

// ── P082-R03 / R17: stage_executions.recovery_snapshot_json ──────────────────

#[tokio::test]
async fn p082_r03_stage_recovery_snapshot_json_accessor_reads_readback() {
    let case = RecoveryRun::persisted().await;
    let stage_exec_id = format!("se-r03-{}", case.id);
    insert_stage_rb(&case, &stage_exec_id, "completed", r03_readback(&stage_exec_id, &case.now.to_rfc3339(), true)).await;

    let readbacks = case.readbacks().await;
    assert_eq!(readbacks.len(), 1);
    let row = &readbacks[0];
    assert_text_fields!(row, "scenario_id" => "P082-R03", "scenario_status" => "repaired");
    assert_eq!(ptr_bool(row, "/recovery_late_output_settlement/active_projection_changed"), Some(false));
    assert_eq!(ptr_bool(row, "/recovery_late_output_settlement/cancelled_provider_session"), Some(false));
}

#[tokio::test]
async fn p082_r03_tampered_stage_recovery_snapshot_produces_valid_tamper_fallback() {
    let case = RecoveryRun::persisted().await;
    let stage_exec_id = format!("se-r03-tampered-{}", case.id);
    let tampered = r03_readback(&stage_exec_id, &case.now.to_rfc3339(), false);
    assert!(!recovery_matrix::validate_readback_v1_shape(&tampered));
    insert_stage_rb(&case, &stage_exec_id, "completed", tampered).await;

    let readbacks = case.readbacks_expecting("tampered stage snapshot").await;
    assert_eq!(readbacks.len(), 1);
    assert_tamper_fallback_shape(&readbacks[0], Some("recovery_late_output_settlement"), "P082-R03");
}

#[tokio::test]
async fn p082_r01_production_startup_repair_with_summary_stores_p082_readback() {
    let case = RecoveryRun::unpersisted().await;
    let run_id_str = case.id.to_string();
    let wi = format!("wi-r01-{run_id_str}");
    let cj = format!("cj-r01-{run_id_str}");
    let repair_id = repair_key(&cj, &wi);
    let rb = case.first_invoke_readback(&repair_id, &wi, &cj);
    case.record_readback_notes(&repair_id, "p082_requeue_once", case.now, RepairNotes::Readback(rb))
        .await
        .expect("record startup repair");

    let readbacks = case.readbacks_expecting("readbacks_for_run").await;
    assert_eq!(readbacks.len(), 1);
    assert_text_fields!(
        readbacks[0],
        "scenario_id" => "P082-R01",
        "recovery_reason_code" => recovery_matrix::REASON_STARTUP_REQUEUE_ONCE,
    );
    assert_eq!(ptr_i64(&readbacks[0], "/recovery_startup_repair_summary/max_requeue_generation"), Some(1));
}

#[tokio::test]
async fn p082_r01_production_startup_requeue_uses_command_journal_key() {
    let case = RecoveryRun::persisted().await;
    let run_id_str = case.id.to_string();
    let (journal_id, work_item_id, expected_repair_id) = seed_journal_and_invoke(
        &case,
        "r01-prod",
        RecoveryJournalOrigin::McpRetry,
        Some("implement"),
        json!({
            "run_id": run_id_str,
            "stage_id": "implement",
            "stage_execution_id": "se-r01-prod",
            "p058_claimed": { "agent_execution_id": "ae-r01-prod" },
        }),
        RunningInvokeRow::StartedImplementation,
    )
    .await;
    assert_eq!(case.restart_after_seconds(5).await.unwrap(), 1);

    let notes_json = repair_notes_json(&case.pool, &expected_repair_id).await;
    assert_eq!(
        ptr_str(&notes_json, "/p082_recovery_matrix_readback/recovery_startup_repair_summary/source_command_journal_id"),
        Some(journal_id.as_str())
    );
    let payload = work_payload_json(&case.pool, &work_item_id).await;
    assert_eq!(ptr_str(&payload, "/p061_startup_recovery/startup_repair_id"), Some(expected_repair_id.as_str()));
    assert_eq!(ptr_str(&payload, "/p061_startup_recovery/source_command_journal_id"), Some(journal_id.as_str()));
}

#[tokio::test]
async fn p082_r16_startup_requeue_exhausted_held_state_readback_in_notes() {
    let case = RecoveryRun::persisted().await;
    let run_id_str = case.id.to_string();
    let (_journal_id, work_item_id, exhausted_key) = seed_journal_and_invoke(
        &case,
        "r16",
        RecoveryJournalOrigin::McpRetry,
        Some("implement"),
        json!({
            "run_id": run_id_str,
            "stage_id": "implement",
            "stage_execution_id": "se-r16-prod",
            "p058_claimed": { "agent_execution_id": "ae-r16-prod" },
        }),
        RunningInvokeRow::StartedImplementation,
    )
    .await;
    startup_repairs::record(
        &case.pool,
        &exhausted_key,
        &run_id_str,
        "requeue_once",
        case.now,
        Some(r#"{"requeue_generation":1,"max_requeue_generation":1}"#),
    )
    .await
    .expect("record consumed generation 1");

    assert_eq!(case.restart_after_seconds(5).await.unwrap(), 0);
    let readbacks = case.readbacks().await;
    let r16 = find_scenario(&readbacks, "P082-R16").expect("P082-R16 held row");
    assert_text_fields!(
        r16,
        "scenario_status" => "held",
        "recovery_reason_code" => recovery_matrix::REASON_STARTUP_REQUEUE_EXHAUSTED,
        "recovery_decision" => "wait",
    );
    assert!(is_non_null_field(r16, "recovery_operator_message"));
    assert_eq!(ptr_bool(r16, "/recovery_startup_repair_summary/replayed"), Some(true));
    assert_eq!(ptr_i64(r16, "/recovery_startup_repair_summary/max_requeue_generation"), Some(1));
    assert_eq!(work_status(&case.pool, &work_item_id).await.unwrap(), "failed");

    let notes_json = repair_notes_json(&case.pool, &exhausted_key).await;
    assert_eq!(ptr_str(&notes_json, "/p082_recovery_matrix_readback/scenario_id"), Some("P082-R16"));
    let wp = work_payload_json(&case.pool, &work_item_id).await;
    assert!(wp.get("p082_r16_held").is_none());
}

#[tokio::test]
async fn p082_r17_cancelled_provider_late_output_accessor_reads_readback() {
    let case = RecoveryRun::persisted().await;
    let stage_exec_id = format!("se-r17-{}", case.id);
    let readback = recovery_matrix::set_readback_late_output_settlement(
        recovery_matrix::build_readback_v1(
            "P082-R17",
            "repaired",
            "no_mutation",
            recovery_matrix::REASON_CANCELLED_PROVIDER_LATE_OUTPUT_IGNORED,
            "Late output from cancelled provider session ignored; active projection unchanged.",
            "session_generations, session_events, artifact_source_generation_claims, work_items",
            "sessions, artifact_contracts, work_items",
            &stage_exec_id,
            Some("stage_executions.recovery_snapshot_json.p082_recovery_matrix_readback"),
            "valid",
            &case.now.to_rfc3339(),
        ),
        late_output_settlement("r17", "sg-r17-cancelled", "sg-r17-active", "closed", true),
    );
    insert_stage_rb(&case, &stage_exec_id, "cancelled", readback).await;

    let readbacks = case.readbacks().await;
    assert_eq!(readbacks.len(), 1);
    let row = &readbacks[0];
    assert_text_fields!(
        row,
        "scenario_id" => "P082-R17",
        "recovery_reason_code" => recovery_matrix::REASON_CANCELLED_PROVIDER_LATE_OUTPUT_IGNORED,
    );
    assert_eq!(ptr_bool(row, "/recovery_late_output_settlement/active_projection_changed"), Some(false));
    assert_eq!(ptr_bool(row, "/recovery_late_output_settlement/cancelled_provider_session"), Some(true));
    let terminal = ptr_str(row, "/recovery_late_output_settlement/source_work_item_terminal_status").unwrap_or("");
    assert!(["completed", "failed"].contains(&terminal), "unexpected terminal status: {terminal}");
}

// ── P082-R01 / R15 / R16 startup requeue integration ─────────────────────────

#[tokio::test]
async fn p117_startup_requeue_rejects_an_unrelated_repair_without_overwriting_it() {
    for different_owner in [true, false] {
        let case = RecoveryRun::persisted().await;
        let run = case.id.to_string();
        let journal = format!("cj-owner-{run}");
        let item = format!("wi-owner-{run}");
        let repair = format!("p082-requeue:{journal}:{item}:1");
        case.journal_command(&journal, RecoveryJournalOrigin::EngineInvoke, None)
            .await
            .expect("record command journal");
        let (owner, kind) = if different_owner {
            (domain::ids::RunId::new().to_string(), "p082_requeue_once")
        } else {
            (run, "unrelated")
        };
        startup_repairs::record(&case.pool, &repair, &owner, kind, case.now, Some("{}"))
            .await
            .expect("record unrelated repair");
        case.scheduled_invoke(&item, &journal)
            .await
            .expect("invoke");
        let result = work_items::requeue_running_invoke_agent_on_startup(
            &case.pool,
            case.now,
            "must_not_replay",
        )
        .await;
        let error = result.expect_err("recovery must reject a different repair owner");
        assert!(format!("{error:#}").contains("startup repair owner or kind mismatch"));
        let saved: (String, String, String, String) = sqlx::query_as(
            "SELECT s.run_id, s.repair_kind, s.notes, w.status FROM startup_repairs s
             CROSS JOIN work_items w WHERE s.id = $1 AND w.id = $2",
        )
        .bind(&repair)
        .bind(&item)
        .fetch_one(&case.pool)
        .await
        .unwrap();
        assert_eq!(
            saved,
            (owner, kind.to_owned(), "{}".into(), "running".into())
        );
    }
}

#[tokio::test]
async fn p082_r01_startup_requeue_integration_creates_idempotency_row() {
    let case = RecoveryRun::persisted().await;
    let journal_id = format!("cj-r01-integ-{}", case.id);
    let work_item_id = format!("wi-r01-integ-{}", case.id);
    case.journal_command(&journal_id, RecoveryJournalOrigin::EngineInvoke, None).await.expect("journal");
    case.scheduled_invoke(&work_item_id, &journal_id).await.expect("invoke");

    assert_eq!(
        work_items::requeue_running_invoke_agent_on_startup(&case.pool, case.now, "startup_requeue_integration_test")
            .await
            .expect("requeue"),
        1
    );
    let notes_json = repair_notes_json(&case.pool, &repair_key(&journal_id, &work_item_id)).await;
    let rb = notes_json.get("p082_recovery_matrix_readback").expect("readback in notes");
    assert_text_fields!(
        rb,
        "scenario_id" => "P082-R01",
        "recovery_reason_code" => recovery_matrix::REASON_STARTUP_REQUEUE_ONCE,
        "scenario_status" => "repaired",
    );
    assert_eq!(ptr_i64(rb, "/recovery_startup_repair_summary/requeue_generation"), Some(1));
    assert_eq!(ptr_i64(rb, "/recovery_startup_repair_summary/max_requeue_generation"), Some(1));
    let readbacks = case.readbacks().await;
    let r01 = find_scenario(&readbacks, "P082-R01").expect("P082-R01 row");
    assert_text_fields!(r01, "recovery_projection_integrity" => "valid");
}

#[tokio::test]
async fn p082_startup_requeue_uses_work_item_run_id_when_payload_run_id_is_tampered() {
    let now = Utc::now();
    let (pool, owner_run_id, owner_str, _payload_run_id, payload_str, owner_jid, _) =
        setup_tampered_run_owner(now, "cj").await;
    let wi_id = format!("wi-owner-{owner_str}");
    insert_running_invoke(
        &pool,
        &wi_id,
        &owner_str,
        json!({ "run_id": payload_str }).to_string(),
        &now.to_rfc3339(),
        RunningInvokeRow::Scheduled,
    )
    .await
    .expect("insert tampered invoke");

    assert_eq!(
        work_items::requeue_running_invoke_agent_on_startup(&pool, now, "startup_requeue_tampered_payload_run_id")
            .await
            .expect("requeue"),
        1
    );
    assert_eq!(count_repairs_for_run(&pool, &owner_str).await.unwrap(), 1);
    assert_eq!(count_repairs_for_run(&pool, &payload_str).await.unwrap(), 0);
    let readbacks = db::repos::p082_recovery_matrix::readbacks_for_run(&pool, owner_run_id).await.expect("readbacks");
    let r01 = find_scenario(&readbacks, "P082-R01").expect("P082-R01 row");
    assert_text_fields!(r01, "recovery_projection_integrity" => "tamper_detected");
    assert_eq!(
        ptr_str(r01, "/recovery_startup_repair_summary/source_command_journal_id"),
        Some(owner_jid.as_str())
    );
}

#[tokio::test]
async fn p082_r01_startup_requeue_crash_replay_requeues_same_generation() {
    let case = RecoveryRun::persisted().await;
    let journal_id = format!("cj-r16-integ-{}", case.id);
    let work_item_id = format!("wi-r16-integ-{}", case.id);
    case.journal_command(&journal_id, RecoveryJournalOrigin::EngineInvoke, None).await.expect("journal");
    case.scheduled_invoke(&work_item_id, &journal_id).await.expect("invoke");

    assert_eq!(
        work_items::requeue_running_invoke_agent_on_startup(&case.pool, case.now, "startup_requeue_first_pass")
            .await
            .unwrap(),
        1
    );
    sqlx::query("UPDATE work_items SET status = 'running', started_at = $1, completed_at = NULL, failed_at = NULL WHERE id = $2")
        .bind(case.now.to_rfc3339())
        .bind(&work_item_id)
        .execute(&case.pool)
        .await
        .expect("reset work item to running");
    assert_eq!(
        work_items::requeue_running_invoke_agent_on_startup(&case.pool, case.now, "startup_requeue_second_pass")
            .await
            .unwrap(),
        1
    );
    assert_eq!(work_status(&case.pool, &work_item_id).await.unwrap(), "pending");
    assert_eq!(count_repairs_for_run(&case.pool, &case.id.to_string()).await.unwrap(), 1);
    let readbacks = case.readbacks().await;
    let r01 = readbacks
        .iter()
        .find(|r| str_field(r, "recovery_reason_code") == Some(recovery_matrix::REASON_STARTUP_REQUEUE_ONCE))
        .expect("startup_requeue_once row");
    assert_text_fields!(r01, "scenario_status" => "repaired");
    assert!(readbacks.iter().all(|r| str_field(r, "recovery_reason_code") != Some(recovery_matrix::REASON_STARTUP_REQUEUE_EXHAUSTED)));
}

#[tokio::test]
async fn p082_r16_startup_requeue_exhausted_non_replay_holds_without_duplicating_work() {
    let case = RecoveryRun::persisted().await;
    let run_id_str = case.id.to_string();
    let journal_id = format!("cj-r16-non-replay-{run_id_str}");
    let work_item_id = format!("wi-r16-non-replay-{run_id_str}");
    case.journal_command(&journal_id, RecoveryJournalOrigin::EngineInvoke, None).await.expect("journal");
    startup_repairs::record(
        &case.pool,
        &repair_key(&journal_id, &work_item_id),
        &run_id_str,
        "p082_requeue_once",
        case.now,
        Some(r#"{"preexisting":true}"#),
    )
    .await
    .expect("seed preexisting repair");
    case.scheduled_invoke(&work_item_id, &journal_id).await.expect("invoke");

    assert_eq!(
        work_items::requeue_running_invoke_agent_on_startup(&case.pool, case.now, "startup_requeue_non_replay_duplicate")
            .await
            .unwrap(),
        0
    );
    assert_eq!(work_status(&case.pool, &work_item_id).await.unwrap(), "failed");
    let readbacks = case.readbacks().await;
    let r16 = readbacks
        .iter()
        .find(|r| str_field(r, "recovery_reason_code") == Some(recovery_matrix::REASON_STARTUP_REQUEUE_EXHAUSTED))
        .expect("startup_requeue_exhausted row");
    assert_text_fields!(r16, "scenario_status" => "held");
}

// ── P082 metrics & gate harness contract ─────────────────────────────────────

#[tokio::test]
async fn p082_r16_metric_emitted_on_startup_requeue_exhausted() {
    let case = RecoveryRun::persisted().await;
    let run_id_str = case.id.to_string();
    let journal_id = format!("cj-r16-metric-{run_id_str}");
    let work_item_id = format!("wi-r16-metric-{run_id_str}");
    case.journal_command(&journal_id, RecoveryJournalOrigin::EngineInvoke, None).await.expect("journal");
    case.scheduled_invoke(&work_item_id, &journal_id).await.expect("invoke");

    let before_r01 = db::metrics::get_counter_with_label("p082_recovery_idempotency_replay_total", "P082-R01:startup_requeue_once");
    work_items::requeue_running_invoke_agent_on_startup(&case.pool, case.now, "metric_test").await.expect("first requeue");
    assert!(db::metrics::get_counter_with_label("p082_recovery_idempotency_replay_total", "P082-R01:startup_requeue_once") > before_r01);

    sqlx::query("UPDATE work_items SET status = 'running', payload_json = $1 WHERE id = $2")
        .bind(json!({ "run_id": run_id_str, "journal_id": journal_id }).to_string())
        .bind(&work_item_id)
        .execute(&case.pool)
        .await
        .expect("reset work item");
    sqlx::query("UPDATE startup_repairs SET notes = $1 WHERE id = $2")
        .bind(r#"{"requeue_generation":1,"max_requeue_generation":1}"#)
        .bind(repair_key(&journal_id, &work_item_id))
        .execute(&case.pool)
        .await
        .expect("replace notes");

    let before_r16 = db::metrics::get_counter_with_label("p082_recovery_idempotency_replay_total", "P082-R16:startup_requeue_exhausted");
    work_items::requeue_running_invoke_agent_on_startup(&case.pool, case.now, "metric_test_second").await.expect("second requeue");
    assert!(db::metrics::get_counter_with_label("p082_recovery_idempotency_replay_total", "P082-R16:startup_requeue_exhausted") > before_r16);
}

#[tokio::test]
async fn p082_required_matrix_metrics_are_emitted_from_readback_accessor() {
    let case = RecoveryRun::persisted().await;
    let run_id_str = case.id.to_string();
    let rb = recovery_matrix::build_readback_v1(
        "P082-R02",
        "rejected",
        "no_mutation",
        recovery_matrix::REASON_INVALID_STAGE_FOR_RETRY,
        "Rejected before mutation.",
        "command_journal",
        "command_journal",
        "p082-metric-journal",
        Some("command_journal.error.p082_recovery_matrix_readback"),
        "valid",
        &case.now.to_rfc3339(),
    );
    let envelope = recovery_matrix::build_rejected_command_error_envelope(
        recovery_matrix::REASON_INVALID_STAGE_FOR_RETRY,
        "RetryStage",
        "Rejected before mutation.",
        rb,
    );
    record_cmd_raw(
        &case.pool,
        "p082-metric-journal",
        "RetryStage",
        r#"{"run_id":"metric-run"}"#,
        &run_id_str,
        case.now,
        Some("operator"),
        "runs.retry",
    )
    .await;
    fail_cmd(&case.pool, "p082-metric-journal", case.now, &envelope).await;

    let before_gate = db::metrics::get_counter_with_label("p082_recovery_matrix_gate_result_total", "P082-R02:rejected");
    assert_eq!(case.readbacks_expecting("readbacks_for_run").await.len(), 1);
    assert!(db::metrics::get_gauge("p082_recovery_matrix_rows_with_db_engine_readback_coverage_percent").unwrap_or(0) > 0);
    assert!(db::metrics::get_p082_recovery_state_age_seconds_for("P082-R02", recovery_matrix::REASON_INVALID_STAGE_FOR_RETRY).is_some());
    assert_eq!(db::metrics::get_counter_with_label("p082_recovery_matrix_gate_result_total", "P082-R02:rejected"), before_gate);
}

#[test]
fn p082_gate_harness_emits_gate_result_per_scenario_assertion() {
    let repo_root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let gate_script = std::fs::read_to_string(repo_root.join("scripts/test-gate.sh")).expect("read scripts/test-gate.sh");
    let p082_block = &gate_script[gate_script.find("proposal-082|p082)").expect("proposal-082 block")..];
    for required in [
        "p082_emit_gate_result_metric",
        "p082_emit_gate_results_from_cargo_output",
        "p082_emit_interrupted_gate_results",
        "p082_recovery_matrix_gate_result_total{scenario_id=\"%s\",status=\"%s\"} 1",
        "\"ok\": \"passed\"",
        "\"FAILED\": \"failed\"",
        "\"ignored\": \"interrupted\"",
        "trap p082_emit_interrupted_gate_results EXIT",
    ] {
        assert!(p082_block.contains(required), "missing gate-result fragment: {required}");
    }
    for scenario_id in domain::recovery_matrix::SCENARIO_IDS {
        assert!(p082_block.contains(scenario_id), "missing scenario coverage: {scenario_id}");
    }
}

// ── P082-R05: Xcode grace, durable repair, pre-session, owner fallback ───────

#[tokio::test]
async fn p082_r05_xcode_payload_claude_default_not_standard_stale_within_grace() {
    let case = RecoveryRun::persisted().await;
    case.xcode_payload_session("r05-xc", case.now - Duration::minutes(4)).await.expect("xcode session");
    let readbacks = case.readbacks().await;
    assert!(find_scenario(&readbacks, "P082-R05").is_none());
}

#[tokio::test]
async fn p082_r05_durable_readback_persists_after_stale_startup_repair() {
    let case = RecoveryRun::persisted().await;
    let wi_id = case.xcode_payload_session("r05-dur", case.now - Duration::minutes(13)).await.expect("xcode session");
    assert_eq!(run_stale_session_requeue(&case.pool, case.now, "p082_r05_durable_test").await, 1);

    let payload = work_payload_json(&case.pool, &wi_id).await;
    let rb = payload.pointer("/p061_startup_recovery/p082_recovery_matrix_readback").expect("payload readback");
    assert_text_fields!(
        rb,
        "scenario_id" => "P082-R05",
        "scenario_status" => "repaired",
        "source_json_key" => "work_items.payload_json.p061_startup_recovery",
    );
    assert!(recovery_matrix::validate_readback_v1_shape(rb));

    let readbacks = case.readbacks().await;
    let r05 = find_scenario(&readbacks, "P082-R05").expect("P082-R05 row");
    assert_text_fields!(r05, "scenario_status" => "repaired", "recovery_reason_code" => recovery_matrix::REASON_STARTUP_STALLED);
    assert_xcode_msg(r05, "P082-R05 durable");
}

#[tokio::test]
async fn p082_r05_pre_session_repair_uses_work_item_payload_owner() {
    let case = RecoveryRun::persisted().await;
    let started_at = case.now - Duration::minutes(5);
    let run_id_str = case.id.to_string();
    let journal_id = format!("cj-r05-pre-session-{run_id_str}");
    let ae_id = format!("ae-r05-pre-session-{run_id_str}");
    let wi_id = format!("wi-r05-pre-session-{run_id_str}");
    case.journal_command(&journal_id, RecoveryJournalOrigin::McpStart, None).await.expect("journal");
    insert_agent_exec(&case.pool, &ae_id, "agent-r05-pre-session", &started_at.to_rfc3339()).await;
    insert_running_invoke(
        &case.pool,
        &wi_id,
        &run_id_str,
        json!({
            "run_id": run_id_str,
            "stage_id": "implement",
            "journal_id": journal_id,
            "p058_claimed": { "agent_execution_id": ae_id },
        })
        .to_string(),
        &started_at.to_rfc3339(),
        RunningInvokeRow::Started,
    )
    .await
    .expect("insert pre-session invoke");

    assert_eq!(run_pre_session_requeue(&case.pool, case.now, "startup_repair_stale_acp_pre_session_startup").await, 1);
    let payload = work_payload_json(&case.pool, &wi_id).await;
    assert_eq!(ptr_str(&payload, "/p061_startup_recovery/reason"), Some("startup_repair_stale_acp_pre_session_startup"));
    let rb = payload.pointer("/p061_startup_recovery/p082_recovery_matrix_readback").expect("readback");
    assert_text_fields!(
        rb,
        "scenario_id" => "P082-R05",
        "source_json_key" => "work_items.payload_json.p061_startup_recovery",
    );
    assert!(recovery_matrix::validate_readback_v1_shape(rb));

    let readbacks = case.readbacks().await;
    assert!(readbacks.iter().any(|r| {
        str_field(r, "scenario_id") == Some("P082-R05") && str_field(r, "source_identifier") == Some(wi_id.as_str())
    }));
}

#[tokio::test]
async fn p082_stale_pre_session_requeue_uses_work_item_run_id_when_payload_run_id_is_tampered() {
    let now = Utc::now();
    let started_at = now - Duration::minutes(15);
    let (pool, _owner_run_id, owner_str, payload_run_id, payload_str, owner_jid, _) =
        setup_tampered_run_owner(now, "cj-r05").await;
    let ae_id = format!("ae-r05-owner-{owner_str}");
    let wi_id = format!("wi-r05-owner-{owner_str}");
    insert_agent_exec(&pool, &ae_id, "agent-r05-owner", &started_at.to_rfc3339()).await;
    insert_running_invoke(
        &pool,
        &wi_id,
        &owner_str,
        json!({ "run_id": payload_str, "p058_claimed": { "agent_execution_id": ae_id } }).to_string(),
        &started_at.to_rfc3339(),
        RunningInvokeRow::Started,
    )
    .await
    .expect("insert tampered pre-session invoke");

    assert_eq!(run_pre_session_requeue(&pool, now, "startup_repair_stale_acp_pre_session_startup").await, 1);
    let payload = work_payload_json(&pool, &wi_id).await;
    let rb = payload.pointer("/p061_startup_recovery/p082_recovery_matrix_readback").expect("P082-R05 readback");
    assert_text_fields!(rb, "recovery_projection_integrity" => "tamper_detected");
    assert_eq!(ptr_str(rb, "/recovery_startup_repair_summary/source_command_journal_id"), Some(owner_jid.as_str()));

    let payload_readbacks = db::repos::p082_recovery_matrix::readbacks_for_run(&pool, payload_run_id).await.expect("readbacks");
    assert!(payload_readbacks.iter().all(|r| str_field(r, "source_identifier") != Some(wi_id.as_str())));
}

// ── P082-R15: remaining durable write crash boundaries ───────────────────────

#[tokio::test]
async fn p082_r15_crash_after_session_invalidation_before_idempotency_row_recovers() {
    let case = RecoveryRun::persisted().await;
    let run_id_str = case.id.to_string();
    let _ = seed_journal_and_invoke(
        &case,
        "r15-si",
        RecoveryJournalOrigin::McpStart,
        None,
        json!({
            "run_id": run_id_str,
            "stage_id": "implement",
            "stage_execution_id": "se-r15-si",
            "source_command_journal_id": format!("cj-r15-si-{run_id_str}"),
        }),
        RunningInvokeRow::StartedImplementation,
    )
    .await;
    assert_eq!(count_repairs_for_run(&case.pool, &run_id_str).await.unwrap(), 0);
    assert_eq!(case.restart_after_seconds(5).await.unwrap(), 1);
    assert_eq!(count_repairs_for_run(&case.pool, &run_id_str).await.unwrap(), 1);
    assert_eq!(case.restart_after_seconds(10).await.unwrap(), 0);
}

#[tokio::test]
async fn p082_r15_crash_after_work_item_status_mutation_is_idempotent() {
    let case = RecoveryRun::persisted().await;
    let run_id_str = case.id.to_string();
    let journal_id = format!("cj-r15-wim-{run_id_str}");
    let work_item_id = format!("wi-r15-wim-{run_id_str}");
    let repair_id = repair_key(&journal_id, &work_item_id);
    case.journal_command(&journal_id, RecoveryJournalOrigin::McpStart, None).await.expect("journal");
    insert_pending_invoke(
        &case.pool,
        &work_item_id,
        &run_id_str,
        &json!({
            "run_id": run_id_str,
            "stage_id": "implement",
            "stage_execution_id": "se-r15-wim",
            "source_command_journal_id": journal_id,
        })
        .to_string(),
        &case.now.to_rfc3339(),
        &case.now.to_rfc3339(),
    )
    .await;
    startup_repairs::record(&case.pool, &repair_id, &run_id_str, "p082_requeue_once", case.now + Duration::seconds(5), None)
        .await
        .expect("insert repair without notes");

    assert_eq!(case.restart_after_seconds(10).await.unwrap(), 0);
    assert_eq!(count_repairs_for_key(&case.pool, &repair_id).await.unwrap(), 1);
    assert_eq!(query_count(&case.pool, "SELECT COUNT(*) FROM work_items WHERE run_id = $1", &run_id_str).await, 1);
}

#[tokio::test]
async fn p082_r15_crash_after_command_journal_error_settlement_readback_derives_correctly() {
    let case = RecoveryRun::persisted().await;
    let journal_id = format!("cj-r15-cje-{}", case.id);
    let readback = recovery_matrix::build_readback_v1(
        "P082-R02",
        "rejected",
        "no_mutation",
        recovery_matrix::REASON_INVALID_STAGE_FOR_RETRY,
        "Stage is not retryable; retry rejected before mutation.",
        "command_journal, stages",
        "command_journal, stage_executions",
        &journal_id,
        Some("command_journal.error.p082_recovery_matrix_readback"),
        "valid",
        &case.now.to_rfc3339(),
    );
    let envelope = recovery_matrix::build_rejected_command_error_envelope(
        recovery_matrix::REASON_INVALID_STAGE_FOR_RETRY,
        "RetryStage",
        "Stage retry rejected: stage is in a non-retryable status.",
        readback,
    );
    case.journal_command(&journal_id, RecoveryJournalOrigin::McpRetry, Some("implement")).await.expect("journal");
    sqlx::query("UPDATE command_journal SET result_status = 'rejected', error = $1, completed_at = $2 WHERE id = $3")
        .bind(&envelope)
        .bind(case.now.to_rfc3339())
        .bind(&journal_id)
        .execute(&case.pool)
        .await
        .expect("set rejected envelope");
    assert_readbacks_idempotent(&case, "P082-R02", recovery_matrix::REASON_INVALID_STAGE_FOR_RETRY).await;
}

#[tokio::test]
async fn p082_r15_crash_after_cancellation_settlement_log_update_readback_accessible() {
    let case = RecoveryRun::persisted().await;
    let run_id_str = case.id.to_string();
    let ts = case.now.to_rfc3339();
    let r11 = recovery_matrix::build_readback_v1(
        "P082-R11",
        "cancelled",
        "cancel",
        recovery_matrix::REASON_CANCEL_ACTIVE_STAGE_REQUESTED,
        "Run cancellation requested while an active stage was running.",
        "runs, work_items, session_generations",
        "runs",
        &run_id_str,
        Some("runs.cancellation_settlement_log.p082_recovery_matrix_readback"),
        "valid",
        &ts,
    );
    let log = json!([{ "action_id": format!("cancel-action-{run_id_str}"), "settled_at": ts, "p082_recovery_matrix_readback": r11 }]).to_string();
    case.set_cancellation_log(&log).await.expect("set cancellation log");
    assert_readbacks_idempotent(&case, "P082-R11", recovery_matrix::REASON_CANCEL_ACTIVE_STAGE_REQUESTED).await;
}

#[tokio::test]
async fn p082_r15_crash_after_side_effect_hold_recording_blocks_retry() {
    let case = RecoveryRun::persisted().await;
    let run_id_str = case.id.to_string();
    insert_prepared_side_effect(
        &case.pool,
        &format!("se-r15-hold-{run_id_str}"),
        &run_id_str,
        &format!("idem-key-r15-hold-{run_id_str}"),
        "fp-r15-hold",
        &case.now.to_rfc3339(),
    )
    .await;
    let u1 = side_effects::list_unresolved_for_run(&case.pool, &run_id_str).await.expect("first read");
    assert_eq!(u1.len(), 1);
    assert_eq!(u1[0].run_id.to_string(), run_id_str);
    let u2 = side_effects::list_unresolved_for_run(&case.pool, &run_id_str).await.expect("second read");
    assert_eq!(u1.len(), u2.len());
}

#[tokio::test]
async fn p082_r15_crash_after_readback_projection_write_no_duplicate_rows() {
    let case = RecoveryRun::persisted().await;
    let run_id_str = case.id.to_string();
    let journal_id = format!("cj-r15-rpw-{run_id_str}");
    let work_item_id = format!("wi-r15-rpw-{run_id_str}");
    let repair_id = repair_key(&journal_id, &work_item_id);
    case.journal_command(&journal_id, RecoveryJournalOrigin::McpStart, None).await.expect("journal");
    let r01 = case.first_invoke_readback(&repair_id, &work_item_id, &journal_id);
    case.record_readback_notes(&repair_id, "p082_requeue_once", case.now + Duration::seconds(5), RepairNotes::Readback(r01))
        .await
        .expect("insert complete readback");
    insert_pending_invoke(
        &case.pool,
        &work_item_id,
        &run_id_str,
        &json!({
            "run_id": run_id_str,
            "stage_id": "implement",
            "stage_execution_id": "se-r15-rpw",
            "source_command_journal_id": journal_id,
            "p061_startup_recovery": {
                "startup_repair_id": repair_id,
                "requeue_generation": 1,
                "source_work_item_id": work_item_id,
            },
        })
        .to_string(),
        &case.now.to_rfc3339(),
        &(case.now + Duration::seconds(5)).to_rfc3339(),
    )
    .await;

    let readbacks1 = case.readbacks_expecting("first read").await;
    assert_eq!(readbacks1.len(), 1);
    assert_text_fields!(readbacks1[0], "scenario_id" => "P082-R01");
    assert_eq!(case.restart_after_seconds(10).await.unwrap(), 0);
    let readbacks2 = case.readbacks_expecting("second read").await;
    assert_eq!(readbacks1.len(), readbacks2.len());
}

// ── P082-R05 / R16 regressions & constants ───────────────────────────────────

#[tokio::test]
async fn p082_r05_repair_writes_real_source_command_journal_id_and_requeue_generation_1() {
    let case = RecoveryRun::persisted().await;
    let started_at = case.now - Duration::minutes(5);
    let run_id_str = case.id.to_string();
    let foreign_run_id = RunId::new().to_string();
    insert_test_run(&case.pool, &foreign_run_id, &case.now.to_rfc3339()).await;

    let journal_id = format!("cj-r05-real-{run_id_str}");
    case.journal_command(&journal_id, RecoveryJournalOrigin::McpStart, None).await.expect("journal");
    let foreign_jid = format!("cj-r05-foreign-{foreign_run_id}");
    record_recovery_journal(
        &case.pool,
        &foreign_jid,
        &foreign_run_id,
        case.now,
        &json!({ "run_id": foreign_run_id }).to_string(),
        RecoveryJournalOrigin::McpStart,
    )
    .await
    .expect("foreign journal");

    let ae_id = format!("ae-r05-real-{run_id_str}");
    let wi_id = format!("wi-r05-real-{run_id_str}");
    RunningSession {
        agent: "agent-r05",
        execution: &ae_id,
        lineage: &format!("lineage-r05-real-{run_id_str}"),
        generation: &format!("gen-r05-real-{run_id_str}"),
        invocation_owner: &wi_id,
        binding: "binding-r05-real",
        provider: "claude",
        model: "default",
    }
    .insert(&case.pool, &run_id_str, &started_at.to_rfc3339())
    .await;
    insert_running_invoke(
        &case.pool,
        &wi_id,
        &run_id_str,
        json!({
            "run_id": run_id_str,
            "source_command_journal_id": foreign_jid,
            "stage_id": "implement",
            "p058_claimed": { "agent_execution_id": ae_id },
        })
        .to_string(),
        &started_at.to_rfc3339(),
        RunningInvokeRow::Started,
    )
    .await
    .expect("insert running work item");

    assert_eq!(run_stale_session_requeue(&case.pool, case.now, "p082_r05_real_cj_test").await, 1);
    let payload = work_payload_json(&case.pool, &wi_id).await;
    let summary = payload
        .pointer("/p082_recovery_matrix_readback/recovery_startup_repair_summary")
        .or_else(|| payload.pointer("/p061_startup_recovery/p082_recovery_matrix_readback/recovery_startup_repair_summary"))
        .expect("summary must be present");
    assert_eq!(str_field(summary, "source_command_journal_id"), Some(journal_id.as_str()));
    assert_eq!(
        ptr_str(&payload, "/p061_startup_recovery/p082_recovery_matrix_readback/recovery_projection_integrity"),
        Some("tamper_detected")
    );
    assert_eq!(summary.get("requeue_generation").and_then(Value::as_i64), Some(1));
}

#[tokio::test]
async fn p082_r16_exhausted_hold_not_classified_as_r15_crash_resume() {
    let case = RecoveryRun::unpersisted().await;
    let run_id_str = case.id.to_string();
    let journal_id = format!("cj-r16-notr15-{run_id_str}");
    let work_item_id = format!("wi-r16-notr15-{run_id_str}");
    let repair_id = repair_key(&journal_id, &work_item_id);
    let ts = case.now.to_rfc3339();
    let summary = startup_summary(&repair_id, &work_item_id, &journal_id, true, &ts, "global");
    let rb = recovery_matrix::set_readback_startup_repair(
        recovery_matrix::build_readback_v1(
            "P082-R16",
            "held",
            "wait",
            recovery_matrix::REASON_STARTUP_REQUEUE_EXHAUSTED,
            "Startup requeue generation 1 was already consumed; no duplicate work was enqueued.",
            "startup_repairs, work_items",
            "startup_repairs, work_items",
            &repair_id,
            Some("startup_repairs.notes.p082_recovery_matrix_readback"),
            "valid",
            &ts,
        ),
        summary,
        Some("Startup requeue exhausted. Use existing recovery inspection or cancellation paths."),
    );
    case.record_readback_notes(&repair_id, "p082_requeue_once", case.now, RepairNotes::Readback(rb))
        .await
        .expect("insert R16 row");

    let readbacks = case.readbacks().await;
    assert!(find_scenario(&readbacks, "P082-R15").is_none());
    let r16 = find_scenario(&readbacks, "P082-R16").expect("R16 row");
    assert_text_fields!(
        r16,
        "scenario_status" => "held",
        "recovery_reason_code" => recovery_matrix::REASON_STARTUP_REQUEUE_EXHAUSTED,
    );
    assert_eq!(ptr_bool(r16, "/recovery_startup_repair_summary/replayed"), Some(true));
}

#[tokio::test]
async fn p082_r01_startup_requeue_constants_are_defined() {
    assert_eq!(recovery_matrix::REASON_STARTUP_REQUEUE_ONCE, "startup_requeue_once");
    assert_eq!(recovery_matrix::REASON_STARTUP_REQUEUE_EXHAUSTED, "startup_requeue_exhausted");
}
