use anyhow::Result;
use db;
use db::writer::{register_shared_writer, DbWriter};
use std::sync::Arc;

use db::repos::workflow_outputs::{self as outputs, drafts::*};
use domain::ids::{AgentExecutionId, RunId, StageExecutionId};
use serde_json::{json, Value};
use std::collections::BTreeMap;

#[path = "support/p114_fixture.rs"]
mod p114_fixture;
use p114_fixture::Fixture;

fn json_scope(paths: &[&str]) -> AmendmentScope {
    AmendmentScope::Json {
        allowed_paths: paths.iter().map(|s| s.to_string()).collect(),
        allowed_operations: vec![
            "test".into(),
            "add".into(),
            "replace".into(),
            "remove".into(),
        ],
        logical_item: None,
    }
}
fn replace(path: &str, value: Value) -> DraftOperation {
    DraftOperation::Json {
        output_name: "proposal_revision_summary".into(),
        op: "replace".into(),
        path: path.into(),
        value: Some(value),
    }
}

/// A daemon restart reclaims the same work item; it does not leave a second
/// historical work-item payload behind for the original execution.
async fn restart_execution(f: &Fixture, previous: &str) -> Result<String> {
    let current = AgentExecutionId::new().to_string();
    sqlx::query("UPDATE agent_executions SET status='cancelled' WHERE id=?")
        .bind(previous)
        .execute(&f.pool)
        .await?;
    sqlx::query("UPDATE artifact_source_generation_claims SET claim_state='superseded',superseded_by_agent_execution_id=?,superseded_at='now' WHERE agent_execution_id=?")
        .bind(&current).bind(previous).execute(&f.pool).await?;
    sqlx::query("INSERT INTO agent_executions(id,stage_execution_id,owner_id,agent_id,provider,status,started_at) VALUES (?,?,?,'proposal_writer','test','running','now')")
        .bind(&current).bind(&f.stage).bind(&f.stage).execute(&f.pool).await?;
    sqlx::query("UPDATE work_items SET attempt_count=MAX(2,attempt_count+1),payload_json=json_set(payload_json,'$.workflow_output_execution',?,'$.p058_claimed.agent_execution_id',?) WHERE id=?")
        .bind(&current).bind(&current).bind(&f.agent).execute(&f.pool).await?;
    sqlx::query("INSERT INTO artifact_source_generation_claims(run_id,owner_id,stage_execution_id,agent_execution_id,source_work_item_id,created_at,updated_at) VALUES (?1,?2,?2,?3,?4,'now','now')")
        .bind(f.basis.run_id.to_string()).bind(&f.stage).bind(&current).bind(&f.agent)
        .execute(&f.pool).await?;
    Ok(current)
}

#[tokio::test]
async fn original_submission_import_survives_repinning_the_same_work_item() -> Result<()> {
    let f = Fixture::seed("sqlite::memory:").await?;
    let current = restart_execution(&f, &f.agent).await?;
    let root = import_submission(&f.pool, &f.basis).await?;
    assert_eq!(root.basis.source_agent_execution_id, f.agent);
    assert_eq!(
        root.outputs["proposal_current"],
        "# Proposal\nold unique text\n"
    );
    let selected = selected_revision(&f.pool, &f.basis, &f.stage, &current)
        .await?
        .expect("the current claim must retain the original private root");
    assert_eq!(selected.draft_revision_id, root.draft_revision_id);
    Ok(())
}

#[tokio::test]
async fn second_restart_keeps_original_source_child_and_reserved_budget() -> Result<()> {
    let f = Fixture::seed("sqlite::memory:").await?;
    let root = import_submission(&f.pool, &f.basis).await?;
    let mut request = f.grant(&root.draft_revision_id, json_scope(&["/decision"]));
    request.max_amendments = 2;
    let grant = issue_grant(&f.pool, &request).await?;
    let first = amend(
        &f.pool,
        &f.amendment(
            &root,
            &grant,
            "first-child",
            vec![replace("/decision", json!("retained correction"))],
        ),
    )
    .await?;
    let middle = restart_execution(&f, &f.agent).await?;
    let source =
        outputs::interrupted_submission(&f.pool, f.basis.run_id, &f.stage, &f.agent, &middle, 1)
            .await?
            .expect("first recovery must resolve its original source");
    assert_eq!(source.agent_execution_id, f.agent);
    outputs::submit(
        &f.pool,
        &outputs::CommitOutputs {
            run_id: f.basis.run_id,
            stage_execution_id: &f.stage,
            agent_execution_id: Some(&middle),
            expected_generation: 1,
            idempotency_key: "copied-middle-submission",
            inputs: &[],
            outputs: &source.outputs,
        },
    )
    .await?;
    let current = restart_execution(&f, &middle).await?;
    let source =
        outputs::interrupted_submission(&f.pool, f.basis.run_id, &f.stage, &f.agent, &current, 1)
            .await?
            .expect("second recovery must resolve its original source");
    assert_eq!(
        source.agent_execution_id, f.agent,
        "copied submissions cannot replace the original repair lineage"
    );
    let selected = selected_revision(&f.pool, &f.basis, &f.stage, &current)
        .await?
        .unwrap();
    assert_eq!(selected.draft_revision_id, first.draft_revision_id);
    assert!(selected.outputs["proposal_revision_summary"].contains("retained correction"));
    let mut second = f.grant(&selected.draft_revision_id, json_scope(&["/decision"]));
    second.current_agent_execution_id = current;
    second.max_amendments = 2;
    issue_grant(&f.pool, &second).await?;
    second.defect_id = "third-attempt".into();
    let exhausted = issue_grant(&f.pool, &second).await.unwrap_err();
    assert!(exhausted
        .downcast_ref::<DraftError>()
        .is_some_and(|error| matches!(error, DraftError::Budget)));
    Ok(())
}

