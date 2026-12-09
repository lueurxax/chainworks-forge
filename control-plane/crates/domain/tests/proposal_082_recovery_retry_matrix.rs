//! P082 domain contract proof. Native storage/restart and execution proof stay in DB/engine.
use domain::recovery_matrix as rm;
use serde_json::{json, Value};

const NOW: &str = "2026-05-21T00:00:00Z";
const STARTUP: &str = "startup_repairs.notes.p082_recovery_matrix_readback";
const COMMAND: &str = "command_journal.error.p082_recovery_matrix_readback";
const WORK: &str = "work_items.payload_json.p061_startup_recovery";
const STAGE: &str = "stage_executions.recovery_snapshot_json.p082_recovery_matrix_readback";
const SESSION: &str = "session_events.details_json.p082_recovery_matrix_readback";
const CANCEL: &str = "runs.cancellation_settlement_log.p082_recovery_matrix_readback";
const MEDIATION: &str =
    "lead_conflict_mediations.validation_errors_json.p082_recovery_matrix_readback";

type Contract = (
    &'static str,
    &'static str,
    &'static str,
    &'static str,
    &'static str,
    &'static str,
);
// These independent literals freeze each row's public status, route, reason and storage owner.
const CONTRACTS: &[Contract] = &[
    ("P082-R01", "repaired", "retry", "startup_requeue_once", "startup_repairs, work_items, command_journal", STARTUP),
    ("P082-R02", "rejected", "no_mutation", "invalid_stage_for_retry", "command_journal, stages", COMMAND),
    ("P082-R03", "repaired", "no_mutation", "ignored_late_outputs", "stage_executions, agent_executions", STAGE),
    ("P082-R04", "held", "inspect_duplicate_owner", "duplicate_owner_repaired", "session_lineages, session_generations, session_events, work_items", SESSION),
    ("P082-R05", "pending", "wait", "startup_stalled", "work_items, session_generations, session_events, startup_recovery_readbacks", WORK),
    ("P082-R06", "repaired", "retry", "stale_repaired", "work_items, startup_repairs", WORK),
    ("P082-R07", "held", "reconcile_side_effects", "requires_effect_reconciliation", "side_effects, command_journal", COMMAND),
    ("P082-R08", "rejected", "no_mutation", "valid_identifier_guidance", "command_journal", COMMAND),
    ("P082-R09", "pending", "operator_approval_required", "approval_pending_operator_action_required", "approvals, approval_inbox, stage_executions", STAGE),
    ("P082-R10", "rejected", "inspect_duplicate_owner", "duplicate_mediation_owner_rejected", "lead_conflict_mediations, lead_mediation_confirmations, workflow_conflicts, agent_executions", MEDIATION),
    ("P082-R11", "cancelled", "cancel", "cancel_active_stage_requested", "runs, work_items, retry_stage_execution_authorities, session_generations, session_events", CANCEL),
    ("P082-R12", "cancelled", "cancel", "cancel_pending_approval_expired", "runs, approvals, approval_inbox", CANCEL),
    ("P082-R13", "held", "reconcile_side_effects", "cancel_side_effect_reconciliation_required", "runs, side_effects, side_effect_attempts, side_effect_settlements", CANCEL),
    ("P082-R14", "cancelled", "cancel", "cancel_startup_repair_converged", "runs, startup_repairs, work_items, session_generations", CANCEL),
    ("P082-R15", "repaired", "retry", "repair_crash_resume_idempotent", "startup_repairs, work_items, command_journal", STARTUP),
    ("P082-R16", "held", "wait", "startup_requeue_exhausted", "startup_repairs, work_items", STARTUP),
    ("P082-R17", "repaired", "no_mutation", "cancelled_provider_late_output_ignored", "stage_executions, agent_executions", STAGE),
];

fn base(case: &Contract) -> Value {
    let (id, status, decision, reason, owner, key) = *case;
    let source = if matches!(id, "P082-R01" | "P082-R15" | "P082-R16") {
        "p082-requeue:cj-001:wi-001:1"
    } else {
        id
    };
    rm::build_readback_v1(
        id,
        status,
        decision,
        reason,
        "Use the existing approval or cancellation recovery path.",
        owner,
        "contract_repository",
        source,
        Some(key),
        "valid",
        NOW,
    )
}

