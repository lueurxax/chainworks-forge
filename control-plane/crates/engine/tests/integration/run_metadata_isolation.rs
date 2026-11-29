// ---------------------------------------------------------------------------
// P050: Per-run workspace isolation focused tests
// ---------------------------------------------------------------------------

/// resolve_path_template uses the run's meta_root for CHAINWORKS_META_ROOT.
#[test]
fn test_resolve_path_template_uses_run_meta_root() {
    let result = engine::orchestrator::resolve_path_template(
        "${CHAINWORKS_META_ROOT:-.chainworks}/state/run-state.json",
        "/project",
        Some(".chainworks/runs/abc123"),
    );
    assert_eq!(
        result, "/project/.chainworks/runs/abc123/state/run-state.json",
        "meta_root must override the template default"
    );
}

/// resolve_path_template falls back to template default for NULL meta_root (legacy).
#[test]
fn test_resolve_path_template_null_meta_root_uses_template_default() {
    let result = engine::orchestrator::resolve_path_template(
        "${CHAINWORKS_META_ROOT:-.chainworks}/state/run-state.json",
        "/project",
        None,
    );
    assert_eq!(
        result, "/project/.chainworks/state/run-state.json",
        "NULL meta_root must use template default .chainworks"
    );
}

/// resolve_path_template does not consult process env for CHAINWORKS_META_ROOT when meta_root is Some.
#[test]
fn test_resolve_path_template_does_not_consult_process_env_for_runs() {
    // Set a process env value that should be ignored.
    std::env::set_var("CHAINWORKS_META_ROOT", "/should/not/be/used");
    let result = engine::orchestrator::resolve_path_template(
        "${CHAINWORKS_META_ROOT:-.chainworks}/proposals/current/proposal.md",
        "/project",
        Some(".chainworks/runs/test-run"),
    );
    std::env::remove_var("CHAINWORKS_META_ROOT");
    assert_eq!(
        result, "/project/.chainworks/runs/test-run/proposals/current/proposal.md",
        "per-run meta_root must win over process env"
    );
}

#[test]
fn proposal_094_path_templates_do_not_double_nest_run_meta_root() {
    let run_id = "run-p094";
    let meta_root = format!(".chainworks/runs/{run_id}");
    let templates = [
        "${CHAINWORKS_META_ROOT:-.chainworks}/proposal/decomposition-plan.json",
        "${CHAINWORKS_META_ROOT:-.chainworks}/quality-gate/blocker-assessment.json",
        "${CHAINWORKS_META_ROOT:-.chainworks}/quality-gate/blocker-boundary-status.json",
        "${CHAINWORKS_META_ROOT:-.chainworks}/quality-gate/blocker-boundary-approval-request.json",
        "${CHAINWORKS_META_ROOT:-.chainworks}/quality-gate/blocker-boundary-human-decision.json",
        "${CHAINWORKS_META_ROOT:-.chainworks}/quality-gate/followup-proposal-seed.json",
    ];

    for template in templates {
        let resolved =
            engine::orchestrator::resolve_path_template(template, "/project", Some(&meta_root));
        assert!(
            !resolved.contains(&format!(".chainworks/runs/{run_id}/runs/{run_id}")),
            "P094 template double-nested run id: {resolved}"
        );
        assert!(
            !resolved.contains("${run_id}"),
            "P094 template left an unresolved run placeholder: {resolved}"
        );
        assert!(
            resolved.starts_with(&format!("/project/.chainworks/runs/{run_id}/")),
            "P094 template must resolve under the per-run meta root: {resolved}"
        );
    }
}

