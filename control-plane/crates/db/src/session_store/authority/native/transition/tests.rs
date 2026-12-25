use super::*;
use crate::{
    repos::{
        runs,
        work_items::{self, NoninvokeClaimPrefix, PreparedAdvanceClaim},
    },
    session_store,
    writer::{self, owner::AdvanceClaims},
};
use chrono::Utc;
use sqlx::PgPool;
use std::{sync::Arc, time::Duration};

struct Fixture {
    _root: tempfile::TempDir,
    url: String,
    db: PgPool,
    pg: PgPool,
    id: String,
    run: Run,
    cursor: Cursor,
    initial_progress: String,
}

async fn connect(url: &str) -> Result<PgPool> {
    let db = crate::pg_fixture::registered(url).await?;
    Ok(db)
}

async fn shutdown(db: &PgPool) {
    if let Some(writer) = writer::shared_writer_for(db).await {
        writer.shutdown().await;
    }
    db.close().await;
}

fn task(run: RunId) -> WorkItem {
    let at = Utc::now();
    WorkItem {
        id: uuid::Uuid::new_v4().to_string(),
        kind: WorkItemKind::AdvanceRun,
        payload_json: json!({"run_id":run}).to_string(),
        status: WorkItemStatus::Pending,
        run_id: Some(run),
        stage_id: None,
        created_at: at,
        scheduled_at: at,
        attempt_count: 0,
        last_error: None,
    }
}

impl Fixture {
    async fn new() -> Result<Self> {
        Self::seeded(false, false).await
    }

    async fn seeded(targeted: bool, export: bool) -> Result<Self> {
        Self::provision(targeted, export, false).await
    }

