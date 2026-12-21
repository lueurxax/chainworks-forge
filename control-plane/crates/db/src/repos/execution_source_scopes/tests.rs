use super::*;
use std::{collections::BTreeMap, sync::Arc};
use std::{path::PathBuf, time::Duration};

use crate::repos::workflow_outputs::{self as outputs, CommitOutputs};
use crate::writer::{register_shared_writer, DbWriter};
use anyhow::Result;
use domain::ids::{AgentExecutionId, IdeaId, RunId, StageExecutionId};
use serde_json::json;
use sqlx::PgPool;

struct Execution {
    run: RunId,
    stage: String,
    agent: String,
}

impl Execution {
    async fn seed(pool: &PgPool) -> Result<Self> {
        let run = RunId::new();
        let idea = IdeaId::new().to_string();
        let stage = StageExecutionId::new().to_string();
        sqlx::query("INSERT INTO ideas (id,title,body,created_at) VALUES ($1,'test','test','now')")
            .bind(&idea)
            .execute(pool)
            .await?;
        sqlx::query("INSERT INTO runs (id,idea_id,status,workflow_id,workflow_title,workspace_root,artifact_root,started_at,current_state)
                     VALUES ($1,$2,'running','wf','wf','unused','unused','now','review')")
            .bind(run.to_string()).bind(idea).execute(pool).await?;
        sqlx::query("INSERT INTO stage_executions (id,run_id,stage_id,label,status,started_at) VALUES ($1,$2,'review','review','running','now')")
            .bind(&stage).bind(run.to_string()).execute(pool).await?;
        let mut exec = Self {
            run,
            stage,
            agent: String::new(),
        };
        exec.agent = exec.new_agent(pool, "review", 0).await?;
        exec.freeze_mission(pool).await?;
        Ok(exec)
    }

    async fn freeze_mission(&self, p: &PgPool) -> Result<()> {
        let workflow =
            json!({"initial_state":"review","states":{"review":{"owner":"fred"}}}).to_string();
        let catalog = json!({"agents":[{"id":"fred"}]}).to_string();
        sqlx::query("UPDATE runs SET workflow_snapshot_json=$1,workflow_snapshot_hash=$2,catalog_snapshot_json=$3,catalog_snapshot_hash=$4 WHERE id=$5")
            .bind(&workflow).bind(crate::evidence_spool::sha256_hex(workflow.as_bytes()))
            .bind(&catalog).bind(crate::evidence_spool::sha256_hex(catalog.as_bytes()))
            .bind(self.run.to_string()).execute(p).await?;
        Ok(())
    }

    async fn new_agent(&self, pool: &PgPool, task: &str, generation: i64) -> Result<String> {
        let agent = AgentExecutionId::new().to_string();
        sqlx::query("INSERT INTO agent_executions (id,stage_execution_id,owner_id,agent_id,provider,status,started_at) VALUES ($1,$2,$3,'fred','test','running','now')")
            .bind(&agent).bind(&self.stage).bind(&self.stage).execute(pool).await?;
        let payload = json!({
            "task_name":task, "agent_id":"fred", "stage_execution_id": self.stage,
            "task_inputs": ["backlog"], "task_outputs": ["a", "b"],
            "declared_outputs": [{"output_name":"a","companion_output_name":"human"}],
            "workflow_output_generation":generation, "workflow_output_execution":agent,
            "workflow_data_plane":"forge_api_v1", "stage_id":"review","run_id":self.run,
            "p058_claimed":{"agent_execution_id":agent,"artifact_claim_key":{
                "run_id":self.run,"stage_execution_id":self.stage,"owner_kind":"stage_execution",
                "owner_id":self.stage,"agent_execution_id":agent,"source_work_item_id":agent
            }}
        });
        sqlx::query("INSERT INTO work_items (id,kind,payload_json,status,run_id,stage_id,created_at,scheduled_at,attempt_count) VALUES ($1,'invoke_agent',$2,'running',$3,'review','now','now',1)")
            .bind(&agent).bind(payload.to_string()).bind(self.run.to_string()).execute(pool).await?;
        sqlx::query("INSERT INTO artifact_source_generation_claims
            (run_id,owner_id,stage_execution_id,agent_execution_id,source_work_item_id,created_at,updated_at)
            VALUES ($1,$2,$2,$3,$3,'now','now')")
            .bind(self.run.to_string()).bind(&self.stage).bind(&agent).execute(pool).await?;
        Ok(agent)
    }

    async fn active(&self, pool: &PgPool) -> Result<ActiveWorkflowExecution> {
        ActiveWorkflowExecution::load(
            &mut *pool.acquire().await?,
            self.run,
            &self.stage,
            &self.agent,
            &self.agent,
            0,
        )
        .await
    }

    async fn prepare(&self, controller: &ScopeController) -> Result<ScopeRecord> {
        let runtime = layout(&controller.identity);
        {
            controller
                .plan_creation(
                    &runtime.scope_id,
                    runtime.lifetime_label,
                    &runtime.runtime_root,
                    &controller.identity,
                    &[1; 32],
                )
                .await?;
        }
        ScopeRecord::prepare(
            controller,
            controller
                .active_for_dispatch(self.run, &self.stage, &self.agent, &self.agent, 0)
                .await?,
            runtime,
        )
        .await
    }

    async fn observed(&self, pool: &PgPool) -> Result<ScopeRecord> {
        let controller = ScopeController::start(pool, identity(1200)).await?;
        let record = self.prepare(&controller).await?;
        record.record_observation(&observation(&record)?).await?;
        Ok(record)
    }

    fn request<'a>(
        &'a self,
        key: &'a str,
        expected: i64,
        data: &'a BTreeMap<String, String>,
    ) -> CommitOutputs<'a> {
        CommitOutputs {
            run_id: self.run,
            stage_execution_id: &self.stage,
            agent_execution_id: Some(&self.agent),
            expected_generation: expected,
            idempotency_key: key,
            inputs: &[],
            outputs: data,
        }
    }
}

