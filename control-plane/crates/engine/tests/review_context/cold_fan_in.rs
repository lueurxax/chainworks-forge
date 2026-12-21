use super::*;
use db::review_storage::{bodies, body_cache, candidates, validation_prefetch};
use sqlx::{pool::PoolConnection, Postgres};
use std::path::Path;

#[derive(Clone, Copy, Debug)]
pub(super) enum Case {
    Healthy,
    Outage,
    Missing,
    Corrupt,
}

impl Case {
    pub(super) fn semantic_failure(self) -> bool {
        matches!(self, Self::Missing | Self::Corrupt)
    }
}

pub(super) struct Cold {
    pub pool: sqlx::PgPool,
    pub cleanup: crate::pg_fixture::Cleanup,
    case: Case,
    stage: domain::ids::StageExecutionId,
    frontier: i64,
    pub(super) backend: sqlx::PgPool,
    held: Option<PoolConnection<Postgres>>,
    fault: Option<(candidates::AcceptedLocation, String, Vec<u8>)>,
}

async fn no_corpus(
    pool: &sqlx::PgPool,
    run: RunId,
    stage: domain::ids::StageExecutionId,
) -> Result<()> {
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM workflow_output_generations g JOIN workflow_output_versions v USING(run_id,generation) WHERE g.run_id=$1 AND g.stage_execution_id=$2 AND v.name='review_corpus_bundle_v2'")
        .bind(run.to_string()).bind(stage.to_string()).fetch_one(pool).await?;
    assert_eq!(count, 0, "cold checkpoint is after fan-in publication");
    Ok(())
}

pub(super) async fn reopen(
    pool: &sqlx::PgPool,
    run: RunId,
    directory: &Path,
    case: Case,
    origin: &Value,
) -> Result<Cold> {
    let initial_frontier = workflow_outputs::current_generation(pool, run).await?;
    let selection =
        workflow_outputs::read_at_metadata(pool, run, "agent_selection_plan_v1", initial_frontier)
            .await?
            .context("cold checkpoint lacks accepted selection")?;
    let stage = selection.stage_execution_id.parse()?;
    let completed: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM work_items WHERE run_id=$1 AND kind='invoke_agent' AND status='completed' AND forge.field(payload_json,'$.stage_execution_id')=$2 AND forge.field(payload_json,'$.task_name') LIKE 'dynamic_review_%'")
        .bind(run.to_string()).bind(selection.stage_execution_id).fetch_one(pool).await?;
    assert_eq!(
        completed, 4,
        "cold checkpoint must follow every selected reviewer completion"
    );
    no_corpus(pool, run, stage).await?;
    // Release enrollment through the genuine preceding writer's shadow proof,
    // without manufacturing an enabled admission row.
    open_enrollment(pool, run, &stage.to_string()).await?;
    let frontier = workflow_outputs::current_generation(pool, run).await?;
    let retained: domain::review_context::SourceReference =
        serde_json::from_value(origin["criteria"][0]["sources"][0]["source"].clone())?;
    assert_eq!(retained.run_id, run);
    let backlog = workflow_outputs::read_at_metadata(pool, run, "score_lift_backlog", frontier)
        .await?
        .context("cold checkpoint lacks accepted backlog")?;
    assert!(retained.producing_generation < backlog.generation);
    let old_root = bodies::root_for_conn(&mut *pool.acquire().await?).await?;
    validation_prefetch::shutdown(pool).await?;
    let (cold,cleanup)=crate::pg_fixture::cold_unprimed(pool,directory.join("fan-in-archive")).await?;
    pool.close().await;
    let backend=crate::pg_fixture::body_reader(&cold,1).await?;
    // Holding the only connection prevents the installed worker from priming
    // the new namespace before its deterministic shutdown has completed.
    let held = backend.acquire().await?;
    db::review_storage::install_backend(&cold, backend.clone()).await?;
    validation_prefetch::shutdown(&cold).await?;
    let root = bodies::root_for_conn(&mut *cold.acquire().await?).await?;
    assert_ne!(
        root, old_root,
        "a reopened warm namespace is not a cold proof"
    );
    let mut fault_location = None;
    for (name, generation) in [
        (&backlog.name, backlog.generation),
        (&retained.name, retained.producing_generation),
    ] {
        let location = candidates::location_tx(&mut *cold.acquire().await?, run, name, generation)
            .await?
            .context("cold sentinel lacks accepted remote locator")?;
        assert!(
            !body_cache::contains(&root, &location.reference),
            "cold sentinel was prewarmed"
        );
        eprintln!("cold fan-in sentinel case={case:?} run={run} name={name} generation={generation} cache_miss=true");
        if name == &retained.name && generation == retained.producing_generation {
            fault_location = Some(location);
        }
    }
    assert_eq!(
        workflow_outputs::current_generation(&cold, run).await?,
        frontier
    );
    no_corpus(&cold, run, stage).await?;
    assert!(
        db::repos::review_context_admission::readback(&cold)
            .await?
            .enabled
    );
    let mut result = Cold {
        pool: cold,
        cleanup,
        case,
        stage,
        frontier,
        backend,
        held: Some(held),
        fault: None,
    };
    if !matches!(case, Case::Outage) {
        drop(result.held.take());
    }
    if case.semantic_failure() {
        let location = fault_location.context("retained fault sentinel missing")?;
        let original =
            candidates::read_postgres(&result.backend, run, &retained.name, &location).await?;
        let changed = match case {
            Case::Missing => sqlx::query("DELETE FROM review_storage_outputs WHERE candidate_id=$1 AND name=$2")
                .bind(&location.candidate_id).bind(&retained.name).execute(&result.backend).await?,
            Case::Corrupt => sqlx::query("UPDATE review_storage_outputs SET body=body || decode('00','hex') WHERE candidate_id=$1 AND name=$2")
                .bind(&location.candidate_id).bind(&retained.name).execute(&result.backend).await?,
            _ => unreachable!(),
        };
        assert_eq!(
            changed.rows_affected(),
            1,
            "fault must target exactly the owned retained body"
        );
        result.fault = Some((location, retained.name, original));
    }
    Ok(result)
}