fn contract(index: usize) -> Value {
    let case = &CONTRACTS[index];
    let rb = base(case);
    match case.0 {
        "P082-R01" | "P082-R05" | "P082-R14" | "P082-R15" | "P082-R16" => {
            let xcode = case.0 == "P082-R05";
            let replayed = matches!(case.0, "P082-R14" | "P082-R15" | "P082-R16");
            rm::set_readback_startup_repair(rb, rm::build_startup_repair_summary(
                "p082-requeue:cj-001:wi-001:1", "wi-001", "cj-001", 1, 1, replayed,
                if xcode { 720_000 } else { 60_000 }, NOW, xcode, xcode.then_some(NOW),
                if case.0 == "P082-R14" { "run" } else { "global" },
            ), Some("Inspect recovery: Xcode grace or startup requeue exhausted; cancellation uses the existing repair key."))
        }
        "P082-R03" | "P082-R17" => rm::set_readback_late_output_settlement(
            rb,
            rm::build_late_output_settlement(
                "ae-003",
                "wi-003",
                "sg-old",
                "sg-active",
                if case.0 == "P082-R17" {
                    "closed"
                } else {
                    "superseded"
                },
                "ignored",
                if case.0 == "P082-R17" { 1 } else { 3 },
                if case.0 == "P082-R17" {
                    "failed"
                } else {
                    "completed"
                },
                case.0 == "P082-R17",
            ),
        ),
        "P082-R07" | "P082-R13" => rm::set_readback_side_effect_hold(
            rb,
            "unresolved_side_effect_entries",
            "Retry blocked: reconcile unresolved side-effect ledger entries.",
        ),
        "P082-R08" => rm::set_readback_identifier_guidance(
            rb,
            rm::build_retry_identifier_guidance(
                "RetryAgentExecution",
                "some-stale-uuid",
                "stage_execution_uuid",
                "stage_execution_uuid",
                &["latest-stage-exec-uuid"],
            ),
        ),
        _ => rb,
    }
}

fn assert_contract(index: usize) {
    let (id, status, decision, reason, owner, key) = CONTRACTS[index];
    let rb = contract(index);
    assert_eq!(rb["schema_version"], "p082_recovery_matrix_readback_v1");
    for (field, expected) in [
        ("scenario_id", id),
        ("scenario_status", status),
        ("recovery_decision", decision),
        ("recovery_reason_code", reason),
        ("source_table", owner),
        ("source_json_key", key),
        ("recovery_projection_integrity", "valid"),
    ] {
        assert_eq!(rb[field], expected, "{id}: {field}");
    }
    assert!(rb["recovery_next_action"]
        .as_str()
        .unwrap()
        .contains("approval"));
    assert!(rb["recovery_next_action"]
        .as_str()
        .unwrap()
        .contains("cancellation"));
    assert!(rm::validate_readback_v1_shape(&rb), "{id}: {rb}");
    let envelope = rm::build_rejected_command_error_envelope(
        reason,
        "RetryStage",
        "Inspect recovery without a new mutation.",
        rb.clone(),
    );
    let parsed = rm::parse_command_journal_error_envelope(&envelope).expect(id);
    assert_eq!(parsed["reason_code"], reason);
    assert_eq!(parsed["p082_recovery_matrix_readback"], rb);
    if matches!(id, "P082-R07" | "P082-R13") {
        assert!(!rb["recovery_side_effect_blocking_status"].is_null());
        assert!(!rb["recovery_operator_message"].is_null());
        assert_ne!(rb["recovery_decision"], "retry");
        assert!(rb["recovery_operator_message"]
            .as_str()
            .unwrap()
            .contains("side-effect"));
    }
    if matches!(
        id,
        "P082-R01" | "P082-R05" | "P082-R14" | "P082-R15" | "P082-R16"
    ) {
        assert_eq!(
            rb["recovery_startup_repair_summary"]["max_requeue_generation"],
            1
        );
        assert_eq!(
            rb["recovery_startup_repair_summary"]["requeue_generation"],
            1
        );
        assert_eq!(
            rb["recovery_startup_repair_summary"]["replayed"],
            matches!(id, "P082-R14" | "P082-R15" | "P082-R16")
        );
    }
    if id == "P082-R05" {
        assert_eq!(
            rb["recovery_startup_repair_summary"]["xcode_required"],
            true
        );
        assert!(!rb["recovery_operator_message"].is_null());
    }
}

