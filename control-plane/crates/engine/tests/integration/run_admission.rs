#[tokio::test]
async fn governed_catalog_snapshot_retrofit_updates_blocked_run_escalation_policy_only() {
    let pool = test_pool().await;
    let handler = make_command_handler(pool.clone());
    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();

    let workflow_path = format!(
        "{}/../../../examples/workflows/full-mvp-live.yaml",
        env!("CARGO_MANIFEST_DIR")
    );
    let catalog_path = test_agent_catalog_yaml_path();
    let current_plan = workflow::compiler::compile(&workflow_path, &catalog_path).unwrap();
    let mut old_catalog_snapshot: serde_json::Value =
        serde_json::from_str(&current_plan.catalog_snapshot_json).unwrap();
    old_catalog_snapshot
        .as_object_mut()
        .unwrap()
        .remove("escalation_policies");
    let old_catalog_snapshot_json = serde_json::to_string(&old_catalog_snapshot).unwrap();
    let old_catalog_snapshot_hash = sha256_hex(&old_catalog_snapshot_json);

    let mut run = make_run(run_id, idea_id, RunStatus::Blocked);
    run.workflow_id = "full_mvp_live".into();
    run.workflow_title = "Full MVP Live".into();
    run.current_state = Some("state_7_implementation_started".into());
    run.workflow_yaml_path = Some(workflow_path);
    run.agent_catalog_yaml_path = Some(catalog_path);
    run.workflow_snapshot_hash = Some(current_plan.workflow_snapshot_hash.clone());
    run.workflow_snapshot_json = Some(current_plan.workflow_snapshot_json.clone());
    run.catalog_snapshot_hash = Some(old_catalog_snapshot_hash.clone());
    run.catalog_snapshot_json = Some(old_catalog_snapshot_json);
    runs::insert(&pool, &run).await.unwrap();

    let commanded = handler
        .handle(
            Command::RetrofitCatalogSnapshot(RetrofitCatalogSnapshotCmd {
                run_id,
                expected_catalog_snapshot_hash: old_catalog_snapshot_hash.clone(),
                reason: "backfill P058 escalation policy for a pre-policy blocked run".into(),
                scope: Default::default(),
            }),
            operator_mcp_caller("runs.retrofit_catalog_snapshot"),
        )
        .await
        .unwrap();

    let CommandResult::CatalogSnapshotRetrofitted {
        previous_catalog_snapshot_hash,
        new_catalog_snapshot_hash,
        applied_policy_ids,
        ..
    } = commanded.result
    else {
        panic!("unexpected command result");
    };
    assert_eq!(previous_catalog_snapshot_hash, old_catalog_snapshot_hash);
    assert_eq!(
        new_catalog_snapshot_hash,
        current_plan.catalog_snapshot_hash
    );
    assert_eq!(
        applied_policy_ids,
        vec!["lead_implementation_start_quota_escalation".to_string()]
    );

    let loaded = runs::find_by_id(&pool, run_id).await.unwrap().unwrap();
    assert_eq!(
        loaded.catalog_snapshot_hash.as_deref(),
        Some(current_plan.catalog_snapshot_hash.as_str())
    );
    let updated_plan = workflow::compiler::compile_from_snapshot_json(
        loaded.workflow_snapshot_json.as_deref().unwrap(),
        loaded.catalog_snapshot_json.as_deref().unwrap(),
        loaded.agent_catalog_yaml_path.as_deref().unwrap(),
    )
    .unwrap();
    assert_eq!(updated_plan.escalation_policies.len(), 1);
}

