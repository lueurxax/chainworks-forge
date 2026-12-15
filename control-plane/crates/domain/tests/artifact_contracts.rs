use domain::artifact_contracts::{
    invalid_implementation_self_assessment_summary, normalize_contract_status,
    parse_implementation_self_assessment_v2, ContractParseContext, HandoffOwnerClass,
    ImplementationSelfAssessmentStatus as Status, ImplementationSelfAssessmentSummary,
    IMPLEMENTATION_SELF_ASSESSMENT_ARTIFACT_PATH, IMPLEMENTATION_SELF_ASSESSMENT_V2_CONTRACT_ID,
};
use serde_json::{json, Value};

fn context() -> ContractParseContext {
    ContractParseContext {
        run_id: "run-123".into(),
        declared_contract_id: Some(IMPLEMENTATION_SELF_ASSESSMENT_V2_CONTRACT_ID.into()),
        canonical_artifact_path: IMPLEMENTATION_SELF_ASSESSMENT_ARTIFACT_PATH.into(),
        ..ContractParseContext::default()
    }
}

fn valid_v2() -> Value {
    json!({
        "implementation_complete": true,
        "verification_green": true,
        "remaining_code_tasks": [],
        "handoff_tasks": [],
        "known_risks": [],
        "tests_run": ["cargo test -p domain"],
        "docs_impacted": []
    })
}

fn parse_with(edit: impl FnOnce(&mut Value)) -> ImplementationSelfAssessmentSummary {
    let mut raw = valid_v2();
    edit(&mut raw);
    parse_implementation_self_assessment_v2(&raw, context())
}

fn has_err_ptr(s: &ImplementationSelfAssessmentSummary, ptr: &str) -> bool {
    s.validation_errors.iter().any(|e| e.pointer == ptr)
}

fn has_warn(s: &ImplementationSelfAssessmentSummary, code: &str) -> bool {
    s.warnings.iter().any(|w| w.code == code)
}

#[test]
fn complete_v2_derives_complete_status() {
    let s = parse_implementation_self_assessment_v2(&valid_v2(), context());
    assert_eq!(
        (s.status, s.implementation_complete, s.verification_green),
        (Status::Complete, Some(true), Some(true))
    );
    assert!(s.validation_errors.is_empty());
}

#[test]
fn missing_required_top_level_field_is_invalid() {
    let s = parse_with(|r| {
        r.as_object_mut().unwrap().remove("verification_green");
    });
    assert_eq!(s.status, Status::Invalid);
    assert!(has_err_ptr(&s, "/verification_green"));
}

#[test]
fn missing_blocking_field_is_invalid_not_nonblocking() {
    let s = parse_with(
        |r| r["remaining_code_tasks"] = json!([{"summary": "finish parser integration", "owner": "code_writer", "evidence": "targeted parser test still failing"}]),
    );
    assert_eq!(
        (&s.status, s.remaining_code_task_count),
        (&Status::Invalid, Some(0))
    );
    assert!(has_err_ptr(&s, "/remaining_code_tasks/0/blocking"));
}

#[test]
fn missing_blocking_review_field_is_invalid_not_nonblocking() {
    let s = parse_with(
        |r| r["handoff_tasks"] = json!([{"summary": "collect CloudKit signed-in smoke evidence", "owner_class": "manual_evidence", "target_stage": "state_9_implementation_review", "evidence": "manual CloudKit smoke check remains outside code_writer"}]),
    );
    assert_eq!(
        (&s.status, s.handoff_task_count),
        (&Status::Invalid, Some(0))
    );
    assert!(has_err_ptr(&s, "/handoff_tasks/0/blocking_review"));
}

#[test]
fn invalid_owner_class_is_invalid() {
    let s = parse_with(
        |r| r["handoff_tasks"] = json!([{"summary": "prepare release decision", "owner_class": "calendar", "target_stage": "state_13_release_gate", "blocking_review": true, "evidence": "release go/no-go owner must decide from review packet"}]),
    );
    assert_eq!(s.status, Status::Invalid);
    assert!(s
        .validation_errors
        .iter()
        .any(|e| e.code == "invalid_owner_class"));
}

