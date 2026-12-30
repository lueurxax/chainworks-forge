use super::*;
use std::collections::BTreeMap;
#[path = "../../tests/support/p116.rs"]
mod fixture;
use fixture::{fixture, publish, APPROVAL, RUN};

#[tokio::test]
async fn p116_supersession_notifies_the_existing_run_subscription_once() -> Result<()> {
    let pool = fixture().await?;
    presentation::refresh_approval(&pool, APPROVAL).await?;
    let events = crate::event_bus::new_bus(8);
    let mut receiver = events.subscribe();
    let changed = BTreeMap::from([("score_lift_backlog".into(), "New blocker".into())]);
    publish(&pool, 1, "new-backlog", &changed).await?;
    refresh_and_notify(&pool, APPROVAL, &events).await?;
    assert!(matches!(
        receiver.try_recv()?,
        domain::events::DomainEvent::ApprovalRequested { approval_id, .. }
            if approval_id.to_string() == APPROVAL
    ));
    refresh_and_notify(&pool, APPROVAL, &events).await?;
    assert!(receiver.try_recv().is_err());
    Ok(())
}

async fn dispatch_for_frozen_task(
    stage: &str,
    execution: serde_json::Value,
    task: &str,
    dynamic: bool,
) -> Result<()> {
    let pool = fixture().await?;
    let source: String = sqlx::query_scalar("SELECT workflow_snapshot_json FROM runs WHERE id=$1")
        .bind(RUN)
        .fetch_one(&pool)
        .await?;
    let mut snapshot: serde_json::Value = serde_json::from_str(&source)?;
    snapshot["states"][stage] = serde_json::json!({"owner":"code_writer", "run":execution});
    sqlx::query("UPDATE runs SET workflow_snapshot_json=$1 WHERE id=$2")
        .bind(snapshot.to_string())
        .bind(RUN)
        .execute(&pool)
        .await?;
    let owner = uuid::Uuid::new_v4().to_string();
    sqlx::query("INSERT INTO stage_executions(id,run_id,stage_id,label,status,started_at) VALUES ($1,$2,$3,'Fixture','running','2026-12-10T00:00:00Z')")
        .bind(&owner).bind(RUN).bind(stage).execute(&pool).await?;
    let execution = domain::ids::AgentExecutionId::new().to_string();
    sqlx::query("INSERT INTO agent_executions(id,stage_execution_id,agent_id,provider,started_at) VALUES ($1,$2,'code_writer','fixture','2026-12-10T00:00:00Z')")
        .bind(&execution).bind(&owner).execute(&pool).await?;
    let mut payload = serde_json::json!({
        "task_name":task,
        "agent_id":"code_writer",
        "stage_execution_id":owner,
        "p058_claimed":{"agent_execution_id":execution},
    });
    if dynamic {
        payload["p060_dynamic_phase"] = serde_json::json!(0);
    }
    sqlx::query("INSERT INTO work_items(id,kind,run_id,payload_json,created_at,scheduled_at) VALUES ('approval-dispatch-fixture','invoke_agent',$1,$2,'2026-12-10T00:00:00Z','2026-12-10T00:00:00Z')")
        .bind(RUN).bind(payload.to_string()).execute(&pool).await?;
    let request = serde_json::from_value(serde_json::json!({
        "agent_execution_id":execution,"run_id":RUN,"stage_id":stage,"stage_execution_id":owner,
        "agent_id":"code_writer","provider":"fixture","workspace_root":"unused","prompt":"Current provider turn",
    }))?;
    verify_dispatch(&pool, &request, &[]).await
}

#[tokio::test]
async fn p116_static_dispatch_requires_approval_only_for_the_exact_frozen_task() -> Result<()> {
    let stage = "state_7_implementation_started";
    let block = serde_json::json!({"sequence":[
        {"agent":"code_writer","task":"initial_implementation","inputs":["approved_proposal"]},
        {"agent":"code_writer","task":"maintain_worktree","inputs":["run_state"]},
    ]});
    dispatch_for_frozen_task(stage, block.clone(), "maintain_worktree", false).await?;
    let error = dispatch_for_frozen_task(stage, block, "initial_implementation", false)
        .await
        .expect_err("the implementation task requires the original binding even without hints");
    assert_eq!(error.downcast_ref::<Error>(), Some(&Error::Unavailable));
    Ok(())
}

#[tokio::test]
async fn p116_dynamic_approval_inputs_do_not_apply_to_a_static_then_task() -> Result<()> {
    let stage = "dynamic_implementation";
    let block = serde_json::json!({
        "dynamic_parallel":{"selector_artifact":"reviewers","output_contract":"review","inputs":["approved_proposal"]},
        "then":[{"agent":"code_writer","task":"maintain_worktree","inputs":["run_state"]}],
    });
    dispatch_for_frozen_task(stage, block.clone(), "maintain_worktree", false).await?;
    let error = dispatch_for_frozen_task(stage, block, "dynamic_review_code_writer", true)
        .await
        .expect_err("the dynamic invocation requires the original binding even without hints");
    assert_eq!(error.downcast_ref::<Error>(), Some(&Error::Unavailable));
    Ok(())
}