/// Starting a run must persist the frozen delivery configuration JSON on the
/// run record so downstream release logic can consume it.
#[tokio::test]
async fn test_start_run_persists_delivery_configuration_json() {
    let pool = test_pool().await;

    let idea_id = IdeaId::new();
    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();

    let handler = make_command_handler(pool.clone());
    let workspace = tempfile::tempdir().unwrap();
    let repo = tempfile::tempdir().unwrap();
    initialize_git_repo_with_main(repo.path());
    let worktrees = tempfile::tempdir().unwrap();
    let delivery_configuration_json = Some(format!(
        r#"{{
            "repo_identifier":"repo-1",
            "repo_root":"{}",
            "base_branch":"main",
            "worktree_base_path":"{}",
            "target_branch":"cw/release",
            "release_target_id":"app-store"
        }}"#,
        repo.path().display(),
        worktrees.path().display()
    ));

    let commanded = handler
        .handle(
            Command::StartRun(StartRunCmd {
                idea_id,
                workflow_id: "wf-start".into(),
                workflow_title: "Start Run".into(),
                workspace_root: workspace.path().to_string_lossy().into_owned(),
                artifact_root: "/tmp/art".into(),
                workflow_yaml_path: test_workflow_yaml_path(),
                agent_catalog_yaml_path: test_agent_catalog_yaml_path(),
                delivery_configuration_json: delivery_configuration_json.clone(),
                review_routing_json: None,
                rollout_contract_preflight_policy_json: None,
                closeout_readiness_mode: None,
            }),
            CallerContext::test_fixture(),
        )
        .await
        .unwrap();

    let run_id = match commanded.result {
        engine::command_handler::CommandResult::RunStarted { run_id } => run_id,
        engine::command_handler::CommandResult::StartRunBlockedByDeliveryPreflight(blocked) => {
            panic!(
                "delivery preflight unexpectedly blocked test run: {:?}",
                blocked.delivery_preflight.checks
            )
        }
        _ => panic!("unexpected command result"),
    };

    let run = runs::find_by_id(&pool, run_id).await.unwrap().unwrap();
    assert_eq!(run.delivery_configuration_json, delivery_configuration_json);
    let meta_root = run
        .chainworks_meta_root
        .as_deref()
        .expect("StartRun derives a per-run meta root");
    let absolute_meta_root = workspace.path().join(meta_root);
    assert!(
        absolute_meta_root.is_dir(),
        "StartRun must create per-run meta root before first invocation"
    );
    for child in ["artifacts", "context", "state", "summaries"] {
        assert!(
            absolute_meta_root.join(child).is_dir(),
            "StartRun must create {child} under the per-run meta root"
        );
    }
    let routing_json = run
        .review_routing_json
        .as_deref()
        .expect("P060 run start defaults review routing to dynamic");
    let routing_options: domain::routing::ReviewRoutingOptions =
        serde_json::from_str(routing_json).expect("routing JSON is canonical ReviewRoutingOptions");
    assert_eq!(
        routing_options.mode,
        domain::routing::ReviewRoutingMode::Dynamic
    );
    assert_eq!(
        run.workflow_family.as_deref(),
        Some("proposal_to_release"),
        "new runs must freeze workflow family from parsed workflow metadata with id fallback"
    );
    assert_eq!(run.project_key.as_deref(), Some("untagged"));
    assert_eq!(run.risk_class.as_deref(), Some("standard"));
    assert_eq!(run.stack.as_deref(), Some("unknown"));
    assert_eq!(
        run.workflow_snapshot_hash.as_deref().map(str::len),
        Some(64)
    );
    assert_eq!(run.catalog_snapshot_hash.as_deref().map(str::len), Some(64));
    assert!(run
        .workflow_snapshot_json
        .as_deref()
        .unwrap_or_default()
        .contains("proposal_to_release"));
    assert!(run
        .catalog_snapshot_json
        .as_deref()
        .unwrap_or_default()
        .contains("backend_profiles"));
}