impl Cold {
    pub(super) async fn verify_attempt(
        &mut self,
        executor: &BackgroundExecutor,
        state: &Arc<Mutex<FlowState>>,
        run: RunId,
    ) -> Result<()> {
        if matches!(self.case, Case::Healthy) {
            return Ok(());
        }
        let original_advance_ids: Vec<String> = sqlx::query_scalar(
            "SELECT id FROM work_items WHERE run_id=$1 AND kind='advance_run' AND status='pending'",
        )
        .bind(run.to_string())
        .fetch_all(&self.pool)
        .await?;
        assert!(
            !original_advance_ids.is_empty(),
            "missing original queued AdvanceRun"
        );
        assert!(
            executor.process_next_item().await?,
            "cold checkpoint had no real AdvanceRun to process"
        );
        assert_eq!(
            state.lock().unwrap().aggregates,
            1,
            "aggregator ran before cold dependency validation"
        );
        no_corpus(&self.pool, run, self.stage).await?;
        assert_eq!(
            workflow_outputs::current_generation(&self.pool, run).await?,
            self.frontier
        );
        let run_row = runs::find_by_id(&self.pool, run).await?.unwrap();
        let stage = stages::find_by_id(&self.pool, self.stage).await?.unwrap();
        let admission = db::repos::review_context_admission::readback(&self.pool).await?;
        if matches!(self.case, Case::Outage) {
            assert_eq!(
                run_row.status,
                RunStatus::Running,
                "availability became a permanent run block"
            );
            assert_ne!(stage.status, domain::stage::StageStatus::Blocked);
            assert!(
                admission.enabled,
                "transient availability disabled semantic admission"
            );
            let requeued:Vec<String>=sqlx::query_scalar("SELECT id FROM work_items WHERE run_id=$1 AND kind='advance_run' AND status='pending' AND last_error LIKE '%storage_unavailable%'")
                .bind(run.to_string()).fetch_all(&self.pool).await?;
            assert!(
                requeued.iter().any(|id| original_advance_ids.contains(id)),
                "original AdvanceRun did not reach actual typed transient requeue"
            );
            eprintln!("cold fan-in outage run={run} original_advance_requeued={requeued:?} admission_enabled=true no_corpus=true");
            drop(self.held.take());
        } else {
            assert_eq!(run_row.status, RunStatus::Blocked);
            assert_eq!(stage.status, domain::stage::StageStatus::Blocked);
            assert!(
                !admission.enabled,
                "semantic source damage did not retain the admission guard"
            );
            let failure: Value = serde_json::from_str(
                stage
                    .validation_failure_json
                    .as_deref()
                    .context("missing semantic failure")?,
            )?;
            let error = failure["error"]
                .as_str()
                .context("missing semantic error")?;
            let expected = if matches!(self.case, Case::Missing) {
                "accepted_data_missing"
            } else {
                "integrity_mismatch"
            };
            assert!(
                error.contains(expected),
                "semantic damage was not classified precisely: {error}"
            );
            assert!(!error.contains("storage_unavailable"));
            assert_eq!(failure["retryable"], false);
            eprintln!(
                "cold fan-in semantic denial run={run} case={:?} error={expected} no_corpus=true",
                self.case
            );
            let (location, name, bytes) = self
                .fault
                .take()
                .context("missing owned fault to restore")?;
            sqlx::query("INSERT INTO review_storage_outputs(candidate_id,name,access_scope_id,sha256,size_bytes,mime_type,body) VALUES($1,$2,$3,$4,$5,$6,$7) ON CONFLICT(candidate_id,name) DO UPDATE SET body=EXCLUDED.body")
                .bind(&location.candidate_id).bind(&name).bind(&location.reference.access_scope_id).bind(&location.reference.sha256)
                .bind(location.reference.size_bytes).bind(&location.reference.mime_type).bind(&bytes).execute(&self.backend).await?;
            assert_eq!(
                candidates::read_postgres(&self.backend, run, &name, &location).await?,
                bytes
            );
        }
        Ok(())
    }
}

fn native(case: Case) -> Result<()> {
    std::thread::Builder::new()
        .name(format!("cold-fan-in-{case:?}"))
        .stack_size(16 * 1024 * 1024)
        .spawn(move || {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?
                .block_on(run_fixture_with_cold(
                    "versioned_api",
                    true,
                    false,
                    Some(case),
                ))
        })?
        .join()
        .expect("cold fan-in fixture panicked")
}

#[test]
#[ignore = "requires isolated PostgreSQL; executed by review-storage cold-fan-in stage"]
fn cold_retained_sources_complete_the_genuine_three_review_flow() -> Result<()> {
    native(Case::Healthy)
}

#[test]
#[ignore = "requires isolated PostgreSQL; executed by review-storage cold-fan-in stage"]
fn unavailable_fan_in_requeues_without_disabling_admission_then_completes() -> Result<()> {
    native(Case::Outage)
}

#[test]
#[ignore = "requires isolated PostgreSQL; executed by review-storage cold-fan-in stage"]
fn missing_retained_source_preserves_semantic_guard_without_corpus() -> Result<()> {
    native(Case::Missing)
}

#[test]
#[ignore = "requires isolated PostgreSQL; executed by review-storage cold-fan-in stage"]
fn corrupt_retained_source_preserves_semantic_guard_without_corpus() -> Result<()> {
    native(Case::Corrupt)
}
