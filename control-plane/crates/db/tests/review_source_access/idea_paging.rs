use super::*;
use db::repos::review_source_access::ideas as projection;

async fn idea(pool: &PgPool, when: &str, body: &str) -> Result<IdeaId> {
    let idea = IdeaId::new();
    sqlx::query("INSERT INTO ideas(id,title,body,created_at) VALUES($1,'project',$2,$3)")
        .bind(idea.to_string())
        .bind(body)
        .bind(when)
        .execute(pool)
        .await?;
    Ok(idea)
}

async fn origin(pool: &PgPool, idea: IdeaId) -> Result<RunId> {
    let run = RunId::new();
    sqlx::query("INSERT INTO runs(id,idea_id,workflow_id,workflow_title,workspace_root,artifact_root,started_at,workflow_snapshot_json) VALUES($1,$2,'wf','wf','unused','unused','now','{\"workflow\":{\"review_context_contract_version\":\"v1\"}}')")
        .bind(run.to_string()).bind(idea.to_string()).execute(pool).await?;
    Ok(run)
}

// Count actual rows delivered by SQLx, including those from the independent
// PostgreSQL release transaction. Scoping the subscriber to this future
// excludes background queries without modifying a source or a grant.
#[derive(Clone,Default)]
struct Visits(std::sync::Arc<std::sync::atomic::AtomicU64>,bool);
impl Visits {
    fn take(&self)->u64 { self.0.swap(0,std::sync::atomic::Ordering::SeqCst) }
}
#[derive(Default)]
struct Statement { counted:bool,rows:u64,bindings:bool }
impl tracing::field::Visit for Statement {
    fn record_debug(&mut self,_:&tracing::field::Field,_:&dyn std::fmt::Debug){}
    fn record_str(&mut self,f:&tracing::field::Field,s:&str){
        if f.name()=="db.statement" {
            self.counted=s.contains("SELECT id, title, body, workspace_root_path")
                || s.contains("SELECT identity,facts::text,facts->>'created_at'")
                ; self.bindings=s.contains("SELECT facts->>'workflow_snapshot_json' FROM public.publication_guards")
                || s.contains("relation IN ('runs','control_runs')");
        }
    }
    fn record_u64(&mut self,f:&tracing::field::Field,n:u64){if f.name()=="rows_returned" {self.rows=n}}
}
impl tracing::Subscriber for Visits {
    fn enabled(&self,m:&tracing::Metadata<'_>)->bool {m.target()=="sqlx::query"}
    fn register_callsite(&self,_:&'static tracing::Metadata<'static>)->tracing::subscriber::Interest{
        tracing::subscriber::Interest::sometimes()
    }
    fn new_span(&self,_:&tracing::span::Attributes<'_>)->tracing::span::Id{tracing::span::Id::from_u64(1)}
    fn record(&self,_:&tracing::span::Id,_:&tracing::span::Record<'_>){}
    fn record_follows_from(&self,_:&tracing::span::Id,_:&tracing::span::Id){}
    fn event(&self,event:&tracing::Event<'_>){
        let mut shape=Statement::default();event.record(&mut shape);
        if (self.1 && shape.bindings) || (!self.1 && shape.counted) {self.0.fetch_add(shape.rows,std::sync::atomic::Ordering::SeqCst);}
    }
    fn enter(&self,_:&tracing::span::Id){}
    fn exit(&self,_:&tracing::span::Id){}
}
use tracing::instrument::WithSubscriber;

#[tokio::test]
async fn legacy_diagnostic_records_one_receipt_with_a_single_binding_check() -> Result<()> {
    use projection::diagnostics::DiagnosticRead;
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    };

    let pool = crate::pg_fixture::registered("").await?;
    let (run, _, _) = seed(&pool).await?;
    let read =
        DiagnosticRead::capture(&mut *pool.acquire().await?, run, "reader", &|_| true).await?;
    let visits=Visits(Default::default(),true);
    read.admit(&pool,&[],|_|true).with_subscriber(visits.clone()).await?;
    let observed=visits.take();
    assert!(
        observed == 2,
        "one target/one origin; observed {observed} run row visits"
    );
    let receipts: Vec<(String, String, i64, String)> = sqlx::query_as(
        "SELECT run_id,principal_id,policy_version,sources_json FROM public.principal_release_admissions
         WHERE store_id=current_setting('chainworks.store_id')"
    ).fetch_all(&pool).await?;
    assert_eq!(receipts,[(run.to_string(),"reader".into(),0,"[]".into())]);
    Ok(())
}

#[tokio::test]
async fn legacy_diagnostic_rechecks_new_shared_origin_before_recording_a_release() -> Result<()> {
    use projection::diagnostics::DiagnosticRead;
    let dir = tempfile::tempdir()?;
    let pool = crate::pg_fixture::registered(&format!(
        "{}",
        dir.path().join("diagnostics.db").display()
    ))
    .await?;
    let (run, _, _) = seed(&pool).await?;
    let read =
        DiagnosticRead::capture(&mut *pool.acquire().await?, run, "reader", &|_| true).await?;
    let idea: String = sqlx::query_scalar("SELECT idea_id FROM runs WHERE id=$1")
        .bind(run.to_string())
        .fetch_one(&pool)
        .await?;
    let sibling = RunId::new();
    let mut writer =
        db::writer::begin_repository_transaction(&pool, "review_source_access.admit_release")
            .await?;
    sqlx::query("INSERT INTO runs(id,idea_id,workflow_id,workflow_title,workspace_root,artifact_root,started_at) VALUES($1,$2,'wf','wf','unused','unused','now')")
        .bind(sibling.to_string()).bind(&idea).execute(&mut **writer).await?;
    sqlx::query("INSERT INTO review_source_access_policies VALUES($1,1,$2,'now')")
        .bind(sibling.to_string())
        .bind(serde_json::to_string(&[deny(sibling)])?)
        .execute(&mut **writer)
        .await?;
    let mut reading = Box::pin(read.admit(&pool, &[], |_| true));
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(100), &mut reading)
            .await
            .is_err()
    );
    writer.commit().await?;
    assert!(matches!(
        reading.await.unwrap_err().downcast_ref(),
        Some(AccessError::NotFound)
    ));
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM public.principal_release_admissions WHERE store_id=current_setting('chainworks.store_id')")
        .fetch_one(&pool)
        .await?;
    assert_eq!(count, 0);