#[tokio::test]
async fn p060_legacy_and_shadow_modes_dispatch_fixed_quartet_on_dynamic_workflow() {
    async fn assert_mode_dispatches_fixed_quartet(
        routing_options: Option<domain::routing::ReviewRoutingOptions>,
        expect_shadow_plan: bool,
    ) {
        let mode_label = routing_options
            .as_ref()
            .map(|options| format!("{:?}", options.mode))
            .unwrap_or_else(|| "missing_review_routing_json".into());
        let _env_lock = META_ROOT_ENV_LOCK.lock().await;
        let pool = test_pool().await;
        let idea_id = IdeaId::new();
        ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();

        let tmp = tempfile::tempdir().unwrap();
        let artifact_root = tmp.path().join("artifacts");
        std::fs::create_dir_all(&artifact_root).unwrap();

        let run_id = RunId::new();
        let mut run = make_run(run_id, idea_id, RunStatus::Running);
        run.current_state = Some("state_4_proposal_reviewed".into());
        run.artifact_root = artifact_root.to_string_lossy().into_owned();
        run.workflow_yaml_path = Some(test_workflow_yaml_path());
        run.agent_catalog_yaml_path = Some(test_agent_catalog_yaml_path());
        run.review_routing_json = routing_options
            .as_ref()
            .map(|options| serde_json::to_string(options).unwrap());
        runs::insert(&pool, &run).await.unwrap();

        let stage_execution_id = StageExecutionId::new();
        let mut stage = make_stage(stage_execution_id, run_id, StageStatus::Pending);
        stage.stage_id = "state_4_proposal_reviewed".into();
        stage.label = "Proposal reviewed".into();
        stages::insert(&pool, &stage).await.unwrap();

        let events = event_bus::new_bus(64);
        let work_queue = WorkQueue::new(pool.clone());
        let orchestrator = Orchestrator::new(pool.clone(), events, work_queue);
        orchestrator.advance_run(run_id).await.unwrap();

        let invoke_items: Vec<_> = work_items::list_by_run(&pool, run_id)
            .await
            .unwrap()
            .into_iter()
            .filter(|w| w.kind == db::work_item::WorkItemKind::InvokeAgent)
            .collect();
        let mut dispatched: Vec<String> = invoke_items
            .iter()
            .map(|item| {
                serde_json::from_str::<serde_json::Value>(&item.payload_json)
                    .unwrap()
                    .get("agent_id")
                    .and_then(|value| value.as_str())
                    .unwrap()
                    .to_string()
            })
            .collect();
        dispatched.sort();

        let mut expected = vec![
            "proposal_reviewer_architect".to_string(),
            "proposal_reviewer_product_owner".to_string(),
            "proposal_reviewer_ui".to_string(),
            "proposal_reviewer_ux".to_string(),
        ];
        expected.sort();
        assert_eq!(
            dispatched, expected,
            "{mode_label} must dispatch the original fixed reviewer quartet on the migrated dynamic workflow"
        );

        for item in invoke_items {
            let payload: serde_json::Value = serde_json::from_str(&item.payload_json).unwrap();
            assert_eq!(
                payload
                    .get("p060_dispatch_mode")
                    .and_then(|value| value.as_str()),
                Some("legacy_fixed"),
                "{mode_label} fixed-quartet dispatch must carry legacy dispatch-mode truth"
            );
        }

        let plan_path = artifact_root.join("routing/agent-selection-plan.v1.json");
        assert!(
            plan_path.exists(),
            "{mode_label} must emit a plan/readback artifact for audit"
        );
        let plan: domain::routing::AgentSelectionPlanV1 =
            serde_json::from_slice(&std::fs::read(&plan_path).unwrap()).unwrap();
        assert_eq!(plan.mode, domain::routing::ReviewRoutingMode::LegacyFixed);

        if expect_shadow_plan {
            let shadow_plan_path =
                artifact_root.join("routing/agent-selection-plan.shadow.v1.json");
            assert!(
                shadow_plan_path.exists(),
                "shadow_dynamic must preserve the observed dynamic plan separately from fixed dispatch"
            );
        }
    }

    assert_mode_dispatches_fixed_quartet(
        Some(domain::routing::ReviewRoutingOptions {
            mode: domain::routing::ReviewRoutingMode::LegacyFixed,
            ..Default::default()
        }),
        false,
    )
    .await;
    assert_mode_dispatches_fixed_quartet(
        Some(domain::routing::ReviewRoutingOptions {
            mode: domain::routing::ReviewRoutingMode::ShadowDynamic,
            ..Default::default()
        }),
        true,
    )
    .await;
    assert_mode_dispatches_fixed_quartet(
        Some(domain::routing::ReviewRoutingOptions {
            mode: domain::routing::ReviewRoutingMode::ShadowDynamic,
            force_include: vec!["proposal_reviewer_security".into()],
            force_exclude: vec!["proposal_reviewer_security".into()],
            ..Default::default()
        }),
        false,
    )
    .await;
    assert_mode_dispatches_fixed_quartet(None, false).await;
}

