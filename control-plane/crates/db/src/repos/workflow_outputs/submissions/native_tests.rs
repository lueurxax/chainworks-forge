use super::*;
use crate::{
    evidence_spool::sha256_hex,
    repos::{
        execution_source_scopes::*, review_source_access as access, workflow_outputs as outputs,
    },
    review_storage, session_store, writer,
};
use anyhow::{ensure, Context};
use domain::ids::{AgentExecutionId, IdeaId, StageExecutionId};
use serde_json::json;
use sqlx::PgPool;
use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};
use uuid::Uuid;

include!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/support/workflow_execution.rs"
));

// Diagnostic receipts exercise the real admission and claim checks. They do
// not create a broker or grant any native process access.
async fn observe(pool: &PgPool, e: &Execution, generation: i64) -> Result<Arc<ScopeRecord>> {
    let identity = |pid| ProcessIdentity {
        pid,
        uid: 501,
        parent_pid: 1,
        process_group_id: pid,
        start_seconds: 100,
        start_micros: 500,
        executable: "/test/fixture".into(),
    };
    let controller = ScopeController::start(pool, identity(1200)).await?;
    let active = ActiveWorkflowExecution::for_dispatch(
        pool, e.run, &e.stage, &e.agent, &e.agent, generation,
    )
    .await?;
    let root = PathBuf::from(format!("/private/tmp/cws-{}", Uuid::new_v4().simple()));
    let lifetime_label = AgentExecutionId::new();
    let mut inode = 0;
    let directories = [
        root.clone(),
        root.join("state"),
        root.join("control"),
        root.join("seal"),
    ]
    .map(|path| {
        inode += 1;
        DirectoryIdentity {
            path,
            device: 1,
            inode,
        }
    });
    let layout = RuntimeLayout {
        version: 1,
        scope_id: Uuid::new_v4().to_string(),
        lifetime_label,
        runtime_root: root.clone(),
        directories,
        controller: identity(1200),
    };
    controller
        .plan_creation(
            &layout.scope_id,
            lifetime_label,
            &root,
            &layout.controller,
            &[1; 32],
        )
        .await?;
    let record = ScopeRecord::prepare(&controller, active, layout).await?;
    let hash = sha256_hex(b"fixture");
    record
        .record_observation(&ObservationReceipt {
            identity: identity(1201),
            scope_id: record.scope_id().to_owned(),
            lifetime_label,
            provider: "test".to_owned(),
            agent_execution_id: e.agent.parse()?,
            cwd: root.join("state"),
            profile_sha256: hash.clone(),
            runtime_sha256: hash.clone(),
            args_sha256: hash.clone(),
            session_configuration_sha256: hash.clone(),
            environment_hmac_sha256: hash.clone(),
            prompt_blocks_sha256: hash.clone(),
            request_sha256: hash,
        })
        .await?;
    Ok(Arc::new(record))
}

async fn admit_on_owner(
    pool: &PgPool,
    record: &ScopeRecord,
    roots: &[domain::review_context::SourceReference],
) -> Result<()> {
    let store = session_store::get(pool).context("missing native owner")?;
    let count = || {
        sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(*) FROM public.publication_guards WHERE store_id=$1
            AND relation='control_review_source_release_admissions' AND facts->>'recipient_shape_valid'='1'")
        .bind(&store.id).fetch_one(&store.pg)
    };
    let initial = count().await?;
    let mut held = Vec::new();
    for _ in 0..pool.options().get_max_connections() {
        held.push(pool.acquire().await?);
    }
    tokio::time::timeout(Duration::from_secs(3), async {
        access::preauthorize_confined_sources(pool, record.active(), roots).await?;
        assert_eq!(count().await?, initial, "preflight exposed a source");
        access::admit_confined_release(pool, record, roots).await?;
        assert_eq!(count().await?, initial + 1);
        access::with_confined_source_handoff(pool, record, roots, || Ok(())).await
    })
    .await??;
    drop(held);
    session_store::flush_execution(pool).await?;
    let projected: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM review_source_release_admissions WHERE recipient_shape_valid=1",
    )
    .fetch_one(pool)
    .await?;
    assert_eq!(projected, initial + 1);
    Ok(())
}