    async fn provision(targeted: bool, export: bool, versioned: bool) -> Result<Self> {
        let pg = crate::pg_fixture::server().await?;
        crate::review_storage::verify_backend(&pg).await?;
        let root = tempfile::tempdir()?;
        let url = format!(
            "{}",
            root.path().join("control.sqlite").display()
        );
        let db = connect(&url).await?;
        sqlx::raw_sql("INSERT INTO ideas(id,title,body,created_at) VALUES('51edc008-4770-4043-8852-3d30a9e33e20','title','test','2026-12-14T01:00:00Z');
          INSERT INTO runs(id,idea_id,status,workflow_id,workflow_title,workspace_root,artifact_root,started_at,current_state,closeout_readiness_mode) VALUES('51edc008-4770-4043-8852-3d30a9e33e21','51edc008-4770-4043-8852-3d30a9e33e20','running','wf','wf','unused','unused','2026-12-14T01:00:00Z','review','enforcement');
          INSERT INTO stage_executions(id,run_id,stage_id,label,status,started_at,completed_at) VALUES('51edc008-4770-4043-8852-3d30a9e33e22','51edc008-4770-4043-8852-3d30a9e33e21','review','review','completed','2026-12-14T01:01:00Z','2026-12-14T01:02:00Z');").execute(&db).await?;
        if targeted {
            seed_retry(&db).await?;
        }
        if export {
            sqlx::query("INSERT INTO stage_executions(id,run_id,stage_id,label,status,started_at,completed_at)
                SELECT '51edc008-4770-4043-8852-3d30a9e33e24',run_id,'next','next','completed',
                '2026-12-14T01:03:00Z','2026-12-14T01:04:00Z' FROM stage_executions WHERE id=$1")
                .bind(STAGE).execute(&db).await?;
            sqlx::query("UPDATE runs SET chainworks_meta_root=$1")
                .bind(root.path().display().to_string())
                .execute(&db)
                .await?;
        }
        if versioned {
            let workflow = json!({"workflow":{"execution":{"artifact_transport":"versioned_api"}}})
                .to_string();
            let catalog = json!({"agents":[]}).to_string();
            sqlx::query(
                "UPDATE runs SET workflow_snapshot_json=$1,workflow_snapshot_hash=$2,
                catalog_snapshot_json=$3,catalog_snapshot_hash=$4,chainworks_meta_root=$5",
            )
            .bind(&workflow)
            .bind(crate::evidence_spool::sha256_hex(workflow.as_bytes()))
            .bind(&catalog)
            .bind(crate::evidence_spool::sha256_hex(catalog.as_bytes()))
            .bind(root.path().display().to_string())
            .execute(&db)
            .await?;
        }
        crate::pg_fixture::require_owner(&db, pg.clone()).await?;
        let id = get(&db).unwrap().id.clone();
        let run = runs::find_by_id(&db, "51edc008-4770-4043-8852-3d30a9e33e21".parse()?)
            .await?
            .unwrap();
        crate::repos::projections::publish_run_progress(&db, run.id).await?;
        session_store::flush_execution(&db).await?;
        let mut item = task(run.id);
        if targeted {
            item.id = "advance-after-invoke:original".to_owned();
            item.stage_id = Some("review".into());
            item.payload_json = json!({"run_id":run.id,"stage_id":"review",
                "target_stage_execution_id":STAGE,"source_stage_execution_id":STAGE,
                "source_invoke_work_item_id":"original","source_work_item_id":"original",
                "retry_authority_id":AUTHORITY,"enqueue_reason":"post_invoke_completion",
                "schema_version":"advance_run_payload.v1"})
            .to_string();
        }
        work_items::enqueue(&db, &item).await?;
        let cursor = Cursor {
            schema_version: Cursor::SCHEMA_VERSION.to_string(),
            run_id: run.id.to_string(),
            current_state_id: "review".into(),
            cursor_status: "graph_transition_selected".into(),
            resume_policy: "continue_from_selected_transition".into(),
            selected_transition_id: Some("review__to__next__0".into()),
            selected_next_state_id: Some("next".into()),
            candidate_transition_hash: Some("a".repeat(64)),
            conflict_id: None,
            conflict_fingerprint: None,
            terminal_failure_reason: None,
            updated_at: Utc::now(),
        };
        Ok(Self {
            initial_progress: sqlx::query_scalar(
                "SELECT to_jsonb(p)::text FROM public.run_progress p WHERE store_id=$1",
            )
            .bind(&id)
            .fetch_one(&pg)
            .await?,
            _root: root,
            url,
            db,
            pg,
            id,
            run,
            cursor,
        })
    }

    async fn close(self) -> Result<()> {
        shutdown(&self.db).await;
        sqlx::query("DELETE FROM public.work_item_completions WHERE store_id=$1")
            .bind(&self.id)
            .execute(&self.pg)
            .await?;
        sqlx::query("DELETE FROM public.run_progress WHERE store_id=$1")
            .bind(&self.id)
            .execute(&self.pg)
            .await?;
        sqlx::query("DELETE FROM public.session_stores WHERE store_id=$1")
            .bind(&self.id)
            .execute(&self.pg)
            .await?;
        Ok(())
    }

    async fn claim(&self) -> Result<PreparedAdvanceClaim> {
        let claims = AdvanceClaims::default();
        let NoninvokeClaimPrefix::Advance(mut items) =
            work_items::claim_noninvoke_prefix(&self.db, &claims, || false).await?
        else {
            anyhow::bail!("missing native claim");
        };
        Ok(items.remove(0))
    }

    async fn basis(&self) -> Result<Basis> {
        prepare(&self.db, &self.run, "review", Some(0))
            .await?
            .context("transition missing")
    }

    async fn unchanged(&self) -> Result<()> {
        let counts:(i64,i64,String)=sqlx::query_as("SELECT
            COUNT(*) FILTER(WHERE relation IN ('control_runs','runs') AND facts->>'current_state'='review'),
            COUNT(*) FILTER(WHERE relation='control_workflow_transition_cursors'),
            (SELECT to_jsonb(p)::text FROM public.run_progress p WHERE store_id=$1)
           FROM public.publication_guards WHERE store_id=$1").bind(&self.id).fetch_one(&self.pg).await?;
        assert_eq!(counts, (2, 0, self.initial_progress.clone()));
        Ok(())
    }

    async fn published(&self, child: &str) -> Result<()> {
        let run = runs::find_by_id(&self.db, self.run.id).await?.unwrap();
        assert_eq!(run.current_state.as_deref(), Some("next"));
        let cursor = workflow_conflicts::get_transition_cursor(&self.db, run.id)
            .await?
            .unwrap();
        assert_eq!(json!(cursor), json!(self.cursor));
        let item = work_items::find_by_id(&self.db, child).await?.unwrap();
        assert_eq!(item.run_id, Some(run.id));
        assert_eq!(item.status, WorkItemStatus::Pending);
        domain::retry_authority::AdvanceRunPayloadV1::parse_json(&item.payload_json)?;
        Ok(())
    }
}

#[tokio::test]
#[ignore = "isolated PostgreSQL"]
async fn one_commit_for_cursor_state_progress_and_dispatch_without_local_connections() -> Result<()>
{
    let mut f = Fixture::new().await?;
    let (parent, claim, permit) = f.claim().await?.into_parts();
    let mut readers = Vec::new();
    for _ in 1..f.db.options().get_max_connections() {
        readers.push(f.db.acquire().await?);
    }
    let lock = f.db.begin().await?;
    let child=tokio::time::timeout(Duration::from_secs(2),claim.owner.scope(with_parent(&parent,async {
        let id = f.basis().await?.commit(&f.db,&f.run,&f.cursor).await?.id;
        let stamps:(i64,i64)=sqlx::query_as("SELECT COUNT(*),COUNT(DISTINCT stamp) FROM (
             SELECT xmin::text AS stamp FROM public.publication_guards WHERE store_id=$1 AND relation IN ('control_workflow_transition_cursors','control_runs','runs')
             UNION ALL SELECT xmin::text FROM public.work_items WHERE store_id=$1 AND id=$2
             UNION ALL SELECT xmin::text FROM public.run_progress WHERE store_id=$1) p")
            .bind(&f.id).bind(&id).fetch_one(&f.pg).await?;
        assert_eq!(stamps,(5,1));
        f.published(&id).await?;
        Ok::<_,anyhow::Error>(id)
    }))).await??;
    drop(permit);
    lock.rollback().await?;
    drop(readers);
    shutdown(&f.db).await;
    f.db = connect(&f.url).await?;
    crate::pg_fixture::require_owner(&f.db, f.pg.clone()).await?;
    f.published(&child).await?;
    f.close().await
}

const STAGE: &str = "51edc008-4770-4043-8852-3d30a9e33e22";
const AUTHORITY: &str = "p091-retry-authority:51edc008-4770-4043-8852-3d30a9e33e22";

async fn seed_retry(db: &PgPool) -> Result<()> {
    use crate::repos::{command_idempotency as leases, command_journal as journal};
    use domain::commands::{Command, RetryStageCmd};
    // The target follows a committed operator retry. Include its predecessor,
    // command, lease and original wake so cold admission can check lineage.
    let run: RunId = sqlx::query_scalar::<_, String>("SELECT run_id FROM stage_executions WHERE id=$1")
        .bind(STAGE).fetch_one(db).await?.parse()?;
    let request = uuid::Uuid::new_v4().to_string();
    let command = RetryStageCmd {run_id:run, stage_id:"review".into(), consume_quota_budget_now:false,
        legacy_discovery_override_policy:None, legacy_discovery_override_reason:None, agent_execution_id:None,
        operator_instruction:None, request_id:Some(request.clone())};
    let hash = crate::session_store::authority::native::manual_retry::intent(&command)?;
    let source = uuid::Uuid::new_v4().to_string();
    let entry = uuid::Uuid::new_v4().to_string();
    let at = Utc::now();
    let mut tx = writer::begin_repository_transaction(db, "command.RetryStage").await?;
    assert!(leases::acquire_tx(&mut tx,"operator",&request,"stages.retry",&hash,1,
        &(at+chrono::Duration::minutes(5)).to_rfc3339()).await?);
    journal::record_tx(&mut tx,&entry,"RetryStage",&serde_json::to_string(&Command::RetryStage(command))?,
        Some(&run.to_string()),at,Some("graphql"),Some("operator"),Some("operator"),
        Some("retryStage"),Some(&request),Some("agent_operator"),None,None).await?;
    sqlx::query("UPDATE stage_executions SET stage_type='manual_gate',attempt_number=2 WHERE id=$1")
        .bind(STAGE).execute(&mut **tx).await?;
    sqlx::query("INSERT INTO stage_executions
        (id,run_id,stage_id,label,status,stage_type,attempt_number,settlement_kind,started_at,completed_at)
        SELECT $1,run_id,stage_id,label,'skipped','manual_gate',1,'skipped',started_at,started_at
        FROM stage_executions WHERE id=$2").bind(&source).bind(STAGE).execute(&mut **tx).await?;
    sqlx::query("INSERT INTO retry_stage_execution_authorities
        (id,run_id,stage_id,target_stage_execution_id,entry_kind,authority_state,created_at,updated_at,
         source_retry_work_item_id,source_command_journal_id)
        SELECT $1,run_id,stage_id,id,'full_stage_retry','active',started_at,started_at,id,$3
        FROM stage_executions WHERE id=$2").bind(AUTHORITY).bind(STAGE).bind(&entry)
        .execute(&mut **tx).await?;
    let mut wake = task(run);
    wake.id = STAGE.into();
    wake.stage_id = Some("review".into());
    wake.payload_json = json!({"schema_version":"advance_run_payload.v1","run_id":run,"stage_id":"review",
        "target_stage_execution_id":STAGE,"retry_authority_id":AUTHORITY,"source_stage_execution_id":source,
        "source_work_item_id":STAGE,"enqueue_reason":"retry_stage","reason":"operator_full_stage_retry"}).to_string();
    work_items::enqueue_coupled(&mut tx,&wake).await?;
    journal::complete_entry_tx(&mut tx,&entry,at).await?;
    let result = json!({"command":"stages.retry","run_id":run,"stage_id":"review","request_id":request,
        "journal_id":entry,"advance_work_item_id":STAGE});
    assert!(leases::commit_tx(&mut tx,"operator",&request,1,&result.to_string()).await?);
    tx.commit().await?;
    let claimed = work_items::claim_next_non_invoke(db).await?.context("missing retry wake")?;
    assert_eq!(claimed.id,STAGE);
    assert!(work_items::finish_advance_attempt(db,STAGE,claimed.attempt_count,
        work_items::AdvanceAttemptFinish::Completed).await?);
    let digest = sha256_hex(b"{}");
    sqlx::query("INSERT INTO workflow_output_generations
        (run_id,generation,stage_execution_id,base_generation,inputs_json,idempotency_key,request_hash,created_at)
        SELECT run_id,1,id,0,'[]','review',$1,started_at FROM stage_executions WHERE id=$2")
        .bind(&digest).bind(STAGE).execute(db).await?;
    sqlx::query(
        "INSERT INTO workflow_output_objects(sha256,size_bytes,inline_body) VALUES($1,2,$2)",
    )
    .bind(&digest)
    .bind(b"{}".as_slice())
    .execute(db)
    .await?;
    sqlx::query(
        "INSERT INTO workflow_output_versions(run_id,generation,name,sha256)
        SELECT run_id,1,'proposal_review_summary',$1 FROM stage_executions WHERE id=$2",
    )
    .bind(&digest)
    .bind(STAGE)
    .execute(db)
    .await?;
    Ok(())
}

fn writer_pin() -> Value {
    json!({"selected_transition_id":"review__to__next__0","source_stage_execution_id":STAGE,
        "to_state_id":"next","snapshot_generation":1,"input":null,
        "review_summary":{"name":"proposal_review_summary","stage_execution_id":STAGE,"agent_execution_id":null,
            "producing_generation":1,"source_sha256":sha256_hex(b"{}")}})
}

#[tokio::test]
#[ignore = "isolated PostgreSQL"]
async fn targeted_retry_seals_writer_inputs_and_closes_authority_before_successor() -> Result<()> {
    let mut f = Fixture::seeded(true, false).await?;
    let (parent, claim, permit) = f.claim().await?.into_parts();
    let commit = claim
        .owner
        .scope(with_parent(&parent, async {
            prepare(&f.db, &f.run, "review", Some(1))
                .await?
                .unwrap()
                .with_writer_pin(Some(writer_pin()))
                .commit(&f.db, &f.run, &f.cursor)
                .await
        }))
        .await?;
    assert_eq!(commit.retired.as_deref(), Some(AUTHORITY));
    let stamps:(i64,i64)=sqlx::query_as("SELECT COUNT(*),COUNT(DISTINCT stamp) FROM (
      SELECT xmin::text AS stamp FROM public.publication_guards WHERE store_id=$1
      AND ((relation='control_stage_executions' AND facts->>'evidence_packet_json' IS NOT NULL)
        OR (relation='control_retry_stage_execution_authorities' AND facts->>'authority_state'='terminalized'))
      UNION ALL SELECT xmin::text FROM public.work_items WHERE store_id=$1 AND id=$2) p")
        .bind(&f.id).bind(&commit.id).fetch_one(&f.pg).await?;
    assert_eq!(stamps, (3, 1));
    drop(permit);
    shutdown(&f.db).await;
    f.db = connect(&f.url).await?;
    crate::pg_fixture::require_owner(&f.db, f.pg.clone()).await?;
    f.published(&commit.id).await?;
    let packet: String =
        sqlx::query_scalar("SELECT evidence_packet_json FROM stage_executions WHERE id=$1")
            .bind(STAGE)
            .fetch_one(&f.db)
            .await?;
    assert_eq!(
        serde_json::from_str::<Value>(&packet)?["p113_writer_transitions"]["review__to__next__0"],
        writer_pin()
    );
    f.close().await
}

#[tokio::test]
#[ignore = "isolated PostgreSQL"]
async fn substituted_writer_inputs_abort_transition_and_preserve_retry_authority() -> Result<()> {
    let f = Fixture::seeded(true, false).await?;
    let (parent, claim, _permit) = f.claim().await?.into_parts();
    claim.owner.scope(with_parent(&parent,async{
        for field in ["stage_execution_id","source_sha256","producing_generation","agent_execution_id"]{
            let mut pin=writer_pin();
            pin["review_summary"][field]=json!("changed");
            let basis=prepare(&f.db,&f.run,"review",Some(1)).await?.unwrap();
            let Err(error)=basis.with_writer_pin(Some(pin)).commit(&f.db,&f.run,&f.cursor).await else{anyhow::bail!("accepted {field}")};
            assert!(error.to_string().contains("transition_pin_version_changed"),"{field}: {error:#}");
            f.unchanged().await?;
        }
        let active:i64=sqlx::query_scalar("SELECT COUNT(*) FROM public.publication_guards WHERE store_id=$1
            AND identity=$2 AND relation IN ('control_retry_stage_execution_authorities','retry_stage_execution_authorities')
            AND facts->>'authority_state'='active'").bind(&f.id).bind(AUTHORITY).fetch_one(&f.pg).await?;
        assert_eq!(active,2);
        Ok::<_,anyhow::Error>(())
    })).await?;
    f.close().await
}

async fn pending_export() -> Result<(Fixture, WorkItem, WorkItem)> {
    let mut f = Fixture::seeded(false, true).await?;
    let (parent, claim, permit) = f.claim().await?.into_parts();
    let sibling = task(f.run.id);
    work_items::enqueue(&f.db, &sibling).await?;
    let commit = claim
        .owner
        .scope(with_parent(&parent, async {
            f.basis().await?.commit(&f.db, &f.run, &f.cursor).await
        }))
        .await?;
    drop(permit);
    assert!(
        claim
            .owner
            .scope(work_items::finish_advance_attempt(
                &f.db,
                &parent.id,
                1,
                work_items::AdvanceAttemptFinish::Completed
            ))
            .await?
    );
    shutdown(&f.db).await;
    f.db = connect(&f.url).await?;
    crate::pg_fixture::require_owner(&f.db, f.pg.clone()).await?;
    let child = work_items::find_by_id(&f.db, &commit.id).await?.unwrap();
    Ok((f, child, sibling))
}

#[tokio::test]
#[ignore = "isolated PostgreSQL"]
async fn export_does_not_retry_a_superseded_cursor_or_damaged_content() -> Result<()> {
    let (f, child, _sibling) = pending_export().await?;
    let (mut item, claim, _permit) = f.claim().await?.into_parts();
    assert_eq!(item.id, child.id);
    let mut body: Value = serde_json::from_str(&item.payload_json)?;
    body["cursor_sha256"] = json!(sha256_hex(b"superseded"));
    body["seal"] = json!(seal(&get(&f.db).unwrap(), &body)?);
    item.payload_json = serde_json::to_string(&body)?;
    let error = claim
        .owner
        .scope(before_advance(&f.db, &item, f.run.id))
        .await
        .unwrap_err();
    assert_eq!(error.to_string(), "transition_effects_superseded");
    assert!(!error.is::<PublicationPending>());
    assert!(!f._root.path().join("artifacts/active-index.json").exists());
    use crate::review_storage::StorageError;
    for rejected in [StorageError::Missing, StorageError::Integrity] {
        assert!(!export_failure(rejected.into()).is::<PublicationPending>());
    }
    let outage =
        anyhow::Error::new(StorageError::Unavailable).context("read_postgresql_transition");
    assert!(export_failure(outage).is::<PublicationPending>());
    f.close().await
}

#[tokio::test]
#[ignore = "isolated PostgreSQL"]
async fn export_io_failure_keeps_original_barrier_and_retries_after_restart() -> Result<()> {
    let (mut f, child, sibling) = pending_export().await?;
    let state = f._root.path().join("state/run-state.json");
    let index = f._root.path().join("artifacts/active-index.json");
    std::fs::create_dir_all(&state)?;
    let (item, claim, permit) = f.claim().await?.into_parts();
    assert_eq!(item.id, child.id);
    let error = claim
        .owner
        .scope(before_advance(&f.db, &item, f.run.id))
        .await
        .unwrap_err();
    assert!(index.is_file(), "the first file must have been published");
    assert!(error.is::<PublicationPending>(), "{error:#}");
    assert!(error.chain().any(|e| e.is::<std::io::Error>()));
    drop(permit);
    assert!(
        claim
            .owner
            .scope(work_items::finish_advance_attempt(
                &f.db,
                &item.id,
                item.attempt_count,
                work_items::AdvanceAttemptFinish::Retry(error.to_string())
            ))
            .await?
    );
    drop(claim);
    shutdown(&f.db).await;
    std::fs::remove_dir(&state)?;
    f.db = connect(&f.url).await?;
    crate::pg_fixture::require_owner(&f.db, f.pg.clone()).await?;
    let revision: String =
        sqlx::query_scalar("SELECT to_jsonb(p)::text FROM public.run_progress p WHERE store_id=$1")
            .bind(&f.id)
            .fetch_one(&f.pg)
            .await?;
    assert_eq!(revision, f.initial_progress, "progress bypassed export");
    sqlx::query("UPDATE public.work_items SET scheduled_at=created_at WHERE store_id=$1 AND id=$2")
        .bind(&f.id)
        .bind(&item.id)
        .execute(&f.pg)
        .await?;
    let (retry, owner, permit) = f.claim().await?.into_parts();
    assert_eq!(retry.id, item.id);
    assert_eq!(retry.payload_json, item.payload_json);
    assert_eq!(retry.attempt_count, item.attempt_count + 1);
    owner
        .owner
        .scope(before_advance(&f.db, &retry, f.run.id))
        .await?;
    let projection = crate::repos::artifact_contracts::find_run_state_projection(&f.db, f.run.id)
        .await?
        .unwrap();
    for (path, expected) in [
        (index, projection.active_index_json),
        (state, projection.run_state_json),
    ] {
        assert_eq!(
            serde_json::from_slice::<Value>(&std::fs::read(path)?)?,
            expected
        );
    }
    drop(permit);
    assert!(
        owner
            .owner
            .scope(work_items::finish_advance_attempt(
                &f.db,
                &retry.id,
                retry.attempt_count,
                work_items::AdvanceAttemptFinish::Completed
            ))
            .await?
    );
    let (next, _claim, _permit) = f.claim().await?.into_parts();
    assert_eq!(next.id, sibling.id);
    f.close().await
}

#[tokio::test]
#[ignore = "isolated PostgreSQL"]
async fn export_obligation_survives_restart_before_processing_the_child() -> Result<()> {
    let (mut f, child, sibling) = pending_export().await?;
    let body: Value = serde_json::from_str(&child.payload_json)?;
    assert_eq!(body["effects"], true);
    assert_eq!(body["seal"], seal(&get(&f.db).unwrap(), &body)?);
    let initial: String =
        sqlx::query_scalar("SELECT to_jsonb(p)::text FROM public.run_progress p WHERE store_id=$1")
            .bind(&f.id)
            .fetch_one(&f.pg)
            .await?;
    let (selected, claim, permit) = f.claim().await?.into_parts();
    assert_eq!(selected.id, child.id, "sibling bypassed export");
    assert_eq!(initial, f.initial_progress);
    claim
        .owner
        .scope(before_advance(&f.db, &selected, f.run.id))
        .await?;
    // This export worker selects another export. Lose the reply after the
    // second COMMIT. Only the original attempt can reconcile its child.
    let updated = runs::find_by_id(&f.db, f.run.id).await?.unwrap();
    let mut next_cursor = f.cursor.clone();
    next_cursor.current_state_id = "next".into();
    next_cursor.selected_transition_id = Some("next__to__last__0".into());
    next_cursor.selected_next_state_id = Some("last".into());
    let grandchild = claim
        .owner
        .scope(with_parent(&selected, async {
            prepare(&f.db, &updated, "next", Some(0))
                .await?
                .unwrap()
                .commit(&f.db, &updated, &next_cursor)
                .await
        }))
        .await?;
    drop(permit);
    assert!(
        claim
            .owner
            .scope(work_items::finish_advance_attempt(
                &f.db,
                &selected.id,
                selected.attempt_count,
                work_items::AdvanceAttemptFinish::Retry("transition_publication_pending".into())
            ))
            .await?
    );
    drop(claim);
    let guards: Vec<Value> = sqlx::query_scalar(
        "SELECT to_jsonb(g) FROM public.publication_guards g WHERE store_id=$1
            AND relation='control_workflow_transition_cursors'")
        .bind(&f.id).fetch_all(&f.pg).await?;
    let queue: Vec<Value> = sqlx::query_scalar(
        "SELECT to_jsonb(w) FROM public.work_items w WHERE store_id=$1")
        .bind(&f.id).fetch_all(&f.pg).await?;
    continuation::verify_cursors(&f.id,&guards,&queue)?;
    let mut missing = queue.clone();
    missing.retain(|row| row["id"] != grandchild.id);
    assert!(continuation::verify_cursors(&f.id,&guards,&missing).is_err());
    let mut stale = queue.clone();
    stale.iter_mut().find(|row| row["id"] == selected.id).unwrap()["attempt_count"] = json!(2);
    assert!(continuation::verify_cursors(&f.id,&guards,&stale).is_err());
    let mut changed = queue;
    let original = changed.iter_mut().find(|row| row["id"] == selected.id).unwrap();
    let mut payload: Value = serde_json::from_str(original["payload_json"].as_str().unwrap())?;
    payload["export_cursor"]["current_state_id"] = json!("foreign");
    payload["seal"] = seal(&get(&f.db).unwrap(), &payload)?.into();
    original["payload_json"] = json!(payload.to_string());
    assert!(continuation::verify_cursors(&f.id,&guards,&changed).is_err());
    shutdown(&f.db).await;
    f.db = connect(&f.url).await?;
    crate::pg_fixture::require_owner(&f.db, f.pg.clone()).await?;
    sqlx::query("UPDATE public.work_items SET scheduled_at='2099-01-01T00:00:00Z' WHERE store_id=$1 AND id=$2")
        .bind(&f.id).bind(&selected.id).execute(&f.pg).await?;
    let blocked =
        work_items::claim_noninvoke_prefix(&f.db, &AdvanceClaims::default(), || false).await?;
    assert!(matches!(blocked, NoninvokeClaimPrefix::Empty));
    sqlx::query("UPDATE public.work_items SET scheduled_at=created_at WHERE store_id=$1 AND id=$2")
        .bind(&f.id)
        .bind(&selected.id)
        .execute(&f.pg)
        .await?;
    let (retry, owner, permit) = f
        .claim()
        .await
        .context("two exports blocked each other")?
        .into_parts();
    assert_eq!(retry.id, selected.id);
    assert_eq!(retry.attempt_count, 2);
    assert!(
        owner
            .owner
            .scope(already_committed(&f.db, &retry, f.run.id))
            .await?
    );
    drop(permit);
    assert!(
        owner
            .owner
            .scope(work_items::finish_advance_attempt(
                &f.db,
                &retry.id,
                retry.attempt_count,
                work_items::AdvanceAttemptFinish::Completed
            ))
            .await?
    );
    let (selected, claim, permit) = f.claim().await?.into_parts();
    assert_eq!(selected.id, grandchild.id);
    claim
        .owner
        .scope(before_advance(&f.db, &selected, f.run.id))
        .await?;
    drop(permit);
    assert!(
        claim
            .owner
            .scope(work_items::finish_advance_attempt(
                &f.db,
                &selected.id,
                selected.attempt_count,
                work_items::AdvanceAttemptFinish::Completed
            ))
            .await?
    );
    let (next, _claim, _permit) = f.claim().await?.into_parts();
    assert_eq!(next.id, sibling.id);
    f.close().await
}

#[tokio::test]
#[ignore = "isolated PostgreSQL"]
async fn enqueue_failure_rolls_back_both_run_images_cursor_and_revision() -> Result<()> {
    let f = Fixture::new().await?;
    let (parent, claim, _permit) = f.claim().await?.into_parts();
    let mut conflicting = task(f.run.id);
    conflicting.id = child_id(&get(&f.db).unwrap(), &parent)?;
    work_items::enqueue(&f.db, &conflicting).await?;
    claim
        .owner
        .scope(with_parent(&parent, async {
            let Err(error) = f.basis().await?.commit(&f.db, &f.run, &f.cursor).await else {
                anyhow::bail!("accepted collision");
            };
            assert!(
                format!("{error:#}").contains("advance_enqueue_denied"),
                "{error:#}"
            );
            f.unchanged().await
        }))
        .await?;
    f.close().await
}

#[tokio::test]
#[ignore = "isolated PostgreSQL"]
async fn changed_policy_and_stolen_claim_cannot_publish_selected_transition() -> Result<()> {
    let f = Fixture::new().await?;
    let (parent, claim, _permit) = f.claim().await?.into_parts();
    claim.owner.scope(with_parent(&parent,async {
        assert!(prepare(&f.db,&f.run,"review",Some(1)).await.is_err());
        let policy=f.basis().await?;
        let original=policy.policy.clone();
        let changed=sqlx::query("UPDATE public.publication_guards SET facts=jsonb_set(facts,'{rules_json}',to_jsonb('[]'::text)) WHERE store_id=$1 AND relation='review_source_access_policies'")
            .bind(&f.id).execute(&f.pg).await?;
        assert_eq!(changed.rows_affected(),1);
        assert!(policy.commit(&f.db,&f.run,&f.cursor).await.is_err());
        f.unchanged().await?;
        sqlx::query("UPDATE public.publication_guards SET facts=$2::jsonb WHERE store_id=$1 AND relation='review_source_access_policies'").bind(&f.id).bind(&original).execute(&f.pg).await?;
        let basis=f.basis().await?;
        sqlx::query("UPDATE public.work_items SET attempt_count=attempt_count+1 WHERE store_id=$1 AND id=$2")
            .bind(&f.id).bind(&parent.id).execute(&f.pg).await?;
        assert!(basis.commit(&f.db,&f.run,&f.cursor).await.is_err());
        f.unchanged().await
    })).await?;
    f.close().await
}

#[tokio::test]
#[ignore = "isolated PostgreSQL"]
async fn redelivery_after_lost_reply_recognizes_only_the_exact_successor() -> Result<()> {
    let f = Fixture::new().await?;
    let (parent, claim, permit) = f.claim().await?.into_parts();
    let child = claim
        .owner
        .scope(with_parent(&parent, async {
            let id = f.basis().await?.commit(&f.db, &f.run, &f.cursor).await?.id;
            Ok::<_, anyhow::Error>(id)
        }))
        .await?;
    drop(permit);
    drop(claim);
    // Simulate recovery of a claim whose durable state change outlived its reply.
    sqlx::query(
        "UPDATE public.work_items SET status='pending',started_at=NULL WHERE store_id=$1 AND id=$2",
    )
    .bind(&f.id)
    .bind(&parent.id)
    .execute(&f.pg)
    .await?;
    let (retry, owner, _permit) = f.claim().await?.into_parts();
    assert_eq!(retry.id, parent.id);
    assert_eq!(retry.attempt_count, 2);
    owner
        .owner
        .scope(async {
            assert!(already_committed(&f.db, &retry, f.run.id).await?);
            sqlx::query(
                "UPDATE public.work_items SET payload_json='{}' WHERE store_id=$1 AND id=$2",
            )
            .bind(&f.id)
            .bind(&child)
            .execute(&f.pg)
            .await?;
            assert!(already_committed(&f.db, &retry, f.run.id).await.is_err());
            Ok::<_, anyhow::Error>(())
        })
        .await?;
    f.close().await
}

async fn next_attempt(f: &Fixture) -> Result<domain::stage::StageExecution> {
    let mut stage = crate::repos::stages::find_by_id(&f.db, STAGE.parse()?)
        .await?
        .context("stage required")?;
    stage.id = domain::ids::StageExecutionId::new();
    stage.iteration += 1;
    stage.status = domain::stage::StageStatus::Pending;
    stage.completed_at = None;
    stage.started_at = Utc::now();
    stage.evidence_packet_json = Some(r#"{ "attempt": 2 }"#.to_string());
    Ok(stage)
}

#[tokio::test]
#[ignore = "isolated PostgreSQL"]
async fn manual_gate_commit_is_visible_but_decision_waits_for_exact_revision() -> Result<()> {
    use crate::repos::stages;
    use domain::approval::{Approval, ApprovalDecision};
    let f = Fixture::new().await?;
    let (parent, claim, permit) = f.claim().await?.into_parts();
    let mut stage = next_attempt(&f).await?;
    stage.stage_type = Some("manual_gate".into());
    let approval = Approval {
        id: domain::ids::ApprovalId::new(),
        run_id: f.run.id,
        stage_id: stage.stage_id.clone(),
        decision: ApprovalDecision::Requested,
        requested_at: Utc::now(),
        decided_at: None,
        expires_at: None,
        comment: None,
    };
    let store = get(&f.db).unwrap();
    let mut held = Vec::new();
    for _ in 0..f.db.options().get_max_connections() {
        held.push(f.db.acquire().await?);
    }
    let gate = claim.owner.scope(with_parent(&parent, async {
        stages::insert(&f.db, &stage).await?;
        stages::enter_claimed_gate(&f.db, &f.run, &stage, &approval).await
    }));
    tokio::pin!(gate);
    let observed = async {
        loop {
            let committed:(i64,i64)=sqlx::query_as(
              "SELECT count(*),count(DISTINCT stamp) FROM (
                 SELECT xmin::text AS stamp FROM public.publication_guards WHERE store_id=$1
                   AND ((relation IN ('control_runs','runs') AND identity=$2 AND facts->>'status'='waiting_approval')
                     OR (relation IN ('control_stage_executions','stage_executions') AND identity=$3 AND facts->>'status'='waiting_approval')
                     OR (relation IN ('control_approvals','approvals','workflow_gate_approval_attempts','control_approval_inbox') AND identity=$4))
                 UNION ALL SELECT xmin::text FROM public.run_progress WHERE store_id=$1
                   AND run_id=$2 AND run_status='waiting_approval' AND applied_revision<revision) AS cut")
              .bind(&f.id).bind(f.run.id.to_string()).bind(stage.id.to_string()).bind(approval.id.to_string())
              .fetch_one(&f.pg).await?;
            if committed.0 > 0 {
                assert_eq!(committed, (9, 1));
                break;
            }
            tokio::task::yield_now().await;
        }
        Ok::<_, anyhow::Error>(())
    };
    tokio::select! {
        result=&mut gate=>anyhow::bail!("gate returned before required export: {result:?}"),
        result=tokio::time::timeout(Duration::from_secs(2),observed)=>result??,
    }
    assert!(tokio::time::timeout(
        Duration::from_millis(80),
        progress::command_permit(&store, f.run.id)
    )
    .await
    .is_err());
    drop(held);
    assert!(tokio::time::timeout(Duration::from_secs(4), gate).await??);
    drop(permit);
    drop(progress::command_permit(&store, f.run.id).await?);
    shutdown(&f.db).await;
    let db = connect(&f.url).await?;
    crate::pg_fixture::require_owner(&db, f.pg.clone()).await?;
    assert_eq!(
        runs::find_by_id(&db, f.run.id).await?.unwrap().status,
        RunStatus::WaitingApproval
    );
    let row:(String,String,i64)=sqlx::query_as("SELECT l.stage_execution_id,s.status,
         (SELECT COUNT(*) FROM approval_inbox WHERE approval_id=l.approval_id)
         FROM workflow_gate_approval_attempts l JOIN run_summaries s ON s.run_id=$1 WHERE l.approval_id=$2")
         .bind(f.run.id.to_string()).bind(approval.id.to_string()).fetch_one(&db).await?;
    assert_eq!(row, (stage.id.to_string(), "waiting_approval".into(), 1));
    shutdown(&db).await;
    Ok(())
}

#[tokio::test]
#[ignore = "isolated PostgreSQL"]
async fn bare_end_commits_run_stage_and_checkpoint_before_projection_delivery() -> Result<()> {
    use crate::repos::stages;
    let mut f = Fixture::new().await?;
    let (parent, claim, permit) = f.claim().await?.into_parts();
    let stage = next_attempt(&f).await?;
    let at = Utc::now();
    let mut held = Vec::new();
    for _ in 0..f.db.options().get_max_connections() {
        held.push(f.db.acquire().await?);
    }
    tokio::time::timeout(Duration::from_secs(2), claim.owner.scope(with_parent(&parent,async {
        let mut stale=f.run.clone();
        stale.current_state=Some("replaced".into());
        assert!(stages::complete_claimed_end(&f.db,&stale,&stage,at).await.is_err());
        assert!(stages::find_by_id(&f.db,stage.id).await?.is_none());
        assert!(stages::complete_claimed_end(&f.db,&f.run,&stage,at).await?);
        assert!(stages::complete_claimed_end(&f.db,&f.run,&stage,at).await.is_err());
        let stamps:(i64,i64,bool)=sqlx::query_as(
            "SELECT count(*),count(DISTINCT stamp),bool_and(valid) FROM (
              SELECT xmin::text AS stamp, facts->>'status'='completed' AS valid
              FROM public.publication_guards WHERE store_id=$1
               AND ((relation IN ('control_runs','runs') AND identity=$2)
                 OR (relation IN ('control_stage_executions','stage_executions') AND identity=$3))
              UNION ALL SELECT xmin::text,run_status='completed' AND completed_at=$4
                          AND applied_revision<revision FROM public.run_progress WHERE store_id=$1 AND run_id=$2
             ) AS checkpoint").bind(&f.id).bind(f.run.id.to_string()).bind(stage.id.to_string())
                .bind(at.to_rfc3339()).fetch_one(&f.pg).await?;
        assert_eq!(stamps,(5,1,true));
        assert!(crate::repos::projections::find_run_projection(&f.db,&f.run.id.to_string())
            .await?.unwrap().projection_lag);
        Ok::<_,anyhow::Error>(())
    }))).await??;
    drop(held);
    drop(permit);
    shutdown(&f.db).await;
    f.db = connect(&f.url).await?;
    crate::pg_fixture::require_owner(&f.db, f.pg.clone()).await?;
    session_store::flush_execution(&f.db).await?;
    let run = runs::find_by_id(&f.db, f.run.id).await?.unwrap();
    assert_eq!(run.status, RunStatus::Completed);
    assert_eq!(run.completed_at, Some(at));
    assert_eq!(
        stages::find_by_id(&f.db, stage.id)
            .await?
            .unwrap()
            .completed_at,
        Some(at)
    );
    let local: (String, String, i64) = sqlx::query_as(
        "SELECT r.status,s.status,
         (SELECT COUNT(*) FROM stage_executions WHERE id=$2)
         FROM runs r JOIN run_summaries s ON s.run_id=r.id WHERE r.id=$1",
    )
    .bind(f.run.id.to_string())
    .bind(stage.id.to_string())
    .fetch_one(&f.db)
    .await?;
    assert_eq!(local, ("completed".into(), "completed".into(), 1));
    let ack: bool = sqlx::query_scalar(
        "SELECT revision=applied_revision FROM public.run_progress
        WHERE store_id=$1 AND run_id=$2",
    )
    .bind(&f.id)
    .bind(f.run.id.to_string())
    .fetch_one(&f.pg)
    .await?;
    assert!(ack);
    assert!(
        !crate::repos::projections::find_run_projection(&f.db, &f.run.id.to_string())
            .await?
            .unwrap()
            .projection_lag
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*) FROM projection_cursors
         WHERE projection_name='run_summaries' AND source_name='runs' AND watermark_ms>0"
        )
        .fetch_one(&f.db)
        .await?,
        1
    );
    f.close().await
}

#[tokio::test]
#[ignore = "isolated PostgreSQL"]
async fn advance_stage_commits_survive_restart_without_local_writer() -> Result<()> {
    use crate::repos::stages;
    use domain::stage::{StageSettlementKind, StageStatus};
    let mut f = Fixture::new().await?;
    let (parent, claim, permit) = f.claim().await?.into_parts();
    let stage = next_attempt(&f).await?;
    let at = Utc::now();
    let mut readers = Vec::new();
    for _ in 1..f.db.options().get_max_connections() {
        readers.push(f.db.acquire().await?);
    }
    let lock = f.db.begin().await?;
    tokio::time::timeout(
        Duration::from_secs(2),
        claim.owner.scope(with_parent(&parent, async {
            stages::insert(&f.db, &stage).await?;
            stages::insert(&f.db, &stage).await?;
            let mut conflict = stage.clone();
            conflict.label.push('!');
            assert!(stages::insert(&f.db, &conflict).await.is_err());
            stages::update_status(&f.db, stage.id, StageStatus::Running).await?;
            stages::settle(&f.db, stage.id, StageSettlementKind::Completed, at).await?;
            stages::settle(&f.db, stage.id, StageSettlementKind::Completed, at).await?;
            assert!(
                stages::settle(&f.db, stage.id, StageSettlementKind::Failed, at)
                    .await
                    .is_err()
            );
            assert!(stages::update_status(&f.db, stage.id, StageStatus::Running)
                .await
                .is_err());
            let latest = stages::latest_transition_source(&f.db, f.run.id, "review")
                .await?
                .unwrap();
            assert_eq!(latest.id, stage.id);
            assert_eq!(latest.status, StageStatus::Completed);
            assert_eq!(latest.completed_at, Some(at));
            assert_eq!(latest.evidence_packet_json, stage.evidence_packet_json);
            let stamps: (i64, i64) = sqlx::query_as(
                "SELECT count(*),count(DISTINCT xmin::text) FROM public.publication_guards
             WHERE store_id=$1 AND relation IN ('stage_executions','control_stage_executions')
               AND identity=$2 AND facts->>'status'='completed'",
            )
            .bind(&f.id)
            .bind(stage.id.to_string())
            .fetch_one(&f.pg)
            .await?;
            assert_eq!(stamps, (2, 1));
            Ok::<_, anyhow::Error>(())
        })),
    )
    .await??;
    drop(permit);
    lock.rollback().await?;
    drop(readers);
    shutdown(&f.db).await;
    f.db = connect(&f.url).await?;
    crate::pg_fixture::require_owner(&f.db, f.pg.clone()).await?;
    let mut tx = f.db.begin().await?;
    let replayed = stages::find_by_id_tx(&mut tx, stage.id)
        .await?
        .context("missing stage")?;
    tx.rollback().await?;
    assert_eq!(replayed.status, StageStatus::Completed);
    assert_eq!(replayed.completed_at, Some(at));
    assert_eq!(replayed.evidence_packet_json, stage.evidence_packet_json);
    f.close().await
}

#[tokio::test]
#[ignore = "isolated PostgreSQL"]
async fn advance_stage_rejects_replaced_claim_and_quarantine() -> Result<()> {
    use crate::repos::stages;
    let f = Fixture::new().await?;
    let (parent, claim, permit) = f.claim().await?.into_parts();
    let stage = next_attempt(&f).await?;
    claim.owner.scope(with_parent(&parent, async {
        sqlx::query("INSERT INTO public.publication_guards(store_id,relation,identity,facts)
                     VALUES($1,'review_source_quarantine','1','{}')")
            .bind(&f.id).execute(&f.pg).await?;
        assert!(stages::insert(&f.db, &stage).await.is_err());
        sqlx::query("DELETE FROM public.publication_guards WHERE store_id=$1 AND relation='review_source_quarantine'")
            .bind(&f.id).execute(&f.pg).await?;
        sqlx::query("UPDATE public.work_items SET attempt_count=attempt_count+1 WHERE store_id=$1 AND id=$2")
            .bind(&f.id).bind(&parent.id).execute(&f.pg).await?;
        assert!(stages::insert(&f.db, &stage).await.is_err());
        assert!(stages::find_by_id(&f.db, stage.id).await?.is_none());
        Ok::<_,anyhow::Error>(())
    })).await?;
    drop(permit);
    f.close().await
}

#[tokio::test]
#[ignore = "isolated PostgreSQL"]
async fn advance_stage_cannot_use_another_or_retired_retry_authority() -> Result<()> {
    use crate::repos::stages;
    use domain::stage::StageStatus;
    let f = Fixture::seeded(true, false).await?;
    let (parent, claim, permit) = f.claim().await?.into_parts();
    let mut other = next_attempt(&f).await?;
    other.iteration = 1;
    other.attempt_number = 2;
    stages::insert(&f.db, &other).await?;
    claim
        .owner
        .scope(with_parent(&parent, async {
            assert!(stages::update_status(&f.db, other.id, StageStatus::Running)
                .await
                .is_err());
            sqlx::query(
                "DELETE FROM public.publication_guards WHERE store_id=$1
            AND relation='retry_stage_execution_authorities' AND identity=$2",
            )
            .bind(&f.id)
            .bind(AUTHORITY)
            .execute(&f.pg)
            .await?;
            assert!(
                stages::update_status(&f.db, STAGE.parse()?, StageStatus::Completed)
                    .await
                    .is_err()
            );
            assert_eq!(
                stages::find_by_id(&f.db, other.id).await?.unwrap().status,
                StageStatus::Pending
            );
            Ok::<_, anyhow::Error>(())
        }))
        .await?;
    drop(permit);
    f.close().await
}

#[tokio::test]
#[ignore = "isolated PostgreSQL"]
async fn versioned_checkpoint_closes_projection_with_claim_while_local_pool_is_unavailable(
) -> Result<()> {
    use crate::repos::{artifact_contracts, stages};
    use domain::approval::{Approval, ApprovalDecision};
    for manual in [false, true] {
        let mut f = Fixture::provision(false, false, true).await?;
        let (parent, claim, permit) = f.claim().await?.into_parts();
        let mut stage = next_attempt(&f).await?;
        let mut held = Vec::new();
        for _ in 0..f.db.options().get_max_connections() {
            held.push(f.db.acquire().await?);
        }
        let expected = if manual {
            "waiting_approval"
        } else {
            "completed"
        };
        tokio::time::timeout(Duration::from_secs(3), claim.owner.scope(with_parent(&parent,async {
            if manual {
                stage.stage_type=Some("manual_gate".into());
                let approval=Approval{id:domain::ids::ApprovalId::new(),run_id:f.run.id,stage_id:stage.stage_id.clone(),
                    decision:ApprovalDecision::Requested,requested_at:Utc::now(),decided_at:None,expires_at:None,comment:None};
                stages::insert(&f.db,&stage).await?;
                assert!(stages::enter_claimed_gate(&f.db,&f.run,&stage,&approval).await?);
            } else {
                let key=f.run.id.to_string();
                let change="UPDATE public.publication_guards SET facts=facts || jsonb_build_object('workflow_snapshot_json',$3::text)
                    WHERE store_id=$1 AND relation='control_run_snapshots' AND identity=$2";
                sqlx::query(change).bind(&f.id).bind(&key).bind("{}").execute(&f.pg).await?;
                assert!(stages::complete_claimed_end(&f.db,&f.run,&stage,Utc::now()).await.is_err());
                let unchanged:String=sqlx::query_scalar("SELECT facts->>'status' FROM public.publication_guards
                    WHERE store_id=$1 AND relation='control_runs' AND identity=$2")
                    .bind(&f.id).bind(&key).fetch_one(&f.pg).await?;
                assert_eq!(unchanged,"running");
                sqlx::query(change).bind(&f.id).bind(&key).bind(f.run.workflow_snapshot_json.as_deref().unwrap()).execute(&f.pg).await?;
                assert!(stages::complete_claimed_end(&f.db,&f.run,&stage,Utc::now()).await?);
            }
            let cut:(i64,i64,bool)=sqlx::query_as(
                "SELECT count(*),count(DISTINCT stamp),bool_and(valid) FROM (
                   SELECT xmin::text AS stamp, facts->>'status'=$4 AS valid FROM public.publication_guards
                   WHERE store_id=$1 AND ((relation IN ('control_runs','runs','control_run_summaries') AND identity=$2)
                     OR (relation IN ('control_stage_executions','stage_executions','control_stage_summaries') AND identity=$3))
                   UNION ALL SELECT xmin::text,run_status=$4 AND revision=applied_revision
                     FROM public.run_progress WHERE store_id=$1 AND run_id=$2
                   UNION ALL SELECT xmin::text,(facts->>'run_state_json')::jsonb->>'status'=$4
                     FROM public.publication_guards WHERE store_id=$1 AND relation='control_run_state_projections'
                       AND identity=$2
                ) checkpoint")
                .bind(&f.id).bind(f.run.id.to_string()).bind(stage.id.to_string()).bind(expected)
                .fetch_one(&f.pg).await?;
            assert_eq!(cut,(8,1,true));
            // Startup reconciliation and a second notification of the same
            // terminal state must close their own revision on the owner too.
            let previous:i64=sqlx::query_scalar("SELECT revision FROM public.run_progress WHERE store_id=$1 AND run_id=$2")
                .bind(&f.id).bind(f.run.id.to_string()).fetch_one(&f.pg).await?;
            crate::repos::projections::publish_run_progress(&f.db,f.run.id).await?;
            let proof:(i64,i64,bool)=sqlx::query_as(
              "SELECT p.revision,p.applied_revision,p.xmin=h.xmin AND p.xmin=r.xmin FROM public.run_progress p
               JOIN public.publication_guards h ON h.store_id=p.store_id AND h.relation='control_runtime_health_summary' AND h.identity='1'
               JOIN public.publication_guards r ON r.store_id=p.store_id AND r.relation='control_run_summaries' AND r.identity=p.run_id
               WHERE p.store_id=$1 AND p.run_id=$2")
              .bind(&f.id).bind(f.run.id.to_string()).fetch_one(&f.pg).await?;
            assert_eq!(proof,(previous+1,previous+1,true));
            let projection=artifact_contracts::find_run_state_projection(&f.db,f.run.id).await?.unwrap();
            assert_eq!(projection.run_state_json["status"],expected);
            assert_eq!(projection.run_state_json["active_index_owner"],"postgresql");
            assert!(projection.exported_run_state_path.is_none());
            assert!(!crate::repos::projections::find_run_projection(&f.db,&f.run.id.to_string())
                .await?.unwrap().projection_lag);
            anyhow::Ok(())
        }))).await??;
        drop(held);
        drop(permit);
        shutdown(&f.db).await;
        f.db = connect(&f.url).await?;
        crate::pg_fixture::require_owner(&f.db, f.pg.clone()).await?;
        session_store::flush_execution(&f.db).await?;
        let local:(String,String,i64,i64)=sqlx::query_as(
            "SELECT r.status,s.status,r.pending_approvals,(SELECT COUNT(*) FROM approval_inbox WHERE run_id=r.run_id)
             FROM run_summaries r JOIN stage_summaries s USING(run_id) WHERE s.stage_execution_id=$1")
            .bind(stage.id.to_string()).fetch_one(&f.db).await?;
        assert_eq!(
            local,
            (
                expected.into(),
                expected.into(),
                i64::from(manual),
                i64::from(manual)
            )
        );
        let deferred:i64=sqlx::query_scalar("SELECT count(*) FROM projection_invalidation_log
                WHERE is_consumed=0 AND projection_name IN ('artifact_noise_summary','runtime_health_summary')")
            .fetch_one(&f.db).await?;
        assert_eq!(deferred,0,"a complete versioned checkpoint re-entered the maintenance writer");
        shutdown(&f.db).await;
    }
    Ok(())
}

#[tokio::test]
#[ignore = "isolated PostgreSQL"]
async fn startup_readback_uses_the_frozen_run_without_claiming_progress() -> Result<()> {
    let mut f = Fixture::provision(false, false, true).await?;
    let run = f.run.id;
    let key = run.to_string();
    let mut held = Vec::new();
    for _ in 0..f.db.options().get_max_connections() {
        held.push(f.db.acquire().await?);
    }
    let progress = || async {
        sqlx::query_as::<_,(i64,i64)>("SELECT revision,applied_revision FROM public.run_progress WHERE store_id=$1 AND run_id=$2")
            .bind(&f.id).bind(&key).fetch_optional(&f.pg).await
    };
    let before = progress().await?;
    tokio::time::timeout(
        Duration::from_secs(3),
        crate::repos::projections::rebuild_after_recovery(&f.db, run),
    )
    .await??;
    assert_eq!(
        before,
        progress().await?,
        "startup must not advance or acknowledge a progress revision"
    );
    let owned:(i64,i64)=sqlx::query_as("SELECT count(*),count(DISTINCT xmin::text) FROM public.publication_guards
        WHERE store_id=$1 AND ((relation IN ('control_run_summaries','control_run_state_projections') AND identity=$2
        AND facts->>'run_id'=$2) OR (relation='control_runtime_health_summary' AND identity='1'))")
        .bind(&f.id).bind(&key).fetch_one(&f.pg).await?;
    assert_eq!(owned, (3, 1));
    let image = crate::repos::projections::find_run_projection(&f.db, &key)
        .await?
        .context("missing startup summary")?;
    assert!(!image.projection_lag);
    drop(held);
    shutdown(&f.db).await;
    f.db = connect(&f.url).await?;
    crate::pg_fixture::require_owner(&f.db, f.pg.clone()).await?;
    session_store::flush_execution(&f.db).await?;
    let count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM run_summaries s JOIN run_state_projections p USING(run_id)
        WHERE s.run_id=$1 AND forge.field(p.run_state_json,'$.status')=s.status",
    )
    .bind(&key)
    .fetch_one(&f.db)
    .await?;
    assert_eq!(count, 1);
    f.close().await
}

#[tokio::test]
#[ignore = "isolated PostgreSQL"]
async fn ordinary_progress_materializes_and_acknowledges_only_its_revision() -> Result<()> {
    let mut f = Fixture::provision(false, false, true).await?;
    let run = f.run.id;
    let key = run.to_string();
    let owner = session_store::get(&f.db).unwrap();
    let mut held = Vec::new();
    for _ in 0..f.db.options().get_max_connections() {
        held.push(f.db.acquire().await?);
    }
    let before: i64 = sqlx::query_scalar(
        "SELECT revision FROM public.run_progress WHERE store_id=$1 AND run_id=$2",
    )
    .bind(&f.id)
    .bind(&key)
    .fetch_one(&f.pg)
    .await?;
    tokio::time::timeout(Duration::from_secs(3), async {
        assert!(progress::publish(&f.db, run).await?);
        progress::flush(&f.db, &owner).await?;
        anyhow::Ok(())
    })
    .await??;
    let cut:(i64,i64,bool)=sqlx::query_as(
        "SELECT count(*),COUNT(DISTINCT stamp),bool_and(valid) FROM (
             SELECT xmin::text AS stamp, revision=$3 AND revision=applied_revision AS valid
             FROM public.run_progress WHERE store_id=$1 AND run_id=$2
             UNION ALL SELECT xmin::text,facts->>'run_id'=$2 FROM public.publication_guards WHERE store_id=$1
               AND identity=$2 AND relation IN ('control_run_summaries','control_run_state_projections')
             UNION ALL SELECT xmin::text,identity='1' FROM public.publication_guards WHERE store_id=$1
               AND relation='control_runtime_health_summary') proof")
        .bind(&f.id).bind(&key).bind(before+1).fetch_one(&f.pg).await?;
    assert_eq!(cut, (4, 1, true));
    let stale = super::super::begin(&f.db).await?.unwrap();
    let error = readback::ordinary(stale, vec![(key.clone(), before)], true)
        .await
        .unwrap_err();
    assert_eq!(error.to_string(), "ordinary_progress_revision_changed");
    let still_same: bool = sqlx::query_scalar(
        "SELECT p.xmin=s.xmin AND p.applied_revision=p.revision
        FROM public.run_progress p JOIN public.publication_guards s
          ON s.store_id=p.store_id AND s.identity=p.run_id AND s.relation='control_run_summaries'
        WHERE p.store_id=$1 AND p.run_id=$2",
    )
    .bind(&f.id)
    .bind(&key)
    .fetch_one(&f.pg)
    .await?;
    assert!(
        still_same,
        "a stale revision must not replace the visible projection"
    );
    drop(held);
    shutdown(&f.db).await;
    f.db = connect(&f.url).await?;
    crate::pg_fixture::require_owner(&f.db, f.pg.clone()).await?;
    let reloaded: i64 = sqlx::query_scalar(
        "SELECT applied_revision FROM public.run_progress WHERE store_id=$1 AND run_id=$2",
    )
    .bind(&f.id)
    .bind(&key)
    .fetch_one(&f.pg)
    .await?;
    assert_eq!(reloaded, before + 1);
    f.close().await
}

#[tokio::test]
#[ignore = "isolated PostgreSQL"]
async fn p117_pg_gate_requires_approval_pin_after_proposal_publication() -> Result<()> {
    use crate::repos::{approvals, stages, workflow_outputs};
    use domain::approval::{Approval, ApprovalDecision};
    let mut f = Fixture::provision(false, false, true).await?;
    let mut stage = next_attempt(&f).await?;
    stage.stage_type = Some("manual_gate".into());
    stages::insert(&f.db, &stage).await?;
    let outputs = std::collections::BTreeMap::from([("proposal_current".into(), "reviewed".into())]);
    workflow_outputs::commit(&f.db, &workflow_outputs::CommitOutputs {
        run_id: f.run.id,
        stage_execution_id: &stage.id.to_string(),
        agent_execution_id: None,
        expected_generation: 0,
        idempotency_key: "p117-before-gate",
        inputs: &[],
        outputs: &outputs,
    }).await?;
    let (parent, claim, permit) = f.claim().await?.into_parts();
    let approval = Approval {
        id: domain::ids::ApprovalId::new(),
        run_id: f.run.id,
        stage_id: stage.stage_id.clone(),
        decision: ApprovalDecision::Requested,
        requested_at: Utc::now(),
        decided_at: None,
        expires_at: None,
        comment: None,
    };
    claim.owner.scope(with_parent(&parent, async {
        assert!(!stages::enter_claimed_gate(&f.db, &f.run, &stage, &approval).await?,
            "compact gate skipped the proposal pin");
        let mut tx = writer::begin_repository_transaction(&f.db, "approval.enter_manual_gate").await?;
        stages::update_status_tx(&mut tx, stage.id, domain::stage::StageStatus::WaitingApproval).await?;
        approvals::insert_tx(&mut tx, &approval).await?;
        tx.commit().await?;
        anyhow::Ok(())
    })).await?;
    drop(permit);
    let pin: (i64, i64) = sqlx::query_as(
        "SELECT generation,observed_generation FROM workflow_approval_versions WHERE approval_id=$1 AND run_id=$2",
    ).bind(approval.id.to_string()).bind(f.run.id.to_string()).fetch_one(&f.db).await?;
    assert_eq!(pin, (1, 1));
    f.close().await
}

#[tokio::test]
#[ignore = "isolated PostgreSQL"]
async fn manual_grant_commits_operator_receipts_and_wake_without_a_local_connection() -> Result<()>
{
    use crate::repos::{command_idempotency, command_journal::ApprovalGrant, stages};
    use domain::{
        approval::{Approval, ApprovalDecision},
        commands::{
            ApprovalResolutionDecision, CallerContext, Command, PrincipalClass, ResolveApprovalCmd,
        },
    };
    let mut f = Fixture::provision(false, false, true).await?;
    let (parent, claim, permit) = f.claim().await?.into_parts();
    let mut stage = next_attempt(&f).await?;
    stage.stage_type = Some("manual_gate".into());
    let approval = Approval {
        id: domain::ids::ApprovalId::new(),
        run_id: f.run.id,
        stage_id: stage.stage_id.clone(),
        decision: ApprovalDecision::Requested,
        requested_at: Utc::now(),
        decided_at: None,
        expires_at: None,
        comment: None,
    };
    let writer = writer::shared_writer_for(&f.db).await.unwrap();
    let mut held = Vec::new();
    for _ in 0..f.db.options().get_max_connections() {
        held.push(f.db.acquire().await?);
    }
    claim
        .owner
        .scope(with_parent(&parent, async {
            stages::insert(&f.db, &stage).await?;
            assert!(stages::enter_claimed_gate(&f.db, &f.run, &stage, &approval).await?);
            anyhow::Ok(())
        }))
        .await?;
    drop(permit);
    let req = uuid::Uuid::new_v4().to_string();
    let mut caller =
        CallerContext::graphql("operator", &PrincipalClass::Operator, "approveApproval");
    caller.request_id = Some(req.clone());
    caller.caller_class = Some("ui_operator".into());
    let command = ResolveApprovalCmd {
        approval_id: approval.id,
        run_id: f.run.id,
        stage_id: stage.stage_id.clone(),
        decision: ApprovalResolutionDecision::Approved,
        rationale: Some("checked".into()),
        request_id: Some(req.clone()),
        idempotency_key: None,
    };
    let mut body = serde_json::to_value(Command::ResolveApproval(command.clone()))?;
    body["ResolveApproval"]["rationale"] = "[REDACTED]".into();
    let payload = body.to_string();
    let journal = uuid::Uuid::new_v4().to_string();
    let hash = sha256_hex(
        format!(
            r#"{{"approval_id":"{}","command":"approvals.resolve","decision":"approve"}}"#,
            approval.id
        )
        .as_bytes(),
    );
    let cap = domain::provider::InvokeAgentCapacityConfig::default();
    let mut grant = ApprovalGrant {
        command: &command,
        caller: &caller,
        journal_id: &journal,
        payload_json: &payload,
        created_at: Utc::now(),
        at: Utc::now(),
        intent_hash: &hash,
        workflow: f.run.workflow_snapshot_json.as_deref().unwrap(),
        catalog: f.run.catalog_snapshot_json.as_deref().unwrap(),
        catalog_path: f.run.agent_catalog_yaml_path.as_deref(),
        policy_mode: "enforce",
        fixture_version: "fixture",
        capacity: &cap,
    };
    let key = f.run.id.to_string();
    let verify="SELECT COUNT(*) FROM public.publication_guards WHERE store_id=$1
        AND ((relation='control_command_journal' AND identity=$2) OR
        (relation='control_approvals' AND identity=$3 AND facts->>'decision'='granted')
        OR (relation IN ('control_command_idempotency','control_audit_log') AND facts->>'request_id'=$4))";
    let count = || {
        sqlx::query_scalar::<_, i64>(verify)
            .bind(&f.id)
            .bind(&journal)
            .bind(approval.id.to_string())
            .bind(&req)
            .fetch_one(&f.pg)
    };
    let mut stale = caller.clone();
    stale.principal_class = PrincipalClass::ReadOnlyOperator;
    grant.caller = &stale;
    assert!(!matches!(writer.grant_manual(&grant).await, Ok(Some(_))));
    grant.caller = &caller;
    let original = grant.catalog;
    grant.catalog = "{}";
    assert!(!matches!(writer.grant_manual(&grant).await, Ok(Some(_))));
    grant.catalog = original;
    let restore="UPDATE public.run_progress SET applied_revision=revision-$3 WHERE store_id=$1 AND run_id=$2";
    sqlx::query(restore)
        .bind(&f.id)
        .bind(&key)
        .bind(1_i64)
        .execute(&f.pg)
        .await?;
    assert!(!matches!(writer.grant_manual(&grant).await, Ok(Some(_))));
    sqlx::query(restore)
        .bind(&f.id)
        .bind(&key)
        .bind(0_i64)
        .execute(&f.pg)
        .await?;
    assert_eq!(count().await?, 0);
    let receipt = tokio::time::timeout(Duration::from_secs(3), writer.grant_manual(&grant))
        .await??
        .context("manual grant did not use PostgreSQL")?;
    assert_eq!(receipt.stage, stage.id);
    assert_eq!(count().await?, 4);
    let cut:(i64,i64,bool)=sqlx::query_as(
        "SELECT count(*), count(DISTINCT stamp),bool_and(valid) FROM (
         SELECT xmin::text AS stamp,CASE
          WHEN relation='control_command_journal' THEN facts->>'result_status'='completed'
          WHEN relation='control_command_idempotency' THEN facts->>'lease_state'='committed' AND
             (facts->>'outcome_json')::jsonb->>'advance_work_item_id'=$6
          WHEN relation IN ('control_approvals','approvals') THEN facts->>'decision'='granted'
          WHEN relation='control_audit_log' THEN facts->>'event_type'='approval_resolved'
          WHEN relation IN ('control_stage_executions','stage_executions','control_stage_summaries') THEN facts->>'status'='completed'
          ELSE facts->>'status'='running' END AS valid
         FROM public.publication_guards WHERE store_id=$1
            AND ((relation IN ('runs','control_runs','control_run_summaries') AND identity=$2)
              OR (relation IN ('stage_executions','control_stage_executions','control_stage_summaries') AND identity=$3)
              OR (relation IN ('control_approvals','approvals') AND identity=$4)
              OR (relation IN ('control_command_journal','control_command_idempotency','control_audit_log') AND facts->>'request_id'=$5))
         UNION ALL SELECT xmin::text,kind='advance_run' AND status='pending' AND run_id=$2
              FROM public.work_items WHERE store_id=$1 AND id=$6
         UNION ALL SELECT xmin::text,true FROM public.scheduler_reports WHERE store_id=$1 AND operation='command.ResolveApproval'
        ) s")
        .bind(&f.id).bind(&key).bind(stage.id.to_string()).bind(approval.id.to_string())
        .bind(&req).bind(&receipt.work_id).fetch_one(&f.pg).await?;
    assert_eq!(cut, (13, 1, true));
    let history = command_idempotency::operator_leases(
        &f.db,
        &caller.principal_id,
        &req,
        "approvals.resolve",
        &hash,
    )
    .await?;
    assert_eq!(history.committed.unwrap().request_id, req);
    assert!(!matches!(writer.grant_manual(&grant).await, Ok(Some(_))));
    assert_eq!(count().await?, 4);
    drop(held);
    shutdown(&f.db).await;
    f.db = connect(&f.url).await?;
    crate::pg_fixture::require_owner(&f.db, f.pg.clone()).await?;
    session_store::flush_execution(&f.db).await?;
    let saved:(String,String,i64,String,String,String)=sqlx::query_as(
        "SELECT r.status,a.decision,s.pending_approvals,j.result_status,l.lease_state,a.comment
        FROM runs r JOIN approvals a ON a.run_id=r.id JOIN run_summaries s ON s.run_id=r.id
        JOIN command_journal j ON j.run_id=r.id JOIN command_idempotency l ON l.request_id=j.request_id
        WHERE a.id=$1 AND j.id=$2")
        .bind(approval.id.to_string()).bind(&journal).fetch_one(&f.db).await?;
    assert_eq!(
        saved,
        (
            "running".into(),
            "granted".into(),
            0,
            "completed".into(),
            "committed".into(),
            "checked".into()
        )
    );
    shutdown(&f.db).await;
    Ok(())
}

#[tokio::test]
#[ignore = "isolated PostgreSQL"]
async fn versioned_artifacts_keep_their_stage_and_pin_across_a_progress_commit() -> Result<()> {
    use crate::repos::projections;
    let f = Fixture::provision(false, false, true).await?;
    let run = f.run.id;
    let key = run.to_string();
    let owner = session_store::get(&f.db).unwrap();
    let stage = f.run.current_state.as_deref().context("missing state")?;
    let mut tx = writer::begin_repository_transaction(&f.db, "artifacts.insert").await?;
    for (generation, pinned) in [(1_i64,1_i64),(2,0)] {
        sqlx::query("INSERT INTO artifacts(id,run_id,stage_id,agent_id,name,contract_id,format,
            file_path,checksum_sha256,size_bytes,provider,created_at,is_pinned)
            VALUES($1,$2,$3,'producer','proposal_review_alpha','review','json',$4, $5,2,'fixture',$6,$7)")
            .bind(uuid::Uuid::new_v4().to_string()).bind(&key).bind(stage)
            .bind(format!("chainworks://runs/{key}/workflow-outputs/{generation}/proposal_review_alpha"))
            .bind("b".repeat(64)).bind(Utc::now().to_rfc3339()).bind(pinned)
            .execute(&mut **tx).await?;
    }
    tx.commit().await?;
    let mut held = Vec::new();
    for _ in 0..f.db.options().get_max_connections() {
        held.push(f.db.acquire().await?);
    }
    // Paired delivery assigns its change position at commit. A publisher
    // must not insert the third artifact between taking the two-row snapshot
    // and assigning that position. A different run can still publish.
    let mut snapshot = super::super::begin(&f.db).await?.unwrap();
    let image = readback::readback(&mut snapshot, &key).await?.unwrap();
    assert_eq!(image[2]["artifact_noise"]["artifact_count"], 2);
    let mut publisher = f.pg.begin().await?;
    let probe = "SELECT pg_try_advisory_xact_lock(hashtextextended($1 || ':' || $2, 1))";
    let other: bool = sqlx::query_scalar(probe)
        .bind(&f.id).bind(RunId::new().to_string()).fetch_one(&mut *publisher).await?;
    assert!(other, "artifact delivery blocked an unrelated run");
    let entered: bool = sqlx::query_scalar(probe)
        .bind(&f.id).bind(&key).fetch_one(&mut *publisher).await?;
    assert!(!entered, "publication overtook a captured artifact projection");
    readback::finish(snapshot, vec![image], true).await?;
    let after: bool = sqlx::query_scalar(probe)
        .bind(&f.id).bind(&key).fetch_one(&mut *publisher).await?;
    assert!(after, "publication admission did not reopen after the checkpoint");
    publisher.rollback().await?;
    let result=tokio::time::timeout(Duration::from_secs(3),async {
        assert!(progress::publish(&f.db,run).await?);
        progress::flush(&f.db,&owner).await?;
        let rows=projections::list_artifacts_projection(&f.db,&key).await?;
        assert_eq!(rows.len(),2);
        assert!(rows[0].is_pinned && !rows[1].is_pinned);
        assert_eq!(rows[0].stage_id,stage);
        assert!(projections::list_report_metadata_projection(&f.db,&key).await?.is_empty());
        let cut:bool=sqlx::query_scalar(
            "SELECT p.xmin=n.xmin AND p.applied_revision=p.revision
                    AND n.facts @> jsonb_build_object('artifact_count',2,'archive_eligible_count',1,
                        'duplicate_candidate_count',1,'superseded_count',1)
                FROM public.run_progress p JOIN public.publication_guards n
                ON n.store_id=p.store_id AND n.identity=p.run_id AND n.relation='control_artifact_noise_summary'
                WHERE p.store_id=$1 AND p.run_id=$2")
              .bind(&f.id).bind(&key).fetch_one(&f.pg).await?;
        assert!(cut);
        anyhow::Ok(rows[0].id.clone())
    }).await;
    drop(held);
    let id=result.context("versioned artifacts waited for SQLite")??;
    session_store::flush_execution(&f.db).await?;
    assert_eq!(sqlx::query_scalar::<_,i64>("SELECT count(*) FROM artifact_index WHERE run_id=$1")
        .bind(&key).fetch_one(&f.db).await?,2);
    sqlx::query("UPDATE public.publication_guards SET facts=facts||jsonb_build_object('checksum_sha256',repeat('c',64))
                 WHERE store_id=$1 AND relation='control_artifacts' AND identity=$2")
        .bind(&f.id).bind(&id).execute(&f.pg).await?;
    assert!(projections::list_artifacts_projection(&f.db,&key).await.is_err());
    let tx=super::super::begin(&f.db).await?.unwrap();
    assert!(readback::rebuild(tx,run,true).await.is_err());
    f.close().await
}
