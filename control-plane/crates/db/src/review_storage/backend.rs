use super::{bounded, StorageError};
use anyhow::{ensure, Result};
use serde::{Deserialize, Serialize};
use sqlx::{PgPool, Row, SqliteConnection, SqlitePool};
use std::{
    collections::HashMap,
    future::Future,
    pin::Pin,
    sync::{Arc, Mutex, OnceLock},
};

pub const MIGRATION_ROLE: &str = "review_storage_migration";
pub const RUNTIME_ROLE: &str = "review_storage_runtime";
pub const BACKUP_ROLE: &str = "review_storage_backup";
pub const REVIEW_STORAGE_TABLES: [&str; 7] = [
    "review_storage_candidates",
    "review_storage_outputs",
    "review_storage_decisions",
    "review_storage_search_segments",
    "review_storage_search_applied",
    "review_storage_projection_events_v1",
    "review_storage_projection_cursors_v1",
];

static BACKENDS: OnceLock<Mutex<HashMap<String, (PgPool, bool)>>> = OnceLock::new();
static BACKUP_BACKENDS: OnceLock<Mutex<HashMap<String, PgPool>>> = OnceLock::new();
static BACKUP_LOADERS: OnceLock<Mutex<HashMap<String, BackupLoader>>> = OnceLock::new();

/// A short-lived dedicated backup-role SQLx pool. Credentials stay in the
/// signed native daemon; no secret is handed to an external export process.
pub struct BackupSession {
    pub pool: PgPool,
    pub(crate) native: bool,
}
impl BackupSession {
    pub fn native(pool: PgPool) -> Result<Self> {
        let options = pool.connect_options();
        ensure!(options.get_username() == BACKUP_ROLE
            && options.get_database() == Some("review_storage")
            && matches!(options.get_host(), "127.0.0.1" | "::1")
            && matches!(options.get_ssl_mode(), sqlx::postgres::PgSslMode::VerifyFull),
            "backup_identity_invalid");
        Ok(Self { pool, native: true })
    }
}
pub type BackupLoader = Arc<dyn Fn() -> Pin<Box<dyn Future<Output = Result<BackupSession>> + Send>> + Send + Sync>;

pub async fn register_native_backup_loader(sqlite: &SqlitePool, loader: BackupLoader) -> Result<()> {
    let id = identity(&mut *sqlite.acquire().await?).await?;
    BACKUP_LOADERS.get_or_init(Default::default).lock()
        .map_err(|_| StorageError::Unavailable)?.insert(id, loader);
    Ok(())
}