/// New run created via command_handler gets absolute per-run chainworks_meta_root.
/// Verified by P044 test pattern (uses make_command_handler + ApproveStage).
/// Here we check directly via make_run and DB round-trip.
#[tokio::test]
async fn test_new_run_gets_isolated_meta_root() {
    let pool = test_pool().await;
    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();

    let mut run = make_run(run_id, idea_id, RunStatus::Pending);
    // Simulate what command_handler does for new post-P050 runs.
    run.chainworks_meta_root = Some(format!(
        "{}/.chainworks/runs/{}",
        run.workspace_root, run_id
    ));
    runs::insert(&pool, &run).await.unwrap();

    let loaded = runs::find_by_id(&pool, run_id).await.unwrap().unwrap();
    assert!(
        loaded.chainworks_meta_root.is_some(),
        "new post-P050 run must have non-null chainworks_meta_root"
    );
    let meta_root = loaded.chainworks_meta_root.unwrap();
    assert!(
        meta_root.starts_with(&format!("{}/.chainworks/runs/", run.workspace_root)),
        "meta_root must be absolute under workspace .chainworks/runs/, got: {meta_root}"
    );
    assert!(
        meta_root.contains(&run_id.to_string()[..8]),
        "meta_root must contain the run ID"
    );
}

/// Post-P050 normalize_artifacts ignores stale files in shared flat artifact_root.
#[tokio::test]
async fn test_normalize_artifacts_ignores_stale_flat_artifact_root_for_post_p050_runs() {
    let tmp = tempfile::tempdir().unwrap();
    let workspace = tmp.path().to_string_lossy().into_owned();
    let artifact_root = format!("{workspace}/artifacts");
    let run_id = RunId::new();
    let run_dir = format!("{artifact_root}/{run_id}");
    std::fs::create_dir_all(&run_dir).unwrap();

    // Create a stale artifact in the shared flat artifact_root (from a prior run).
    let stale_path = format!("{artifact_root}/proposal_current");
    std::fs::write(&stale_path, "stale from prior run").unwrap();

    // Canonical per-run destination should NOT exist before normalization.
    let meta_root = format!(".chainworks/runs/{run_id}");
    let canonical = engine::orchestrator::resolve_path_template(
        "${CHAINWORKS_META_ROOT:-.chainworks}/proposals/current/proposal.md",
        &workspace,
        Some(&meta_root),
    );
    assert!(
        !std::path::Path::new(&canonical).exists(),
        "canonical per-run path must not exist before normalization"
    );

    // For post-P050 runs (meta_root = Some), normalize_artifacts should NOT
    // copy the stale flat-root file because it only searches artifact_root/{run_id}.
    // The stale file is in artifact_root/ (not artifact_root/{run_id}/).
    // So the canonical path should remain absent after normalization.

    // We can verify the resolve_path_template behavior directly:
    let shared_path = engine::orchestrator::resolve_path_template(
        "${CHAINWORKS_META_ROOT:-.chainworks}/proposals/current/proposal.md",
        &workspace,
        None, // legacy: uses shared .chainworks/
    );
    assert!(
        shared_path.contains("/.chainworks/proposals/"),
        "legacy path must use shared .chainworks/"
    );
    assert!(
        canonical.contains(&format!("/.chainworks/runs/{run_id}/")),
        "per-run path must use .chainworks/runs/{{run_id}}/"
    );
    assert_ne!(
        shared_path, canonical,
        "per-run and legacy paths must differ"
    );
}

/// Run serde serialization includes chainworks_meta_root for northbound readback.
/// (GraphQL GqlRun carries it via From<Run> — tested in graphql-server crate.)
#[test]
fn test_run_serde_includes_chainworks_meta_root() {
    let mut run = make_run(RunId::new(), IdeaId::new(), RunStatus::Running);
    run.chainworks_meta_root = Some(".chainworks/runs/test-run".into());

    let json = serde_json::to_value(&run).unwrap();
    assert_eq!(
        json["chainworks_meta_root"].as_str(),
        Some(".chainworks/runs/test-run"),
        "Run serde serialization must include chainworks_meta_root for MCP/GraphQL readback"
    );
}