#[tokio::test]
async fn recovered_dispatch_applies_durable_response_under_current_claim_without_resend(
) -> Result<()> {
    let f = Fixture::seed("sqlite::memory:").await?;
    let root = import_submission(&f.pool, &f.basis).await?;
    let grant = issue_grant(
        &f.pool,
        &f.grant(&root.draft_revision_id, json_scope(&["/decision"])),
    )
    .await?;
    let amendment = f.amendment(
        &root,
        &grant,
        "saved-response",
        vec![replace("/decision", json!("recovered response"))],
    );
    assert!(reserve_provider_send(&f.pool, &grant).await?);
    finish_provider_send(
        &f.pool,
        &grant.grant_id,
        &json!({
            "status":"completed", "returned_outputs":[{
                "name":"proposal_draft_amendment", "content":serde_json::to_vec(&amendment)?
            }]
        }),
    )
    .await?;
    let current = restart_execution(&f, &f.agent).await?;
    outputs::interrupted_submission(&f.pool, f.basis.run_id, &f.stage, &f.agent, &current, 1)
        .await?;
    assert!(reconcile_provider_sends(&f.pool, &f.basis, &f.stage, &current).await?);
    let child = selected_revision(&f.pool, &f.basis, &f.stage, &current)
        .await?
        .unwrap();
    assert_ne!(child.draft_revision_id, root.draft_revision_id);
    assert_eq!(child.basis.source_agent_execution_id, f.agent);
    assert_eq!(child.settling_agent_execution_id, current);
    assert!(child.outputs["proposal_revision_summary"].contains("recovered response"));
    assert!(reconcile_provider_sends(&f.pool, &f.basis, &f.stage, &current).await?);
    assert_eq!(
        amend(&f.pool, &amendment).await?.draft_revision_id,
        child.draft_revision_id
    );
    assert!(!reserve_provider_send(&f.pool, &grant).await?);
    let sends: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM workflow_proposal_draft_dispatches WHERE run_id=?",
    )
    .bind(f.basis.run_id.to_string())
    .fetch_one(&f.pool)
    .await?;
    assert_eq!(sends, 1);
    Ok(())
}

#[tokio::test]
async fn unknown_original_dispatch_holds_new_execution_until_its_outcome_is_reconciled(
) -> Result<()> {
    let f = Fixture::seed("sqlite::memory:").await?;
    let root = import_submission(&f.pool, &f.basis).await?;
    let original = issue_grant(
        &f.pool,
        &f.grant(&root.draft_revision_id, json_scope(&["/decision"])),
    )
    .await?;
    assert!(reserve_provider_send(&f.pool, &original).await?);
    let current = restart_execution(&f, &f.agent).await?;
    outputs::interrupted_submission(&f.pool, f.basis.run_id, &f.stage, &f.agent, &current, 1)
        .await?;
    assert!(!reconcile_provider_sends(&f.pool, &f.basis, &f.stage, &current).await?);
    let mut request = f.grant(&root.draft_revision_id, json_scope(&["/decision"]));
    request.current_agent_execution_id = current.clone();
    let next = issue_grant(&f.pool, &request).await?;
    assert!(
        reserve_provider_send(&f.pool, &next).await.is_err(),
        "a new grant cannot bypass a prior unknown send"
    );
    assert_eq!(
        selected_revision(&f.pool, &f.basis, &f.stage, &current)
            .await?
            .unwrap()
            .draft_revision_id,
        root.draft_revision_id
    );
    finish_provider_send(&f.pool, &original.grant_id, &json!({"status":"failed"})).await?;
    assert!(reconcile_provider_sends(&f.pool, &f.basis, &f.stage, &current).await?);
    assert!(reserve_provider_send(&f.pool, &next).await?);
    Ok(())
}

#[tokio::test]
async fn recovery_source_requires_current_claim_for_the_exact_work_item_and_inputs() -> Result<()> {
    let f = Fixture::seed("sqlite::memory:").await?;
    let current = restart_execution(&f, &f.agent).await?;
    assert!(outputs::interrupted_submission(
        &f.pool,
        f.basis.run_id,
        &f.stage,
        "other-item",
        &current,
        1
    )
    .await
    .is_err());
    assert!(outputs::interrupted_submission(
        &f.pool,
        f.basis.run_id,
        &f.stage,
        &f.agent,
        &current,
        0
    )
    .await
    .is_err());
    let source =
        outputs::interrupted_submission(&f.pool, f.basis.run_id, &f.stage, &f.agent, &current, 1)
            .await?
            .unwrap();
    assert_eq!(source.agent_execution_id, f.agent);
    sqlx::query("UPDATE artifact_source_generation_claims SET claim_state='closed',closed_at='now' WHERE agent_execution_id=?")
        .bind(&current).execute(&f.pool).await?;
    assert!(outputs::interrupted_submission(
        &f.pool,
        f.basis.run_id,
        &f.stage,
        &f.agent,
        &current,
        1
    )
    .await
    .is_err());
    Ok(())
}

#[tokio::test]
async fn two_immutable_edits_replay_after_restart_and_private_publication_boundary() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let url = format!(
        "sqlite://{}?mode=rwc",
        dir.path().join("drafts.sqlite").display()
    );
    let f = Fixture::seed(&url).await?;
    let root = import_submission(&f.pool, &f.basis).await?;
    assert_eq!(root, import_submission(&f.pool, &f.basis).await?);
    let grant = issue_grant(
        &f.pool,
        &f.grant(&root.draft_revision_id, json_scope(&["/decision"])),
    )
    .await?;
    let req = f.amendment(
        &root,
        &grant,
        "first",
        vec![replace("/decision", json!("first"))],
    );
    let receipt = amend(&f.pool, &req).await?;
    let child = f.tip().await?;
    assert_eq!(
        child.parent_revision_id,
        Some(root.draft_revision_id.clone())
    );
    assert_eq!(
        serde_json::from_str::<Value>(&child.outputs["proposal_revision_summary"])?["decision"],
        "first"
    );
    assert_eq!(
        read_revision(&f.pool, f.basis.run_id, &root.draft_revision_id)
            .await?
            .unwrap(),
        root
    );
    assert_eq!(
        outputs::current_generation(&f.pool, f.basis.run_id).await?,
        1
    );
    assert!(
        outputs::read_at(&f.pool, f.basis.run_id, "proposal_current", 1)
            .await?
            .is_none()
    );
    let reopened = db::pool::create_pool(&url).await?;
    register_shared_writer(&reopened, Arc::new(DbWriter::new(reopened.clone()))).await?;
    assert_eq!(amend(&reopened, &req).await?, receipt);
    let mut altered = req.clone();
    altered.operations = vec![replace("/decision", json!("changed"))];
    assert!(amend(&f.pool, &altered).await.is_err());
    let mut stale = req.clone();
    stale.idempotency_key = "stale".into();
    assert!(amend(&f.pool, &stale).await.is_err());
    let next = issue_grant(
        &f.pool,
        &f.grant(&child.draft_revision_id, json_scope(&["/decision"])),
    )
    .await?;
    let second = amend(
        &f.pool,
        &f.amendment(
            &child,
            &next,
            "second",
            vec![replace("/decision", json!("second"))],
        ),
    )
    .await?;
    assert_eq!(second.parent_revision_id, child.draft_revision_id);
    assert_eq!(
        serde_json::from_str::<Value>(&f.tip().await?.outputs["proposal_revision_summary"])?
            ["decision"],
        "second"
    );
    record_checks(
        &f.pool,
        &RecordChecks {
            basis: f.basis.clone(),
            current_stage_execution_id: f.stage.clone(),
            current_agent_execution_id: f.agent.clone(),
            draft_revision_id: second.draft_revision_id.clone(),
            checks: json!({"passed":true,"output_hashes":second.output_hashes,"output_results":[]}),
        },
    )
    .await?;
    let checks: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM workflow_proposal_draft_checks WHERE draft_revision_id=?",
    )
    .bind(second.draft_revision_id)
    .fetch_one(&reopened)
    .await?;
    assert_eq!(checks, 1);
    Ok(())
}

