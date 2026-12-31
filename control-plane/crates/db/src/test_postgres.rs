// Compiled into Rust test targets only. The caller must provision a disposable
// cluster and give it an independently generated marker. Never infer a host
// from a working profile, a default port, or a previous fixture file.
use anyhow::{ensure, Context, Result};
use crate::review_storage::recovery::cold;
use crate::session_store::{lease::Lease, Execution};
use sqlx::{
    postgres::{PgConnectOptions, PgPoolOptions, PgSslMode},
    PgPool,
};
use std::path::{Path, PathBuf};
use std::time::Duration;
use uuid::Uuid;

#[cfg(test)]
mod probe_tests;

fn endpoint() -> Result<(PgConnectOptions, Uuid)> {
    let url = std::env::var("REVIEW_STORAGE_TEST_DATABASE_URL")?;
    let instance = std::env::var("REVIEW_STORAGE_TEST_INSTANCE")?.parse::<Uuid>()?;
    let port: u16 = url
        .strip_prefix("postgres://postgres@127.0.0.1:")
        .and_then(|s| s.strip_suffix("/review_storage"))
        .context("isolated_postgresql_required")?
        .parse()?;
    ensure!(
        !instance.is_nil() && port > 1024 && port != 5432,
        "isolated_postgresql_required"
    );
    let options = PgConnectOptions::new_without_pgpass()
        .host("127.0.0.1")
        .port(port)
        .username("postgres")
        .password("")
        .database("review_storage")
        .ssl_mode(PgSslMode::Disable)
        .application_name("p115-disposable")
        .options([("synchronous_commit", "on")]);
    Ok((options, instance))
}

async fn check_instance(pool: &PgPool, instance: Uuid) -> Result<()> {
    let observed: bool = sqlx::query_scalar(
        "SELECT current_setting('chainworks.test_instance',true) IS NOT DISTINCT FROM $1
             AND current_database()='review_storage' AND current_user='postgres'
             AND current_setting('synchronous_commit')='on' AND NOT pg_is_in_recovery()",
    )
    .bind(instance.to_string())
    .fetch_one(pool)
    .await?;
    ensure!(observed, "wrong_postgresql_fixture");
    Ok(())
}

pub async fn server() -> Result<PgPool> {
    server_with(PgPoolOptions::new().max_connections(8)).await
}

pub async fn server_with(builder: PgPoolOptions) -> Result<PgPool> {
    let (options, instance) = endpoint()?;
    let pool = builder
        .connect_with(options)
        .await?;
    check_instance(&pool, instance).await?;
    Ok(pool)
}

/// Verify that an independent observer sees the exact live namespace.
/// Calling this cannot install, import, migrate or activate a new backend.
pub async fn require_owner(repository: &PgPool, observer: PgPool) -> Result<()> {
    let (_, instance) = endpoint()?;
    check_instance(&observer, instance).await?;
    let id = crate::session_store::connection::identity(&mut *repository.acquire().await?).await?;
    let fingerprint: (String, String) = sqlx::query_as(
        "SELECT import_sha256,token FROM public.session_stores
            JOIN public.execution_frontiers USING(store_id) WHERE store_id=$1",
    )
    .bind(&id)
    .fetch_one(repository)
    .await?;
    let actual: (String, String) = sqlx::query_as(
        "SELECT import_sha256,token FROM public.session_stores
            JOIN public.execution_frontiers USING(store_id) WHERE store_id=$1",
    )
    .bind(&id)
    .fetch_one(&observer)
    .await?;
    ensure!(
        fingerprint == actual && crate::session_store::bound(repository).await?,
        "execution_owner_changed"
    );
    Ok(())
}

/// Empty names have independent temporary lifetimes. Named fixtures persist
/// just a UUID and pinned objects under the test's own private directory.
pub async fn registered(name: &str) -> Result<PgPool> {
    open_inner(name, 8, |options| options, true).await
}