fn values(data: &[(&str, &str)]) -> BTreeMap<String, String> {
    data.iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

async fn pool(url: &str) -> Result<PgPool> {
    crate::pg_fixture::registered(url).await
}

// These are diagnostic fields written to an owned database. No native handle
// exists in these tests and the helpers cannot construct one.
fn identity(pid: u32) -> ProcessIdentity {
    ProcessIdentity {
        pid,
        uid: 501,
        parent_pid: 1,
        process_group_id: pid,
        start_seconds: 100,
        start_micros: 500,
        executable: PathBuf::from("/test/fixture"),
    }
}

fn layout(controller: &ProcessIdentity) -> RuntimeLayout {
    let root = PathBuf::from(format!("/private/tmp/cws-{}", Uuid::new_v4().simple()));
    let mut inode = 10;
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
    RuntimeLayout {
        version: 1,
        scope_id: Uuid::new_v4().to_string(),
        lifetime_label: AgentExecutionId::new(),
        runtime_root: root,
        directories,
        controller: controller.clone(),
    }
}

fn observation(scope: &ScopeRecord) -> Result<ObservationReceipt> {
    let sha = "a".repeat(64);
    Ok(ObservationReceipt {
        identity: identity(1201),
        scope_id: scope.scope_id().into(),
        lifetime_label: scope.layout.lifetime_label,
        provider: scope.active().facts().provider.clone(),
        agent_execution_id: scope.active().facts().agent_execution_id.parse()?,
        cwd: scope.layout.runtime_root.join("state"),
        profile_sha256: sha.clone(),
        runtime_sha256: sha.clone(),
        args_sha256: sha.clone(),
        session_configuration_sha256: sha.clone(),
        environment_hmac_sha256: sha.clone(),
        prompt_blocks_sha256: sha.clone(),
        request_sha256: sha,
    })
}

#[tokio::test]
async fn cancelled_scope_revocation_never_readmits_a_live_handle() -> Result<()> {
    let p = pool("").await?;
    let execution = Execution::seed(&p).await?;
    let record = execution.observed(&p).await?;
    let permit = record.operation().await?;
    let mut revoke = Box::pin(record.revoke());
    tokio::select! {
        biased;
        result = &mut revoke => anyhow::bail!("revoked during an admitted operation: {result:?}"),
        _ = tokio::task::yield_now() => {}
    }
    drop(revoke);
    drop(permit);

    let state: String =
        sqlx::query_scalar("SELECT facts->>'state' FROM public.publication_guards WHERE store_id=current_setting('chainworks.store_id') AND relation='execution_source_scopes' AND identity=$1")
            .bind(record.scope_id())
            .fetch_one(&p)
            .await?;
    assert_eq!(
        state, "observed",
        "the revoke waiter should have stopped before persistence"
    );
    let permit = record.operation().await;
    assert!(
        permit.is_err(),
        "cancelled revocation readmitted a native operation"
    );
    let error = record
        .require_observed_tx(&mut *p.acquire().await?)
        .await
        .unwrap_err();
    assert!(
        matches!(error.downcast_ref(), Some(OutputError::Scope)),
        "{error:?}"
    );
    let submit = record
        .submit("after-close", &values(&[("a", "first")]), 1234)
        .await;
    assert!(submit.is_err(), "a closed scope published a result");
    let mut handed_off = false;
    let release =
        crate::repos::review_source_access::with_confined_source_handoff(&p, &record, &[], || {
            handed_off = true;
            Ok(())
        })
        .await;
    assert!(
        release.is_err() && !handed_off,
        "a closed scope released a source"
    );

    record.revoke().await?;
    record.revoke().await?;
    assert_projected_once(&p, &record).await
}

async fn assert_projected_once(p: &PgPool, record: &ScopeRecord) -> Result<()> {
    let count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM public.execution_source_custody s
         WHERE s.store_id=current_setting('chainworks.store_id') AND s.scope_id=$1
           AND s.prepared_at IS NOT NULL AND s.completed_at IS NULL
           AND NOT EXISTS(SELECT 1 FROM public.publication_guards g
            WHERE g.store_id=s.store_id AND g.relation='execution_source_scopes' AND g.identity=s.scope_id)",
    )
    .bind(record.scope_id())
    .fetch_one(p)
    .await?;
    assert_eq!(
        count, 1,
        "expected exactly one cleanup for the revoked scope"
    );
    Ok(())
}

