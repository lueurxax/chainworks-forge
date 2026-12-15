use chrono::Utc;
use domain::xcode_runtime::{
    McpBrokerObservation, McpBrokerStatusUpdate, XcodeHostExecutorEvent, XcodeRuntimeFailureClass,
    XcodeRuntimeObservation, XcodeRuntimeObservationUpdate as Update, XcodeShimEvent,
    XcodeShimInvocationEvent, XcodeShimWarningEvent,
};

fn broker_obs(endpoint: &str, status: &str) -> McpBrokerObservation {
    McpBrokerObservation {
        source: "xcode_mcp_broker".into(),
        backend_start_disposition: "spawned".into(),
        pool_id: Some("pool-1".into()),
        lease_id: Some("lease-1".into()),
        xcode_pid: Some("4242".into()),
        backend_process_id: Some(5252),
        http_endpoint: Some(endpoint.into()),
        xcode_home_disposition: Some("host_user_home".into()),
        xcode_tmpdir_disposition: Some("host_user_temp".into()),
        sibling_leases_at_spawn: Some(1),
        backend_initialize_wait_ms: Some(7),
        backend_startup_latency_ms: Some(11),
        http_session_startup_latency_ms: Some(13),
        prompt_cycle_index: Some(0),
        status_update: Some(status.into()),
        ..McpBrokerObservation::default()
    }
}

fn shim_invocation(argv: &[&str], cwd: &str, reason: &str) -> XcodeShimEvent {
    XcodeShimEvent::ShimInvocation(XcodeShimInvocationEvent {
        ts: Utc::now(),
        tool: "xcodebuild".into(),
        via_xcrun: false,
        argv: argv.iter().map(|s| (*s).into()).collect(),
        cwd: cwd.into(),
        policy_decision: "allow".into(),
        policy_reason: reason.into(),
        derived_peer_pid: 42,
        derived_peer_uid: 501,
        claimed_provider_pid: 42,
        peer_pid_mismatch: false,
        exit_status: 0,
    })
}

fn shim_warning(matched: &str, excerpt: &str) -> XcodeShimEvent {
    XcodeShimEvent::Warning(XcodeShimWarningEvent {
        ts: Utc::now(),
        policy_reason: "residual_absolute_path".into(),
        source_field: "session_update".into(),
        matched_substring: matched.into(),
        excerpt: excerpt.into(),
    })
}

fn host_event(argv: &[&str], cwd: &str) -> XcodeHostExecutorEvent {
    XcodeHostExecutorEvent {
        ts: Utc::now(),
        tool: "simctl".into(),
        argv: argv.iter().map(|s| (*s).into()).collect(),
        cwd: cwd.into(),
        host_env_disposition: "allowlist_applied".into(),
        env_allowlist_applied: vec!["SCHEME".into()],
        env_dropped_from_provider: vec!["AUTH_TOKEN".into()],
        selected_simulator_id: Some("SIM-123".into()),
        exit_status: 0,
        duration_ms: 10,
    }
}

fn assert_redacted(serialized: &str, forbidden: &[&str]) {
    for secret in forbidden {
        assert!(!serialized.contains(secret), "leaked {secret}");
    }
    for marker in [
        "Bearer <redacted>",
        "xcode-lease-<redacted>",
        "token=<redacted>",
    ] {
        assert!(serialized.contains(marker), "missing {marker}");
    }
}

#[test]
fn runtime_observation_redacts_bearer_and_shim_tokens_before_persistence() {
    let mut obs = XcodeRuntimeObservation::default();
    for update in [
        Update::McpBrokerObservation(broker_obs(
            "http://127.0.0.1:4000/xcode-mcp/lease-1?token=raw-token",
            "forwarded with Authorization=Bearer raw-bearer",
        )),
        Update::XcodeShimEvent(shim_invocation(
            &[
                "xcodebuild",
                "-auth",
                "Bearer raw-argv-bearer",
                "xcode-lease-raw-shim-token",
            ],
            "/tmp/workspace",
            "provider token xcode-lease-raw-policy-token accepted",
        )),
        Update::XcodeShimEvent(shim_warning(
            "Authorization=Bearer raw-warning-bearer",
            "provider mentioned xcode-lease-raw-warning-token",
        )),
        Update::XcodeHostExecutorEvent(host_event(
            &["simctl", "token=raw-host-token"],
            "/tmp/workspace",
        )),
        Update::McpBrokerStatusUpdate(McpBrokerStatusUpdate {
            lease_id: "lease-1".into(),
            backend_failure_class: XcodeRuntimeFailureClass::XcodeMcpInitializeTimeout,
            status_update: "retry with bearer_token=raw-status-token".into(),
        }),
    ] {
        obs.apply_update(update);
    }
    assert_redacted(
        &serde_json::to_string(&obs).unwrap(),
        &[
            "raw-token",
            "raw-bearer",
            "raw-argv-bearer",
            "raw-shim-token",
            "raw-policy-token",
            "raw-warning-bearer",
            "raw-warning-token",
            "raw-host-token",
            "raw-status-token",
        ],
    );
}