/// A fresh migrated in-memory pool with its own registered write queue.
pub async fn registered_pool() -> PgPool {
    registered("")
        .await
        .expect("create registered in-memory test pool")
}

pub async fn open(name: &str) -> Result<PgPool> {
    configured(name, 8, |options| options).await
}

pub async fn configured(
    name: &str,
    slots: u32,
    configure: impl FnOnce(PgPoolOptions) -> PgPoolOptions,
) -> Result<PgPool> {
    open_inner(name, slots, configure, false).await
}

async fn open_inner(
    name: &str,
    slots: u32,
    configure: impl FnOnce(PgPoolOptions) -> PgPoolOptions,
    registered: bool,
) -> Result<PgPool> {
    let (options, instance) = endpoint()?;
    let temp = if name.is_empty() {
        Some(tempfile::tempdir()?)
    } else {
        None
    };
    let root = if let Some(dir) = temp.as_ref() {
        dir.path().to_path_buf()
    } else {
        let path = Path::new(name);
        let parent = path
            .parent()
            .context("missing_fixture_parent")?
            .canonicalize()?;
        ensure!(
            parent.starts_with(std::env::temp_dir().canonicalize()?)
                || parent.starts_with(Path::new("/tmp").canonicalize()?)
                || std::env::var_os("CHAINWORKS_REVIEW_STORAGE_RUNTIME_REPORT")
                    .and_then(|p| PathBuf::from(p).canonicalize().ok())
                    .is_some_and(|p| parent.starts_with(p)),
            "private_fixture_parent_required"
        );
        let mut key = path.file_name().context("missing_fixture_key")?.to_owned();
        key.push(".postgresql");
        parent.join(key)
    };
    let objects = root.join("objects");
    cold::prepare_objects(&objects).await?;
    let path = root.join("identity");
    let (owner, existing) = match std::fs::read_to_string(&path) {
        Ok(raw) => {
            let (id, original) = raw.split_once(' ').context("fixture_identity")?;
            ensure!(original == instance.to_string(), "fixture_instance_changed");
            (id.parse::<Uuid>()?, true)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => (Uuid::new_v4(), false),
        Err(e) => return Err(e.into()),
    };
    let options = options.options([("chainworks.store_id", owner.to_string())]);
    let probe = PgPoolOptions::new()
        .max_connections(2)
        .connect_with(options.clone())
        .await?;
    check_instance(&probe, instance).await?;
    crate::review_storage::verify_backend(&probe).await?;
    let (lease, anchor) = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if let Some(claim) = Lease::claim(&probe, owner).await? {
                return anyhow::Ok(claim);
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .context("test_owner_busy")??;
    probe.close().await;
    let pg = configure(lease.pool(slots.max(2)))
        .connect_with(options)
        .await?;
    if !existing {
        Execution::initialize(&pg, &cold::Owner::fresh(owner)?).await?;
        use std::io::Write;
        let mut file = std::fs::File::create_new(&path)?;
        write!(file, "{owner} {instance}")?;
        file.sync_all()?;
    }
    let execution = Execution::admit(pg.clone(), owner, &objects).await?;
    let pool = execution.repository_pool(lease, slots).await?;
    crate::review_storage::install_backend(&pool, pg.clone()).await?;
    crate::review_storage::backend::install_backup_backend(&pool, pg.clone()).await?;
    if registered {
        let writer = std::sync::Arc::new(crate::writer::DbWriter::new(pool.clone()));
        crate::writer::register_shared_writer(&pool, writer).await?;
    }
    if let Err(error) = crate::session_store::start_progress(&pool).await {
        pool.close().await;
        return Err(error);
    }
    let closed = pool.close_event();
    tokio::spawn(async move {
        closed.await;
        pg.close().await;
        drop(anchor);
        drop(temp);
    });
    Ok(pool)
}

/// Placement is created in the same transaction as the run. Tests must
/// observe that invariant and must never manufacture or change a route.
pub async fn require_route(
    pool: &PgPool,
    run: domain::ids::RunId,
    epoch: i64,
    backend: &str,
) -> Result<crate::review_storage::Route> {
    let route = crate::review_storage::route(pool, run).await?;
    ensure!(
        route.run_id == run.to_string()
            && backend == crate::review_storage::POSTGRES_BACKEND
            && route.backend == backend
            && route.epoch == epoch
            && route.state == "active",
        "unexpected_route"
    );
    Ok(route)
}

pub async fn require_postgres(pool: &PgPool) -> Result<()> {
    ensure!(
        crate::session_store::bound(pool).await?,
        "execution_owner_missing"
    );
    Ok(())
}

/// Seed an isolated owner and provision the exact test-mode configuration
/// before handing its lease to a child daemon. The returned pool only
/// observes this namespace and prepares faults in the disposable cluster.
pub async fn daemon(root: &Path, original: Option<&PgPool>) -> Result<(PgPool, PathBuf)> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let (options, instance) = endpoint()?;
    let root = root.canonicalize()?;
    ensure!(
        root.starts_with(std::env::temp_dir().canonicalize()?)
            || root.starts_with(Path::new("/tmp").canonicalize()?),
        "private_fixture_parent_required"
    );
    let owner = if let Some(old) = original {
        check_instance(old, instance).await?;
        crate::session_store::connection::identity(&mut *old.acquire().await?)
            .await?
            .parse()?
    } else {
        Uuid::new_v4()
    };
    let objects = root
        .join("chainworks-test-app-support/execution")
        .join(owner.to_string())
        .join("objects");
    let port = options.get_port();
    let options = options.options([
        ("chainworks.store_id", owner.to_string()),
        ("chainworks.objects", objects.to_string_lossy().into_owned()),
        ("search_path", "pg_catalog,forge,public".to_string()),
    ]);
    let pg = PgPoolOptions::new()
        .max_connections(4)
        .connect_with(options)
        .await?;
    check_instance(&pg, instance).await?;
    crate::review_storage::verify_backend(&pg).await?;
    if let Some(old) = original {
        let from = crate::session_store::connection::objects(old)?;
        ensure!(
            from.canonicalize()?.starts_with(&root),
            "unexpected_object_location"
        );
        if let Some(writer) = crate::writer::shared_writer_for(old).await {
            writer.shutdown().await;
        }
        old.close().await;
        std::fs::create_dir_all(objects.parent().unwrap())?;
        ensure!(!objects.exists(), "preexisting_daemon_root");
        std::fs::rename(from, &objects)?;
    } else {
        cold::prepare_objects(&objects).await?;
        Execution::initialize(&pg, &cold::Owner::fresh(owner)?).await?;
    }
    let mut profile = std::fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(root.join("isolated-postgres.json"))?;
    write!(
        profile,
        "{}",
        serde_json::json!({"contract_version":"review_storage_v1","fixture":true,
        "host":"127.0.0.1","port":port,"database":"review_storage","username":"postgres","fixture_owner":owner})
    )?;
    profile.sync_all()?;
    Ok((pg, objects))
}

// These counters describe PostgreSQL scans and tuples only. The frozen
// historical lane measures VM instructions with the original driver.
pub async fn transaction_reads(conn: &mut sqlx::PgConnection) -> Result<u64> {
    let count: i64 = sqlx::query_scalar(
        "SELECT coalesce(sum(seq_scan+seq_tup_read+
        coalesce(idx_scan,0)+coalesce(idx_tup_fetch,0)),0)::bigint FROM pg_stat_xact_user_tables
        WHERE schemaname='public' AND current_setting('track_counts')='on'",
    )
    .fetch_one(conn)
    .await?;
    Ok(count.try_into()?)
}