async fn exercise(
    pool: &PgPool,
    pg: &PgPool,
    id: &str,
    e: &Execution,
    record: Arc<ScopeRecord>,
) -> Result<()> {
    let values = BTreeMap::from([
        ("a".to_string(), "private\0résumé".to_string()),
        ("b".to_string(), "external".repeat(1024)),
        ("human".to_string(), "external".repeat(1024)),
    ]);
    let arrivals = Arc::new(Mutex::new(Vec::new()));
    let submit = |time| {
        let record = record.clone();
        let arrivals = arrivals.clone();
        let values = values.clone();
        async move {
            record
                .submit_with_agent_sources("owned", &values, time, &[], move || {
                    arrivals.lock().unwrap().push(time);
                })
                .await
        }
    };
    let request = CommitOutputs {
        run_id: e.run,
        stage_execution_id: &e.stage,
        agent_execution_id: Some(&e.agent),
        expected_generation: 0,
        idempotency_key: "owned",
        inputs: &[],
        outputs: &values,
    };
    admit_on_owner(pool, &record, &[]).await?;
    let mut held = Vec::new();
    for _ in 0..pool.options().get_max_connections() {
        held.push(pool.acquire().await?);
    }
    tokio::time::timeout(Duration::from_secs(3), async {
        ensure!(
            outputs::current_submission(pool, e.run, &e.stage, &e.agent, &e.agent, 0)
                .await?
                .is_none()
        );
        ensure!(
            outputs::interrupted_submission(pool, e.run, &e.stage, &e.agent, &e.agent, 0)
                .await?
                .is_none()
        );
        ensure!(
            outputs::interrupted_submission(pool, e.run, &e.stage, "foreign", &e.agent, 0)
                .await
                .is_err()
        );
        ensure!(
            outputs::interrupted_submission(pool, e.run, &e.stage, &e.agent, &e.agent, 1)
                .await
                .is_err()
        );
        anyhow::Ok(())
    })
    .await??;
    drop(held);
    // Use the observed attempt as the CAS basis. Restoring a hard-coded
    // zero can invalidate the original claim after testing the wrong row.
    let original = record.active().facts().attempt_count;
    let replacement = original.checked_add(1).context("attempt overflow")?;
    let replace = |from: i64, to: i64| {
        sqlx::query("UPDATE public.work_items SET attempt_count=$4
                     WHERE store_id=$1 AND id=$2 AND attempt_count=$3 AND status='running'")
            .bind(id).bind(&e.agent).bind(from).bind(to).execute(pg)
    };
    ensure!(replace(original, replacement).await?.rows_affected() == 1);
    ensure!(submit(100).await.is_err());
    ensure!(replace(replacement, original).await?.rows_affected() == 1);
    let count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM public.workflow_output_objects WHERE store_id=$1")
            .bind(id)
            .fetch_one(pg)
            .await?;
    ensure!(count == 0);

    // Keep an independent pre-submit snapshot pinned across response loss.
    // A fresh reader must see one submission even before the caller retries.
    let mut held = pool.begin().await?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ, READ ONLY")
        .execute(&mut *held).await?;
    let count_sql = "SELECT COUNT(*) FROM workflow_output_submissions";
    assert_eq!(sqlx::query_scalar::<_, i64>(count_sql).fetch_one(&mut *held).await?, 0);
    let sent = Arc::new(tokio::sync::Notify::new());
    let mut waiter =
        tokio::spawn(writer::PAUSE_SCOPED_SUBMIT_ACK.scope(sent.clone(), submit(1234)));
    tokio::select! {
        response = &mut waiter => {
            response??;
            anyhow::bail!("acknowledgement was not paused");
        }
        waited = tokio::time::timeout(Duration::from_secs(5),sent.notified()) => waited?,
    }
    waiter.abort();
    ensure!(matches!(waiter.await, Err(error) if error.is_cancelled()));
    ensure!(*arrivals.lock().unwrap() == [1234]);
    assert_eq!(sqlx::query_scalar::<_, i64>(count_sql).fetch_one(&mut *held).await?, 0);
    assert_eq!(sqlx::query_scalar::<_, i64>(count_sql).fetch_one(pool).await?, 1);
    let read = || outputs::read_submission(pool, e.run, &e.stage, &e.agent);
    ensure!(read().await?.context("missing native draft")?.outputs == values);
    let (ms, task, count): (i64, String, i64) = sqlx::query_as(
        "SELECT s.received_at_ms,o.source_work_item_id,
                (SELECT COUNT(*) FROM public.workflow_output_objects WHERE store_id=s.store_id)
         FROM public.workflow_output_submissions s JOIN public.workflow_output_submission_origins o
         USING (store_id,run_id,agent_execution_id,stage_execution_id)
         WHERE s.store_id=$1 AND s.agent_execution_id=$2",
    )
    .bind(id)
    .bind(&e.agent)
    .fetch_one(pg)
    .await?;
    ensure!(ms == 1234 && task == e.agent && count == 2);
    held.rollback().await?;
    let (a, b) = tokio::join!(submit(5678), submit(9876));
    a?;
    b?;
    authority::visible(pool).await?;
    ensure!(read().await?.context("missing projected draft")?.outputs == values);
    let mut held = Vec::new();
    for _ in 0..pool.options().get_max_connections() {
        held.push(pool.acquire().await?);
    }
    tokio::time::timeout(Duration::from_secs(3), async {
        ensure!(
            outputs::current_submission(pool, e.run, &e.stage, "foreign", &e.agent, 0)
                .await
                .is_err()
        );
        ensure!(
            outputs::current_submission(pool, e.run, &e.stage, &e.agent, &e.agent, 0)
                .await?
                .context("missing native response")?
                .outputs
                == values
        );
        anyhow::Ok(())
    })
    .await??;
    drop(held);
    ensure!(
        outputs::current_submission(pool, e.run, &e.stage, &e.agent, &e.agent, 0)
            .await?
            .context("missing exact recovery")?
            .outputs
            == values
    );
    ensure!(
        outputs::read_submission(pool, e.run, "wrong-stage", &e.agent)
            .await?
            .is_none()
    );
    submit(7777).await?;
    ensure!(*arrivals.lock().unwrap() == [1234]);
    let changed = BTreeMap::from([("a".to_string(), "different".to_string())]);
    let conflict = outputs::submit(
        pool,
        &CommitOutputs {
            outputs: &changed,
            ..request
        },
    )
    .await
    .unwrap_err();
    ensure!(matches!(
        conflict.downcast_ref::<OutputError>(),
        Some(OutputError::IdempotencyConflict)
    ));
    sqlx::query(
        "UPDATE public.workflow_output_submission_origins SET source_work_item_id='other'
        WHERE store_id=$1 AND agent_execution_id=$2",
    )
    .bind(id)
    .bind(&e.agent)
    .execute(pg)
    .await?;
    ensure!(read().await.is_err());
    ensure!(submit(8888).await.is_err());
    ensure!(outputs::submit(pool, &request).await.is_err());
    sqlx::query(
        "UPDATE public.workflow_output_submission_origins SET source_work_item_id=$2
        WHERE store_id=$1 AND agent_execution_id=$2",
    )
    .bind(id)
    .bind(&e.agent)
    .execute(pg)
    .await?;
    ensure!(read().await?.context("restored origin")?.outputs == values);
    record.revoke().await?;
    ensure!(submit(9999).await.is_err());
    outputs::submit(pool, &request).await?;
    ensure!(
        read()
            .await?
            .context("missing private response after revoke")?
            .outputs
            == values
    );
    sqlx::query(
        "UPDATE public.workflow_output_submissions SET received_at_ms=42 WHERE store_id=$1",
    )
    .bind(id)
    .execute(pg)
    .await?;
    ensure!(read().await.is_err());
    ensure!(outputs::submit(pool, &request).await.is_err());
    // A surviving origin still identifies the private submission. Reporting
    // an absent draft here could allow another provider response on recovery.
    let removed = sqlx::query(
        "DELETE FROM public.workflow_output_submissions WHERE store_id=$1 AND agent_execution_id=$2",
    )
    .bind(id)
    .bind(&e.agent)
    .execute(pg)
    .await?;
    ensure!(removed.rows_affected() == 1);
    ensure!(read().await.is_err());
    ensure!(*arrivals.lock().unwrap() == [1234]);
    Ok(())
}

async fn install_snapshots(
    pool: &PgPool,
    e: &Execution,
    workflow: serde_json::Value,
    catalog: serde_json::Value,
) -> Result<()> {
    let workflow = workflow.to_string();
    let catalog = catalog.to_string();
    sqlx::query(
        "UPDATE runs SET workflow_snapshot_json=$1,workflow_snapshot_hash=$2,
        catalog_snapshot_json=$3,catalog_snapshot_hash=$4 WHERE id=$5",
    )
    .bind(&workflow)
    .bind(sha256_hex(workflow.as_bytes()))
    .bind(&catalog)
    .bind(sha256_hex(catalog.as_bytes()))
    .bind(e.run.to_string())
    .execute(pool)
    .await?;
    Ok(())
}

async fn isolated_scope(
    workflow: serde_json::Value,
    catalog: serde_json::Value,
    prepare: impl std::ops::AsyncFnOnce(&PgPool, &Execution) -> Result<i64>,
    check: impl std::ops::AsyncFnOnce(
        &PgPool,
        &PgPool,
        &str,
        &Execution,
        Arc<ScopeRecord>,
    ) -> Result<()>,
) -> Result<()> {
    let pg = crate::pg_fixture::server().await?;
    review_storage::verify_backend(&pg).await?;
    let root = tempfile::tempdir()?;
    let file = format!("{}", root.path().join("drafts.sqlite").display());
    let pool = crate::pg_fixture::open(&file).await?;
    writer::register_shared_writer(&pool, Arc::new(writer::DbWriter::new(pool.clone()))).await?;
    let e = Execution::proof_producer(&pool).await?;
    let generation = prepare(&pool, &e).await?;
    install_snapshots(&pool, &e, workflow, catalog).await?;
    // Match daemon startup. A controller started before session ownership
    // has no durable epoch and cannot grant a native publication.
    crate::pg_fixture::require_owner(&pool, pg.clone()).await?;
    let record = observe(&pool, &e, generation).await?;
    let id = session_store::get(&pool)
        .context("missing native owner")?
        .id
        .clone();
    let result = check(&pool, &pg, &id, &e, record).await;
    if let Some(writer) = writer::shared_writer_for(&pool).await {
        writer.shutdown().await;
    }
    pool.close().await;
    sqlx::query("DELETE FROM public.run_progress WHERE store_id=$1")
        .bind(&id)
        .execute(&pg)
        .await?;
    sqlx::query("DELETE FROM public.session_stores WHERE store_id=$1")
        .bind(&id)
        .execute(&pg)
        .await?;
    pg.close().await;
    result
}

#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn private_commit_requires_native_claim_and_preserves_original_arrival() -> Result<()> {
    isolated_scope(
        json!({"initial_state":"review","states":{"review":{"owner":"fred"}}}),
        json!({"agents":[{"id":"fred"}]}),
        async |_, _| Ok(0),
        exercise,
    )
    .await
}