#[tokio::test]
async fn distinct_rejected_amendments_spend_per_defect_and_overall_budget() -> Result<()> {
    let f = Fixture::seed("sqlite::memory:").await?;
    let root = import_submission_with_budget(&f.pool, &f.basis, 4).await?;
    let mut request = f.grant(&root.draft_revision_id, json_scope(&["/decision"]));
    assert!(matches!(
        issue_grant(&f.pool, &request)
            .await
            .unwrap_err()
            .downcast_ref::<DraftError>(),
        Some(DraftError::Budget)
    ));
    request.max_amendments = 4;
    for (defect, value) in [("format", "valid schema"), ("coverage", "valid coverage")] {
        let parent = f.tip().await?;
        request.parent_revision_id = parent.draft_revision_id.clone();
        request.defect_id = defect.into();
        let grant = issue_grant(&f.pool, &request).await?;
        let rejected = f.amendment(
            &parent,
            &grant,
            &format!("{defect}-bad"),
            vec![replace("/items/1/status", json!("closed"))],
        );
        for _ in 0..3 {
            assert!(matches!(
                amend(&f.pool, &rejected)
                    .await
                    .unwrap_err()
                    .downcast_ref::<outputs::OutputError>(),
                Some(outputs::OutputError::Scope)
            ));
        }
        let mut conflicting_replay = rejected.clone();
        conflicting_replay.operations = vec![replace("/decision", json!("changed request"))];
        assert!(matches!(
            amend(&f.pool, &conflicting_replay)
                .await
                .unwrap_err()
                .downcast_ref::<outputs::OutputError>(),
            Some(outputs::OutputError::IdempotencyConflict)
        ));
        let valid = f.amendment(
            &parent,
            &grant,
            &format!("{defect}-good"),
            vec![replace("/decision", json!(value))],
        );
        amend(&f.pool, &valid).await?;
        let child = f.tip().await?;
        assert!(child.outputs["proposal_revision_summary"].contains(value));
        if defect == "format" {
            request.parent_revision_id = child.draft_revision_id;
            assert!(matches!(
                issue_grant(&f.pool, &request)
                    .await
                    .unwrap_err()
                    .downcast_ref::<DraftError>(),
                Some(DraftError::Budget)
            ));
        }
    }
    request.parent_revision_id = f.tip().await?.draft_revision_id;
    request.defect_id = "another-defect".into();
    assert!(matches!(
        issue_grant(&f.pool, &request)
            .await
            .unwrap_err()
            .downcast_ref::<DraftError>(),
        Some(DraftError::Budget)
    ));
    Ok(())
}

#[tokio::test]
async fn rejected_provider_response_can_reconcile_and_reserve_second_grant_for_same_defect(
) -> Result<()> {
    let f = Fixture::seed("sqlite::memory:").await?;
    let root = import_submission_with_budget(&f.pool, &f.basis, 3).await?;
    let request = f.grant(&root.draft_revision_id, json_scope(&["/decision"]));
    let first = issue_provider_grant(&f.pool, &request).await?;
    assert_eq!(issue_provider_grant(&f.pool, &request).await?, first);
    assert!(reserve_provider_send(&f.pool, &first).await?);
    let rejected = f.amendment(
        &root,
        &first,
        "provider-first",
        vec![replace("/items/1/status", json!("closed"))],
    );
    finish_provider_send(
        &f.pool,
        &first.grant_id,
        &json!({
            "status":"completed", "returned_outputs":[{
                "name":"proposal_draft_amendment", "content":serde_json::to_vec(&rejected)?
            }]
        }),
    )
    .await?;
    for _ in 0..2 {
        assert!(reconcile_provider_sends(&f.pool, &f.basis, &f.stage, &f.agent).await?);
    }
    assert_eq!(f.tip().await?, root);
    let second = issue_provider_grant(&f.pool, &request).await?;
    assert_ne!(first.grant_id, second.grant_id);
    assert!(reserve_provider_send(&f.pool, &second).await?);
    finish_provider_send(&f.pool, &second.grant_id, &json!({"status":"failed"})).await?;
    assert!(reconcile_provider_sends(&f.pool, &f.basis, &f.stage, &f.agent).await?);
    assert!(matches!(
        issue_provider_grant(&f.pool, &request)
            .await
            .unwrap_err()
            .downcast_ref::<DraftError>(),
        Some(DraftError::Budget)
    ));
    assert!(!reserve_provider_send(&f.pool, &first).await?);
    assert_eq!(
        summary(&f.pool, f.basis.run_id).await?["reserved_attempt_count"],
        2
    );
    Ok(())
}