// Separate selectors retain per-scenario gate telemetry; each executes its row's domain contract.
#[test]
fn p082_r01_contract() {
    assert_contract(0);
}
#[test]
fn p082_r02_contract() {
    assert_contract(1);
}
#[test]
fn p082_r03_contract() {
    assert_contract(2);
}
#[test]
fn p082_r04_contract() {
    assert_contract(3);
}
#[test]
fn p082_r05_contract() {
    assert_contract(4);
}
#[test]
fn p082_r06_contract() {
    assert_contract(5);
}
#[test]
fn p082_r07_contract() {
    assert_contract(6);
}
#[test]
fn p082_r08_contract() {
    assert_contract(7);
}
#[test]
fn p082_r09_contract() {
    assert_contract(8);
}
#[test]
fn p082_r10_contract() {
    assert_contract(9);
}
#[test]
fn p082_r11_contract() {
    assert_contract(10);
}
#[test]
fn p082_r12_contract() {
    assert_contract(11);
}
#[test]
fn p082_r13_contract() {
    assert_contract(12);
}
#[test]
fn p082_r14_contract() {
    assert_contract(13);
}
#[test]
fn p082_r15_contract() {
    assert_contract(14);
}
#[test]
fn p082_r16_contract() {
    assert_contract(15);
}
#[test]
fn p082_r17_contract() {
    assert_contract(16);
}

#[test]
fn p082_frozen_wire_vocabulary() {
    assert_eq!(
        CONTRACTS.iter().map(|case| case.0).collect::<Vec<_>>(),
        rm::SCENARIO_IDS
    );
    for (actual, expected) in [
        (rm::SCHEMA_READBACK_V1, "p082_recovery_matrix_readback_v1"),
        (
            rm::SCHEMA_REJECTED_COMMAND_ERROR_V1,
            "p082_rejected_command_error_v1",
        ),
        (
            rm::SCHEMA_RETRY_IDENTIFIER_GUIDANCE_V1,
            "p082_retry_identifier_guidance_v1",
        ),
        (
            rm::SCHEMA_LATE_OUTPUT_SETTLEMENT_V1,
            "p082_late_output_settlement_v1",
        ),
        (
            rm::SCHEMA_STARTUP_REPAIR_SUMMARY_V1,
            "p082_startup_repair_summary_v1",
        ),
        (rm::REASON_STARTUP_REQUEUE_ONCE, "startup_requeue_once"),
        (
            rm::REASON_STARTUP_REQUEUE_EXHAUSTED,
            "startup_requeue_exhausted",
        ),
    ] {
        assert_eq!(actual, expected);
    }
    for expected in [
        "resume_claim_status",
        "startup_requeue_once",
        "startup_requeue_exhausted",
        "invalid_stage_for_retry",
        "ignored_late_outputs",
        "duplicate_owner_repaired",
        "startup_stalled",
        "stale_repaired",
        "needs_effect_reconciliation",
        "requires_effect_reconciliation",
        "valid_identifier_guidance",
        "approval_pending_operator_action_required",
        "duplicate_mediation_owner_rejected",
        "cancel_active_stage_requested",
        "cancel_pending_approval_preserved",
        "cancel_pending_approval_expired",
        "cancel_side_effect_reconciliation_required",
        "cancel_startup_repair_converged",
        "cancelled_provider_late_output_ignored",
        "repair_crash_resume_idempotent",
    ] {
        assert!(
            rm::ALL_REASON_CODES.contains(&expected),
            "missing reason: {expected}"
        );
    }
    for forbidden in ["resolved", "active", "repair_converged"] {
        assert!(!rm::VALID_SCENARIO_STATUSES.contains(&forbidden));
    }
    for forbidden in [
        "held",
        "cancelled",
        "repair_converged",
        "approved",
        "auto_resolved",
        "bypass",
    ] {
        assert!(!rm::VALID_RECOVERY_DECISIONS.contains(&forbidden));
    }
    assert_ne!(rm::REASON_STALE_REPAIRED, rm::REASON_STARTUP_REQUEUE_ONCE);
}