async fn submit_without_local_connections(
    pool: &PgPool,
    scope: &ScopeRecord,
    arrival: Arc<Mutex<Vec<i64>>>,
    at: i64,
) -> Result<()> {
    let roots: Vec<_> = scope
        .active()
        .facts()
        .visible_inputs
        .values()
        .cloned()
        .collect();
    let mut held = Vec::new();
    for _ in 0..pool.options().get_max_connections() {
        held.push(pool.acquire().await?);
    }
    let values = BTreeMap::from([("a".to_string(), "native draft".to_string())]);
    let result = tokio::time::timeout(Duration::from_secs(5), async {
        scope
            .submit_with_agent_sources("seed", &values, at, &roots, move || {
                arrival.lock().unwrap().push(at);
            })
            .await?;
        let facts = scope.active().facts();
        let response = outputs::read_submission(
            pool,
            facts.run_id,
            &facts.stage_execution_id,
            &facts.agent_execution_id,
        )
        .await?
        .context("missing native response")?;
        ensure!(response.outputs == values);
        Ok::<_, anyhow::Error>(())
    })
    .await;
    drop(held);
    result.context("private response waited for SQLite")?
}

async fn check_seed_policy(
    pool: &PgPool,
    pg: &PgPool,
    store: &str,
    e: &Execution,
    record: Arc<ScopeRecord>,
) -> Result<()> {
    let arrivals = Arc::new(Mutex::new(Vec::new()));
    let submit = |at| submit_without_local_connections(pool, &record, arrivals.clone(), at);
    let rule = |name: &str, allowed| access::PolicyRule {
        recipient: access::Recipient::Agent {
            run_id: e.run,
            stage_execution_id: e.stage.clone(),
            agent_execution_id: e.agent.clone(),
            role_id: "fred".to_string(),
        },
        source_name: name.to_string(),
        allowed,
    };
    expect_denial(submit(90).await)?;
    admit_on_owner(pool, &record, &[]).await?;
    // The last byte sent must observe the live owner even for a prompt
    // whose only implicit dependency is the run's initial Idea.
    let send = || access::with_confined_source_handoff(pool, &record, &[], || Ok(()));
    let mut held = Vec::new();
    for _ in 0..pool.options().get_max_connections() {
        held.push(pool.acquire().await?);
    }
    tokio::time::timeout(Duration::from_secs(5), send()).await??;
    drop(held);
    let original: String =
        sqlx::query_scalar("SELECT import_sha256 FROM public.session_stores WHERE store_id=$1")
            .bind(store)
            .fetch_one(pg)
            .await?;
    let owner = |hash: String| async move {
        sqlx::query("UPDATE public.session_stores SET import_sha256=$2 WHERE store_id=$1")
            .bind(store)
            .bind(hash)
            .execute(pg)
            .await
    };
    owner("0".repeat(64)).await?;
    ensure!(send().await.is_err());
    owner(original).await?;
    send().await?;
    access::configure(pool, e.run, 0, &[rule("idea", false)]).await?;
    let denied = submit(100).await.unwrap_err();
    ensure!(matches!(
        denied.downcast_ref::<access::AccessError>(),
        Some(access::AccessError::NotFound)
    ));
    ensure!(outputs::read_submission(pool, e.run, &e.stage, &e.agent)
        .await?
        .is_none());
    access::configure(pool, e.run, 1, &[rule("input.idea", true)]).await?;
    // A replacement policy can permit a new submission while invalidating
    // the old prompt handoff, even when the new grant is permissive.
    ensure!(send().await.unwrap_err().is::<access::AccessError>());
    let policy: String = sqlx::query_scalar(
        "SELECT facts::TEXT FROM public.publication_guards WHERE store_id=$1
        AND relation='review_source_access_policies' AND identity=$2",
    )
    .bind(store)
    .bind(e.run.to_string())
    .fetch_one(pg)
    .await?;
    let changed = sqlx::query(
        "UPDATE public.publication_guards
            SET facts=JSONB_SET(facts,'{rules_json}',TO_JSONB('[]'::TEXT))
            WHERE store_id=$1 AND relation='review_source_access_policies' AND identity=$2",
    )
    .bind(store)
    .bind(e.run.to_string())
    .execute(pg)
    .await?;
    ensure!(changed.rows_affected() == 1);
    let invalid = access::admit_confined_release(pool, &record, &[])
        .await
        .unwrap_err();
    ensure!(
        access::configure(pool, e.run, 1, &[rule("input.idea", true)])
            .await
            .is_err()
    );
    ensure!(matches!(
        invalid.downcast_ref::<access::AccessError>(),
        Some(access::AccessError::StaleAuthorization)
    ));
    sqlx::query(
        "UPDATE public.publication_guards SET facts=$3::JSONB
        WHERE store_id=$1 AND relation='review_source_access_policies' AND identity=$2",
    )
    .bind(store)
    .bind(e.run.to_string())
    .bind(policy)
    .execute(pg)
    .await?;
    ensure!(access::configure(pool, e.run, 1, &[rule("input.idea", true)]).await? == 2);
    submit(200).await?;
    submit(300).await?;
    access::configure(pool, e.run, 2, &[rule("input.idea", false)]).await?;
    let revoked = submit(400).await.unwrap_err();
    ensure!(matches!(
        revoked.downcast_ref::<access::AccessError>(),
        Some(access::AccessError::NotFound)
    ));
    let removed = sqlx::query(
        "DELETE FROM public.publication_guards
        WHERE store_id=$1 AND relation='review_source_access_policies' AND identity=$2",
    )
    .bind(store)
    .bind(e.run.to_string())
    .execute(pg)
    .await?;
    ensure!(removed.rows_affected() == 1);
    let unconfirmed = submit(500).await.unwrap_err();
    ensure!(matches!(
        unconfirmed.downcast_ref::<review_storage::StorageError>(),
        Some(review_storage::StorageError::Integrity)
    ));
    ensure!(*arrivals.lock().unwrap() == [200]);
    Ok(())
}

