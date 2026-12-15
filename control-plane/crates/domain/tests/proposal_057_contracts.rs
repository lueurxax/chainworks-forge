use domain::artifact_contracts::{
    normalize_contract_status, DegradedOutputPolicy, DegradedOutputPolicyMode,
    FailedExecutionSettlement, NormalizedContractStatus,
};

fn norm(contract: &str, raw: &str) -> NormalizedContractStatus {
    normalize_contract_status(contract, raw).unwrap()
}

#[test]
fn proposal_057_normalizes_agent_status_vocabularies() {
    let prepush = norm("prepush_review_v1", "PASS_WITH_NOTES");
    assert_eq!(
        (prepush.canonical_status.as_str(), prepush.valid),
        ("pass", true)
    );
    assert_eq!(prepush.raw_status, "PASS_WITH_NOTES");
    assert_eq!(norm("docs_report_v1", "synced").canonical_status, "pass");
    assert_eq!(norm("docs_report_v1", "aligned").canonical_status, "pass");
    let invalid = norm("prepush_review_v1", "PASSISH");
    assert_eq!(
        (invalid.canonical_status.as_str(), invalid.valid),
        ("invalid", false)
    );
    assert!(invalid.validation_errors[0].contains("PASSISH"));
}

#[test]
fn proposal_057_normalizes_live_review_blocker_statuses() {
    for (c, raw, exp) in [
        ("prepush_review_v1", "changes_required", "block"),
        ("prepush_review_v1", "conditional_pass", "pass"),
        (
            "implementation_review_summary_v1",
            "changes_required",
            "needs_code_fixes",
        ),
        (
            "implementation_review_summary_v1",
            "blocked",
            "needs_code_fixes",
        ),
        ("security_report_v1", "fail", "block"),
        ("security_report_v1", "pass_with_notes", "pass"),
    ] {
        let r = norm(c, raw);
        assert_eq!((r.canonical_status.as_str(), r.valid), (exp, true));
    }
}

#[test]
fn proposal_094_normalizes_boundary_contract_statuses() {
    for (c, raw, exp) in [
        (
            "proposal_decomposition_plan_v1",
            "split_required",
            "split_required",
        ),
        (
            "blocker_boundary_status_v1",
            "awaiting_human_boundary_approval",
            "awaiting_human_boundary_approval",
        ),
        ("blocker_boundary_human_decision_v1", "accept", "granted"),
        ("blocker_boundary_human_decision_v1", "reject", "rejected"),
    ] {
        let r = norm(c, raw);
        assert_eq!((r.canonical_status.as_str(), r.valid), (exp, true));
    }
}

#[test]
fn proposal_057_degraded_policy_is_default_deny_and_explicit_allow_only() {
    let s = FailedExecutionSettlement::ValidOutputsFromFailedExecution;
    let default_policy = DegradedOutputPolicy::default();
    assert_eq!(default_policy.mode, DegradedOutputPolicyMode::Deny);
    assert!(!default_policy.allows("prepush_review_v1", "provider_quota", s));
    let allow = DegradedOutputPolicy::allow_valid_contract_outputs(
        vec!["prepush_review_v1".into()],
        vec!["provider_quota".into()],
    )
    .unwrap();
    assert!(allow.allows("prepush_review_v1", "provider_quota", s));
    assert!(!allow.allows("docs_report_v1", "provider_quota", s));
}