#[tokio::test]
async fn delivery_preflight_success_persists_run_owned_result() {
    let pool = test_pool().await;
    let idea_id = IdeaId::new();
    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();

    let repo = tempfile::tempdir().unwrap();
    initialize_git_repo_with_main(repo.path());
    let worktrees = tempfile::tempdir().unwrap();
    let delivery_configuration_json = Some(format!(
        r#"{{
            "repo_identifier":"repo-1",
            "repo_root":"{}",
            "base_branch":"main",
            "worktree_base_path":"{}",
            "target_branch":"cw/release",
            "release_target_id":"app-store"
        }}"#,
        repo.path().display(),
        worktrees.path().display()
    ));

    let handler = make_command_handler(pool.clone());
    let commanded = handler
        .handle(
            Command::StartRun(StartRunCmd {
                idea_id,
                workflow_id: "wf-start".into(),
                workflow_title: "Start Run".into(),
                workspace_root: "/tmp/ws".into(),
                artifact_root: "/tmp/art".into(),
                workflow_yaml_path: test_workflow_yaml_path(),
                agent_catalog_yaml_path: test_agent_catalog_yaml_path(),
                delivery_configuration_json,
                review_routing_json: None,
                rollout_contract_preflight_policy_json: None,
                closeout_readiness_mode: None,
            }),
            CallerContext::test_fixture(),
        )
        .await
        .unwrap();

    let run_id = match commanded.result {
        engine::command_handler::CommandResult::RunStarted { run_id } => run_id,
        _ => panic!("unexpected command result"),
    };

    let run = runs::find_by_id(&pool, run_id).await.unwrap().unwrap();
    let preflight = run
        .delivery_preflight_json
        .as_deref()
        .expect("delivery preflight should persist");
    assert!(preflight.contains(r#""passed":true"#));
    assert!(preflight.contains("repo_root_exists"));
}

#[tokio::test]
async fn delivery_preflight_failure_blocks_before_run_creation() {
    let pool = test_pool().await;
    let idea_id = IdeaId::new();
    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();

    let missing_repo = tempfile::tempdir().unwrap().path().join("missing");
    let worktrees = tempfile::tempdir().unwrap();
    let delivery_configuration_json = Some(format!(
        r#"{{
            "repo_identifier":"repo-1",
            "repo_root":"{}",
            "base_branch":"main",
            "worktree_base_path":"{}",
            "target_branch":"cw/release",
            "release_target_id":"app-store"
        }}"#,
        missing_repo.display(),
        worktrees.path().display()
    ));

    let handler = make_command_handler(pool.clone());
    let commanded = handler
        .handle(
            Command::StartRun(StartRunCmd {
                idea_id,
                workflow_id: "wf-start".into(),
                workflow_title: "Start Run".into(),
                workspace_root: "/tmp/ws".into(),
                artifact_root: "/tmp/art".into(),
                workflow_yaml_path: test_workflow_yaml_path(),
                agent_catalog_yaml_path: test_agent_catalog_yaml_path(),
                delivery_configuration_json,
                review_routing_json: None,
                rollout_contract_preflight_policy_json: None,
                closeout_readiness_mode: None,
            }),
            CallerContext::test_fixture(),
        )
        .await
        .unwrap();

    match commanded.result {
        engine::command_handler::CommandResult::StartRunBlockedByDeliveryPreflight(blocked) => {
            assert!(!blocked.delivery_preflight.passed);
            assert!(blocked
                .delivery_preflight
                .checks
                .iter()
                .any(|check| check.id == "repo_root_exists" && !check.passed));
        }
        _ => panic!("expected delivery preflight block"),
    }
    assert!(runs::list_by_idea(&pool, idea_id).await.unwrap().is_empty());
}

#[tokio::test]
async fn release_workflow_without_delivery_configuration_blocks_before_run_creation() {
    let pool = test_pool().await;
    let idea_id = IdeaId::new();
    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();

    let handler = make_command_handler(pool.clone());
    let commanded = handler
        .handle(
            Command::StartRun(StartRunCmd {
                idea_id,
                workflow_id: "wf-start".into(),
                workflow_title: "Start Run".into(),
                workspace_root: "/tmp/ws".into(),
                artifact_root: "/tmp/art".into(),
                workflow_yaml_path: test_workflow_yaml_path(),
                agent_catalog_yaml_path: test_agent_catalog_yaml_path(),
                delivery_configuration_json: None,
                review_routing_json: None,
                rollout_contract_preflight_policy_json: None,
                closeout_readiness_mode: None,
            }),
            CallerContext::test_fixture(),
        )
        .await
        .unwrap();

    match commanded.result {
        engine::command_handler::CommandResult::StartRunBlockedByDeliveryPreflight(blocked) => {
            assert!(!blocked.delivery_preflight.passed);
            assert!(blocked
                .delivery_preflight
                .checks
                .iter()
                .any(|check| check.id == "delivery_configuration_present" && !check.passed));
        }
        _ => panic!("expected missing delivery configuration to block release workflow start"),
    }
    assert!(runs::list_by_idea(&pool, idea_id).await.unwrap().is_empty());
}