// Called outside the measured interval on isolated, single-user databases.
// Drain all physical slots of the supplied pools, including pending releases,
// so each backend flushes its completed transactions before the snapshot.
pub async fn work(pool: &PgPool) -> Result<u64> {
    let owner = crate::review_storage::backend_for(pool)
        .await?
        .context("no backend")?;
    reads(&[pool, &owner]).await
}

pub async fn reads(pools: &[&PgPool]) -> Result<u64> {
    Ok(reads_by_table(pools).await?.values().sum())
}

pub async fn reads_by_table(pools: &[&PgPool]) -> Result<std::collections::BTreeMap<String, u64>> {
    let mut connections = Vec::new();
    for pool in pools {
        let n = pool.size().max(1);
        for _ in 0..n {
            connections.push(pool.acquire().await?);
        }
    }
    for conn in &mut connections {
        sqlx::query("SELECT pg_stat_force_next_flush()")
            .execute(&mut **conn)
            .await?;
    }
    let rows: Vec<(String, i64)> = sqlx::query_as(
        "SELECT relname::text,seq_scan+seq_tup_read+
        coalesce(idx_scan,0)+coalesce(idx_tup_fetch,0) FROM pg_stat_user_tables
        WHERE schemaname='public' AND current_setting('track_counts')='on'",
    )
    .fetch_all(&mut *connections[0])
    .await?;
    ensure!(!rows.is_empty(), "postgres_statistics_unavailable");
    rows.into_iter().map(|(name, count)| Ok((name, count.try_into()?))).collect()
}