#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn implicit_idea_policy_fences_creation_and_replay_without_sqlite_connections() -> Result<()>
{
    isolated_scope(
        json!({"initial_state":"review","states":{"review":{"owner":"coordinator","run":[]}}}),
        json!({
            "catalog_snapshot_format_version": 2,
            "chainworks_compiled": {
                "schema_version": 1,
                "mission_context_version": "agent_mission_context_v1",
                "skill_bundles": {}
            },
            "agents":[{"id":"fred"},{"id":"coordinator"}],
        }),
        async |_, _| Ok(0),
        check_seed_policy,
    )
    .await
}

async fn graph_fixture(pool: &PgPool, e: &Execution) -> Result<i64> {
    use crate::repos::review_context::reviewer_assignments::{
        intern_assignment_tx, ReviewScopeAssignment,
    };
    let seeds = BTreeMap::from([
        ("direct".to_owned(), "input".to_owned()),
        ("retained".to_owned(), "other".to_owned()),
    ]);
    let first = outputs::commit(
        pool,
        &CommitOutputs {
            run_id: e.run,
            stage_execution_id: &e.stage,
            agent_execution_id: None,
            expected_generation: 0,
            idempotency_key: "sources",
            inputs: &[],
            outputs: &seeds,
        },
    )
    .await?;
    ensure!(first == 1);
    let agent = e.new_agent(pool, "wrapper", first).await?;
    sqlx::query(
        "UPDATE work_items SET payload_json=(payload_json::jsonb||jsonb_build_object('task_inputs',json_build_array('direct'),'task_outputs',json_build_array('wrapper'),'declared_outputs',json_build_array()))::text WHERE id=$1",
    )
    .bind(&agent)
    .execute(pool)
    .await?;
    // The second edge came from an actual release, outside task_inputs.
    let retained = access::workflow_reference_at(pool, e.run, "retained", first).await?;
    access::admit_release(
        pool,
        &access::Recipient::Agent {
            run_id: e.run,
            stage_execution_id: e.stage.clone(),
            role_id: "fred".to_string(),
            agent_execution_id: agent.clone(),
        },
        &[retained],
        None,
    )
    .await?;
    let wrapper = BTreeMap::from([("wrapper".to_owned(), "derived".to_owned())]);
    let second = outputs::commit(
        pool,
        &CommitOutputs {
            run_id: e.run,
            stage_execution_id: &e.stage,
            agent_execution_id: Some(&agent),
            expected_generation: first,
            idempotency_key: "wrapper",
            inputs: &[],
            outputs: &wrapper,
        },
    )
    .await?;
    ensure!(second == 2);
    let assignment = ReviewScopeAssignment {
        schema_version: "review_scope_assignment_v1".into(),
        policy_id: "selected_reviewers_all_required".into(),
        run_id: e.run,
        review_pass_id: e.stage.clone(),
        source_review_pass_ids: vec![],
        source_review_pass_id: None,
        reviewed_proposal: access::workflow_reference_at(pool, e.run, "wrapper", second).await?,
        selected_agent_ids: vec!["fred".into()],
        items: vec![],
    };
    let mut tx = pool.begin().await?;
    let reference = intern_assignment_tx(&mut tx, &e.agent, "fred", second, &assignment).await?;
    sqlx::query(
        "UPDATE work_items SET payload_json=(payload_json::jsonb||jsonb_build_object('task_inputs',json_build_array('wrapper'),'workflow_output_generation',$1::bigint,'task_name','dynamic_review_fred','run_id',$2::text,'p060_input_generation',$1::bigint,'reviewer_assignment_ref',$3::jsonb))::text WHERE id=$4",
    )
    .bind(second)
    .bind(e.run.to_string())
    .bind(serde_json::to_string(&reference)?)
    .bind(&e.agent)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(second)
}