#[test]
fn p082_builders_preserve_complete_subcontract_shapes_and_values() {
    let plain = base(&CONTRACTS[1]);
    assert_eq!(
        plain,
        json!({
            "schema_version": "p082_recovery_matrix_readback_v1", "scenario_id": "P082-R02", "scenario_status": "rejected",
            "recovery_decision": "no_mutation", "recovery_reason_code": "invalid_stage_for_retry",
            "recovery_next_action": "Use the existing approval or cancellation recovery path.", "recovery_hold_conditions": [],
            "recovery_side_effect_blocking_status": null, "recovery_retry_identifier_guidance": null, "recovery_late_output_settlement": null,
            "recovery_startup_repair_summary": null, "recovery_operator_message": null, "recovery_projection_integrity": "valid",
            "source_table": "command_journal, stages", "source_repository": "contract_repository", "source_identifier": "P082-R02",
            "source_json_key": "command_journal.error.p082_recovery_matrix_readback", "updated_at": NOW, "diagnostic_redaction": "none",
        })
    );
    assert!(base(&CONTRACTS[6])["recovery_side_effect_blocking_status"].is_null());
    let guidance = rm::build_retry_identifier_guidance(
        "RetryAgentExecution",
        "some-stale-uuid",
        "stage_execution_uuid",
        "stage_execution_uuid",
        &["latest-stage-exec-uuid"],
    );
    assert_eq!(
        guidance,
        json!({
            "schema_version": "p082_retry_identifier_guidance_v1", "command": "RetryAgentExecution", "provided_identifier": "some-stale-uuid",
            "provided_identifier_kind": "stage_execution_uuid", "expected_identifier_kind": "stage_execution_uuid", "valid_identifier_examples": ["latest-stage-exec-uuid"], "no_mutation": true,
        })
    );
    for (claim, settlement, ignored, terminal, cancelled) in [
        ("superseded", "ignored", 3, "completed", false),
        ("closed", "ignored", 1, "failed", true),
        ("superseded", "quarantined", 1, "completed", false),
    ] {
        assert_eq!(
            rm::build_late_output_settlement(
                "ae-003",
                "wi-003",
                "sg-old",
                "sg-active",
                claim,
                settlement,
                ignored,
                terminal,
                cancelled
            ),
            json!({
                "schema_version": "p082_late_output_settlement_v1", "source_agent_execution_id": "ae-003", "source_work_item_id": "wi-003",
                "source_session_generation_id": "sg-old", "active_session_generation_id": "sg-active", "claim_state": claim, "output_settlement": settlement,
                "ignored_late_output_count": ignored, "source_work_item_terminal_status": terminal, "active_projection_changed": false, "cancelled_provider_session": cancelled,
            })
        );
    }
    for (replayed, xcode, delay, next, scope) in [
        (false, false, 60_000, None, "global"),
        (true, false, 60_000, None, "run"),
        (true, true, 720_000, Some(NOW), "global"),
    ] {
        assert_eq!(
            rm::build_startup_repair_summary(
                "p082-requeue:cj-001:wi-001:1",
                "wi-001",
                "cj-001",
                1,
                1,
                replayed,
                delay,
                NOW,
                xcode,
                next,
                scope
            ),
            json!({
                "schema_version": "p082_startup_repair_summary_v1", "startup_repair_id": "p082-requeue:cj-001:wi-001:1", "source_work_item_id": "wi-001",
                "source_command_journal_id": "cj-001", "requeue_generation": 1, "max_requeue_generation": 1, "replayed": replayed, "stale_after_ms": delay,
                "stale_cutoff": NOW, "xcode_required": xcode, "next_retry_or_backoff_time": next, "backpressure_scope": scope,
            })
        );
    }
    let fresh = contract(0);
    let replayed = contract(14);
    assert_eq!(fresh["source_identifier"], replayed["source_identifier"]);
    assert_eq!(
        fresh["recovery_startup_repair_summary"]["startup_repair_id"],
        replayed["recovery_startup_repair_summary"]["startup_repair_id"]
    );
    assert_eq!(fresh["recovery_startup_repair_summary"]["replayed"], false);
    assert_eq!(
        replayed["recovery_startup_repair_summary"]["replayed"],
        true
    );
    let action_id = format!("cancellation_settlement:run-r11:{NOW}");
    let cancelled = rm::build_readback_v1(
        "P082-R11",
        "cancelled",
        "cancel",
        rm::REASON_CANCEL_ACTIVE_STAGE_REQUESTED,
        "Run cancellation settled active stage execution.",
        "runs, work_items, retry_stage_execution_authorities, session_generations, session_events",
        "runs, work_items, sessions",
        &action_id,
        Some(CANCEL),
        "valid",
        NOW,
    );
    assert_eq!(
        cancelled["source_identifier"].as_str(),
        Some(action_id.as_str())
    );
}

#[test]
fn p082_r08_identifier_guidance_builder_and_rejection_boundaries() {
    for kind in [
        "workflow_stage_id",
        "stage_execution_uuid",
        "agent_execution_id",
        "retry_authority_id",
        "work_item_id",
        "unknown",
    ] {
        let guidance = rm::build_retry_identifier_guidance(
            "RetryStage",
            "test-id",
            kind,
            "stage_execution_uuid",
            &[],
        );
        assert_eq!(guidance["no_mutation"], true, "{kind}");
    }
    assert!(rm::validate_readback_v1_shape(&contract(7)));
    for (kind, examples) in [
        ("agent_execution_id", &["latest-agent-exec-uuid"][..]),
        ("stage_execution_id", &["latest-stage-exec-uuid"][..]),
        ("stage_execution_uuid", &[][..]),
    ] {
        let guidance = rm::build_retry_identifier_guidance(
            "RetryAgentExecution",
            "some-stale-uuid",
            kind,
            kind,
            examples,
        );
        let rb = rm::set_readback_identifier_guidance(base(&CONTRACTS[7]), guidance);
        assert!(!rm::validate_readback_v1_shape(&rb), "{kind}: {examples:?}");
    }
}