#[test]
fn empty_nested_evidence_is_invalid() {
    let s = parse_with(
        |r| r["remaining_code_tasks"] = json!([{"summary": "wire db persistence", "owner": "code_writer", "blocking": true, "evidence": " "}]),
    );
    assert_eq!(s.status, Status::Invalid);
    assert!(has_err_ptr(&s, "/remaining_code_tasks/0/evidence"));
}

#[test]
fn non_array_task_fields_are_invalid() {
    let s = parse_with(|r| r["remaining_code_tasks"] = json!({"summary": "not an array"}));
    assert_eq!(s.status, Status::Invalid);
    assert!(has_err_ptr(&s, "/remaining_code_tasks"));
}

#[test]
fn malformed_array_entries_are_invalid() {
    let s = parse_with(|r| r["handoff_tasks"] = json!(["not an object"]));
    assert_eq!(s.status, Status::Invalid);
    assert!(has_err_ptr(&s, "/handoff_tasks/0"));
}

#[test]
fn raw_only_v2_artifacts_are_invalid() {
    let s = parse_implementation_self_assessment_v2(
        &valid_v2(),
        ContractParseContext {
            declared_contract_id: None,
            ..context()
        },
    );
    assert_eq!(s.status, Status::Invalid);
    assert!(s
        .validation_errors
        .iter()
        .any(|e| e.code == "raw_only_v2_artifact"));
}

#[test]
fn malformed_json_summary_is_invalid_with_validation_evidence() {
    let s = invalid_implementation_self_assessment_summary(
        context(),
        "malformed_json",
        "implementation self-assessment artifact is not valid JSON",
        "",
    );
    assert_eq!(
        (s.status, s.raw_artifact_available),
        (Status::Invalid, true)
    );
    assert!(s
        .validation_errors
        .iter()
        .any(|e| e.code == "malformed_json" && e.pointer.is_empty()));
}

#[test]
fn blocked_status_exits_code_loop_when_verification_is_not_green() {
    let s = parse_with(|r| r["verification_green"] = json!(false));
    assert_eq!(
        (s.status, s.blocking_remaining_code_task_count),
        (Status::Blocked, Some(0))
    );
}

#[test]
fn handoff_tasks_do_not_force_code_fix_status() {
    let s = parse_with(
        |r| r["handoff_tasks"] = json!([{"summary": "write release approval packet", "owner_class": "release", "target_stage": "state_13_release_gate", "blocking_review": true, "evidence": "release approval remains a downstream operator decision"}]),
    );
    assert_eq!(
        (
            s.status,
            s.owner_class_counts.get("release"),
            s.blocking_review_handoff_task_count
        ),
        (Status::HandoffRequired, Some(&1), Some(1))
    );
}

#[test]
fn nonblocking_code_tail_does_not_keep_implementation_loop_open() {
    let s = parse_with(|r| {
        r["implementation_complete"] = json!(false);
        r["remaining_code_tasks"] = json!([{"summary": "defer catalog backfill until dogfood evidence is available", "owner": "code_writer", "blocking": false, "evidence": "proposal gate is green; rollout evidence is owned downstream"}]);
        r["handoff_tasks"] = json!([{"summary": "collect dogfood evidence before catalog backfill", "owner_class": "manual_evidence", "target_stage": "phase_1_dogfood", "blocking_review": false, "evidence": "manual dogfood thresholds are not code-writer-owned"}]);
    });
    assert_eq!(
        (&s.status, s.blocking_remaining_code_task_count),
        (&Status::HandoffRequired, Some(0))
    );
    assert!(has_warn(
        &s,
        "suspicious_nonblocking_code_tasks_with_handoff"
    ));
}

