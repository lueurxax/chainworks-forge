//! REL005: native restore must work with actual DML-only runtime credentials.
use super::*;
use crate::repos::{
    review_source_access::{self as access, PolicyRule, Recipient},
    workflow_outputs::{self as outputs, CommitOutputs},
};
use crate::review_storage as storage;
use anyhow::{Context, Result};
use futures_util::FutureExt;
use sqlx::{
    postgres::{PgConnectOptions, PgPoolOptions},
    PgPool,
};
use std::{collections::BTreeMap, str::FromStr, sync::Arc};

async fn publish(
    pool: &PgPool,
    run: domain::ids::RunId,
    stage: &str,
    key: &str,
    name: &str,
    text: &str,
) -> Result<i64> {
    let generation = outputs::current_generation(pool, run).await?;
    outputs::commit(
        pool,
        &CommitOutputs {
            run_id: run,
            stage_execution_id: stage,
            agent_execution_id: None,
            expected_generation: generation,
            idempotency_key: key,
            inputs: &[],
            outputs: &BTreeMap::from([(name.into(), text.into())]),
        },
    )
    .await
}
async fn remove_history(admin: &PgPool, run: domain::ids::RunId) -> Result<()> {
    for query in [
        "DELETE FROM review_storage_decisions WHERE candidate_id IN (SELECT candidate_id FROM review_storage_candidates WHERE run_id=$1)",
        "DELETE FROM review_storage_outputs WHERE candidate_id IN (SELECT candidate_id FROM review_storage_candidates WHERE run_id=$1)",
        "DELETE FROM review_storage_candidates WHERE run_id=$1",
    ] {sqlx::query(query).bind(run.to_string()).execute(admin).await?;}
    Ok(())
}

