use std::sync::Arc;

use async_graphql::Request;
use chrono::Utc;
use db::repos::{artifact_contracts, ideas, runs};
use domain::artifact_contracts::{ActiveArtifactGenerationInput, ArtifactContractOverrideInput};
use domain::idea::{Idea, IdeaStatus};
use domain::ids::{ArtifactId, IdeaId, RunId};
use engine::command_handler::CommandHandler;
use engine::event_bus;
use engine::lifecycle_reporter::LifecycleReporter;
use engine::work_queue::WorkQueue;
use graphql_server::schema::build_schema;

#[path = "../../../test-support/northbound/contracts.rs"]
mod fixtures;
use fixtures::{make_run, test_pool};

async fn seed_p094_boundary_status(pool: &sqlx::SqlitePool, run_id: RunId) {
    fixtures::seed_p094_boundary_status(pool, run_id, "p094-graphql").await;
}

#[tokio::test]
async fn proposal_057_graphql_run_detail_exposes_canonical_artifact_contract_truth() {
    let pool = test_pool().await;
    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    ideas::insert(
        &pool,
        &Idea {
            id: idea_id,
            title: "Idea".into(),
            body: "Body".into(),
            workspace_root_path: None,
            project_key: None,
            status: IdeaStatus::Active,
            created_at: Utc::now(),
            archived_at: None,
        },
    )
    .await
    .unwrap();
    runs::insert(&pool, &make_run(run_id, idea_id))
        .await
        .unwrap();
    artifact_contracts::upsert_generation_and_rebuild(
        &pool,
        ActiveArtifactGenerationInput {
            run_id,
            artifact_id: ArtifactId::new(),
            contract_id: "prepush_review_v1".into(),
            canonical_path: "review/prepush.json".into(),
            raw_path: "review/prepush.json".into(),
            raw_status: "PASS_WITH_NOTES".into(),
            generation_id: "gen-1".into(),
            source_agent_execution_id: None,
            source_stage_execution_id: None,
            source_session_generation_id: None,
            source_work_item_id: None,
            supersedes_generation_id: None,
            output_settlement: domain::agent::AgentOutputSettlement::None,
            partial: false,
            warnings: vec![],
        },
    )
    .await
    .unwrap();
    artifact_contracts::create_override_and_rebuild(
        &pool,
        ArtifactContractOverrideInput {
            run_id,
            contract_id: "audit_report_v1".into(),
            override_type: "implementation_status".into(),
            from_status: "needs_code_fixes".into(),
            to_status: "implemented".into(),
            reason: "operator verified".into(),
            owner: "operator".into(),
            source_artifacts: vec![],
            expires_at_stage: "state_11_manual_release".into(),
            journal_id: "journal-1".into(),
        },
    )
    .await
    .unwrap();

    let events = event_bus::new_bus(16);
    let handler = Arc::new(CommandHandler::new(
        pool.clone(),
        events.clone(),
        WorkQueue::new(pool.clone()),
    ));
    let schema = build_schema(
        pool,
        handler,
        events.clone(),
        auth::PrincipalTable::test_fixture(),
        LifecycleReporter::new(15, "test-build", events.clone()),
    );
    let response = schema
        .execute(
            Request::new(format!(
                r#"{{ run(id: "{}") {{ activeArtifactIndexJson runStateProjectionJson operatorOverridesJson }} }}"#,
                run_id
            ))
            .data(auth::Principal::new(
                "operator",
                auth::PrincipalClass::Operator,
            )),
        )
        .await;
    assert!(
        response.errors.is_empty(),
        "graphql errors: {:?}",
        response.errors
    );
    let data = response.data.into_json().unwrap();
    let run = data.get("run").unwrap();
    let active: serde_json::Value = serde_json::from_str(
        run.get("activeArtifactIndexJson")
            .and_then(serde_json::Value::as_str)
            .unwrap(),
    )
    .unwrap();
    let overrides: serde_json::Value = serde_json::from_str(
        run.get("operatorOverridesJson")
            .and_then(serde_json::Value::as_str)
            .unwrap(),
    )
    .unwrap();
    assert_eq!(active["contracts"]["prepush_review_v1"]["status"], "pass");
    assert_eq!(overrides[0]["to_status"], "implemented");
}

#[tokio::test]
async fn proposal_094_graphql_run_detail_exposes_boundary_readback() {
    let pool = test_pool().await;
    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    ideas::insert(
        &pool,
        &Idea {
            id: idea_id,
            title: "Idea".into(),
            body: "Body".into(),
            workspace_root_path: None,
            project_key: None,
            status: IdeaStatus::Active,
            created_at: Utc::now(),
            archived_at: None,
        },
    )
    .await
    .unwrap();
    let boundary_root = std::env::temp_dir().join(format!("p094-graphql-{run_id}"));
    let mut run = make_run(run_id, idea_id);
    run.chainworks_meta_root = Some(boundary_root.to_string_lossy().into_owned());
    run.artifact_root = boundary_root.to_string_lossy().into_owned();
    runs::insert(&pool, &run).await.unwrap();
    seed_p094_boundary_status(&pool, run_id).await;

    let events = event_bus::new_bus(16);
    let handler = Arc::new(CommandHandler::new(
        pool.clone(),
        events.clone(),
        WorkQueue::new(pool.clone()),
    ));
    let schema = build_schema(
        pool,
        handler,
        events.clone(),
        auth::PrincipalTable::test_fixture(),
        LifecycleReporter::new(15, "test-build", events.clone()),
    );
    let response = schema
        .execute(
            Request::new(format!(
                r#"{{ run(id: "{}") {{ p094BoundaryReadbackJson }} }}"#,
                run_id
            ))
            .data(auth::Principal::new(
                "operator",
                auth::PrincipalClass::Operator,
            )),
        )
        .await;
    assert!(
        response.errors.is_empty(),
        "graphql errors: {:?}",
        response.errors
    );
    let data = response.data.into_json().unwrap();
    assert_eq!(
        data["run"]["p094BoundaryReadbackJson"]["blocker_boundary_status"]["primary_owner_class"],
        "external_evidence"
    );
    assert_eq!(
        data["run"]["p094BoundaryReadbackJson"]["blocker_boundary_status"]
            ["allowed_workflow_routes"],
        serde_json::json!(["state_9_blocker_boundary_approval"])
    );
    assert_eq!(
        data["run"]["p094BoundaryReadbackJson"]["blocker_boundary_status"]["blockers"][0]
            ["blocker_signature_id"],
        "sig-external-proof"
    );
    assert_eq!(
        data["run"]["p094BoundaryReadbackJson"]["blocker_boundary_approval_request"]["status"],
        "requested"
    );
}