/// Count every scan and intermediate result, including tuples discarded by
/// filters and joins. PostgreSQL reports the per-loop average in its plan.
pub fn plan_visits(plan: &serde_json::Value) -> usize {
    let count = |name: &str| plan[name].as_u64().unwrap_or_default() as usize;
    assert!(plan["Actual Loops"].is_number() && plan["Actual Rows"].is_number());
    count("Actual Loops")
        * (1 + count("Actual Rows")
            + count("Rows Removed by Filter")
            + count("Rows Removed by Index Recheck")
            + count("Rows Removed by Join Filter"))
        + plan["Plans"]
            .as_array()
            .into_iter()
            .flatten()
            .map(plan_visits)
            .sum::<usize>()
}

/// Provision a fresh, empty database on the independently marked disposable
/// server. The source database, its objects and its session are never reused.
pub async fn with_recovered(
    path: &Path,
    point: &cold::RecoveryPoint,
    inspect: impl AsyncFnOnce(&PgPool) -> Result<()>,
) -> Result<()> {
    recovered(path, point, Restored::Live, inspect).await
}

#[derive(Clone, Copy, PartialEq)]
enum Restored {
    Live,
    Unprimed,
    IsolatedRead,
}

async fn recovered(
    path: &Path,
    point: &cold::RecoveryPoint,
    mode: Restored,
    inspect: impl AsyncFnOnce(&PgPool) -> Result<()>,
) -> Result<()> {
    let admin = server().await?;
    let database = format!("recovered_{}", Uuid::new_v4().simple());
    let options = (*admin.connect_options())
        .clone()
        .database(&database)
        .options([("chainworks.store_id", point.owner.to_string())]);
    let create = format!("CREATE DATABASE {database}");
    sqlx::raw_sql(sqlx::AssertSqlSafe(create.as_str()))
        .execute(&admin)
        .await?;
    let result = async {
        let home = tempfile::tempdir()?;
        let objects = home.path().join("objects");
        let provision = PgPoolOptions::new()
            .max_connections(2)
            .connect_with(options.clone())
            .await?;
        crate::review_storage::initialize_backend(&provision).await?;
        let (lease, mut anchor) = Lease::claim(&provision, point.owner)
            .await?
            .context("cold_owner_busy")?;
        if mode == Restored::IsolatedRead {
            // The detached lease may be the schema creator. It stays open
            // outside both pools and cannot be drained by reads_by_table.
            sqlx::query("SELECT pg_stat_force_next_flush()").execute(&mut anchor).await?;
        }
        provision.close().await;
        let pg = lease.pool(8).connect_with(options).await?;
        let result = async {
            let owner = cold::Owner::fresh(point.owner)?;
            let archive = cold::Archive::new(path, &owner)?;
            archive
                .recover(&pg, &objects, &point.seal, &point.current)
                .await?;
            let execution = Execution::admit(pg.clone(), point.owner, &objects).await?;
            let prefetch = mode != Restored::Unprimed;
            let pool = if prefetch {
                execution.repositories(lease).await?
            } else {
                // Leave exactly one writer connection with four cold readers.
                execution.repository_pool(lease, 5).await?
            };
            if prefetch {
                crate::review_storage::install_backend(&pool, pg.clone()).await?;
            }
            crate::review_storage::backend::install_backup_backend(&pool, pg.clone()).await?;
            let writer = std::sync::Arc::new(crate::writer::DbWriter::new(pool.clone()));
            crate::writer::register_shared_writer(&pool, writer).await?;
            if mode == Restored::IsolatedRead {
                crate::session_store::reconcile_progress(&pool).await?;
            } else {
                crate::session_store::start_progress(&pool).await?;
            }
            let result = inspect(&pool).await;
            // spawn_recovered returns here on close_event. A retired
            // repository cannot resolve a reader. Its separate body reader
            // is drained by the caller and the owner pool is closed below.
            if !pool.is_closed() {
                if let Some(reader) = crate::review_storage::backend_for(&pool).await? {
                    reader.close().await;
                }
                pool.close().await;
            }
            result
        }
        .await;
        pg.close().await;
        drop(anchor);
        result
    }
    .await;
    let drop_database = format!("DROP DATABASE {database}");
    sqlx::raw_sql(sqlx::AssertSqlSafe(drop_database.as_str()))
        .execute(&admin)
        .await?;
    result
}

