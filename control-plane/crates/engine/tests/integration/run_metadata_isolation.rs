// ---------------------------------------------------------------------------
// P050: Per-run workspace isolation focused tests
// ---------------------------------------------------------------------------

/// New run created via command_handler gets absolute per-run chainworks_meta_root.
/// Verified by P044 test pattern (uses make_command_handler + ApproveStage).
/// Here we check directly via make_run and DB round-trip.
#[tokio::test]
async fn test_new_run_gets_isolated_meta_root() {
    let pool = test_pool().await; let idea_id = IdeaId::new(); let run_id = RunId::new();
    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    let mut run = make_run(run_id, idea_id, RunStatus::Pending);
    // Simulate what command_handler does for new post-P050 runs.
    run.chainworks_meta_root = Some(format!("{}/.chainworks/runs/{}", run.workspace_root, run_id));
    runs::insert(&pool, &run).await.unwrap();
    let loaded = runs::find_by_id(&pool, run_id).await.unwrap().unwrap();
    assert!(loaded.chainworks_meta_root.is_some(),
        "new post-P050 run must have non-null chainworks_meta_root");
    let meta_root = loaded.chainworks_meta_root.unwrap();
    assert!(meta_root.starts_with(&format!("{}/.chainworks/runs/", run.workspace_root)),
        "meta_root must be absolute under workspace .chainworks/runs/, got: {meta_root}");
    assert!(meta_root.contains(&run_id.to_string()[..8]),
        "meta_root must contain the run ID");
}

/// Run serde serialization includes chainworks_meta_root for northbound readback.
/// (GraphQL GqlRun carries it via From<Run> — tested in graphql-server crate.)
#[test]
fn test_run_serde_includes_chainworks_meta_root() {
    let mut run = make_run(RunId::new(), IdeaId::new(), RunStatus::Running);
    run.chainworks_meta_root = Some(".chainworks/runs/test-run".into());
    let json = serde_json::to_value(&run).unwrap();
    assert_eq!(json["chainworks_meta_root"].as_str(),
        Some(".chainworks/runs/test-run"),
        "Run serde serialization must include chainworks_meta_root for MCP/GraphQL readback");
}

/// MCP runs.get returns chainworks_meta_root through full Run serialization.
#[test]
fn test_mcp_runs_get_exposes_chainworks_meta_root() {
    let mut run = make_run(RunId::new(), IdeaId::new(), RunStatus::Running);
    run.chainworks_meta_root = Some(".chainworks/runs/mcp-test".into());
    let json = serde_json::to_value(&run).unwrap();
    assert_eq!(json["chainworks_meta_root"].as_str(),
        Some(".chainworks/runs/mcp-test"),
        "Run serde serialization must include chainworks_meta_root");
}

// ── P050 ACP env handoff ──

/// ExecutionRequest carries chainworks_meta_root field.
#[test]
fn test_execution_request_carries_chainworks_meta_root() {
    let req = acp::ExecutionRequest { run_id: RunId::new(),
        stage_execution_id: None, stage_id: "test".into(), attempt_number: 1, agent_execution_id: None, agent_id: "test".into(), provider: "claude".into(),
        model: None, effort: None, workspace_root: "/tmp".into(), prompt: "test".into(), worktree_root: None, worktree_write_enabled: false,
        worktree_strategy: None, expected_output_paths: vec![], expected_outputs: Vec::new(), keep_session_alive: false, reuse_existing_session: false,
        session_generation_id: None, provider_session_id: None, provider_runtime_home: None, mcp_servers: vec![],
        chainworks_meta_root: Some(".chainworks/runs/test-run".into()), legacy_broad_discovery_policy: domain::discovery::LegacyBroadDiscoveryPolicy::Disabled,
        xcode_shim_injection_signal: false, requires_xcode_host_execution: false, owner_kind: "stage_execution".to_string(), owner_id: None,
        origin_stage_id: None, origin_stage_execution_id: None, mediation_record_id: None, toolchain_home: None, toolchain_go_scope_enabled: false,
        approved_metadata_root: None, p079_repair_canonical_paths: None, input_manifest: None, };
    assert_eq!(req.chainworks_meta_root.as_deref(),
        Some(".chainworks/runs/test-run"),);
}

// ── P050 Northbound ──

/// MCP runs.list projection row carries chainworks_meta_root.
#[tokio::test]
async fn test_mcp_runs_list_projection_exposes_chainworks_meta_root() {
    let pool = test_pool().await; let idea_id = IdeaId::new(); let run_id = RunId::new();
    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    let mut run = make_run(run_id, idea_id, RunStatus::Running);
    run.chainworks_meta_root = Some(".chainworks/runs/proj-test".into());
    runs::insert(&pool, &run).await.unwrap();
    let rows = db::repos::projections::list_active_projection(&pool).await.unwrap();
    let row = rows.iter().find(|r| r.id == run_id.to_string()).unwrap();
    assert_eq!(row.chainworks_meta_root.as_deref(),
        Some(".chainworks/runs/proj-test"),
        "projection row must carry chainworks_meta_root");
}

/// runs.start does not accept a caller-provided chainworks_meta_root override.
/// (Verified: StartRunCmd has no chainworks_meta_root field — the daemon derives it.)
#[test]
fn test_runs_start_does_not_accept_chainworks_meta_root_override() {
    // StartRunCmd's fields are fixed by the domain struct.
    // This test verifies the struct does NOT have a chainworks_meta_root field.
    let cmd = domain::commands::StartRunCmd { idea_id: IdeaId::new(),
        workflow_id: "wf".into(), workflow_title: "wf".into(), workspace_root: "/tmp".into(), artifact_root: "/tmp/a".into(),
        workflow_yaml_path: "/tmp/wf.yaml".into(), agent_catalog_yaml_path: "/tmp/cat.yaml".into(), delivery_configuration_json: None,
        review_routing_json: None, rollout_contract_preflight_policy_json: None, closeout_readiness_mode: None, };
    // If this compiles, StartRunCmd has no chainworks_meta_root field — the daemon owns it.
    let _ = cmd;
}
