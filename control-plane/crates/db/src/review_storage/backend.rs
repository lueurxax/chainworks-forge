use super::{bounded, publication::CandidatePublisher, StorageError};
use anyhow::{ensure, Result};
use serde::{Deserialize, Serialize};
use sqlx::{PgPool, Row, PgConnection};
use std::{
    collections::HashMap,
    future::Future,
    pin::Pin,
    sync::{Arc, Mutex, OnceLock},
};

pub const MIGRATION_ROLE: &str = "review_storage_migration";
pub const RUNTIME_ROLE: &str = "review_storage_runtime";
pub const BACKUP_ROLE: &str = "review_storage_backup";
/// The complete public schema available to the native runtime and backup roles.
/// Never derive grants from a prefix, a search path or catalog contents.
pub const REVIEW_STORAGE_TABLES: [&str; 49] = [
    "review_storage_candidates",
    "review_storage_outputs",
    "review_storage_decisions",
    "review_storage_search_segments",
    "review_storage_search_applied",
    "review_storage_projection_events_v1",
    "review_storage_projection_cursors_v1",
    "session_stores",
    "session_lineages_legacy",
    "session_lineages",
    "session_generations",
    "session_events",
    "provider_sessions",
    "provider_cancellation_intents",
    "run_progress",
    "work_item_completions",
    "execution_frontiers",
    "publication_guards",
    "principal_release_admissions",
    "steward_runtime_state",
    "review_storage_event_archives",
    "execution_archive_heads",
    "scheduler_reports",
    "execution_clock_baselines",
    "storage_write_pressure_snapshots",
    "execution_source_custody",
    "execution_source_epochs",
    "publication_drafts",
    "publication_settlements",
    "work_items",
    "workflow_output_objects",
    "workflow_output_generations",
    "workflow_output_versions",
    "workflow_output_absences",
    "workflow_output_submissions",
    "workflow_output_submission_origins",
    "workflow_output_recovery_sources",
    "workflow_output_input_provenance",
    "workflow_output_approval_link_intents",
    "workflow_output_proofs",
    "workflow_approval_versions",
    "workflow_diagnostics",
    "publication_candidates",
    "publication_candidate_objects",
    "publication_acceptances",
    "publication_locations",
    "publication_decisions",
    "review_storage_search_snapshots",
    "review_storage_search_continuations",
];

struct InstalledBackend {
    pool: PgPool,
    production_verified: bool,
    publisher: Option<Arc<CandidatePublisher>>,
}

static BACKENDS: OnceLock<Mutex<HashMap<String, InstalledBackend>>> = OnceLock::new();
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

pub async fn register_native_backup_loader(repository: &PgPool, loader: BackupLoader) -> Result<()> {
    let id = identity(&mut *repository.acquire().await?).await?;
    BACKUP_LOADERS.get_or_init(Default::default).lock()
        .map_err(|_| StorageError::Unavailable)?.insert(id, loader);
    Ok(())
}