#[tokio::test]
async fn invalid_second_operation_and_scope_escape_do_not_move_tip() -> Result<()> {
    let f = Fixture::seed("sqlite::memory:").await?;
    let root = import_submission(&f.pool, &f.basis).await?;
    let grant = issue_grant(
        &f.pool,
        &f.grant(
            &root.draft_revision_id,
            json_scope(&["/decision", "/missing"]),
        ),
    )
    .await?;
    let invalid = f.amendment(
        &root,
        &grant,
        "invalid",
        vec![
            replace("/decision", json!("first")),
            replace("/missing", json!("bad")),
        ],
    );
    assert!(amend(&f.pool, &invalid).await.is_err());
    assert_eq!(f.tip().await?, root);
    let mut wrong = f.amendment(
        &root,
        &grant,
        "wrong",
        vec![replace("/items/1/status", json!("closed"))],
    );
    assert!(amend(&f.pool, &wrong).await.is_err());
    wrong.basis.run_id = RunId::new();
    assert!(amend(&f.pool, &wrong).await.is_err());
    assert_eq!(f.tip().await?, root);
    Ok(())
}

#[tokio::test]
async fn logical_item_is_resolved_again_after_array_shift_and_protected_fields_stay_unchanged(
) -> Result<()> {
    let f = Fixture::seed("sqlite::memory:").await?;
    let root = import_submission(&f.pool, &f.basis).await?;
    let scope = AmendmentScope::Json {
        allowed_paths: vec!["/status".into()],
        allowed_operations: vec![
            "remove".into(),
            "replace".into(),
            "add".into(),
            "test".into(),
        ],
        logical_item: Some(LogicalItem {
            array_pointer: "/items".into(),
            id_field: "id".into(),
            item_id: "A".into(),
        }),
    };
    let mut request = f.grant(&root.draft_revision_id, scope);
    let grant = issue_grant(&f.pool, &request).await?;
    let shift = f.amendment(
        &root,
        &grant,
        "shift",
        vec![
            DraftOperation::Json {
                output_name: "proposal_revision_summary".into(),
                op: "remove".into(),
                path: "/items/0".into(),
                value: None,
            },
            replace("/items/0/status", json!("closed")),
        ],
    );
    assert!(amend(&f.pool, &shift).await.is_err());
    assert_eq!(f.tip().await?, root);
    let outside = f.amendment(
        &root,
        &grant,
        "outside",
        vec![replace("/items/0/source_issue_ids/0", json!("fake"))],
    );
    assert!(amend(&f.pool, &outside).await.is_err());
    let mut good = f.amendment(
        &root,
        &grant,
        "good",
        vec![replace("/items/0/status", json!("closed"))],
    );
    assert!(matches!(
        amend(&f.pool, &good)
            .await
            .unwrap_err()
            .downcast_ref::<DraftError>(),
        Some(DraftError::Budget)
    ));
    request.defect_id = "independent-status-defect".into();
    good.grant_id = issue_grant(&f.pool, &request).await?.grant_id;
    amend(&f.pool, &good).await?;
    let doc: Value = serde_json::from_str(&f.tip().await?.outputs["proposal_revision_summary"])?;
    assert_eq!(doc["items"][0]["status"], "closed");
    assert_eq!(doc["items"][1]["status"], "open");
    assert_eq!(doc["items"][0]["external_wait"], json!({"owner":"ops"}));
    Ok(())
}

#[tokio::test]
async fn stale_pass_generation_and_cancelled_claim_fail_before_disclosing_draft_bytes() -> Result<()>
{
    let f = Fixture::seed("sqlite::memory:").await?;
    let root = import_submission(&f.pool, &f.basis).await?;
    let mut pass = f.basis.clone();
    pass.review_pass_id = "pass-b".into();
    assert!(selected_revision(&f.pool, &pass, &f.stage, &f.agent)
        .await
        .is_err());
    let grant = issue_grant(
        &f.pool,
        &f.grant(&root.draft_revision_id, json_scope(&["/decision"])),
    )
    .await?;
    sqlx::query("UPDATE runs SET cancellation_requested_at='now' WHERE id=?")
        .bind(f.basis.run_id.to_string())
        .execute(&f.pool)
        .await?;
    assert!(f.tip().await.is_err());
    assert!(amend(
        &f.pool,
        &f.amendment(
            &root,
            &grant,
            "cancelled",
            vec![replace("/decision", json!("bad"))]
        )
    )
    .await
    .is_err());
    sqlx::query("UPDATE runs SET cancellation_requested_at=NULL WHERE id=?")
        .bind(f.basis.run_id.to_string())
        .execute(&f.pool)
        .await?;
    sqlx::query("UPDATE artifact_source_generation_claims SET claim_state='closed' WHERE agent_execution_id=?").bind(&f.agent).execute(&f.pool).await?;
    assert!(f.tip().await.is_err());
    assert!(amend(
        &f.pool,
        &f.amendment(
            &root,
            &grant,
            "closed-claim",
            vec![replace("/decision", json!("bad"))]
        )
    )
    .await
    .is_err());
    sqlx::query("UPDATE artifact_source_generation_claims SET claim_state='active' WHERE agent_execution_id=?").bind(&f.agent).execute(&f.pool).await?;
    let changed = BTreeMap::from([("score_lift_backlog".into(), "changed pass".into())]);
    outputs::commit(
        &f.pool,
        &outputs::CommitOutputs {
            run_id: f.basis.run_id,
            stage_execution_id: &f.stage,
            agent_execution_id: None,
            expected_generation: 1,
            idempotency_key: "changed-input",
            inputs: &[],
            outputs: &changed,
        },
    )
    .await?;
    assert!(f.tip().await.is_err());
    Ok(())
}

#[tokio::test]
async fn markdown_requires_one_exact_range_and_budget_is_reserved_at_grant_issue() -> Result<()> {
    let f = Fixture::seed("sqlite::memory:").await?;
    let root = import_submission(&f.pool, &f.basis).await?;
    let mut req = f.grant(
        &root.draft_revision_id,
        AmendmentScope::Markdown {
            old_text: "old unique text".into(),
        },
    );
    req.output_name = "proposal_current".into();
    req.max_amendments = 1;
    let grant = issue_grant(&f.pool, &req).await?;
    assert_eq!(issue_grant(&f.pool, &req).await?, grant);
    let mut excess = req.clone();
    excess.defect_id = "another".into();
    assert!(issue_grant(&f.pool, &excess).await.is_err());
    let mut raised = excess.clone();
    raised.max_amendments = 2;
    assert!(issue_grant(&f.pool, &raised).await.is_err());
    let op = DraftOperation::Markdown {
        output_name: "proposal_current".into(),
        old_text: "old unique text".into(),
        new_text: "fixed".into(),
    };
    amend(&f.pool, &f.amendment(&root, &grant, "md", vec![op])).await?;
    assert_eq!(
        f.tip().await?.outputs["proposal_current"],
        "# Proposal\nfixed\n"
    );
    Ok(())
}

