use super::*;
use crate::review_storage::recovery::cold;
use serde_json::json;

// Standalone operator transactions consult the same namespace setting as
// the authenticated daemon. Keep fixture administration on the original pool.
async fn scoped(pool:&PgPool,owner:&cold::Owner)->Result<PgPool> {
    Ok(sqlx::postgres::PgPoolOptions::new().connect_with(
        (*pool.connect_options()).clone().options([("chainworks.store_id", owner.id())])
    ).await?)
}

#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn fresh_postgres_start_requires_explicit_creation_and_persistent_identity() -> Result<()> {
    use crate::session_store::Execution;
    isolated_databases(async |source, target| {
        review_storage::initialize_backend(source).await?;
        review_storage::initialize_backend(target).await?;
        let dir = tempfile::tempdir()?;
        let root = dir.path().canonicalize()?;
        let owner = cold::Owner::fresh(uuid::Uuid::new_v4())?;
        assert!(Execution::open(scoped(source,&owner).await?,&owner, &root)
            .await
            .is_err());
        Execution::initialize(source, &owner).await?;
        assert!(Execution::initialize(source, &owner).await.is_err());
        assert!(Execution::open(scoped(target,&owner).await?,&owner, &root)
            .await
            .is_err());
        let first = Execution::open(scoped(source,&owner).await?,&owner, &root).await?;
        assert!(first.active_runs().await?.is_empty());
        // Queue the witness behind an actual uncommitted frontier change.
        // Its snapshot must include the change that released the barrier.
        let before = first.recovery_witness().await?;
        let mut pending = source.begin().await?;
        sqlx::query("SELECT pg_advisory_xact_lock_shared(hashtextextended($1,0))")
            .bind(owner.id()).execute(&mut *pending).await?;
        let token = uuid::Uuid::new_v4().simple().to_string();
        let change = sqlx::query("UPDATE public.execution_frontiers SET token=$2 WHERE store_id=$1")
            .bind(owner.id()).bind(&token).execute(&mut *pending).await?;
        assert_eq!(change.rows_affected(), 1);
        let release = async {
            tokio::time::timeout(std::time::Duration::from_secs(1), async {
                loop {
                    let blocked: bool = sqlx::query_scalar(
                        "SELECT EXISTS(SELECT FROM pg_locks WHERE locktype='advisory'
                         AND NOT granted AND pg_backend_pid()=ANY(pg_blocking_pids(pid)))")
                        .fetch_one(&mut *pending).await?;
                    if blocked {
                        break;
                    }
                    tokio::task::yield_now().await;
                }
                Ok::<_, anyhow::Error>(())
            }).await??;
            pending.commit().await?;
            Ok::<_, anyhow::Error>(())
        };
        let (cut, ()) = tokio::try_join!(first.recovery_witness(), release)?;
        assert_ne!(cut, before, "cold witness read the state preceding its barrier");
        assert_eq!(cut, first.recovery_witness().await?);
        use domain::commands::{CallerContext,Command,CreateIdeaCmd,PrincipalClass};
        use crate::repos::ideas::Creation;
        let mut caller=CallerContext::mcp("operator",&PrincipalClass::Operator,"ideas.create");
        let idea=domain::idea::Idea{
            id:domain::ids::IdeaId::new(),title:"Recovered".into(),body:"Immutable seed".into(),
            workspace_root_path:None,project_key:Some("test".into()),
            status:domain::idea::IdeaStatus::Draft,created_at:chrono::Utc::now(),archived_at:None,
        };
        let request=serde_json::to_string(&Command::CreateIdea(CreateIdeaCmd{
            title:idea.title.clone(),body:idea.body.clone(),workspace_root_path:None,project_key:idea.project_key.clone(),
        }))?;
        caller.mcp_idempotency_key=Some(uuid::Uuid::new_v4().to_string());
        caller.mcp_idempotency_request_hash=Some(sha256_hex(request.as_bytes()));
        let journal=uuid::Uuid::new_v4().to_string();
        let creation=Creation{idea:&idea,caller:&caller,journal_id:&journal,payload_json:&request,created_at:idea.created_at};
        let readonly=CallerContext::mcp("observer",&PrincipalClass::ReadOnlyOperator,"ideas.create");
        assert!(first.create_idea(&Creation{caller:&readonly,..creation}).await.is_err(),"read-only principal created an idea");
        // The witness included the concurrent token change, but taking a
        // witness cannot silently re-authorize a writer with the old token.
        assert!(first.create_idea(&creation).await.is_err());
        let first = Execution::open(scoped(source,&owner).await?, &owner, &root).await?;
        first.create_idea(&creation).await?;
        assert!(first.create_idea(&creation).await.is_err());
        assert_eq!(first.visible_ideas(None,false,"reader",|_|true).await?.len(),1);
        assert_eq!(
            sqlx::query_scalar::<_, String>(
                "SELECT facts->>'enabled'
            FROM public.publication_guards WHERE relation='control_review_storage_admission'"
            )
            .fetch_one(source)
            .await?,
            "0"
        );
        let objects = root.join("objects");
        tokio::fs::create_dir(&objects).await?;
        let restored = root.join("restored");
        let archive = root.join("archive");
        let session = review_storage::backend::BackupSession {
            pool: source.clone(),
            native: false,
        };
        let identity = crate::repos::execution_source_scopes::ProcessIdentity {
            pid: std::process::id(), uid: 501, parent_pid: 1, process_group_id: std::process::id(),
            start_seconds: 1_798_000_000, start_micros: 1, executable: std::env::current_exe()?,
        };
        let scope = uuid::Uuid::new_v4().to_string();
        sqlx::query("INSERT INTO public.execution_source_custody (store_id,scope_id,controller_epoch,
             controller_identity_json,lifetime_label,runtime_root,custody_key) VALUES($1,$2,$3,$4,$5,$6,$7)")
            .bind(owner.id()).bind(&scope).bind(uuid::Uuid::new_v4().to_string())
            .bind(serde_json::to_string(&identity)?).bind(uuid::Uuid::new_v4().to_string())
            .bind(format!("/private/tmp/cws-{}",uuid::Uuid::new_v4().simple())).bind([1u8;32].as_slice())
            .execute(source).await?;
        use crate::review_storage::search::admission::Target;
        assert!(!first.admission().await?.search_enabled);
        assert!(first.disable_admission(0, Target::Search).await?);
        assert!(!first.disable_admission(0, Target::Placement).await?);
        let disabled = first.admission().await?;
        assert_eq!(disabled.search_reason, "operator_disabled");
        assert!(!disabled.enabled && !disabled.search_enabled);
        let history = cold::Archive::new(&archive,&owner)?;
        let head = history.seal(&session,&objects,None).await?;
        let witness = first.recovery_witness().await?;
        history.recover(target,&restored,&head,&witness).await?;
        let recovered = Execution::open(scoped(target,&owner).await?,&owner, &restored).await?;
        assert_eq!(recovered.admission().await?, disabled);
        assert!(recovered.disable_admission(disabled.revision, Target::Placement).await?);
        assert!(recovered.create_idea(&creation).await.is_err());
        let visible=recovered.visible_ideas(Some(idea.id),false,"reader",|_|true).await?;
        assert_eq!(visible.len(),1);
        assert_eq!(visible[0].body,idea.body);
        assert_eq!(visible[0].project_key,idea.project_key);
        let old = recovered.start_source_recovery(identity.clone()).await?;
        let jobs = old.pending_creations().await?;
        assert_eq!(jobs.len(), 1);
        assert_eq!(jobs[0].scope_id, scope);
        let current = recovered.start_source_recovery(identity).await?;
        old.finish_creation_cleanup(&jobs[0], true).await?;
        let jobs = current.pending_creations().await?;
        assert_eq!(jobs.len(), 1, "superseded cleanup owner discarded a live obligation");
        current.finish_creation_cleanup(&jobs[0], true).await?;
        assert!(current.pending_creations().await?.is_empty());
        let stray = "INSERT INTO public.publication_guards(store_id,relation,identity,facts)
            VALUES($1,'review_storage_admission','1',jsonb_build_object(
                'singleton',1,'revision',$2::bigint,'search_enabled',1))";
        sqlx::query(stray).bind(owner.id()).bind(disabled.revision+1).execute(target).await?;
        assert!(recovered.recovery_witness().await.is_err(), "issued a witness for an ungranted search");
        assert!(Execution::open(scoped(target,&owner).await?,&owner, &restored).await.is_err());
        sqlx::query("DELETE FROM public.publication_guards WHERE store_id=$1
            AND relation='review_storage_admission'").bind(owner.id()).execute(target).await?;
        assert!(recovered.recovery_witness().await.is_ok());
        sqlx::query("DELETE FROM public.publication_guards WHERE store_id=$1
            AND relation='control_review_storage_admission'").bind(owner.id()).execute(target).await?;
        assert!(Execution::open(scoped(target,&owner).await?,&owner, &restored).await.is_err());
        sqlx::query("UPDATE public.session_stores SET import_sha256=repeat('a',64)")
            .execute(source)
            .await?;
        assert!(first.active_runs().await.is_err());
        assert!(Execution::open(scoped(source,&owner).await?,&owner, &root)
            .await
            .is_err());
        Ok(())
    })
    .await
}

async fn published(pg:&PgPool,owner:&cold::Owner,run:&str)->Result<()> {
    review_storage::initialize_backend(pg).await?;
    Execution::initialize(pg,owner).await?;
    let store=owner.id();
    sqlx::query("UPDATE public.execution_frontiers SET applied_seq=17 WHERE store_id=$1")
        .bind(store).execute(pg).await?;
    let rules = json!([{"recipient":{"kind":"principal","run_id":run,"principal_id":"reviewer"},
        "source_name":"proposal_review_a","allowed":false}])
    .to_string();
    let policy = json!({"run_id":run,"version":7,"rules_json":rules});
    let state =
        json!({"id":run,"idea_id":"idea","status":"waiting_approval","current_state":"review"});
    for (relation, identity, facts) in [
        ("runs", run, state.clone()),
        ("control_runs", run, state),
        (
            "ideas",
            "idea",
            json!({"id":"idea","title":"Review","body":"Idea"}),
        ),
        ("review_source_access_policies", run, policy.clone()),
        ("control_review_source_access_policies", run, policy),
        (
            "review_storage_routes",
            run,
            json!({"run_id":run,"epoch":1,"backend":"postgresql_v1","state":"active"}),
        ),
    ] {
        sqlx::query("INSERT INTO public.publication_guards VALUES($1,$2,$3,$4::jsonb)")
            .bind(store)
            .bind(relation)
            .bind(identity)
            .bind(facts.to_string())
            .execute(pg)
            .await?;
    }
    let body = b"ready";
    let hash = sha256_hex(body);
    let scope = format!("workflow-output:{run}/proposal_review_a");
    let manifest = json!({"schema_version":1,"run_id":run,"backend":"postgresql_v1",
        "expected_generation":0,"inputs":[],"absences":[],"remote_outputs":["proposal_review_a"],
        "outputs":{"proposal_review_a":{"access_scope_id":scope,"sha256":hash,"size_bytes":5,"mime_type":"text/plain"}}}).to_string();
    let seal = sha256_hex(manifest.as_bytes());
    let request = sha256_hex(b"request");
    sqlx::query(
        "INSERT INTO public.review_storage_candidates VALUES('accepted',$1,$4,$2,$3,1)",
    )
    .bind(run)
    .bind(&seal)
    .bind(&manifest)
    .bind(&request)
    .execute(pg)
    .await?;
    sqlx::query("INSERT INTO public.review_storage_outputs VALUES('accepted','proposal_review_a',$1,$2,5,'text/plain',$3)")
        .bind(&scope).bind(&hash).bind(body.as_slice()).execute(pg).await?;
    sqlx::query("INSERT INTO public.publication_candidates VALUES($1,'accepted',$2,1,0,'key',$5,$3,0,'accepted',$4,0)")
        .bind(store).bind(run).bind(&seal).bind(&manifest).bind(&request).execute(pg).await?;
    sqlx::query("INSERT INTO public.publication_acceptances VALUES($1,1,$2,1,'accepted',$3,$4,'{}',1,1)")
        .bind(store).bind(run).bind(&seal).bind(&request).execute(pg).await?;
    sqlx::query("INSERT INTO public.publication_locations VALUES($1,$2,'proposal_review_a',1,'accepted',$3,$4,5,'text/plain')")
        .bind(store).bind(run).bind(&scope).bind(&hash).execute(pg).await?;
    sqlx::query("INSERT INTO public.workflow_output_generations VALUES($1,$2,1,'stage',NULL,0,'[]','key',$3,'2026-12-16T04:30:00Z')")
        .bind(store).bind(run).bind(&request).execute(pg).await?;
    sqlx::query("INSERT INTO public.workflow_output_versions VALUES($1,$2,1,'proposal_review_a',$3,NULL,NULL)")
        .bind(store).bind(run).bind(&hash).execute(pg).await?;
    sqlx::query("INSERT INTO public.workflow_output_objects VALUES($1,$2,5,NULL),($1,$3,6,NULL)")
        .bind(store)
        .bind(&hash)
        .bind(sha256_hex(b"report"))
        .execute(pg)
        .await?;
    sqlx::query("INSERT INTO public.workflow_diagnostics VALUES($1,'artifact',$2)")
        .bind(store)
        .bind(sha256_hex(b"report"))
        .execute(pg)
        .await?;
    Ok(())
}

#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn cold_publication_restores_pinned_bytes_and_denials_without_any_local_database(
) -> Result<()> {
    isolated_databases(async |source, target| {
        let temp = tempfile::tempdir()?;
        let root = temp.path().canonicalize()?;
        let objects = root.join("source");
        let backup = root.join("backup");
        let destination = root.join("restored");
        let owner=cold::Owner::fresh(uuid::Uuid::new_v4())?;
        let store=owner.id().to_owned();
        let run=uuid::Uuid::new_v4().to_string();
        published(source,&owner,&run).await?;
        review_storage::initialize_backend(target).await?;
        tokio::fs::create_dir_all(&objects).await?;
        tokio::fs::create_dir_all(&backup).await?;
        let hash = sha256_hex(b"report");
        let session = review_storage::backend::BackupSession {
            pool: source.clone(),
            native: false,
        };
        assert!(cold::capture(&session, &owner, &objects, &backup)
            .await
            .is_err());
        tokio::fs::write(objects.join(&hash), b"report").await?;
        sqlx::query(
            "INSERT INTO public.publication_candidates
          SELECT store_id,'preparing',run_id,route_epoch,expected_generation,'other','new-request',
                 manifest_hash,123456,'prepared',manifest_json,0 FROM public.publication_candidates
          WHERE store_id=$1 AND candidate_id='accepted'",
        )
        .bind(&store)
        .execute(source)
        .await?;
        assert!(
            cold::capture(&session, &owner, &objects, &backup)
                .await
                .is_err(),
            "cannot seal a prepared candidate without its independent bytes"
        );
        sqlx::query(
            "INSERT INTO public.review_storage_candidates
          SELECT 'preparing',run_id,'new-request',manifest_hash,manifest_json,created_at
          FROM public.review_storage_candidates WHERE candidate_id='accepted'",
        )
        .execute(source)
        .await?;
        sqlx::query(
            "INSERT INTO public.review_storage_outputs
          SELECT 'preparing',name,access_scope_id,sha256,size_bytes,mime_type,body
          FROM public.review_storage_outputs WHERE candidate_id='accepted'",
        )
        .execute(source)
        .await?;
        let sealed = cold::capture(&session, &owner, &objects, &backup).await?;
        let expected = sha256_hex(&sealed);
        source.close().await;
        tokio::fs::remove_file(objects.join(&hash)).await?;
        for (relation, field, unexpected) in [
            ("control_runs", "status", "completed"),
            ("review_storage_routes", "backend", "sqlite_indexed_v1"),
        ] {
            let mut corrupted: serde_json::Value = serde_json::from_slice(&sealed)?;
            let rows = corrupted["execution"]["tables"]["publication_guards"]
                .as_array_mut()
                .unwrap();
            let guard = rows.iter_mut().find(|r| r["relation"] == relation).unwrap();
            guard["facts"][field] = unexpected.into();
            let bytes = serde_json::to_vec(&corrupted)?;
            let err = cold::restore(
                target,
                &owner,
                &sha256_hex(&bytes),
                &bytes,
                &backup,
                &destination,
            )
            .await
            .expect_err("replaced control guard");
            assert_eq!(err.to_string(), "cold_control_guard_mismatch");
        }
        let mut tampered: serde_json::Value = serde_json::from_slice(&sealed)?;
        tampered["execution"]["tables"]["publication_guards"]
            .as_array_mut()
            .unwrap()
            .retain(|r| r["relation"] != "control_review_source_access_policies");
        let changed = serde_json::to_vec(&tampered)?;
        assert!(cold::restore(
            target,
            &owner,
            &sha256_hex(&changed),
            &changed,
            &backup,
            &destination
        )
        .await
        .is_err());
        let count = |pg: PgPool| async move {
            sqlx::query_scalar::<_, i64>(
                "SELECT (SELECT COUNT(*) FROM public.session_stores)
                 + (SELECT COUNT(*) FROM public.review_storage_outputs)",
            )
            .fetch_one(&pg)
            .await
        };
        assert_eq!(count(target.clone()).await?, 0);
        for (field, replacement) in [
            ("idempotency_key", json!("other-key")),
            ("request_hash", json!("other-request")),
            ("base_generation", json!(1)),
        ] {
            let mut corrupted: serde_json::Value = serde_json::from_slice(&sealed)?;
            corrupted["execution"]["tables"]["workflow_output_generations"][0][field] = replacement;
            let bytes = serde_json::to_vec(&corrupted)?;
            let err = cold::restore(
                target,
                &owner,
                &sha256_hex(&bytes),
                &bytes,
                &backup,
                &destination,
            )
            .await
            .expect_err("rehashed generation substitution");
            assert_eq!(err.to_string(), "publication_generation_mismatch");
            assert_eq!(count(target.clone()).await?, 0);
        }
        let object = backup.join("workflow-objects").join(&hash);
        tokio::fs::write(&object, b"broken").await?;
        assert!(
            cold::restore(target, &owner, &expected, &sealed, &backup, &destination)
                .await
                .is_err()
        );
        assert_eq!(count(target.clone()).await?, 0);
        tokio::fs::write(&object, b"report").await?;
        for _ in 0..2 {
            cold::restore(target, &owner, &expected, &sealed, &backup, &destination).await?;
        }
        assert_eq!(count(target.clone()).await?, 3);
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT count(*) FROM public.publication_acceptances")
                .fetch_one(target)
                .await?,
            1
        );
        assert_eq!(
            sqlx::query_scalar::<_, Vec<u8>>(
                "SELECT o.body FROM public.review_storage_outputs o
             JOIN public.publication_candidates c USING(candidate_id)
             WHERE c.state='prepared' AND c.candidate_id='preparing' AND c.store_id=$1"
            )
            .bind(&store)
            .fetch_one(target)
            .await?,
            b"ready"
        );
        let (version, rules): (i64,String) = sqlx::query_as(
            "SELECT (facts->>'version')::BIGINT, facts->>'rules_json' FROM public.publication_guards
             WHERE store_id=$1 AND relation='review_source_access_policies' AND identity=$2")
            .bind(&store).bind(&run).fetch_one(target).await?;
        assert_eq!(version, 7);
        let policy: Vec<crate::repos::review_source_access::PolicyRule> =
            serde_json::from_str(&rules)?;
        assert_eq!(policy.len(), 1);
        assert!(!policy[0].allowed);
        assert_eq!(policy[0].source_name, "proposal_review_a");
        assert_eq!(
            sqlx::query_scalar::<_, Vec<u8>>("SELECT body FROM public.review_storage_outputs")
                .fetch_one(target)
                .await?,
            b"ready"
        );
        assert_eq!(tokio::fs::read(destination.join(&hash)).await?, b"report");
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn cold_archive_rejects_an_old_grant_a_missing_link_and_a_conflicting_writer() -> Result<()> {
    use crate::repos::review_source_access::{PolicyRule, Recipient};
    use crate::session_store::Execution;
    use std::os::unix::fs::symlink;
    isolated_databases(async |source, target| {
        let temp = tempfile::tempdir()?;
        let root = temp.path().canonicalize()?;
        let objects = root.join("source");
        let archive = root.join("archive");
        let destination = root.join("restored");
        let owner=cold::Owner::fresh(uuid::Uuid::new_v4())?;
        let store=owner.id().to_owned();
        let run=uuid::Uuid::new_v4().to_string();
        published(source,&owner,&run).await?;
        review_storage::initialize_backend(target).await?;
        tokio::fs::create_dir(&objects).await?;
        let object = objects.join(sha256_hex(b"report"));
        tokio::fs::write(&object, b"report").await?;
        let session = review_storage::backend::BackupSession {
            pool: source.clone(),
            native: false,
        };
        let live = Execution::open(scoped(source,&owner).await?,&owner, &objects).await?;
        let id = run.parse()?;
        let allow = PolicyRule {
            recipient: Recipient::Principal {
                run_id: id,
                principal_id: "reader".into(),
            },
            source_name: "proposal_review_a".into(),
            allowed: true,
        };
        let deny = PolicyRule {
            allowed: false,
            ..allow.clone()
        };
        assert_eq!(live.configure(id, 7, &[allow]).await?, 8);
        let history = cold::Archive::new(&archive, &owner)?;
        // Stop the archive exactly as the read transaction gives back its
        // connection. An ordinary writer must still be excluded during copy
        // and rehearsal. The native backup profile owns exactly two slots.
        let copied = Arc::new(tokio::sync::Notify::new());
        let release = Arc::new(tokio::sync::Notify::new());
        let pool = PgPoolOptions::new().max_connections(2).after_release({
            let entered = copied.clone();
            let proceed = release.clone();
            let first = Arc::new(std::sync::atomic::AtomicBool::new(true));
            move |_, _| {
                let entered = entered.clone();
                let proceed = proceed.clone();
                let pause = first.swap(false, std::sync::atomic::Ordering::SeqCst);
                Box::pin(async move {
                    if pause {
                        entered.notify_one();
                        proceed.notified().await;
                    }
                    Ok(true)
                })
            }
        }).connect_lazy_with((*source.connect_options()).clone());
        let isolated = review_storage::backend::BackupSession { pool: pool.clone(), native: false };
        let writer = async {
            sqlx::query_scalar::<_, bool>(
                "SELECT pg_try_advisory_xact_lock_shared(hashtextextended($1,0))")
                .bind(&store).fetch_one(source).await
        };
        let competing = async {
            tokio::time::timeout(std::time::Duration::from_secs(3), copied.notified()).await?;
            let allowed = writer.await;
            release.notify_one();
            Ok::<_, anyhow::Error>(allowed?)
        };
        let (first, admitted) = tokio::try_join!(history.seal(&isolated, &objects, None), competing)?;
        pool.close().await;
        assert!(!admitted, "backup released execution writes before object verification");
        assert!(sqlx::query_scalar::<_, bool>(
            "SELECT pg_try_advisory_xact_lock_shared(hashtextextended($1,0))")
            .bind(&store).fetch_one(source).await?);
        let head = archive.join("last_verified_backup");
        let original = tokio::fs::read(&head).await?;
        assert_eq!(live.configure(id, 8, &[deny]).await?, 9);
        let current = live.recovery_witness().await?;
        // Valid old archive and matching old pointer cannot authorize recovery.
        assert_eq!(
            history
                .recover(target, &destination, &first, &current)
                .await
                .unwrap_err()
                .to_string(),
            "cold_authority_reconciliation_required"
        );
        tokio::fs::write(&object, b"damage").await?;
        assert!(history
            .seal(&session, &objects, Some(&first))
            .await
            .is_err());
        assert_eq!(tokio::fs::read(&head).await?, original);
        tokio::fs::write(&object, b"report").await?;
        let seal = || history.seal(&session, &objects, Some(&first));
        let second = match tokio::join!(seal(), seal()) {
            (Ok(won), Err(error)) | (Err(error), Ok(won)) => {
                assert!(matches!(
                    error.to_string().as_str(),
                    "archive_busy" | "archive_head_changed"
                ));
                won
            }
            other => anyhow::bail!("expected exactly one archive winner: {other:?}"),
        };
        assert_eq!(
            seal().await.unwrap_err().to_string(),
            "archive_head_changed"
        );
        let source_archive=live.maintain_publications(&session).await?;
        assert_eq!((source_archive.archives_attempted,source_archive.archives_completed),(1,1));
        let current=live.recovery_witness().await?;
        let last = history.seal(&session, &objects, Some(&second)).await?;
        assert_eq!(
            (first.position(), second.position(), last.position()),
            (1, 2, 3)
        );
        history.check_live_history(&last, &second).await?;
        let saved = tokio::fs::read(&head).await?;
        assert_ne!(saved, original);
        drop(live);
        source.close().await;
        tokio::fs::remove_file(&object).await?;
        tokio::fs::write(&head, &original).await?;
        assert!(history
            .recover(target, &destination, &last, &current)
            .await
            .is_err());
        tokio::fs::write(&head, &saved).await?;
        let link = archive.join(second.sha256());
        let moved = root.join("moved");
        tokio::fs::rename(&link, &moved).await?;
        assert!(history
            .recover(target, &destination, &last, &current)
            .await
            .is_err());
        symlink(&moved, &link)?;
        assert!(history
            .recover(target, &destination, &last, &current)
            .await
            .is_err());
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM public.session_stores")
                .fetch_one(target)
                .await?,
            0
        );
        tokio::fs::remove_file(&link).await?;
        tokio::fs::rename(&moved, &link).await?;
        history
            .recover(target, &destination, &last, &current)
            .await?;
        history
            .recover(target, &destination, &last, &current)
            .await?;
        assert_eq!(
            tokio::fs::read(destination.join(sha256_hex(b"report"))).await?,
            b"report"
        );
        let rules: (i64,String) = sqlx::query_as(
            "SELECT (facts->>'version')::BIGINT, facts->>'rules_json' FROM public.publication_guards
             WHERE store_id=$1 AND relation='review_source_access_policies' AND identity=$2")
            .bind(&store).bind(&run).fetch_one(target).await?;
        // The source is closed and its object file has gone. A live target
        // must never use it for the archive or silently elevate its role.
        let restored = Execution::open(scoped(target,&owner).await?,&owner, &destination).await?;
        let pending:bool=sqlx::query_scalar("SELECT archive_path IS NULL AND verified_at_ms IS NULL
            AND manifest_hash IS NULL AND next_attempt_ms=0 FROM public.review_storage_event_archives
            WHERE store_id=$1 AND event_id=1").bind(&store).fetch_one(target).await?;
        assert!(pending,"cold restore retained an untrusted source path");
        let missing=restored.maintain_publications(&session).await?;
        assert_eq!((missing.archives_attempted,missing.archives_completed),(1,0));
        let backup=review_storage::backend::BackupSession{pool:target.clone(),native:false};
        tokio::time::sleep(std::time::Duration::from_millis(1001)).await;
        let done=restored.maintain_publications(&backup).await?;
        assert_eq!((done.archives_attempted,done.archives_completed),(1,1));
        drop(restored);
        let reopened=Execution::open(scoped(target,&owner).await?,&owner,&destination).await?;
        assert_eq!(reopened.maintain_publications(&backup).await?.archives_attempted,0);
        let path:String=sqlx::query_scalar("SELECT archive_path FROM public.review_storage_event_archives WHERE store_id=$1 AND event_id=1 AND verified_at_ms IS NOT NULL")
            .bind(&store).fetch_one(target).await?;
        assert!(std::path::Path::new(&path).starts_with(destination.join("review-archives")));
        assert!(tokio::fs::metadata(path).await?.is_file());
        assert_eq!(rules.0, 9);
        let rules: Vec<PolicyRule> = serde_json::from_str(&rules.1)?;
        assert_eq!(rules.len(), 1);
        assert!(!rules[0].allowed);
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn cold_pending_invocation_preserves_the_generation_before_a_retry() -> Result<()> {
    use crate::repos::artifact_contracts::ClaimedSession;
    use crate::repos::work_items::InvokeStart;
    use crate::{
        repos::{ideas::Creation, runs::Start, workflow_conflicts as metrics},
        session_store::{AdvanceBatch, Execution},
    };
    use domain::{
        commands::{CallerContext, Command, CreateIdeaCmd, PrincipalClass, StartRunCmd},
        idea::{Idea, IdeaStatus},
        run::Run,
    };
    use crate::work_item::{WorkItemKind, WorkItemStatus};
    use domain::agent::{AgentExecution, AgentExecutionRuntimeFacts};
    use domain::ids::AgentExecutionId;
    for name in ["proposal_review_alpha","ordinary_report"] {
    isolated_databases(async |source,target| {
        review_storage::initialize_backend(source).await?;
        review_storage::initialize_backend(target).await?;
        let dir=tempfile::tempdir()?;
        let root=dir.path().canonicalize()?;
        let owner=cold::Owner::fresh(uuid::Uuid::new_v4())?;
        Execution::initialize(source,&owner).await?;
        let first=Execution::open(scoped(source,&owner).await?,&owner,&root).await?;
        let agent=AgentExecutionId::new();
        let now=chrono::Utc::now();
        use crate::repos::audit_log::tests::make_entry as record;

        first.append_audit(&record("authorized","review")).await?;
        assert!(first.checkpoint_audit().await?);
        let audit=first.audit_health().await?;
        assert_eq!(audit.latest_checkpoint_seq,Some(1));
        let at=now;
        let objects=root.join("objects");
        tokio::fs::create_dir(&objects).await?;
        let idea=Idea{id:domain::ids::IdeaId::new(),title:"One".into(),body:"Immutable seed".into(),
            workspace_root_path:None,project_key:None,status:IdeaStatus::Draft,created_at:at,archived_at:None};
        let create=serde_json::to_string(&Command::CreateIdea(CreateIdeaCmd{
            title:idea.title.clone(),body:idea.body.clone(),workspace_root_path:None,project_key:None}))?;
        first.create_idea(&Creation{idea:&idea,caller:&CallerContext::mcp("operator",&PrincipalClass::Operator,"ideas.create"),
            journal_id:&uuid::Uuid::new_v4().to_string(),payload_json:&create,created_at:at}).await?;
        let id=domain::ids::RunId::new();
        let workflow=json!({"schema_version":1,
            "workflow":{"id":"wf","name":"Workflow","execution":{"artifact_transport":"versioned_api"}},
            "initial_state":"review","states":{"review":{"owner":"author","label":"Review",
                "run":{"sequence":[{"agent":"author","task":"review","inputs":[],"outputs":[name]}]},
                "transitions":[]}}}).to_string();
        let catalog=json!({"schema_version":1,"backend_profiles":{"local":{"provider":"codex","mcp":[]}},
            "agents":[{"id":"author","backend_profile":"local","prompt":"Review","permission_profile":"LOCAL",
                "session_reuse_scope":"run"},{"id":"lead","backend_profile":"local","prompt":"Lead","system_role":"lead",
                "permission_profile":"LOCAL","lead_resolution_contract":"LeadResolutionContract"}],
            "permission_profiles":{"LOCAL":{"filesystem":{"read":[],"write":[]}}},
            "contracts":{"LeadResolutionContract":{"format":"json"}},"artifacts":{(name):"reviews/result.json"}}).to_string();
        let run:Run=serde_json::from_value(json!({"id":id,"idea_id":idea.id,"status":"pending","workflow_id":"wf",
            "workflow_title":"Workflow","workspace_root":objects,"artifact_root":objects.join("artifacts"),
            "started_at":at,"project_key":"untagged","current_state":"review","workflow_yaml_path":"frozen.yaml",
            "agent_catalog_yaml_path":"agents.yaml","chainworks_meta_root":objects.join(".chainworks/runs").join(id.to_string()),
            "workflow_snapshot_json":workflow,"workflow_snapshot_hash":sha256_hex(workflow.as_bytes()),
            "catalog_snapshot_json":catalog,"catalog_snapshot_hash":sha256_hex(catalog.as_bytes())}))?;
        let cmd=Command::StartRun(StartRunCmd{
            idea_id:idea.id,workflow_id:"wf".into(),workflow_title:"Workflow".into(),workspace_root:run.workspace_root.clone(),
            artifact_root:run.artifact_root.clone(),workflow_yaml_path:"frozen.yaml".into(),agent_catalog_yaml_path:"agents.yaml".into(),
            delivery_configuration_json:None,review_routing_json:None,rollout_contract_preflight_policy_json:None,closeout_readiness_mode:None});
        let payload=serde_json::to_string(&cmd)?;
        let mut caller=CallerContext::mcp("operator",&PrincipalClass::Operator,"runs.start");
        caller.mcp_idempotency_key=Some(uuid::Uuid::new_v4().to_string());
        caller.mcp_idempotency_request_hash=Some(sha256_hex(payload.as_bytes()));
        let journal=uuid::Uuid::new_v4().to_string();
        let events=vec![metrics::phase_c_validation_outcome_event(id,"pass","compile",at),
            metrics::phase_c_lead_inventory_external_catalog_event(Some(&id.to_string()),"zero_active_externals","waive_warning_window",Some("agents.yaml"),at)];
        let capacity=domain::provider::InvokeAgentCapacityConfig::default();
        let permit=crate::review_storage::search::admission::StartPermit::isolated(&first.store).await?;
        let request=Start{permit:&permit,run:&run,idea:&idea,caller:&caller,journal_id:&journal,payload_json:&payload,created_at:at,capacity:&capacity,metrics:&events};
        first.start_run(&request).await?;
        let idea=idea.id;
        let run=id;
        let claims=crate::writer::owner::AdvanceClaims::default();
        let AdvanceBatch::Claimed(mut batch)=first.claim_advances(&claims,||false).await? else {
            anyhow::bail!("missing first task advance")
        };
        let initial=batch.pop().unwrap();
        assert!(first.dispatch_initial_tasks(&initial,&[]).await.is_err());
        assert_eq!(first.work_for_run(run).await?.len(),1);
        assert!(first.stages(run).await?.is_empty());
        // Block this run's progress write before commit. Neither global
        // ordinal allocator may be held while the run is waiting for it.
        let mut block = source.begin().await?;
        sqlx::query("LOCK TABLE public.run_progress IN SHARE MODE")
            .execute(&mut *block).await?;
        let probe = async {
            tokio::time::timeout(std::time::Duration::from_secs(1), async {
                loop {
                    let blocked: bool = sqlx::query_scalar(
                        "SELECT EXISTS(SELECT 1 FROM pg_locks WHERE relation='public.run_progress'::regclass
                         AND NOT granted AND pg_backend_pid()=ANY(pg_blocking_pids(pid)))"
                    ).fetch_one(&mut *block).await?;
                    if blocked {
                        break Ok::<_, anyhow::Error>(());
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
                }
            }).await??;
            let free: (bool, bool) = sqlx::query_as(
                "SELECT pg_try_advisory_xact_lock(hashtextextended($1,4)),
                        pg_try_advisory_xact_lock(hashtextextended($1,2))"
            ).bind(owner.id()).fetch_one(&mut *block).await?;
            block.rollback().await?;
            Ok::<_, anyhow::Error>(free)
        };
        let prompts = ["Review".into()];
        let (tasks, free) = tokio::join!(first.dispatch_initial_tasks(&initial, &prompts), probe);
        let tasks = tasks?;
        assert_eq!(free?, (true, true), "checkpoint delay held a store-wide stage or queue key");
        assert_eq!(tasks.len(),1);
        let item=tasks.into_iter().next().unwrap();
        let mut base:serde_json::Value=serde_json::from_str(&item.payload_json)?;
        let stage=serde_json::from_value::<domain::ids::StageExecutionId>(base["stage_execution_id"].clone())?;
        assert_eq!(base["task_outputs"],json!([name]));
        assert_eq!(item.id,format!("p058-invoke:{stage}:0"));
        let advance_id=format!("advance-after-invoke:{}",item.id);
        assert!(first.dispatch_initial_tasks(&initial,&["Review".into()]).await.is_err());
        let same:bool=sqlx::query_scalar("SELECT w.xmin=c.xmin AND c.xmin=p.xmin AND s.xmin=p.xmin
            AND EXISTS (SELECT 1 FROM public.publication_guards b WHERE b.store_id=w.store_id
                AND b.relation='stage_executions' AND b.identity=s.identity AND b.xmin=s.xmin
                AND (b.facts->>'rowid')::bigint=1)
            AND p.revision=p.applied_revision AND p.run_status='running'
            FROM public.work_items w JOIN public.work_item_completions c USING(store_id,run_id)
            JOIN public.run_progress p USING(store_id,run_id)
            JOIN public.publication_guards s ON s.store_id=w.store_id AND s.relation='control_stage_executions'
               AND s.identity=$4 AND s.facts->>'status'='running'
            WHERE w.store_id=$1 AND w.id=$2 AND c.work_item_id=$3")
            .bind(owner.id()).bind(&item.id).bind(&initial.item().id).bind(stage.to_string()).fetch_one(source).await?;
        assert!(same);
        drop(initial);
        drop(claims);
        let now=chrono::Utc::now();
        let agent_row:AgentExecution=serde_json::from_value(json!({
            "id":agent,"stage_execution_id":stage,"owner_kind":"stage_execution","owner_id":stage,
            "agent_id":"author","provider":"codex","status":"running","started_at":now,
            "model":base["model"],"backend_profile_id":base["backend_profile_id"],
            "session_generation_id":"provisional","session_lineage_id":"provisional","session_reuse_scope":"run"
        }))?;
        let start=InvokeStart{execution:agent_row,facts:AgentExecutionRuntimeFacts::defaults_for(agent,now)};
        base["p058_claimed"]=json!({
            "agent_execution_id":agent,"session_generation_id":"provisional",
            "session_policy_decision":{"generation":{"id":"provisional"}},
            "artifact_claim_key":{"run_id":run,"stage_execution_id":stage,"owner_kind":"stage_execution",
                "owner_id":stage,"agent_execution_id":agent,"source_work_item_id":item.id}
        });
        let key=serde_json::from_value(base["p058_claimed"]["artifact_claim_key"].clone())?;
        // A replay of this pending claim must keep its original identity.
        first.enqueue_invoke(&item).await?;
        assert!(first.claim_invoke(&item,&base.to_string(),now,Some(&start)).await?);
        let policy=ClaimedSession{lineage:"line",generation:"current",checkpoint:None,invocation_owner:"owner",
            disposition:Some("fresh"),reset_reason:None,reuse_reason:"fresh",at:now};
        first.bind_claimed_session(&key,Some("provisional"),Some(&policy)).await?;
        assert!(first.retry_invoke_before_settlement(&item.id,agent,now,"before commit").await?);
        let session=review_storage::backend::BackupSession{pool:source.clone(),native:false};
        let archive=root.join("archive");
        let history=cold::Archive::new(&archive,&owner)?;
        let head=history.seal(&session,&objects,None).await?;
        let witness=first.recovery_witness().await?;
        drop(first);
        source.close().await;
        let restored=root.join("restored");
        history.recover(target,&restored,&head,&witness).await?;
        let second=Execution::open(scoped(target,&owner).await?,&owner,&restored).await?;
        let recovered=second.audit_health().await?;
        assert_eq!(recovered.latest_checkpoint_hash,audit.latest_checkpoint_hash);
        assert_eq!(recovered.row_count,1);
        assert!(!second.checkpoint_audit().await?);
        assert!(second.rebuild_startup(run).await?);
        assert_eq!(second.publish_running_progress(run).await?,2);
        let data:(String,i64)=sqlx::query_as("SELECT (p.facts->>'run_state_json')::jsonb->>'status',
            (h.facts->>'active_sessions')::bigint FROM public.publication_guards p JOIN public.publication_guards h
            USING(store_id) WHERE p.store_id=$1 AND p.relation='control_run_state_projections' AND p.identity=$2
            AND h.relation='control_runtime_health_summary' AND h.identity='1'")
            .bind(owner.id()).bind(run.to_string()).fetch_one(target).await?;
        assert_eq!(data,("running".to_string(),1));
        let items=second.work_for_run(run).await?;
        assert_eq!(items.len(),2);
        let pending=items.iter().find(|i|i.id==item.id).unwrap();
        let value:serde_json::Value=serde_json::from_str(&pending.payload_json)?;
        assert_eq!(value["p058_claimed"]["session_generation_id"],"current");
        assert_eq!(pending.attempt_count,1);
        assert!(second.claim_invoke(pending,&pending.payload_json,pending.scheduled_at,None).await?);
        assert_eq!(second.pin_workflow_inputs(run,&pending.id,agent).await?,0);
        let stale=second.work_for_run(run).await?.into_iter().find(|i|i.id==item.id).unwrap();
        let rotated=ClaimedSession{generation:"rotated",..policy};
        assert!(second.bind_claimed_session(&key,Some("provisional"),Some(&rotated)).await.is_err());
        second.bind_claimed_session(&key,Some("current"),Some(&rotated)).await?;
        let current=second.work_for_run(run).await?.into_iter().find(|i|i.id==item.id).unwrap();
        let _=second.recovery_witness().await?;
        sqlx::query("UPDATE public.work_items SET payload_json=$2 WHERE store_id=$1 AND id=$3")
            .bind(owner.id()).bind(base.to_string()).bind(&item.id).execute(target).await?;
        assert!(second.recovery_witness().await.is_err(),"a stale queue claim must not be sealed");
        assert!(Execution::open(scoped(target,&owner).await?,&owner,&restored).await.is_err());
        // Restore the exact current lease after the corruption check.
        sqlx::query("UPDATE public.work_items SET payload_json=$2 WHERE store_id=$1 AND id=$3")
            .bind(owner.id()).bind(&current.payload_json).bind(&item.id).execute(target).await?;
        drop(second);
        let exec=Execution::open(scoped(target,&owner).await?,&owner,&restored).await?;
        use crate::repos::review_source_access::{Recipient,SourceProvenance,PolicyRule};
        use crate::repos::workflow_outputs::{CommitOutputs,native::Settlement};
        use domain::agent::{AgentExecutionRuntimeReceiptRecord,AgentOutputSettlement};
        let recipient=Recipient::Agent{run_id:run,stage_execution_id:stage.to_string(),role_id:"author".into(),agent_execution_id:agent.to_string()};
        let seed=SourceProvenance::IdeaSeed{run_id:run,idea_id:idea};
        let grant=exec.authorize(&recipient,std::slice::from_ref(&seed)).await?;
        let outputs=std::collections::BTreeMap::from([(name.to_owned(),"restored response".to_owned())]);
        let stage_id=stage.to_string();
        let agent_id=agent.to_string();
        let req=CommitOutputs{run_id:run,stage_execution_id:&stage_id,agent_execution_id:Some(&agent_id),
            expected_generation:0,idempotency_key:"restored-claim",outputs:&outputs,inputs:&[]};
        let terminal=||{
            let mut facts=AgentExecutionRuntimeFacts::defaults_for(agent,now);
            facts.valid_required_outputs=true;
            facts.output_settlement=AgentOutputSettlement::ValidOutputsFromCompletedExecution;
            Settlement{claim:key.clone(),facts,diagnostics:None,completed_at:now,
                schemas:json!({(name):[name,"json"]}),
                receipt:Some(AgentExecutionRuntimeReceiptRecord{
                    agent_execution_id:agent,provider:"codex".into(),transport_family:"acp".into(),
                    status:"completed".into(),failure_phase:None,event_count:1,last_event_kind:Some("completed".into()),
                    last_event_at_ms:Some(now.timestamp_millis()),receipt_json:"{}".into(),created_at:now,updated_at:now
                })}
        };
        assert_ne!(stale.payload_json,current.payload_json);
        assert!(exec.submit_response(&stale,&grant,&req).await.is_err());
        crate::repos::execution_source_scopes::cold_broker_submission(&exec, &item.id, &req)
            .await.context("broker after cold recovery")?;
        exec.submit_response(&current,&grant,&req).await.context("private response on restored lease")?;
        let _=exec.recovery_witness().await?;
        drop(exec);
        let exec=Execution::open(scoped(target,&owner).await?,&owner,&restored).await?;
        exec.submit_response(&current,&grant,&req).await.context("same submission")?;
        assert!(exec.publish_response(&stale,&grant,&req,terminal()).await.is_err());
        let mut wrong=grant.clone();
        wrong.sources.clear();
        assert!(exec.publish_response(&current,&wrong,&req,terminal()).await.is_err());
        assert_eq!(exec.work_for_run(run).await?.len(),2);
        exec.publish_response(&current,&grant,&req,terminal()).await.context("first publication")?;
        drop(exec);
        let exec=Execution::open(scoped(target,&owner).await?,&owner,&restored).await?;
        exec.publish_response(&current,&grant,&req,terminal()).await.context("reconcile lost result")?;
        let changed=std::collections::BTreeMap::from([(name.to_owned(),"changed".to_owned())]);
        let different=CommitOutputs{outputs:&changed,..req};
        assert!(exec.publish_response(&current,&grant,&different,terminal()).await.is_err());
        assert_eq!(exec.artifacts(run).await?.len(),1);
        let rows=exec.work_for_run(run).await?;
        assert_eq!(rows.len(),3);
        assert!(rows.iter().any(|w| w.id==item.id && w.status==WorkItemStatus::Completed));
        assert!(rows.iter().any(|w| w.id==advance_id && w.status==WorkItemStatus::Pending));
        let denial=PolicyRule{recipient:recipient.clone(),source_name:"input.idea".into(),allowed:false};
        let version = exec.configure(run,grant.policy_version,std::slice::from_ref(&denial)).await?;
        assert!(exec.authorize(&recipient,&[seed]).await.is_err());
        assert!(exec.publish_response(&current,&grant,&req,terminal()).await.is_err(),"a revoked grant replayed");
        assert!(exec.submit_response(&current,&grant,&req).await.is_err());
        let _=exec.recovery_witness().await?;
        let verified=root.join("verified-response");
        let archive=cold::Archive::new(&verified,&owner)?;
        let backup=review_storage::backend::BackupSession{pool:target.clone(),native:false};
        let cut=archive.seal(&backup,&restored,None).await.context("seal settled response")?;
        let witness=exec.recovery_witness().await?;
        let publications=exec.pending_search_events().await?;
        assert_eq!(publications.len(),1);
        drop(exec);
        drop(backup);
        target.close().await;
        // The second recovery cannot use the original namespace or the one
        // in which the provider returned. Only the sealed result survives.
        isolated_databases(async |fresh,_| {
            review_storage::initialize_backend(fresh).await?;
            let objects=root.join("replayed");
            archive.recover(fresh,&objects,&cut,&witness).await.context("recover completed publication")?;
            let reader=Execution::open(scoped(fresh,&owner).await?,&owner,&objects).await?;
            assert_eq!(reader.artifacts(run).await?.len(),1);
            let snapshot=reader.stage_activity(run,stage).await?;
            assert_eq!(snapshot.invokes.len(),1);
            assert_eq!(snapshot.facts[0].agent_execution_id,agent);
            assert_eq!(snapshot.executions[0].completed_at,Some(now));
            assert_eq!(snapshot.executions[0].session_generation_id.as_deref(),Some("rotated"));
            assert_eq!(reader.work_for_run(run).await?.len(),3);
            assert!(reader.publish_response(&current,&grant,&req,terminal()).await.is_err());
            assert_eq!(reader.pending_search_events().await?,publications);
            let watermark=reader.project_search(publications[0]).await.context("project recovered acceptance")?;
            assert_eq!(watermark,publications[0]);
            assert_eq!(reader.search_checkpoint().await?,watermark);
            assert!(reader.pending_search_events().await?.is_empty());
            let person=Recipient::Principal{run_id:run,principal_id:"reader".into()};
            let reference = domain::review_context::SourceReference {
                run_id: run, name: name.into(), producing_generation: 1,
                source_sha256: crate::evidence_spool::sha256_hex(outputs[name].as_bytes()),
            };
            let first = reader.read_exact(&person, &reference).await.context("cold exact read")?;
            assert_eq!(first.content, outputs[name]);
            assert_eq!(first.agent_execution_id, Some(agent.to_string()));
            let wrong = domain::review_context::SourceReference {
                source_sha256: "0".repeat(64), ..reference.clone()
            };
            assert!(reader.read_exact(&person, &wrong).await.is_err());
            let future = domain::review_context::SourceReference {
                producing_generation: 2, ..reference.clone()
            };
            assert!(reader.read_exact(&person, &future).await.is_err());
            assert!(reader.read_exact(&recipient, &reference).await.is_err());
            let page=reader.accepted_list(&person,&review_storage::accepted_list::ListRequest{
                scope:None,review_pass_id:None,generation:None,status:None,limit:10,after:None,
            }).await.context("read restored list")?;
            // A publication by itself never creates a verified review item.
            assert!(page.items.is_empty() && page.next_after.is_none());
            let search=review_storage::search::SearchRequest{
                query:"response".into(),language:"english".into(),
                review_pass_id:None,limit:10,cursor:None,
            };
            let denied=reader.search(&person,&search,0).await.unwrap_err();
            assert!(denied.to_string().contains("search_quality_proof_required"),"{denied}");
            let claims=crate::writer::owner::AdvanceClaims::default();
            let AdvanceBatch::Claimed(mut batch)=reader.claim_advances(&claims,||false).await? else {
                anyhow::bail!("missing publication advance")
            };
            assert_eq!(batch.len(),1);
            let final_claim=batch.pop().unwrap();
            assert_eq!(final_claim.item().id,advance_id);
            assert!(!final_claim.claim().owner.scope(reader.finish_advance(
                final_claim.item(),crate::repos::work_items::AdvanceAttemptFinish::Completed)).await?,
                "an invocation receipt cannot replace its terminal checkpoint");
            let other=format!("p058-invoke:{stage}:1");
            sqlx::query("INSERT INTO public.work_items (store_id,id,kind,payload_json,status,run_id,stage_id,
                created_at,scheduled_at,attempt_count,worktree_access_mode,queue_rowid)
                SELECT store_id,$3,kind,payload_json,'pending',run_id,stage_id,created_at,scheduled_at,0,'none',queue_rowid+1
                FROM public.work_items WHERE store_id=$1 AND id=$2")
                .bind(owner.id()).bind(&item.id).bind(&other).execute(fresh).await?;
            assert!(reader.finish_published_stage(&final_claim).await.is_err());
            assert_eq!(reader.run(run).await?.unwrap().status,domain::run::RunStatus::Running);
            sqlx::query("DELETE FROM public.work_items WHERE store_id=$1 AND id=$2").bind(owner.id())
                .bind(&other).execute(fresh).await?;
            assert_eq!(reader.finish_published_stage(&final_claim).await?,stage);
            assert!(reader.finish_published_stage(&final_claim).await.is_err());
            let same:bool=sqlx::query_scalar("SELECT c.xmin=p.xmin AND g.xmin=p.xmin AND s.xmin=p.xmin
                AND p.revision=p.applied_revision AND p.run_status='completed'
                AND g.facts->>'completed_at'=p.completed_at AND s.facts->>'completed_at'=p.completed_at
                FROM public.work_item_completions c JOIN public.run_progress p USING(store_id,run_id)
                JOIN public.publication_guards g ON g.store_id=c.store_id AND g.relation='control_runs' AND g.identity=c.run_id
                JOIN public.publication_guards s ON s.store_id=c.store_id AND s.relation='control_stage_executions' AND s.identity=$3
                WHERE c.store_id=$1 AND c.work_item_id=$2").bind(owner.id()).bind(&advance_id)
                .bind(stage.to_string()).fetch_one(fresh).await?;
            assert!(same,"terminal checkpoint and parent completion must be atomic");
            drop(final_claim);
            drop(reader);
            let reader=Execution::open(scoped(fresh,&owner).await?,&owner,&objects).await?;
            assert_eq!(reader.run(run).await?.unwrap().status,domain::run::RunStatus::Completed);
            assert_eq!(reader.stages(run).await?[0].status,domain::stage::StageStatus::Completed);
            let work=reader.work_for_run(run).await?;
            assert_eq!(work.len(),3);
            assert_eq!(work.iter().filter(|w|w.kind==WorkItemKind::InvokeAgent).count(),1);
            assert!(work.iter().all(|w|w.status==WorkItemStatus::Completed));
            assert!(matches!(reader.claim_advances(&claims,||false).await?,AdvanceBatch::Empty));
            assert!(reader.authorize(&recipient,&[SourceProvenance::IdeaSeed{run_id:run,idea_id:idea}]).await.is_err());
            let _=reader.recovery_witness().await?;
            let revoked = PolicyRule {
                recipient: person.clone(), source_name: name.to_string(), allowed: false,
            };
            reader.configure(run, version, &[denial.clone(), revoked]).await?;
            assert!(reader.read_exact(&person, &reference).await.is_err());
            let reopened = Execution::open(scoped(fresh,&owner).await?,&owner, &objects).await?;
            assert!(reopened.read_exact(&person, &reference).await.is_err());
            let changed=sqlx::query("UPDATE public.publication_guards SET facts=facts ||
                jsonb_build_object('completed_at',$3::text)
                WHERE store_id=$1 AND relation='control_agent_executions' AND identity=$2")
                .bind(owner.id()).bind(agent.to_string()).bind((now+chrono::Duration::seconds(1)).to_rfc3339())
                .execute(fresh).await?;
            assert_eq!(changed.rows_affected(),1);
            assert!(reader.recovery_witness().await.is_err(),"changed agent clock accepted after settlement");
            assert!(Execution::open(scoped(fresh,&owner).await?,&owner,&objects).await.is_err());
            Ok(())
        }).await?;
        Ok(())
    }).await?;
    }
    Ok(())
}

#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn cold_grant_recovers_the_original_command_and_denies_an_unrelated_advance() -> Result<()> {
    use crate::{repos::command_journal::ApprovalGrant, session_store::Execution};
    use domain::{
        commands::{
            ApprovalResolutionDecision, CallerContext, Command, PrincipalClass, ResolveApprovalCmd,
        },
        ids::{ApprovalId, RunId, StageExecutionId},
    };
    isolated_databases(async |source,target| {
        review_storage::initialize_backend(source).await?;
        review_storage::initialize_backend(target).await?;
        let dir=tempfile::tempdir()?;
        let root=dir.path().canonicalize()?;
        let objects=root.join("objects");
        tokio::fs::create_dir(&objects).await?;
        let owner=cold::Owner::fresh(uuid::Uuid::new_v4())?;
        Execution::initialize(source,&owner).await?;
        let first=Execution::open(scoped(source,&owner).await?,&owner,&objects).await?;
        let run=RunId::new();
        let stage=StageExecutionId::new();
        let approval=ApprovalId::new();
        let at=chrono::Utc::now();
        let workflow=json!({"workflow":{"execution":{"artifact_transport":"versioned_api"}}}).to_string();
        let catalog="{}";
        let snapshot=json!({"id":run,"workflow_snapshot_json":workflow,"catalog_snapshot_json":catalog,
           "versioned_api":1,"workflow_snapshot_hash":sha256_hex(workflow.as_bytes()),
           "catalog_snapshot_hash":sha256_hex(catalog.as_bytes())});
        let state=json!({"id":run,"idea_id":"idea","status":"waiting_approval","current_state":"review",
            "completed_at":null,"cancellation_requested_at":null,"workflow_title":"Trial",
            "workflow_snapshot_hash":snapshot["workflow_snapshot_hash"],"catalog_snapshot_hash":snapshot["catalog_snapshot_hash"]});
        let attempt=json!({"id":stage,"run_id":run,"stage_id":"review","status":"waiting_approval","completed_at":null,
            "stage_type":"manual_gate","iteration":1,"attempt_number":1,"rowid":1,"started_at":at});
        let pending=json!({"id":approval,"run_id":run,"stage_id":"review","decision":"requested",
           "decided_at":null,"requested_at":at,"rowid":1});
        for (relation,id,facts) in [
            ("ideas","idea".into(),json!({"id":"idea","title":"Review","body":"Idea"})),
            ("review_source_access_policies",run.to_string(),json!({"run_id":run,"version":0,"rules_json":null})),
            ("runs",run.to_string(),state.clone()),("control_runs",run.to_string(),state),
            ("control_run_snapshots",run.to_string(),snapshot),
            ("stage_executions",stage.to_string(),attempt.clone()),("control_stage_executions",stage.to_string(),attempt),
            ("approvals",approval.to_string(),pending.clone()),("control_approvals",approval.to_string(),pending),
            ("workflow_gate_approval_attempts",approval.to_string(),json!({"approval_id":approval,"stage_execution_id":stage}))
        ] {
            sqlx::query("INSERT INTO public.publication_guards(store_id,relation,identity,facts) VALUES($1,$2,$3,$4::jsonb)")
              .bind(owner.id()).bind(relation).bind(&id).bind(facts.to_string()).execute(source).await?;
        }
        let request=uuid::Uuid::new_v4().to_string();
        let mut caller=CallerContext::graphql("approver",&PrincipalClass::Operator,"approveApproval");
        caller.request_id=Some(request.clone());
        let command=ResolveApprovalCmd{approval_id:approval,run_id:run,stage_id:"review".into(),
            decision:ApprovalResolutionDecision::Approved,rationale:None,request_id:Some(request),idempotency_key:None};
        let payload=serde_json::to_string(&Command::ResolveApproval(command.clone()))?;
        let journal=uuid::Uuid::new_v4().to_string();
        let hash=sha256_hex(format!(r#"{{"approval_id":"{approval}","command":"approvals.resolve","decision":"approve"}}"#).as_bytes());
        let capacity=domain::provider::InvokeAgentCapacityConfig::default();
        let grant=ApprovalGrant{command:&command,caller:&caller,journal_id:&journal,payload_json:&payload,created_at:at,
           at,intent_hash:&hash,workflow:&workflow,catalog,catalog_path:None,policy_mode:"enforce",fixture_version:"fixture",capacity:&capacity};
        let saved=first.grant_manual(&grant).await?;
        assert_eq!(saved.stage,stage);
        let work_id=saved.work_id;
        // Crash after the next progress revision committed, before the
        // delivery worker could publish its matching readback.
        let pending:i64=sqlx::query_scalar("UPDATE public.run_progress SET revision=revision+1,
            run_status='running' WHERE store_id=$1 AND run_id=$2 AND revision=applied_revision RETURNING revision")
            .bind(owner.id()).bind(run.to_string()).fetch_one(source).await?;
        assert!(first.checkpoint_audit().await?);
        let session=review_storage::backend::BackupSession{pool:source.clone(),native:false};
        let archive=root.join("archive");
        let history=cold::Archive::new(&archive,&owner)?;
        let head=history.seal(&session,&objects,None).await?;
        let witness=first.recovery_witness().await?;
        drop(first);
        source.close().await;
        let restored=root.join("restored");
        history.recover(target,&restored,&head,&witness).await?;
        let second=Execution::open(scoped(target,&owner).await?,&owner,&restored).await?;
        let saved=second.reconcile_approval(&caller,&command).await?.context("missing restored grant")?;
        assert_eq!(saved.journal_id,journal);
        assert_eq!(saved.advance_work_item_id.as_deref(),Some(work_id.as_str()));
        let mut other=command.clone();
        other.decision=ApprovalResolutionDecision::Rejected;
        assert!(second.reconcile_approval(&caller,&other).await.is_err());
        let observer=CallerContext::graphql("approver",&PrincipalClass::ReadOnlyOperator,"approveApproval");
        assert!(second.reconcile_approval(&observer,&command).await.is_err());
        let different=CallerContext::graphql("another",&PrincipalClass::Operator,"approveApproval");
        assert!(second.reconcile_approval(&different,&command).await?.is_none());
        assert!(second.grant_manual(&grant).await.is_err());
        let queue=second.work_for_run(run).await?;
        assert_eq!(queue.len(),1);
        assert_eq!(queue[0].id,work_id);
        assert!(second.pending_inbox().await?.is_empty());
        let published:(i64,i64,bool)=sqlx::query_as(
            "SELECT p.revision,p.applied_revision,p.xmin=r.xmin AND r.facts->>'status'='running'
             FROM public.run_progress p JOIN public.publication_guards r
                ON r.store_id=p.store_id AND r.relation='control_run_summaries' AND r.identity=p.run_id
             WHERE p.store_id=$1 AND p.run_id=$2")
            .bind(owner.id()).bind(run.to_string()).fetch_one(target).await?;
        assert_eq!(published,(pending,pending,true),"admission preceded progress recovery");
        sqlx::query("UPDATE public.work_items SET payload_json='{}' WHERE store_id=$1 AND id=$2")
            .bind(owner.id()).bind(&work_id).execute(target).await?;
        assert!(Execution::open(scoped(target,&owner).await?,&owner,&restored).await.is_err(),"cold start admitted a substituted approval continuation");
        Ok(())
    }).await
}

#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn cold_retry_denies_substituted_target_and_requires_a_durable_ledger() -> Result<()> {
    use crate::{repos::command_journal::ManualRetry, session_store::Execution};
    use domain::{
        commands::{CallerContext, Command, PrincipalClass, RetryStageCmd},
        ids::{RunId, StageExecutionId},
    };
    isolated_databases(async |source,target| {
        review_storage::initialize_backend(source).await?;
        review_storage::initialize_backend(target).await?;
        let dir=tempfile::tempdir()?;
        let root=dir.path().canonicalize()?;
        let objects=root.join("objects");
        tokio::fs::create_dir(&objects).await?;
        let owner=cold::Owner::fresh(uuid::Uuid::new_v4())?;
        Execution::initialize(source,&owner).await?;
        let first=Execution::open(scoped(source,&owner).await?,&owner,&objects).await?;
        let run=RunId::new();
        let stage=StageExecutionId::new();
        let at=chrono::Utc::now();
        let workflow=json!({"workflow":{"execution":{"artifact_transport":"versioned_api"}},"states":{"review":{"type":"manual_gate"}}}).to_string();
        let catalog="{}";
        let snapshot=json!({"id":run,"workflow_snapshot_json":workflow,"catalog_snapshot_json":catalog,
           "versioned_api":1,"workflow_snapshot_hash":sha256_hex(workflow.as_bytes()),
           "catalog_snapshot_hash":sha256_hex(catalog.as_bytes())});
        let idea=domain::ids::IdeaId::new();
        let mut state=json!({"id":run,"idea_id":idea,"status":"blocked","current_state":"review",
            "workflow_id":"lab","started_at":at,"workspace_root":"/isolated","artifact_root":"/isolated/artifacts",
            "completed_at":null,"cancellation_requested_at":null,"workflow_title":"Trial",
            "workflow_snapshot_hash":snapshot["workflow_snapshot_hash"],"catalog_snapshot_hash":snapshot["catalog_snapshot_hash"]});
        for key in ["cancellation_settled_at","cancellation_settlement_log","workflow_yaml_path",
            "agent_catalog_yaml_path","worktree_root","base_branch","base_revision","target_branch",
            "delivery_configuration_json","delivery_preflight_json","workflow_family","project_key",
            "risk_class","stack","drift_detected_at","drift_details_json","chainworks_meta_root",
            "review_routing_json","closeout_readiness_mode"] {
            state[key]=serde_json::Value::Null;
        }
        let mut compact=state.clone();
        compact["context_valid"]=json!(1);
        compact["context_version"]=serde_json::Value::Null;
        let attempt=json!({"id":stage,"run_id":run,"stage_id":"review","status":"failed","completed_at":at,
            "stage_type":"manual_gate","iteration":1,"attempt_number":1,"rowid":1});
        let mut row=attempt.clone();
        row.as_object_mut().unwrap().remove("rowid");
        row["label"]=json!("Manual");
        row["started_at"]=json!(at);
        row["settlement_kind"]=json!("failed");
        for (relation,id,facts) in [
            ("ideas",idea.to_string(),json!({"id":idea,"title":"Review","body":"Idea"})),
            ("review_source_access_policies",run.to_string(),json!({"run_id":run,"version":0,"rules_json":null})),
            ("runs",run.to_string(),compact),("control_runs",run.to_string(),state),
            ("control_run_snapshots",run.to_string(),snapshot),
            ("stage_executions",stage.to_string(),attempt),("control_stage_executions",stage.to_string(),row),
        ] {
            sqlx::query("INSERT INTO public.publication_guards(store_id,relation,identity,facts) VALUES($1,$2,$3,$4::jsonb)")
              .bind(owner.id()).bind(relation).bind(&id).bind(facts.to_string()).execute(source).await?;
        }
        let request=uuid::Uuid::new_v4().to_string();
        let mut caller=CallerContext::graphql("operator",&PrincipalClass::Operator,"retryStage");
        caller.request_id=Some(request.clone());
        let command=RetryStageCmd{run_id:run,stage_id:"review".into(),consume_quota_budget_now:false,
           legacy_discovery_override_policy:None,legacy_discovery_override_reason:None,agent_execution_id:None,
           operator_instruction:None,request_id:Some(request)};
        let payload=serde_json::to_string(&Command::RetryStage(command.clone()))?;
        let journal=uuid::Uuid::new_v4().to_string();
        let hash=crate::session_store::authority::native::manual_retry::intent(&command)?;
        let capacity=domain::provider::InvokeAgentCapacityConfig::default();
        let args=ManualRetry {command:&command,source:stage,caller:&caller,journal_id:&journal,payload_json:&payload,
           created_at:at,at,intent_hash:&hash,workflow:&workflow,catalog,catalog_path:None,capacity:&capacity};
        // Every one of these rows makes the simple gate transition ineligible.
        for relation in ["control_side_effects","control_agent_retry_budget_ledger","control_agent_executions",
            "control_workflow_conflicts","control_artifact_source_generation_claims","review_source_quarantine"] {
            sqlx::query("INSERT INTO public.publication_guards(store_id,relation,identity,facts) VALUES($1,$2,'prior',$3::jsonb)")
                .bind(owner.id()).bind(relation)
                .bind(json!({"run_id":run,"stage_execution_id":stage,"status":"running"}).to_string())
                .execute(source).await?;
            assert!(first.retry_manual(&args).await.is_err(),"{relation}");
            sqlx::query("DELETE FROM public.publication_guards WHERE store_id=$1 AND relation=$2 AND identity='prior'")
                .bind(owner.id()).bind(relation).execute(source).await?;
            assert!(first.work_for_run(run).await?.is_empty());
        }
        let other=CallerContext::graphql("operator",&PrincipalClass::ReadOnlyOperator,"retryStage");
        assert!(first.retry_manual(&ManualRetry{caller:&other,..args}).await.is_err());
        let saved=first.retry_manual(&args).await?;
        assert!(first.retry_manual(&args).await.is_err());
        let work_id=saved.work_id;
        let session=review_storage::backend::BackupSession{pool:source.clone(),native:false};
        let archive=root.join("archive");
        let history=cold::Archive::new(&archive,&owner)?;
        let head=history.seal(&session,&objects,None).await?;
        let witness=first.recovery_witness().await?;
        drop(first);
        source.close().await;
        let restored=root.join("restored");
        history.recover(target,&restored,&head,&witness).await?;
        let second=Execution::open(scoped(target,&owner).await?,&owner,&restored).await?;
        let work=second.work_for_run(run).await?;
        assert_eq!(work.len(),1);
        assert_eq!(work[0].id,work_id);
        let authorities = second.retry_authorities(run).await?;
        assert_eq!(authorities.len(), 1);
        assert_eq!(authorities[0].target_stage_execution_id.to_string(), work_id);
        assert_eq!(authorities[0].source_command_journal_id.as_deref(), Some(journal.as_str()));
        let replay=second.reconcile_retry(&caller,&command).await?.context("missing original retry")?;
        assert_eq!(replay.journal_id,journal);
        assert_eq!(replay.advance_work_item_id,work_id);
        let mut changed_intent=command.clone();
        changed_intent.stage_id="other".into();
        assert!(second.reconcile_retry(&caller,&changed_intent).await.is_err());
        assert!(second.reconcile_retry(&other,&command).await.is_err());
        use crate::repos::work_items::AdvanceAttemptFinish;
        use crate::session_store::AdvanceBatch;
        let claims=crate::writer::owner::AdvanceClaims::default();
        let AdvanceBatch::Claimed(mut batch)=second.claim_advances(&claims,||false).await? else {
            anyhow::bail!("restored manual retry was not claimed")
        };
        assert_eq!(batch.len(),1);
        let prepared=batch.pop().unwrap();
        assert_eq!(prepared.item().id,work_id);
        let live=second.run(run).await?.context("restored run missing")?;
        assert_eq!(live.status,domain::run::RunStatus::Running);
        let mut wrong=prepared.item().clone();
        wrong.payload_json=json!({"run_id":run}).to_string();
        let settled=prepared.claim().owner.scope(second.finish_advance(&wrong,AdvanceAttemptFinish::Completed)).await?;
        assert!(!settled,"accepted a changed payload on the same live restored lease");
        let premature=prepared.claim().owner.scope(second.finish_advance(
            prepared.item(),AdvanceAttemptFinish::Completed)).await?;
        assert!(!premature,"completed a pending full-stage retry before entering its manual gate");
        // A late projection failure must roll back the gate and the work
        // receipt. Repair the derived cursor without reissuing the retry.
        sqlx::query("INSERT INTO public.publication_guards(store_id,relation,identity,facts)
              VALUES($1,'control_projection_cursors','cold-test',
                     '{\"projection_name\":\"stage_summaries\",\"is_poisoned\":1}'::jsonb)")
           .bind(owner.id()).execute(target).await?;
        assert!(second.request_retry_gate(&prepared).await.is_err());
        assert_eq!(second.work_for_run(run).await?[0].status,crate::work_item::WorkItemStatus::Running);
        assert!(second.approvals(run).await?.is_empty());
        sqlx::query("DELETE FROM public.publication_guards WHERE store_id=$1
            AND relation='control_projection_cursors' AND identity='cold-test'")
            .bind(owner.id()).execute(target).await?;
        let approval=second.request_retry_gate(&prepared).await?;
        assert!(sqlx::query_scalar::<_,bool>("SELECT to_regclass('public.publication_changes') IS NULL")
            .fetch_one(target).await?,"cold authority must not stage historical projection delivery");
        assert!(second.request_retry_gate(&prepared).await.is_err());
        assert_eq!(approval.stage_id,"review");
        let done:bool=sqlx::query_scalar(
            "SELECT p.xmin=w.xmin AND p.xmin=c.xmin AND p.xmin=a.xmin AND p.xmin=i.xmin
                AND p.applied_revision=p.revision AND p.run_status='waiting_approval'
                AND w.status='completed' AND w.attempt_count=c.attempt_count
               FROM public.run_progress p
               JOIN public.work_items w USING(store_id,run_id)
               JOIN public.work_item_completions c ON c.store_id=w.store_id AND c.work_item_id=w.id
               JOIN public.publication_guards a ON a.store_id=p.store_id AND a.relation='control_approvals'
                 AND a.identity=$4 AND a.facts->>'decision'='requested'
               JOIN public.publication_guards i ON i.store_id=a.store_id AND i.relation='control_approval_inbox'
                 AND i.identity=a.identity
              WHERE p.store_id=$1 AND p.run_id=$2 AND w.id=$3")
            .bind(owner.id()).bind(run.to_string()).bind(&work_id)
            .bind(approval.id.to_string()).fetch_one(target).await?;
        assert!(done);
        claims.remove(prepared.claim().owner.key());
        drop(prepared);
        drop(second);
        let reopened=Execution::open(scoped(target,&owner).await?,&owner,&restored).await?;
        assert!(matches!(reopened.claim_advances(&claims,||false).await?,AdvanceBatch::Empty));
        assert_eq!(reopened.run(run).await?.unwrap().status,domain::run::RunStatus::WaitingApproval);
        assert_eq!(reopened.approvals(run).await?.len(),1);
        assert_eq!(reopened.pending_inbox().await?.len(),1);
        assert_eq!(reopened.reconcile_retry(&caller,&command).await?.unwrap().journal_id,journal);
        let id=format!("p091-retry-authority:{work_id}");
        let changed=sqlx::query("UPDATE public.publication_guards SET facts=facts||jsonb_build_object('target_stage_execution_id',$3::text)
          WHERE store_id=$1 AND identity=$2 AND relation IN ('control_retry_stage_execution_authorities','retry_stage_execution_authorities')")
          .bind(owner.id()).bind(&id).bind(stage.to_string()).execute(target).await?;
        assert_eq!(changed.rows_affected(),2);
        assert!(Execution::open(scoped(target,&owner).await?,&owner,&restored).await.is_err(),"cold start admitted a substituted retry target");
        Ok(())
    }).await
}

#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn cold_start_keeps_the_frozen_seed_and_the_original_advance() -> Result<()> {
    use crate::{
        repos::{ideas::Creation, runs::Start, workflow_conflicts as metrics},
        session_store::{AdvanceBatch, Execution},
    };
    use domain::{
        commands::{CallerContext, Command, CreateIdeaCmd, PrincipalClass, StartRunCmd},
        idea::{Idea, IdeaStatus},
        run::Run,
    };
    isolated_databases(async |source,target| {
        review_storage::initialize_backend(source).await?;
        review_storage::initialize_backend(target).await?;
        let root=tempfile::tempdir()?;
        let objects=root.path().canonicalize()?.join("origin");
        tokio::fs::create_dir(&objects).await?;
        let owner=cold::Owner::fresh(uuid::Uuid::new_v4())?;
        Execution::initialize(source,&owner).await?;
        let live=Execution::open(scoped(source,&owner).await?,&owner,&objects).await?;
        let at=chrono::Utc::now();
        let idea=Idea{id:domain::ids::IdeaId::new(),title:"One".into(),body:"Immutable seed".into(),
            workspace_root_path:None,project_key:None,status:IdeaStatus::Draft,created_at:at,archived_at:None};
        let create=serde_json::to_string(&Command::CreateIdea(CreateIdeaCmd{
            title:idea.title.clone(),body:idea.body.clone(),workspace_root_path:None,project_key:None}))?;
        live.create_idea(&Creation{idea:&idea,caller:&CallerContext::mcp("operator",&PrincipalClass::Operator,"ideas.create"),
            journal_id:&uuid::Uuid::new_v4().to_string(),payload_json:&create,created_at:at}).await?;
        let id=domain::ids::RunId::new();
        let workflow=json!({"schema_version":1,
            "workflow":{"id":"wf","name":"Workflow","execution":{"artifact_transport":"versioned_api"}},
            "initial_state":"approve","states":{"approve":{"type":"manual_gate","label":"Grant","owner":"lead",
                "approval":"required","transitions":[{"to":"done","when":"approval.granted == true"}]},
                "done":{"type":"end","label":"Done","owner":"lead"}}}).to_string();
        let catalog=json!({"schema_version":1,"backend_profiles":{"local":{"provider":"auggie","mcp":[]}},
            "agents":[{"id":"lead","backend_profile":"local","prompt":"Review","system_role":"lead",
                "permission_profile":"LOCAL","lead_resolution_contract":"LeadResolutionContract"}],
            "permission_profiles":{"LOCAL":{"filesystem":{"read":[],"write":[]}}},
            "contracts":{"LeadResolutionContract":{"format":"json"}},"artifacts":{}}).to_string();
        let run:Run=serde_json::from_value(json!({"id":id,"idea_id":idea.id,"status":"pending","workflow_id":"wf",
            "workflow_title":"Workflow","workspace_root":objects,"artifact_root":objects.join("artifacts"),
            "started_at":at,"project_key":"untagged","current_state":"approve","workflow_yaml_path":"frozen.yaml",
            "agent_catalog_yaml_path":"agents.yaml","chainworks_meta_root":objects.join(".chainworks/runs").join(id.to_string()),
            "workflow_snapshot_json":workflow,"workflow_snapshot_hash":sha256_hex(workflow.as_bytes()),
            "catalog_snapshot_json":catalog,"catalog_snapshot_hash":sha256_hex(catalog.as_bytes())}))?;
        let cmd=Command::StartRun(StartRunCmd{
            idea_id:idea.id,workflow_id:"wf".into(),workflow_title:"Workflow".into(),workspace_root:run.workspace_root.clone(),
            artifact_root:run.artifact_root.clone(),workflow_yaml_path:"frozen.yaml".into(),agent_catalog_yaml_path:"agents.yaml".into(),
            delivery_configuration_json:None,review_routing_json:None,rollout_contract_preflight_policy_json:None,closeout_readiness_mode:None});
        let payload=serde_json::to_string(&cmd)?;
        let mut caller=CallerContext::mcp("operator",&PrincipalClass::Operator,"runs.start");
        caller.mcp_idempotency_key=Some(uuid::Uuid::new_v4().to_string());
        caller.mcp_idempotency_request_hash=Some(sha256_hex(payload.as_bytes()));
        let journal=uuid::Uuid::new_v4().to_string();
        let events=vec![metrics::phase_c_validation_outcome_event(id,"pass","compile",at),
            metrics::phase_c_lead_inventory_external_catalog_event(Some(&id.to_string()),"zero_active_externals","waive_warning_window",Some("agents.yaml"),at)];
        let capacity=domain::provider::InvokeAgentCapacityConfig::default();
        let permit=crate::review_storage::search::admission::StartPermit::isolated(&live.store).await?;
        let request=Start{permit:&permit,run:&run,idea:&idea,caller:&caller,journal_id:&journal,payload_json:&payload,created_at:at,capacity:&capacity,metrics:&events};
        live.start_run(&request).await?;
        let (baseline,generation)=live.record_clock_baseline("boot",420,at).await?;
        assert_eq!(generation,1);
        assert!(live.record_clock_baseline("boot",-1,at).await.is_err());
        let work=live.work_for_run(id).await?;
        assert_eq!(work.len(),1);
        let session=review_storage::backend::BackupSession{pool:source.clone(),native:false};
        let directory=root.path().canonicalize()?.join("archive");
        let archive=cold::Archive::new(&directory,&owner)?;
        let head=archive.seal(&session,&objects,None).await?;
        let witness=live.recovery_witness().await?;
        drop(live);
        drop(session);
        source.close().await;
        let restored=root.path().canonicalize()?.join("restored");
        archive.recover(target,&restored,&head,&witness).await?;
        let second=Execution::open(scoped(target,&owner).await?,&owner,&restored).await?;
        assert_eq!(second.active_runs().await?.len(),1);
        assert_eq!(second.current_clock_baseline().await?, Some(baseline));
        let (new_clock,generation)=second.record_clock_baseline("boot",421,chrono::Utc::now()).await?;
        assert_eq!(generation,2);
        assert_eq!(second.current_clock_baseline().await?, Some(new_clock.clone()));
        sqlx::query("UPDATE public.execution_clock_baselines SET monotonic_ms=422
                       WHERE store_id=$1 AND sample_id=$2").bind(owner.id()).bind(&new_clock).execute(target).await?;
        assert!(Execution::open(scoped(target,&owner).await?,&owner,&restored).await.is_err(),
            "a different measurement retained an earlier receipt");
        sqlx::query("UPDATE public.execution_clock_baselines SET monotonic_ms=421
                       WHERE store_id=$1 AND sample_id=$2").bind(owner.id()).bind(&new_clock).execute(target).await?;
        assert!(second.start_run(&request).await.is_err());
        let saved=second.run(id).await?.unwrap();
        assert_eq!(saved.workflow_snapshot_json.as_deref(),Some(workflow.as_str()));
        assert_eq!(saved.catalog_snapshot_json.as_deref(),Some(catalog.as_str()));
        let claims=crate::writer::owner::AdvanceClaims::default();
        let AdvanceBatch::Claimed(mut batch)=second.claim_advances(&claims,||false).await? else {
            anyhow::bail!("restored start was not claimed")
        };
        assert_eq!(batch.len(),1);
        let prepared=batch.pop().unwrap();
        assert_eq!(prepared.item().id,work[0].id);
        assert_eq!(prepared.item().attempt_count,1);
        let premature = prepared.claim().owner.scope(second.finish_advance(
            prepared.item(), crate::repos::work_items::AdvanceAttemptFinish::Completed,
        )).await?;
        assert!(!premature, "the initial claim completed without entering its first stage");
        let mut stage = domain::stage::StageExecution {
            id: domain::ids::StageExecutionId::new(),
            run_id: id, stage_id: "approve".into(), label: "Grant".into(),
            status: domain::stage::StageStatus::Pending, iteration: 1, attempt_number: 1,
            settlement_kind: None, started_at: chrono::Utc::now(), completed_at: None,
            owner_agent: Some("lead".into()), provider: Some("auggie".into()), model: None,
            stage_type: Some("manual_gate".into()), validation_failure_json: None,
            evidence_packet_json: None, recovery_snapshot_json: None, retry_reason: None,
        };
        stage.stage_id = "other".into();
        assert!(second.request_initial_gate(&prepared, &stage).await.is_err());
        stage.stage_id = "approve".into();
        assert!(second.stages(id).await?.is_empty());
        let mut substituted = stage.clone();
        substituted.provider = Some("unrelated".to_owned());
        assert!(second.request_initial_gate(&prepared, &substituted).await.is_err(),
            "a provider outside the frozen catalog entered the manual stage");
        assert!(second.stages(id).await?.is_empty());
        // A missing second policy image cannot be repaired by dispatch.
        let key = id.to_string();
        sqlx::query("UPDATE public.publication_guards SET facts=facts||'{\"version\":1}'::jsonb
            WHERE store_id=$1 AND relation='review_source_access_policies' AND identity=$2")
            .bind(owner.id()).bind(&key).execute(target).await?;
        assert!(second.request_initial_gate(&prepared, &stage).await.is_err());
        assert!(second.approvals(id).await?.is_empty());
        sqlx::query("UPDATE public.publication_guards SET facts=facts||'{\"version\":0}'::jsonb
            WHERE store_id=$1 AND relation='review_source_access_policies' AND identity=$2")
            .bind(owner.id()).bind(&key).execute(target).await?;
        let approval = second.request_initial_gate(&prepared, &stage).await?;
        assert!(second.request_initial_gate(&prepared, &stage).await.is_err());
        assert_eq!(second.approvals(id).await?.len(), 1);
        assert_eq!(second.stages(id).await?[0].id, stage.id);
        let committed: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM public.work_items w
             JOIN public.work_item_completions c ON c.store_id=w.store_id AND c.work_item_id=w.id
             JOIN public.run_progress p ON p.store_id=w.store_id AND p.run_id=w.run_id
             JOIN public.publication_guards g ON g.store_id=w.store_id
             WHERE w.store_id=$1 AND w.run_id=$2 AND w.id=$3 AND w.status='completed'
               AND p.run_status='waiting_approval' AND p.revision=p.applied_revision
               AND w.xmin=c.xmin AND c.xmin=p.xmin AND p.xmin=g.xmin
               AND ((g.identity=$4 AND g.relation IN ('control_approvals','approvals',
                      'workflow_gate_approval_attempts','control_approval_inbox'))
                 OR (g.identity=$5 AND g.relation IN ('control_stage_executions','stage_executions',
                      'control_stage_summaries')))")
            .bind(owner.id()).bind(&key).bind(&work[0].id)
            .bind(approval.id.to_string()).bind(stage.id.to_string()).fetch_one(target).await?;
        assert_eq!(committed, 7);
        claims.remove(prepared.claim().owner.key());
        drop(prepared);
        drop(second);
        let reopened = Execution::open(scoped(target,&owner).await?,&owner, &restored).await?;
        assert_eq!(reopened.run(id).await?.unwrap().status, domain::run::RunStatus::WaitingApproval);
        assert!(matches!(reopened.claim_advances(&claims, || false).await?, AdvanceBatch::Empty));
        let grant_id = uuid::Uuid::new_v4().to_string();
        let mut approver=CallerContext::graphql("approver",&PrincipalClass::Operator,"approveApproval");
        approver.request_id=Some(uuid::Uuid::new_v4().to_string());
        let command=domain::commands::ResolveApprovalCmd{
            approval_id:approval.id,run_id:id,stage_id:"approve".into(),
            decision:domain::commands::ApprovalResolutionDecision::Approved,
            rationale:None,request_id:approver.request_id.clone(),idempotency_key:None};
        let decision=serde_json::to_string(&Command::ResolveApproval(command.clone()))?;
        let intent=sha256_hex(format!(r#"{{"approval_id":"{}","command":"approvals.resolve","decision":"approve"}}"#,approval.id).as_bytes());
        let now=chrono::Utc::now();
        let grant=crate::repos::command_journal::ApprovalGrant{
            command:&command,caller:&approver,journal_id:&grant_id,payload_json:&decision,
            created_at:now,at:now,intent_hash:&intent,workflow:&workflow,catalog:&catalog,
            catalog_path:Some("agents.yaml"),policy_mode:"enforce",fixture_version:"fixture",capacity:&capacity};
        let granted=reopened.grant_manual(&grant).await?;
        assert_eq!(granted.stage, stage.id);
        let receipt=reopened.reconcile_approval(&approver,&command).await?.unwrap();
        assert_eq!(receipt.advance_work_item_id.as_deref(), Some(granted.work_id.as_str()));
        assert_eq!(reopened.work_for_run(id).await?.len(), 2);
        let AdvanceBatch::Claimed(mut batch) = reopened.claim_advances(&claims, || false).await? else {
            anyhow::bail!("missing grant continuation")
        };
        assert_eq!(batch.len(), 1);
        let granted_work = batch.pop().unwrap();
        assert_eq!(granted_work.item().id, granted.work_id);
        let skipped = granted_work.claim().owner.scope(reopened.finish_advance(
            granted_work.item(), crate::repos::work_items::AdvanceAttemptFinish::Completed,
        )).await?;
        assert!(!skipped, "grant work completed without advancing the approved stage");
        // Change just the approval binding after the claim. The transaction
        // must not advance, even if both representations of the grant match.
        sqlx::query("UPDATE public.publication_guards SET facts=jsonb_set(facts,
                '{stage_execution_id}',to_jsonb($3::text)) WHERE store_id=$1 AND identity=$2
                AND relation='workflow_gate_approval_attempts'")
            .bind(owner.id()).bind(approval.id.to_string()).bind(uuid::Uuid::new_v4().to_string())
            .execute(target).await?;
        assert!(reopened.advance_granted_gate(&granted_work).await.is_err());
        assert_eq!(reopened.work_for_run(id).await?.len(),2);
        assert_eq!(reopened.run(id).await?.unwrap().current_state.as_deref(),Some("approve"));
        sqlx::query("UPDATE public.publication_guards SET facts=jsonb_set(facts,
                '{stage_execution_id}',to_jsonb($3::text)) WHERE store_id=$1 AND identity=$2
                AND relation='workflow_gate_approval_attempts'")
            .bind(owner.id()).bind(approval.id.to_string()).bind(stage.id.to_string())
            .execute(target).await?;
        let successor = reopened.advance_granted_gate(&granted_work).await?;
        assert!(reopened.advance_granted_gate(&granted_work).await.is_err());
        claims.remove(granted_work.claim().owner.key());
        drop(granted_work);
        let atomic: bool = sqlx::query_scalar(
            "SELECT w.xmin=c.xmin AND c.xmin=p.xmin AND p.xmin=g.xmin AND g.xmin=s.xmin
             FROM public.work_items w
             JOIN public.work_item_completions c ON c.store_id=w.store_id AND c.work_item_id=w.id
             JOIN public.run_progress p ON p.store_id=w.store_id AND p.run_id=w.run_id
             JOIN public.publication_guards g ON g.store_id=w.store_id AND g.identity=w.run_id
             JOIN public.work_items s ON s.store_id=w.store_id AND s.run_id=w.run_id
             WHERE w.store_id=$1 AND w.run_id=$2 AND w.id=$3 AND w.status='completed'
               AND g.relation='control_workflow_transition_cursors'
               AND g.facts->>'selected_next_state_id'='done' AND s.id=$4 AND s.status='pending'
               AND p.current_state='done' AND p.run_status='running'")
            .bind(owner.id()).bind(&key).bind(&granted.work_id).bind(&successor).fetch_one(target).await?;
        assert!(atomic);
        drop(reopened);
        let removed:String=sqlx::query_scalar(
            "DELETE FROM public.publication_guards WHERE store_id=$1 AND relation='control_workflow_transition_cursors'
               AND identity=$2 RETURNING facts::text")
            .bind(owner.id()).bind(&key).fetch_one(target).await?;
        assert!(Execution::open(scoped(target,&owner).await?,&owner, &restored).await.is_err(),
            "a pending continuation without any cursor was admitted");
        sqlx::query("INSERT INTO public.publication_guards(store_id,relation,identity,facts)
              VALUES ($1,'control_workflow_transition_cursors',$2,$3::jsonb)")
            .bind(owner.id()).bind(&key).bind(&removed).execute(target).await?;
        let next=Execution::open(scoped(target,&owner).await?,&owner, &restored).await?;
        assert_eq!(next.reconcile_approval(&approver,&command).await?.unwrap().advance_work_item_id,
            Some(granted.work_id.clone()));
        let AdvanceBatch::Claimed(mut batch)=next.claim_advances(&claims,||false).await? else {
            anyhow::bail!("missing terminal continuation")
        };
        assert_eq!(batch.len(),1);
        let end=batch.pop().unwrap();
        assert_eq!(end.item().id,successor);
        assert!(!end.claim().owner.scope(next.finish_advance(end.item(),
            crate::repos::work_items::AdvanceAttemptFinish::Completed)).await?);
        let original: String=sqlx::query_scalar("SELECT facts::text FROM public.publication_guards
            WHERE store_id=$1 AND relation='control_workflow_transition_cursors' AND identity=$2")
            .bind(owner.id()).bind(&key).fetch_one(target).await?;
        sqlx::query("UPDATE public.publication_guards SET facts=facts-'selected_transition_id'
            WHERE store_id=$1 AND relation='control_workflow_transition_cursors' AND identity=$2")
            .bind(owner.id()).bind(&key).execute(target).await?;
        assert!(next.finish_terminal(&end).await.is_err());
        assert_eq!(next.stages(id).await?.len(),1);
        assert!(Execution::open(scoped(target,&owner).await?,&owner, &restored).await.is_err(),
            "reopened against a changed terminal cursor");
        sqlx::query("UPDATE public.publication_guards SET facts=$3::jsonb
            WHERE store_id=$1 AND relation='control_workflow_transition_cursors' AND identity=$2")
            .bind(owner.id()).bind(&key).bind(&original).execute(target).await?;
        let terminal=next.finish_terminal(&end).await?;
        assert!(next.finish_terminal(&end).await.is_err());
        claims.remove(end.claim().owner.key());
        drop(end);
        drop(next);
        let done=Execution::open(scoped(target,&owner).await?,&owner, &restored).await?;
        assert!(done.active_runs().await?.is_empty());
        assert_eq!(done.run(id).await?.unwrap().status,domain::run::RunStatus::Completed);
        assert!(done.pending_inbox().await?.is_empty());
        assert_eq!(done.work_for_run(id).await?.len(),3);
        assert_eq!(done.stages(id).await?.len(),2);
        assert_eq!(done.stage_summaries(id).await?.len(),2);
        let final_atomic: bool = sqlx::query_scalar(
            "SELECT w.xmin=c.xmin AND c.xmin=p.xmin AND p.xmin=g.xmin AND g.xmin=s.xmin
             FROM public.work_items w
             JOIN public.work_item_completions c ON c.store_id=w.store_id AND c.work_item_id=w.id
             JOIN public.run_progress p ON p.store_id=w.store_id AND p.run_id=w.run_id
             JOIN public.publication_guards g ON g.store_id=w.store_id AND g.identity=w.run_id
             JOIN public.publication_guards s ON s.store_id=w.store_id AND s.identity=$4
             WHERE w.store_id=$1 AND w.run_id=$2 AND w.id=$3 AND w.status='completed'
               AND g.relation='control_runs' AND g.facts->>'status'='completed'
               AND s.relation='control_stage_summaries' AND s.facts->>'status'='completed'
               AND p.current_state='done' AND p.run_status='completed' AND p.applied_revision=p.revision")
            .bind(owner.id()).bind(&key).bind(&successor).bind(terminal.to_string()).fetch_one(target).await?;
        assert!(final_atomic);
        assert!(matches!(done.claim_advances(&claims,||false).await?,AdvanceBatch::Empty));
        drop(done);
        sqlx::query("UPDATE public.work_items SET payload_json='{}' WHERE store_id=$1 AND id=$2")
            .bind(owner.id()).bind(&work[0].id).execute(target).await?;
        assert!(Execution::open(scoped(target,&owner).await?,&owner,&restored).await.is_err(),"a substituted start was admitted");
        Ok(())
    }).await
}

/// A cold recovery process must itself be free of SQLite imports. The gate
/// also inspects all executable slices and replays the runtime observations.
#[test]
#[cfg(target_os = "macos")]
#[ignore = "requires an isolated PostgreSQL server"]
fn cold_execution_requires_a_postgres_only_test_process() -> Result<()> {
    for (tool, flag) in [("/usr/bin/otool", "-L"), ("/usr/bin/nm", "-u")] {
        let listing = std::process::Command::new(tool).arg(flag)
            .arg(std::env::current_exe()?).output()?;
        anyhow::ensure!(listing.status.success() && !listing.stdout.is_empty());
        anyhow::ensure!(!String::from_utf8(listing.stdout)?.to_ascii_lowercase().contains("sqlite3"));
    }
    fresh_postgres_start_requires_explicit_creation_and_persistent_identity()?;
    cold_publication_restores_pinned_bytes_and_denials_without_any_local_database()?;
    cold_archive_rejects_an_old_grant_a_missing_link_and_a_conflicting_writer()?;
    cold_grant_recovers_the_original_command_and_denies_an_unrelated_advance()?;
    cold_retry_denies_substituted_target_and_requires_a_durable_ledger()?;
    cold_start_keeps_the_frozen_seed_and_the_original_advance()?;
    cold_pending_invocation_preserves_the_generation_before_a_retry()
}
