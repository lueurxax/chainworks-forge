//! Bound candidates use a disposable PostgreSQL namespace per test. The
//! execution frontier advances only for control-plane operations, so its
//! stability across preparation also detects a return to SQLite staging.
use super::*;
use crate::{
    review_storage::{self as storage, bodies, cleanup},
    session_store, writer,
};
use anyhow::Context;
use domain::ids::IdeaId;
use sqlx::postgres::PgPoolOptions;
use std::sync::Arc;

const OUTPUT: &str = "proposal_review_alpha";
const CONTENT: &str = "review candidate";
const KEY: &str = "stable-request";
struct Fixture {
    _root: tempfile::TempDir,
    url: String,
    db: PgPool,
    pg: PgPool,
    id: String,
    run: RunId,
}

impl Fixture {
    async fn database(url: &str) -> Result<PgPool> {
        let db = crate::pg_fixture::registered(url).await?;
        Ok(db)
    }

    async fn new(connections: u32) -> Result<Self> {
        let root = tempfile::tempdir()?;
        let url = format!(
            "{}",
            root.path().join("candidate.sqlite").display()
        );
        let db = Self::database(&url).await?;
        let run = RunId::new();
        let idea = IdeaId::new();
        sqlx::query("INSERT INTO ideas(id,title,body,created_at) VALUES($1,'test','test','2020-01-01T00:00:00Z')")
            .bind(idea.to_string()).execute(&db).await?;
        sqlx::query("INSERT INTO runs(id,idea_id,status,current_state,workflow_id,workflow_title,workspace_root,artifact_root,started_at)
           VALUES($1,$2,'running','prepare','test','test','/fixture','/fixture/output','2020-01-01T00:00:00Z')")
            .bind(run.to_string()).bind(idea.to_string()).execute(&db).await?;
        let pg = crate::pg_fixture::server_with(sqlx::postgres::PgPoolOptions::new().max_connections(connections)).await?;
        storage::verify_backend(&pg).await?;
        crate::pg_fixture::require_owner(&db, pg.clone()).await?;
        let id = session_store::get(&db)
            .context("missing execution store")?
            .id
            .clone();
        Ok(Self {
            _root: root,
            url,
            db,
            pg,
            id,
            run,
        })
    }

    async fn frontier(&self) -> Result<i64> {
        Ok(sqlx::query_scalar(
            "SELECT applied_seq FROM public.execution_frontiers WHERE store_id=$1",
        )
        .bind(&self.id)
        .fetch_one(&self.pg)
        .await?)
    }

    fn manifest(&self, route: &Route) -> Manifest {
        Manifest {
            schema_version: 1,
            run_id: self.run.to_string(),
            backend: route.backend.clone(),
            expected_generation: 0,
            inputs: vec![],
            absences: vec![],
            outputs: BTreeMap::from([(
                OUTPUT.into(),
                BodyRef {
                    access_scope_id: format!("workflow-output:{}/{OUTPUT}", self.run),
                    sha256: sha256_hex(CONTENT.as_bytes()),
                    size_bytes: CONTENT.len() as i64,
                    mime_type: "text/plain".into(),
                },
            )]),
            remote_outputs: if route.backend == POSTGRES_BACKEND {
                BTreeSet::from([OUTPUT.into()])
            } else {
                BTreeSet::new()
            },
            sources: BTreeMap::new(),
            decisions: BTreeMap::new(),
        }
    }

    async fn reserve(&self, route: &Route) -> Result<PreparedCandidate> {
        reserve(
            &self.db,
            route,
            self.manifest(route),
            KEY,
            &sha256_hex(KEY.as_bytes()),
        )
        .await
    }

    async fn close(&self) {
        if let Some(writer) = writer::shared_writer_for(&self.db).await {
            writer.shutdown().await;
        }
        self.db.close().await;
    }

    async fn reopen(&mut self) -> Result<()> {
        self.close().await;
        self.db = Self::database(&self.url).await?;
        crate::pg_fixture::require_owner(&self.db, self.pg.clone()).await?;
        Ok(())
    }

    async fn finish(self) -> Result<()> {
        self.close().await;
        let mut tx = self.pg.begin().await?;
        sqlx::query("DELETE FROM public.run_progress WHERE store_id=$1")
            .bind(&self.id)
            .execute(&mut *tx)
            .await?;
        sqlx::query("DELETE FROM public.session_stores WHERE store_id=$1")
            .bind(&self.id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        self.pg.close().await;
        Ok(())
    }
}

#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn direct_preparation_protects_physical_publish_and_cleans_displaced_epoch() -> Result<()> {
    // The producer cannot acquire a second connection for the post-lock lease.
    let f = Fixture::new(1).await?;
    storage::install_backend(&f.db, f.pg.clone()).await?;
    let route = crate::pg_fixture::require_route(&f.db, f.run, 1, POSTGRES_BACKEND).await?;
    let before = f.frontier().await?;
    // Neither publication nor its validation pins may require a SQLite checkout.
    let mut connections = Vec::new();
    for _ in 0..f.db.options().get_max_connections() {
        connections.push(f.db.acquire().await?);
    }
    let candidate = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        let current = session_store::authority::guards::route(&f.db, f.run).await?;
        assert_eq!(current, route, "guarded route is stale");
        let candidate = f.reserve(&route).await?;
        let values = BTreeMap::from([(OUTPUT.into(), CONTENT.into())]);
        let store = session_store::get(&f.db).context("missing execution store")?;
        let root = &store.body_root;
        let body = &candidate.manifest.outputs[OUTPUT];
        let corrupt = BTreeMap::from([(OUTPUT.into(), CONTENT.to_uppercase())]);
        let error = candidate
            .retain_for_validation(root, &corrupt, &BTreeMap::new())
            .unwrap_err();
        assert!(matches!(
            error.downcast_ref(),
            Some(StorageError::Integrity)
        ));
        assert!(!storage::body_cache::contains(root, body));
        let (_, _pins) = storage::body_cache::preparation(async {
            candidate.retain_for_validation(root, &values, &BTreeMap::new())?;
            // An identical retry must share the same validation pin.
            candidate.retain_for_validation(root, &values, &BTreeMap::new())
        })
        .await?;
        assert_eq!(
            &*storage::body_cache::read_for_validation(root, body)?,
            CONTENT.as_bytes()
        );
        let mut other = body.clone();
        other.access_scope_id = format!("workflow-output:{}/proposal_review_beta", f.run);
        assert!(!storage::body_cache::contains(root, &other));
        let mut changed = candidate.clone();
        changed.manifest.expected_generation += 1;
        let invalid = publish_postgres(&f.db, &changed, &values).await;
        assert!(invalid.is_err(), "accepted an altered producer manifest");
        let physical: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM public.review_storage_candidates WHERE candidate_id=$1",
        )
        .bind(&candidate.candidate_id)
        .fetch_one(&f.pg)
        .await?;
        assert_eq!(physical, 0, "an altered manifest produced physical rows");
        tokio::try_join!(
            ensure_publication_lease(&f.db, &candidate),
            publish_postgres(&f.db, &candidate, &values),
        )?;
        renew(&f.db, &candidate).await?;
        mark_prepared(&f.db, &candidate).await?;
        assert!(!bodies::path(root, body)?.try_exists()?);
        let retry = f.reserve(&route).await?;
        assert_eq!(retry.candidate_id, candidate.candidate_id);
        Ok::<_, anyhow::Error>(candidate)
    })
    .await
    .context("bound preparation blocked on a pool checkout")??;
    drop(connections);
    let status:(String,i64,i64,i64)=sqlx::query_as(
        "SELECT state,lease_until_ms,gc_retry_after_ms,
            (SELECT COUNT(*) FROM public.publication_candidate_objects o WHERE o.store_id=c.store_id AND o.candidate_id=c.candidate_id)
          FROM public.publication_candidates c WHERE c.store_id=$1 AND c.candidate_id=$2")
       .bind(&f.id).bind(&candidate.candidate_id).fetch_one(&f.pg).await?;
    assert_eq!(status.0, "prepared");
    assert_eq!(status.1, status.2);
    assert!(status.1 > Utc::now().timestamp_millis());
    assert_eq!(status.3, 1);
    assert_eq!(f.frontier().await?, before);
    let window = storage::recovery::begin_backup(&f.db, &f._root.path().join("backup")).await?;
    let frozen = f.reserve(&route).await.unwrap_err();
    assert!(
        matches!(frozen.downcast_ref(), Some(StorageError::RouteChanged)),
        "{frozen:#}"
    );
    storage::recovery::cancel_backup(&f.db, &window.backup_id).await?;
    let restored = f.reserve(&route).await?;
    assert_eq!(restored.candidate_id, candidate.candidate_id);
    renew(&f.db, &candidate).await?;
    let local = crate::pg_fixture::interrupt_epoch(&f.db,f.run).await?;
    assert!(renew(&f.db, &candidate).await.is_err());
    assert!(mark_prepared(&f.db, &candidate).await.is_err());
    let mut tx = writer::begin_repository_transaction(&f.db, "review_storage.reader_pin").await?;
    sqlx::query("INSERT INTO review_storage_reader_pins VALUES('retained',$1,$2)")
        .bind(&candidate.candidate_id)
        .bind(Utc::now().timestamp_millis() + CANDIDATE_LEASE_MS)
        .execute(&mut **tx)
        .await?;
    tx.commit().await?;
    let pinned = f.reserve(&local).await.unwrap_err();
    assert!(
        matches!(pinned.downcast_ref(), Some(StorageError::CandidateExpired)),
        "{pinned:#}"
    );
    cleanup::release_reader(&f.db, "retained").await?;
    let replacement = f.reserve(&local).await?;
    assert_ne!(replacement.candidate_id, candidate.candidate_id);
    native::visible(&f.db).await?;
    let displaced:(String,String,Option<String>)=sqlx::query_as(
        "SELECT state,displaced_manifest_json,local_successor_id FROM review_storage_cleanup WHERE candidate_id=$1")
        .bind(&candidate.candidate_id).fetch_one(&f.db).await?;
    assert_eq!(
        displaced,
        (
            "deleting".into(),
            serde_json::to_string(&candidate.manifest)?,
            None
        )
    );
    cleanup::finish_candidate(&f.db, &candidate.candidate_id).await?;
    let remaining:i64=sqlx::query_scalar("SELECT (SELECT COUNT(*) FROM public.review_storage_candidates WHERE candidate_id=$1)
           +(SELECT COUNT(*) FROM public.publication_candidate_objects WHERE store_id=$2 AND candidate_id=$1)
           +(SELECT COUNT(*) FROM public.publication_candidates WHERE store_id=$2 AND candidate_id=$1)")
        .bind(&candidate.candidate_id).bind(&f.id).fetch_one(&f.pg).await?;
    assert_eq!(remaining, 0);
    let active: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM public.publication_candidates c
         JOIN public.publication_candidate_objects o USING(store_id,candidate_id)
         WHERE c.store_id=$1 AND c.candidate_id=$2 AND c.route_epoch=$3 AND c.state='reserved')"
    ).bind(&f.id).bind(&replacement.candidate_id).bind(replacement.route_epoch).fetch_one(&f.pg).await?;
    assert!(active, "collection deleted the replacement's live reference");
    f.finish().await
}