pub type Cleanup = tokio::task::JoinHandle<Result<()>>;

pub async fn pinned() -> Result<(PgPool, Cleanup)> {
    let source = PathBuf::from(std::env::var("P115_POSTGRES_SEED")?);
    let bytes = std::fs::read(source.join("manifest.json"))?;
    let manifest: serde_json::Value = serde_json::from_slice(&bytes)?;
    ensure!(
        manifest["schema_version"] == "review_storage_load_seed_v1"
            && manifest["origin"] == "completed_native_review_context_fixture_v1"
            && manifest["source_instance"] == std::env::var("REVIEW_STORAGE_TEST_INSTANCE")?
            && manifest["accepted_items"]
                .as_array()
                .is_some_and(|items| items.len() == 12),
        "unverified_pg_seed"
    );
    let point: cold::RecoveryPoint = serde_json::from_value(manifest["recovery_point"].clone())?;
    let output = restore_fixture(source.join("execution-archive"), point).await?;
    ensure!(
        bytes == std::fs::read(source.join("manifest.json"))?,
        "seed_changed"
    );
    Ok(output)
}

pub async fn restore_fixture(
    path: PathBuf,
    point: cold::RecoveryPoint,
) -> Result<(PgPool, Cleanup)> {
    spawn_recovered(path, point, Restored::Live).await
}

/// Reconcile the cold point but leave periodic polling to the live fixtures.
/// Whole-request work tests count every PostgreSQL scan in the database.
pub async fn restore_for_read_cost(
    path: PathBuf,
    point: cold::RecoveryPoint,
) -> Result<(PgPool, Cleanup)> {
    spawn_recovered(path, point, Restored::IsolatedRead).await
}

/// Return only after a real archive verification, restore into another DB and
/// execution owner admission. Faults can then be added before the first
/// cache read. The caller installs a reader on the recovered DB only.
pub async fn cold_unprimed(source: &PgPool, archive: PathBuf) -> Result<(PgPool, Cleanup)> {
    crate::session_store::flush_execution(source).await?;
    let point = cold::seal_owned(source, &archive, None).await?;
    spawn_recovered(archive, point, Restored::Unprimed).await
}

pub async fn body_reader(pool: &PgPool, slots: u32) -> Result<PgPool> {
    Ok(pool
        .options()
        .clone()
        .min_connections(0)
        .max_connections(slots)
        .connect_with((*pool.connect_options()).clone())
        .await?)
}