#[test]
fn nonblocking_code_writer_task_with_red_verification_forces_code_fixes() {
    let s = parse_with(|r| {
        r["verification_green"] = json!(false);
        r["remaining_code_tasks"] = json!([{"summary": "Phase 2 background continuation worker is not implemented", "owner": "code_writer", "blocking": false, "evidence": "p086-continuation-readback is red until the worker produces runtime evidence"}]);
        r["handoff_tasks"] = json!([{"summary": "collect rollout evidence after worker implementation", "owner_class": "manual_evidence", "target_stage": "phase_2_operator_command", "blocking_review": true, "evidence": "runtime evidence depends on code-owned worker paths"}]);
    });
    assert_eq!(
        (&s.status, s.blocking_remaining_code_task_count),
        (&Status::NeedsCodeFixes, Some(0))
    );
    assert!(has_warn(
        &s,
        "suspicious_nonblocking_code_tasks_with_handoff"
    ));
}

#[test]
fn generic_status_normalization_accepts_handoff_required() {
    let n = normalize_contract_status(
        IMPLEMENTATION_SELF_ASSESSMENT_V2_CONTRACT_ID,
        "handoff_required",
    )
    .unwrap();
    assert!(n.valid && n.canonical_status == "handoff_required");
}

#[test]
fn owner_class_unknown_is_allowed_and_counted() {
    let s = parse_with(
        |r| r["handoff_tasks"] = json!([{"summary": "triage external approval owner", "owner_class": "unknown", "target_stage": "state_9_implementation_review", "blocking_review": false, "evidence": "operator must classify the external approval owner"}]),
    );
    assert_eq!(
        (
            &s.status,
            &s.handoff_tasks[0].owner_class,
            s.owner_class_counts.get("unknown")
        ),
        (
            &Status::HandoffRequired,
            &HandoffOwnerClass::Unknown,
            Some(&1)
        )
    );
}

#[test]
fn suspicious_classification_warnings_are_emitted() {
    let s = parse_with(|r| {
        r["remaining_code_tasks"] = json!([{"summary": "non-blocking cleanup", "owner": "code_writer", "blocking": false, "evidence": "tbd"}]);
        r["handoff_tasks"] = json!([
            {"summary": "manual smoke evidence", "owner_class": "unknown", "target_stage": "state_9_implementation_review", "blocking_review": false, "evidence": "n/a"},
            {"summary": "release decision", "owner_class": "unknown", "target_stage": "state_13_release_gate", "blocking_review": true, "evidence": "tbd"}
        ]);
    });
    assert_eq!(s.status, Status::HandoffRequired);
    for w in [
        "suspicious_nonblocking_code_tasks_with_handoff",
        "multiple_unknown_owner_class",
        "vague_evidence",
    ] {
        assert!(has_warn(&s, w));
    }
}

#[test]
fn display_arrays_omit_non_string_entries_and_clear_short_evidence_is_not_vague() {
    let s = parse_with(|r| {
        r["known_risks"] = json!(["operator note", {"not": "display-safe"}]);
        r["tests_run"] = json!(["CI green", true]);
        r["remaining_code_tasks"] = json!([{"summary": "non-blocking cleanup", "owner": "code_writer", "blocking": false, "evidence": "CI green"}]);
    });
    assert_eq!(s.known_risks, vec!["operator note"]);
    assert_eq!(s.tests_run, vec!["CI green"]);
    assert!(!has_warn(&s, "vague_evidence"));
}

#[test]
fn v1_compatibility_maps_seemingly_complete() {
    let s = parse_implementation_self_assessment_v2(
        &json!({"seemingly_complete": true}),
        ContractParseContext {
            declared_contract_id: Some("implementation_self_assessment".into()),
            ..context()
        },
    );
    assert_eq!(
        (
            s.implementation_complete,
            &s.status,
            s.remaining_code_task_count,
            s.blocking_remaining_code_task_count,
            s.handoff_task_count,
            s.blocking_review_handoff_task_count
        ),
        (Some(true), &Status::Unknown, None, None, None, None)
    );
    assert!(
        has_warn(&s, "legacy_v1_compatibility") && has_warn(&s, "legacy_v1_dimensions_unavailable")
    );
}