#[test]
fn runtime_observation_redacts_existing_payload_before_readback_surfaces() {
    let obs = XcodeRuntimeObservation {
        mcp_broker_observations: vec![broker_obs(
            "http://127.0.0.1:4000/xcode-mcp/lease-1?token=raw-readback-token",
            "forwarded Bearer raw-readback-bearer",
        )],
        xcode_shim_events: vec![
            shim_invocation(
                &["xcode-lease-raw-readback-shim-token"],
                "/tmp/workspace?access_token=raw-readback-cwd-token",
                "token=raw-readback-policy-token",
            ),
            shim_warning(
                "bearer_token=raw-readback-warning-token",
                "Bearer raw-readback-warning-bearer",
            ),
        ],
        xcode_host_executor_events: vec![host_event(
            &["token=raw-readback-host-token"],
            "/tmp/workspace?authorization=raw-readback-host-cwd-token",
        )],
        ..XcodeRuntimeObservation::default()
    };
    assert_redacted(
        &serde_json::to_string(&obs.redacted_for_surface()).unwrap(),
        &[
            "raw-readback-token",
            "raw-readback-bearer",
            "raw-readback-shim-token",
            "raw-readback-cwd-token",
            "raw-readback-policy-token",
            "raw-readback-warning-token",
            "raw-readback-warning-bearer",
            "raw-readback-host-token",
            "raw-readback-host-cwd-token",
        ],
    );
}

#[test]
fn historical_ide_backend_observations_preserve_complete_json_and_envelope() {
    let make_wire = |disposition: &str, latency: i64, fail: Option<&str>, status: &str| {
        serde_json::json!({
            "source": "xcode_mcp_broker",
            "backend_start_disposition": disposition,
            "pool_id": "fixture-pool",
            "lease_id": "lease-historical",
            "xcode_pid": "4242",
            "backend_process_id": 54321,
            "http_endpoint": "http://127.0.0.1:8123/xcode-mcp/lease-historical",
            "xcode_home_disposition": "host_operator_home_available",
            "xcode_tmpdir_disposition": "darwin_tmpdir_available",
            "simulator_selection": null,
            "sibling_leases_at_spawn": null,
            "backend_initialize_wait_ms": null,
            "backend_startup_latency_ms": latency,
            "http_session_startup_latency_ms": null,
            "backend_failure_class": fail,
            "originating_execution_id": "00000000-0000-0000-0000-000000000001",
            "prompt_cycle_index": null,
            "status_update": status
        })
    };
    let completed = make_wire("backend_request_completed", 7, None, "Brokered Xcode MCP backend completed method 'initialize' for lease 'lease-historical' in 7 ms");
    let failed = make_wire("backend_request_failed", 11, Some("per_lease_backend"), "Brokered Xcode MCP backend failed method 'tools/list' for lease 'lease-historical' after 11 ms: xcode_mcp_backend_crashed: fixture backend stopped");
    for (wire, failure_class) in [
        (&completed, None),
        (&failed, Some(XcodeRuntimeFailureClass::PerLeaseBackend)),
    ] {
        let obs: McpBrokerObservation = serde_json::from_value(wire.clone()).unwrap();
        assert_eq!(obs.xcode_pid.as_deref(), Some("4242"));
        assert_eq!(obs.backend_process_id, Some(54321));
        assert_eq!(obs.backend_failure_class, failure_class);
        assert_eq!(serde_json::to_value(obs).unwrap(), *wire);
    }
    let envelope_wire = serde_json::json!({
        "version": 1,
        "mcp_broker_observations": [completed, failed],
        "xcode_shim_events": [],
        "xcode_host_executor_events": [],
        "storage": {
            "max_events": 1000, "max_bytes": 1048576, "truncated": false,
            "total_events_dropped": 0, "mcp_broker_observations_dropped": 0,
            "xcode_shim_events_dropped": 0, "xcode_host_executor_events_dropped": 0,
            "corrupt_json_recovery_count": 0, "corrupt_json_quarantined_bytes": 0
        }
    });
    let envelope: XcodeRuntimeObservation = serde_json::from_value(envelope_wire.clone()).unwrap();
    assert_eq!(envelope.mcp_broker_observations.len(), 2);
    assert_eq!(serde_json::to_value(envelope).unwrap(), envelope_wire);
}