async fn spawn_recovered(
    path: PathBuf,
    point: cold::RecoveryPoint,
    mode: Restored,
) -> Result<(PgPool, Cleanup)> {
    let (sender, receiver) = tokio::sync::oneshot::channel();
    let cleanup = tokio::spawn(async move {
        recovered(&path, &point, mode, async move |pool| {
            let when_closed = pool.close_event();
            sender
                .send(pool.clone())
                .map_err(|_| anyhow::anyhow!("seed_caller_cancelled"))?;
            when_closed.await;
            Ok(())
        })
        .await?;
        Ok(())
    });
    match receiver.await {
        Ok(pool) => Ok((pool, cleanup)),
        Err(_) => {
            cleanup.await??;
            anyhow::bail!("no_recovered_pool")
        }
    }
}

pub async fn backup_destination(pool: &PgPool) -> Result<PathBuf> {
    Ok(crate::review_storage::lifecycle::owned_root(pool, "backups")
        .await?
        .join(Uuid::new_v4().to_string()))
}

pub async fn archive_destination(pool: &PgPool) -> Result<PathBuf> {
    crate::review_storage::lifecycle::owned_root(pool, "archives").await
}

pub async fn repair(pool: &PgPool, destination: &Path) -> Result<Vec<(String, i64)>> {
    let id: String = sqlx::query_scalar(
        "SELECT v.backup_id FROM review_storage_last_verified_backup v
           JOIN review_storage_backup_windows b USING(backup_id)
          WHERE v.singleton=1 AND b.destination=$1 AND b.state='verified'",
    )
    .bind(destination.to_str().context("invalid_destination")?)
    .fetch_one(pool)
    .await?;
    crate::review_storage::lifecycle::restore_last_verified_expected(pool, &id).await
}

/// Simulate a competing lifecycle writer advancing the epoch. This helper
/// never changes placement and can act only on a marked test repository.
pub async fn race_epoch(
    pool: &PgPool,
    run: domain::ids::RunId,
    expected: i64,
    from: &str,
    to: &str,
) -> Result<crate::review_storage::Route> {
    let (_, instance) = endpoint()?;
    check_instance(pool, instance).await?;
    ensure!([
        ("active", "freezing"),
        ("freezing", "active"),
        ("active", "held"),
        ("held", "active")
    ]
    .contains(&(from, to)));
    let changed = sqlx::query(
        "UPDATE review_storage_routes SET state=$1,epoch=epoch+1
        WHERE run_id=$2 AND backend='postgresql_v1' AND state=$3 AND epoch=$4",
    )
    .bind(to)
    .bind(run.to_string())
    .bind(from)
    .bind(expected)
    .execute(pool)
    .await?;
    ensure!(changed.rows_affected() == 1, "stale_route");
    let route = crate::review_storage::route(pool, run).await?;
    ensure!(route.state == to && route.epoch == expected + 1);
    Ok(route)
}

pub async fn reject_other_backend(pool: &PgPool, run: domain::ids::RunId) -> Result<()> {
    let (_, instance) = endpoint()?;
    check_instance(pool, instance).await?;
    let original = crate::review_storage::route(pool, run).await?;
    let mut tx = pool.begin().await?;
    let error = sqlx::query("UPDATE review_storage_routes SET backend='retired' WHERE run_id=$1")
        .bind(run.to_string())
        .execute(&mut *tx)
        .await
        .unwrap_err();
    ensure!(error.as_database_error().is_some(), "missing_backend_guard");
    tx.rollback().await?;
    ensure!(original == crate::review_storage::route(pool, run).await?);
    Ok(())
}

pub async fn interrupt_epoch(
    pool: &PgPool,
    run: domain::ids::RunId,
) -> Result<crate::review_storage::Route> {
    let epoch = crate::review_storage::route(pool, run).await?.epoch;
    let held = race_epoch(pool, run, epoch, "active", "held").await?;
    race_epoch(pool, run, held.epoch, "held", "active").await
}