#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn duplicate_reserve_survives_restart_and_only_completed_cleanup_allows_rebuild() -> Result<()>
{
    let mut f = Fixture::new(4).await?;
    let route = storage::route(&f.db, f.run).await?;
    let (a, b) = tokio::try_join!(f.reserve(&route), f.reserve(&route))?;
    assert_eq!(a.candidate_id, b.candidate_id);
    let conflict = reserve(
        &f.db,
        &route,
        f.manifest(&route),
        KEY,
        &sha256_hex(b"changed"),
    )
    .await
    .unwrap_err();
    assert!(matches!(
        conflict.downcast_ref::<crate::repos::workflow_outputs::OutputError>(),
        Some(crate::repos::workflow_outputs::OutputError::IdempotencyConflict)
    ));
    mark_prepared(&f.db, &a).await?;
    f.reopen().await?;
    let state: String =
        sqlx::query_scalar("SELECT state FROM review_storage_candidates WHERE candidate_id=$1")
            .bind(&a.candidate_id)
            .fetch_one(&f.db)
            .await?;
    assert_eq!(state, "prepared");
    assert!(!cleanup::mark_candidate(&f.db, &a.candidate_id).await?);
    let root = bodies::root_for_conn(&mut *f.db.acquire().await?).await?;
    let body = &a.manifest.outputs[OUTPUT];
    let actual = bodies::put(
        &root,
        &body.access_scope_id,
        CONTENT.as_bytes(),
        &body.mime_type,
    )
    .await?;
    assert_eq!(&actual, body);
    let mut tx = writer::begin_repository_transaction(&f.db, "review_storage.cleanup_mark").await?;
    sqlx::query("UPDATE review_storage_candidates SET lease_until_ms=0 WHERE candidate_id=$1")
        .bind(&a.candidate_id)
        .execute(&mut **tx)
        .await?;
    tx.commit().await?;
    assert!(renew(&f.db, &a).await.is_err());
    assert!(cleanup::mark_candidate(&f.db, &a.candidate_id).await?);
    assert!(f.reserve(&route).await.is_err());
    assert!(reserve(
        &f.db,
        &route,
        f.manifest(&route),
        "other",
        &sha256_hex(b"other")
    )
    .await
    .is_err());
    cleanup::finish_candidate(&f.db, &a.candidate_id).await?;
    assert!(!bodies::path(&root, body)?.exists());
    let rebuilt = f.reserve(&route).await?;
    assert_eq!(rebuilt.candidate_id, a.candidate_id);
    native::visible(&f.db).await?;
    let state:(String,i64)=sqlx::query_as(
        "SELECT c.state,(SELECT COUNT(*) FROM review_storage_cleanup WHERE candidate_id=c.candidate_id)
         FROM review_storage_candidates c WHERE c.candidate_id=$1")
        .bind(&a.candidate_id).fetch_one(&f.db).await?;
    assert_eq!(state, ("reserved".into(), 0));
    f.finish().await
}

#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn lifecycle_checks_due_work_and_reclaims_only_unpinned_objects_without_local_connections(
) -> Result<()> {
    let mut f = Fixture::new(4).await?;
    storage::install_backend(&f.db, f.pg.clone()).await?;
    let route = crate::pg_fixture::require_route(&f.db, f.run, 1, POSTGRES_BACKEND).await?;
    let a = f.reserve(&route).await?;
    mark_prepared(&f.db, &a).await?;
    let other = reserve(
        &f.db,
        &route,
        f.manifest(&route),
        "other",
        &sha256_hex(b"other"),
    )
    .await?;
    let store = session_store::get(&f.db).unwrap();
    let body = &a.manifest.outputs[OUTPUT];
    let actual = bodies::put(
        &store.body_root,
        &body.access_scope_id,
        CONTENT.as_bytes(),
        &body.mime_type,
    )
    .await?;
    assert_eq!(&actual, body);
    let path = bodies::path(&store.body_root, body)?;
    let mut tx = writer::begin_repository_transaction(&f.db, "review_storage.cleanup_mark").await?;
    sqlx::query("UPDATE review_storage_candidates SET lease_until_ms=0 WHERE candidate_id=$1")
        .bind(&a.candidate_id)
        .execute(&mut **tx)
        .await?;
    tx.commit().await?;
    let before = f.frontier().await?;
    let mut held = Vec::new();
    for _ in 0..f.db.options().get_max_connections() {
        held.push(f.db.acquire().await?);
    }
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        let tick = storage::lifecycle::step(&f.db).await?;
        assert_eq!((tick.cleanup_attempted, tick.cleanup_completed), (1, 1));
        assert!(path.exists(), "shared by active lease");
        assert_eq!(f.frontier().await?, before);
        assert_eq!(storage::lifecycle::step(&f.db).await?.cleanup_attempted, 0);
        Ok::<(), anyhow::Error>(())
    })
    .await??;
    drop(held);
    f.reopen().await?;
    storage::install_backend(&f.db, f.pg.clone()).await?;
    let mut tx = writer::begin_repository_transaction(&f.db, "review_storage.cleanup_mark").await?;
    sqlx::query("UPDATE review_storage_candidates SET lease_until_ms=0 WHERE candidate_id=$1")
        .bind(&other.candidate_id)
        .execute(&mut **tx)
        .await?;
    tx.commit().await?;
    let mut held = Vec::new();
    for _ in 0..f.db.options().get_max_connections() {
        held.push(f.db.acquire().await?);
    }
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        let lease = cleanup::producer_lock(&store.body_root,&other.candidate_id).await?;
        let tick=storage::lifecycle::step(&f.db).await?;
        assert_eq!((tick.cleanup_completed,tick.cleanup_deferred),(0,1));
        assert!(path.exists());
        drop(lease);
        assert!(f.reserve(&route).await.is_err(),"deleting scoped object must fence rematerialization");
        let later: i64=sqlx::query_scalar("SELECT (facts->>'retry_after_ms')::bigint FROM public.publication_guards WHERE store_id=$1 AND relation='review_storage_cleanup' AND identity=$2 AND facts->>'state'='deleting'")
            .bind(&f.id).bind(&other.candidate_id).fetch_one(&f.pg).await?;
        assert!(later>0);
        Ok::<(),anyhow::Error>(())
    }).await??;
    drop(held);
    f.reopen().await?;
    storage::install_backend(&f.db, f.pg.clone()).await?;
    tokio::time::sleep(std::time::Duration::from_millis(1001)).await;
    let before = f.frontier().await?;
    let mut held = Vec::new();
    for _ in 0..f.db.options().get_max_connections() {
        held.push(f.db.acquire().await?);
    }
    let tick = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        storage::lifecycle::step(&f.db),
    )
    .await??;
    assert_eq!((tick.cleanup_attempted, tick.cleanup_completed), (1, 1));
    assert_eq!(f.frontier().await?, before);
    assert!(!path.exists());
    drop(held);
    f.reopen().await?;
    let rebuilt = f.reserve(&route).await?;
    assert_eq!(rebuilt.candidate_id, a.candidate_id);
    f.finish().await
}