fn raw_envelope(rb: Value) -> Value {
    json!({"schema_version": "p082_rejected_command_error_v1", "reason_code": "resume_claim_status", "command_type": "RetryStage", "redaction": "none", "operator_safe_summary": "Test.", "p082_recovery_matrix_readback": rb})
}

#[test]
fn p082_neg_non_canonical_scenario_id_rejected_by_parser() {
    let valid = rm::build_readback_v1(
        "P082-R02",
        "held",
        "wait",
        rm::REASON_RESUME_CLAIM_STATUS,
        "Inspect command journal.",
        "command_journal",
        "command_journal",
        "cj-001",
        None,
        "unavailable",
        NOW,
    );
    assert!(
        rm::parse_command_journal_error_envelope(&raw_envelope(valid.clone()).to_string())
            .is_some()
    );
    for id in [
        "P082-legacy-command-error",
        "P082-INJECTED",
        "P082-R99",
        "not_a_p082_id",
    ] {
        let mut rb = valid.clone();
        rb["scenario_id"] = json!(id);
        assert!(
            rm::parse_command_journal_error_envelope(&raw_envelope(rb).to_string()).is_none(),
            "{id}"
        );
    }
}

#[test]
fn p082_neg_malformed_envelope_missing_reason_code_is_rejected() {
    let valid = raw_envelope(contract(1));
    assert!(rm::parse_command_journal_error_envelope(&valid.to_string()).is_some());
    let mut malformed = valid.clone();
    malformed.as_object_mut().unwrap().remove("reason_code");
    assert!(rm::parse_command_journal_error_envelope(&malformed.to_string()).is_none());
    let mut null_nested = valid;
    null_nested["reason_code"] = json!(rm::REASON_INVALID_STAGE_FOR_RETRY);
    null_nested["redaction"] = json!("partial");
    null_nested["p082_recovery_matrix_readback"] = Value::Null;
    assert!(rm::parse_command_journal_error_envelope(&null_nested.to_string()).is_none());
    assert!(rm::parse_command_journal_error_envelope(
        r#"{"schema_version":"p082_rejected_command_error_v1"}"#
    )
    .is_none());
}

#[test]
fn p082_neg_empty_next_action_for_non_not_applicable_is_rejected() {
    for status in ["repaired", "rejected", "held", "pending", "cancelled"] {
        let mut rb = contract(0);
        rb["scenario_status"] = json!(status);
        assert!(rm::validate_readback_v1_shape(&rb), "control: {status}");
        rb["recovery_next_action"] = json!("");
        assert!(
            rm::parse_command_journal_error_envelope(&raw_envelope(rb).to_string()).is_none(),
            "{status}"
        );
    }
}

#[test]
fn p082_neg_validate_readback_v1_shape_rejects_tampered_field_values() {
    let valid = contract(6);
    assert!(rm::validate_readback_v1_shape(&valid));
    for (field, value) in [
        ("scenario_id", "P082-INJECTED"),
        ("scenario_status", "resolved"),
        ("recovery_decision", "repair_converged"),
        ("recovery_projection_integrity", "ok"),
    ] {
        let mut rb = valid.clone();
        rb[field] = json!(value);
        assert!(!rm::validate_readback_v1_shape(&rb), "{field}: {value}");
    }
}

#[test]
fn p082_invalid_readback_envelope_keeps_typed_error_schema() {
    let invalid = base(&CONTRACTS[7]);
    assert!(!rm::validate_readback_v1_shape(&invalid));
    let envelope = rm::build_rejected_command_error_envelope(
        rm::REASON_VALID_IDENTIFIER_GUIDANCE,
        "RetryStage",
        "Identifier mismatch.",
        invalid,
    );
    assert!(envelope.contains(rm::SCHEMA_REJECTED_COMMAND_ERROR_V1));
    let value: Value = serde_json::from_str(&envelope).unwrap();
    assert_eq!(value["schema_version"], "p082_rejected_command_error_v1");
    assert!(rm::parse_command_journal_error_envelope(&envelope).is_none());
}