pub(crate) async fn load_backup_session(repository: &PgPool) -> Result<Option<BackupSession>> {
    let id = match crate::session_store::get(repository) {
        Some(store) => store.review_identity.clone(),
        None => identity(&mut *repository.acquire().await?).await?,
    };
    let loader = BACKUP_LOADERS.get_or_init(Default::default).lock()
        .map_err(|_| StorageError::Unavailable)?.get(&id).cloned();
    if let Some(loader) = loader { return loader().await.map(Some); }
    let verified = production_verified(&id)?;
    ensure!(!verified, "backup_credentials_unavailable");
    // Explicitly unverified fixtures keep their isolated trust transport. This
    // branch cannot supply production backup credentials or admission proof.
    let pool = match backup_backend_for_identity(&id)? {
        Some(pool) => Some(pool),
        None => backend_for_identity(&id)?,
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

pub(crate) async fn identity(conn: &mut PgConnection) -> Result<String> {
    // A cold restore keeps the durable store UUID. A new admission must
    // neither inherit a publisher nor resolve the preceding backup loader.
    Ok(sqlx::query_scalar(
        "SELECT current_setting('chainworks.review_instance')
           FROM public.session_stores
          WHERE store_id=current_setting('chainworks.store_id')
            AND current_setting('synchronous_commit')='on'
            AND split_part(current_setting('chainworks.review_instance'),':',1)=store_id",
    ).fetch_one(conn).await?)
}

pub(crate) fn unregister(id: &str) {
    // Drop pools and closures after releasing the registry locks.
    fn remove<T>(map: &OnceLock<Mutex<HashMap<String, T>>>, id: &str) -> Option<T> {
        map.get()?.lock().ok()?.remove(id)
    }
    remove(&BACKUP_LOADERS, id);
    remove(&BACKUP_BACKENDS, id);
    remove(&BACKENDS, id);
}

/// The daemon supplies its authenticated native pool explicitly. Neither this
/// registry nor a provider environment is a credential/configuration source.
pub async fn install_backend(repository: &PgPool, postgres: PgPool) -> Result<()> {
    install(repository, postgres, false).await
}

/// The signed native service calls this only after checking its credential
/// boundary. Placement admission still requires independent executed proof.
pub async fn install_verified_backend(repository: &PgPool, postgres: PgPool) -> Result<()> {
    install(repository, postgres, true).await
}
async fn install(repository: &PgPool, postgres: PgPool, production_verified: bool) -> Result<()> {
    let publisher = Arc::new(CandidatePublisher::new(postgres.clone()));
    register_backend(repository, postgres, production_verified, Some(publisher)).await?;
    super::validation_prefetch::start(repository.clone()).await?;
    Ok(())
}

#[cfg(test)]
pub(crate) async fn install_unprimed(repository: &PgPool, postgres: PgPool) -> Result<()> {
    register_backend(repository, postgres, false, None).await
}

async fn register_backend(
    repository: &PgPool,
    postgres: PgPool,
    production_verified: bool,
    publisher: Option<Arc<CandidatePublisher>>,
) -> Result<()> {
    let id = identity(&mut *repository.acquire().await?).await?;
    BACKENDS
        .get_or_init(Default::default)
        .lock()
        .map_err(|_| StorageError::Unavailable)?
        .insert(id, InstalledBackend { pool: postgres, production_verified, publisher });
    Ok(())
}
pub async fn install_backup_backend(repository: &PgPool, postgres: PgPool) -> Result<()> {
    let id = identity(&mut *repository.acquire().await?).await?;
    BACKUP_BACKENDS
        .get_or_init(Default::default)
        .lock()
        .map_err(|_| StorageError::Unavailable)?
        .insert(id, postgres);
    Ok(())
}

pub async fn backup_backend_for(repository: &PgPool) -> Result<Option<PgPool>> {
    backup_backend_for_conn(&mut *repository.acquire().await?).await
}

pub async fn backup_backend_for_conn(conn: &mut PgConnection) -> Result<Option<PgPool>> {
    backup_backend_for_identity(&identity(conn).await?)
}

fn backup_backend_for_identity(id: &str) -> Result<Option<PgPool>> {
    Ok(BACKUP_BACKENDS
        .get_or_init(Default::default)
        .lock()
        .map_err(|_| StorageError::Unavailable)?
        .get(id)
        .cloned())
}

pub async fn backend_for(repository: &PgPool) -> Result<Option<PgPool>> {
    if let Some(store) = crate::session_store::get(repository) {
        return backend_for_identity(&store.review_identity);
    }
    backend_for_conn(&mut *repository.acquire().await?).await
}
pub async fn backend_for_conn(conn: &mut PgConnection) -> Result<Option<PgPool>> {
    let id = identity(conn).await?;
    backend_for_identity(&id)
}

pub(crate) fn backend_for_identity(id: &str) -> Result<Option<PgPool>> {
    Ok(BACKENDS
        .get_or_init(Default::default)
        .lock()
        .map_err(|_| StorageError::Unavailable)?
        .get(id)
        .map(|backend| backend.pool.clone()))
}

pub(super) async fn candidate_publisher(repository: &PgPool) -> Result<Arc<CandidatePublisher>> {
    let id = match crate::session_store::get(repository) {
        Some(store) => store.review_identity.clone(),
        None => identity(&mut *repository.acquire().await?).await?,
    };
    BACKENDS
        .get_or_init(Default::default)
        .lock()
        .map_err(|_| StorageError::Unavailable)?
        .get(&id)
        .and_then(|backend| backend.publisher.clone())
        .ok_or_else(|| StorageError::Unavailable.into())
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
        sqlx::raw_sql(include_str!("postgres.sql"))
            .execute(&mut *tx)
            .await?;
        sqlx::raw_sql(include_str!("../session_store/postgres.sql"))
            .execute(&mut *tx)
            .await?;
        sqlx::raw_sql(include_str!("../session_store/authority/schema.sql")).execute(&mut *tx).await?;
        sqlx::raw_sql(include_str!("../session_store/authority/scheduler.sql")).execute(&mut *tx).await?;
        sqlx::raw_sql(include_str!("recovery/archive.sql")).execute(&mut *tx).await?;
        sqlx::raw_sql(include_str!("../session_store/authority/drafts.sql")).execute(&mut *tx).await?;
        sqlx::raw_sql(include_str!("../session_store/authority/commit.sql")).execute(&mut *tx).await?;
        sqlx::raw_sql(include_str!("../review_storage/search/snapshot_store.sql")).execute(&mut *tx).await?;
        crate::session_store::relational::install(&mut tx).await?;
        tx.commit().await?;
        Ok(())
    };
    bounded(initialization).await?;
    super::search::initialize_backend(postgres).await
}

/// Read-only runtime capability check; migration privileges are not required.
pub async fn verify_backend(postgres: &PgPool) -> Result<()> {
    bounded(async {
        sqlx::raw_sql(
            "SELECT candidate_id FROM review_storage_candidates LIMIT 0;
             SELECT candidate_id FROM review_storage_outputs LIMIT 0;
             SELECT candidate_id FROM review_storage_decisions LIMIT 0;
             SELECT store_id, import_sha256, applied_seq FROM public.session_stores LIMIT 0;
             SELECT store_id, id, run_id, stage_id, agent_id, lineage_kind, previous_session_id,
                    created_at FROM public.session_lineages_legacy LIMIT 0;
             SELECT store_id, id, run_id, agent_id, lineage_id, session_reuse_scope,
                    session_family_id, active_generation_id, created_at, closed_at
               FROM public.session_lineages LIMIT 0;
             SELECT store_id, id, lineage_id, generation, invocation_owner_key, provider_session_id,
                    binding_fingerprint, rehydrated_from_checkpoint_artifact_id, working_directory,
                    workspace_mode, runtime_provider, runtime_model, status, turn_count,
                    cumulative_prompt_tokens, cumulative_cost_cents, created_at, ended_at, end_reason,
                    estimated_input_tokens, last_activity_at, latest_cached_input_tokens,
                    latest_output_tokens, latest_model_context_window
               FROM public.session_generations LIMIT 0;
             SELECT store_id, id, lineage_id, generation_id, event_type, recorded_at, details_json
               FROM public.session_events LIMIT 0;
             SELECT store_id, provider_session_id, run_id, agent_execution_id, provider,
                    lifecycle_state, process_id, process_start_identity, process_fate,
                    process_fate_updated_at, created_at, updated_at FROM public.provider_sessions LIMIT 0;
             SELECT store_id, provider_session_id, cancellation_epoch, intent_state, reason,
                    requested_at_monotonic_ms, requested_at_wall_clock, baseline_sample_id,
                    shutdown_epoch, shutdown_epoch_assigned_at
               FROM public.provider_cancellation_intents LIMIT 0;
             SELECT store_id, run_id, revision, run_status, current_state, completed_at, published_at,
                    applied_revision FROM public.run_progress LIMIT 0;
             SELECT store_id, work_item_id, attempt_count, kind, run_id, stage_id, agent_execution_id,
                    completed_at, receipt_id FROM public.work_item_completions LIMIT 0;
             SELECT generation,terminal FROM public.publication_settlements LIMIT 0;
             SELECT store_id,state_key,state_value,updated_at FROM public.steward_runtime_state LIMIT 0;
             SELECT store_id,event_id,run_id,generation,candidate_id,acceptance_hash,request_hash,
                    next_attempt_ms,archive_path,manifest_hash,verified_at_ms
               FROM public.review_storage_event_archives LIMIT 0;
             SELECT store_id,segment_id FROM public.review_storage_search_segments LIMIT 0;
             SELECT store_id,run_id,generation FROM public.review_storage_search_applied LIMIT 0;
             SELECT store_id,current_point,pending_point,verified_at,pending_since FROM public.execution_archive_heads LIMIT 0;
             SELECT store_id,revision,receipt_id,snapshot,summaries,wait_ms,operation,service,monitor_witness FROM public.scheduler_reports LIMIT 0;
             SELECT store_id,revision,sample_id,boot_id,baseline_generation,sample_state,monotonic_ms,observed_at_wall_clock,wall_clock_iso8601,clock_skew_ms,created_at,prior_digest,digest FROM public.execution_clock_baselines LIMIT 0;
             SELECT store_id,id,window_start,window_end,payload_json,created_at FROM public.storage_write_pressure_snapshots LIMIT 0;
             SELECT store_id,rotation,prior_epoch,epoch,identity_json FROM public.execution_source_epochs LIMIT 0;
             SELECT store_id,scope_id,controller_epoch,controller_identity_json,lifetime_label,runtime_root,
               custody_key,attempts,next_attempt_at,prepared_at,runtime_layout_json,execution_facts_json,
               observation_json,observed_at,completed_at FROM public.execution_source_custody LIMIT 0;
             SELECT relation,identity,facts FROM public.publication_guards LIMIT 0;
             SELECT store_id,admission_id,run_id,principal_id,policy_version,sources_json,admitted_at
               FROM public.principal_release_admissions LIMIT 0;
             SELECT agent_execution_id,name,sha256,size_bytes,body,candidate_id,coupled_generation FROM public.publication_drafts LIMIT 0;
             SELECT store_id FROM public.execution_frontiers LIMIT 0;
             SELECT store_id FROM public.work_items LIMIT 0;
             SELECT store_id FROM public.workflow_output_objects LIMIT 0;
             SELECT store_id FROM public.workflow_output_generations LIMIT 0;
             SELECT store_id FROM public.workflow_output_versions LIMIT 0;
             SELECT store_id FROM public.workflow_output_absences LIMIT 0;
             SELECT store_id FROM public.workflow_output_submissions LIMIT 0;
             SELECT store_id FROM public.workflow_output_submission_origins LIMIT 0;
             SELECT store_id FROM public.workflow_output_recovery_sources LIMIT 0;
             SELECT store_id FROM public.workflow_output_input_provenance LIMIT 0;
             SELECT store_id FROM public.workflow_output_approval_link_intents LIMIT 0;
             SELECT store_id FROM public.workflow_output_proofs LIMIT 0;
             SELECT store_id FROM public.workflow_approval_versions LIMIT 0;
             SELECT store_id FROM public.workflow_diagnostics LIMIT 0;
             SELECT store_id FROM public.publication_candidates LIMIT 0;
             SELECT store_id FROM public.publication_candidate_objects LIMIT 0;
             SELECT store_id FROM public.publication_acceptances LIMIT 0;
             SELECT store_id FROM public.publication_locations LIMIT 0;
             SELECT store_id FROM public.publication_decisions LIMIT 0;
             SELECT store_id FROM public.review_storage_search_snapshots LIMIT 0;
             SELECT store_id FROM public.review_storage_search_continuations LIMIT 0;",
        )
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

pub async fn backend_is_production_verified(repository: &PgPool) -> Result<bool> {
    match crate::session_store::get(repository) {
        Some(store) => production_verified(&store.review_identity),
        None => backend_is_production_verified_conn(&mut *repository.acquire().await?).await,
    }
}
pub async fn backend_is_production_verified_conn(conn: &mut PgConnection) -> Result<bool> {
    production_verified(&identity(conn).await?)
}

fn production_verified(id: &str) -> Result<bool> {
    Ok(BACKENDS
        .get_or_init(Default::default)
        .lock()
        .map_err(|_| StorageError::Unavailable)?
        .get(id)
        .is_some_and(|backend| backend.production_verified))
}
pub async fn is_fixture_backend(repository: &PgPool) -> Result<bool> {
    let id = match crate::session_store::get(repository) {
        Some(store) => store.review_identity.clone(),
        None => identity(&mut *repository.acquire().await?).await?,
    };
    Ok(BACKENDS
        .get_or_init(Default::default)
        .lock()
        .map_err(|_| StorageError::Unavailable)?
        .get(&id)
        .is_some_and(|backend| !backend.production_verified))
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
               AND NOT (n.nspname = 'public' AND c.relkind IN ('r','p')
                        AND c.relname::TEXT = ANY($1::TEXT[]))
             ORDER BY n.nspname, c.relname",
        )
        .bind(REVIEW_STORAGE_TABLES.as_slice())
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
               AND c.relname::TEXT = ANY($1::TEXT[])
             ORDER BY c.relname",
        )
        .bind(REVIEW_STORAGE_TABLES.as_slice())
        .fetch_all(&mut *tx)
        .await?;
        if review_tables.len() != REVIEW_STORAGE_TABLES.len() {
            return Err(sqlx::Error::Protocol("role_separation_incomplete_schema".into()));
        }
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

        sqlx::raw_sql(
            "ALTER FUNCTION public.commit_execution(TEXT,TEXT,BIGINT,TEXT,JSONB)
                 OWNER TO review_storage_migration;
             REVOKE ALL ON FUNCTION public.commit_execution(TEXT,TEXT,BIGINT,TEXT,JSONB)
                 FROM PUBLIC, review_storage_backup;
             GRANT EXECUTE ON FUNCTION public.commit_execution(TEXT,TEXT,BIGINT,TEXT,JSONB)
                 TO review_storage_runtime;"
        ).execute(&mut *tx).await?;
        crate::session_store::relational::provision(&mut tx).await?;

        tx.commit().await?;
        Ok(())
    })
    .await
}

