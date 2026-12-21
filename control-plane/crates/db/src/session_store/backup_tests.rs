use super::*;
use crate::review_storage;
use crate::review_storage::recovery::cold::continuous;
use crate::session_store::Execution;
use sqlx::postgres::PgPoolOptions;
use std::sync::Arc;

#[path = "backup/cold_tests.rs"]
mod cold;

async fn seed_sessions(pg: &PgPool, id: &str) -> Result<()> {
    let mut tx = pg.begin().await?;
    for insert in [
        "INSERT INTO public.session_lineages_legacy VALUES($1,'legacy','run','stage','agent','new',NULL,'2026-12-10T00:00:00Z')",
        "INSERT INTO public.session_lineages VALUES($1,'lineage','run','agent','logical-lineage','run',NULL,'generation','2026-12-10T00:00:01Z',NULL)",
        "INSERT INTO public.session_generations(store_id,id,lineage_id,generation,invocation_owner_key,provider_session_id,binding_fingerprint,working_directory,workspace_mode,runtime_provider,runtime_model,status,created_at,latest_output_tokens)
         VALUES($1,'generation','lineage',1,'owner','provider-session','fingerprint','/isolated/work','isolated','codex','gpt-5','active','2026-12-10T00:00:02Z',912)",
        "INSERT INTO public.session_events VALUES($1,'event','lineage','generation','created','2026-12-10T00:00:03Z','{\"reason\":\"новая сессия\"}')",
        "INSERT INTO public.provider_sessions(store_id,provider_session_id,run_id,agent_execution_id,provider,lifecycle_state,created_at,updated_at)
         VALUES($1,'provider-session','run','execution','codex','live','2026-12-10T00:00:02Z','2026-12-10T00:00:04Z')",
        "INSERT INTO public.provider_cancellation_intents(store_id,provider_session_id,cancellation_epoch,intent_state,reason,requested_at_monotonic_ms,requested_at_wall_clock)
         VALUES($1,'provider-session',2,'requested','operator_cancel',54321,'2026-12-10T00:00:05Z')",
    ]{
        sqlx::query(insert).bind(id).execute(&mut *tx).await?;
    }
    tx.commit().await?;
    Ok(())
}

async fn isolated_databases(test: impl AsyncFnOnce(&PgPool, &PgPool) -> Result<()>) -> Result<()> {
    let admin = crate::pg_fixture::server().await?;
    let options = (*admin.connect_options()).clone();
    let mut created = vec![];
    let mut pools = vec![];
    let result = async {
        for label in ["source", "target"] {
            let name = format!("session_{label}_{}", uuid::Uuid::new_v4().simple());
            let create = format!("CREATE DATABASE {name}");
            sqlx::raw_sql(AssertSqlSafe(create.as_str()))
                .execute(&admin)
                .await?;
            created.push(name.clone());
            pools.push(
                PgPoolOptions::new()
                    .connect_with(options.clone().database(&name))
                    .await?,
            );
        }
        test(&pools[0], &pools[1]).await
    }
    .await;
    for pool in pools {
        pool.close().await;
    }
    for name in created {
        let drop = format!("DROP DATABASE {name}");
        sqlx::raw_sql(AssertSqlSafe(drop.as_str()))
            .execute(&admin)
            .await?;
    }
    result
}