fn agent_rule(
    e: &Execution,
    stage: &str,
    agent: &str,
    name: &str,
    allowed: bool,
) -> access::PolicyRule {
    access::PolicyRule {
        recipient: access::Recipient::Agent {
            run_id: e.run,
            stage_execution_id: stage.to_owned(),
            agent_execution_id: agent.to_owned(),
            role_id: "fred".to_owned(),
        },
        source_name: name.to_owned(),
        allowed,
    }
}

fn expect_denial(response: Result<()>) -> Result<()> {
    let error = response.expect_err("an unverified grant reached private submission");
    ensure!(
        matches!(
            error.downcast_ref::<access::AccessError>(),
            Some(access::AccessError::NotFound)
        ),
        "unexpected refusal: {error:#}"
    );
    Ok(())
}

async fn check_graph(
    pool: &PgPool,
    pg: &PgPool,
    store: &str,
    e: &Execution,
    record: Arc<ScopeRecord>,
) -> Result<()> {
    let roots = vec![record.active().facts().visible_inputs["wrapper"].clone()];
    let arrivals = Arc::new(Mutex::new(Vec::new()));
    let submit = |at| submit_without_local_connections(pool, &record, arrivals.clone(), at);
    // A caller cannot turn a visible input into an admission by naming it.
    expect_denial(submit(1).await)?;
    admit_on_owner(pool, &record, &roots).await?;
    access::with_confined_source_handoff(pool, &record, &roots, || Ok(())).await?;
    expect_denial(access::with_confined_source_handoff(pool, &record, &[], || Ok(())).await)?;
    let denied = |name| agent_rule(e, &e.stage, &e.agent, name, false);
    access::configure(pool, e.run, 0, &[denied("direct")]).await?;
    expect_denial(submit(2).await)?;
    access::configure(pool, e.run, 1, &[]).await?;
    submit(3).await?;
    access::configure(pool, e.run, 2, &[denied("retained")]).await?;
    expect_denial(submit(4).await)?;
    access::configure(pool, e.run, 3, &[]).await?;
    submit(5).await?;
    let prior: String = sqlx::query_scalar(
        "SELECT basis_json FROM public.workflow_output_input_provenance
         WHERE store_id=$1 AND run_id=$2 AND generation=2 AND name='direct'",
    )
    .bind(store)
    .bind(e.run.to_string())
    .fetch_one(pg)
    .await?;
    let replace = |value: String| async move {
        sqlx::query(
            "UPDATE public.workflow_output_input_provenance SET basis_json=$3
            WHERE store_id=$1 AND run_id=$2 AND generation=2 AND name='direct'",
        )
        .bind(store)
        .bind(e.run.to_string())
        .bind(value)
        .execute(pg)
        .await
    };
    ensure!(replace("{}".to_string()).await?.rows_affected() == 1);
    expect_denial(submit(6).await)?;
    replace(prior).await?;
    submit(7).await?;
    let facts: String = sqlx::query_scalar(
        "SELECT facts::TEXT FROM public.publication_guards
         WHERE store_id=$1 AND relation='control_review_assignment_bodies'",
    )
    .bind(store)
    .fetch_one(pg)
    .await?;
    let changed = sqlx::query(
        "UPDATE public.publication_guards
        SET facts=JSONB_SET(facts,'{body_json}',TO_JSONB('{}'::TEXT))
        WHERE store_id=$1 AND relation='control_review_assignment_bodies'",
    )
    .bind(store)
    .execute(pg)
    .await?;
    ensure!(changed.rows_affected() == 1);
    expect_denial(submit(70).await)?;
    sqlx::query(
        "UPDATE public.publication_guards SET facts=$2::JSONB
        WHERE store_id=$1 AND relation='control_review_assignment_bodies'",
    )
    .bind(store)
    .bind(facts)
    .execute(pg)
    .await?;
    submit(71).await?;
    let (admission, _) = record.admission.get().context("missing admission pin")?;
    let changed = sqlx::query(
        "UPDATE public.publication_guards
        SET facts=JSONB_SET(facts,'{confined_graph_json}',TO_JSONB('{}'::TEXT))
        WHERE store_id=$1 AND relation='control_review_source_release_admissions' AND identity=$2",
    )
    .bind(store)
    .bind(admission)
    .execute(pg)
    .await?;
    ensure!(changed.rows_affected() == 1);
    expect_denial(submit(8).await)?;
    ensure!(*arrivals.lock().unwrap() == [3]);
    Ok(())
}

#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn explicit_graph_creation_and_replay_require_postgres_provenance() -> Result<()> {
    isolated_scope(
        json!({"initial_state":"review","states":{"review":{"owner":"fred"}}}),
        json!({"agents":[{"id":"fred"}]}),
        graph_fixture,
        check_graph,
    )
    .await
}