#[test]
fn json_patch_preserves_explicit_null_values_from_wire() -> Result<()> {
    let op: DraftOperation = serde_json::from_value(
        json!({"kind":"json","output_name":"proposal_revision_summary","op":"add","path":"/decision","value":null}),
    )?;
    assert!(
        matches!(
            op,
            DraftOperation::Json {
                value: Some(Value::Null),
                ..
            }
        ),
        "JSON Patch null is a value, distinct from an omitted required value"
    );
    Ok(())
}

#[tokio::test]
async fn sequential_array_ops_and_escaped_pointer_fields_preserve_other_outputs() -> Result<()> {
    let f = Fixture::seed("sqlite::memory:").await?;
    let root = import_submission(&f.pool, &f.basis).await?;
    let grant = issue_grant(
        &f.pool,
        &f.grant(
            &root.draft_revision_id,
            json_scope(&["/decision", "/items/0/status", "/a~1b~0c"]),
        ),
    )
    .await?;
    let operations = vec![
        DraftOperation::Json {
            output_name: "proposal_revision_summary".into(),
            op: "test".into(),
            path: "/items/0/status".into(),
            value: Some(json!("open")),
        },
        replace("/items/0/status", json!("closed")),
        DraftOperation::Json {
            output_name: "proposal_revision_summary".into(),
            op: "add".into(),
            path: "/a~1b~0c".into(),
            value: Some(json!(["one", "two"])),
        },
        DraftOperation::Json {
            output_name: "proposal_revision_summary".into(),
            op: "remove".into(),
            path: "/a~1b~0c/0".into(),
            value: None,
        },
        DraftOperation::Json {
            output_name: "proposal_revision_summary".into(),
            op: "add".into(),
            path: "/a~1b~0c/-".into(),
            value: Some(Value::Null),
        },
        DraftOperation::Json {
            output_name: "proposal_revision_summary".into(),
            op: "remove".into(),
            path: "/decision".into(),
            value: None,
        },
    ];
    amend(&f.pool, &f.amendment(&root, &grant, "arrays", operations)).await?;
    let tip = f.tip().await?;
    let doc: Value = serde_json::from_str(&tip.outputs["proposal_revision_summary"])?;
    assert_eq!(doc["a/b~c"], json!(["two", null]));
    assert_eq!(doc["items"][0]["status"], "closed");
    assert!(doc.get("decision").is_none());
    assert_eq!(
        tip.output_hashes["proposal_current"],
        root.output_hashes["proposal_current"]
    );
    assert_eq!(
        tip.output_hashes["proposal_feedback_coverage"],
        root.output_hashes["proposal_feedback_coverage"]
    );
    Ok(())
}

#[tokio::test]
async fn ambiguous_markdown_and_failed_test_operation_leave_private_tip_unchanged() -> Result<()> {
    let f = Fixture::seed("sqlite::memory:").await?;
    let root = import_submission(&f.pool, &f.basis).await?;
    let mut ambiguous = f.grant(
        &root.draft_revision_id,
        AmendmentScope::Markdown {
            old_text: "e".into(),
        },
    );
    ambiguous.output_name = "proposal_current".into();
    assert!(issue_grant(&f.pool, &ambiguous).await.is_err());
    let grant = issue_grant(
        &f.pool,
        &f.grant(&root.draft_revision_id, json_scope(&["/decision"])),
    )
    .await?;
    let bad = f.amendment(
        &root,
        &grant,
        "failed-test",
        vec![
            DraftOperation::Json {
                output_name: "proposal_revision_summary".into(),
                op: "test".into(),
                path: "/decision".into(),
                value: Some(json!("not-old")),
            },
            replace("/decision", json!("bad")),
        ],
    );
    assert!(amend(&f.pool, &bad).await.is_err());
    assert_eq!(f.tip().await?, root);
    Ok(())
}

#[tokio::test]
async fn competing_amendments_cas_and_replay_after_execution_completion() -> Result<()> {
    let f = Fixture::seed("sqlite::memory:").await?;
    let root = import_submission(&f.pool, &f.basis).await?;
    let grant = issue_grant(
        &f.pool,
        &f.grant(&root.draft_revision_id, json_scope(&["/decision"])),
    )
    .await?;
    let a = f.amendment(
        &root,
        &grant,
        "race-a",
        vec![replace("/decision", json!("a"))],
    );
    let b = f.amendment(
        &root,
        &grant,
        "race-b",
        vec![replace("/decision", json!("b"))],
    );
    let (ra, rb) = tokio::join!(amend(&f.pool, &a), amend(&f.pool, &b));
    assert_eq!(ra.is_ok() as usize + rb.is_ok() as usize, 1);
    let (req, receipt) = if let Ok(r) = ra { (&a, r) } else { (&b, rb?) };
    sqlx::query("UPDATE agent_executions SET status='completed' WHERE id=?")
        .bind(&f.agent)
        .execute(&f.pool)
        .await?;
    assert_eq!(amend(&f.pool, req).await?, receipt);
    Ok(())
}

