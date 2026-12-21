//! Read both proofs at the same owner frontier as the compact search release guard.
use crate::{
    review_storage::{bounded, StorageError, REMOTE_DEADLINE},
    session_store::{self, authority::native},
};
use anyhow::{ensure, Result};
use sqlx::PgPool;

mod changes;
pub use changes::{commit_owned, Change, Target};
pub(crate) use changes::{initial, replace, verify_snapshot};

#[derive(sqlx::FromRow, Debug, PartialEq, Eq)]
pub struct Admission {
    pub revision: i64,
    pub enabled: bool,
    pub reason: String,
    pub proof_json: Option<String>,
    pub search_enabled: bool,
    pub search_reason: String,
    pub search_proof_json: Option<String>,
}

/// The supervisor appends its own suffix. Keep the existing per-installation
/// lock even when every historical connection is occupied. No metadata or
/// existence probe is needed for an installed owner.
pub async fn attestation_lock_base(pool: &PgPool) -> Result<std::path::PathBuf> {
    let store = session_store::get(pool).ok_or(StorageError::Unavailable)?;
    native::require_confirmed(&store)?;
    let objects = session_store::connection::objects(pool)?;
    let path = objects.parent().ok_or(StorageError::Integrity)?.join("attestation");
    ensure!(path.is_absolute(), StorageError::Unavailable);
    Ok(path)
}

/// The source and executable verifier still checks these bytes before admission.
/// A disabled search has a full decision row and no compact release grant.
pub async fn read(pool: &PgPool) -> Result<Admission> {
    let store = session_store::get(pool).ok_or(StorageError::Unavailable)?;
    let _guard = tokio::time::timeout(REMOTE_DEADLINE, session_store::publication_read(pool))
        .await
        .map_err(|_| StorageError::Unavailable)?
        .ok_or(StorageError::Unavailable)?;
    read_confirmed(&store).await
}

pub(crate) async fn read_owned(store: &session_store::Store) -> Result<Admission> {
    let _guard = tokio::time::timeout(REMOTE_DEADLINE, store.publication_read())
        .await
        .map_err(|_| StorageError::Unavailable)?;
    read_confirmed(store).await
}

const CHECKED: &str = include_str!("admission/checked.sql");

async fn read_confirmed(store: &session_store::Store) -> Result<Admission> {
    native::require_confirmed(store).map_err(|_| StorageError::Unavailable)?;
    let row=bounded(sqlx::query_as(CHECKED
    ).bind(&store.id).bind(&store.digest).bind(store.execution_confirmed()).fetch_one(&store.pg)).await?;
    native::require_confirmed(&store).map_err(|_| StorageError::Unavailable)?;
    Ok(row)
}

/// A decision verified before entering the write transaction. Keep the exact
/// row, including both proofs. A re-attestation is a new decision even when
/// it authorizes the same executable.
pub struct StartPermit {
    owner: std::sync::Weak<session_store::Store>,
    decision: Admission,
}

impl StartPermit {
    pub async fn bind(pool: &PgPool, decision: Admission) -> Result<Self> {
        let store = session_store::get(pool).ok_or(StorageError::Unavailable)?;
        let fixture = std::env::var("MODE").as_deref() == Ok("test")
            && crate::review_storage::is_fixture_backend(pool).await?;
        ensure!(fixture || decision.enabled && decision.proof_json.is_some()
            && crate::review_storage::backend_is_production_verified(pool).await?,
            "review_storage_native_proof_required");
        Ok(Self { owner: std::sync::Arc::downgrade(&store), decision })
    }

    pub async fn require_tx(&self, pool: &PgPool, conn: &mut sqlx::PgConnection) -> Result<()> {
        let store = session_store::get(pool).ok_or(StorageError::Unavailable)?;
        ensure!(session_store::connection::identity(conn).await? == store.id, "execution_owner_changed");
        self.check(&store, conn).await
    }