async fn seed_previous_attempts(pool: &PgPool, e: &Execution) -> Result<i64> {
    sqlx::query("UPDATE stage_executions SET attempt_number=2 WHERE id=$1")
        .bind(&e.stage)
        .execute(pool)
        .await?;
    sqlx::query(
        "INSERT INTO stage_executions (id,run_id,stage_id,label,status,started_at)
        VALUES ('previous-stage',$1,'review','review','completed','now')",
    )
    .bind(e.run.to_string())
    .execute(pool)
    .await?;
    sqlx::query(
        "INSERT INTO agent_executions
        (id,stage_execution_id,owner_id,agent_id,provider,status,started_at) VALUES
        ('failed-agent',$1,$1,'fred','test','failed','now'),
        ('previous-agent','previous-stage','previous-stage','fred','test','completed','now')",
    )
    .bind(&e.stage)
    .execute(pool)
    .await?;
    sqlx::query("INSERT INTO retry_stage_execution_authorities
        (id,run_id,stage_id,target_stage_execution_id,entry_kind,authority_state,created_at,updated_at)
        VALUES ('retry',$1,'review',$2,'retry_stage','completed','now','now')")
        .bind(e.run.to_string()).bind(&e.stage).execute(pool).await?;
    Ok(0)
}

async fn check_previous_attempts(
    pool: &PgPool,
    _pg: &PgPool,
    _store: &str,
    e: &Execution,
    record: Arc<ScopeRecord>,
) -> Result<()> {
    admit_on_owner(pool, &record, &[]).await?;
    let arrivals = Arc::new(Mutex::new(Vec::new()));
    let submit = |at| submit_without_local_connections(pool, &record, arrivals.clone(), at);
    let prior = agent_rule(e, "previous-stage", "previous-agent", "idea", false);
    let failed = agent_rule(e, &e.stage, "failed-agent", "idea", false);
    let grant = agent_rule(e, &e.stage, &e.agent, "idea", true);
    for (index, rules) in [
        vec![failed],
        vec![prior.clone()],
        vec![prior.clone(), grant],
        vec![prior],
    ]
    .into_iter()
    .enumerate()
    {
        let version = access::configure(pool, e.run, index as i64, &rules).await?;
        let original = access::preauthorize_confined_sources(pool, record.active(), &[]).await;
        let native = submit(version).await;
        if index == 2 {
            original?;
            native?;
        } else {
            expect_denial(original)?;
            expect_denial(native)?;
        }
    }
    ensure!(*arrivals.lock().unwrap() == [3]);
    Ok(())
}

#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn inherited_denial_tracks_attempt_and_explicit_regrant() -> Result<()> {
    isolated_scope(
        json!({"initial_state":"review","states":{"review":{"owner":"fred"}}}),
        json!({"agents":[{"id":"fred"}]}),
        seed_previous_attempts,
        check_previous_attempts,
    )
    .await
}

const REVIEW: &str = "proposal_review_private";

async fn review_lifecycle(pool: &PgPool, pg: &PgPool, e: &Execution, id: &str) -> Result<()> {
    use domain::{
        agent::{AgentExecutionRuntimeFacts, AgentOutputSettlement},
        artifact_contracts::ArtifactSourceGenerationClaimKey,
        mediation::OwnerKind,
    };
    let body = "résumé\0".repeat(4096);
    let sha = sha256_hex(body.as_bytes());
    let outputs = BTreeMap::from([(REVIEW.to_string(), body.clone())]);
    let request = CommitOutputs {
        run_id: e.run,
        stage_execution_id: &e.stage,
        agent_execution_id: Some(&e.agent),
        expected_generation: 0,
        idempotency_key: "draft",
        inputs: &[],
        outputs: &outputs,
    };
    let read = || outputs::read_submission(pool, e.run, &e.stage, &e.agent);
    let submit = || outputs::submit(pool, &request);
    let root = session_store::get(pool)
        .context("missing owner")?
        .object_root
        .clone()
        .context("missing object root")?;
    submit().await?;
    submit().await?;
    ensure!(!root.join(&sha).try_exists()?);
    let created: bool = sqlx::query_scalar(
        "SELECT d.body=$4 AND d.candidate_id IS NULL AND d.size_bytes=OCTET_LENGTH($4::BYTEA)
           AND d.xmin=s.xmin AND d.xmin=o.xmin AND d.sha256=$5 AND b.inline_body IS NULL
           AND o.task_payload_json::JSONB->'postgres_draft_names'=JSONB_BUILD_ARRAY(d.name)
         FROM public.publication_drafts d
         JOIN public.workflow_output_submissions s USING(store_id,run_id,agent_execution_id)
         JOIN public.workflow_output_submission_origins o USING(store_id,run_id,agent_execution_id)
         JOIN public.workflow_output_objects b ON b.store_id=d.store_id AND b.sha256=d.sha256
         WHERE d.store_id=$1 AND d.agent_execution_id=$2 AND d.name=$3",
    )
    .bind(id)
    .bind(&e.agent)
    .bind(REVIEW)
    .bind(body.as_bytes())
    .bind(&sha)
    .fetch_one(pg)
    .await?;
    ensure!(created);
    ensure!(read().await?.context("missing draft")?.outputs == outputs);
    ensure!(
        outputs::current_submission(pool, e.run, &e.stage, &e.agent, &e.agent, 0)
            .await?
            .context("missing recovery")?
            .outputs
            == outputs
    );
    let prepared = outputs::prepare(pool, &request).await?;
    let now = Utc::now();
    let mut facts = AgentExecutionRuntimeFacts::defaults_for(e.agent.parse()?, now);
    facts.valid_required_outputs = true;
    facts.output_settlement = AgentOutputSettlement::ValidOutputsFromCompletedExecution;
    let settlement = outputs::native::Settlement {
        claim: ArtifactSourceGenerationClaimKey {
            run_id: e.run,
            agent_execution_id: e.agent.parse()?,
            stage_execution_id: Some(e.stage.parse()?),
            owner_kind: OwnerKind::StageExecution,
            owner_id: e.stage.clone(),
            source_work_item_id: e.agent.clone(),
        },
        completed_at: now,
        facts,
        diagnostics: None,
        receipt: None,
        schemas: json!({ (REVIEW): [REVIEW,"text"] }),
    };
    ensure!(matches!(
        outputs::native::accept(pool, &prepared, settlement).await?,
        outputs::native::Outcome::Accepted
    ));
    let candidate: String = sqlx::query_scalar(
        "SELECT d.candidate_id FROM public.publication_drafts d
         JOIN public.publication_settlements z USING(store_id,run_id,agent_execution_id)
         WHERE d.store_id=$1 AND d.name=$2 AND d.body IS NULL AND d.xmin=z.xmin",
    )
    .bind(id)
    .bind(REVIEW)
    .fetch_one(pg)
    .await?;
    ensure!(!root.join(&sha).try_exists()?);
    submit().await?;
    ensure!(read().await?.context("missing accepted draft")?.outputs == outputs);
    // Neither the exact local bytes nor the accepted review cache can
    // substitute for a broken scoped reference in PostgreSQL.
    tokio::fs::create_dir_all(&root).await?;
    tokio::fs::write(root.join(&sha), body.as_bytes()).await?;
    let changed = sqlx::query(
        "UPDATE public.review_storage_outputs
        SET access_scope_id='wrong' WHERE candidate_id=$1 AND name=$2",
    )
    .bind(&candidate)
    .bind(REVIEW)
    .execute(pg)
    .await?;
    ensure!(changed.rows_affected() == 1);
    for rejected in [read().await.unwrap_err(), submit().await.unwrap_err()] {
        ensure!(matches!(
            rejected.downcast_ref::<review_storage::StorageError>(),
            Some(review_storage::StorageError::Integrity)
        ));
    }
    let removed =
        sqlx::query("DELETE FROM public.publication_drafts WHERE store_id=$1 AND name=$2")
            .bind(id)
            .bind(REVIEW)
            .execute(pg)
            .await?;
    ensure!(removed.rows_affected() == 1);
    ensure!(matches!(
        read()
            .await
            .unwrap_err()
            .downcast_ref::<review_storage::StorageError>(),
        Some(review_storage::StorageError::Integrity)
    ));
    Ok(())
}