#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn cold_execution_namespace_survives_loss_of_source_without_a_local_database() -> Result<()> {
    use crate::review_storage::recovery::cold as postgres;
    isolated_databases(async |source, target| {
        review_storage::initialize_backend(source).await?;
        review_storage::initialize_backend(target).await?;
        let id = uuid::Uuid::new_v4().to_string();
        let owner=native::Owner::fresh(id.parse()?)?;
        Execution::initialize(source,&owner).await?;
        sqlx::query("UPDATE public.execution_frontiers SET applied_seq=17 WHERE store_id=$1")
            .bind(&id).execute(source).await?;
        let dir = tempfile::tempdir()?;
        let root = dir.path().canonicalize()?;
        let (original, backup, restored) = (root.join("source"), root.join("backup"), root.join("restored"));
        tokio::fs::create_dir(&backup).await?;
        tokio::fs::create_dir(&original).await?;
        let session = review_storage::backend::BackupSession {pool: source.clone(), native: false};
        let run = uuid::Uuid::new_v4().to_string();
        seed_sessions(source, &id).await?;
        for update in [
            "UPDATE public.session_lineages_legacy SET run_id=$1 WHERE store_id=$2",
            "UPDATE public.session_lineages SET run_id=$1 WHERE store_id=$2",
            "UPDATE public.provider_sessions SET run_id=$1 WHERE store_id=$2",
        ] {
            sqlx::query(update).bind(&run).bind(&id).execute(source).await?;
        }
        let sessions = catalog::read_pg(&mut *source.acquire().await?, &id).await?;
        let state = serde_json::json!({"id":run,"idea_id":"idea","status":"running","current_state":"review"});
        for (relation, identity, facts) in [
            ("runs",run.as_str(),state.clone()), ("control_runs",&run,state),
            ("ideas","idea",serde_json::json!({"id":"idea","title":"Review","body":"Idea"})),
            ("review_source_access_policies",&run,serde_json::json!({"run_id":run,"version":0,"rules_json":null})),
        ] {
            sqlx::query("INSERT INTO public.publication_guards VALUES($1,$2,$3,$4::jsonb)")
                .bind(&id).bind(relation).bind(identity).bind(facts.to_string()).execute(source).await?;
        }
        let at = "2026-12-16T05:30:01Z";
        let receipt = crate::session_store::authority::advance::receipts::key("advance", 1, at)?;
        sqlx::query("INSERT INTO public.work_items
            (store_id,id,kind,payload_json,status,run_id,created_at,scheduled_at,attempt_count,queue_rowid)
            VALUES($1,'advance','advance_run','{}','completed',$4,$2,$2,1,$3)")
            .bind(&id).bind(at).bind(crate::session_store::authority::advance::FIRST).bind(&run)
            .execute(source).await?;
        let missing = postgres::capture(&session, &owner, &original, &backup).await.unwrap_err();
        assert_eq!(missing.to_string(), "missing_advance_receipt");
        sqlx::query("INSERT INTO public.work_item_completions
            (store_id,work_item_id,attempt_count,kind,run_id,completed_at,receipt_id)
            VALUES($1,'advance',1,'advance_run',$4,$2,$3)")
            .bind(&id).bind(at).bind(&receipt).bind(&run).execute(source).await?;
        let bytes = postgres::capture(&session, &owner, &original, &backup).await?;
        let hash = sha256_hex(&bytes);
        source.close().await;

        let foreign = native::Owner::fresh(uuid::Uuid::new_v4())?;
        assert!(postgres::restore(target, &foreign, &hash, &bytes, &backup, &restored).await.is_err());
        assert!(postgres::restore(target, &owner, &hash, &bytes[1..], &backup, &restored).await.is_err());
        let mut damaged: serde_json::Value = serde_json::from_slice(&bytes)?;
        damaged["execution"]["binding"]["frontier"][0] = 18.into();
        let corrupt = serde_json::to_vec(&damaged)?;
        assert!(postgres::restore(target, &owner, &sha256_hex(&corrupt), &corrupt, &backup, &restored).await.is_err());
        assert_eq!(sqlx::query_scalar::<_, i64>("SELECT count(*) FROM public.session_stores")
            .fetch_one(target).await?, 0);
        postgres::restore(target, &owner, &hash, &bytes, &backup, &restored).await?;
        postgres::restore(target, &owner, &hash, &bytes, &backup, &restored).await?;
        let reader = review_storage::backend::BackupSession {pool: target.clone(), native: false};
        let copy = root.join("copy");
        tokio::fs::create_dir(&copy).await?;
        assert_eq!(postgres::capture(&reader, &owner, &restored, &copy).await?, bytes);
        assert_eq!(catalog::read_pg(&mut *target.acquire().await?, &id).await?, sessions);
        use crate::session_store::Execution;
        use domain::session::{SessionEvent,SessionEventType,SessionGenerationStatus};
        let execution=Execution::open(target.clone(), &owner, &restored).await?;
        let intents=execution.unassigned_cancellations().await?;
        assert_eq!(intents.len(),1);
        assert_eq!(intents[0].reason,"operator_cancel");
        assert_eq!(intents[0].cancellation_epoch,2);
        let provider="provider-session";
        assert!(!execution.hold_identity_ambiguous(provider,1).await?);
        assert!(execution.hold_identity_ambiguous(provider,2).await?);
        assert!(!execution.hold_identity_ambiguous(provider,2).await?);
        let event=SessionEvent{
            id:"closed".into(),lineage_id:"lineage".into(),generation_id:"generation".into(),
            event_type:SessionEventType::Closed,recorded_at:chrono::Utc::now(),details_json:None
        };
        let close=|| execution.finish_generation(&event,SessionGenerationStatus::Closed,"cancelled");
        let (one,two) = tokio::join!(close(),close());
        assert_ne!(one?,two?);
        drop(execution);
        let execution=Execution::open(target.clone(), &owner, &restored).await?;
        assert!(execution.unassigned_cancellations().await?.is_empty());
        let holds=execution.identity_holds(&run).await?;
        assert_eq!(holds.len(),1);
        assert_eq!(holds[0].cancellation_epoch,Some(2));
        assert_eq!(holds[0].held_reason.as_deref(),Some("operator_cancel"));
        let g=execution.generation("generation").await?.unwrap();
        assert_eq!(g.status,SessionGenerationStatus::Closed);
        assert_eq!(g.end_reason.as_deref(),Some("cancelled"));
        assert_eq!(sqlx::query_scalar::<_,i64>("SELECT count(*) FROM public.session_events
            WHERE store_id=$1 AND event_type='closed'").bind(&id).fetch_one(target).await?,1);
        assert!(execution.active_generation("lineage").await?.is_none());
        sqlx::query("UPDATE public.execution_frontiers SET applied_seq=18 WHERE store_id=$1")
            .bind(&id).execute(target).await?;
        assert!(postgres::restore(target, &owner, &hash, &bytes, &backup, &restored).await.is_err());
        assert_eq!(sqlx::query_scalar::<_, i64>("SELECT applied_seq FROM public.execution_frontiers WHERE store_id=$1")
            .bind(&id).fetch_one(target).await?, 18);
        Ok(())
    }).await
}

async fn stream() -> Result<(PgPool, uuid::Uuid, std::path::PathBuf)> {
    let repository = crate::pg_fixture::registered("").await?;
    let root = crate::session_store::connection::objects(&repository)?;
    let owner =
        crate::session_store::connection::identity(&mut *repository.acquire().await?).await?;
    let archive = root.parent().unwrap().join("execution-archive");
    Ok((repository, owner.parse()?, archive))
}

#[tokio::test]
async fn continuous_requires_a_receipt_before_export() -> Result<()> {
    let (pool, _, _) = stream().await?;
    assert!(continuous::receipt(&pool).await.is_err());
    Ok(())
}

#[tokio::test]
async fn unchanged_full_image_refreshes_without_duplicate_seals() -> Result<()> {
    let (pool, owner, _) = stream().await?;
    let first = continuous::checkpoint(&pool).await?;
    assert_eq!(first.owner, owner);
    assert_eq!(first.seal.position(), 1);
    let next = continuous::checkpoint(&pool).await?;
    assert_eq!(first, next);
    assert_eq!(continuous::receipt(&pool).await?, first);
    Ok(())
}

#[tokio::test]
async fn published_intent_retains_age_on_restart() -> Result<()> {
    let (pool, id, _) = stream().await?;
    let point = continuous::checkpoint(&pool).await?;
    sqlx::query("UPDATE public.execution_archive_heads SET current_point=NULL,verified_at=NULL,
        pending_point=current_point,pending_since=clock_timestamp()-interval '12 seconds' WHERE store_id=$1")
        .bind(id.to_string()).execute(&pool).await?;
    let verified = continuous::start(&pool).await?;
    assert!(verified.elapsed() >= std::time::Duration::from_secs(12));
    assert_eq!(continuous::receipt(&pool).await?, point);
    Ok(())
}

#[tokio::test]
async fn archive_loss_cannot_create_an_unrelated_chain() -> Result<()> {
    let (pool, _, path) = stream().await?;
    continuous::checkpoint(&pool).await?;
    std::fs::rename(&path, path.with_extension("detached"))?;
    assert!(continuous::start(&pool).await.is_err());
    assert!(continuous::checkpoint(&pool).await.is_err());
    assert!(!path.exists());
    Ok(())
}

#[tokio::test]
async fn external_receipt_rejects_a_foreign_namespace() -> Result<()> {
    let (pool, id, _) = stream().await?;
    let mut point = continuous::checkpoint(&pool).await?;
    point.owner = uuid::Uuid::new_v4();
    sqlx::query("UPDATE public.execution_archive_heads SET current_point=$2 WHERE store_id=$1")
        .bind(id.to_string())
        .bind(sqlx::types::Json(point))
        .execute(&pool)
        .await?;
    assert!(continuous::receipt(&pool).await.is_err());
    assert!(continuous::start(&pool).await.is_err());
    Ok(())
}

#[tokio::test]
async fn unpublished_intent_does_not_restore_missing_marker() -> Result<()> {
    let (pool, id, path) = stream().await?;
    continuous::checkpoint(&pool).await?;
    let marker = path.join("last_verified_backup");
    std::fs::rename(&marker, marker.with_extension("unpublished"))?;
    sqlx::query(
        "UPDATE public.execution_archive_heads SET current_point=NULL,verified_at=NULL,
        pending_point=current_point,pending_since=verified_at WHERE store_id=$1",
    )
    .bind(id.to_string())
    .execute(&pool)
    .await?;
    assert!(continuous::receipt(&pool).await.is_err());
    assert!(!marker.exists());
    assert_eq!(continuous::checkpoint(&pool).await?.seal.position(), 1);
    Ok(())
}

#[tokio::test]
async fn sealed_head_does_not_authorize_an_invented_witness() -> Result<()> {
    let (pool, id, _) = stream().await?;
    continuous::checkpoint(&pool).await?;
    sqlx::query("UPDATE public.execution_archive_heads
      SET current_point=jsonb_set(current_point,'{current,execution_sha256}',to_jsonb(repeat('0',64)))
      WHERE store_id=$1").bind(id.to_string()).execute(&pool).await?;
    assert!(continuous::receipt(&pool).await.is_err());
    assert!(continuous::start(&pool).await.is_err());
    assert!(continuous::checkpoint(&pool).await.is_err());
    Ok(())
}