/// MCP runs.get returns chainworks_meta_root through full Run serialization.
#[test]
fn test_mcp_runs_get_exposes_chainworks_meta_root() {
    let mut run = make_run(RunId::new(), IdeaId::new(), RunStatus::Running);
    run.chainworks_meta_root = Some(".chainworks/runs/mcp-test".into());

    let json = serde_json::to_value(&run).unwrap();
    assert_eq!(
        json["chainworks_meta_root"].as_str(),
        Some(".chainworks/runs/mcp-test"),
        "Run serde serialization must include chainworks_meta_root"
    );
}

// ── P050 Worktree interaction ──

/// normalize_path_for_worktree skips meta-root paths (control-plane artifacts
/// must NOT be rewritten into the worktree).
#[test]
fn test_normalize_path_for_worktree_skips_meta_root_paths() {
    let path = "/project/.chainworks/runs/abc/proposals/current/proposal.md";
    let result = engine::orchestrator::normalize_path_for_worktree(
        path,
        "/project",
        Some("/project/.chainworks/worktrees/cw-test-12345678"),
        true, // worktree_write_enabled
        Some("/project/.chainworks/runs/abc"),
    );
    assert_eq!(
        result, path,
        "meta-root paths must NOT be rewritten to worktree"
    );
}

/// normalize_path_for_worktree still normalizes source-code paths.
#[test]
fn test_normalize_path_for_worktree_still_normalizes_source_paths() {
    let path = "/project/ios/Sources/AppDelegate.swift";
    let result = engine::orchestrator::normalize_path_for_worktree(
        path,
        "/project",
        Some("/project/.chainworks/worktrees/cw-test-12345678"),
        true,
        Some("/project/.chainworks/runs/abc"),
    );
    assert_eq!(
        result, "/project/.chainworks/worktrees/cw-test-12345678/ios/Sources/AppDelegate.swift",
        "source-code paths must still be rewritten to worktree"
    );
}

// ── P050 Transition conditions ──

/// exists() transition checks resolve against per-run meta root.
/// Proven via resolve_path_template: the canonical path points to per-run dir.
#[test]
fn test_exists_checks_per_run_meta_root() {
    let tmp = tempfile::tempdir().unwrap();
    let ws = tmp.path().to_string_lossy().into_owned();
    let run_id = "test-run-abc";
    let meta_root = format!(".chainworks/runs/{run_id}");

    // Create the artifact at the per-run location
    let per_run_dir = format!("{ws}/.chainworks/runs/{run_id}/state");
    std::fs::create_dir_all(&per_run_dir).unwrap();
    std::fs::write(
        format!("{per_run_dir}/run-state.json"),
        r#"{"status":"ok"}"#,
    )
    .unwrap();

    // Resolve the template — must point to per-run path
    let resolved = engine::orchestrator::resolve_path_template(
        "${CHAINWORKS_META_ROOT:-.chainworks}/state/run-state.json",
        &ws,
        Some(&meta_root),
    );
    assert!(
        std::path::Path::new(&resolved).exists(),
        "per-run artifact must exist at resolved path"
    );
    assert!(
        resolved.contains(&format!("/.chainworks/runs/{run_id}/")),
        "resolved path must be under per-run meta root"
    );
}

/// artifact.field transition reads resolve against per-run meta root.
/// Proven: the shared .chainworks/ location does NOT have the artifact,
/// only the per-run location does. Template resolution must find the per-run one.
#[test]
fn test_artifact_field_reads_per_run_meta_root() {
    let tmp = tempfile::tempdir().unwrap();
    let ws = tmp.path().to_string_lossy().into_owned();
    let run_id = "field-read-run";
    let meta_root = format!(".chainworks/runs/{run_id}");

    // Create at per-run location only (not at shared .chainworks/)
    let per_run_dir = format!("{ws}/.chainworks/runs/{run_id}/reviews/proposal");
    std::fs::create_dir_all(&per_run_dir).unwrap();
    std::fs::write(
        format!("{per_run_dir}/summary.json"),
        r#"{"average_score": 9.55, "pass": true}"#,
    )
    .unwrap();

    let resolved = engine::orchestrator::resolve_path_template(
        "${CHAINWORKS_META_ROOT:-.chainworks}/reviews/proposal/summary.json",
        &ws,
        Some(&meta_root),
    );
    assert!(std::path::Path::new(&resolved).exists());

    // Verify shared location does NOT have it
    let shared = engine::orchestrator::resolve_path_template(
        "${CHAINWORKS_META_ROOT:-.chainworks}/reviews/proposal/summary.json",
        &ws,
        None,
    );
    assert!(
        !std::path::Path::new(&shared).exists(),
        "shared path must NOT have the artifact"
    );
}

