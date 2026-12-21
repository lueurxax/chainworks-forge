//! Opt-in readback of an isolated restored diagnostic namespace.
mod pg_fixture {
    include!(concat!(env!("CARGO_MANIFEST_DIR"), "/../db/src/test_postgres.rs"));
}
use acp::{
    execution_root::resolve_execution_root, xcode_headless_host::TrustedProject,
    xcode_headless_runtime::HeadlessProjectTrust, xcode_project_trust::ProjectTrustStore,
};
use engine::{
    agent_mission_context::validate_persisted_v1_payload_prompt,
    command_handler::compile_run_plan_for_run,
};

#[tokio::test]
#[ignore = "requires an isolated restored PostgreSQL namespace and run artifacts"]
async fn diagnose_saved_p070_admission_and_escalation() {
    let path = std::env::var("CHAINWORKS_DIAGNOSTIC_OBJECTS").unwrap();
    let owner = std::env::var("CHAINWORKS_DIAGNOSTIC_OWNER").unwrap().parse::<uuid::Uuid>().unwrap();
    let fixture = pg_fixture::server().await.unwrap();
    let options = (*fixture.connect_options()).clone().options([
        ("default_transaction_read_only","on".to_owned()),
        ("chainworks.store_id",owner.to_string()),
        ("search_path","pg_catalog,forge,public".to_owned()),
        ("chainworks.objects",path.clone())]);
    let pool = sqlx::postgres::PgPoolOptions::new().max_connections(2)
        .connect_with(options).await.unwrap();
    let _verified = db::session_store::Execution::inspect(pool.clone(),owner,std::path::Path::new(&path)).await.unwrap();
    let trust_path = std::path::Path::new(&path)
        .parent()
        .unwrap()
        .join("xcode-project-trust");
    assert!(!trust_path.exists(), "diagnostic precondition changed");
    for (run_id, stage) in [
        (
            "b0e74a3e-877e-4b6a-8b46-d0c0b587d094",
            "0fdb16a5-ecf9-4fbc-a7c7-0410c17f07e5",
        ),
        (
            "2478fbf5-3eb8-4e9d-b805-8b463edf5345",
            "ae0d1e23-6d37-4a97-a175-36d1f7c747c1",
        ),
        (
            "4520fcf0-373b-4a4a-9654-9aefffea8630",
            "4baaca3b-aed3-422c-96cb-325bb7a91625",
        ),
        (
            "0d3908d4-b551-47f3-bbb4-eb881ffebac4",
            "df831417-8bff-4c34-b06a-ef7b775f9f36",
        ),
    ] {
        let run = db::repos::runs::find_by_id(&pool, run_id.parse().unwrap())
            .await
            .unwrap()
            .unwrap();
        let plan = compile_run_plan_for_run(&run).unwrap().unwrap();
        let raw: String = sqlx::query_scalar("SELECT payload_json FROM work_items WHERE id = $1")
            .bind(format!("p058-invoke:{stage}:1"))
            .fetch_one(&pool)
            .await
            .unwrap();
        let payload: serde_json::Value = serde_json::from_str(&raw).unwrap();
        let result = validate_persisted_v1_payload_prompt(&plan, &payload);
        println!("{run_id}: saved payload validation = {result:?}");
        let agent = &plan.states["state_7_implementation_started"].tasks[1].agent;
        if run_id != "0d3908d4-b551-47f3-bbb4-eb881ffebac4" {
            assert!(result
                .unwrap_err()
                .to_string()
                .contains("'backend_profile_id' differs from frozen authority"));
            assert_eq!(
                payload["escalation_trigger_raw"],
                "provider_quota_exhausted"
            );
            assert!(payload["provider_health_fallback"].is_null());
            let mut control = payload.clone();
            for (key, value) in [
                (
                    "backend_profile_id",
                    serde_json::json!(agent.backend_profile_id),
                ),
                ("provider", serde_json::json!(agent.provider)),
                ("model", serde_json::json!(agent.model)),
                ("effort", serde_json::json!(agent.effort)),
                ("max_turns", serde_json::json!(agent.max_turns)),
            ] {
                control[key] = value;
            }
            validate_persisted_v1_payload_prompt(&plan, &control).unwrap();
            println!(
                "{run_id}: in-memory frozen-provider control passes; persisted payload unchanged"
            );
        } else {
            result.unwrap();
        }
        let root = resolve_execution_root(
            &run.workspace_root,
            run.worktree_root.as_deref(),
            true,
            Some("dedicated"),
        )
        .unwrap();
        let project = TrustedProject::resolve(root, None, acp::current_process_uid()).unwrap();
        let error = ProjectTrustStore::new(trust_path.clone())
            .check(&project)
            .await
            .unwrap_err();
        println!("{run_id}: project resolves; absent trust directory returns {error}");
        assert_eq!(error.to_string(), "project_trust_required");
        assert!(!trust_path.exists());
    }
    let green: domain::ids::RunId = "0edb8156-f269-4920-bb26-543ceadde858".parse().unwrap();
    let run = db::repos::runs::find_by_id(&pool, green)
        .await
        .unwrap()
        .unwrap();
    // Match the production resolver, which currently uses the shared artifact root.
    let selection_path =
        std::path::Path::new(&run.artifact_root).join("routing/agent-selection-plan.v1.json");
    let selection: domain::routing::AgentSelectionPlanV1 =
        serde_json::from_slice(&std::fs::read(selection_path).unwrap()).unwrap();
    let artifacts = db::repos::artifacts::list_by_stage(&pool, green, "state_4_proposal_reviewed")
        .await
        .unwrap();
    let available: Vec<_> = artifacts
        .iter()
        .map(|a| engine::proposal_review_router::AvailableArtifact {
            artifact_id: a.id.to_string(),
            agent_id: a.agent_id.clone(),
            contract_id: a.contract_id.clone(),
            file_path: a.file_path.clone(),
        })
        .collect();
    let selected = engine::proposal_review_router::resolve_selected_outputs(
        &selection,
        &available,
        "proposal_review_v1",
    );
    let paths: std::collections::BTreeSet<_> = selected
        .selected_review_artifacts
        .iter()
        .map(|a| &a.file_path)
        .collect();
    println!(
        "Green main: selected {} artifact identities from {} reviewers, but only {} mutable paths",
        selected.selected_review_artifacts.len(),
        selected.reviewer_count,
        paths.len()
    );
    assert!(selected.selected_review_artifacts.len() > paths.len());
    assert_eq!(paths.len(), 5);
    pool.close().await;
}