#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn bound_scope_revocation_and_provider_ownership_respect_publication_order() -> Result<()> {
    use crate::{repos::work_items::host_interruption_owns_bound_attempt, session_store, writer};

    let pg = crate::pg_fixture::server().await?;
    let root = tempfile::tempdir()?;
    let file = format!("{}", root.path().join("scope.sqlite").display());
    let p = pool(&file).await?;
    let execution = Execution::seed(&p).await?;
    let agent = execution.agent.parse()?;
    crate::pg_fixture::require_owner(&p, pg.clone()).await?;
    let store = session_store::get(&p).expect("bound store");
    let controller = ScopeController::start(&p, identity(1200)).await?;
    let planned = layout(&controller.identity);
    let unused = layout(&controller.identity);
    let reference = execution.active(&p).await?;
    let mut occupied = Vec::new();
    for _ in 0..p.options().get_max_connections() {
        occupied.push(p.acquire().await?);
    }
    let reload = |generation| {
        ActiveWorkflowExecution::for_dispatch(
            &p,
            execution.run,
            &execution.stage,
            &execution.agent,
            &execution.agent,
            generation,
        )
    };
    let current = tokio::time::timeout(Duration::from_secs(3), reload(0)).await??;
    assert_eq!(current.facts(), reference.facts());
    assert_eq!(current.task_payload_json(), reference.task_payload_json());
    assert_eq!(
        current.workflow_snapshot_json(),
        reference.workflow_snapshot_json()
    );
    assert_eq!(
        current.catalog_snapshot_json(),
        reference.catalog_snapshot_json()
    );
    assert!(matches!(
        reload(1)
            .await
            .err()
            .expect("future generation rejected")
            .downcast_ref::<outputs::OutputError>(),
        Some(outputs::OutputError::GenerationConflict)
    ));
    let record = tokio::time::timeout(Duration::from_secs(5), async {
        for entry in [&planned, &unused, &planned] {
            controller
                .plan_creation(
                    &entry.scope_id,
                    entry.lifetime_label,
                    &entry.runtime_root,
                    &controller.identity,
                    &[1; 32],
                )
                .await?;
        }
        assert!(controller
            .plan_creation(
                &planned.scope_id,
                planned.lifetime_label,
                &planned.runtime_root,
                &controller.identity,
                &[2; 32]
            )
            .await
            .is_err());
        let record = ScopeRecord::prepare(&controller, current, planned).await?;
        assert!(record.require_observed().await.is_err());
        let receipt = observation(&record)?;
        record.record_observation(&receipt).await?;
        record.require_observed().await?;
        assert!(record.record_observation(&receipt).await.is_err());
        // Keep all local connections occupied. Corrupt only PostgreSQL
        // custody, leaving the trusted handle and compact row untouched.
        let saved = serde_json::to_string(&receipt)?;
        let changed = sqlx::query(
            "UPDATE public.execution_source_custody
             SET observation_json='{}' WHERE store_id=$1 AND scope_id=$2 AND observation_json=$3",
        )
        .bind(&store.id)
        .bind(record.scope_id())
        .bind(&saved)
        .execute(&pg)
        .await?;
        assert_eq!(changed.rows_affected(), 1);
        assert!(record.require_observed().await.is_err());
        sqlx::query(
            "UPDATE public.execution_source_custody SET observation_json=$3
             WHERE store_id=$1 AND scope_id=$2",
        )
        .bind(&store.id)
        .bind(record.scope_id())
        .bind(saved)
        .execute(&pg)
        .await?;
        record.require_observed().await?;
        assert!(controller.pending_creations().await?.is_empty());
        anyhow::Ok(record)
    })
    .await??;
    drop(occupied);
    session_store::flush_execution(&p).await?;

    // Pin an older snapshot. The handle must refuse it after durable revocation.
    let mut held = p.begin().await?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ")
        .execute(&mut *held)
        .await?;
    let before:i64=sqlx::query_scalar("SELECT COUNT(*) FROM public.publication_guards WHERE store_id=$1 AND relation='execution_source_scopes' AND identity=$2")
        .bind(&store.id).bind(record.scope_id()).fetch_one(&mut *held).await?;
    assert_eq!(before, 1);
    let probe = crate::pg_fixture::WriteProbe::install(
        &p,
        "publication_guards",
        "DELETE",
        "OLD.relation='execution_source_scopes'",
        "INSERT INTO @log@(entry) VALUES(OLD.identity||':'||(OLD.facts->>'controller_epoch'))",
    )
    .await?;
    tokio::time::timeout(Duration::from_secs(5), async {
        tokio::try_join!(record.revoke(), record.revoke())
    })
    .await??;
    record.revoke().await?;
    assert_eq!(
        probe.entries().await?,
        vec![format!("{}:{}", record.scope_id(), record.epoch)]
    );
    assert!(record.require_observed().await.is_err());
    let access = record.require_observed_tx(&mut held).await;
    assert!(
        access.is_err(),
        "a stale projection readmitted the revoked scope"
    );
    held.rollback().await?;
    probe.remove().await?;
    session_store::authority::native::visible(&p).await?;
    assert_projected_once(&p, &record).await?;

    let next = execution.observed(&p).await?;
    let mut connections = Vec::new();
    for _ in 0..p.options().get_max_connections() {
        connections.push(p.acquire().await?);
    }
    let owned = tokio::time::timeout(
        Duration::from_secs(5),
        host_interruption_owns_bound_attempt(&p, agent),
    )
    .await??;
    drop(connections);
    assert_eq!(owned, Some(false), "no host interruption yet");
    let mut tx = writer::begin_repository_transaction(
        &p,
        "scheduler.insert_host_interruption_affected_execution",
    )
    .await?;
    sqlx::query(
        "INSERT INTO host_interruption_epochs(id,kind,started_at,created_at)
                 VALUES('epoch','sleep','now','now')",
    )
    .execute(&mut **tx)
    .await?;
    sqlx::query(
        "INSERT INTO host_interruption_affected_executions
                 (epoch_id,agent_execution_id,run_id,stage_execution_id,action,created_at)
                 VALUES('epoch',$1,$2,$3,'retry','now')",
    )
    .bind(&execution.agent)
    .bind(execution.run.to_string())
    .bind(&execution.stage)
    .execute(&mut **tx)
    .await?;
    let mut read = Box::pin(host_interruption_owns_bound_attempt(&p, agent));
    let early = tokio::time::timeout(Duration::from_millis(100), &mut read).await;
    assert!(
        early.is_err(),
        "read bypassed an unfinished host interruption"
    );
    tx.commit().await?;
    let owned = tokio::time::timeout(Duration::from_secs(5), read).await??;
    assert_eq!(owned, Some(true), "read missed the committed host fence");

    store.pg.close().await;
    let missing = host_interruption_owns_bound_attempt(&p, agent).await;
    assert!(
        missing.is_err(),
        "host ownership fell back to the projection"
    );
    let revoke = next.revoke().await;
    assert!(
        revoke.is_err(),
        "local revoke acknowledged without its owner"
    );
    let access = next.operation().await;
    assert!(
        access.is_err(),
        "a failed durable revoke reopened the live handle"
    );
    let state: String =
        sqlx::query_scalar("SELECT facts->>'state' FROM public.publication_guards WHERE store_id=current_setting('chainworks.store_id') AND relation='execution_source_scopes' AND identity=$1")
            .bind(next.scope_id())
            .fetch_one(&p)
            .await?;
    assert_eq!(state, "observed", "unaccepted revoke was projected");
    if let Some(writer) = writer::shared_writer_for(&p).await {
        writer.shutdown().await;
    }
    p.close().await;
    let detached = pool(&file).await?;
    assert!(host_interruption_owns_bound_attempt(&detached, agent)
        .await?
        .ok_or_else(||anyhow::anyhow!("restored host fence"))?);
    let restored = crate::pg_fixture::server().await?;
    crate::pg_fixture::require_owner(&detached, restored.clone()).await?;
    let mut held = Vec::new();
    for _ in 0..detached.options().get_max_connections() {
        held.push(detached.acquire().await?);
    }
    assert!(ScopeController::requires_cleanup(&detached).await?);
    let new_owner = ScopeController::start(&detached, identity(1201)).await?;
    let pending = new_owner.pending_creations().await?;
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].scope_id, unused.scope_id);
    new_owner
        .finish_creation_cleanup(&pending[0], false)
        .await?;
    new_owner.finish_creation_cleanup(&pending[0], true).await?;
    let updated = new_owner.pending_creations().await?;
    assert_eq!(
        updated.len(),
        1,
        "stale cleanup must not acknowledge a later attempt"
    );
    assert!(updated[0].next_attempt_at > 0);
    new_owner.finish_creation_cleanup(&updated[0], true).await?;
    assert!(new_owner.pending_creations().await?.is_empty());
    let cleanup = new_owner.pending_cleanup().await?;
    assert_eq!(cleanup.len(), 2);
    for pending in &cleanup {
        assert!(pending.manifest_json.is_some());
        new_owner.finish_cleanup(pending, false).await?;
        new_owner.finish_cleanup(pending, true).await?;
    }
    let cleanup = new_owner.pending_cleanup().await?;
    assert_eq!(cleanup.len(), 2, "stale scope cleanup acknowledgement");
    for pending in &cleanup {
        assert!(pending.next_attempt_at > 0);
        new_owner.finish_cleanup(pending, true).await?;
    }
    assert!(new_owner.pending_cleanup().await?.is_empty());
    assert!(!ScopeController::requires_cleanup(&detached).await?);
    drop(held);
    session_store::authority::native::visible(&detached).await?;
    // After both acknowledgements there must be exactly one completed
    // cleanup for this scope, with no remaining authority to submit.
    let completed: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM public.execution_source_custody s
         WHERE s.store_id=current_setting('chainworks.store_id') AND s.scope_id=$1
           AND s.prepared_at IS NOT NULL AND s.completed_at IS NOT NULL AND s.attempts=2
           AND NOT EXISTS(SELECT 1 FROM public.publication_guards g
            WHERE g.store_id=s.store_id AND g.relation='execution_source_scopes' AND g.identity=s.scope_id)")
        .bind(next.scope_id()).fetch_one(&detached).await?;
    assert_eq!(completed, 1);
    if let Some(writer) = writer::shared_writer_for(&detached).await {
        writer.shutdown().await;
    }
    detached.close().await;
    let mut cleanup = restored.begin().await?;
    sqlx::query("DELETE FROM public.run_progress WHERE store_id=$1")
        .bind(&store.id)
        .execute(&mut *cleanup)
        .await?;
    sqlx::query("DELETE FROM public.session_stores WHERE store_id=$1")
        .bind(&store.id)
        .execute(&mut *cleanup)
        .await?;
    cleanup.commit().await?;
    restored.close().await;
    Ok(())
}