    access::configure(&pool, sibling, 1, &[]).await?;
    let read =
        DiagnosticRead::capture(&mut *pool.acquire().await?, run, "reader", &|_| true).await?;
    read.admit(&pool, &[], |_| true).await?;
    let receipts: Vec<(String, i64, String)> = sqlx::query_as(
        "SELECT run_id,policy_version,sources_json FROM public.principal_release_admissions WHERE store_id=current_setting('chainworks.store_id') ORDER BY run_id",
    ).fetch_all(&pool).await?;
    assert_eq!(receipts.len(), 2);
    assert!(receipts.contains(&(run.to_string(), 0, "[]".into())));
    let seed = access::SourceProvenance::IdeaSeed {
        run_id: sibling,
        idea_id: idea.parse()?,
    };
    let (_, version, sources) = receipts
        .iter()
        .find(|row| row.0 == sibling.to_string())
        .unwrap();
    assert_eq!(*version, 2);
    assert_eq!(
        serde_json::from_str::<Vec<access::SourceProvenance>>(sources)?,
        [seed]
    );
    Ok(())
}

#[tokio::test]
async fn legacy_diagnostic_rechecks_policy_workflow_and_idea_binding() -> Result<()> {
    use projection::diagnostics::DiagnosticRead;
    let pool = crate::pg_fixture::registered("").await?;
    for changed in ["policy", "workflow", "idea"] {
        let (run, _, _) = seed(&pool).await?;
        let read =
            DiagnosticRead::capture(&mut *pool.acquire().await?, run, "reader", &|_| true).await?;
        match changed {
            "policy" => {
                access::configure(&pool, run, 0, &[deny(run)]).await?;
            }
            "workflow" => {
                sqlx::query("UPDATE runs SET workflow_snapshot_json=$1 WHERE id=$2")
                    .bind(r#"{"review_context_contract_version":"v1"}"#)
                    .bind(run.to_string())
                    .execute(&pool)
                    .await?;
            }
            _ => {
                let replacement = idea(&pool, "now", "replacement").await?;
                sqlx::query("UPDATE runs SET idea_id=$1 WHERE id=$2")
                    .bind(replacement.to_string())
                    .bind(run.to_string())
                    .execute(&pool)
                    .await?;
            }
        }
        let error = read.admit(&pool, &[], |_| true).await.unwrap_err();
        assert!(matches!(
            error.downcast_ref(),
            Some(AccessError::NotFound | AccessError::StaleAuthorization)
        ));
    }
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM public.principal_release_admissions WHERE store_id=current_setting('chainworks.store_id')")
        .fetch_one(&pool)
        .await?;
    assert_eq!(count, 0);
    Ok(())
}

fn deny(run: RunId) -> PolicyRule {
    PolicyRule {
        recipient: Recipient::Principal {
            run_id: run,
            principal_id: "reader".into(),
        },
        source_name: "idea".into(),
        allowed: false,
    }
}

#[tokio::test]
async fn diagnostic_batch_rechecks_policy_shared_origin_workflow_and_idea_while_queued(
) -> Result<()> {
    use projection::diagnostics::{DiagnosticAdmission, DiagnosticBatch};

    let dir = tempfile::tempdir()?;
    let pool = crate::pg_fixture::registered(&format!(
        "{}",
        dir.path().join("batch.sqlite").display()
    ))
    .await?;
    let mut targets = Vec::new();
    for _ in 0..6 {
        let run = RunId::new();
        let id = idea(&pool, "now", "original").await?;
        sqlx::query("INSERT INTO runs(id,idea_id,workflow_id,workflow_title,workspace_root,artifact_root,started_at) VALUES($1,$2,'wf','wf','unused','unused','now')")
            .bind(run.to_string()).bind(id.to_string()).execute(&pool).await?;
        targets.push((run, id));
    }
    let [allowed, revoked, shared, changed, rebound, granted] = targets[..] else {
        unreachable!()
    };
    let batch = DiagnosticBatch::capture(&pool, &targets, "reader", &|_| true).await?;
    let mut writer =
        db::writer::begin_repository_transaction(&pool, "review_source_access.admit_release")
            .await?;
    sqlx::query("INSERT INTO review_source_access_policies VALUES($1,1,$2,'now')")
        .bind(revoked.0.to_string())
        .bind(serde_json::to_string(&[deny(revoked.0)])?)
        .execute(&mut **writer)
        .await?;
    let mut grant = None;
    for (id, deny_origin) in [(shared.1, true), (granted.1, false)] {
        let sibling = RunId::new();
        sqlx::query("INSERT INTO runs(id,idea_id,workflow_id,workflow_title,workspace_root,artifact_root,started_at) VALUES($1,$2,'wf','wf','unused','unused','now')")
            .bind(sibling.to_string()).bind(id.to_string()).execute(&mut **writer).await?;
        let rules = if deny_origin {
            vec![deny(sibling)]
        } else {
            grant = Some(sibling);
            vec![]
        };
        sqlx::query("INSERT INTO review_source_access_policies VALUES($1,1,$2,'now')")
            .bind(sibling.to_string())
            .bind(serde_json::to_string(&rules)?)
            .execute(&mut **writer)
            .await?;
    }
    // Both workflow snapshots qualify as unversioned. Recheck the exact original bytes.
    sqlx::query("UPDATE runs SET workflow_snapshot_json='{}' WHERE id=$1")
        .bind(changed.0.to_string())
        .execute(&mut **writer)
        .await?;
    sqlx::query("UPDATE runs SET idea_id=$1 WHERE id=$2")
        .bind(allowed.1.to_string())
        .bind(rebound.0.to_string())
        .execute(&mut **writer)
        .await?;
    let mut pending = Box::pin(batch.admit_unprotected(&pool));
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(100), &mut pending)
            .await
            .is_err()
    );
    writer.commit().await?;
    let admissions = pending.await;
    let before: Vec<String> =
        sqlx::query_scalar("SELECT run_id FROM public.principal_release_admissions WHERE store_id=current_setting('chainworks.store_id')")
            .fetch_all(&pool)
            .await?;
    assert_eq!(before, [allowed.0.to_string()]);
    for (target, admission) in targets.iter().zip(admissions) {
        if *target == allowed {
            assert!(matches!(admission, DiagnosticAdmission::Released));
        } else {
            let DiagnosticAdmission::Check(read) = admission else {
                panic!("require original capture on a changed row")
            };
            let result = read.admit(&pool, &[], |_| true).await;
            if *target == granted {
                result?;
            } else {
                assert!(matches!(
                    result.unwrap_err().downcast_ref(),
                    Some(AccessError::NotFound | AccessError::StaleAuthorization)
                ));
            }
        }
    }
    let after: Vec<(String, i64, String)> = sqlx::query_as(
        "SELECT run_id,policy_version,sources_json FROM public.principal_release_admissions WHERE store_id=current_setting('chainworks.store_id') ORDER BY admitted_at,ctid",
    ).fetch_all(&pool).await?;
    assert_eq!(after.len(), 3);
    assert_eq!(after[0], (allowed.0.to_string(), 0, "[]".into()));
    assert_eq!(after[1], (granted.0.to_string(), 0, "[]".into()));
    let sibling = grant.unwrap();
    assert_eq!(after[2].0, sibling.to_string());
    assert_eq!(after[2].1, 1);
    assert_eq!(
        serde_json::from_str::<Vec<access::SourceProvenance>>(&after[2].2)?,
        [access::SourceProvenance::IdeaSeed {
            run_id: sibling,
            idea_id: granted.1
        }]
    );
    Ok(())
}