#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn production_runtime_restore_requires_no_schema_create_and_preserves_admin_fixture_path(
) -> Result<()> {
    let server=crate::pg_fixture::server().await?;
    let owner=uuid::Uuid::new_v4();
    let base=(*server.connect_options()).clone().options([("chainworks.store_id",owner.to_string())]);
    let suffix=owner.simple().to_string();
    let db = format!("cw_rel005_{suffix}");
    let empty_db = format!("cw_rel005_empty_{suffix}");
    let runtime_role = format!("cw_rel005_rt_{suffix}");
    let backup_role = format!("cw_rel005_bk_{suffix}");
    let dir=tempfile::tempdir()?;
    let result=std::panic::AssertUnwindSafe(async {
        // Every identifier is generated from a fixed prefix and UUID hex. The
        // fixture owns both DBs/roles; no existing grants or schemas are changed.
        let create_roles=format!("CREATE ROLE {runtime_role} LOGIN NOINHERIT NOSUPERUSER NOCREATEDB NOCREATEROLE NOREPLICATION; CREATE ROLE {backup_role} LOGIN NOINHERIT NOSUPERUSER NOCREATEDB NOCREATEROLE NOREPLICATION");
        sqlx::raw_sql(sqlx::AssertSqlSafe(create_roles.as_str())).execute(&server).await?;
        for name in [&db,&empty_db]{
            let create=format!("CREATE DATABASE {name}");
            sqlx::raw_sql(sqlx::AssertSqlSafe(create.as_str())).execute(&server).await?;
        }
        let admin=PgPoolOptions::new().max_connections(4).connect_with(base.clone().database(&db)).await?;
        let empty_admin=PgPoolOptions::new().max_connections(4).connect_with(base.clone().database(&empty_db)).await?;
        storage::initialize_backend(&admin).await?;
        let tables = storage::backend::REVIEW_STORAGE_TABLES.join(",");
        let grants = format!("GRANT CONNECT,TEMPORARY ON DATABASE {db} TO {runtime_role},{backup_role};
            GRANT USAGE ON SCHEMA public TO {runtime_role},{backup_role};
            GRANT SELECT,INSERT,UPDATE,DELETE ON {tables} TO {runtime_role};
            GRANT EXECUTE ON FUNCTION public.commit_execution(text,text,bigint,text,jsonb) TO {runtime_role};
            GRANT SELECT ON {tables} TO {backup_role}");
        sqlx::raw_sql(sqlx::AssertSqlSafe(grants.as_str())).execute(&admin).await?;
        crate::session_store::relational::provision_isolated(&mut *admin.acquire().await?,&owner).await?;
        let (lease,anchor)=crate::session_store::lease::Lease::claim(&admin,owner).await?.context("missing owner")?;
        let runtime=lease.pool(4).connect_with(base.clone().database(&db).username(&runtime_role)).await?;
        let backup=lease.pool(2).connect_with(base.clone().database(&db).username(&backup_role)).await?;
        let objects=dir.path().join("objects");
        recovery::cold::prepare_objects(&objects).await?;
        let identity=recovery::cold::Owner::fresh(owner)?;
        crate::session_store::Execution::initialize(&admin,&identity).await?;
        let execution=crate::session_store::Execution::admit(runtime.clone(),owner,&objects).await?;
        let pool=execution.repositories(lease).await?;
        crate::writer::register_shared_writer(&pool,Arc::new(crate::writer::DbWriter::new(pool.clone()))).await?;
        let run=domain::ids::RunId::new();
        let idea=domain::ids::IdeaId::new().to_string();
        sqlx::query("INSERT INTO ideas(id,title,body,created_at) VALUES($1,'lifecycle','test','now')")
            .bind(&idea).execute(&pool).await?;
        sqlx::query("INSERT INTO runs(id,idea_id,workflow_id,workflow_title,workspace_root,artifact_root,started_at)
           VALUES($1,$2,'review_storage','review_storage','unused','unused','now')")
            .bind(run.to_string()).bind(idea).execute(&pool).await?;
        let (create,temp,superuser):(bool,bool,bool)=sqlx::query_as("SELECT has_schema_privilege(current_user,'public','CREATE'),has_database_privilege(current_user,current_database(),'TEMP'),(SELECT rolsuper FROM pg_roles WHERE rolname=current_user)").fetch_one(&runtime).await?;
        assert_eq!((create,temp,superuser),(false,true,false));
        let backup_create:bool=sqlx::query_scalar("SELECT has_schema_privilege(current_user,'public','CREATE')").fetch_one(&backup).await?;
        assert!(!backup_create);
        let ddl=sqlx::query("CREATE TABLE IF NOT EXISTS public.review_storage_candidates(candidate_id TEXT)").execute(&runtime).await.unwrap_err();
        assert_eq!(ddl.as_database_error().and_then(|e|e.code()).as_deref(),Some("42501"));
        eprintln!("runtime_schema_create={create}; database_temp={temp}; existing_table_ddl_sqlstate=42501");
        storage::verify_backend(&runtime).await?;
        storage::install_verified_backend(&pool,runtime.clone()).await?;
        let backup_pg=backup.clone();
        storage::backend::register_native_backup_loader(&pool,Arc::new(move||{let pool=backup_pg.clone();Box::pin(async move{Ok(storage::backend::BackupSession{pool,native:true})})})).await?;
        crate::pg_fixture::require_route(&pool,run,1,storage::POSTGRES_BACKEND).await?;
        let stage=domain::ids::StageExecutionId::new().to_string();
        sqlx::query("INSERT INTO stage_executions(id,run_id,stage_id,label,status,started_at) VALUES($1,$2,'review','review','running','now')").bind(&stage).bind(run.to_string()).execute(&pool).await?;
        assert_eq!(publish(&pool,run,&stage,"a","proposal_review_a","native runtime backup A").await?,1);
        let root=owned_root(&pool,"backups").await?;
        let window=recovery::begin_backup(&pool,&root.join(uuid::Uuid::new_v4().to_string())).await?;
        recovery::complete_backup(&pool,&window).await?;
        let denied=Recipient::Principal{run_id:run,principal_id:"revoked-after-backup".into()};
        access::configure(&pool,run,0,&[PolicyRule{recipient:denied.clone(),source_name:"proposal_review_a".into(),allowed:false}]).await?;
        assert_eq!(publish(&pool,run,&stage,"b","proposal_review_b","native runtime archived B").await?,2);
        let event:i64=sqlx::query_scalar("SELECT event_id FROM review_storage_acceptances WHERE run_id=$1 AND generation=2").bind(run.to_string()).fetch_one(&pool).await?;
        archive_accepted_event(&pool,event).await?;
        let archive=dir.path().join("independent");
        let point=recovery::cold::seal_owned(&pool,&archive,None).await?;
        remove_history(&admin,run).await?;
        let before=storage::route(&pool,run).await?;
        assert!(restore_last_verified_expected(&pool,&uuid::Uuid::new_v4().to_string()).await.is_err());
        assert_eq!(storage::route(&pool,run).await?,before,"wrong expected point cannot fence a healthy route");
        let restored=restore_last_verified_expected(&pool,&window.backup_id).await;
        eprintln!("restricted runtime operator restore result={restored:?}");
        let complete=restored.context("operator restore through actual DML-only runtime role")?;
        assert!(complete.is_empty());
        assert_eq!(outputs::current_generation(&pool,run).await?,2);
        assert_eq!(storage::route(&pool,run).await?.state,"active","complete restricted-role restore clears only its verified hold");
        let source=access::workflow_reference_at(&pool,run,"proposal_review_a",2).await?;
        assert!(access::authorize(&pool,&denied,&[source]).await.is_err(),"complete restore preserves post-backup policy");
        assert_eq!(publish(&pool,run,&stage,"c","proposal_review_c","unarchived C remains a gap").await?,3);
        remove_history(&admin,run).await?;
        let gaps=restore_last_verified_expected(&pool,&window.backup_id).await?;
        assert_eq!(gaps,vec![(run.to_string(),3)]);
        assert_eq!(outputs::current_generation(&pool,run).await?,3);
        let b=outputs::read_at(&pool,run,"proposal_review_b",3).await?.unwrap();
        assert_eq!((b.generation,b.content),(2,"native runtime archived B".into()));
        assert!(outputs::read_at(&pool,run,"proposal_review_c",3).await.is_err());
        assert_eq!(storage::route(&pool,run).await?.state,"held");
        let source=access::workflow_reference_at(&pool,run,"proposal_review_a",3).await?;
        assert!(access::authorize(&pool,&denied,&[source]).await.is_err(),"restoring cannot revert post-backup revocation");
        let last:String=sqlx::query_scalar("SELECT backup_id FROM review_storage_last_verified_backup WHERE singleton=1").fetch_one(&pool).await?;
        assert_eq!(last,window.backup_id);
        // The separately invoked admin/fixture helper still creates an empty
        // target schema; production operator paths never receive that target.
        let empty_before:bool=sqlx::query_scalar("SELECT to_regclass('public.review_storage_candidates') IS NULL").fetch_one(&empty_admin).await?;
        assert!(empty_before);
        storage::initialize_backend(&empty_admin).await?;
        recovery::cold::Archive::new(&archive,&identity)?.recover(
            &empty_admin,&dir.path().join("new-objects"),&point.seal,&point.current).await?;
        let empty_body:Vec<u8>=sqlx::query_scalar("SELECT body FROM review_storage_outputs WHERE name='proposal_review_b'").fetch_one(&empty_admin).await?;
        assert_eq!(empty_body,b"native runtime archived B");
        // Missing administratively provisioned schema fails closed and cannot
        // silently invoke DDL or grant broader privileges to runtime/backup.
        sqlx::raw_sql("DROP TABLE public.review_storage_outputs").execute(&admin).await?;
        assert!(restore_last_verified_expected(&pool,&window.backup_id).await.is_err());
        let missing:bool=sqlx::query_scalar("SELECT to_regclass('public.review_storage_outputs') IS NULL").fetch_one(&admin).await?;
        assert!(missing,"runtime restore cannot recreate a missing persistent table");
        assert_eq!(storage::route(&pool,run).await?.state,"held");
        let runtime_create:bool=sqlx::query_scalar("SELECT has_schema_privilege(current_user,'public','CREATE')").fetch_one(&runtime).await?;
        assert!(!runtime_create);
        pool.close().await;
        drop(anchor);
        runtime.close().await;backup.close().await;admin.close().await;empty_admin.close().await;
        Ok::<(),anyhow::Error>(())
    }).catch_unwind().await;
    let cleanup = async {
        for name in [&db, &empty_db] {
            let drop_db = format!("DROP DATABASE IF EXISTS {name} WITH (FORCE)");
            sqlx::raw_sql(sqlx::AssertSqlSafe(drop_db.as_str()))
                .execute(&server)
                .await?;
        }
        let drop_roles = format!("DROP ROLE IF EXISTS {runtime_role},{backup_role}");
        sqlx::raw_sql(sqlx::AssertSqlSafe(drop_roles.as_str()))
            .execute(&server)
            .await?;
        Ok::<(), anyhow::Error>(())
    }
    .await;
    server.close().await;
    drop(dir);
    cleanup.context("remove only REL005-owned fixture DBs and roles")?;
    match result {
        Ok(result) => result,
        Err(panic) => std::panic::resume_unwind(panic),
    }
}

#[path = "lifecycle_epoch_recovery_tests.rs"]
mod epoch_recovery;