/// Exercise the same prepared output through a transaction which also owns
/// local ledger updates. Its draft link must survive both restore rehearsal
/// and a restart without relying on a native completion record.
async fn coupled_draft_lifecycle(
    pool: &PgPool,
    pg: &PgPool,
    e: &Execution,
    id: &str,
    file: &str,
) -> Result<()> {
    use crate::session_store::backup;
    let body = "acknowledged review".repeat(4096);
    let outputs = BTreeMap::from([(REVIEW.to_string(), body.clone())]);
    let request = CommitOutputs {
        run_id: e.run,
        stage_execution_id: &e.stage,
        agent_execution_id: Some(&e.agent),
        expected_generation: 0,
        idempotency_key: "coupled-review",
        inputs: &[],
        outputs: &outputs,
    };
    outputs::submit(pool, &request).await?;
    ensure!(outputs::commit(pool, &request).await? == 1);
    session_store::flush_execution(pool).await?;
    let linked: bool = sqlx::query_scalar(
        "SELECT d.coupled_generation=g.generation AND d.body IS NULL AND d.candidate_id=a.candidate_id
           AND d.xmin=g.xmin AND d.xmin=a.xmin AND d.xmin=l.xmin AND b.body=$4
           AND NOT EXISTS (SELECT 1 FROM public.publication_settlements z WHERE z.store_id=d.store_id)
         FROM public.publication_drafts d
         JOIN public.workflow_output_generations g USING(store_id,run_id,agent_execution_id)
         JOIN public.publication_acceptances a ON a.store_id=g.store_id AND a.run_id=g.run_id
           AND a.generation=g.generation
         JOIN public.publication_locations l ON l.store_id=a.store_id AND l.run_id=a.run_id
           AND l.generation=a.generation AND l.candidate_id=a.candidate_id AND l.name=d.name
         JOIN public.review_storage_outputs b ON b.candidate_id=l.candidate_id
           AND b.name=l.name AND b.access_scope_id=l.access_scope_id
         WHERE d.store_id=$1 AND d.agent_execution_id=$2 AND d.name=$3",
    )
    .bind(id)
    .bind(&e.agent)
    .bind(REVIEW)
    .bind(body.as_bytes())
    .fetch_one(pg)
    .await?;
    ensure!(linked, "coupled publication kept a second body");
    outputs::submit(pool, &request).await?;
    ensure!(outputs::commit(pool, &request).await? == 1);
    session_store::flush_execution(pool).await?;
    let bytes = backup::fixture::capture(pg, id).await?;
    backup::fixture::verify(pg, id, &bytes, &sha256_hex(&bytes)).await?;
    if let Some(writer) = writer::shared_writer_for(pool).await {
        writer.shutdown().await;
    }
    pool.close().await;
    let reopened = crate::pg_fixture::registered(file).await?;
    let result: Result<()> = async {
        review_storage::install_backend(&reopened, pg.clone()).await?;
        crate::pg_fixture::require_owner(&reopened, pg.clone()).await?;
        let read = || outputs::read_submission(&reopened, e.run, &e.stage, &e.agent);
        ensure!(read().await?.context("coupled body lost")?.outputs == outputs);
        // Even a visible candidate and identical local data cannot establish
        // the authority of a different generation or a missing settlement.
        for generation in [Some(2_i64), None] {
            let changed = sqlx::query(
                "UPDATE public.publication_drafts SET coupled_generation=$1
                 WHERE store_id=$2 AND agent_execution_id=$3 AND name=$4",
            )
            .bind(generation)
            .bind(id)
            .bind(&e.agent)
            .bind(REVIEW)
            .execute(pg)
            .await?;
            ensure!(changed.rows_affected() == 1);
            ensure!(matches!(
                read()
                    .await
                    .unwrap_err()
                    .downcast_ref::<review_storage::StorageError>(),
                Some(review_storage::StorageError::Integrity)
            ));
        }
        Ok(())
    }
    .await;
    if let Some(writer) = writer::shared_writer_for(&reopened).await {
        writer.shutdown().await;
    }
    reopened.close().await;
    result
}

#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn review_draft_links_exact_settlement_without_workflow_spool_or_local_fallback() -> Result<()>
{
    exercise_draft_link(false).await?;
    exercise_draft_link(true).await
}

async fn exercise_draft_link(coupled: bool) -> Result<()> {
    let pg = crate::pg_fixture::server().await?;
    review_storage::verify_backend(&pg).await?;
    let root = tempfile::tempdir()?;
    let file = format!("{}", root.path().join("review.sqlite").display());
    let pool = crate::pg_fixture::open(&file).await?;
    writer::register_shared_writer(&pool, Arc::new(writer::DbWriter::new(pool.clone()))).await?;
    let e = Execution::proof_producer(&pool).await?;
    install_snapshots(
        &pool,
        &e,
        json!({"initial_state":"review","states":{"review":{"owner":"fred"}}}),
        json!({"agents":[{"id":"fred"}]}),
    )
    .await?;
    sqlx::query(
        "UPDATE work_items SET attempt_count=1,
        payload_json=(payload_json::jsonb||jsonb_build_object('run_id',run_id,'task_outputs',json_build_array($1::text),'declared_outputs',json_build_array()))::text WHERE id=$2",
    )
    .bind(REVIEW)
    .bind(&e.agent)
    .execute(&pool)
    .await?;
    review_storage::install_backend(&pool, pg.clone()).await?;
    crate::pg_fixture::require_route(&pool, e.run, 1, review_storage::POSTGRES_BACKEND).await?;
    crate::pg_fixture::require_owner(&pool, pg.clone()).await?;
    let id = session_store::get(&pool)
        .context("missing owner")?
        .id
        .clone();
    let result = if coupled {
        coupled_draft_lifecycle(&pool, &pg, &e, &id, &file).await
    } else {
        review_lifecycle(&pool, &pg, &e, &id).await
    };
    if !pool.is_closed() {
        if let Some(writer) = writer::shared_writer_for(&pool).await {
            writer.shutdown().await;
        }
        pool.close().await;
    }
    sqlx::query(
        "DELETE FROM public.review_storage_outputs WHERE candidate_id IN
        (SELECT candidate_id FROM public.review_storage_candidates WHERE run_id=$1)",
    )
    .bind(e.run.to_string())
    .execute(&pg)
    .await?;
    sqlx::query("DELETE FROM public.review_storage_candidates WHERE run_id=$1")
        .bind(e.run.to_string())
        .execute(&pg)
        .await?;
    for table in ["run_progress", "work_item_completions", "session_stores"] {
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "DELETE FROM public.{table} WHERE store_id=$1"
        )))
        .bind(&id)
        .execute(&pg)
        .await?;
    }
    pg.close().await;
    result
}

