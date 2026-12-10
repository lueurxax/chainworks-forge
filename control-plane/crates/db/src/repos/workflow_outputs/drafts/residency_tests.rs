use super::*;
use crate as db;
use std::{sync::Arc, time::Duration};
use tokio::{sync::Notify, time::timeout};

#[path = "../../../../tests/support/p114_fixture.rs"]
#[allow(dead_code)]
mod p114_fixture;
use p114_fixture::Fixture;

#[tokio::test]
async fn pending_large_draft_read_does_not_hold_writer_and_closed_claim_fences_grant() -> Result<()>
{
    let temp = tempfile::tempdir()?;
    let url = format!(
        "sqlite://{}?mode=rwc",
        temp.path().join("draft.db").display()
    );
    let body = format!("unique heading\n{}", "proposal".repeat(1024 * 1024));
    let fixture = Fixture::seed_with_body(&url, &body).await?;
    let root = import_submission(&fixture.pool, &fixture.basis).await?;
    let mut request = fixture.grant(
        &root.draft_revision_id,
        AmendmentScope::Markdown {
            old_text: "unique heading".into(),
        },
    );
    request.output_name = "proposal_current".into();

    let pause = Arc::new((Notify::new(), Notify::new()));
    let pool = fixture.pool.clone();
    let issuing = tokio::spawn(
        objects::PAUSE_EXTERNAL_READ.scope(pause.clone(), async move {
            issue_grant(&pool, &request).await
        }),
    );
    timeout(Duration::from_secs(5), pause.0.notified()).await?;

    let unrelated = BTreeMap::from([("unrelated_runtime_value".into(), "completed".into())]);
    let published = timeout(
        Duration::from_secs(2),
        super::super::commit(
            &fixture.pool,
            &CommitOutputs {
                run_id: fixture.basis.run_id,
                stage_execution_id: &fixture.stage,
                agent_execution_id: None,
                expected_generation: 1,
                idempotency_key: "independent-write",
                inputs: &[],
                outputs: &unrelated,
            },
        ),
    )
    .await;
    if matches!(published, Ok(Ok(_))) {
        sqlx::query("UPDATE artifact_source_generation_claims SET claim_state='closed',closed_at='now' WHERE agent_execution_id=?")
            .bind(&fixture.agent)
            .execute(&fixture.pool)
            .await?;
    }
    pause.1.notify_one();
    let result = issuing.await?;
    assert_eq!(
        published.expect("external read blocked unrelated writer")?,
        2
    );
    assert!(matches!(
        result.unwrap_err().downcast_ref::<OutputError>(),
        Some(OutputError::Scope)
    ));
    assert_eq!(
        summary(&fixture.pool, fixture.basis.run_id).await?["reserved_attempt_count"],
        0
    );
    Ok(())
}