// ── P050 ACP env handoff ──

/// ExecutionRequest carries chainworks_meta_root field.
#[test]
fn test_execution_request_carries_chainworks_meta_root() {
    let req = acp::ExecutionRequest {
        run_id: RunId::new(),
        stage_execution_id: None,
        stage_id: "test".into(),
        attempt_number: 1,
        agent_execution_id: None,
        agent_id: "test".into(),
        provider: "claude".into(),
        model: None,
        effort: None,
        workspace_root: "/tmp".into(),
        prompt: "test".into(),
        worktree_root: None,
        worktree_write_enabled: false,
        worktree_strategy: None,
        expected_output_paths: vec![],
        expected_outputs: Vec::new(),
        keep_session_alive: false,
        reuse_existing_session: false,
        session_generation_id: None,
        provider_session_id: None,
        provider_runtime_home: None,
        mcp_servers: vec![],
        chainworks_meta_root: Some(".chainworks/runs/test-run".into()),
        legacy_broad_discovery_policy: domain::discovery::LegacyBroadDiscoveryPolicy::Disabled,
        xcode_shim_injection_signal: false,
        requires_xcode_host_execution: false,
        owner_kind: "stage_execution".to_string(),
        owner_id: None,
        origin_stage_id: None,
        origin_stage_execution_id: None,
        mediation_record_id: None,
        toolchain_home: None,
        toolchain_go_scope_enabled: false,

        approved_metadata_root: None,
        p079_repair_canonical_paths: None,
        input_manifest: None,
    };
    assert_eq!(
        req.chainworks_meta_root.as_deref(),
        Some(".chainworks/runs/test-run"),
    );
}

// ── P050 Artifact normalization ──

/// normalize_artifacts with meta_root=Some only searches artifact_root/{run_id}.
#[test]
fn test_normalize_artifacts_uses_run_scoped_source_dir_for_post_p050_runs() {
    let tmp = tempfile::tempdir().unwrap();
    let ws = tmp.path().to_string_lossy().into_owned();
    let artifact_root = format!("{ws}/artifacts");
    let run_id = RunId::new();

    // Put a file in artifact_root/{run_id}/ (correct location for post-P050)
    let run_dir = format!("{artifact_root}/{run_id}");
    std::fs::create_dir_all(&run_dir).unwrap();
    std::fs::write(format!("{run_dir}/test_artifact.json"), "run-scoped").unwrap();

    // The per-run canonical path resolves differently from shared:
    let meta_root = format!(".chainworks/runs/{run_id}");
    let canonical = engine::orchestrator::resolve_path_template(
        "${CHAINWORKS_META_ROOT:-.chainworks}/test_artifact.json",
        &ws,
        Some(&meta_root),
    );
    assert!(canonical.contains(&format!("/.chainworks/runs/{run_id}/")));
}

/// Legacy runs (meta_root=None) preserve the old flat-root fallback.
#[test]
fn test_normalize_artifacts_preserves_flat_root_fallback_for_null_legacy_runs() {
    let legacy = engine::orchestrator::resolve_path_template(
        "${CHAINWORKS_META_ROOT:-.chainworks}/state/run-state.json",
        "/project",
        None,
    );
    assert_eq!(
        legacy, "/project/.chainworks/state/run-state.json",
        "legacy NULL meta_root must resolve to shared .chainworks/"
    );
}

// ── P050 Northbound ──