#[tokio::test]
async fn scoped_submit_fences_original_claim_before_first_insert() -> Result<()> {
    let p = pool("").await?;
    let e = Execution::seed(&p).await?;
    let record = e.observed(&p).await?;
    record.admit_sources(&[]).await?;
    // The running execution is rebound to a different source work item.
    sqlx::query("INSERT INTO work_items(id,kind,payload_json,status,run_id,stage_id,created_at,scheduled_at) SELECT 'replacement',kind,payload_json,status,run_id,stage_id,created_at,scheduled_at FROM work_items WHERE id=$1")
        .bind(&e.agent).execute(&p).await?;
    // A replacement is a different immutable key. Retire the old claim
    // and publish the new active owner together.
    let mut tx=crate::writer::begin_repository_transaction(&p, "work_items.claim_next").await?;
    let closed=sqlx::query("UPDATE artifact_source_generation_claims SET claim_state='closed',closed_at='now' WHERE agent_execution_id=$1 AND claim_state='active'")
        .bind(&e.agent).execute(&mut **tx).await?;
    assert_eq!(closed.rows_affected(),1);
    sqlx::query("INSERT INTO artifact_source_generation_claims
        (run_id,owner_id,stage_execution_id,agent_execution_id,source_work_item_id,created_at,updated_at)
        VALUES ($1,$2,$2,$3,'replacement','now','now')")
        .bind(e.run.to_string()).bind(&e.stage).bind(&e.agent).execute(&mut **tx).await?;
    tx.commit().await?;
    let data = values(&[("a", "first")]);
    let result = record.submit("k", &data, 1234).await;
    assert!(result.is_err(), "submission admitted a replacement claim");
    Ok(())
}

#[tokio::test]
async fn scoped_replay_requires_live_claim_operator_replay_survives() -> Result<()> {
    let p = pool("").await?;
    let e = Execution::seed(&p).await?;
    let data = values(&[("a", "first")]);
    let req = e.request("k", 0, &data);
    let record = e.observed(&p).await?;
    record.admit_sources(&[]).await?;
    record.submit("k", &data, 1234).await?;
    sqlx::query("UPDATE artifact_source_generation_claims SET claim_state='closed',closed_at='now' WHERE agent_execution_id=$1")
        .bind(&e.agent).execute(&p).await?;
    let replay = record.submit("k", &data, 1234).await;
    assert!(
        replay.is_err(),
        "runtime channel returned an operator receipt after claim closure"
    );
    outputs::submit(&p, &req).await?;
    Ok(())
}

#[tokio::test]
async fn dormant_observation_and_restart_preserve_closed_receipts() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let url = format!("{}", temp.path().join("scopes.db").display());
    let p = pool(&url).await?;
    let e = Execution::seed(&p).await?;
    let old = ScopeController::start(&p, identity(1200)).await?;
    let scope = e.prepare(&old).await?;
    let data = values(&[("human", "result")]);
    assert!(scope.submit("k", &data, 1001).await.is_err());
    let mut wrong = observation(&scope)?;
    wrong.scope_id = "other".into();
    assert!(scope.record_observation(&wrong).await.is_err());
    assert!(scope.submit("k", &data, 1001).await.is_err());
    scope.record_observation(&observation(&scope)?).await?;
    scope.admit_sources(&[]).await?;
    assert!(scope
        .submit("k", &values(&[("private", "no")]), 1001)
        .await
        .is_err());
    scope.submit("k", &data, 1002).await?;
    scope.submit("k", &data, 1003).await?;
    assert!(scope
        .submit("k", &values(&[("human", "different")]), 1003)
        .await
        .is_err());

    p.close().await;
    let new_pool = pool(&url).await?;
    let new = ScopeController::start(&new_pool, identity(1202)).await?;
    assert_ne!(old.epoch(), new.epoch());
    assert!(e.prepare(&old).await.is_err());
    assert!(scope.submit("k", &data, 1004).await.is_err());
    assert!(scope
        .record_observation(&observation(&scope)?)
        .await
        .is_err());
    assert!(scope.revoke().await.is_err(), "retired owner accepted a write");
    outputs::submit(&new_pool, &e.request("k", 0, &data)).await?;
    let arrival: i64 = sqlx::query_scalar(
        "SELECT received_at_ms FROM workflow_output_submissions WHERE run_id=$1",
    )
    .bind(e.run.to_string())
    .fetch_one(&new_pool)
    .await?;
    assert_eq!(arrival, 1002);
    let row: (String, String) = sqlx::query_as(
        "SELECT controller_epoch,runtime_root
        FROM public.execution_source_custody c WHERE store_id=current_setting('chainworks.store_id')
        AND scope_id=$1 AND prepared_at IS NOT NULL
        AND NOT EXISTS(SELECT 1 FROM public.publication_guards WHERE store_id=c.store_id
            AND relation='execution_source_scopes' AND identity=c.scope_id)",
    )
    .bind(scope.scope_id())
    .fetch_one(&new_pool)
    .await?;
    assert_eq!(
        row,
        (
            scope.epoch.to_string(),
            scope.layout.runtime_root.to_str().unwrap().into()
        )
    );
    Ok(())
}