pub(crate) async fn load_backup_session(sqlite: &SqlitePool) -> Result<Option<BackupSession>> {
    let id = identity(&mut *sqlite.acquire().await?).await?;
    let loader = BACKUP_LOADERS.get_or_init(Default::default).lock()
        .map_err(|_| StorageError::Unavailable)?.get(&id).cloned();
    if let Some(loader) = loader { return loader().await.map(Some); }
    let verified = super::backend_is_production_verified(sqlite).await?;
    ensure!(!verified, "backup_credentials_unavailable");
    // Explicitly unverified fixtures keep their isolated trust transport. This
    // branch cannot supply production backup credentials or admission proof.
    let pool = match backup_backend_for(sqlite).await? {
        Some(pool) => Some(pool),
        None => backend_for(sqlite).await?,
    };
    Ok(pool.map(|pool| BackupSession { pool, native: false }))
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoleSeparationReport {
    pub migration_role: String,
    pub runtime_role: String,
    pub backup_role: String,
    pub verified_tables: Vec<String>,
}

async fn identity(conn: &mut SqliteConnection) -> Result<String> {
    Ok(
        sqlx::query_scalar("SELECT database_id || ':' || COALESCE((SELECT file FROM pragma_database_list WHERE name='main'),'') FROM review_storage_identity WHERE singleton=1")
            .fetch_one(conn)
            .await?,
    )
}

/// The daemon supplies its authenticated native pool explicitly. Neither this
/// registry nor a provider environment is a credential/configuration source.
pub async fn install_backend(sqlite: &SqlitePool, postgres: PgPool) -> Result<()> {
    install(sqlite, postgres, false).await
}

/// The signed native service calls this only after checking its credential
/// boundary. Placement admission still requires independent executed proof.
pub async fn install_verified_backend(sqlite: &SqlitePool, postgres: PgPool) -> Result<()> {
    install(sqlite, postgres, true).await
}
async fn install(sqlite: &SqlitePool, postgres: PgPool, production_verified: bool) -> Result<()> {
    register_backend(sqlite, postgres, production_verified).await?;
    super::validation_prefetch::start(sqlite.clone()).await?;
    Ok(())
}

/// Attach an already verified history database without starting any producers.
pub async fn install_history_reader(
    sqlite: &SqlitePool,
    postgres: PgPool,
    production_verified: bool,
) -> Result<()> {
    ensure!(
        crate::repos::review_source_access::store_quarantined(sqlite).await?,
        "historical_store_required"
    );
    let read_only: String = sqlx::query_scalar("SHOW default_transaction_read_only")
        .fetch_one(&postgres)
        .await?;
    ensure!(read_only == "on", "history_reader_must_be_read_only");
    register_backend(sqlite, postgres, production_verified).await
}

async fn register_backend(
    sqlite: &SqlitePool,
    postgres: PgPool,
    production_verified: bool,
) -> Result<()> {
    let id = identity(&mut *sqlite.acquire().await?).await?;
    BACKENDS
        .get_or_init(Default::default)
        .lock()
        .map_err(|_| StorageError::Unavailable)?
        .insert(id, (postgres, production_verified));
    Ok(())
}
pub async fn install_backup_backend(sqlite: &SqlitePool, postgres: PgPool) -> Result<()> {
    let id = identity(&mut *sqlite.acquire().await?).await?;
    BACKUP_BACKENDS
        .get_or_init(Default::default)
        .lock()
        .map_err(|_| StorageError::Unavailable)?
        .insert(id, postgres);
    Ok(())
}

pub async fn backup_backend_for(sqlite: &SqlitePool) -> Result<Option<PgPool>> {
    backup_backend_for_conn(&mut *sqlite.acquire().await?).await
}

pub async fn backup_backend_for_conn(conn: &mut SqliteConnection) -> Result<Option<PgPool>> {
    let id = identity(conn).await?;
    Ok(BACKUP_BACKENDS
        .get_or_init(Default::default)
        .lock()
        .map_err(|_| StorageError::Unavailable)?
        .get(&id)
        .cloned())
}

pub async fn backend_for(sqlite: &SqlitePool) -> Result<Option<PgPool>> {
    backend_for_conn(&mut *sqlite.acquire().await?).await
}
pub async fn backend_for_conn(conn: &mut SqliteConnection) -> Result<Option<PgPool>> {
    let id = identity(conn).await?;
    Ok(BACKENDS
        .get_or_init(Default::default)
        .lock()
        .map_err(|_| StorageError::Unavailable)?
        .get(&id)
        .map(|(pool, _)| pool.clone()))
}

/// Administrative schema preparation, never called by ordinary publication or
/// lazy startup. Runtime roles need no CREATE privilege.
pub async fn initialize_backend(postgres: &PgPool) -> Result<()> {
    let initialization = async {
        let mut tx = postgres.begin().await?;
        // PostgreSQL's IF NOT EXISTS is not sufficient against concurrent
        // first-time catalog creation by independent native test services.
        sqlx::query("SELECT pg_advisory_xact_lock(72657673746)")
            .execute(&mut *tx)
            .await?;
        sqlx::raw_sql("CREATE TABLE IF NOT EXISTS review_storage_candidates (
          candidate_id TEXT PRIMARY KEY, run_id TEXT NOT NULL,request_hash TEXT NOT NULL,
          manifest_hash TEXT NOT NULL,manifest_json TEXT NOT NULL,created_at BIGINT NOT NULL);
          CREATE TABLE IF NOT EXISTS review_storage_outputs (
          candidate_id TEXT NOT NULL REFERENCES review_storage_candidates(candidate_id),name TEXT NOT NULL,
          access_scope_id TEXT NOT NULL,sha256 TEXT NOT NULL,size_bytes BIGINT NOT NULL,
          mime_type TEXT NOT NULL,body BYTEA NOT NULL,PRIMARY KEY(candidate_id,name));
          CREATE TABLE IF NOT EXISTS review_storage_decisions (
          candidate_id TEXT NOT NULL REFERENCES review_storage_candidates(candidate_id),fragment_id TEXT NOT NULL,
          output_name TEXT NOT NULL,decision_id TEXT NOT NULL,selector TEXT NOT NULL,source_sha256 TEXT NOT NULL,
          access_scope_id TEXT NOT NULL,sha256 TEXT NOT NULL,size_bytes BIGINT NOT NULL,mime_type TEXT NOT NULL,
          body BYTEA NOT NULL,PRIMARY KEY(candidate_id,fragment_id));")
          .execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(())
    };
    bounded(initialization).await?;
    super::search::initialize_backend(postgres).await
}

/// Read-only runtime capability check; migration privileges are not required.
pub async fn verify_backend(postgres: &PgPool) -> Result<()> {
    bounded(async {
        sqlx::query("SELECT candidate_id FROM review_storage_candidates LIMIT 0")
            .execute(postgres)
            .await?;
        sqlx::query("SELECT candidate_id FROM review_storage_outputs LIMIT 0")
            .execute(postgres)
            .await?;
        sqlx::query("SELECT candidate_id FROM review_storage_decisions LIMIT 0")
            .execute(postgres)
            .await?;
        let fsync: String = sqlx::query_scalar("SHOW fsync").fetch_one(postgres).await?;
        if fsync != "on" {
            return Err(sqlx::Error::Protocol("durability unavailable".into()));
        }
        Ok(())
    })
    .await
}

pub async fn backend_is_production_verified(sqlite: &SqlitePool) -> Result<bool> {
    backend_is_production_verified_conn(&mut *sqlite.acquire().await?).await
}
pub async fn backend_is_production_verified_conn(conn: &mut SqliteConnection) -> Result<bool> {
    let id = identity(conn).await?;
    Ok(BACKENDS
        .get_or_init(Default::default)
        .lock()
        .map_err(|_| StorageError::Unavailable)?
        .get(&id)
        .is_some_and(|(_, verified)| *verified))
}
pub async fn is_fixture_backend(sqlite: &SqlitePool) -> Result<bool> {
    let id = identity(&mut *sqlite.acquire().await?).await?;
    Ok(BACKENDS
        .get_or_init(Default::default)
        .lock()
        .map_err(|_| StorageError::Unavailable)?
        .get(&id)
        .is_some_and(|(_, verified)| !verified))
}

fn quote_ident(ident: &str) -> Result<String> {
    ensure!(
        !ident.is_empty() && ident.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'),
        "invalid_postgres_identifier"
    );
    Ok(format!("\"{ident}\""))
}

fn dollar_quote(secret: &str) -> Result<String> {
    ensure!(!secret.contains('\0'), "invalid_postgres_secret");
    let tag = format!("cw_{}", uuid::Uuid::new_v4().simple());
    Ok(format!("${tag}${secret}${tag}$"))
}

/// Administrative test helper that provisions distinct `review_storage_migration`,
/// `review_storage_runtime`, and `review_storage_backup` roles with least-privilege
/// separation on an isolated PostgreSQL instance.
pub async fn provision_roles(
    admin: &PgPool,
    passwords: Option<(&str, &str, &str)>,
) -> Result<()> {
    let migration_pw = passwords.map(|(m, _, _)| dollar_quote(m)).transpose()?;
    let runtime_pw = passwords.map(|(_, r, _)| dollar_quote(r)).transpose()?;
    let backup_pw = passwords.map(|(_, _, b)| dollar_quote(b)).transpose()?;
    bounded(async move {
        let mut tx = admin.begin().await?;
        sqlx::query("SELECT pg_advisory_xact_lock(72657673747)")
            .execute(&mut *tx)
            .await?;

        for (role, pw) in [
            (MIGRATION_ROLE, migration_pw.as_deref()),
            (RUNTIME_ROLE, runtime_pw.as_deref()),
            (BACKUP_ROLE, backup_pw.as_deref()),
        ] {
            let exists: bool =
                sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM pg_roles WHERE rolname = $1)")
                    .bind(role)
                    .fetch_one(&mut *tx)
                    .await?;
            let pw_clause = match pw {
                Some(quoted) => format!(" PASSWORD {quoted}"),
                None => String::new(),
            };
            let sql = if exists {
                format!(
                    "ALTER ROLE {role} LOGIN NOSUPERUSER NOCREATEDB NOCREATEROLE NOREPLICATION NOBYPASSRLS{pw_clause}"
                )
            } else {
                format!(
                    "CREATE ROLE {role} LOGIN NOSUPERUSER NOCREATEDB NOCREATEROLE NOREPLICATION NOBYPASSRLS{pw_clause}"
                )
            };
            sqlx::raw_sql(sqlx::AssertSqlSafe(sql)).execute(&mut *tx).await?;
        }

        let db_name: String = sqlx::query_scalar("SELECT current_database()::text")
            .fetch_one(&mut *tx)
            .await?;
        let db_ident = quote_ident(&db_name).map_err(|_| sqlx::Error::Protocol("invalid db".into()))?;
        let prep_sql = format!(
            "REVOKE {MIGRATION_ROLE} FROM {RUNTIME_ROLE}, {BACKUP_ROLE};
             REVOKE {RUNTIME_ROLE} FROM {MIGRATION_ROLE}, {BACKUP_ROLE};
             REVOKE {BACKUP_ROLE} FROM {MIGRATION_ROLE}, {RUNTIME_ROLE};
             REVOKE CREATE ON DATABASE {db_ident} FROM PUBLIC, {RUNTIME_ROLE}, {BACKUP_ROLE};
             REVOKE CREATE ON SCHEMA public FROM PUBLIC, {RUNTIME_ROLE}, {BACKUP_ROLE};
             GRANT USAGE ON SCHEMA public TO {RUNTIME_ROLE}, {BACKUP_ROLE};
             GRANT USAGE, CREATE ON SCHEMA public TO {MIGRATION_ROLE};"
        );
        sqlx::raw_sql(sqlx::AssertSqlSafe(prep_sql))
            .execute(&mut *tx)
            .await?;

        // Revoke any accidental privileges on unrelated tables/views across non-system schemas,
        // including any non-allowlisted tables that happen to start with `review_storage_`.
        let non_review_tables: Vec<(String, String)> = sqlx::query_as(
            "SELECT n.nspname, c.relname
             FROM pg_class c
             JOIN pg_namespace n ON n.oid = c.relnamespace
             WHERE n.nspname NOT LIKE 'pg_%'
               AND n.nspname <> 'information_schema'
               AND c.relkind IN ('r','p','v','m','f')
               AND NOT (n.nspname = 'public' AND c.relname IN (
                   'review_storage_candidates',
                   'review_storage_outputs',
                   'review_storage_decisions',
                   'review_storage_search_segments',
                   'review_storage_search_applied',
                   'review_storage_projection_events_v1',
                   'review_storage_projection_cursors_v1'
               ))
             ORDER BY n.nspname, c.relname",
        )
        .fetch_all(&mut *tx)
        .await?;
        for (schema, table) in non_review_tables {
            let s = quote_ident(&schema).map_err(|_| sqlx::Error::Protocol("invalid schema".into()))?;
            let t = quote_ident(&table).map_err(|_| sqlx::Error::Protocol("invalid table".into()))?;
            let sql = format!("REVOKE ALL ON {s}.{t} FROM PUBLIC, {RUNTIME_ROLE}, {BACKUP_ROLE}");
            sqlx::raw_sql(sqlx::AssertSqlSafe(sql)).execute(&mut *tx).await?;
        }

        let review_tables: Vec<String> = sqlx::query_scalar(
            "SELECT c.relname
             FROM pg_class c
             JOIN pg_namespace n ON n.oid = c.relnamespace
             WHERE n.nspname = 'public'
               AND c.relkind IN ('r','p')
               AND c.relname IN (
                   'review_storage_candidates',
                   'review_storage_outputs',
                   'review_storage_decisions',
                   'review_storage_search_segments',
                   'review_storage_search_applied',
                   'review_storage_projection_events_v1',
                   'review_storage_projection_cursors_v1'
               )
             ORDER BY c.relname",
        )
        .fetch_all(&mut *tx)
        .await?;
        for table in review_tables {
            let t = quote_ident(&table).map_err(|_| sqlx::Error::Protocol("invalid table".into()))?;
            let sql = format!(
                "ALTER TABLE public.{t} OWNER TO {MIGRATION_ROLE};
                 REVOKE ALL ON TABLE public.{t} FROM PUBLIC, {RUNTIME_ROLE}, {BACKUP_ROLE};
                 GRANT SELECT, INSERT, UPDATE, DELETE ON TABLE public.{t} TO {RUNTIME_ROLE};
                 GRANT SELECT ON TABLE public.{t} TO {BACKUP_ROLE};"
            );
            sqlx::raw_sql(sqlx::AssertSqlSafe(sql)).execute(&mut *tx).await?;
        }

        tx.commit().await?;
        Ok(())
    })
    .await
}