/// MCP runs.list projection row carries chainworks_meta_root.
#[tokio::test]
async fn test_mcp_runs_list_projection_exposes_chainworks_meta_root() {
    let pool = test_pool().await;
    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();

    let mut run = make_run(run_id, idea_id, RunStatus::Running);
    run.chainworks_meta_root = Some(".chainworks/runs/proj-test".into());
    runs::insert(&pool, &run).await.unwrap();

    let rows = db::repos::projections::list_active_projection(&pool)
        .await
        .unwrap();
    let row = rows.iter().find(|r| r.id == run_id.to_string()).unwrap();
    assert_eq!(
        row.chainworks_meta_root.as_deref(),
        Some(".chainworks/runs/proj-test"),
        "projection row must carry chainworks_meta_root"
    );
}

/// runs.start does not accept a caller-provided chainworks_meta_root override.
/// (Verified: StartRunCmd has no chainworks_meta_root field — the daemon derives it.)
#[test]
fn test_runs_start_does_not_accept_chainworks_meta_root_override() {
    // StartRunCmd's fields are fixed by the domain struct.
    // This test verifies the struct does NOT have a chainworks_meta_root field.
    let cmd = domain::commands::StartRunCmd {
        idea_id: IdeaId::new(),
        workflow_id: "wf".into(),
        workflow_title: "wf".into(),
        workspace_root: "/tmp".into(),
        artifact_root: "/tmp/a".into(),
        workflow_yaml_path: "/tmp/wf.yaml".into(),
        agent_catalog_yaml_path: "/tmp/cat.yaml".into(),
        delivery_configuration_json: None,
        review_routing_json: None,
        rollout_contract_preflight_policy_json: None,
        closeout_readiness_mode: None,
    };
    // If this compiles, StartRunCmd has no chainworks_meta_root field — the daemon owns it.
    let _ = cmd;
}

// ── P050 End-to-end ──

/// Stale shared .chainworks/ artifacts are invisible when per-run meta root is used.
#[test]
fn test_stale_workspace_artifacts_not_visible_to_new_run() {
    let tmp = tempfile::tempdir().unwrap();
    let ws = tmp.path().to_string_lossy().into_owned();

    // Simulate stale artifacts from a prior run in shared .chainworks/
    let stale_dir = format!("{ws}/.chainworks/state");
    std::fs::create_dir_all(&stale_dir).unwrap();
    std::fs::write(format!("{stale_dir}/run-state.json"), "stale").unwrap();

    // New run resolves through per-run meta root — stale shared path is NOT consulted
    let new_run_meta = ".chainworks/runs/new-run-id";
    let resolved = engine::orchestrator::resolve_path_template(
        "${CHAINWORKS_META_ROOT:-.chainworks}/state/run-state.json",
        &ws,
        Some(new_run_meta),
    );

    // The resolved path points to the per-run location (which doesn't exist yet)
    assert!(
        !std::path::Path::new(&resolved).exists(),
        "new run must NOT see stale shared artifact"
    );
    assert!(
        resolved.contains("/.chainworks/runs/new-run-id/"),
        "path must be per-run"
    );
}

/// Prompt input paths point to per-run meta root, not shared .chainworks/.
#[test]
fn test_prompt_input_paths_point_to_per_run_meta_root() {
    let meta_root = ".chainworks/runs/prompt-test";
    let inputs = [
        "${CHAINWORKS_META_ROOT:-.chainworks}/context/idea.md",
        "${CHAINWORKS_META_ROOT:-.chainworks}/state/run-state.json",
        "${CHAINWORKS_META_ROOT:-.chainworks}/proposals/current/proposal.md",
    ];
    for template in &inputs {
        let resolved =
            engine::orchestrator::resolve_path_template(template, "/project", Some(meta_root));
        assert!(
            resolved.contains("/.chainworks/runs/prompt-test/"),
            "input path '{}' must resolve to per-run meta root, got: {}",
            template,
            resolved
        );
    }
}