#[tokio::test]
async fn p113_idea_pages_skip_payloads_for_denied_candidates() -> Result<()> {
    let pool = crate::pg_fixture::registered("").await?;
    let large = "retained original body ".repeat(48_000);
    let allowed = idea(&pool, "2026-03-01T00:00:00Z", &large).await?;
    let origins = [origin(&pool, allowed).await?, origin(&pool, allowed).await?];
    for _ in 0..69 {
        let denied = idea(&pool, "2026-02-01T00:00:00Z", "private body").await?;
        let source = origin(&pool, denied).await?;
        access::configure(&pool, source, 0, &[deny(source)]).await?;
    }
    let public = idea(&pool, "2026-01-01T00:00:00Z", "public body").await?;
    let reads=Visits::default();
    assert_eq!(db::repos::ideas::list(&pool,false).with_subscriber(reads.clone()).await?.len(),71);
    let eager=reads.take();
    assert_eq!(eager,71);
    let rows=projection::read(&pool,None,false,"reader",|_|true)
        .with_subscriber(reads.clone()).await?;
    assert_eq!(
        rows.iter().map(|row| row.id).collect::<Vec<_>>(),
        [allowed, public]
    );
    assert_eq!(rows[0].body, large);
    let permitted = reads.take();
    assert_eq!(permitted, 2);
    eprintln!("71 candidates / 69 denied: eager body evaluations={eager}, admitted body evaluations={permitted}");
    let admissions: Vec<String> =
        sqlx::query_scalar("SELECT run_id FROM public.principal_release_admissions WHERE store_id=current_setting('chainworks.store_id')")
            .fetch_all(&pool)
            .await?;
    assert_eq!(admissions.len(), 2);
    for origin in origins {
        assert!(admissions.contains(&origin.to_string()));
    }
    Ok(())
}

