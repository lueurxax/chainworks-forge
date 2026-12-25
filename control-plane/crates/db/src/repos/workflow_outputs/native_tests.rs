use super::*;
use crate::{session_store, writer};
use domain::{
    agent::AgentOutputSettlement,
    ids::{AgentExecutionId, IdeaId, StageExecutionId},
    mediation::OwnerKind,
};
use sqlx::PgPool;
use std::{sync::Arc, time::Duration};

include!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/support/workflow_execution.rs"
));

async fn open(url: &str) -> Result<PgPool> {
    let db = crate::pg_fixture::registered(url).await?;
    Ok(db)
}

async fn close(db: &PgPool) {
    if let Some(writer) = writer::shared_writer_for(db).await {
        writer.shutdown().await;
    }
    db.close().await;
}

#[tokio::test]
#[ignore = "requires isolated PostgreSQL"]
async fn publish_complete_and_replay_while_all_local_connections_are_unavailable() -> Result<()> {
    publish_and_recover("a").await
}

#[tokio::test]
#[ignore = "requires isolated PostgreSQL"]
async fn postgres_history_has_one_live_body_and_a_verified_independent_archive() -> Result<()> {
    publish_and_recover("proposal_review_alpha").await
}

async fn publish_and_recover(name: &str) -> Result<()> {
    let dir = tempfile::tempdir()?;
    let url = format!(
        "{}",
        dir.path().join("control").display()
    );
    // Count only owner-pool checkouts on the preparing task. The body
    // producer runs on a separate pool and retains its own durable commit.
    tokio::task_local! { static CHECKOUTS: std::cell::Cell<usize>; }
    let pool = crate::pg_fixture::configured(&url, 8, |options| {
        options.min_connections(4).before_acquire(|_, _| Box::pin(async {
            let _ = CHECKOUTS.try_with(|count| count.set(count.get() + 1));
            Ok(true)
        }))
    }).await?;
    writer::register_shared_writer(&pool, Arc::new(writer::DbWriter::new(pool.clone()))).await?;
    let pg = crate::pg_fixture::server().await?;
    let remote = review_storage::is_review_output(name);
    if remote {
        crate::pg_fixture::require_postgres(&pool).await?;
    }
    let e = Execution::proof_producer(&pool).await?;
    // The full run reader needs an RFC3339 timestamp after cold restart.
    sqlx::query("UPDATE runs SET started_at='2026-12-16T04:30:00Z' WHERE id=$1")
        .bind(e.run.to_string()).execute(&pool).await?;
    sqlx::query("UPDATE agent_executions SET started_at='2026-12-16T04:30:01Z' WHERE id=$1")
        .bind(&e.agent).execute(&pool).await?;
    sqlx::query("UPDATE work_items SET attempt_count=1,created_at='2026-12-16T04:30:01Z',
        scheduled_at='2026-12-16T04:30:01Z',payload_json=(payload_json::jsonb||jsonb_build_object('run_id',run_id))::text
        WHERE id=$1").bind(&e.agent).execute(&pool).await?;
    if remote {
        sqlx::query("UPDATE work_items SET payload_json=(payload_json::jsonb||jsonb_build_object('task_outputs',json_build_array($1::text),'declared_outputs',json_build_array(json_build_object('output_name',$1::text))))::text WHERE id=$2")
            .bind(name).bind(&e.agent).execute(&pool).await?;
        review_storage::install_backend(&pool, pg.clone()).await?;
        let route = review_storage::route(&pool, e.run).await?;
        ensure!(route.backend == review_storage::POSTGRES_BACKEND && route.epoch == 1);
        ensure!(sqlx::query("UPDATE review_storage_routes SET backend='retired' WHERE run_id=$1")
            .bind(e.run.to_string()).execute(&pool).await.is_err());
        ensure!(
            sqlx::query("UPDATE review_storage_routes SET backend='sqlite_indexed_v1'")
                .execute(&pool)
                .await
                .is_err()
        );
    }
    let mut before = domain::agent::AgentExecutionRuntimeFacts::defaults_for(
        e.agent.parse()?, chrono::Utc::now());
    before.runtime_preflight_attempt_count = Some(2);
    before.runtime_preflight_provider_launched = Some(false);
    before.session_reuse_reason = Some("preflight".into());
    agent_execution_runtime_facts::upsert(&pool, &before).await?;
    sqlx::query("UPDATE agent_execution_runtime_facts SET would_select_tier_id='base',
        would_select_trigger_raw='budget',would_select_decision_json='{}' WHERE agent_execution_id=$1")
        .bind(&e.agent).execute(&pool).await?;
    crate::pg_fixture::require_owner(&pool, pg.clone()).await?;
    let owner = session_store::get(&pool).unwrap();
    let mut connections = Vec::new();
    for _ in 0..pool.options().get_max_connections() {
        connections.push(pool.acquire().await?);
    }
    let outputs = BTreeMap::from([(name.to_owned(), "immutable".to_owned())]);
    let req = CommitOutputs {
        run_id: e.run,
        stage_execution_id: &e.stage,
        agent_execution_id: Some(&e.agent),
        expected_generation: 0,
        idempotency_key: "native",
        outputs: &outputs,
        inputs: &[],
    };
    let now = Utc::now();
    let mut facts = AgentExecutionRuntimeFacts::defaults_for(e.agent.parse()?, now);
    facts.valid_required_outputs = true;
    facts.output_settlement = AgentOutputSettlement::ValidOutputsFromCompletedExecution;
    let settlement = || Settlement {
        claim: ArtifactSourceGenerationClaimKey {
            run_id: e.run,
            agent_execution_id: e.agent.parse().unwrap(),
            stage_execution_id: Some(e.stage.parse().unwrap()),
            owner_kind: OwnerKind::StageExecution,
            owner_id: e.stage.clone(),
            source_work_item_id: e.agent.clone(),
        },
        completed_at: now,
        facts: facts.clone(),
        diagnostics: None,
        receipt: remote.then(|| AgentExecutionRuntimeReceiptRecord {
            agent_execution_id: e.agent.parse().unwrap(),
            provider: "test".into(),
            transport_family: "acp".into(),
            status: "completed".into(),
            failure_phase: None,
            event_count: 1,
            last_event_kind: Some("completed".into()),
            last_event_at_ms: Some(now.timestamp_millis()),
            receipt_json: r#"{"type":"fixture"}"#.into(),
            created_at: now,
            updated_at: now,
        }),
        schemas: json!({(name):[name,"json"]}),
    };
    let result=tokio::time::timeout(Duration::from_secs(5),async{
        submit(&pool,&req).await.context("submit")?;
        // A visibility barrier only needs the PostgreSQL owner. Even
        // with every command connection borrowed, it must make progress.
        tokio::time::timeout(Duration::from_millis(50),
            session_store::authority::native::visible(&pool)).await??;
        ensure!(matches!(session_store::provider_result_guard(&pool, e.agent.parse()?).await?,
            Some(session_store::ProviderResultGuard::Running)));
        ensure!(!session_store::publication_review_context_v1(&pool, e.run).await?);
        let prepared = CHECKOUTS.scope(std::cell::Cell::new(0), async {
            let result = prepare(&pool, &req).await.context("prepare")?;
            let count = CHECKOUTS.with(std::cell::Cell::get);
            ensure!(count <= 2, "proof-free reservation and mark used {count} owner checkouts");
            Ok::<_, anyhow::Error>(result)
        }).await?;
        // A different run owns the event and queue allocator. This run
        // must stage its exact candidate without exposing any partial write.
        // Expire the lease during that wait and require the entire attempt
        // to roll back. Only ordinary re-preparation can renew the lease.
        let id = &prepared.candidate.as_ref().unwrap().candidate_id;
        let expires = Utc::now().timestamp_millis() + 700;
        sqlx::query("UPDATE public.publication_candidates SET lease_until_ms=$3
            WHERE store_id=$1 AND candidate_id=$2 AND state='prepared' RETURNING candidate_id")
            .bind(&owner.id).bind(id).bind(expires).fetch_one(&pg).await?;
        let mut barrier = pg.begin().await?;
        let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid(),
            pg_advisory_xact_lock(hashtextextended($1,2))")
            .bind(&owner.id).fetch_one(&mut *barrier).await?;
        let check_private = || async {
            let private: bool = sqlx::query_scalar("SELECT
                NOT EXISTS(SELECT 1 FROM public.workflow_output_generations WHERE store_id=$1)
                AND NOT EXISTS(SELECT 1 FROM public.publication_settlements WHERE store_id=$1)
                AND NOT EXISTS(SELECT 1 FROM public.publication_acceptances WHERE store_id=$1)
                AND NOT EXISTS(SELECT 1 FROM public.work_item_completions WHERE store_id=$1)
                AND NOT EXISTS(SELECT 1 FROM public.work_items WHERE store_id=$1 AND id='advance-after-invoke:'||$2)
                AND EXISTS(SELECT 1 FROM public.work_items WHERE store_id=$1 AND id=$2 AND status='running')
                AND EXISTS(SELECT 1 FROM public.publication_candidates WHERE store_id=$1 AND candidate_id=$3 AND state='prepared')")
                .bind(&owner.id).bind(&e.agent).bind(id).fetch_one(&pg).await?;
            ensure!(private, "partial native acceptance escaped");
            Ok::<_, anyhow::Error>(())
        };
        let observe = async {
            loop {
                let blocked: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1
                    FROM pg_stat_activity WHERE $1=ANY(pg_blocking_pids(pid)))")
                    .bind(pid).fetch_one(&pg).await?;
                if blocked { break; }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            check_private().await?;
            let locked = sqlx::query("SELECT candidate_id FROM public.publication_candidates
                WHERE store_id=$1 AND candidate_id=$2 FOR UPDATE NOWAIT")
                .bind(&owner.id).bind(id).fetch_one(&pg).await;
            ensure!(matches!(locked, Err(sqlx::Error::Database(ref d)) if d.code().as_deref()==Some("55P03")),
                "global allocation serialized private publication work");
            while Utc::now().timestamp_millis() <= expires {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            barrier.rollback().await?;
            Ok::<_, anyhow::Error>(())
        };
        let (_, expired) = tokio::try_join!(
            observe,
            async { Ok::<_, anyhow::Error>(accept(&pool,&prepared,settlement()).await) },
        )?;
        let failure = expired.err().context("expired native publication escaped")?;
        ensure!(matches!(failure.downcast_ref::<StorageError>(), Some(StorageError::CandidateExpired)),
            "wrong expiration failure: {failure:#}");
        check_private().await?;
        let prepared = prepare(&pool,&req).await.context("renew after expired lease")?;
        ensure!(id == &prepared.candidate.as_ref().unwrap().candidate_id);
        let (one,two)=tokio::join!(accept(&pool,&prepared,settlement()),accept(&pool,&prepared,settlement()));
        ensure!(matches!(one.context("accept")?,Outcome::Accepted) && matches!(two.context("replay")?,Outcome::Accepted));
        let count:i64=sqlx::query_scalar("SELECT COUNT(*) FROM public.workflow_output_generations g
            JOIN public.publication_acceptances a USING(store_id,run_id,generation)
            JOIN public.publication_settlements z USING(store_id,run_id,agent_execution_id,generation)
            JOIN public.work_item_completions c USING(store_id,run_id,agent_execution_id)
            JOIN public.work_items w ON w.store_id=c.store_id AND w.id='advance-after-invoke:'||c.work_item_id
            WHERE g.store_id=$1 AND g.xmin=a.xmin AND g.xmin=z.xmin AND g.xmin=c.xmin AND g.xmin=w.xmin AND w.status='pending'")
            .bind(&owner.id).fetch_one(&pg).await?;
        ensure!(count==1,"missing atomic acceptance");
        if remote {
            let agent = e.agent.parse()?;
            let identity = agent_execution_runtime_receipts::original_identity(agent);
            let aligned: bool=sqlx::query_scalar(
                "SELECT p.xmin=s.xmin AND p.facts->>'agent_execution_id'=s.agent_execution_id
                    AND p.facts->>'runtime_receipt_id'=s.agent_execution_id||':original:0'
                    AND NOT (p.facts ? 'receipt_json') AND s.terminal->'receipt'->>'receipt_json'=$4
                 FROM public.publication_settlements s JOIN public.publication_guards p USING(store_id)
                 WHERE s.store_id=$1 AND s.agent_execution_id=$2
                   AND p.relation='control_agent_execution_runtime_receipts' AND p.identity=$3")
                .bind(&owner.id).bind(&e.agent).bind(&identity)
                .bind(settlement().receipt.unwrap().receipt_json).fetch_one(&pg).await?;
            ensure!(aligned,"missing original runtime receipt guard");
            let mut other = settlement();
            other.receipt.as_mut().unwrap().agent_execution_id=AgentExecutionId::new();
            ensure!(accept(&pool,&prepared,other).await.is_err(),"foreign agent receipt replayed");
            let change = "UPDATE public.publication_guards SET facts=jsonb_set(facts,
                '{runtime_receipt_id}',to_jsonb($3::text)) WHERE store_id=$1
                AND relation='control_agent_execution_runtime_receipts' AND identity=$2";
            sqlx::query(change).bind(&owner.id).bind(&identity).bind("wrong").execute(&pg).await?;
            ensure!(accept(&pool,&prepared,settlement()).await.is_err(),"changed prompt receipt replayed");
            sqlx::query(change).bind(&owner.id).bind(&identity)
                .bind(agent_execution_runtime_receipts::default_runtime_receipt_id(agent,"original",0))
                .execute(&pg).await?;
        }
        let mut substituted = settlement();
        substituted.claim.source_work_item_id.push_str("-other");
        ensure!(accept(&pool, &prepared, substituted).await.is_err(),
                "replay accepted a different source work item");
        let next = format!("advance-after-invoke:{}", e.agent);
        let payload: String = sqlx::query_scalar(
            "SELECT payload_json FROM public.work_items WHERE store_id=$1 AND id=$2")
            .bind(&owner.id).bind(&next).fetch_one(&pg).await?;
        sqlx::query("UPDATE public.work_items SET payload_json='{}' WHERE store_id=$1 AND id=$2")
            .bind(&owner.id).bind(&next).execute(&pg).await?;
        let altered = accept(&pool, &prepared, settlement()).await;
        sqlx::query("UPDATE public.work_items SET payload_json=$3 WHERE store_id=$1 AND id=$2")
            .bind(&owner.id).bind(&next).bind(payload).execute(&pg).await?;
        ensure!(altered.is_err(), "replay accepted a substituted continuation");
        let runtime: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM public.publication_guards g
             JOIN public.publication_settlements s ON s.store_id=g.store_id AND s.xmin=g.xmin
              AND s.agent_execution_id=g.identity
             WHERE g.store_id=$1 AND g.relation='control_agent_execution_runtime_facts'
               AND g.identity=$2 AND g.facts->>'valid_required_outputs'='1'
               AND g.facts->>'runtime_preflight_provider_launched'='0'
               AND g.facts->>'runtime_preflight_attempt_count'='2'
               AND g.facts->>'would_select_tier_id'='base'
               AND g.facts->>'would_select_trigger_raw'='budget'
               AND g.facts->>'would_select_decision_json'='{}'
               AND g.facts->>'session_reuse_reason'='preflight')")
            .bind(&owner.id).bind(&e.agent).fetch_one(&pg).await?;
        ensure!(runtime,"terminal facts not settled with the publication");
        let artifact_id: String = sqlx::query_scalar(
            "SELECT g.identity FROM public.publication_guards g
             JOIN public.publication_settlements s ON s.store_id=g.store_id AND s.xmin=g.xmin
             JOIN public.workflow_output_versions v USING (run_id, generation)
             WHERE g.store_id=$1 AND s.run_id=$2 AND v.store_id=g.store_id AND v.name=$3
               AND g.relation='control_artifacts' AND g.identity=s.terminal->'publication'->'artifact_ids'->>v.name
               AND g.facts=JSONB_BUILD_OBJECT('id',g.identity,'run_id',s.run_id,'name',v.name,'checksum_sha256',v.sha256)")
            .bind(&owner.id).bind(e.run.to_string()).bind(name).fetch_one(&pg).await?;
        tokio::time::timeout(Duration::from_secs(2),async{
            use crate::repos::agent_executions as agents;
            let id=e.agent.parse()?;
            let active=agents::find_by_id(&pool,id).await?.context("missing execution")?;
            ensure!(active.completed_at==Some(now) && active.status==domain::agent::AgentStatus::Completed);
            ensure!(agents::list_running_by_run(&pool,e.run).await?.is_empty());
            let snapshot=agents::stage_activity(&pool,e.run,e.stage.parse()?).await?.context("missing stage snapshot")?;
            ensure!(snapshot.executions.len()==1 && snapshot.executions[0].id==id
                && snapshot.facts.len()==1 && snapshot.facts[0].agent_execution_id==id
                && snapshot.invokes.len()==1 && snapshot.invokes[0].id==e.agent
                && snapshot.invokes[0].status==crate::work_item::WorkItemStatus::Completed);
            let stage_rows=agents::find_by_stage(&pool,e.stage.parse()?).await?;
            let run_rows=agents::list_by_run(&pool,e.run).await?;
            ensure!(stage_rows.len()==1 && run_rows.len()==1 && stage_rows[0].id==id && run_rows[0].id==id);
            let fact=agent_execution_runtime_facts::find_by_execution_id(&pool,id).await?.context("lost facts")?;
            let facts=agent_execution_runtime_facts::list_by_run(&pool,e.run).await?;
            ensure!(fact.valid_required_outputs && fact.runtime_preflight_attempt_count==Some(2)
                && facts.len()==1 && serde_json::to_value(&facts[0])?==serde_json::to_value(&fact)?);
            anyhow::Ok(())
        }).await.context("agent settlement waited for the local projection")??;
        let indexed = tokio::time::timeout(std::time::Duration::from_secs(2),
            crate::repos::projections::list_artifacts_projection(&pool,&e.run.to_string()))
            .await.context("artifact metadata waited for SQLite")??;
        ensure!(indexed.iter().any(|a| a.id==artifact_id && a.name==name
            && a.file_path==format!("chainworks://runs/{}/workflow-outputs/1/{name}",e.run)),
            "publication metadata unavailable before local projection");
        ensure!(read_at(&pool,e.run,name,1).await?.context("missing version")?.content=="immutable");
        let capacity = domain::provider::InvokeAgentCapacityConfig::default();
        let complete = |expected| crate::repos::work_items::complete_attempt_with_capacity(
            &pool, &e.agent, Some(expected), &capacity);
        let wrong = complete(AgentExecutionId::new()).await?;
        ensure!(wrong.notification.is_none());
        let agent = e.agent.parse()?;
        let (first, replay) = tokio::try_join!(complete(agent), complete(agent))?;
        ensure!(first.notification.is_none() && replay.notification.is_none());
        let report = crate::repos::scheduler::latest_health_snapshot(&pool)
            .await?.context("missing native scheduler snapshot")?;
        ensure!(report.active_agent_executions == 0);
        Ok::<_,anyhow::Error>((artifact_id,report.id))
    }).await;
    drop(connections);
    let (artifact_id, report_id) = result.context("publication waited for a borrowed command connection")??;
    close(&pool).await;
    let restarted = open(&url).await?;
    if remote {
        crate::pg_fixture::require_postgres(&restarted).await?;
        review_storage::install_backend(&restarted, pg.clone()).await?;
    }
    crate::pg_fixture::require_owner(&restarted, pg.clone()).await?;
    if remote {
        let agent = e.agent.parse()?;
        let expected = settlement().receipt.unwrap();
        assert_eq!(
            agent_execution_runtime_receipts::find_by_execution_id(&restarted, agent).await?.as_ref(),
            Some(&expected),
        );
        let history = agent_execution_runtime_receipts::list_by_execution_id(&restarted, agent).await?;
        assert_eq!(history.len(), 1);
        assert_eq!(history[0].runtime_receipt, expected);
        let rows = agent_execution_runtime_receipts::list_by_run(&restarted, e.run).await?;
        assert_eq!(rows, vec![expected]);
    }
    crate::repos::work_items::complete(&restarted, &e.agent).await?;
    ensure!(
        crate::repos::scheduler::latest_health_snapshot(&restarted)
            .await?.context("lost scheduler snapshot")?.id == report_id,
        "completion replay refreshed a settled attempt"
    );
    let projected: Vec<String> =
        sqlx::query_scalar("SELECT id FROM artifacts WHERE run_id=$1 AND name=$2")
            .bind(e.run.to_string())
            .bind(name)
            .fetch_all(&restarted)
            .await?;
    ensure!(
        projected == [artifact_id.clone()],
        "artifact identity changed on restart"
    );
    ensure!(
        read_at(&restarted, e.run, name, 1)
            .await?
            .context("lost version")?
            .content
            == "immutable"
    );
    let completed:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM work_items w JOIN public.work_item_completions r
       ON r.store_id=current_setting('chainworks.store_id') AND r.work_item_id=w.id AND r.attempt_count=w.attempt_count WHERE w.id=$1 AND w.status='completed')")
       .bind(&e.agent).fetch_one(&restarted).await?;
    ensure!(completed);
    if remote {
        use review_storage::{backend, recovery};
        let scope = format!("workflow-output:{}/{name}", e.run);
        let scope_hash = sha256_hex(scope.as_bytes());
        let hash = sha256_hex(b"immutable");
        let objects=session_store::connection::objects(&restarted)?;
        let body=objects.join("review-bodies").join(&scope_hash).join(&hash);
        let object=objects.join(&hash);
        ensure!(
            !body.try_exists()? && !object.try_exists()?,
            "duplicated live body"
        );
        let draft: (bool, bool) = sqlx::query_as(
            "SELECT body IS NULL,candidate_id IS NOT NULL FROM public.publication_drafts
             WHERE store_id=$1 AND run_id=$2 AND agent_execution_id=$3 AND name=$4",
        )
        .bind(&owner.id)
        .bind(e.run.to_string())
        .bind(&e.agent)
        .bind(name)
        .fetch_one(&pg)
        .await?;
        ensure!(draft == (true, true));
        ensure!(
            read_submission(&restarted, e.run, &e.stage, &e.agent)
                .await?
                .context("lost private response")?
                .outputs
                == outputs
        );
        let backup_pool = pg.clone();
        backend::register_native_backup_loader(
            &restarted,
            Arc::new(move || {
                let pool = backup_pool.clone();
                Box::pin(async move { Ok(backend::BackupSession { pool, native: true }) })
            }),
        )
        .await?;
        session_store::flush_execution(&restarted).await?;
        session_store::Execution::verify_startup(&restarted).await?;
        let detached = dir.path().canonicalize()?.join("detached");
        tokio::fs::create_dir(&detached).await?;
        let identity = recovery::cold::Owner::new(&owner.id, &owner.digest)?;
        let snapshot = recovery::cold::capture(
            &backend::BackupSession {pool: pg.clone(), native: false},
            &identity, &objects, &detached,
        ).await.context("detached capture of live publication")?;
        let seal = sha256_hex(&snapshot);
        let backup = dir.path().join("snapshot");
        let window = recovery::begin_backup(&restarted, &backup).await?;
        let receipt = recovery::complete_backup(&restarted, &window).await?;
        let drifted = recovery::begin_backup(&restarted, &dir.path().join("drifted")).await?;
        sqlx::query("UPDATE public.session_stores SET applied_seq=applied_seq+1 WHERE store_id=$1")
            .bind(&owner.id)
            .execute(&pg)
            .await?;
        let error = recovery::complete_backup(&restarted, &drifted)
            .await
            .unwrap_err();
        sqlx::query("UPDATE public.session_stores SET applied_seq=applied_seq-1 WHERE store_id=$1")
            .bind(&owner.id)
            .execute(&pg)
            .await?;
        ensure!(
            error.to_string() == "session_backup_frontier_mismatch",
            "unexpected drift failure: {error:#}"
        );
        let retained: String = sqlx::query_scalar(
            "SELECT manifest_hash FROM review_storage_last_verified_backup WHERE singleton=1",
        )
        .fetch_one(&restarted)
        .await?;
        ensure!(
            retained == receipt.manifest_hash,
            "failed backup replaced last verified snapshot"
        );
        let manifest:Value=serde_json::from_slice(&tokio::fs::read(backup.join("manifest.json")).await?)?;
        let point=recovery::cold::RecoveryPoint{
            owner:owner.id.parse()?,
            seal:serde_json::from_value(manifest["seal"].clone())?,
            current:serde_json::from_value(manifest["witness"].clone())?,
        };
        let archive_root=backup.join("execution");
        let component=archive_root.join(point.seal.sha256());
        let original=tokio::fs::read(&component).await?;
        ensure!(sha256_hex(&original)==point.seal.sha256());
        ensure!(!body.try_exists()?);
        let acknowledged = recovery::cold::continuous::checkpoint(&restarted).await?;
        sqlx::query(
            "DELETE FROM public.review_storage_outputs WHERE candidate_id IN
           (SELECT candidate_id FROM public.review_storage_candidates WHERE run_id=$1)",
        )
        .bind(e.run.to_string())
        .execute(&pg)
        .await?;
        // A partial candidate must block startup even with a verified archive.
        let partial = session_store::Execution::verify_startup(&restarted).await.unwrap_err();
        ensure!(partial.to_string() == "publication_draft_bytes_missing");
        sqlx::query("DELETE FROM public.review_storage_candidates WHERE run_id=$1")
            .bind(e.run.to_string())
            .execute(&pg)
            .await?;
        // A complete loss can reach operator repair only with the same sealed
        // acceptance. No backup can be taken from this damaged database.
        session_store::Execution::verify_startup(&restarted).await?;
        ensure!(session_store::backup::fixture::capture(&pg, &owner.id).await.is_err());
        ensure!(
            read_at(&restarted, e.run, name, 1).await.is_err(),
            "served a missing body"
        );
        ensure!(
            read_submission(&restarted, e.run, &e.stage, &e.agent)
                .await
                .is_err()
        );
        let removed = sqlx::query(
            "DELETE FROM public.execution_archive_heads WHERE store_id=$1 AND current_point=$2
             AND pending_point IS NULL",
        )
        .bind(&owner.id)
        .bind(sqlx::types::Json(acknowledged))
        .execute(&pg)
        .await?;
        ensure!(removed.rows_affected() == 1);
        let unsealed = session_store::Execution::verify_startup(&restarted).await.unwrap_err();
        ensure!(unsealed.to_string() == "publication_draft_bytes_missing");
        close(&restarted).await;
        clear_namespace(&pg, &owner.id).await?;
        // There is no open local pool or destination copy at this point.
        recovery::cold::restore(
            &pg, &identity, &seal, &snapshot, &detached, &detached.join("objects"),
        ).await.context("detached restore of live publication")?;
        let restored: (Vec<u8>, String, String) = sqlx::query_as(
            "SELECT o.body,c.agent_execution_id,w.id FROM public.publication_settlements s
             JOIN public.work_item_completions c USING(store_id,run_id,agent_execution_id)
             JOIN public.publication_locations l USING(store_id,run_id,generation)
             JOIN public.review_storage_outputs o USING(candidate_id,name)
             JOIN public.work_items w ON w.store_id=s.store_id AND w.id='advance-after-invoke:'||c.work_item_id
             WHERE s.store_id=$1 AND s.run_id=$2 AND l.name=$3")
            .bind(&owner.id).bind(e.run.to_string()).bind(name).fetch_one(&pg).await?;
        assert_eq!(restored, (b"immutable".to_vec(), e.agent.clone(), format!("advance-after-invoke:{}",e.agent)));
        {
            use crate::repos::review_source_access::{AccessError, PolicyRule, Recipient, SourceProvenance};
            use crate::session_store::Execution;
            let objects = detached.join("objects");
            let pg = sqlx::postgres::PgPoolOptions::new().connect_with(
                (*pg.connect_options()).clone().options([("chainworks.store_id", identity.id())])
            ).await?;
            let resumed = Execution::open(pg.clone(), &identity, &objects).await?;
            let artifacts = resumed.artifacts(e.run).await?;
            ensure!(artifacts.len()==1 && artifacts[0].id==artifact_id &&
                    artifacts[0].file_path==format!("chainworks://runs/{}/workflow-outputs/1/{name}",e.run));
            ensure!(resumed.reports(e.run).await?.is_empty());
            let run = resumed.run(e.run).await?.context("missing resumed run")?;
            assert_eq!(run.id, e.run);
            assert!(resumed.work_for_run(e.run).await?.iter()
                .any(|w| w.id == format!("advance-after-invoke:{}", e.agent)));
            let recipient = Recipient::Principal { run_id: e.run, principal_id: "reader".into() };
            let sources = [SourceProvenance::IdeaSeed { run_id: e.run, idea_id: run.idea_id }];
            let prior = resumed.release_principal(&recipient, &sources, None).await?;
            let denial = [PolicyRule { recipient: recipient.clone(), source_name: "input.idea".into(), allowed: false }];
            let next = resumed.configure(e.run, prior.policy_version, &denial).await?;
            assert_eq!(next, prior.policy_version + 1);
            assert_eq!(resumed.configure(e.run, prior.policy_version, &denial).await?, next);
            let conflict = resumed.configure(e.run, prior.policy_version, &[]).await.unwrap_err();
            assert!(matches!(conflict.downcast_ref::<AccessError>(), Some(AccessError::PolicyConflict)));
            drop(resumed);
            let reopened = Execution::open(pg.clone(), &identity, &objects).await?;
            let denied = reopened.release_principal(&recipient, &sources, Some(&prior)).await.unwrap_err();
            assert!(matches!(denied.downcast_ref::<AccessError>(), Some(AccessError::NotFound)));
            assert_eq!(sqlx::query_scalar::<_, i64>("SELECT count(*) FROM public.principal_release_admissions
                WHERE store_id=$1 AND principal_id='reader'").bind(&owner.id).fetch_one(&pg).await?,1);
            assert!(recovery::cold::restore(&pg,&identity,&seal,&snapshot,&detached,&objects).await.is_err());
            assert!(reopened.release_principal(&recipient, &sources, None).await.is_err());
            use crate::{repos::work_items::AdvanceAttemptFinish, session_store::AdvanceBatch,
                writer::owner::AdvanceClaims};
            let claims = AdvanceClaims::default();
            let AdvanceBatch::Claimed(mut batch) = reopened.claim_advances(&claims, || false).await? else {
                anyhow::bail!("restored continuation not claimed");
            };
            assert_eq!(batch.len(), 1);
            let (work, claim, root) = batch.pop().unwrap().into_parts();
            assert_eq!(work.id, format!("advance-after-invoke:{}", e.agent));
            assert_eq!(work.attempt_count, 1);
            assert_eq!(reopened.recover_abandoned(&work.id).await?, 0);
            assert!(!reopened.finish_advance(&work, AdvanceAttemptFinish::Completed).await?);
            drop(root);
            claim.owner.scope(async {
                assert!(reopened.finish_advance(&work, AdvanceAttemptFinish::Completed).await?);
                assert!(!reopened.finish_advance(&work, AdvanceAttemptFinish::Completed).await?);
                Ok::<_,anyhow::Error>(())
            }).await?;
            claims.remove(claim.owner.key());
            let after = Execution::open(pg.clone(), &identity, &objects).await?;
            assert!(matches!(after.claim_advances(&claims, || false).await?, AdvanceBatch::Empty));
            assert_eq!(sqlx::query_scalar::<_,i64>(
                "SELECT COUNT(*) FROM public.work_item_completions WHERE store_id=$1 AND work_item_id=$2")
                .bind(&owner.id).bind(&work.id).fetch_one(&pg).await?, 1);
            let damaged=sqlx::query("UPDATE public.publication_guards SET facts=jsonb_set(facts,
                '{file_path}',to_jsonb('chainworks://unrelated'::text))
                WHERE store_id=$1 AND relation='control_artifact_metadata' AND identity=$2")
                .bind(&owner.id).bind(&artifact_id).execute(&pg).await?;
            ensure!(damaged.rows_affected()==1);
            assert!(Execution::open(pg.clone(), &identity, &objects).await.is_err(),
                "cold startup accepted a redirected versioned artifact");
        }
        clear_namespace(&pg, &owner.id).await?;
        sqlx::query("DELETE FROM public.review_storage_outputs WHERE candidate_id IN
            (SELECT candidate_id FROM public.review_storage_candidates WHERE run_id=$1)")
            .bind(e.run.to_string()).execute(&pg).await?;
        sqlx::query("DELETE FROM public.review_storage_candidates WHERE run_id=$1")
            .bind(e.run.to_string()).execute(&pg).await?;
        let invalid=dir.path().join("invalid");
        let stream=recovery::cold::Archive::new(&archive_root,&identity)?;
        let mut wrong=manifest.clone();
        wrong["witness"]["execution_sha256"]=json!("0".repeat(64));
        let bad=serde_json::from_value(wrong["witness"].clone())?;
        ensure!(stream.recover(&pg,&invalid,&point.seal,&bad).await.is_err());
        tokio::fs::write(&component,&original[..original.len()-1]).await?;
        ensure!(stream.recover(&pg,&invalid,&point.seal,&point.current).await.is_err());
        let active:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM public.session_stores WHERE store_id=$1)")
            .bind(&owner.id).fetch_one(&pg).await?;
        ensure!(!active,"invalid backup installed an owner");
        tokio::fs::write(&component,&original).await?;
        crate::pg_fixture::with_recovered(&archive_root,&point,async |cold| {
            ensure!(session_store::get(cold).is_some_and(|s|s.id==owner.id));
        ensure!(
            read_submission(&cold, e.run, &e.stage, &e.agent)
                .await?
                .context("missing cold draft")?
                .outputs
                == outputs
        );
        ensure!(
            read_at(&cold, e.run, name, 1)
                .await?
                .context("missing cold version")?
                .content
                == "immutable"
        );
            Ok(())
        }).await?;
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
    }
    if !restarted.is_closed() {
        close(&restarted).await;
    }
    clear_namespace(&pg, &owner.id).await
}

async fn clear_namespace(pg: &PgPool, id: &str) -> Result<()> {
    for table in ["run_progress", "work_item_completions", "session_stores"] {
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "DELETE FROM public.{table} WHERE store_id=$1"
        )))
        .bind(id)
        .execute(pg)
        .await?;
    }
    Ok(())
}