#[tokio::test]
async fn verifies_exact_work_generation_and_frozen_facts() -> Result<()> {
    let p = pool("").await?;
    let e = Execution::seed(&p).await?;
    let mut conn = p.acquire().await?;
    for (run, stage, agent, item, generation) in [
        (
            RunId::new(),
            e.stage.as_str(),
            e.agent.as_str(),
            e.agent.as_str(),
            0,
        ),
        (e.run, "other", &e.agent, &e.agent, 0),
        (e.run, &e.stage, "other", &e.agent, 0),
        (e.run, &e.stage, &e.agent, "other", 0),
        (e.run, &e.stage, &e.agent, &e.agent, 1),
    ] {
        assert!(
            ActiveWorkflowExecution::load(&mut conn, run, stage, agent, item, generation)
                .await
                .is_err()
        );
    }
    drop(conn);
    let controller = ScopeController::start(&p, identity(1200)).await?;
    let scope = e.prepare(&controller).await?;
    sqlx::query("UPDATE work_items SET payload_json=(payload_json::jsonb||jsonb_build_object('task_outputs',json('[\"foreign\"]')))::text WHERE id=$1")
        .bind(&e.agent).execute(&p).await?;
    assert!(scope
        .record_observation(&observation(&scope)?)
        .await
        .is_err());
    sqlx::query("UPDATE runs SET workflow_snapshot_json='{\"scope\":\"changed\"}' WHERE id=$1")
        .bind(e.run.to_string())
        .execute(&p)
        .await?;
    assert!(e.active(&p).await.is_err());
    Ok(())
}