    pub(crate) async fn check(&self, store: &std::sync::Arc<session_store::Store>,
                              conn: &mut sqlx::PgConnection) -> Result<()> {
        ensure!(self.owner.ptr_eq(&std::sync::Arc::downgrade(store)), "execution_owner_changed");
        native::require_confirmed(store)?;
        // Policy replacement locks the frontier for update. Hold both locks
        // through the commit of the run, journal and first dispatch.
        let current: Admission = sqlx::query_as(concat!(include_str!("admission/checked.sql"), " FOR SHARE OF f,a"))
            .bind(&store.id).bind(&store.digest).bind(store.execution_confirmed())
            .fetch_one(conn).await?;
        ensure!(current == self.decision, "review_storage_admission_conflict");
        Ok(())
    }

    #[cfg(test)]
    pub(crate) async fn isolated(store: &std::sync::Arc<session_store::Store>) -> Result<Self> {
        Ok(Self { owner: std::sync::Arc::downgrade(store), decision: read_confirmed(store).await? })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{write_class::WriteLane, writer};
    use sqlx::PgPool;
    use std::sync::Arc;

    const PROOF: &str =
        r#"{ "bilingual_search_quality" : {"passed":true}, "source_sha256":"stale" }"#;

    struct Fixture {
        _root: tempfile::TempDir,
        db: PgPool,
        pg: PgPool,
        id: String,
    }

    impl Fixture {
        async fn new() -> Result<Self> {
            let pg = crate::pg_fixture::server().await?;
            crate::review_storage::verify_backend(&pg).await?;
            let root = tempfile::tempdir()?;
            let db = crate::pg_fixture::open(&format!(
                "{}",
                root.path().join("control.sqlite").display()
            ))
            .await?;
            writer::register_shared_writer(&db, Arc::new(writer::DbWriter::new(db.clone())))
                .await?;
            sqlx::query("UPDATE review_storage_admission SET revision=7,search_enabled=1,search_reason='search_quality_proof_verified',search_proof_json=$1 WHERE singleton=1")
                .bind(PROOF).execute(&db).await?;
            crate::pg_fixture::require_owner(&db, pg.clone()).await?;
            let id = session_store::get(&db).unwrap().id.clone();
            Ok(Self {
                _root: root,
                db,
                pg,
                id,
            })
        }

        async fn unavailable(&self) {
            let err = read(&self.db).await.unwrap_err();
            assert!(
                matches!(
                    err.downcast_ref::<StorageError>(),
                    Some(StorageError::Unavailable)
                ),
                "wrong admission error: {err:#}"
            );
        }

        async fn close(self) -> Result<()> {
            if let Some(writer) = writer::shared_writer_for(&self.db).await {
                writer.shutdown().await;
            }
            self.db.close().await;
            sqlx::query("DELETE FROM public.session_stores WHERE store_id=$1")
                .bind(&self.id)
                .execute(&self.pg)
                .await?;
            Ok(())
        }
    }

    #[tokio::test]
    #[ignore = "isolated PostgreSQL"]
    async fn exact_admission_proof_survives_exhausted_local_pool() -> Result<()> {
        let f = Fixture::new().await?;
        let mut held = Vec::new();
        for _ in 0..f.db.options().get_max_connections() {
            held.push(f.db.acquire().await?);
        }
        let row = tokio::time::timeout(REMOTE_DEADLINE, read(&f.db)).await??;
        assert_eq!(
            row,
            Admission {
                revision: 7,
                enabled: false,
                reason: "native_proof_required".into(),
                proof_json: None,
                search_enabled: true,
                search_reason: "search_quality_proof_verified".into(),
                search_proof_json: Some(PROOF.into())
            }
        );
        // The authorization cut must be visible to existing delivery checks
        // before any historical projection connection becomes available.
        let disable = |revision, target| {
            commit_owned(&f.db, revision, Change::Disable(target))
        };
        use Target::*;
        assert_eq!(disable(6, Placement).await?, false);
        assert_eq!(read(&f.db).await?, row);
        assert_eq!(tokio::time::timeout(REMOTE_DEADLINE, disable(7, Placement)).await??, true);
        let next = read(&f.db).await?;
        assert_eq!(next.revision, 8);
        assert!(!next.enabled && next.search_enabled);
        assert_eq!(next.search_proof_json, row.search_proof_json);
        assert_eq!(disable(7, Search).await?, false);
        assert_eq!(disable(8, Search).await?, true);
        let final_row = read(&f.db).await?;
        assert_eq!(final_row.revision, 9);
        assert!(!final_row.search_enabled && !final_row.enabled);
        assert_eq!(final_row.search_reason, "operator_disabled");
        assert_eq!(final_row.search_proof_json, row.search_proof_json);
        assert_eq!(sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM public.publication_guards WHERE store_id=$1
             AND relation='review_storage_admission'").bind(&f.id).fetch_one(&f.pg).await?, 0);
        drop(held);
        session_store::flush_execution(&f.db).await?;
        let local: Admission = sqlx::query_as(
            "SELECT revision,enabled=1 AS enabled,reason,proof_json,
                    search_enabled=1 AS search_enabled,search_reason,search_proof_json
             FROM review_storage_admission WHERE singleton=1")
            .fetch_one(&f.db).await?;
        assert_eq!(local, final_row);
        f.close().await
    }

    #[tokio::test]
    #[ignore = "isolated PostgreSQL"]
    async fn disabling_search_removes_only_the_committed_grant() -> Result<()> {
        let f = Fixture::new().await?;
        let op = "review_storage.admission_disable";
        for rollback in [true, false] {
            let mut tx = writer::begin_registered_immediate_transaction(
                &f.db,
                writer::class_a_operation(op, WriteLane::OperatorCommand, "7:search".to_owned()),
                op,
            )
            .await?;
            sqlx::query("UPDATE review_storage_admission SET revision=revision+1,search_enabled=0,search_reason='operator_disabled' WHERE singleton=1 AND revision=7")
                .execute(&mut **tx).await?;
            if rollback {
                tx.rollback().await?;
            } else {
                tx.commit().await?;
            }
            let row = read(&f.db).await?;
            assert_eq!(row.revision, if rollback { 7 } else { 8 });
            assert_eq!(row.search_enabled, rollback);
            assert_eq!(row.search_proof_json.as_deref(), Some(PROOF));
        }
        f.close().await
    }

    #[tokio::test]
    #[ignore = "isolated PostgreSQL"]
    async fn quarantine_missing_proof_and_stale_guard_never_fall_back_to_local_admission(
    ) -> Result<()> {
        let f = Fixture::new().await?;
        sqlx::query("INSERT INTO public.publication_guards(store_id,relation,identity,facts) VALUES($1,'review_source_quarantine','test','{}'::jsonb)").bind(&f.id).execute(&f.pg).await?;
        f.unavailable().await;
        assert!(commit_owned(&f.db, 7, Change::Disable(Target::Search)).await.is_err());
        sqlx::query("DELETE FROM public.publication_guards WHERE store_id=$1 AND relation='review_source_quarantine'").bind(&f.id).execute(&f.pg).await?;
        assert_eq!(read(&f.db).await?.revision, 7);
        for revision in [8, 7] {
            sqlx::query("UPDATE public.publication_guards SET facts=jsonb_set(facts,'{revision}',to_jsonb($2::bigint))
                WHERE store_id=$1 AND relation='review_storage_admission'").bind(&f.id).bind(revision as i64).execute(&f.pg).await?;
            if revision == 8 {
                f.unavailable().await;
                assert!(commit_owned(&f.db, 7, Change::Disable(Target::Placement)).await.is_err());
            } else {
                assert_eq!(read(&f.db).await?.revision, 7);
            }
        }
        sqlx::query(
            "UPDATE public.publication_guards SET facts=facts-'search_proof_json'
            WHERE store_id=$1 AND relation='control_review_storage_admission'",
        )
        .bind(&f.id)
        .execute(&f.pg)
        .await?;
        f.unavailable().await;
        f.close().await
    }
}