/// Verify distinct least-privilege separation between `review_storage_migration`
/// (DDL/table owner), `review_storage_runtime` (scoped DML on `public.review_storage_*`,
/// no DDL/CREATE, no unrelated table privileges), and `review_storage_backup`
/// (read-only SELECT on `public.review_storage_*`, no INSERT/UPDATE/DELETE/CREATE).
pub async fn verify_role_separation(postgres: &PgPool) -> Result<RoleSeparationReport> {
    bounded(async {
        let roles = sqlx::query(
            "SELECT rolname, oid::bigint AS oid, rolcanlogin, rolsuper, rolcreaterole,
                    rolcreatedb, rolreplication, rolbypassrls,
                    EXISTS(SELECT 1 FROM pg_auth_members m WHERE m.member = r.oid) AS has_memberships
             FROM pg_roles r
             WHERE rolname IN ($1, $2, $3)",
        )
        .bind(MIGRATION_ROLE)
        .bind(RUNTIME_ROLE)
        .bind(BACKUP_ROLE)
        .fetch_all(postgres)
        .await?;

        if roles.len() != 3 {
            return Err(sqlx::Error::Protocol("role_separation_missing_roles".into()));
        }
        let mut oids = std::collections::BTreeSet::new();
        for row in roles {
            let name: String = row.try_get("rolname")?;
            let oid: i64 = row.try_get("oid")?;
            let can_login: bool = row.try_get("rolcanlogin")?;
            let is_super: bool = row.try_get("rolsuper")?;
            let create_role: bool = row.try_get("rolcreaterole")?;
            let create_db: bool = row.try_get("rolcreatedb")?;
            let replication: bool = row.try_get("rolreplication")?;
            let bypass_rls: bool = row.try_get("rolbypassrls")?;
            let has_memberships: bool = row.try_get("has_memberships")?;
            if !oids.insert(oid)
                || !can_login
                || is_super
                || create_role
                || create_db
                || replication
                || bypass_rls
                || has_memberships
            {
                return Err(sqlx::Error::Protocol(format!(
                    "role_separation_privilege_violation:{name}"
                )));
            }
        }

        let (mig_usage, mig_create, rt_usage, bk_usage, rt_db_create, bk_db_create, rt_schema_create, bk_schema_create): (
            bool,
            bool,
            bool,
            bool,
            bool,
            bool,
            bool,
            bool,
        ) = sqlx::query_as(
            "SELECT has_schema_privilege($1, 'public', 'USAGE'),
                    has_schema_privilege($1, 'public', 'CREATE'),
                    has_schema_privilege($2, 'public', 'USAGE'),
                    has_schema_privilege($3, 'public', 'USAGE'),
                    has_database_privilege($2, current_database(), 'CREATE'),
                    has_database_privilege($3, current_database(), 'CREATE'),
                    EXISTS(SELECT 1 FROM pg_namespace n WHERE n.nspname NOT LIKE 'pg_%' AND n.nspname <> 'information_schema' AND has_schema_privilege($2, n.oid, 'CREATE')),
                    EXISTS(SELECT 1 FROM pg_namespace n WHERE n.nspname NOT LIKE 'pg_%' AND n.nspname <> 'information_schema' AND has_schema_privilege($3, n.oid, 'CREATE'))",
        )
        .bind(MIGRATION_ROLE)
        .bind(RUNTIME_ROLE)
        .bind(BACKUP_ROLE)
        .fetch_one(postgres)
        .await?;

        if !mig_usage
            || !mig_create
            || !rt_usage
            || !bk_usage
            || rt_db_create
            || bk_db_create
            || rt_schema_create
            || bk_schema_create
        {
            return Err(sqlx::Error::Protocol("role_separation_schema_violation".into()));
        }

        let unrelated_privs: bool = sqlx::query_scalar(
            "SELECT EXISTS(
                SELECT 1
                FROM pg_class c
                JOIN pg_namespace n ON n.oid = c.relnamespace
                WHERE n.nspname NOT LIKE 'pg_%'
                  AND n.nspname <> 'information_schema'
                  AND c.relkind IN ('r','p','v','m','f')
                  AND NOT (n.nspname = 'public' AND c.relname IN (
                      'review_storage_candidates',
                      'review_storage_outputs',
                      'review_storage_decisions',
                      'review_storage_search_segments',
                      'review_storage_search_applied',
                      'review_storage_projection_events_v1',
                      'review_storage_projection_cursors_v1'
                  ))
                  AND (
                      has_table_privilege($1, c.oid, 'SELECT,INSERT,UPDATE,DELETE,TRUNCATE,REFERENCES,TRIGGER')
                      OR has_any_column_privilege($1, c.oid, 'SELECT,INSERT,UPDATE,REFERENCES')
                      OR has_table_privilege($2, c.oid, 'SELECT,INSERT,UPDATE,DELETE,TRUNCATE,REFERENCES,TRIGGER')
                      OR has_any_column_privilege($2, c.oid, 'SELECT,INSERT,UPDATE,REFERENCES')
                  )
            )",
        )
        .bind(RUNTIME_ROLE)
        .bind(BACKUP_ROLE)
        .fetch_one(postgres)
        .await?;
        if unrelated_privs {
            return Err(sqlx::Error::Protocol("role_separation_unrelated_table_access".into()));
        }

        let table_rows = sqlx::query(
            "SELECT c.relname,
                    pg_get_userbyid(c.relowner) AS owner,
                    has_table_privilege($1, c.oid, 'SELECT') AS rt_select,
                    has_table_privilege($1, c.oid, 'INSERT') AS rt_insert,
                    has_table_privilege($1, c.oid, 'UPDATE') AS rt_update,
                    has_table_privilege($1, c.oid, 'DELETE') AS rt_delete,
                    has_table_privilege($1, c.oid, 'TRUNCATE,REFERENCES,TRIGGER') AS rt_extra,
                    has_table_privilege($2, c.oid, 'SELECT') AS bk_select,
                    has_table_privilege($2, c.oid, 'INSERT,UPDATE,DELETE,TRUNCATE,REFERENCES,TRIGGER') AS bk_write,
                    has_any_column_privilege($2, c.oid, 'INSERT,UPDATE,REFERENCES') AS bk_col_write
             FROM pg_class c
             JOIN pg_namespace n ON n.oid = c.relnamespace
             WHERE n.nspname = 'public'
               AND c.relkind IN ('r','p')
               AND c.relname IN (
                   'review_storage_candidates',
                   'review_storage_outputs',
                   'review_storage_decisions',
                   'review_storage_search_segments',
                   'review_storage_search_applied',
                   'review_storage_projection_events_v1',
                   'review_storage_projection_cursors_v1'
               )
             ORDER BY c.relname",
        )
        .bind(RUNTIME_ROLE)
        .bind(BACKUP_ROLE)
        .fetch_all(postgres)
        .await?;

        let mut verified_tables = Vec::with_capacity(table_rows.len());
        for row in table_rows {
            let table: String = row.try_get("relname")?;
            let owner: String = row.try_get("owner")?;
            let rt_select: bool = row.try_get("rt_select")?;
            let rt_insert: bool = row.try_get("rt_insert")?;
            let rt_update: bool = row.try_get("rt_update")?;
            let rt_delete: bool = row.try_get("rt_delete")?;
            let rt_extra: bool = row.try_get("rt_extra")?;
            let bk_select: bool = row.try_get("bk_select")?;
            let bk_write: bool = row.try_get("bk_write")?;
            let bk_col_write: bool = row.try_get("bk_col_write")?;
            if owner != MIGRATION_ROLE
                || !rt_select
                || !rt_insert
                || !rt_update
                || !rt_delete
                || rt_extra
                || !bk_select
                || bk_write
                || bk_col_write
            {
                return Err(sqlx::Error::Protocol(format!(
                    "role_separation_table_violation:{table}"
                )));
            }
            verified_tables.push(table);
        }

        for required in [
            "review_storage_candidates",
            "review_storage_outputs",
            "review_storage_decisions",
        ] {
            if !verified_tables.iter().any(|t| t == required) {
                return Err(sqlx::Error::Protocol(format!(
                    "role_separation_missing_table:{required}"
                )));
            }
        }

        Ok(RoleSeparationReport {
            migration_role: MIGRATION_ROLE.to_owned(),
            runtime_role: RUNTIME_ROLE.to_owned(),
            backup_role: BACKUP_ROLE.to_owned(),
            verified_tables,
        })
    })
    .await
}