#[tokio::test]
async fn queued_submission_rechecks_scope_in_the_final_writer() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let url = format!("{}", temp.path().join("race.db").display());
    let p = pool(&url).await?;
    let e = Execution::seed(&p).await?;
    let scope = Arc::new(e.observed(&p).await?);
    scope.admit_sources(&[]).await?;
    let mut revoke = scope.storage.transaction().await?;
    sqlx::query("SELECT 1 FROM public.publication_guards WHERE store_id=$1
        AND relation='execution_source_scopes' AND identity=$2 AND facts->>'controller_epoch'=$3 FOR UPDATE")
        .bind(&revoke.id).bind(scope.scope_id()).bind(scope.epoch.to_string())
        .fetch_one(&mut *revoke.pg).await?;
    revoke.revoke(scope.scope_id(), scope.epoch);
    // Keep this process's handle open. The durable decision alone must
    // fence a submission already waiting to enter the publication transaction.
    let values = values(&[("a", "first")]);
    let pending = scope.submit("queued", &values, 1234);
    tokio::pin!(pending);
    assert!(
        tokio::time::timeout(Duration::from_millis(150), &mut pending)
            .await
            .is_err()
    );
    revoke.commit(None).await?;
    let error = tokio::time::timeout(Duration::from_secs(2), pending)
        .await?
        .unwrap_err();
    assert!(matches!(error.downcast_ref(), Some(OutputError::Scope)));
    let count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM workflow_output_submissions WHERE run_id=$1")
            .bind(e.run.to_string())
            .fetch_one(&p)
            .await?;
    assert_eq!(count, 0);
    Ok(())
}

#[tokio::test]
async fn execution_sources_pin_exact_version_and_close_on_declared_input_change() -> Result<()> {
    let p = pool("").await?;
    let e = Execution::seed(&p).await?;
    let data = values(&[("backlog", "basis")]);
    let first = CommitOutputs {
        agent_execution_id: None,
        ..e.request("inputs", 0, &data)
    };
    assert_eq!(outputs::commit(&p, &first).await?, 1);
    sqlx::query(
        "UPDATE work_items SET payload_json=(payload_json::jsonb||jsonb_build_object('workflow_output_generation',1,'task_inputs',json('[\"backlog\",\"idea\",\"missing_optional\"]')))::text WHERE id=$1",
    )
    .bind(&e.agent)
    .execute(&p)
    .await?;
    let active = ActiveWorkflowExecution::load(
        &mut *p.acquire().await?,
        e.run,
        &e.stage,
        &e.agent,
        &e.agent,
        1,
    )
    .await?;
    assert_eq!(active.facts().visible_inputs.len(), 1);
    let source = &active.facts().visible_inputs["backlog"];
    assert_eq!(source.run_id, e.run);
    assert_eq!(source.producing_generation, 1);
    assert_eq!(
        source.source_sha256,
        crate::evidence_spool::sha256_hex(b"basis")
    );
    assert_eq!(
        active.facts().task_inputs,
        ["backlog", "idea", "missing_optional"]
    );
    let controller = ScopeController::start(&p, identity(1200)).await?;
    let runtime = layout(&controller.identity);
    controller.plan_creation(&runtime.scope_id,runtime.lifetime_label,&runtime.runtime_root,
        &controller.identity,&[1;32]).await?;
    let scope = ScopeRecord::prepare(&controller, active, runtime).await?;
    scope.record_observation(&observation(&scope)?).await?;
    let source = scope.active().facts().visible_inputs["backlog"].clone();
    let roots = std::slice::from_ref(&source);
    let bogus = domain::review_context::SourceReference {
        source_sha256: "0".repeat(64),
        ..source.clone()
    };
    assert!(scope.prepare_input(&bogus, roots).await.is_err());
    scope.admit_sources(roots).await?;
    let input = scope.prepare_input(&source, roots).await?;
    assert!(input.catalog(1).await?.is_none());
    assert_eq!(input.contents().await?.content, "basis");
    assert_eq!(input.metadata().await?.content, "");
    let changed = values(&[("backlog", "new")]);
    let second = CommitOutputs {
        agent_execution_id: None,
        ..e.request("inputs-change", 1, &changed)
    };
    assert_eq!(outputs::commit(&p, &second).await?, 2);
    assert!(input.contents().await.is_err());
    assert!(matches!(
        scope
            .require_observed_tx(&mut *p.acquire().await?)
            .await
            .unwrap_err()
            .downcast_ref(),
        Some(OutputError::GenerationConflict)
    ));
    Ok(())
}

