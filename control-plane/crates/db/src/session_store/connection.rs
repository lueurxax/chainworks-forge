//! PostgreSQL command connections and the native publisher use the same
//! authenticated endpoint, immutable owner and execution frontier. No command
//! connection is handed to the daemon before cold reconciliation succeeds.
use super::{authority::native, backup::native::Owner, register, Execution, Slot, Store};
use anyhow::{ensure, Context, Result};
use sqlx::{PgConnection, PgPool};
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub const REVISION: i64 = 150;

pub(crate) async fn require_revision(conn: &mut PgConnection) -> Result<()> {
    let actual:i64=sqlx::query_scalar("SELECT forge.revision()").fetch_one(conn).await?;
    ensure!(actual==REVISION,"incompatible_execution_schema");
    Ok(())
}

impl Execution {
    pub fn owner_id(&self) -> &str {
        &self.store.id
    }

    /// The caller retained the authenticated PgConnectOptions. In particular
    /// this must not reconstruct a URL from process environment or filenames.
    pub async fn repositories(&self, lease: super::lease::Lease) -> Result<PgPool> {
        self.repository_pool(lease, self.store.pg.options().get_max_connections())
            .await
    }

    /// Keep connection checkout policy and lease authentication common to
    /// both pools. A command pool may be narrower than the snapshot readers.
    pub async fn repository_pool(&self, lease: super::lease::Lease, limit: u32) -> Result<PgPool> {
        let store = &self.store;
        ensure!(
            limit > 0 && limit <= store.pg.options().get_max_connections(),
            "invalid_command_capacity"
        );
        native::require_confirmed(store)?;
        let slot = Arc::new(Slot::new());
        slot.set(store.clone())
            .map_err(|_| anyhow::anyhow!("duplicate_execution_owner"))?;
        let owner = slot.clone();
        let pg = store
            .pg
            .options()
            .clone()
            .min_connections(store.pg.options().get_min_connections().min(limit))
            .max_connections(limit)
            .acquire_timeout(crate::review_storage::REMOTE_DEADLINE)
            .after_connect(move |conn, _| {
                let owner = owner.clone();
                Box::pin(async move {
                    let store = owner.get().expect("installed execution owner");
                    lease.join(conn).await?;
                    bind(conn, store).await
                })
            })
            .connect_with((*store.pg.connect_options()).clone())
            .await?;
        register(&pg, &slot);
        tracing::info!(store_id=%store.id, binding_sha256=%store.digest,
            "PostgreSQL execution owner admitted");
        Ok(pg)
    }

    pub async fn admit(pg: PgPool, id: uuid::Uuid, objects: &Path) -> Result<Self> {
        let owner = Owner::fresh(id)?;
        // A missing installation, an imported namespace, or a stale binding is
        // never treated as a fresh launch. Provisioning is an admin operation.
        // The repository path must deliver pending progress with the registered
        // writer. Only that path can handle file exports and unversioned runs.
        // start_progress drains these obligations before worker/API admission.
        let app = Self::verified(pg, &owner, objects).await?;
        ensure!(
            app.owner_id() == id.to_string(),
            "execution_binding_changed"
        );
        Ok(app)
    }
}

async fn bind(conn: &mut PgConnection, store: &Store) -> Result<(), sqlx::Error> {
    let objects = store
        .object_root
        .as_ref()
        .and_then(|p| p.to_str())
        .ok_or_else(|| sqlx::Error::Protocol("invalid_execution_objects".into()))?;
    sqlx::query(
        "SELECT set_config('chainworks.store_id',s.store_id,false),
                set_config('chainworks.objects',$3,false),
                set_config('chainworks.review_instance',$5,false),
                set_config('search_path','pg_catalog,forge,public',false),
                set_config('TimeZone','UTC',false)
           FROM public.session_stores s JOIN public.execution_frontiers f USING(store_id)
          WHERE s.store_id=$1 AND s.import_sha256=$2
            AND current_setting('synchronous_commit')='on'
            AND NOT pg_is_in_recovery() AND forge.revision()=$4
            AND NOT EXISTS (SELECT 1 FROM public.publication_guards q
                WHERE q.store_id=s.store_id AND q.relation='review_source_quarantine')",
    )
    .bind(&store.id)
    .bind(&store.digest)
    .bind(objects)
    .bind(REVISION)
    .bind(&store.review_identity)
    .fetch_one(conn)
    .await?;
    Ok(())
}

pub fn objects(pool: &PgPool) -> Result<PathBuf> {
    super::get(pool)
        .and_then(|store| store.object_root.clone())
        .context("missing_execution_objects")
}

pub async fn connection_objects(conn: &mut PgConnection) -> Result<PathBuf> {
    let root: String = sqlx::query_scalar("SELECT current_setting('chainworks.objects')")
        .fetch_one(conn)
        .await?;
    let root = PathBuf::from(root);
    ensure!(root.is_absolute(), "invalid_execution_objects");
    Ok(root)
}

pub async fn identity(conn: &mut PgConnection) -> Result<String> {
    Ok(sqlx::query_scalar(
        "SELECT store_id FROM public.session_stores
          WHERE store_id=current_setting('chainworks.store_id')
            AND current_setting('synchronous_commit')='on'",
    )
    .fetch_one(conn)
    .await?)
}