/// Verify live session identities and enforce DDL/DML denials across the three
/// distinct `migration`, `runtime`, and `backup` connection pools.
pub async fn verify_role_separation_pools(
    migration: &PgPool,
    runtime: &PgPool,
    backup: &PgPool,
) -> Result<RoleSeparationReport> {
    let (mig_user, rt_user, bk_user) = bounded(async {
        let m: String = sqlx::query_scalar("SELECT current_user::text")
            .fetch_one(migration)
            .await?;
        let r: String = sqlx::query_scalar("SELECT current_user::text")
            .fetch_one(runtime)
            .await?;
        let b: String = sqlx::query_scalar("SELECT current_user::text")
            .fetch_one(backup)
            .await?;
        Ok((m, r, b))
    })
    .await?;
    ensure!(
        mig_user == MIGRATION_ROLE && rt_user == RUNTIME_ROLE && bk_user == BACKUP_ROLE,
        "role_separation_unexpected_session_user"
    );
    let report = verify_role_separation(migration).await?;
    verify_backend(runtime).await?;

    let runtime_ddl = sqlx::query("CREATE TABLE public.review_storage_runtime_ddl_probe(id INT)")
        .execute(runtime)
        .await;
    ensure!(runtime_ddl.is_err(), "role_separation_runtime_ddl_allowed");

    let backup_ddl = sqlx::query("CREATE TABLE public.review_storage_backup_ddl_probe(id INT)")
        .execute(backup)
        .await;
    ensure!(backup_ddl.is_err(), "role_separation_backup_ddl_allowed");

    let backup_insert = sqlx::query(
        "INSERT INTO public.review_storage_candidates(candidate_id,run_id,request_hash,manifest_hash,manifest_json,created_at) VALUES('probe','probe','probe','probe','{}',0)",
    )
    .execute(backup)
    .await;
    ensure!(backup_insert.is_err(), "role_separation_backup_write_allowed");

    bounded(
        sqlx::query("SELECT candidate_id FROM public.review_storage_candidates LIMIT 0")
            .execute(backup),
    )
    .await?;
    Ok(report)
}