#[tokio::test]
#[ignore = "isolated PostgreSQL"]
async fn recovery_links_only_a_cancelled_source_on_the_same_reclaimed_item() -> Result<()> {
    isolated_scope(
        json!({"initial_state":"review","states":{"review":{"owner":"fred"}}}),
        json!({"agents":[{"id":"fred"}]}),
        async |_,_| Ok(0),
        async |pool,pg,id,e,record| {
            admit_on_owner(pool,&record,&[]).await?;
            let values=BTreeMap::from([("a".to_string(),"response".to_string()),("b".into(),"data".into()),("human".into(),"data".into())]);
            record.submit_with_agent_sources("owned",&values,1234,&[], ||{}).await.context("original response")?;
            let next=AgentExecutionId::new().to_string();
            let mut tx=writer::begin_repository_transaction(pool,"executor.claim_invoke_agent_work_item_with_start").await?;
            sqlx::query("UPDATE agent_executions SET status='cancelled' WHERE id=$1")
                .bind(&e.agent).execute(&mut **tx).await?;
            sqlx::query("UPDATE artifact_source_generation_claims SET claim_state='superseded',superseded_at='now' WHERE agent_execution_id=$1")
                .bind(&e.agent).execute(&mut **tx).await?;
            sqlx::query("INSERT INTO agent_executions(id,stage_execution_id,owner_id,agent_id,provider,status,started_at)
                VALUES($1,$2,$2,'fred','test','running','now')")
                .bind(&next).bind(&e.stage).execute(&mut **tx).await?;
            sqlx::query("INSERT INTO artifact_source_generation_claims
                (run_id,owner_id,stage_execution_id,agent_execution_id,source_work_item_id,created_at,updated_at)
                VALUES($1,$2,$2,$3,$4,'now','now')")
                .bind(e.run.to_string()).bind(&e.stage).bind(&next).bind(&e.agent).execute(&mut **tx).await?;
            sqlx::query("UPDATE work_items SET attempt_count=2,payload_json=jsonb_set(jsonb_set(jsonb_set(
                payload_json::jsonb,'{workflow_output_execution}',to_jsonb($1::text)),
                '{p058_claimed,agent_execution_id}',to_jsonb($1::text)),
                '{p058_claimed,artifact_claim_key,agent_execution_id}',to_jsonb($1::text))::text WHERE id=$2")
                .bind(&next).bind(&e.agent).execute(&mut **tx).await?;
            tx.commit().await?;
            let mut held = Vec::new();
            for _ in 0..pool.options().get_max_connections() {
                held.push(pool.acquire().await?);
            }
            tokio::time::timeout(Duration::from_secs(4), async {
                for _ in 0..2 {
                    let recovered=outputs::interrupted_submission(pool,e.run,&e.stage,&e.agent,&next,0)
                        .await?.context("missing interrupted response")?;
                    ensure!(recovered.agent_execution_id==e.agent && recovered.outputs==values);
                }
                let count:i64=sqlx::query_scalar("SELECT COUNT(*) FROM public.workflow_output_recovery_sources
                    WHERE store_id=$1 AND source_agent_execution_id=$2 AND agent_execution_id=$3")
                    .bind(id).bind(&e.agent).bind(&next).fetch_one(pg).await?;
                ensure!(count==1);
                sqlx::query("UPDATE public.workflow_output_recovery_sources SET source_work_item_id='other'
                    WHERE store_id=$1 AND agent_execution_id=$2").bind(id).bind(&next).execute(pg).await?;
                ensure!(outputs::interrupted_submission(pool,e.run,&e.stage,&e.agent,&next,0).await.is_err());
                sqlx::query("UPDATE public.workflow_output_recovery_sources SET source_work_item_id=$3
                    WHERE store_id=$1 AND agent_execution_id=$2").bind(id).bind(&next).bind(&e.agent).execute(pg).await?;
                anyhow::Ok(())
            }).await??;
            drop(held);
            authority::visible(pool).await?;
            let local:String=sqlx::query_scalar("SELECT source_agent_execution_id FROM workflow_output_recovery_sources WHERE agent_execution_id=$1")
                .bind(&next).fetch_one(pool).await?;
            ensure!(local==e.agent);
            Ok(())
        },
    ).await
}

#[test]
fn scoped_failure_classes_do_not_export_request_or_sql_text() {
    use super::{submission_failure, OutputError};
    use crate::{repos::review_source_access::AccessError, review_storage::StorageError};
    for (error, expected) in [
        (anyhow::anyhow!("sensitive payload"), "unknown"),
        (
            anyhow::anyhow!("publication_outcome_unknown: sensitive"),
            "unknown",
        ),
        (anyhow::anyhow!("publication_outcome_unknown"), "uncertain"),
        (
            sqlx::Error::Protocol("sensitive statement".to_owned()).into(),
            "other",
        ),
        (sqlx::Error::RowNotFound.into(), "row_missing"),
        (StorageError::Unavailable.into(), "unavailable"),
        (AccessError::NotFound.into(), "access"),
        (OutputError::Scope.into(), "scope"),
        (OutputError::GenerationConflict.into(), "generation"),
    ] {
        assert_eq!(submission_failure(&error), expected);
    }
}
