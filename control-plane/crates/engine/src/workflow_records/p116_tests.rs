use super::*;
use db::repos::{human_presentations::approvals as presentation, runs, stages};
use domain::commands::{CallerContext, Command, ResolveApprovalCmd};
use std::sync::Arc;
use tokio::sync::Notify;
#[path = "../../tests/support/p116.rs"]
mod fixture;
use fixture::{damage_saved, fixture as open_fixture, publish, Damage, APPROVAL, RUN};

const GATES: &[&str] = &["state_6_implementation_approval"];

/// Accept the presentation that is current now and return its version.
async fn approve(pool: &PgPool) -> Result<String> {
    let context = presentation::refresh_approval(pool, APPROVAL)
        .await?
        .context("immutable approval has no presentation")?;
    let command: ResolveApprovalCmd = serde_json::from_value(serde_json::json!({
        "approval_id": APPROVAL,
        "run_id": RUN,
        "stage_id": GATES[0],
        "decision": "approved",
        "rationale": "reviewed",
        "request_id": uuid::Uuid::new_v4().to_string(),
        "request_version": context.request_version,
        "bundle_sha256": context.bundle_sha256,
    }))?;
    crate::command_handler::CommandHandler::new(
        pool.clone(),
        crate::event_bus::new_bus(16),
        crate::work_queue::WorkQueue::new(pool.clone()),
    )
    .handle(Command::ResolveApproval(command), CallerContext::test_fixture())
    .await?;
    context.version_id.context("approved presentation has no version")
}

async fn start_implementation(
    pool: &PgPool,
) -> Result<(domain::run::Run, domain::stage::StageExecution)> {
    let stage = domain::ids::StageExecutionId::new();
    sqlx::query("INSERT INTO stage_executions(id,run_id,stage_id,label,status,started_at) VALUES ($1,$2,'implement','Implement','running','2026-12-10T01:00:00Z')")
        .bind(stage.to_string())
        .bind(RUN)
        .execute(pool)
        .await?;
    run_implementation(pool).await?;
    let run = runs::find_by_id(pool, RUN.parse()?).await?.context("run missing")?;
    let stage = stages::find_by_id(pool, stage).await?.context("stage missing")?;
    Ok((run, stage))
}

async fn run_implementation(pool: &PgPool) -> Result<()> {
    sqlx::query("UPDATE runs SET current_state='implement',status='running' WHERE id=$1")
        .bind(RUN)
        .execute(pool)
        .await?;
    Ok(())
}

async fn freeze_race(existing: bool) -> Result<()> {
    let pool = open_fixture().await?;
    approve(&pool).await?;
    let (run, stage) = start_implementation(&pool).await?;
    if existing {
        freeze_approved_proposal(&pool, &run, &stage, GATES).await?.context("initial freeze")?;
    }
    let frontier = workflow_outputs::current_generation(&pool, run.id).await?;
    let checked = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let race = async {
        tokio::join!(freeze_approved_proposal(&pool, &run, &stage, GATES), async {
            checked.notified().await;
            let updated = async {
                let risk = BTreeMap::from([(
                    "score_lift_backlog".into(),
                    "New unapproved risk".into(),
                )]);
                publish(&pool, frontier, "race-new-risk", &risk).await?;
                run_implementation(&pool).await
            }
            .await;
            release.notify_one();
            updated
        })
    };
    let (result, update) =
        PAUSE_AFTER_APPROVED_MATERIAL.scope((checked.clone(), release.clone()), race).await;
    update?;
    let error = result
        .err()
        .with_context(|| format!("freeze adopted an unapproved frontier; existing={existing}"))?;
    assert_eq!(
        error.downcast_ref::<domain::human_presentations::PresentationError>(),
        Some(&domain::human_presentations::PresentationError::VersionConflict),
        "existing={existing}: {error:#}"
    );
    let count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM workflow_output_versions WHERE run_id=$1 AND name='approved_proposal'",
    )
    .bind(RUN)
    .fetch_one(&pool)
    .await?;
    assert_eq!(count, i64::from(existing));
    Ok(())
}

#[tokio::test]
async fn p116_freeze_does_not_adopt_an_unapproved_frontier() -> Result<()> {
    freeze_race(false).await
}

#[tokio::test]
async fn p116_idempotent_freeze_rechecks_current_pins() -> Result<()> {
    freeze_race(true).await
}

#[tokio::test]
async fn p116_freeze_uses_the_accepted_presentation_and_rechecks_saved_bytes() -> Result<()> {
    let pool = open_fixture().await?;
    presentation::refresh_approval(&pool, APPROVAL).await?;
    let original = workflow_outputs::read_at(&pool, RUN.parse()?, "proposal_current", 1)
        .await?
        .context("original proposal missing")?;
    let mut changed: serde_json::Value = serde_json::from_str(&original.content)?;
    changed["revision"] = serde_json::json!(2);
    // A body of this size is an object file, so the test can lose it on disk.
    changed["evidence"] = serde_json::json!("Measured on the fixture. ".repeat(200));
    let changed = changed.to_string();
    // This fixture isolates freeze: accept the complete coherent revision
    // as one trusted batch. The preparation tests cover actual review cycles.
    let revision = BTreeMap::from([
        ("proposal_current".into(), changed.clone()),
        ("proposal_review_summary".into(), "Review of revision 2".into()),
        ("proposal_decomposition_plan".into(), "Scope for revision 2".into()),
        ("score_lift_backlog".into(), "Risks for revision 2".into()),
    ]);
    publish(&pool, 1, "new-proposal", &revision).await?;
    let version = approve(&pool).await?;
    let (run, stage) = start_implementation(&pool).await?;
    // Only the saved presentation still has the accepted bytes.
    let digest = domain::human_presentations::sha256(changed.as_bytes());
    std::fs::remove_file(db::session_store::connection::objects(&pool)?.join(digest))?;
    assert!(
        workflow_outputs::read_at(&pool, run.id, "proposal_current", 2).await.is_err(),
        "the fixture must make the workflow copy unavailable"
    );
    let material = freeze_approved_proposal(&pool, &run, &stage, GATES)
        .await?
        .context("strict freeze")?;
    let frozen = workflow_outputs::read_artifact_uri(&pool, run.id, &material.file_path).await?;
    assert_eq!(frozen.content, changed);
    let repeated = freeze_approved_proposal(&pool, &run, &stage, GATES)
        .await?
        .context("repeated freeze")?;
    assert_eq!(repeated.id, material.id);
    damage_saved(&pool, &version, Some("proposal_current"), Damage::Replace).await?;
    assert!(
        freeze_approved_proposal(&pool, &run, &stage, GATES).await.is_err(),
        "an existing frozen artifact must not bypass the approved material binding"
    );
    Ok(())
}
