use std::str::FromStr;

use chrono::Utc;
use domain::agent::{
    AgentExecutionRuntimeFacts, AgentFailureKind, AgentOutputSettlement, ArtifactSourceClaimState,
    OperatorActionHint,
};
use domain::ids::AgentExecutionId;

#[test]
fn proposal_058_failure_and_settlement_enums_round_trip_snake_case() {
    use AgentFailureKind as K;
    for (kind, raw) in [
        (K::ProviderQuota, "provider_quota"),
        (
            K::ProviderPermissionRequired,
            "provider_permission_required",
        ),
        (
            K::ProviderPermissionRejected,
            "provider_permission_rejected",
        ),
        (K::ProviderTimeout, "provider_timeout"),
        (K::ProviderInternalError, "provider_internal_error"),
        (
            K::ToolOutputBudgetPreflightDenied,
            "tool_output_budget_preflight_denied",
        ),
        (K::ToolOutputBudgetExceeded, "tool_output_budget_exceeded"),
        (K::TransportEpipe, "transport_epipe"),
        (K::TransportProtocolError, "transport_protocol_error"),
        (K::TransportClosed, "transport_closed"),
        (K::McpStartupTimeout, "mcp_startup_timeout"),
        (K::McpPermissionModalStall, "mcp_permission_modal_stall"),
        (K::XcodeHostEnvironmentError, "xcode_host_environment_error"),
        (K::HostInterruption, "host_interruption"),
        (K::MissingRequiredOutputs, "missing_required_outputs"),
        (K::InvalidOutputContract, "invalid_output_contract"),
        (K::CancelledByOperator, "cancelled_by_operator"),
        (K::SupersededByRetry, "superseded_by_retry"),
        (K::Unknown, "unknown"),
    ] {
        assert_eq!(kind.to_string(), raw);
        assert_eq!(K::from_str(raw).unwrap(), kind);
    }
    assert!(K::from_str("ignored_late_outputs").is_err());
    assert_eq!(
        AgentOutputSettlement::from_str("ignored_late_outputs").unwrap(),
        AgentOutputSettlement::IgnoredLateOutputs
    );
    assert!(AgentOutputSettlement::from_str("superseded_outputs").is_err());
}

#[test]
fn proposal_058_runtime_fact_defaults_are_legacy_safe() {
    let f = AgentExecutionRuntimeFacts::defaults_for(AgentExecutionId::new(), Utc::now());
    assert_eq!((f.failure_kind, f.failure_kind_raw_debug), (None, None));
    assert_eq!(
        (f.failure_kind_version, f.failure_message_redaction_version),
        (1, 1)
    );
    assert_eq!(f.output_settlement, AgentOutputSettlement::None);
    assert!(!f.valid_required_outputs);
    assert_eq!((f.late_output_count, f.ignored_late_output_count), (0, 0));
}

#[test]
fn proposal_058_action_hints_and_claim_states_are_executable_contracts() {
    assert_eq!(
        OperatorActionHint::WaitUntilRetryAfter.to_string(),
        "wait_until_retry_after"
    );
    assert_eq!(
        OperatorActionHint::from_str("authorize_xcode").unwrap(),
        OperatorActionHint::AuthorizeXcode
    );
    assert_eq!(
        ArtifactSourceClaimState::SupersededPendingRetry.to_string(),
        "superseded_pending_retry"
    );
    assert_eq!(
        ArtifactSourceClaimState::from_str("closed").unwrap(),
        ArtifactSourceClaimState::Closed
    );
}