#[tokio::test]
async fn durable_cleanup_queue_is_epoch_fenced_retryable_and_idempotent() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let url = format!("{}", dir.path().join("restart.db").display());
    let first = pool(&url).await?;
    let old = ScopeController::start(&first, identity(1200)).await?;
    let execution = Execution::seed(&first).await?;
    let record = execution.prepare(&old).await?;
    record.revoke().await?;
    record.revoke().await?;
    assert!(old.pending_cleanup().await?.is_empty());
    first.close().await;
    let reopened = pool(&url).await?;
    let next = ScopeController::start(&reopened, identity(1201)).await?;
    let rows = next.pending_cleanup().await?;
    assert_eq!(rows.len(), 1);
    assert!(rows[0]
        .manifest_json
        .as_deref()
        .is_some_and(|s| s.contains(record.scope_id())));
    next.finish_cleanup(&rows[0], false).await?;
    next.finish_cleanup(&rows[0], true).await?; // old attempt cannot acknowledge the retry
    let retry = next.pending_cleanup().await?;
    assert_eq!(retry.len(), 1);
    assert!(retry[0].next_attempt_at > 0);
    let last = ScopeController::start(&reopened, identity(1202)).await?;
    next.finish_cleanup(&retry[0], true).await?; // stale epoch cannot acknowledge
    let due = last.pending_cleanup().await?;
    assert_eq!(due.len(), 1);
    last.finish_cleanup(&due[0], true).await?;
    record.revoke().await?;
    assert!(last.pending_cleanup().await?.is_empty());
    let (state,count):(String,i64)=sqlx::query_as("SELECT CASE WHEN completed_at IS NULL THEN 'pending' ELSE 'complete' END,attempts FROM public.execution_source_custody WHERE store_id=current_setting('chainworks.store_id') AND scope_id=$1")
        .bind(record.scope_id()).fetch_one(&reopened).await?;
    assert_eq!((state.as_str(), count), ("complete", 2));
    Ok(())
}

#[tokio::test]
async fn cancelled_prepare_after_commit_submission_releases_same_epoch_slot() -> Result<()> {
    let store = tempfile::tempdir()?;
    let pool = pool(&format!("{}", store.path().join("scope.db").display())).await?;
    let execution = Arc::new(Execution::seed(&pool).await?);
    let controller = Arc::new(ScopeController::start(&pool, identity(1337)).await?);
    let reached = Arc::new(tokio::sync::Notify::new());
    let prepare = tokio::spawn({
        let execution = execution.clone();
        let controller = controller.clone();
        let reached = reached.clone();
        crate::writer::PAUSE_PREPARE_ACK
            .scope(reached, async move { execution.prepare(&controller).await })
    });
    tokio::time::timeout(Duration::from_secs(3), reached.notified()).await?;
    let count = || {
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM public.publication_guards WHERE store_id=current_setting('chainworks.store_id') AND relation='execution_source_scopes' AND facts->>'state'='prepared'",
        )
        .fetch_one(&pool)
    };
    tokio::time::timeout(Duration::from_secs(2), async {
        while count().await.unwrap() != 1 {
            tokio::task::yield_now().await
        }
    })
    .await?;
    prepare.abort();
    assert!(matches!(prepare.await,Err(e) if e.is_cancelled()));
    // Retry immediately. It must join any in-progress cleanup of this execution.
    let retry =
        tokio::time::timeout(Duration::from_secs(3), execution.prepare(&controller)).await??;
    assert_eq!(count().await?, 1);
    assert_eq!(retry.epoch, controller.epoch());
    retry.revoke().await?;
    Ok(())
}

#[tokio::test]
async fn observed_scope_binds_grant_of_exact_attempt_through_final_handoff() -> Result<()> {
    let p = pool("").await?;
    let e = Execution::seed(&p).await?;
    let record = e.observed(&p).await?;
    record.admit_sources(&[]).await?;
    let other = StageExecutionId::new().to_string();
    sqlx::query("INSERT INTO stage_executions(id,run_id,stage_id,label,status,started_at) VALUES($1,$2,'review','review','completed','now')")
        .bind(&other).bind(e.run.to_string()).execute(&p).await?;
    for (attempt, expected) in [(&other, false), (&e.stage, true)] {
        let approval = domain::ids::ApprovalId::new().to_string();
        sqlx::query("INSERT INTO approvals(id,run_id,stage_id,decision,requested_at,decided_at) VALUES($1,$2,'review','granted','now','now')")
            .bind(&approval).bind(e.run.to_string()).execute(&p).await?;
        sqlx::query("INSERT INTO workflow_gate_approval_attempts(approval_id,stage_execution_id) VALUES($1,$2)")
            .bind(approval).bind(attempt).execute(&p).await?;
        assert_eq!(e.active(&p).await?.facts().approval_granted, expected);
        let mut handed_off = false;
        let result = crate::repos::review_source_access::with_confined_source_handoff(
            &p,
            &record,
            &[],
            || {
                handed_off = true;
                Ok(())
            },
        )
        .await;
        assert_eq!(result.is_err(), expected, "{result:?}");
        assert_eq!(handed_off, !expected);
    }
    Ok(())
}

#[tokio::test]
async fn creation_replay_and_transfer_preserve_exact_native_custody() -> Result<()> {
    let p = pool("").await?;
    let e = Execution::seed(&p).await?;
    let controller = ScopeController::start(&p, identity(1200)).await?;
    let mut native = layout(&controller.identity);
    let id = native.scope_id.clone();
    let label = native.lifetime_label;
    controller
        .plan_creation(
            &id,
            label,
            &native.runtime_root,
            &controller.identity,
            &[1; 32],
        )
        .await?;
    controller
        .plan_creation(
            &id,
            label,
            &native.runtime_root,
            &controller.identity,
            &[1; 32],
        )
        .await?;
    assert!(controller
        .plan_creation(
            &id,
            label,
            &native.runtime_root,
            &controller.identity,
            &[2; 32]
        )
        .await
        .is_err());
    let planned_root = native.runtime_root.clone();
    native.lifetime_label = AgentExecutionId::new();
    assert!(
        ScopeRecord::prepare(&controller, e.active(&p).await?, native)
            .await
            .is_err()
    );
    let mut matched = layout(&controller.identity);
    matched.scope_id = id.clone();
    matched.lifetime_label = label;
    assert!(
        ScopeRecord::prepare(&controller, e.active(&p).await?, matched)
            .await
            .is_err()
    );
    let mut matched = layout(&controller.identity);
    matched.scope_id = id;
    matched.lifetime_label = label;
    matched.runtime_root = planned_root;
    for (directory, path) in matched.directories.iter_mut().zip([
        matched.runtime_root.clone(),
        matched.runtime_root.join("state"),
        matched.runtime_root.join("control"),
        matched.runtime_root.join("seal"),
    ]) {
        directory.path = path;
    }
    ScopeRecord::prepare(&controller, e.active(&p).await?, matched).await?;
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM public.execution_source_custody WHERE store_id=current_setting('chainworks.store_id') AND custody_key IS NOT NULL AND prepared_at IS NULL")
            .fetch_one(&p)
            .await?,
        0
    );
    Ok(())
}