#[tokio::test]
async fn p113_idea_batch_deduplicates_shared_origins_and_rechecks_later_pages() -> Result<()> {
    let pool = crate::pg_fixture::registered("").await?;
    let id = idea(&pool, "2026-02-01T00:00:00Z", "original").await?;
    let a = origin(&pool, id).await?;
    let b = origin(&pool, id).await?;
    let missing = RunId::new();
    let received =
        projection::admit_run_seeds(&pool, &[a, b, a, missing], "reader", |_| true).await?;
    assert_eq!(received, std::collections::HashSet::from([a, b]));
    let receipts: Vec<(String, String, String)> = sqlx::query_as(
        "SELECT run_id,json_build_object('kind','principal','run_id',run_id,'principal_id',principal_id)::text,sources_json FROM public.principal_release_admissions WHERE store_id=current_setting('chainworks.store_id')",
    )
    .fetch_all(&pool)
    .await?;
    assert_eq!(receipts.len(), 2);
    for (run, who, sources) in receipts {
        assert_eq!(
            serde_json::from_str::<Recipient>(&who)?,
            Recipient::Principal {
                run_id: run.parse()?,
                principal_id: "reader".into()
            }
        );
        assert_eq!(
            serde_json::from_str::<Vec<access::SourceProvenance>>(&sources)?,
            [access::SourceProvenance::IdeaSeed {
                run_id: run.parse()?,
                idea_id: id
            }]
        );
    }
    access::configure(&pool, b, 0, &[deny(b)]).await?;
    assert!(
        projection::admit_run_seeds(&pool, &[a, b], "reader", |_| true)
            .await?
            .is_empty()
    );
    assert!(
        projection::admit_run_seeds(&pool, &[a, b], "another", |run| run == a)
            .await?
            .is_empty()
    );
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM public.principal_release_admissions WHERE store_id=current_setting('chainworks.store_id')")
        .fetch_one(&pool)
        .await?;
    assert_eq!(count, 2);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn p113_idea_reader_captures_outside_writer_and_rechecks_interleaved_revocation() -> Result<()>
{
    let dir = tempfile::tempdir()?;
    let url = format!(
        "{}",
        dir.path().join("ideas.sqlite").display()
    );
    let pool = crate::pg_fixture::registered(&url).await?;
    let id = idea(&pool, "2026-01-01T00:00:00Z", "retained secret").await?;
    let run = origin(&pool, id).await?;
    let captured = std::sync::Arc::new(tokio::sync::Notify::new());
    let (release, resume) = tokio::sync::oneshot::channel::<()>();
    let resume = std::sync::Mutex::new(Some(resume));
    let reader = tokio::spawn({
        let pool = pool.clone();
        let captured = captured.clone();
        async move {
            projection::read(&pool, Some(id), true, "reader", move |_| {
                if let Some(first) = resume.lock().unwrap().take() {
                    captured.notify_one();
                    tokio::task::block_in_place(|| first.blocking_recv()).unwrap();
                }
                true
            })
            .await
        }
    });
    // BEGIN alone does not order PostgreSQL writers. Pause the first read
    // after capturing the policy, then commit a real P113 revocation. The
    // previous snapshot must be discarded before any bytes are released.
    tokio::time::timeout(std::time::Duration::from_secs(10), captured.notified()).await?;
    assert_eq!(access::configure(&pool, run, 0, &[deny(run)]).await?, 1);
    release.send(()).unwrap();
    assert!(reader.await??.is_empty());
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM public.principal_release_admissions WHERE store_id=current_setting('chainworks.store_id')")
        .fetch_one(&pool)
        .await?;
    assert_eq!(count, 0);
    Ok(())
}

#[tokio::test]
async fn p113_idea_keyset_keeps_public_order_for_tied_timestamps() -> Result<()> {
    let pool = crate::pg_fixture::registered("").await?;
    let ids = (1..=68u128)
        .rev()
        .map(|n| IdeaId::from(uuid::Uuid::from_u128(n)))
        .collect::<Vec<_>>();
    for id in &ids {
        sqlx::query("INSERT INTO ideas(id,title,body,created_at) VALUES($1,'project','body','2026-03-01T00:00:00Z')")
            .bind(id.to_string()).execute(&pool).await?;
    }
    origin(&pool, ids[0]).await?;
    let projected = projection::read(&pool, None, false, "reader", |_| true).await?;
    assert_eq!(projected.into_iter().map(|i| i.id).collect::<Vec<_>>(), ids);
    Ok(())
}
