use super::*;
use db::repos::workflow_outputs::{self, CommitOutputs};

#[tokio::test]
async fn p117_repeat_approval_preserves_the_presented_proposal_and_survives_retry(
) -> anyhow::Result<()> {
    let pool = test_pool().await;
    let run = test_run(RunId::new());
    ideas::insert(&pool, &test_idea(run.idea_id)).await?;
    runs::insert(&pool, &run).await?;
    let stage_id = StageExecutionId::new();
    sqlx::query(
        "INSERT INTO stage_executions(id,run_id,stage_id,label,status,started_at)
                 VALUES ($1,$2,'implement','Implement','running',$3)",
    )
    .bind(stage_id.to_string())
    .bind(run.id.to_string())
    .bind(Utc::now().to_rfc3339())
    .execute(&pool)
    .await?;
    let stage = stages::find_by_id(&pool, stage_id).await?.unwrap();
    let write = |revision: i32| {
        serde_json::json!({"revision":revision,"rollout_contract_v1":{
            "schema_version":"rollout_contract_v1","applicability":"not_applicable",
            "not_applicable_justification":"Fixture for a presentation-only change."
        }})
        .to_string()
    };
    let original = write(1);
    let mut approval = domain::approval::Approval {
        id: ApprovalId::new(),
        run_id: run.id,
        stage_id: "approve".into(),
        decision: domain::approval::ApprovalDecision::Granted,
        requested_at: Utc::now(),
        decided_at: Some(Utc::now()),
        comment: None,
        expires_at: None,
    };
    let stage_key = stage.id.to_string();
    let values = std::collections::BTreeMap::from([("proposal_current".into(), original.clone())]);
    workflow_outputs::commit(
        &pool,
        &CommitOutputs {
            run_id: run.id,
            stage_execution_id: &stage_key,
            agent_execution_id: None,
            expected_generation: 0,
            idempotency_key: "proposal",
            inputs: &[],
            outputs: &values,
        },
    )
    .await?;
    approvals::insert(&pool, &approval).await?;
    let freeze =
        || crate::workflow_records::freeze_approved_proposal(&pool, &run, &stage, &["approve"]);
    let first = freeze().await?.unwrap();
    assert_eq!(freeze().await?.unwrap().id, first.id);
    // A second human request is for the same proposal, after its first freeze.
    approval.id = ApprovalId::new();
    approval.requested_at = Utc::now();
    approval.decided_at = Some(approval.requested_at);
    approvals::insert(&pool, &approval).await?;
    // The operator viewed the original even though the writer has since advanced.
    let later = std::collections::BTreeMap::from([("proposal_current".into(), write(2))]);
    workflow_outputs::commit(
        &pool,
        &CommitOutputs {
            run_id: run.id,
            stage_execution_id: &stage_key,
            agent_execution_id: None,
            expected_generation: 2,
            idempotency_key: "newer",
            inputs: &[],
            outputs: &later,
        },
    )
    .await?;
    let second = freeze().await?.unwrap();
    assert_ne!(second.id, first.id);
    let version = workflow_outputs::read_artifact_uri(&pool, run.id, &second.file_path).await?;
    assert_eq!(version.content, original);
    assert_eq!(freeze().await?.unwrap().id, second.id);
    Ok(())
}