/// Alter a newly provisioned, empty database only. Both ordinary startup
/// and cold recovery must refuse an unknown schema before installing rows.
pub async fn newer_schema_refused(path: &Path, point: &cold::RecoveryPoint) -> Result<()> {
    let admin = server().await?;
    let name = format!("schema_guard_{}", Uuid::new_v4().simple());
    let create = format!("CREATE DATABASE {name}");
    sqlx::raw_sql(sqlx::AssertSqlSafe(create.as_str()))
        .execute(&admin)
        .await?;
    let pool = PgPoolOptions::new()
        .max_connections(4)
        .connect_with(
            (*admin.connect_options())
                .clone()
                .database(&name)
                .options([("chainworks.store_id", point.owner.to_string())]),
        )
        .await?;
    let result = async {
        crate::review_storage::initialize_backend(&pool).await?;
        sqlx::raw_sql(
            "CREATE OR REPLACE FUNCTION forge.revision() RETURNS bigint
            LANGUAGE sql IMMUTABLE PARALLEL SAFE AS $$SELECT 99999::bigint$$",
        )
        .execute(&pool)
        .await?;
        let owner = cold::Owner::fresh(point.owner)?;
        let objects = tempfile::tempdir()?;
        let refused = Execution::admit(pool.clone(), point.owner, objects.path()).await;
        assert_eq!(
            refused.err().context("unexpected startup")?.to_string(),
            "incompatible_execution_schema"
        );
        let archive = cold::Archive::new(path, &owner)?;
        let refused = archive
            .recover(&pool, objects.path(), &point.seal, &point.current)
            .await;
        assert_eq!(
            refused.unwrap_err().to_string(),
            "incompatible_execution_schema"
        );
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT count(*) FROM public.session_stores")
                .fetch_one(&pool)
                .await?,
            0
        );
        Ok(())
    }
    .await;
    pool.close().await;
    let cleanup = format!("DROP DATABASE {name}");
    sqlx::raw_sql(sqlx::AssertSqlSafe(cleanup.as_str()))
        .execute(&admin)
        .await?;
    result
}