#[tokio::test]
async fn settlement_rechecks_private_tip_inside_writer_transaction() -> Result<()> {
    let f = Fixture::seed("sqlite::memory:").await?;
    let root = import_submission(&f.pool, &f.basis).await?;
    let grant = issue_grant(
        &f.pool,
        &f.grant(&root.draft_revision_id, json_scope(&["/decision"])),
    )
    .await?;
    let child = amend(
        &f.pool,
        &f.amendment(
            &root,
            &grant,
            "child",
            vec![replace("/decision", json!("fixed"))],
        ),
    )
    .await?;
    for checks in [
        json!({"passed":false,"output_hashes":child.output_hashes}),
        json!({"passed":true,"output_hashes":{}}),
    ] {
        record_checks(
            &f.pool,
            &RecordChecks {
                basis: f.basis.clone(),
                current_stage_execution_id: f.stage.clone(),
                current_agent_execution_id: f.agent.clone(),
                draft_revision_id: child.draft_revision_id.clone(),
                checks,
            },
        )
        .await?;
        let mut tx = f.pool.begin().await?;
        assert!(verify_selected_revision_tx(
            &mut tx,
            &f.basis,
            &f.stage,
            &f.agent,
            &child.draft_revision_id
        )
        .await
        .is_err());
        tx.rollback().await?;
    }
    record_checks(
        &f.pool,
        &RecordChecks {
            basis: f.basis.clone(),
            current_stage_execution_id: f.stage.clone(),
            current_agent_execution_id: f.agent.clone(),
            draft_revision_id: child.draft_revision_id.clone(),
            checks: json!({"passed":true,"output_hashes":child.output_hashes,"output_results":[]}),
        },
    )
    .await?;
    let mut tx = f.pool.begin().await?;
    assert!(verify_selected_revision_tx(
        &mut tx,
        &f.basis,
        &f.stage,
        &f.agent,
        &root.draft_revision_id
    )
    .await
    .is_err());
    verify_selected_revision_tx(
        &mut tx,
        &f.basis,
        &f.stage,
        &f.agent,
        &child.draft_revision_id,
    )
    .await?;
    tx.rollback().await?;
    Ok(())
}

#[tokio::test]
async fn provider_send_fence_survives_restart_and_reports_redacted_attempts() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let url = format!(
        "sqlite://{}?mode=rwc",
        dir.path().join("dispatch.sqlite").display()
    );
    let f = Fixture::seed(&url).await?;
    let root = import_submission(&f.pool, &f.basis).await?;
    let grant = issue_grant(
        &f.pool,
        &f.grant(&root.draft_revision_id, json_scope(&["/decision"])),
    )
    .await?;
    assert!(reserve_provider_send(&f.pool, &grant).await?);
    let reopened = db::pool::create_pool(&url).await?;
    register_shared_writer(&reopened, Arc::new(DbWriter::new(reopened.clone()))).await?;
    assert!(!reserve_provider_send(&reopened, &grant).await?);
    let result =
        json!({"status":"failed","duration_ms":123,"usage":{"input_tokens":50,"output_tokens":7}});
    finish_provider_send(&reopened, &grant.grant_id, &result).await?;
    finish_provider_send(&reopened, &grant.grant_id, &result).await?;
    assert!(
        finish_provider_send(&reopened, &grant.grant_id, &json!({"status":"succeeded"}))
            .await
            .is_err()
    );
    let readback = summary(&reopened, f.basis.run_id).await?;
    let text = serde_json::to_string(&readback)?;
    assert!(!text.contains("old unique text"));
    assert!(!text.contains("source_issue_ids"));
    let dispatches: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM workflow_proposal_draft_dispatches WHERE run_id=?",
    )
    .bind(f.basis.run_id.to_string())
    .fetch_one(&reopened)
    .await?;
    assert_eq!(dispatches, 1);
    assert!(
        text.contains("123"),
        "redacted metrics retain measured provider duration"
    );
    Ok(())
}

#[tokio::test]
async fn exact_source_identity_and_input_hashes_are_required_for_private_readback() -> Result<()> {
    let f = Fixture::seed("sqlite::memory:").await?;
    let root = import_submission(&f.pool, &f.basis).await?;
    assert!(
        read_revision(&f.pool, RunId::new(), &root.draft_revision_id)
            .await?
            .is_none()
    );
    let mut wrong = f.basis.clone();
    wrong.source_agent_execution_id = AgentExecutionId::new().to_string();
    assert!(selected_revision(&f.pool, &wrong, &f.stage, &f.agent)
        .await
        .is_err());
    let mut forged = f.basis.clone();
    forged
        .input_hashes
        .insert("score_lift_backlog".into(), "0".repeat(64));
    assert!(import_submission(&f.pool, &forged).await.is_err());
    assert!(selected_revision(&f.pool, &forged, &f.stage, &f.agent)
        .await
        .is_err());
    Ok(())
}