#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn active_lease_cannot_use_an_identical_candidate_from_another_store() -> Result<()> {
    let a = Fixture::new(1).await?;
    let b = Fixture::new(1).await?;
    let route = crate::pg_fixture::require_route(&a.db, a.run, 1, POSTGRES_BACKEND).await?;
    let candidate = a.reserve(&route).await?;
    // The primary key includes the store. A matching candidate UUID, run,
    // hash, epoch and manifest in a different store confer no authority.
    let inserted = sqlx::query(
        "INSERT INTO public.publication_candidates
         (store_id,candidate_id,run_id,route_epoch,expected_generation,idempotency_key,
          request_hash,manifest_hash,lease_until_ms,state,manifest_json,gc_retry_after_ms)
         SELECT $3,candidate_id,run_id,route_epoch,expected_generation,idempotency_key,
                request_hash,manifest_hash,lease_until_ms,state,manifest_json,gc_retry_after_ms
           FROM public.publication_candidates WHERE store_id=$1 AND candidate_id=$2",
    )
    .bind(&a.id)
    .bind(&candidate.candidate_id)
    .bind(&b.id)
    .execute(&a.pg)
    .await?;
    assert_eq!(inserted.rows_affected(), 1);
    assert!(live_publication_lease(&a.db, None, &candidate, Utc::now().timestamp_millis()).await?);
    let expired = sqlx::query(
        "UPDATE public.publication_candidates SET lease_until_ms=0
         WHERE store_id=$1 AND candidate_id=$2",
    )
    .bind(&a.id)
    .bind(&candidate.candidate_id)
    .execute(&a.pg)
    .await?;
    assert_eq!(expired.rows_affected(), 1);
    assert!(!live_publication_lease(&a.db, None, &candidate, Utc::now().timestamp_millis()).await?);
    assert!(renew(&a.db, &candidate).await.is_err());
    assert!(mark_prepared(&a.db, &candidate).await.is_err());
    let state: String = sqlx::query_scalar(
        "SELECT state FROM public.publication_candidates WHERE store_id=$1 AND candidate_id=$2",
    )
    .bind(&b.id)
    .bind(&candidate.candidate_id)
    .fetch_one(&b.pg)
    .await?;
    assert_eq!(state, "reserved");
    a.finish().await?;
    b.finish().await
}