/// Every test on this server uses the same tables, and a table lock that waits
/// also stops everyone behind it. A test that then needs a second connection
/// cannot finish its open transaction, so the lock is never granted. Give up
/// the place in the queue quickly and try again.
pub async fn change_shared_table(server: &PgPool, ddl: &str) -> Result<()> {
    let started = std::time::Instant::now();
    loop {
        let mut tx = server.begin().await?;
        sqlx::query("SET LOCAL lock_timeout='100ms'")
            .execute(&mut *tx)
            .await?;
        let changed = sqlx::raw_sql(sqlx::AssertSqlSafe(ddl))
            .execute(&mut *tx)
            .await;
        match changed {
            Ok(_) => return Ok(tx.commit().await?),
            Err(sqlx::Error::Database(error))
                if error.code().as_deref() == Some("55P03")
                    && started.elapsed() < Duration::from_secs(30) =>
            {
                tx.rollback().await?;
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            Err(error) => return Err(error.into()),
        }
    }
}

/// Faults observe physical PostgreSQL writes, including direct native commits.
/// Identifiers and predicates are test constants. Never install on a runtime cluster.
pub struct WriteProbe {
    server: PgPool,
    name: String,
}
impl WriteProbe {
    pub async fn install(
        repository: &PgPool,
        table: &'static str,
        events: &'static str,
        condition: &'static str,
        action: &'static str,
    ) -> Result<Self> {
        Self::at_commit(repository, table, events, condition, action, false).await
    }

    pub async fn at_commit(
        repository: &PgPool,
        table: &'static str,
        events: &'static str,
        condition: &'static str,
        action: &'static str,
        deferred: bool,
    ) -> Result<Self> {
        Self::keyed(
            repository,
            table,
            events,
            condition,
            action,
            deferred,
            Uuid::nil(),
        )
        .await
    }

    pub async fn keyed(
        repository: &PgPool,
        table: &'static str,
        events: &'static str,
        condition: &'static str,
        action: &'static str,
        deferred: bool,
        key: Uuid,
    ) -> Result<Self> {
        let condition = condition.replace("@key@", &key.to_string());
        let server = server().await?;
        require_owner(repository, server.clone()).await?;
        let owner = crate::session_store::connection::identity(&mut *repository.acquire().await?)
            .await?
            .parse::<Uuid>()?;
        let name = format!("watch_{}", Uuid::new_v4().simple());
        let row = if events == "DELETE" { "OLD" } else { "NEW" };
        ensure!(
            table
                .bytes()
                .all(|c| c.is_ascii_lowercase() || c == b'_' || c.is_ascii_digit()),
            "invalid_probe_table"
        );
        ensure!(
            matches!(events, "INSERT" | "UPDATE" | "DELETE" | "INSERT OR UPDATE"),
            "invalid_probe_event"
        );
        let body = action.replace("@log@", &format!("public.{name}"));
        let mode = if deferred {
            format!("CONSTRAINT TRIGGER {name} AFTER {events} ON public.{table} DEFERRABLE INITIALLY DEFERRED")
        } else {
            format!("TRIGGER {name} BEFORE {events} ON public.{table}")
        };
        let ddl=format!("CREATE TABLE public.{name}(seq bigint GENERATED ALWAYS AS IDENTITY,entry text);
          CREATE FUNCTION public.{name}() RETURNS trigger LANGUAGE plpgsql SET search_path=pg_catalog AS $func$
          BEGIN
            IF ({condition}) THEN {body}; END IF;
            RETURN {row};
          END $func$;
          CREATE {mode} FOR EACH ROW
             WHEN ({row}.store_id='{owner}') EXECUTE FUNCTION public.{name}()");
        change_shared_table(&server, &ddl).await?;
        Ok(Self { server, name })
    }

    pub async fn input(&self, value:serde_json::Value) -> Result<()> {
        sqlx::query(sqlx::AssertSqlSafe(format!("INSERT INTO public.{}(entry) VALUES($1)",self.name)))
            .bind(value.to_string()).execute(&self.server).await?;
        Ok(())
    }

    pub fn marker_sql(&self) -> String {
        format!("UPDATE public.{} SET entry='100'", self.name)
    }

    pub async fn entries(&self) -> Result<Vec<String>> {
        let sql = format!("SELECT entry FROM public.{} ORDER BY seq", self.name);
        Ok(sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
            .fetch_all(&self.server)
            .await?)
    }

    /// Drops the connection that carries the matching write, on every attempt.
    /// The write never commits, but `dropped` still counts it.
    pub async fn drop_connection(
        repository: &PgPool,
        table: &'static str,
        events: &'static str,
        condition: &'static str,
    ) -> Result<Self> {
        Self::install(
            repository,
            table,
            events,
            condition,
            "PERFORM nextval(pg_get_serial_sequence('@log@','seq')); \
             PERFORM pg_terminate_backend(pg_backend_pid())",
        )
        .await
    }

    /// A sequence keeps its value when the transaction that advanced it is lost.
    pub async fn dropped(&self) -> Result<i64> {
        let sql = format!(
            "SELECT CASE WHEN is_called THEN last_value ELSE 0 END FROM public.{}_seq_seq",
            self.name
        );
        Ok(sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
            .fetch_one(&self.server)
            .await?)
    }

    pub async fn remove(self) -> Result<()> {
        let name = self.name;
        change_shared_table(
            &self.server,
            &format!("DROP FUNCTION public.{name}() CASCADE; DROP TABLE public.{name}"),
        )
        .await?;
        self.server.close().await;
        Ok(())
    }
}

pub async fn occupy(pool: &PgPool) -> Result<Vec<sqlx::pool::PoolConnection<sqlx::Postgres>>> {
    let mut connections = Vec::new();
    for _ in 0..pool.options().get_max_connections() {
        connections.push(pool.acquire().await?);
    }
    Ok(connections)
}