#[tokio::test]
async fn cancelled_staging_ack_reports_only_the_original_first_byte() -> Result<()> {
    let store = tempfile::tempdir()?;
    let p = pool(&format!("{}", store.path().join("stage.db").display())).await?;
    let e = Execution::seed(&p).await?;
    let record = Arc::new(e.observed(&p).await?);
    record.admit_sources(&[]).await?;
    let arrivals = Arc::new(std::sync::Mutex::new(Vec::new()));
    let submit = |first_byte| {
        let record = record.clone();
        let arrivals = arrivals.clone();
        async move {
            record
                .submit_with_agent_sources(
                    "owned",
                    &values(&[("a", "original")]),
                    first_byte,
                    &[],
                    move || {
                        arrivals.lock().unwrap().push(first_byte);
                    },
                )
                .await
        }
    };
    let sent = Arc::new(tokio::sync::Notify::new());
    let handler =
        tokio::spawn(crate::writer::PAUSE_SCOPED_SUBMIT_ACK.scope(sent.clone(), submit(1234)));
    tokio::time::timeout(Duration::from_secs(3), sent.notified()).await?;
    let read = || {
        sqlx::query_scalar::<_, i64>(
            "SELECT received_at_ms FROM workflow_output_submissions WHERE idempotency_key='owned'",
        )
        .fetch_optional(&p)
    };
    tokio::time::timeout(Duration::from_secs(2), async {
        while read().await.unwrap() != Some(1234) {
            tokio::task::yield_now().await
        }
    })
    .await?;
    handler.abort();
    assert!(matches!(handler.await,Err(e) if e.is_cancelled()));
    // Wait for the original transaction to finish before the replay.
    drop(record.storage.transaction().await?);
    let without_ack = arrivals.lock().unwrap().clone();
    submit(9876).await?;
    assert_eq!(read().await?, Some(1234));
    assert_eq!(
        (without_ack, arrivals.lock().unwrap().clone()),
        (vec![1234], vec![1234])
    );
    Ok(())
}

/// Reuse the non-launching process fixtures. Only the broker can construct a
/// real peer. This exercises its storage and P113 calls after cold restore.
pub(crate) async fn cold_broker_submission(
    execution: &crate::session_store::Execution,
    item: &str,
    req: &crate::repos::workflow_outputs::CommitOutputs<'_>,
) -> Result<()> {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let controller = execution.start_source_controller(identity(1200)).await?;
    let agent = req.agent_execution_id.unwrap();
    let load = |generation| {
        controller.active_for_dispatch(req.run_id, req.stage_execution_id, agent, item, generation)
    };
    assert!(load(req.expected_generation + 1).await.is_err());
    let active = load(req.expected_generation).await?;
    controller.preauthorize(&active, &[]).await?;
    let runtime = layout(&controller.identity);
    controller
        .plan_creation(
            &runtime.scope_id,
            runtime.lifetime_label,
            &runtime.runtime_root,
            &controller.identity,
            &[1; 32],
        )
        .await?;
    let scope = ScopeRecord::prepare(&controller, active, runtime).await?;
    assert!(scope.admit_sources(&[]).await.is_err());
    scope.record_observation(&observation(&scope)?).await?;
    scope.require_observed().await?;
    assert!(scope.with_handoff(&[], || Ok(())).await.is_err());
    scope.admit_sources(&[]).await?;
    assert!(scope.with_handoff(&[], || Ok(true)).await?);
    let arrivals = Arc::new(AtomicUsize::new(0));
    for _ in 0..2 {
        let copy = arrivals.clone();
        scope
            .submit_with_agent_sources(req.idempotency_key, req.outputs, 1000, &[], move || {
                copy.fetch_add(1, Ordering::SeqCst);
            })
            .await?;
    }
    assert_eq!(arrivals.load(Ordering::SeqCst), 1);
    let next = execution.start_source_controller(identity(1202)).await?;
    assert!(scope.require_observed().await.is_err());
    assert!(scope
        .with_handoff::<()>(&[], || panic!("stale epoch handed off"))
        .await
        .is_err());
    assert!(scope
        .submit_with_agent_sources(req.idempotency_key, req.outputs, 1001, &[], || panic!(
            "stale epoch replayed"
        ),)
        .await
        .is_err());
    scope.revoke().await?;
    assert!(scope.admit_sources(&[]).await.is_err());
    let jobs = next.pending_cleanup().await?;
    assert_eq!(jobs.len(), 1);
    next.finish_cleanup(&jobs[0], true).await?;
    assert!(next.pending_cleanup().await?.is_empty());
    Ok(())
}
