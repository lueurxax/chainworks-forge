use std::collections::HashSet;
use std::path::PathBuf;

use serde_json::Value;
use workflow::transition_lint::{
    scan_workflow_file_for_simultaneous_transitions, SimultaneousTransitionFinding,
};

const KNOWN_ISSUES_REQUIRED_FIELDS: &[&str] = &[
    "record_id",
    "workflow_path",
    "workflow_id",
    "from_state_id",
    "transition_ids",
    "expected_conflict_reason",
    "operator_label",
    "why_not_reauthored_before_merge",
    "mitigation_or_followup_issue",
    "approver",
    "approved_at",
    "expires_at_or_release",
];

#[test]
fn p017_phase_b_dogfood_exit_record_has_operator_approved_flag_gated_evidence() {
    let r = read_json("docs/reference/workflow-conflict-evidence/phase-b-dogfood-exit-record.json");
    for (p, exp) in [
        ("proposal_id", "P017"),
        ("phase", "Phase B"),
        ("runtime_flag_decision", "remain_flag_gated"),
        ("operator_approval.decision", "approved"),
    ] {
        assert_eq!(str_at(&r, p), exp);
    }
    for p in [
        "operator_approval.approver",
        "operator_approval.approved_at",
        "gate_results.time_to_resolution_comparison",
    ] {
        assert!(!str_at(&r, p).trim().is_empty(), "{p}");
    }
    let runs = arr_at(&r, "dogfood_runs");
    assert!(runs.len() >= 10);
    assert!(
        runs.iter()
            .filter(|x| str_at(x, "scenario_source") == "organic")
            .count()
            >= 5
    );
    assert!(
        runs.iter()
            .map(|x| str_at(x, "workflow_id"))
            .collect::<HashSet<_>>()
            .len()
            >= 2
    );
    let reasons: HashSet<_> = runs.iter().map(|x| str_at(x, "conflict_reason")).collect();
    assert!(
        reasons.contains("no_declarative_transition_matched")
            || reasons.contains("required_artifact_or_field_missing_for_transition")
    );
    assert!(reasons.contains("same_run_continue"));
    assert!(
        reasons.contains("terminal_unverifiable")
            || reasons.contains("operator_confirmation_required")
    );
    assert!(num_at(&r, "gate_results.completion_rate_observed") >= 0.9);
    assert_eq!(num_at(&r, "gate_results.duplicate_mediation_sessions"), 0.0);
    assert_eq!(num_at(&r, "gate_results.stage_scoped_readback_leaks"), 0.0);
    assert!(num_at(&r, "gate_results.operator_guidance_sufficient_rate") >= 0.8);
}

#[test]
fn p017_phase_c_external_catalog_inventory_has_operator_attestation_and_warning_decision() {
    let inv = read_json("docs/reference/workflow-conflict-evidence/phase-c-external-catalog-enforcement-inventory.json");
    for (p, exp) in [
        ("proposal_id", "P017"),
        ("phase", "Phase C"),
        ("phase_c_enforcement_status", "flag_gated"),
        ("operator_approval.decision", "approved"),
    ] {
        assert_eq!(str_at(&inv, p), exp);
    }
    assert_eq!(
        num_at(
            &inv,
            "bundled_catalog_scan.simultaneous_transition_findings_count"
        ),
        0.0
    );
    assert!(!arr_at(&inv, "bundled_catalog_scan.scanned_workflow_paths").is_empty());
    let att = val_at(&inv, "external_catalog_discovery.operator_attestation");
    for f in [
        "attestor",
        "attested_at",
        "scanned_paths",
        "catalog_count",
        "active_external_catalog_count",
        "last_used_evidence",
        "unknown_coverage_risks",
        "warning_window_decision",
        "approval_ref",
    ] {
        assert!(get_path(att, f).is_some(), "missing {f}");
    }
    if num_at(att, "active_external_catalog_count") == 0.0 {
        assert_eq!(
            str_at(att, "warning_window_decision"),
            "waive_warning_window_no_active_external_catalogs"
        );
        assert_eq!(
            val_at(att, "unknown_coverage_risks_accepted_by_operator").as_bool(),
            Some(true)
        );
    }
    let warnings = arr_at(&inv, "typed_migration_warnings");
    assert!(!warnings.is_empty());
    for w in warnings {
        for f in ["warning_code", "severity", "target", "operator_message"] {
            assert!(get_path(w, f).is_some(), "missing {f}");
        }
    }
}

#[test]
fn p017_zero_bundled_simultaneous_findings_pass_without_known_issues_records() {
    let ki = read_json(
        "docs/reference/workflow-conflict-evidence/phase-a-known-issues-migration-records.json",
    );
    let actual: HashSet<_> = arr_at(&ki, "schema.required_fields")
        .iter()
        .map(|f| f.as_str().unwrap())
        .collect();
    for f in KNOWN_ISSUES_REQUIRED_FIELDS {
        assert!(actual.contains(f), "missing {f}");
    }
    let records = arr_at(&ki, "records");
    assert!(records.is_empty() && str_at(&ki, "operator_approval.decision") == "approved");
    let findings = bundled_simultaneous_transition_findings();
    assert!(findings.is_empty(), "{findings:#?}");
    assert!(known_issues_gate_allows(&findings, records));
}

fn bundled_simultaneous_transition_findings() -> Vec<SimultaneousTransitionFinding> {
    let dir = repo_root().join("examples/workflows");
    [
        "workflow.yaml",
        "full-mvp-live.yaml",
        "proposal-to-release.yaml",
    ]
    .into_iter()
    .flat_map(|f| {
        let p = dir.join(f);
        scan_workflow_file_for_simultaneous_transitions(&p)
            .unwrap_or_else(|e| panic!("scan {}: {e:#}", p.display()))
    })
    .collect()
}

fn known_issues_gate_allows(findings: &[SimultaneousTransitionFinding], records: &[Value]) -> bool {
    if findings.is_empty() {
        return records.is_empty();
    }
    findings.iter().all(|f| {
        records.iter().any(|r| {
            str_at(r, "workflow_path") == f.workflow_path
                && str_at(r, "from_state_id") == f.state_id
                && str_at(r, "expected_conflict_reason")
                    == "multiple_declarative_transitions_matched_without_tie_break"
                && str_at(r, "approval_status") == "approved"
                && KNOWN_ISSUES_REQUIRED_FIELDS
                    .iter()
                    .all(|field| get_path(r, field).is_some())
        })
    })
}

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../..")
}

fn read_json(rel: &str) -> Value {
    serde_json::from_str(&std::fs::read_to_string(repo_root().join(rel)).unwrap()).unwrap()
}

fn get_path<'a>(value: &'a Value, path: &str) -> Option<&'a Value> {
    path.split('.').try_fold(value, |cur, seg| cur.get(seg))
}

fn val_at<'a>(value: &'a Value, path: &str) -> &'a Value {
    get_path(value, path).unwrap_or_else(|| panic!("missing JSON path {path}"))
}

fn str_at<'a>(value: &'a Value, path: &str) -> &'a str {
    val_at(value, path)
        .as_str()
        .unwrap_or_else(|| panic!("{path} must be a string"))
}

fn num_at(value: &Value, path: &str) -> f64 {
    val_at(value, path)
        .as_f64()
        .unwrap_or_else(|| panic!("{path} must be a number"))
}

fn arr_at<'a>(value: &'a Value, path: &str) -> &'a [Value] {
    val_at(value, path)
        .as_array()
        .unwrap_or_else(|| panic!("{path} must be an array"))
}