/// Verify distinct least-privilege separation between `review_storage_migration`
/// (DDL/table owner), `review_storage_runtime` (DML only) and `review_storage_backup`
/// (SELECT only) on the exact public review, session and execution tables.
pub async fn verify_role_separation(postgres: &PgPool) -> Result<RoleSeparationReport> {
    bounded(async {
        let execution_acl: bool = sqlx::query_scalar(
            "SELECT NOT p.prosecdef AND PG_GET_USERBYID(p.proowner) = 'review_storage_migration'
                AND HAS_FUNCTION_PRIVILEGE('review_storage_runtime', p.oid, 'EXECUTE')
                AND NOT HAS_FUNCTION_PRIVILEGE('review_storage_backup', p.oid, 'EXECUTE')
                AND EXISTS (SELECT 1 FROM pg_attribute
                    WHERE attrelid='public.publication_drafts'::REGCLASS AND attname='coupled_generation'
                      AND atttypid='bigint'::REGTYPE AND NOT attnotnull AND NOT attisdropped)
             FROM pg_proc p WHERE p.oid =
                'public.commit_execution(text,text,bigint,text,jsonb)'::REGPROCEDURE"
        ).fetch_one(postgres).await?;
        if !execution_acl {
            return Err(sqlx::Error::Protocol("role_separation_execution_function".into()));
        }
        let roles = sqlx::query(
            "SELECT rolname, oid::BIGINT AS oid, rolcanlogin, rolsuper, rolcreaterole,
                    rolcreatedb, rolreplication, rolbypassrls,
                    EXISTS(SELECT 1 FROM pg_auth_members m WHERE m.member = r.oid) AS has_memberships,
                    (EXISTS(SELECT 1 FROM pg_namespace n WHERE n.nspowner = r.oid)
                     OR EXISTS(SELECT 1 FROM pg_class c JOIN pg_namespace n ON n.oid=c.relnamespace
                               WHERE n.nspname NOT LIKE 'pg_%' AND n.nspname <> 'information_schema'
                                 AND c.relowner = r.oid)) AS owns_objects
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
                || (name != MIGRATION_ROLE && row.try_get::<bool, _>("owns_objects")?)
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

        crate::session_store::relational::verify(postgres).await?;
        let unrelated_privs: bool = sqlx::query_scalar(
            "SELECT EXISTS(
                SELECT 1
                FROM pg_class c
                JOIN pg_namespace n ON n.oid = c.relnamespace
                WHERE n.nspname NOT LIKE 'pg_%'
                  AND n.nspname <> 'information_schema'
                  AND c.relkind IN ('r','p','v','m','f')
                  AND NOT (n.nspname = 'public' AND c.relkind IN ('r','p')
                        AND c.relname::TEXT = ANY($3::TEXT[]))
                  AND NOT (n.nspname='forge' AND c.relkind='v' AND c.relname::text=ANY($4::text[]))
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
        .bind(REVIEW_STORAGE_TABLES.as_slice())
        .bind(crate::session_store::relational::names())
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
                    (HAS_TABLE_PRIVILEGE($1, c.oid, 'TRUNCATE,REFERENCES,TRIGGER')
                     OR HAS_ANY_COLUMN_PRIVILEGE($1, c.oid, 'REFERENCES')) AS rt_extra,
                    has_table_privilege($2, c.oid, 'SELECT') AS bk_select,
                    has_table_privilege($2, c.oid, 'INSERT,UPDATE,DELETE,TRUNCATE,REFERENCES,TRIGGER') AS bk_write,
                    HAS_ANY_COLUMN_PRIVILEGE($2, c.oid, 'INSERT,UPDATE,REFERENCES') AS bk_col_write,
                    (EXISTS(SELECT 1 FROM ACLEXPLODE(c.relacl) acl
                            WHERE acl.grantee <> c.relowner AND (
                                acl.grantee = 0 OR acl.is_grantable
                                OR acl.privilege_type NOT IN ('SELECT','INSERT','UPDATE','DELETE')))
                     OR EXISTS(SELECT 1 FROM pg_attribute a CROSS JOIN LATERAL ACLEXPLODE(a.attacl) acl
                               WHERE a.attrelid=c.oid AND acl.grantee <> c.relowner
                                 AND (acl.grantee=0 OR acl.is_grantable))) AS unsafe_grant
             FROM pg_class c
             JOIN pg_namespace n ON n.oid = c.relnamespace
             WHERE n.nspname = 'public'
               AND c.relkind IN ('r','p')
               AND c.relname::TEXT = ANY($3::TEXT[])
             ORDER BY c.relname",
        )
        .bind(RUNTIME_ROLE)
        .bind(BACKUP_ROLE)
        .bind(REVIEW_STORAGE_TABLES.as_slice())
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
                || row.try_get::<bool, _>("unsafe_grant")?
            {
                return Err(sqlx::Error::Protocol(format!(
                    "role_separation_table_violation:{table}"
                )));
            }
            verified_tables.push(table);
        }

        for required in REVIEW_STORAGE_TABLES {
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

    verify_backend(backup).await?;
    Ok(report)
}