#[tokio::test]
async fn new_stage_retry_requires_an_engine_bound_original_root() -> Result<()> {
    let f = Fixture::seed("sqlite::memory:").await?;
    let root = import_submission(&f.pool, &f.basis).await?;
    let first = issue_grant(
        &f.pool,
        &f.grant(&root.draft_revision_id, json_scope(&["/decision"])),
    )
    .await?;
    let child = amend(
        &f.pool,
        &f.amendment(
            &root,
            &first,
            "before-stage-retry",
            vec![replace("/decision", json!("selected child"))],
        ),
    )
    .await?;
    assert_eq!(f.tip().await?.draft_revision_id, child.draft_revision_id);

    let stage = StageExecutionId::new().to_string();
    let agent = AgentExecutionId::new().to_string();
    sqlx::query("UPDATE stage_executions SET status='failed' WHERE id=?")
        .bind(&f.stage)
        .execute(&f.pool)
        .await?;
    sqlx::query("UPDATE agent_executions SET status='failed' WHERE id=?")
        .bind(&f.agent)
        .execute(&f.pool)
        .await?;
    sqlx::query("UPDATE work_items SET status='failed' WHERE id=?")
        .bind(&f.agent)
        .execute(&f.pool)
        .await?;
    sqlx::query("UPDATE artifact_source_generation_claims SET claim_state='closed',closed_at='now' WHERE agent_execution_id=?")
        .bind(&f.agent).execute(&f.pool).await?;
    sqlx::query("INSERT INTO stage_executions(id,run_id,stage_id,label,status,started_at,attempt_number) SELECT ?,run_id,stage_id,label,'running','later',attempt_number+1 FROM stage_executions WHERE id=?")
        .bind(&stage).bind(&f.stage).execute(&f.pool).await?;
    sqlx::query("INSERT INTO agent_executions(id,stage_execution_id,owner_id,agent_id,provider,status,started_at) VALUES (?1,?2,?2,'proposal_writer','test','running','later')")
        .bind(&agent).bind(&stage).execute(&f.pool).await?;
    sqlx::query("INSERT INTO work_items(id,kind,payload_json,status,run_id,stage_id,created_at,scheduled_at) SELECT ?1,kind,json_set(payload_json,'$.stage_execution_id',?2,'$.workflow_output_execution',?1,'$.p058_claimed.agent_execution_id',?1),'running',run_id,stage_id,'later','later' FROM work_items WHERE id=?3")
        .bind(&agent).bind(&stage).bind(&f.agent).execute(&f.pool).await?;
    sqlx::query("INSERT INTO artifact_source_generation_claims(run_id,owner_id,stage_execution_id,agent_execution_id,source_work_item_id,created_at,updated_at) VALUES (?1,?2,?2,?3,?3,'later','later')")
        .bind(f.basis.run_id.to_string()).bind(&stage).bind(&agent).execute(&f.pool).await?;

    assert!(matches!(
        selected_revision(&f.pool, &f.basis, &stage, &agent)
            .await
            .unwrap_err()
            .downcast_ref::<outputs::OutputError>(),
        Some(outputs::OutputError::Scope)
    ));
    let mut current = f.basis.clone();
    current.source_stage_execution_id = stage.clone();
    current.source_agent_execution_id = agent.clone();
    assert!(matches!(
        bind_retry_successor(&f.pool, &current, &f.agent)
            .await
            .unwrap_err()
            .downcast_ref::<outputs::OutputError>(),
        Some(outputs::OutputError::Scope)
    ));
    current.review_pass_id = "another-pass".into();
    assert!(bind_retry_successor(&f.pool, &current, &agent)
        .await?
        .is_none());
    current.review_pass_id = f.basis.review_pass_id.clone();
    current
        .input_hashes
        .insert("score_lift_backlog".into(), "0".repeat(64));
    assert!(matches!(
        bind_retry_successor(&f.pool, &current, &agent)
            .await
            .unwrap_err()
            .downcast_ref::<outputs::OutputError>(),
        Some(outputs::OutputError::GenerationConflict)
    ));
    current.input_hashes = f.basis.input_hashes.clone();
    let tip = bind_retry_successor(&f.pool, &current, &agent)
        .await?
        .expect("exact claimed successor should retain selected child");
    assert_eq!(tip.root_revision_id, root.root_revision_id);
    assert_eq!(tip.draft_revision_id, child.draft_revision_id);
    assert_eq!(tip.basis, f.basis);
    assert!(tip.outputs["proposal_revision_summary"].contains("selected child"));
    assert_eq!(
        bind_retry_successor(&f.pool, &current, &agent).await?,
        Some(tip.clone())
    );
    assert_eq!(
        bound_retry_revision(&f.pool, f.basis.run_id, &stage, &agent).await?,
        Some(tip.clone())
    );

    let mut request = f.grant(&tip.draft_revision_id, json_scope(&["/decision"]));
    request.current_stage_execution_id = stage.clone();
    request.current_agent_execution_id = agent.clone();
    let second = issue_grant(&f.pool, &request).await?;
    let amendment = AmendDraft {
        current_stage_execution_id: stage.clone(),
        current_agent_execution_id: agent.clone(),
        ..f.amendment(
            &tip,
            &second,
            "stage-retry-second-attempt",
            vec![replace("/decision", json!("retry correction"))],
        )
    };
    request.parent_revision_id = amend(&f.pool, &amendment).await?.draft_revision_id;
    assert!(matches!(
        issue_grant(&f.pool, &request)
            .await
            .unwrap_err()
            .downcast_ref::<DraftError>(),
        Some(DraftError::Budget)
    ));
    sqlx::query("UPDATE artifact_source_generation_claims SET claim_state='closed',closed_at='now' WHERE agent_execution_id=?")
        .bind(&agent).execute(&f.pool).await?;
    assert!(matches!(
        bound_retry_revision(&f.pool, f.basis.run_id, &stage, &agent)
            .await
            .unwrap_err()
            .downcast_ref::<outputs::OutputError>(),
        Some(outputs::OutputError::Scope)
    ));
    Ok(())
}

#[tokio::test]
async fn engine_retry_links_original_source_and_current_settling_execution() -> Result<()> {
    let f = Fixture::seed("sqlite::memory:").await?;
    let root = import_submission(&f.pool, &f.basis).await?;
    let retry = AgentExecutionId::new().to_string();
    sqlx::query("UPDATE agent_executions SET status='failed' WHERE id=?")
        .bind(&f.agent)
        .execute(&f.pool)
        .await?;
    sqlx::query("UPDATE work_items SET status='failed' WHERE id=?")
        .bind(&f.agent)
        .execute(&f.pool)
        .await?;
    sqlx::query("UPDATE artifact_source_generation_claims SET claim_state='closed',closed_at='now' WHERE agent_execution_id=?").bind(&f.agent).execute(&f.pool).await?;
    sqlx::query("INSERT INTO agent_executions(id,stage_execution_id,owner_id,agent_id,provider,status,started_at) VALUES (?,?,?,'proposal_writer','test','running','now')").bind(&retry).bind(&f.stage).bind(&f.stage).execute(&f.pool).await?;
    let mut payload: Value = serde_json::from_str(
        &sqlx::query_scalar::<_, String>("SELECT payload_json FROM work_items WHERE id=?")
            .bind(&f.agent)
            .fetch_one(&f.pool)
            .await?,
    )?;
    payload["workflow_output_execution"] = json!(retry);
    payload["p058_claimed"]["agent_execution_id"] = json!(retry);
    sqlx::query("INSERT INTO work_items(id,kind,payload_json,status,run_id,stage_id,created_at,scheduled_at) VALUES (?,'invoke_agent',?,'running',?,'refine','now','now')").bind(&retry).bind(payload.to_string()).bind(f.basis.run_id.to_string()).execute(&f.pool).await?;
    sqlx::query("INSERT INTO artifact_source_generation_claims(run_id,owner_id,stage_execution_id,agent_execution_id,source_work_item_id,created_at,updated_at) VALUES (?1,?2,?2,?3,?3,'now','now')").bind(f.basis.run_id.to_string()).bind(&f.stage).bind(&retry).execute(&f.pool).await?;
    assert_eq!(
        selected_revision(&f.pool, &f.basis, &f.stage, &retry)
            .await?
            .unwrap(),
        root
    );
    assert!(f.tip().await.is_err());
    let mut request = f.grant(&root.draft_revision_id, json_scope(&["/decision"]));
    request.current_agent_execution_id = retry.clone();
    let grant = issue_grant(&f.pool, &request).await?;
    let mut amend_request = f.amendment(
        &root,
        &grant,
        "retry",
        vec![replace("/decision", json!("fixed"))],
    );
    amend_request.current_agent_execution_id = retry.clone();
    let receipt = amend(&f.pool, &amend_request).await?;
    assert_eq!(receipt.basis.source_agent_execution_id, f.agent);
    assert_eq!(receipt.settling_agent_execution_id, retry);
    Ok(())
}

