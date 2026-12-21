//! A fresh publication must not inspect unrelated accepted history. Count real
//! PostgreSQL scans and tuples, independent of host timing.
use super::{request,setup_at};
use anyhow::{Context,Result};
use db::repos::workflow_outputs;
use std::collections::BTreeMap;

async fn prepare_steps(history: i64) -> Result<(u64, u64)> {
    let directory = tempfile::tempdir()?;
    let database = directory.path().join("publication.sqlite");
    let (pool, run, stage) = setup_at(&format!("{}", database.display())).await?;
    crate::pg_fixture::require_route(&pool, run, 1, db::review_storage::POSTGRES_BACKEND).await?;
    let unrelated = BTreeMap::from([(
        "unrelated_local_history".into(),
        "accepted inline bytes".into(),
    )]);
    for generation in 0..history {
        let key = format!("history-{generation}");
        assert_eq!(
            workflow_outputs::commit(
                &pool,
                &request(run, &stage, &key, generation, &[], &unrelated),
            )
            .await?,
            generation + 1
        );
    }
    // Only the install_backend prefetch worker exists in this fixture. Drain
    // it so the counter measures prepare itself rather than an independent
    // periodic scan. Production worker behavior and flags are unchanged.
    db::review_storage::validation_prefetch::shutdown(&pool).await?;
    let owner = db::review_storage::backend_for(&pool).await?.context("no backend")?;
    // The full gate creates many unrelated namespaces before this test.
    // Avoid comparing a stale plan for the owner lookup to a plan compiled
    // after autoanalyze. Only refresh these two owner catalogs, never the
    // history, and count all their scans and tuples in every tier.
    sqlx::query("ANALYZE public.session_stores, public.execution_frontiers")
        .execute(&owner).await?;
    let before = crate::pg_fixture::reads_by_table(&[&pool, &owner]).await?;
    let values = BTreeMap::from([("proposal_review_fresh".into(), "fresh exact bytes".into())]);
    let req = request(run, &stage, "fresh", history, &[], &values);
    let preparation = workflow_outputs::prepare(&pool, &req).await;
    let after = crate::pg_fixture::reads_by_table(&[&pool, &owner]).await?;
    anyhow::ensure!(before.keys().eq(after.keys()), "measurement relation set changed");
    let mut measured = 0;
    let mut candidates = None;
    for (table, count) in after {
        let visits = count.checked_sub(before[&table]).context("statistics reset")?;
        if visits > 0 {
            eprintln!("prepare history={history} table={table} scans_and_tuples={visits}");
        }
        if table == "publication_candidates" {
            candidates = Some(visits);
        }
        measured += visits;
    }
    let prepared = preparation?;
    assert_eq!(
        workflow_outputs::current_generation(&pool, run).await?,
        history
    );
    let mut tx = db::writer::begin_repository_transaction(&pool, "workflow_outputs.commit").await?;
    assert_eq!(
        workflow_outputs::commit_prepared_tx(&mut tx, &prepared).await?,
        history + 1
    );
    tx.commit().await?;
    let record = workflow_outputs::read_at(&pool, run, "proposal_review_fresh", history + 1)
        .await?
        .context("fresh PostgreSQL publication absent")?;
    assert_eq!(record.content, "fresh exact bytes");
    let writer = db::writer::shared_writer_for(&pool)
        .await
        .context("fixture writer absent")?;
    writer.shutdown().await;
    pool.close().await;
    Ok((measured, candidates.context("candidate statistics missing")?))
}

#[tokio::test]
#[ignore = "requires isolated PostgreSQL; executed by review-storage gate"]
async fn postgres_prepare_vm_work_is_independent_of_unrelated_history() -> Result<()> {
    let mut measurements = Vec::new();
    for history in [0, 300, 1000] {
        let (steps, candidates) = prepare_steps(history).await?;
        eprintln!("fresh PG prepare: unrelated_versions={history}, postgres_scans_and_tuples={steps}");
        measurements.push((history, steps, candidates));
    }
    let baseline = measurements[0].1;
    let baseline_candidates = measurements[0].2;
    assert!(baseline > 0 && baseline_candidates > 0);
    for (history, steps, candidates) in measurements.into_iter().skip(1) {
        // Reads of the two owner catalogs can dominate the aggregate in a
        // busy suite. They cannot compensate for a scan of accepted keys.
        assert!(
            candidates > 0 && candidates <= baseline_candidates * 2,
            "fresh preparation read {candidates} candidate entries at {history} versions versus {baseline_candidates} when empty"
        );
        assert!(
            steps <= baseline * 2,
            "fresh preparation inspected unrelated history: {history} versions cost {steps} PostgreSQL scans and tuples versus empty {baseline}"
        );
    }
    Ok(())
}
