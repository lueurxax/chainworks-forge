use super::*;
use db::repos::{
    review_source_access::{configure, PolicyRule, Recipient},
    runs, workflow_conflicts,
};
use domain::workflow_conflict::ImplementationHandoffStatus;

pub(super) async fn record_handoff(f: &Fixture, title: &str) -> Result<String> {
    let run = runs::find_by_id(&f.pool, f.run).await?.unwrap();
    sqlx::query("UPDATE ideas SET title=$1 WHERE id=$2")
        .bind(title)
        .bind(run.idea_id.to_string())
        .execute(&f.pool)
        .await?;
    let idea = db::repos::ideas::find_by_id(&f.pool, run.idea_id)
        .await?
        .unwrap();
    for args in [
        &["init", "-b", "main"][..],
        &[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "commit",
            "--allow-empty",
            "-m",
            "fixture",
        ],
    ] {
        let git = std::process::Command::new("git")
            .current_dir(f.root.path())
            .args(args)
            .output()?;
        anyhow::ensure!(git.status.success(), "temporary repository creation failed");
    }
    let tree = engine::worktree::WorktreeProvisioner::provision(
        &run.workspace_root,
        run.id,
        &idea.title,
        Some("main"),
    )
    .await?;
    runs::update_worktree_fields(
        &f.pool,
        f.run,
        &tree.worktree_root,
        &tree.base_branch,
        &tree.base_revision,
        &tree.target_branch,
    )
    .await?;
    let run = runs::find_by_id(&f.pool, f.run).await?.unwrap();
    let status = ImplementationHandoffStatus {
        schema_version: ImplementationHandoffStatus::SCHEMA_VERSION.into(),
        run_id: run.id.to_string(),
        current_state_id: "implementation".into(),
        task_name: "code_writer".into(),
        required_input_artifacts: vec![],
        available_input_artifacts: vec![],
        missing_input_artifacts: vec![],
        approved_proposal_present: false,
        approved_proposal_artifact_id: None,
        approved_proposal_digest: None,
        worktree_root: run.worktree_root,
        workspace_root: run.workspace_root,
        artifact_root: run.artifact_root,
        code_writer_start_status: "not_queued".into(),
        status: "not_required".into(),
        missing_handoff_outputs: vec![],
        last_handoff_agent_execution_id: None,
        retryable_from: Some("implementation_handoff:implementation".into()),
        blocked_before_code_reason: None,
        updated_at: chrono::Utc::now(),
    };
    workflow_conflicts::upsert_implementation_handoff_status(&f.pool, &status).await?;
    // The full report resource also returns operator-grade ACP permission
    // receipts. Their normalized path is copied by the native transport.
    let agent = domain::ids::AgentExecutionId::new();
    sqlx::query("INSERT INTO agent_executions(id,stage_execution_id,agent_id,provider,status,started_at) VALUES($1,$2,'code_writer','fixture','completed',$3)")
        .bind(agent.to_string()).bind(&f.stage).bind(status.updated_at.to_rfc3339()).execute(&f.pool).await?;
    db::repos::agent_execution_runtime_receipts::upsert(
        &f.pool,
        &domain::agent::AgentExecutionRuntimeReceiptRecord {
            agent_execution_id: agent,
            provider: "fixture".into(),
            transport_family: "acp".into(),
            status: "completed".into(),
            failure_phase: None,
            event_count: 1,
            last_event_kind: None,
            last_event_at_ms: None,
            receipt_json:
                json!({"permission_roundtrips":[{"p079_normalized_path":tree.worktree_root}]})
                    .to_string(),
            created_at: status.updated_at,
            updated_at: status.updated_at,
        },
    )
    .await?;
    Ok(tree.worktree_root)
}

#[tokio::test]
async fn p113_complete_reports_admit_shared_idea_for_handoff() -> Result<()> {
    let origin = Fixture::new().await?;
    let target = Fixture::on(origin.pool.clone()).await?;
    sqlx::query("UPDATE runs SET idea_id=(SELECT idea_id FROM runs WHERE id=$1) WHERE id=$2")
        .bind(origin.run.to_string())
        .bind(target.run.to_string())
        .execute(&target.pool)
        .await?;
    let worktree = record_handoff(&target, "Private Handoff Nimbus").await?;
    assert!(worktree.contains("private-handoff-nimbus"));
    let allowed = Principal::new("handoff-reader", PrincipalClass::Operator);
    let denied = Principal::new("handoff-denied", PrincipalClass::Operator);
    let mut scoped = Principal::new("handoff-legacy-only", PrincipalClass::Operator);
    scoped.run_scope = Some(vec![target.run.to_string()]);
    let schema = async_graphql::Schema::build(
        graphql_server::schema::QueryRoot,
        async_graphql::EmptyMutation,
        async_graphql::EmptySubscription,
    )
    .data(target.pool.clone())
    .finish();

    for restricted in [false, true] {
        if restricted {
            super::upgrade_quarantine::freeze_v1_workflow(&origin).await?;
            configure(
                &origin.pool,
                origin.run,
                0,
                &[PolicyRule {
                    recipient: Recipient::Principal {
                        run_id: origin.run,
                        principal_id: denied.id.clone(),
                    },
                    source_name: "input.idea".into(),
                    allowed: false,
                }],
            )
            .await?;
        }
        for reader in [&allowed, &denied, &scoped] {
            let visible = !restricted || reader.id == allowed.id;
            let report = target
                .call(reader, "reports.get", json!({"run_id":target.run}))
                .await;
            let resource =
                super::idea_seed::resource(&target, reader, &format!("report://{}", target.run))
                    .await;
            let gql = schema
                .execute(
                    async_graphql::Request::new(format!(
                        "{{run(id:\"{}\"){{id implementationHandoffStatusJson}}}}",
                        target.run
                    ))
                    .data(reader.clone()),
                )
                .await;
            assert!(gql.errors.is_empty(), "{:?}", gql.errors);
            let gql = gql.data.into_json()?;
            assert_eq!(gql["run"]["id"], target.run.to_string());
            if visible {
                let report = payload(report);
                let truth = report["reports"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|r| r["name"] == "mcp_execution_truth")
                    .unwrap();
                assert_eq!(
                    truth["implementation_handoff_status"]["worktree_root"],
                    worktree
                );
                assert!(resource.error.is_none(), "{:?}", resource.error);
                let resource: Value = serde_json::from_str(
                    resource.result.unwrap()["contents"][0]["text"]
                        .as_str()
                        .unwrap(),
                )?;
                assert_eq!(resource["run_id"], target.run.to_string());
                assert_eq!(
                    resource["agent_executions"][0]["runtime_facts"]["runtime_receipt"]
                        ["permission_roundtrips"][0]["p079_normalized_path"],
                    worktree
                );
                assert_eq!(
                    gql["run"]["implementationHandoffStatusJson"]["worktree_root"],
                    worktree
                );
            } else {
                assert!(gql["run"]["implementationHandoffStatusJson"].is_null());
                assert_eq!(code(report), "not_found");
                assert_eq!(code(resource), "not_found");
            }
        }
    }
    let missing = RunId::new();
    assert_eq!(
        code(
            target
                .call(&denied, "reports.get", json!({"run_id":missing}))
                .await
        ),
        "not_found"
    );
    assert_eq!(
        code(super::idea_seed::resource(&target, &denied, &format!("report://{missing}")).await),
        "not_found"
    );
    Ok(())
}