#[tokio::test]
async fn adding_an_absent_required_input_cannot_reuse_old_manifest() -> Result<()> {
    let f = Fixture::seed("sqlite::memory:").await?;
    import_submission(&f.pool, &f.basis).await?;
    sqlx::query("UPDATE work_items SET payload_json=json_set(payload_json,'$.task_inputs',json('[\"score_lift_backlog\",\"new_missing_input\"]')) WHERE id=?").bind(&f.agent).execute(&f.pool).await?;
    assert!(
        f.tip().await.is_err(),
        "absent inputs are part of the frozen read set even without hashes"
    );
    Ok(())
}

#[tokio::test]
async fn json_test_compares_numbers_mathematically_without_large_integer_rounding() -> Result<()> {
    let f = Fixture::seed("sqlite::memory:").await?;
    let root = import_submission(&f.pool, &f.basis).await?;
    let grant = issue_grant(
        &f.pool,
        &f.grant(&root.draft_revision_id, json_scope(&["/decision"])),
    )
    .await?;
    let test = |value| DraftOperation::Json {
        output_name: "proposal_revision_summary".into(),
        op: "test".into(),
        path: "/decision".into(),
        value: Some(value),
    };
    let rounded = f.amendment(
        &root,
        &grant,
        "rounded",
        vec![
            replace("/decision", json!(9_007_199_254_740_993_u64)),
            test(json!(9_007_199_254_740_992.0)),
        ],
    );
    assert!(amend(&f.pool, &rounded).await.is_err());
    assert_eq!(f.tip().await?, root);
    let equivalent = f.amendment(
        &root,
        &grant,
        "numeric",
        vec![
            replace("/decision", json!(1)),
            test(json!(1.0)),
            replace("/decision", json!("fixed")),
        ],
    );
    amend(&f.pool, &equivalent).await?;
    assert_eq!(
        serde_json::from_str::<Value>(&f.tip().await?.outputs["proposal_revision_summary"])?
            ["decision"],
        "fixed"
    );
    Ok(())
}

#[tokio::test]
async fn retry_prompt_does_not_read_old_bytes_when_an_absent_input_is_added() -> Result<()> {
    let f = Fixture::seed("sqlite::memory:").await?;
    let current = restart_execution(&f, &f.agent).await?;
    assert!(outputs::latest_submission_for_task(
        &f.pool,
        f.basis.run_id,
        "refine",
        "proposal_writer",
        "refine_proposal",
        &current
    )
    .await?
    .is_some());
    sqlx::query("UPDATE work_items SET payload_json=json_set(payload_json,'$.task_inputs',json('[\"score_lift_backlog\",\"new_absent_input\"]')) WHERE id=?")
        .bind(&f.agent).execute(&f.pool).await?;
    assert!(
        outputs::latest_submission_for_task(
            &f.pool,
            f.basis.run_id,
            "refine",
            "proposal_writer",
            "refine_proposal",
            &current
        )
        .await?
        .is_none(),
        "unchanged accepted generation cannot authorize a different frozen read set"
    );
    Ok(())
}

#[tokio::test]
async fn transport_failure_keeps_original_send_unresolved_after_restart() -> Result<()> {
    let f = Fixture::seed("sqlite::memory:").await?;
    let root = import_submission(&f.pool, &f.basis).await?;
    let mut request = f.grant(&root.draft_revision_id, json_scope(&["/decision"]));
    request.max_amendments = 2;
    let grant = issue_grant(&f.pool, &request).await?;
    assert!(reserve_provider_send(&f.pool, &grant).await?);
    finish_provider_send(
        &f.pool,
        &grant.grant_id,
        &json!({"status":"transport_failure","elapsed_ms":17}),
    )
    .await?;
    let current = restart_execution(&f, &f.agent).await?;
    assert!(
        !reconcile_provider_sends(&f.pool, &f.basis, &f.stage, &current).await?,
        "transport failure is not proof that the provider never received the request"
    );
    request.current_agent_execution_id = current;
    request.defect_id = "new-key-same-unknown-send".into();
    let next = issue_grant(&f.pool, &request).await?;
    assert!(reserve_provider_send(&f.pool, &next).await.is_err());
    Ok(())
}

#[tokio::test]
async fn rejected_response_diagnostics_survive_restart_and_require_current_exact_parent(
) -> Result<()> {
    let f = Fixture::seed("sqlite::memory:").await?;
    let root = import_submission(&f.pool, &f.basis).await?;
    let grant = issue_grant(
        &f.pool,
        &f.grant(&root.draft_revision_id, json_scope(&["/decision"])),
    )
    .await?;
    let bytes = br#"{"basis":{"run_id":"5130f641-768f-45e9-8562-01367637657"}}"#.to_vec();
    assert!(reserve_provider_send(&f.pool, &grant).await?);
    finish_provider_send(&f.pool, &grant.grant_id, &json!({"status":"completed","returned_outputs":[{"name":"proposal_draft_amendment","content":bytes}]})).await?;
    assert!(reconcile_provider_sends(&f.pool, &f.basis, &f.stage, &f.agent).await?);
    let current = restart_execution(&f, &f.agent).await?;
    let recovered = rejected_amendment_responses(&f.pool, &root, &f.stage, &current).await?;
    assert_eq!(recovered, vec![(grant, bytes)]);
    assert!(
        rejected_amendment_responses(&f.pool, &root, &f.stage, &f.agent)
            .await
            .is_err(),
        "superseded sender cannot read response diagnostics"
    );
    let mut stale = root.clone();
    stale
        .output_hashes
        .insert("proposal_current".into(), "0".repeat(64));
    assert!(
        rejected_amendment_responses(&f.pool, &stale, &f.stage, &current)
            .await
            .is_err()
    );
    assert_eq!(
        selected_revision(&f.pool, &f.basis, &f.stage, &current)
            .await?
            .unwrap(),
        root
    );
    Ok(())
}
