use db::repos::{ideas, runs, stages, workflow_outputs};
use domain::{idea::Idea, run::Run, stage::StageExecution};
use engine::{
    event_bus, executor::BackgroundExecutor, orchestrator::Orchestrator, work_queue::WorkQueue,
};
use std::sync::Arc;

/// Drive the normal Git and Connect task pairs against the fixture's local receiver.
pub async fn publish(
    pool: &sqlx::SqlitePool,
    run: Run,
    stage_execution: &StageExecution,
    idea: &Idea,
    review_context_v1: bool,
) -> i64 {
    let run_id = run.id;
    let executor = start(pool, run, stage_execution, idea, review_context_v1).await;
    let delivery_generation = if review_context_v1 { 3 } else { 2 };
    drive_to_generation(pool, run_id, &executor, delivery_generation).await;
    delivery_generation
}

pub async fn start(
    pool: &sqlx::SqlitePool,
    mut run: Run,
    stage_execution: &StageExecution,
    idea: &Idea,
    review_context_v1: bool,
) -> BackgroundExecutor {
    let run_id = run.id;
    let stage = stage_execution.id;
    let source = workflow::compiler::compile(
        run.workflow_yaml_path.as_deref().unwrap(),
        run.agent_catalog_yaml_path.as_deref().unwrap(),
    )
    .unwrap();
    let mut frozen: serde_json::Value =
        serde_json::from_str(&source.workflow_snapshot_json).unwrap();
    frozen["workflow"]["execution"]["artifact_transport"] = serde_json::json!("versioned_api");
    if review_context_v1 {
        frozen["workflow"]["review_context_contract_version"] = serde_json::json!("v1");
    }
    let json = frozen.to_string();
    run.workflow_snapshot_hash = Some(db::evidence_spool::sha256_hex(json.as_bytes()));
    run.workflow_snapshot_json = Some(json);
    run.catalog_snapshot_hash = Some(source.catalog_snapshot_hash);
    run.catalog_snapshot_json = Some(source.catalog_snapshot_json);
    run.current_state = Some("state_11_manual_release".into());
    ideas::insert(pool, idea).await.unwrap();
    runs::insert(pool, &run).await.unwrap();
    stages::insert(pool, stage_execution).await.unwrap();
    let events = event_bus::new_bus(32);
    let queue = WorkQueue::new(pool.clone());
    let orchestrator = Arc::new(Orchestrator::new(
        pool.clone(),
        events.clone(),
        queue.clone(),
    ));
    let executor = BackgroundExecutor::new(
        pool.clone(),
        queue.clone(),
        orchestrator,
        Arc::new(acp::AcpRuntimeManager::new_with_adapters(vec![])),
        events,
    );
    for (index, agent, inputs, outputs) in [
        (
            0,
            "commit_and_push_to_github",
            vec![],
            vec!["release_manifest", "git_push_receipt"],
        ),
        (
            1,
            "build_archive_and_push_connect",
            vec!["release_manifest", "git_push_receipt"],
            vec!["release_bundle_manifest", "connect_upload_receipt"],
        ),
    ] {
        queue.enqueue(db::work_item::WorkItemKind::InvokeAgent,Some(run_id),Some("state_11_manual_release".into()),serde_json::json!({
            "run_id":run_id,"stage_id":"state_11_manual_release","stage_execution_id":stage,"agent_id":agent,
            "task_name":agent,"task_inputs":inputs,"task_outputs":outputs,"task_index":index,"total_tasks":2,
            "provider":"claude","model":"test","effort":"low","session_reuse_scope":null
        })).await.unwrap();
    }
    executor
}

pub async fn drive_to_generation(
    pool: &sqlx::SqlitePool,
    run_id: domain::ids::RunId,
    executor: &BackgroundExecutor,
    delivery_generation: i64,
) {
    tokio::time::timeout(std::time::Duration::from_secs(20), async {
        loop {
            if workflow_outputs::current_generation(pool, run_id)
                .await
                .unwrap()
                >= delivery_generation
            {
                break;
            }
            if !Box::pin(executor.process_next_item()).await.unwrap() {
                tokio::time::sleep(std::time::Duration::from_millis(40)).await;
            }
        }
    })
    .await
    .expect("native release pair publication timed out");
    assert_eq!(
        workflow_outputs::current_generation(pool, run_id)
            .await
            .unwrap(),
        delivery_generation
    );
}
