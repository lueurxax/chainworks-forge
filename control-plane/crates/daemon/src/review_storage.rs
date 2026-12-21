//! Packaged startup requires the execution owner and PostgreSQL review placement.
//! Connection settings are non-secret. Only the native database client
//! receives a runtime password, obtained after native signature and ACL checks.

use db::session_store::lease::Lease;
use std::io::Read;
use std::path::Path;
use std::time::Duration;

use serde::Deserialize;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions, PgSslMode};
use sqlx::{ConnectOptions, PgPool};

use crate::packaging::DaemonMode;

#[cfg(target_os = "macos")]
mod managed;
#[cfg(target_os = "macos")]
pub use managed::Service;
#[cfg(not(target_os = "macos"))]
pub struct Service;

/// Installer entry is restricted to the app's embedded LaunchAgent executable.
/// CLI, dev and isolated fixtures keep the explicit fail-closed profile check.
pub async fn start_service(mode:DaemonMode, transport:DaemonMode, support:&Path)
    -> anyhow::Result<(ExecutionStorage,Option<Service>)> {
    #[cfg(target_os = "macos")]
    if transport==DaemonMode::PackagedApp {
        let exe=std::env::current_exe()?;
        // Missing or damaged package resources must fail component verification.
        // Never reinterpret a managed LaunchAgent as a manually configured service.
        if exe.ends_with("Contents/MacOS/chainworks-forge-daemon") {
            anyhow::ensure!(["CHAINWORKS_REVIEW_STORAGE_TEST_CONFIG","CHAINWORKS_REVIEW_STORAGE_CONFIG",
                "CHAINWORKS_REVIEW_STORAGE_PROBE_KEYCHAIN"].iter().all(|k|std::env::var_os(k).is_none()),
                "managed_profile_override_denied");
            let (storage,guard)=managed::start(support).await?;
            return Ok((storage,Some(guard)))
        }
    }
    Ok((connect_execution_storage(mode).await?,None))
}

const CONFIG_LIMIT: u64 = 8192;
const DEADLINE: Duration = Duration::from_secs(2);
pub const KEYCHAIN_SERVICE: &str = "com.chainworks.forge.review-storage";
pub const RUNTIME_IDENTITY: &str = "review_storage_runtime";
pub const CONNECTION_IDENTITY: &str = "review_storage_runtime_connection";
pub const MIGRATION_IDENTITY: &str = "review_storage_migration";
pub const BACKUP_IDENTITY: &str = "review_storage_backup";
pub const BACKUP_CONNECTION_IDENTITY: &str = "review_storage_backup_connection";
pub const KEYCHAIN_DESCRIPTOR: &str = "Chainworks Forge review-storage runtime";
pub const BACKUP_KEYCHAIN_DESCRIPTOR: &str = "Chainworks Forge review-storage backup";

/// Deliberately contains no source error or user-controlled strings.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ReviewStorageError {
    #[error("review_storage_config_invalid")]
    Configuration,
    #[error("review_storage_fixture_not_authorized")]
    FixtureNotAuthorized,
    #[error("review_storage_native_identity_unverified")]
    NativeIdentity,
    #[error("review_storage_keychain_acl_unverified")]
    CredentialAcl,
    #[error("review_storage_credential_unavailable")]
    CredentialUnavailable,
    #[error("review_storage_server_binding_unverified")]
    ServerBinding,
    #[error("review_storage_unavailable")]
    Unavailable,
}

/// Unknown fields are rejected, including password, URL, and arbitrary role
/// names. This object may be stored in a file, never in the workflow snapshot.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Configuration {
    contract_version: String,
    #[serde(default)]
    fixture: bool,
    host: String,
    port: u16,
    database: String,
    username: String,
    /// Only isolated test fixtures may name an owner in an ordinary file.
    #[serde(default)]
    fixture_owner: Option<uuid::Uuid>,
    /// Isolated recovery tests keep this in the launcher's private
    /// configuration, separate from the deliberately untrusted archive.
    #[serde(default)]
    fixture_receipt: Option<db::review_storage::recovery::cold::RecoveryPoint>,
}

impl Configuration {
    fn validate(&self, mode: DaemonMode, fixture_source: bool) -> Result<(), ReviewStorageError> {
        if self.contract_version != "review_storage_v1"
            || self.port == 0
            || self.database != "review_storage"
            || !matches!(self.host.as_str(), "127.0.0.1" | "::1")
        {
            return Err(ReviewStorageError::Configuration);
        }
        if fixture_source || self.fixture {
            if !fixture_source
                || !self.fixture
                || mode != DaemonMode::Test
                || self.fixture_owner.is_none_or(|id|id.is_nil())
                || self.fixture_receipt.as_ref().is_some_and(|p|Some(p.owner)!=self.fixture_owner)
                || self.username != "postgres"
            {
                return Err(ReviewStorageError::FixtureNotAuthorized);
            }
        } else if self.fixture_receipt.is_some() || self.fixture_owner.is_some() || self.username != RUNTIME_IDENTITY || !mode.is_packaged() {
            return Err(ReviewStorageError::NativeIdentity);
        }
        Ok(())
    }

    fn options(&self) -> PgConnectOptions {
        // Construct options explicitly. PgConnectOptions::new otherwise reads
        // libpq PG* defaults; every sensitive/defaultable field is overwritten.
        PgConnectOptions::new_without_pgpass()
            .host(&self.host)
            .port(self.port)
            .database(&self.database)
            .username(&self.username)
            .password("")
            .ssl_mode(PgSslMode::Disable)
            .application_name("chainworks-review-storage")
            .options([
                ("statement_timeout", "2000"),
                ("lock_timeout", "2000"),
                ("synchronous_commit", "on"),
            ])
            .disable_statement_logging()
    }
}

/// The connection identity is non-secret but integrity-protected by the same
/// native Keychain ACL as the password. Ordinary same-user files cannot replace
/// its endpoint or certificate trust root to exfiltrate a runtime password.
#[derive(Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
struct BoundConnectionIdentity {
    contract_version: String,
    host: String,
    port: u16,
    database: String,
    username: String,
    tls_root_certificate_pem: String,
    /// Sealed by the same ACL as the authenticated endpoint.
    #[serde(default, skip_serializing_if="Option::is_none")]
    execution_store_id: Option<uuid::Uuid>,
    /// Independently retained proof of the current authority. Never read
    /// from a recovery folder, endpoint override, or process environment.
    #[serde(default,skip_serializing_if="Option::is_none")]
    recovery_point: Option<db::review_storage::recovery::cold::RecoveryPoint>,
}

impl BoundConnectionIdentity {
    fn parse(bytes: &[u8]) -> Result<Self, ReviewStorageError> {
        if bytes.len() > 65536 {
            return Err(ReviewStorageError::ServerBinding);
        }
        let identity: Self =
            serde_json::from_slice(bytes).map_err(|_| ReviewStorageError::ServerBinding)?;
        identity.validate()?;
        Ok(identity)
    }

    fn validate(&self) -> Result<(), ReviewStorageError> {
        if self.contract_version != "review_storage_v1"
            || self.port == 0
            || !matches!(self.host.as_str(), "127.0.0.1" | "::1")
            || self.database != "review_storage"
            || !matches!(self.username.as_str(), RUNTIME_IDENTITY | BACKUP_IDENTITY)
            || self.execution_store_id.is_none_or(|id| id.is_nil())
            || self.recovery_point.as_ref().is_some_and(|p|Some(p.owner)!=self.execution_store_id)
            || self.tls_root_certificate_pem.len() > 32768
            || !self
                .tls_root_certificate_pem
                .contains("-----BEGIN CERTIFICATE-----")
            || !self
                .tls_root_certificate_pem
                .contains("-----END CERTIFICATE-----")
        {
            return Err(ReviewStorageError::ServerBinding);
        }
        Ok(())
    }

    fn options(&self, config: &Configuration) -> Result<PgConnectOptions, ReviewStorageError> {
        self.validate()?;
        if config.fixture
            || config.host != self.host
            || config.port != self.port
            || config.database != self.database
            || config.username != self.username
        {
            return Err(ReviewStorageError::ServerBinding);
        }
        Ok(config
            .options()
            .ssl_mode(PgSslMode::VerifyFull)
            .ssl_root_cert_from_pem(self.tls_root_certificate_pem.as_bytes().to_vec()))
    }

    fn provider_options(&self) -> Result<PgConnectOptions, ReviewStorageError> {
        self.options(&Configuration {
            contract_version: "review_storage_v1".into(),
            fixture: false,
            host: self.host.clone(),
            port: self.port,
            database: self.database.clone(),
            username: self.username.clone(),
            fixture_owner: None,
            fixture_receipt: None,
        })
    }
}

fn read_configuration(path: &Path) -> Result<Configuration, ReviewStorageError> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options
        .open(path)
        .map_err(|_| ReviewStorageError::Configuration)?;
    let metadata = file
        .metadata()
        .map_err(|_| ReviewStorageError::Configuration)?;
    if !metadata.is_file() || metadata.len() > CONFIG_LIMIT {
        return Err(ReviewStorageError::Configuration);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if metadata.uid() != unsafe { libc::geteuid() } || metadata.mode() & 0o022 != 0 {
            return Err(ReviewStorageError::Configuration);
        }
    }
    let mut bytes = Vec::new();
    file.take(CONFIG_LIMIT + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| ReviewStorageError::Configuration)?;
    if bytes.len() as u64 > CONFIG_LIMIT {
        return Err(ReviewStorageError::Configuration);
    }
    serde_json::from_slice(&bytes).map_err(|_| ReviewStorageError::Configuration)
}

struct Password(Vec<u8>);
impl Drop for Password {
    fn drop(&mut self) {
        for byte in &mut self.0 {
            // Do not allow the compiler to eliminate the password-buffer wipe.
            unsafe { std::ptr::write_volatile(byte, 0) };
        }
    }
}

async fn open_backend(
    config: &Configuration,
    mode: DaemonMode,
    fixture_source: bool,
) -> Result<(PgPool,Option<db::review_storage::recovery::cold::RecoveryPoint>), ReviewStorageError> {
    config.validate(mode, fixture_source)?;
    // Refuse libpq settings rather than allow them to supplement the explicit
    // config (PGOPTIONS, TLS client keys and pgpass are credentials too).
    if std::env::vars_os().any(|(name, _)| {
        name.to_string_lossy()
            .to_ascii_uppercase()
            .starts_with("PG")
    }) {
        return Err(ReviewStorageError::Configuration);
    }
    let mut options = config.options();
    let mut namespace = config.fixture_owner;
    let mut point=config.fixture_receipt.clone();
    if !config.fixture {
        let binding = tokio::task::spawn_blocking(native::runtime_connection_identity)
            .await
            .map_err(|_| ReviewStorageError::ServerBinding)??;
        options = binding.options(config)?;
        namespace = binding.execution_store_id;
        if binding.recovery_point.as_ref().is_some_and(|p|Some(p.owner)!=namespace) {
            return Err(ReviewStorageError::ServerBinding);
        }
        point=binding.recovery_point;
        // Only after protected endpoint/trust validation may the native client
        // load a password. TLS hostname/chain validation precedes auth on wire.
        let password = tokio::task::spawn_blocking(native::runtime_password)
            .await
            .map_err(|_| ReviewStorageError::NativeIdentity)??;
        if password.0.is_empty() || password.0.len() > 4096 {
            return Err(ReviewStorageError::CredentialUnavailable);
        }
        let text = std::str::from_utf8(&password.0)
            .map_err(|_| ReviewStorageError::CredentialUnavailable)?;
        options = options.password(text);
    }
    let id = namespace.filter(|id| !id.is_nil()).ok_or(ReviewStorageError::ServerBinding)?;
    options = options.options([("chainworks.store_id",id.to_string())]);
    let pool = PgPoolOptions::new()
        .max_connections(32)
        .min_connections(0)
        .acquire_timeout(DEADLINE)
        .connect_lazy_with(options);
    // DDL and owner provisioning have a separate, authenticated entry point.
    tokio::time::timeout(DEADLINE, db::review_storage::verify_backend(&pool))
        .await
        .map_err(|_| ReviewStorageError::Unavailable)?
        .map_err(|_| ReviewStorageError::Unavailable)?;
    if !config.fixture {
        tokio::time::timeout(DEADLINE, verify_runtime_role(&pool))
            .await
            .map_err(|_| ReviewStorageError::Unavailable)??;
    }
    Ok((pool,point))
}

/// A successful login cannot substitute for the complete ownership, membership,
/// schema, table and column privilege checks used during provisioning.
async fn verify_storage_role(pool: &PgPool, expected: &str) -> Result<(), ReviewStorageError> {
    let identity: bool = sqlx::query_scalar(
        "SELECT CURRENT_USER::TEXT = $1 AND SESSION_USER = CURRENT_USER",
    )
    .bind(expected)
    .fetch_one(pool)
    .await
    .map_err(|_| ReviewStorageError::CredentialUnavailable)?;
    if !identity {
        return Err(ReviewStorageError::CredentialUnavailable);
    }
    db::review_storage::backend::verify_role_separation(pool)
        .await
        .map_err(|_| ReviewStorageError::CredentialUnavailable)?;
    Ok(())
}

async fn verify_runtime_role(pool: &PgPool) -> Result<(), ReviewStorageError> {
    verify_storage_role(pool, RUNTIME_IDENTITY).await
}

async fn open_backup_session(
    connections: PgPoolOptions,
    probe_override: bool,
) -> Result<db::review_storage::backend::BackupSession, ReviewStorageError> {
    if std::env::vars_os().any(|(name, _)| {
        name.to_string_lossy()
            .to_ascii_uppercase()
            .starts_with("PG")
    }) {
        return Err(ReviewStorageError::Configuration);
    }
    let (binding, password) =
        tokio::task::spawn_blocking(move || native::backup_material(probe_override))
            .await
            .map_err(|_| ReviewStorageError::CredentialUnavailable)??;
    if binding.username != BACKUP_IDENTITY || password.0.is_empty() || password.0.len() > 4096 {
        return Err(ReviewStorageError::CredentialUnavailable);
    }
    let options = binding.provider_options()?.password(
        std::str::from_utf8(&password.0).map_err(|_| ReviewStorageError::CredentialUnavailable)?,
    );
    let id=binding.execution_store_id.ok_or(ReviewStorageError::ServerBinding)?;
    let options=options.options([("chainworks.store_id",id.to_string())]);
    let pool = tokio::time::timeout(
        DEADLINE,
        connections.max_connections(2).acquire_timeout(DEADLINE).connect_with(options),
    )
    .await
    .map_err(|_| ReviewStorageError::Unavailable)?
    .map_err(|_| ReviewStorageError::Unavailable)?;
    verify_backup_role(&pool).await?;
    db::review_storage::backend::BackupSession::native(pool)
        .map_err(|_| ReviewStorageError::CredentialUnavailable)
}

async fn verify_backup_role(pool: &PgPool) -> Result<(), ReviewStorageError> {
    verify_storage_role(pool, BACKUP_IDENTITY).await
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, Deserialize)]
enum AuthenticationDenial {
    #[serde(rename = "28P01")]
    InvalidPassword,
    #[serde(rename = "28000")]
    InvalidAuthorization,
}

/// The pool admitted at process startup owns this process's sessions.
/// Keep it alive across the local preflight and never reselect its endpoint.
pub struct ExecutionStorage {
    lease: Option<Lease>,
    backend: PgPool,
    config: Configuration,
    owner: uuid::Uuid,
    point:Option<db::review_storage::recovery::cold::RecoveryPoint>,
}

/// This check must work before any local database or singleton lock is opened.
pub async fn connect_execution_storage(mode: DaemonMode) -> anyhow::Result<ExecutionStorage> {
    connect_profile(
        mode,
        std::env::var_os("CHAINWORKS_REVIEW_STORAGE_TEST_CONFIG"),
        std::env::var_os("CHAINWORKS_REVIEW_STORAGE_CONFIG"),
    )
    .await
}

async fn connect_profile(
    mode: DaemonMode,
    fixture: Option<std::ffi::OsString>,
    native: Option<std::ffi::OsString>,
) -> anyhow::Result<ExecutionStorage> {
    use anyhow::Context;
    let (path, test) = match (fixture, native) {
        (None, None) => anyhow::bail!("session_store_configuration_required"),
        (Some(path), None) => (path, true),
        (None, Some(path)) => (path, false),
        (Some(_), Some(_)) => anyhow::bail!("session_store_configuration_invalid"),
    };
    let config =
        read_configuration(Path::new(&path)).context("session_store_configuration_invalid")?;
    config
        .validate(mode, test)
        .context("session_store_configuration_invalid")?;
    let (backend,point) = open_backend(&config, mode, test)
        .await
        .context("session_store_unavailable")?;
    let owner: uuid::Uuid = sqlx::query_scalar(
        "SELECT current_setting('chainworks.store_id')::uuid",
    ).fetch_one(&backend).await.context("execution_binding_required")?;
    anyhow::ensure!(!owner.is_nil(), "execution_binding_required");
    Ok(ExecutionStorage { backend, config, owner,point,lease: None })
}

impl ExecutionStorage {
    pub fn owner(&self) -> uuid::Uuid { self.owner }

    /// The caller authenticates the global operator and holds the exclusive
    /// execution lease. DDL and role creation remain outside the daemon.
    pub async fn administer(
        &self,support:&Path,action:&str,archive:Option<&Path>,
    )->anyhow::Result<serde_json::Value>{
        use anyhow::Context;
        use db::review_storage::recovery::cold;
        self.lease()?;
        let owner=cold::Owner::fresh(self.owner)?;
        let objects=self.objects(support);
        match (action,archive) {
            ("provision",None)=>{
                anyhow::ensure!(self.point.is_none(),"recovery_point_already_bound");
                cold::prepare_objects(&objects).await?;
                db::session_store::Execution::initialize(&self.backend,&owner).await?;
            }
            ("receipt",None)=>{
                let pool=self.repositories(support).await?;
                let point=cold::continuous::receipt(&pool).await?;
                pool.close().await;
                return Ok(serde_json::to_value(point)?);
            }
            ("seal",Some(path))=>{
                let pool=self.repositories(support).await?;
                self.install(&pool).await?;
                let point=cold::seal_owned(&pool,path,self.point.as_ref()).await?;
                pool.close().await;
                return Ok(serde_json::to_value(point)?);
            }
            // The archive worker may refuse to start if a previously
            // accepted remote object was lost. Keep the same CAS, access
            // checks and full repair path available while exclusively
            // holding the owner lease, before binding any API.
            ("repair",Some(expected))=>{
                let expected=expected.to_str().context("expected_backup_id_required")?;
                let expected=uuid::Uuid::parse_str(expected)?.to_string();
                let pool=self.repositories(support).await?;
                self.install(&pool).await?;
                anyhow::ensure!(!db::repos::review_source_access::store_quarantined(&pool).await?,
                    "unconfined_provider_source_conflict");
                let writer=std::sync::Arc::new(db::writer::DbWriter::new(pool.clone()));
                db::writer::register_shared_writer(&pool,writer.clone()).await?;
                let outcome=db::review_storage::lifecycle::restore_last_verified_expected(&pool,&expected).await;
                writer.shutdown().await;
                let gaps=outcome?;
                anyhow::ensure!(gaps.is_empty(),"missing_generations");
                cold::continuous::checkpoint(&pool).await?;
                pool.close().await;
            }
            ("recover",Some(path))=>{
                let point=self.point.as_ref().context("protected_recovery_point_required")?;
                anyhow::ensure!(point.owner==self.owner,"archive_owner_changed");
                cold::Archive::new(path,&owner)?.recover(&self.backend,&objects,&point.seal,&point.current).await?;
            }
            _=>anyhow::bail!("invalid_execution_admin_request"),
        }
        let pool=self.repositories(support).await?;
        anyhow::ensure!(!db::repos::review_source_access::store_quarantined(&pool).await?,
            "unconfined_provider_source_conflict");
        pool.close().await;
        Ok(serde_json::json!({"owner":self.owner,"operation":action,"verified":true}))
    }

    /// Discard preflight connections. Only connections participating in the
    /// same namespace lease can be used after admission.
    pub async fn claim(&mut self) -> anyhow::Result<Option<sqlx::PgConnection>> {
        anyhow::ensure!(self.lease.is_none(), "execution_already_claimed");
        let Some((lease, connection)) = Lease::claim(&self.backend, self.owner).await? else {
            return Ok(None);
        };
        let pool = lease.pool(self.backend.options().get_max_connections())
            .connect_with((*self.backend.connect_options()).clone()).await?;
        self.backend.close().await;
        self.backend = pool;
        self.lease = Some(lease);
        Ok(Some(connection))
    }

    fn lease(&self) -> anyhow::Result<Lease> {
        self.lease.ok_or_else(|| anyhow::anyhow!("execution_claim_required"))
    }

    pub fn objects(&self, support: &Path) -> std::path::PathBuf {
        support.join("execution").join(self.owner.to_string()).join("objects")
    }

    pub async fn repositories(&self, support: &Path) -> anyhow::Result<PgPool> {
        let lease = self.lease()?;
        let execution = db::session_store::Execution::admit(
            self.backend.clone(), self.owner, &self.objects(support),
        ).await?;
        execution.repositories(lease).await
    }

    pub async fn inspect(&self, support: &Path) -> anyhow::Result<PgPool> {
        let options = (*self.backend.connect_options()).clone()
            .options([("default_transaction_read_only","on")]);
        let lease = self.lease()?;
        let pool = lease.pool(2).connect_with(options).await?;
        db::session_store::Execution::inspect(
            pool,self.owner,&self.objects(support),
        ).await?.repositories(lease).await
    }

    /// The verified runtime pool supplies publication, exact reads and
    /// search. No initializer reopens a different endpoint after admission.
    pub async fn install(&self, pool: &PgPool) -> anyhow::Result<()> {
        let owner = self.owner;
        let lease = self.lease()?;
        if self.config.fixture {
            db::review_storage::install_backend(pool, self.backend.clone()).await?;
            db::review_storage::backend::install_backup_backend(pool, self.backend.clone()).await?;
        } else {
            db::review_storage::install_verified_backend(pool, self.backend.clone()).await?;
            db::review_storage::backend::register_native_backup_loader(
                pool, std::sync::Arc::new(move || Box::pin(async move {
                    let session = open_backup_session(lease.pool(2), false).await?;
                    let actual:uuid::Uuid = sqlx::query_scalar(
                        "SELECT current_setting('chainworks.store_id')::uuid",
                    ).fetch_one(&session.pool).await?;
                    anyhow::ensure!(owner == actual,"backup_owner_changed");
                    Ok(session)
                })),
            ).await?;
        }
        Ok(())
    }
}

fn log_failure(error: ReviewStorageError) {
    tracing::warn!(code = %error, request_id = %uuid::Uuid::new_v4(), "review-storage initialization held");
}

#[cfg(not(target_os = "macos"))]
mod native {
    use super::*;
    pub(super) fn runtime_password() -> Result<Password, ReviewStorageError> {
        Err(ReviewStorageError::NativeIdentity)
    }
    pub(super) fn backup_material(
        _: bool,
    ) -> Result<(BoundConnectionIdentity, Password), ReviewStorageError> {
        Err(ReviewStorageError::NativeIdentity)
    }
    pub(super) fn synthetic_provider_denial(_: DaemonMode) -> Result<(), ReviewStorageError> {
        Err(ReviewStorageError::NativeIdentity)
    }
    pub(super) fn runtime_connection_identity(
    ) -> Result<BoundConnectionIdentity, ReviewStorageError> {
        Err(ReviewStorageError::NativeIdentity)
    }

    pub(super) fn fixed_accounts_denied() -> Result<bool, ReviewStorageError> {
        Err(ReviewStorageError::NativeIdentity)
    }
    pub(super) fn provisioned_denials(
        _: &BoundConnectionIdentity,
        _: &BoundConnectionIdentity,
    ) -> Result<[AuthenticationDenial; 2], ReviewStorageError> {
        Err(ReviewStorageError::NativeIdentity)
    }

    pub(super) fn provider_denied(_: &Path, _: &str) -> Result<bool, ReviewStorageError> {
        Err(ReviewStorageError::NativeIdentity)
    }
}

#[cfg(target_os = "macos")]
mod native {
    use super::*;
    use std::ffi::c_void;
    use std::ptr::null;

    type Ref = *const c_void;
    struct Owned(Ref);
    impl Drop for Owned {
        fn drop(&mut self) {
            unsafe { CFRelease(self.0) }
        }
    }
    impl Owned {
        fn checked(value: Ref, error: ReviewStorageError) -> Result<Self, ReviewStorageError> {
            if value.is_null() {
                Err(error)
            } else {
                Ok(Self(value))
            }
        }
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        fn CFRelease(value: Ref);
        fn CFGetTypeID(value: Ref) -> usize;
        fn CFNumberGetTypeID() -> usize;
        fn CFDictionaryGetTypeID() -> usize;
        fn CFArrayGetTypeID() -> usize;
        fn CFDataGetTypeID() -> usize;
        fn CFURLCreateFromFileSystemRepresentation(
            allocator: Ref,
            bytes: *const u8,
            len: isize,
            is_directory: u8,
        ) -> Ref;
        fn CFBooleanGetTypeID() -> usize;
        fn CFStringCreateWithBytes(
            allocator: Ref,
            bytes: *const u8,
            len: isize,
            encoding: u32,
            external: u8,
        ) -> Ref;
        fn CFEqual(left: Ref, right: Ref) -> u8;
        fn CFDictionaryCreate(
            allocator: Ref,
            keys: *const Ref,
            values: *const Ref,
            count: isize,
            key_callbacks: Ref,
            value_callbacks: Ref,
        ) -> Ref;
        fn CFDictionaryGetValue(dictionary: Ref, key: Ref) -> Ref;
        fn CFDictionaryGetCount(dictionary: Ref) -> isize;
        fn CFPropertyListCreateWithData(
            allocator: Ref,
            data: Ref,
            options: usize,
            format: *mut isize,
            error: *mut Ref,
        ) -> Ref;
        fn CFArrayCreate(allocator: Ref, values: *const Ref, count: isize, callbacks: Ref) -> Ref;
        fn CFArrayGetCount(array: Ref) -> isize;
        fn CFArrayGetValueAtIndex(array: Ref, index: isize) -> Ref;
        fn CFNumberGetValue(number: Ref, kind: isize, value: *mut i64) -> u8;
        fn CFBooleanGetValue(value: Ref) -> u8;
        fn CFDataCreate(allocator: Ref, bytes: *const u8, len: isize) -> Ref;
        fn CFDataGetLength(data: Ref) -> isize;
        fn CFDataGetBytePtr(data: Ref) -> *const u8;
        static kCFBooleanTrue: Ref;
    }

    #[link(name = "Security", kind = "framework")]
    extern "C" {
        fn SecCodeCopySelf(flags: u32, code: *mut Ref) -> i32;
        fn SecCodeCheckValidity(code: Ref, flags: u32, requirement: Ref) -> i32;
        fn SecRequirementCreateWithString(text: Ref, flags: u32, requirement: *mut Ref) -> i32;
        fn SecCodeCopySigningInformation(code: Ref, flags: u32, information: *mut Ref) -> i32;
        fn SecItemCopyMatching(query: Ref, result: *mut Ref) -> i32;
        fn SecKeychainItemModifyAttributesAndData(item:Ref,attrs:Ref,len:u32,data:Ref)->i32;
        fn SecItemAdd(attributes: Ref, result: *mut Ref) -> i32;
        fn SecKeychainItemCopyAccess(item: Ref, access: *mut Ref) -> i32;
        fn SecAccessCreate(descriptor: Ref, applications: Ref, access: *mut Ref) -> i32;
        fn SecAccessCopyACLList(access: Ref, acls: *mut Ref) -> i32;
        fn SecACLCopyAuthorizations(acl: Ref) -> Ref;
        fn SecACLSetContents(acl: Ref, applications: Ref, description: Ref, selector: u16) -> i32;
        fn SecStaticCodeCreateWithPath(path: Ref, flags: u32, code: *mut Ref) -> i32;
        fn SecAccessGetOwnerAndACL(
            access: Ref,
            owner: *mut *const AclOwner,
            count: *mut u32,
            entries: *mut *const AclEntry,
        ) -> i32;
        fn SecKeychainCreate(
            path: *const i8,
            length: u32,
            password: *const c_void,
            prompt: u8,
            access: Ref,
            keychain: *mut Ref,
        ) -> i32;
        fn SecKeychainOpen(path: *const i8, keychain: *mut Ref) -> i32;
        fn SecKeychainDelete(keychain: Ref) -> i32;
        fn SecKeychainGetStatus(keychain: Ref, status: *mut u32) -> i32;
        fn SecKeychainFindGenericPassword(
            keychain: Ref,
            service_len: u32,
            service: *const i8,
            account_len: u32,
            account: *const i8,
            length: *mut u32,
            password: *mut *mut c_void,
            item: *mut Ref,
        ) -> i32;
        fn SecKeychainItemFreeContent(attributes: *const c_void, password: *mut c_void) -> i32;
        fn SecKeychainGetUserInteractionAllowed(allowed: *mut u8) -> i32;
        fn SecKeychainSetUserInteractionAllowed(allowed: u8) -> i32;
        static kSecCodeInfoUnique: Ref;
        static kSecCodeInfoFlags: Ref;
        static kSecCodeInfoStatus: Ref;
        static kSecCodeInfoEntitlementsDict: Ref;
        static kSecClass: Ref;
        static kSecClassGenericPassword: Ref;
        static kSecAttrService: Ref;
        static kSecAttrAccount: Ref;
        static kSecMatchLimit: Ref;
        static kSecMatchLimitOne: Ref;
        static kSecMatchSearchList: Ref;
        static kSecReturnRef: Ref;
        static kSecReturnData: Ref;
        static kSecValueRef: Ref;
        static kSecValueData: Ref;
        static kSecAttrAccess: Ref;
        static kSecUseKeychain: Ref;
        static kSecUseAuthenticationUI: Ref;
        static kSecUseAuthenticationUIFail: Ref;
        static kSecACLAuthorizationChangeACL: Ref;
    }

    // Public CSSM structures used only to compare opaque native ACL subjects.
    // SecTrustedApplicationCopyData is NOT used: it exposes the path, not the
    // stored designated requirement, and cannot prove an exclusive signed ACL.
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Data {
        len: usize,
        bytes: *const u8,
    }
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct List {
        kind: u32,
        head: *const Element,
        tail: *const Element,
    }
    #[repr(C)]
    union ElementValue {
        list: List,
        data: Data,
    }
    #[repr(C)]
    struct Element {
        next: *const Element,
        word_id: i32,
        kind: u32,
        value: ElementValue,
    }
    #[repr(C)]
    struct Authorization {
        count: u32,
        tags: *const i32,
    }
    #[repr(C)]
    struct Validity {
        start: Data,
        end: Data,
    }
    #[repr(C)]
    struct AclPrototype {
        subject: List,
        delegate: i32,
        authorization: Authorization,
        validity: Validity,
        tag: [i8; 68],
    }
    #[repr(C)]
    struct AclEntry {
        prototype: AclPrototype,
        handle: usize,
    }
    #[repr(C)]
    struct AclOwner {
        subject: List,
        delegate: i32,
    }

    fn text(value: &str) -> Result<Owned, ReviewStorageError> {
        Owned::checked(
            unsafe {
                CFStringCreateWithBytes(null(), value.as_ptr(), value.len() as isize, 0x08000100, 0)
            },
            ReviewStorageError::NativeIdentity,
        )
    }
    fn dictionary(pairs: &[(Ref, Ref)]) -> Result<Owned, ReviewStorageError> {
        let (keys, values): (Vec<_>, Vec<_>) = pairs.iter().copied().unzip();
        // Values are retained by their owner for the lifetime of this short
        // query. No callbacks and no Swift/ObjC memory ownership are involved.
        Owned::checked(
            unsafe {
                CFDictionaryCreate(
                    null(),
                    keys.as_ptr(),
                    values.as_ptr(),
                    keys.len() as isize,
                    null(),
                    null(),
                )
            },
            ReviewStorageError::CredentialUnavailable,
        )
    }
    fn number(dictionary: Ref, key: Ref) -> Result<i64, ReviewStorageError> {
        let value = unsafe { CFDictionaryGetValue(dictionary, key) };
        if value.is_null() || unsafe { CFGetTypeID(value) != CFNumberGetTypeID() } {
            return Err(ReviewStorageError::NativeIdentity);
        }
        let mut number = 0;
        if unsafe { CFNumberGetValue(value, 4, &mut number) } == 0 {
            return Err(ReviewStorageError::NativeIdentity);
        }
        Ok(number)
    }

    const PRODUCT_REQUIREMENT: &str = "anchor apple generic and certificate leaf[subject.OU] = \"R859U8DTY9\" and identifier \"chainworks-forge-daemon\"";
    const EXACT_APPLICATION_URI: &[u8] =
        b"csreq://com.chainworks.forge/review-storage/exact-daemon/v1\0";

    pub(super) fn signed_identity() -> Result<(), ReviewStorageError> {
        // These are product signing identities, not environment-controlled
        // allowlists. A linker/ad-hoc signature never satisfies this rule.
        let rule = text(PRODUCT_REQUIREMENT)?;
        let mut requirement = null();
        let mut code = null();
        unsafe {
            if SecRequirementCreateWithString(rule.0, 0, &mut requirement) != 0 {
                return Err(ReviewStorageError::NativeIdentity);
            }
            let requirement = Owned::checked(requirement, ReviewStorageError::NativeIdentity)?;
            if SecCodeCopySelf(0, &mut code) != 0 {
                return Err(ReviewStorageError::NativeIdentity);
            }
            let code = Owned::checked(code, ReviewStorageError::NativeIdentity)?;
            if SecCodeCheckValidity(code.0, 0, requirement.0) != 0 {
                return Err(ReviewStorageError::NativeIdentity);
            }
            let mut information = null();
            // Signing + dynamic information: reject both weak static policy and
            // a currently debugged process, before any Keychain lookup.
            if SecCodeCopySigningInformation(code.0, (1 << 1) | (1 << 3), &mut information) != 0 {
                return Err(ReviewStorageError::NativeIdentity);
            }
            let information = Owned::checked(information, ReviewStorageError::NativeIdentity)?;
            if CFGetTypeID(information.0) != CFDictionaryGetTypeID() {
                return Err(ReviewStorageError::NativeIdentity);
            }
            let flags = number(information.0, kSecCodeInfoFlags)?;
            let status = number(information.0, kSecCodeInfoStatus)?;
            if flags & 0x10000 == 0 || flags & 0x2 != 0 || status & 0x10000000 != 0 {
                return Err(ReviewStorageError::NativeIdentity);
            }
            let entitlements = CFDictionaryGetValue(information.0, kSecCodeInfoEntitlementsDict);
            if !entitlements.is_null() {
                if CFGetTypeID(entitlements) != CFDictionaryGetTypeID() {
                    return Err(ReviewStorageError::NativeIdentity);
                }
                for name in [
                    "com.apple.security.get-task-allow",
                    "com.apple.security.cs.disable-library-validation",
                    "com.apple.security.cs.allow-dyld-environment-variables",
                    "com.apple.security.cs.allow-unsigned-executable-memory",
                    "com.apple.security.cs.allow-jit",
                ] {
                    let key = text(name)?;
                    let value = CFDictionaryGetValue(entitlements, key.0);
                    if !value.is_null()
                        && (CFGetTypeID(value) != CFBooleanGetTypeID()
                            || CFBooleanGetValue(value) != 0)
                    {
                        return Err(ReviewStorageError::NativeIdentity);
                    }
                }
            }
        }
        Ok(())
    }

    // Bound every walk before traversing framework-owned data. Unknown native
    // subject formats remain a hold; no parser guesses at requirement bytes.
    unsafe fn subject(
        list: &List,
        depth: usize,
        remaining: &mut usize,
    ) -> Result<Vec<u8>, ReviewStorageError> {
        if depth > 16 {
            return Err(ReviewStorageError::CredentialAcl);
        }
        let mut result = list.kind.to_be_bytes().to_vec();
        let mut element = list.head;
        while !element.is_null() {
            if *remaining == 0 {
                return Err(ReviewStorageError::CredentialAcl);
            }
            *remaining -= 1;
            let item = &*element;
            result.extend(item.word_id.to_be_bytes());
            result.extend(item.kind.to_be_bytes());
            let body = match item.kind {
                0 => {
                    let data = item.value.data;
                    if data.len > 65536 || (data.len > 0 && data.bytes.is_null()) {
                        return Err(ReviewStorageError::CredentialAcl);
                    }
                    if data.len == 0 {
                        Vec::new()
                    } else {
                        std::slice::from_raw_parts(data.bytes, data.len).to_vec()
                    }
                }
                1 => subject(&item.value.list, depth + 1, remaining)?,
                2 => Vec::new(),
                _ => return Err(ReviewStorageError::CredentialAcl),
            };
            result.extend((body.len() as u64).to_be_bytes());
            result.extend(body);
            element = item.next;
        }
        Ok(result)
    }

    fn validate_partition_payload(bytes: &[u8]) -> Result<(), ReviewStorageError> {
        // Developer ID clients use certificate-OU partitions in securityd.
        // This is an additional constraint, never a password-grant subject.
        // Keep the exclusive daemon owner/decrypt/change-ACL checks below.
        let xml = std::str::from_utf8(bytes).map_err(|_| ReviewStorageError::CredentialAcl)?;
        let standard_doctype = "<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">";
        let doctype_count = xml.matches("<!DOCTYPE").count();
        if bytes.len() > 4096
            || !xml.starts_with("<?xml")
            || xml.contains("<!ENTITY")
            || xml.contains('[')
            || xml.contains(']')
            || doctype_count > 1
            || (doctype_count == 1 && !xml.contains(standard_doctype))
            || xml.matches("<key").count() != 1
            || xml.matches("<dict").count() != 1
            || xml.matches("<array").count() != 1
            || xml.matches("<string").count() != 1
        {
            return Err(ReviewStorageError::CredentialAcl);
        }
        unsafe {
            let data = Owned::checked(
                CFDataCreate(null(), bytes.as_ptr(), bytes.len() as isize),
                ReviewStorageError::CredentialAcl,
            )?;
            let value = Owned::checked(
                CFPropertyListCreateWithData(
                    null(),
                    data.0,
                    0,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                ),
                ReviewStorageError::CredentialAcl,
            )?;
            if CFGetTypeID(value.0) != CFDictionaryGetTypeID() || CFDictionaryGetCount(value.0) != 1
            {
                return Err(ReviewStorageError::CredentialAcl);
            }
            let key = text("Partitions")?;
            let partitions = CFDictionaryGetValue(value.0, key.0);
            if partitions.is_null()
                || CFGetTypeID(partitions) != CFArrayGetTypeID()
                || CFArrayGetCount(partitions) != 1
            {
                return Err(ReviewStorageError::CredentialAcl);
            }
            let expected = text("teamid:R859U8DTY9")?;
            if CFEqual(CFArrayGetValueAtIndex(partitions, 0), expected.0) == 0 {
                return Err(ReviewStorageError::CredentialAcl);
            }
        }
        Ok(())
    }

    unsafe fn validate_partition_subject(list: &List) -> Result<(), ReviewStorageError> {
        // CSSM_WORDID_PARTITION = CSSM_WORDID_VENDOR_START + 12. Exactly
        // the native word ID and one bounded XML datum are accepted.
        let first = list.head;
        if list.kind > 2 || first.is_null() || (*first).kind != 2 || (*first).word_id != 65548 {
            return Err(ReviewStorageError::CredentialAcl);
        }
        let payload = (*first).next;
        if payload.is_null()
            || payload != list.tail
            || (*payload).kind != 0
            || !(*payload).next.is_null()
        {
            return Err(ReviewStorageError::CredentialAcl);
        }
        let data = (*payload).value.data;
        if data.len == 0 || data.len > 4096 || data.bytes.is_null() {
            return Err(ReviewStorageError::CredentialAcl);
        }
        validate_partition_payload(std::slice::from_raw_parts(data.bytes, data.len))
    }

    unsafe fn access_subjects(access: Ref) -> Result<(Vec<u8>, Vec<Vec<u8>>), ReviewStorageError> {
        let mut owner = null();
        let mut entries = null();
        let mut count = 0;
        if SecAccessGetOwnerAndACL(access, &mut owner, &mut count, &mut entries) != 0
            || owner.is_null()
            || entries.is_null()
            || count == 0
            || count > 64
        {
            return Err(ReviewStorageError::CredentialAcl);
        }
        if (*owner).delegate != 0 {
            return Err(ReviewStorageError::CredentialAcl);
        }
        let owner = subject(&(*owner).subject, 0, &mut 1024)?;
        let mut sensitive = Vec::new();
        let mut partition_seen = false;
        for entry in std::slice::from_raw_parts(entries, count as usize) {
            let prototype = &entry.prototype;
            let auth = &prototype.authorization;
            if auth.count == 0 || auth.count > 64 || auth.tags.is_null() {
                return Err(ReviewStorageError::CredentialAcl);
            }
            let tags = std::slice::from_raw_parts(auth.tags, auth.count as usize);
            // CSSM_ACL_AUTHORIZATION_PARTITION_ID is vendor start + 2.
            // Unknown/broad/mixed/multiple partitions remain a hold. macOS
            // adds this non-grant ACL to ordinary login-Keychain items.
            if tags.contains(&65538) {
                if tags != [65538] || partition_seen || prototype.delegate != 0 {
                    return Err(ReviewStorageError::CredentialAcl);
                }
                validate_partition_subject(&prototype.subject)?;
                partition_seen = true;
                continue;
            }
            // CSSM_WORDID__STAR_=1; CSSM_WORDID_DECRYPT=24. ANY and decrypt
            // grant password access. All non-encrypt/integrity rights are also
            // restricted, so an ACL editor cannot become a backdoor.
            if tags.iter().any(|tag| !matches!(*tag, 35 | 65539)) {
                if prototype.delegate != 0 {
                    return Err(ReviewStorageError::CredentialAcl);
                }
                sensitive.push(subject(&prototype.subject, 0, &mut 1024)?);
            }
        }
        if sensitive.is_empty() {
            return Err(ReviewStorageError::CredentialAcl);
        }
        Ok((owner, sensitive))
    }

    fn expected_daemon_access() -> Result<Owned, ReviewStorageError> {
        expected_daemon_access_for(None)
    }

    fn expected_daemon_access_for(
        path: Option<&std::ffi::CStr>,
    ) -> Result<Owned, ReviewStorageError> {
        expected_daemon_access_for_descriptor(path, KEYCHAIN_DESCRIPTOR)
    }

    /// The fixed product rule is strengthened by this executable's actual
    /// CodeDirectory hash. No environment or serialized ACL can choose it.
    fn exact_trusted_application(
        path: Option<&std::ffi::CStr>,
        base: &str,
    ) -> Result<Owned, ReviewStorageError> {
        unsafe {
            let mut code = null();
            if let Some(path) = path {
                let bytes = path.to_bytes();
                let url = Owned::checked(
                    CFURLCreateFromFileSystemRepresentation(
                        null(),
                        bytes.as_ptr(),
                        bytes.len() as isize,
                        0,
                    ),
                    ReviewStorageError::CredentialAcl,
                )?;
                if SecStaticCodeCreateWithPath(url.0, 0, &mut code) != 0 {
                    return Err(ReviewStorageError::CredentialAcl);
                }
            } else if SecCodeCopySelf(0, &mut code) != 0 {
                return Err(ReviewStorageError::CredentialAcl);
            }
            let code = Owned::checked(code, ReviewStorageError::CredentialAcl)?;
            let mut information = null();
            if SecCodeCopySigningInformation(code.0, 1 << 1, &mut information) != 0 {
                return Err(ReviewStorageError::CredentialAcl);
            }
            let information = Owned::checked(information, ReviewStorageError::CredentialAcl)?;
            if CFGetTypeID(information.0) != CFDictionaryGetTypeID() {
                return Err(ReviewStorageError::CredentialAcl);
            }
            let unique = CFDictionaryGetValue(information.0, kSecCodeInfoUnique);
            if unique.is_null()
                || CFGetTypeID(unique) != CFDataGetTypeID()
                || CFDataGetLength(unique) != 20
            {
                return Err(ReviewStorageError::CredentialAcl);
            }
            let bytes = CFDataGetBytePtr(unique);
            if bytes.is_null() {
                return Err(ReviewStorageError::CredentialAcl);
            }
            let hash = std::slice::from_raw_parts(bytes, 20)
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect::<String>();
            let rule = text(&format!("{base} and cdhash H\"{hash}\""))?;
            let mut requirement = null();
            if SecRequirementCreateWithString(rule.0, 0, &mut requirement) != 0 {
                return Err(ReviewStorageError::CredentialAcl);
            }
            let requirement = Owned::checked(requirement, ReviewStorageError::CredentialAcl)?;
            // Exact ABI from Apple SecTrustedApplicationPriv.h, exported by the
            // supported SDK/runtime. Missing SPI is a hold, never a path fallback.
            type Create = unsafe extern "C" fn(*const i8, Ref, *mut Ref) -> i32;
            let symbol = libc::dlsym(
                libc::RTLD_DEFAULT,
                b"SecTrustedApplicationCreateFromRequirement\0"
                    .as_ptr()
                    .cast(),
            );
            if symbol.is_null() {
                return Err(ReviewStorageError::CredentialAcl);
            }
            let create: Create = std::mem::transmute(symbol);
            let mut application = null();
            if create(
                EXACT_APPLICATION_URI.as_ptr().cast(),
                requirement.0,
                &mut application,
            ) != 0
            {
                return Err(ReviewStorageError::CredentialAcl);
            }
            Owned::checked(application, ReviewStorageError::CredentialAcl)
        }
    }

    fn expected_daemon_access_for_descriptor(
        path: Option<&std::ffi::CStr>,
        descriptor: &str,
    ) -> Result<Owned, ReviewStorageError> {
        access_for_application(
            exact_trusted_application(path, PRODUCT_REQUIREMENT)?,
            descriptor,
        )
    }

    fn access_for_application(
        application: Owned,
        descriptor: &str,
    ) -> Result<Owned, ReviewStorageError> {
        unsafe {
            let applications = Owned::checked(
                CFArrayCreate(null(), &application.0, 1, null()),
                ReviewStorageError::CredentialAcl,
            )?;
            let description = text(descriptor)?;
            let mut expected = null();
            if SecAccessCreate(description.0, applications.0, &mut expected) != 0 {
                return Err(ReviewStorageError::CredentialAcl);
            }
            let expected = Owned::checked(expected, ReviewStorageError::CredentialAcl)?;
            // The ACL owner must also be the signed daemon. A same-UID owner or
            // allow-all owner could replace an otherwise restrictive read ACL.
            let mut list = null();
            if SecAccessCopyACLList(expected.0, &mut list) != 0 {
                return Err(ReviewStorageError::CredentialAcl);
            }
            let list = Owned::checked(list, ReviewStorageError::CredentialAcl)?;
            if CFGetTypeID(list.0) != CFArrayGetTypeID() {
                return Err(ReviewStorageError::CredentialAcl);
            }
            for i in 0..CFArrayGetCount(list.0) {
                let acl = CFArrayGetValueAtIndex(list.0, i);
                let tags = Owned::checked(
                    SecACLCopyAuthorizations(acl),
                    ReviewStorageError::CredentialAcl,
                )?;
                if CFGetTypeID(tags.0) != CFArrayGetTypeID() {
                    return Err(ReviewStorageError::CredentialAcl);
                }
                for j in 0..CFArrayGetCount(tags.0) {
                    if CFEqual(
                        CFArrayGetValueAtIndex(tags.0, j),
                        kSecACLAuthorizationChangeACL,
                    ) != 0
                        && SecACLSetContents(acl, applications.0, description.0, 0) != 0
                    {
                        return Err(ReviewStorageError::CredentialAcl);
                    }
                }
            }
            Ok(expected)
        }
    }

    fn exclusive_daemon_acl(item: Ref) -> Result<(), ReviewStorageError> {
        exclusive_daemon_acl_for(item, KEYCHAIN_DESCRIPTOR)
    }
    fn exclusive_daemon_acl_for(item: Ref, descriptor: &str) -> Result<(), ReviewStorageError> {
        unsafe {
            let mut actual = null();
            if SecKeychainItemCopyAccess(item, &mut actual) != 0 {
                return Err(ReviewStorageError::CredentialAcl);
            }
            let actual = Owned::checked(actual, ReviewStorageError::CredentialAcl)?;
            exclusive_access_for(actual.0, descriptor)
        }
    }

    fn access_matches_expected(
        actual_owner: &[u8],
        actual_subjects: &[Vec<u8>],
        expected: Ref,
    ) -> Result<bool, ReviewStorageError> {
        let (expected_owner, expected_subjects) = unsafe { access_subjects(expected)? };
        Ok(actual_owner == expected_owner
            && actual_subjects
                .iter()
                .all(|subject| expected_subjects.contains(subject)))
    }

    #[cfg(test)]
    fn current_exe_cstr() -> Option<std::ffi::CString> {
        use std::os::unix::ffi::OsStrExt;
        let exe = std::env::current_exe().ok()?;
        let canonical = std::fs::canonicalize(&exe).unwrap_or(exe);
        std::ffi::CString::new(canonical.as_os_str().as_bytes()).ok()
    }

    fn exclusive_access(actual: Ref) -> Result<(), ReviewStorageError> {
        exclusive_access_for(actual, KEYCHAIN_DESCRIPTOR)
    }
    fn exclusive_access_for(actual: Ref, descriptor: &str) -> Result<(), ReviewStorageError> {
        let (actual_owner, actual_subjects) = unsafe { access_subjects(actual)? };
        let expected_self = expected_daemon_access_for_descriptor(None, descriptor)?;
        if access_matches_expected(&actual_owner, &actual_subjects, expected_self.0)? {
            return Ok(());
        }
        Err(ReviewStorageError::CredentialAcl)
    }

    fn validate_probe_keychain_path(path: &Path) -> Result<std::ffi::CString, ReviewStorageError> {
        use std::os::unix::ffi::OsStrExt;
        if !path.is_absolute() {
            return Err(ReviewStorageError::CredentialAcl);
        }
        let metadata =
            std::fs::symlink_metadata(path).map_err(|_| ReviewStorageError::CredentialAcl)?;
        if metadata.file_type().is_symlink() || !metadata.is_file() {
            return Err(ReviewStorageError::CredentialAcl);
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if metadata.uid() != unsafe { libc::geteuid() } || metadata.mode() & 0o022 != 0 {
                return Err(ReviewStorageError::CredentialAcl);
            }
        }
        std::ffi::CString::new(path.as_os_str().as_bytes())
            .map_err(|_| ReviewStorageError::CredentialAcl)
    }

    fn open_probe_keychain(path: &Path) -> Result<Owned, ReviewStorageError> {
        let c_path = validate_probe_keychain_path(path)?;
        let mut keychain = null();
        unsafe {
            if SecKeychainOpen(c_path.as_ptr(), &mut keychain) != 0 {
                return Err(ReviewStorageError::CredentialAcl);
            }
            let keychain = Owned::checked(keychain, ReviewStorageError::CredentialAcl)?;
            let mut status = 0;
            if SecKeychainGetStatus(keychain.0, &mut status) != 0 || status & 1 == 0 {
                return Err(ReviewStorageError::CredentialAcl);
            }
            Ok(keychain)
        }
    }

    // Selected only for the separately signed installation-proof bundle.
    // Product bundles cannot redirect their keychain using an environment variable.
    static PROOF_KEYCHAIN: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();

    pub(super) fn select_installation_keychain(path: &Path) -> Result<(), ReviewStorageError> {
        signed_identity()?;
        let _kc = open_probe_keychain(path)?;
        PROOF_KEYCHAIN.set(path.to_owned()).map_err(|_|ReviewStorageError::CredentialAcl)
    }

    fn installation_keychain() -> Result<Option<Owned>,ReviewStorageError> {
        PROOF_KEYCHAIN.get().map(|p|open_probe_keychain(p)).transpose()
    }

    fn descriptor(account:&str)->&'static str {
        if account.starts_with(BACKUP_IDENTITY) { BACKUP_KEYCHAIN_DESCRIPTOR } else { KEYCHAIN_DESCRIPTOR }
    }

    pub(super) fn managed_read(name:&str)->Result<Option<Password>,ReviewStorageError> {
        let _guard=no_interaction()?;
        optional_item(name,None)?.map(|item|item_password_for(item.0,descriptor(name))).transpose()
    }

    pub(super) fn managed_add(name:&str, bytes:&[u8])->Result<(),ReviewStorageError>{
        signed_identity()?;
        let _guard=no_interaction()?;
        let kc=installation_keychain()?;
        let service=text(KEYCHAIN_SERVICE)?;
        let account=text(name)?;
        let access=expected_daemon_access_for_descriptor(None,descriptor(name))?;
        unsafe {
            let value=Owned::checked(CFDataCreate(null(),bytes.as_ptr(),bytes.len() as isize),ReviewStorageError::CredentialAcl)?;
            let mut fields=vec![
                (kSecClass,kSecClassGenericPassword),(kSecAttrService,service.0),
                (kSecAttrAccount,account.0),(kSecValueData,value.0),(kSecAttrAccess,access.0),
                (kSecReturnRef,kCFBooleanTrue),(kSecUseAuthenticationUI,kSecUseAuthenticationUIFail),
            ];
            if let Some(kc)=kc.as_ref(){fields.push((kSecUseKeychain,kc.0));}
            let attributes=dictionary(&fields)?;
            let mut result=null();
            if SecItemAdd(attributes.0,&mut result)!=0 {return Err(ReviewStorageError::CredentialAcl);}
            let item=Owned::checked(result,ReviewStorageError::CredentialAcl)?;
            exclusive_daemon_acl_for(item.0,descriptor(name))?;
            if item_password_for(item.0,descriptor(name))?.0 != bytes {
                return Err(ReviewStorageError::CredentialUnavailable);
            }
        }
        Ok(())
    }

    // Only the installer journal is mutable. Existing role secrets, other
    // service accounts and unrecognized records are never overwritten.
    pub(super) fn update_journal(before:&[u8],after:&[u8])->Result<(),ReviewStorageError>{
        let _guard=no_interaction()?;
        let item=runtime_item_for(super::managed::JOURNAL)?;
        if item_password(item.0)?.0 != before || after.len()>65536 {
            return Err(ReviewStorageError::ServerBinding);
        }
        unsafe{
            if SecKeychainItemModifyAttributesAndData(item.0,null(),after.len() as u32,after.as_ptr().cast())!=0 {
                return Err(ReviewStorageError::CredentialAcl);
            }
        }
        if item_password(item.0)?.0 != after {return Err(ReviewStorageError::ServerBinding);}
        Ok(())
    }

    fn runtime_item_in_keychain(
        account_name: &str,
        keychain: Option<Ref>,
    ) -> Result<Owned, ReviewStorageError> {
        optional_item(account_name,keychain)?.ok_or(ReviewStorageError::CredentialUnavailable)
    }

    fn optional_item(account_name:&str, keychain:Option<Ref>)->Result<Option<Owned>,ReviewStorageError>{
        signed_identity()?;
        let installer=installation_keychain()?;
        let keychain=installer.as_ref().map(|kc|kc.0).or(keychain);
        let service = text(KEYCHAIN_SERVICE)?;
        let account = text(account_name)?;
        unsafe {
            let mut pairs = vec![
                (kSecClass, kSecClassGenericPassword),
                (kSecAttrService, service.0),
                (kSecAttrAccount, account.0),
                (kSecMatchLimit, kSecMatchLimitOne),
                (kSecReturnRef, kCFBooleanTrue),
                (kSecUseAuthenticationUI, kSecUseAuthenticationUIFail),
            ];
            let search_list = if let Some(kc) = keychain {
                Some(Owned::checked(
                    CFArrayCreate(null(), &kc, 1, null()),
                    ReviewStorageError::CredentialUnavailable,
                )?)
            } else {
                None
            };
            if let Some(ref list) = search_list {
                pairs.push((kSecMatchSearchList, list.0));
            }
            let query = dictionary(&pairs)?;
            let mut item = null();
            match SecItemCopyMatching(query.0, &mut item) {
                0 => (),
                -25300 => return Ok(None), // errSecItemNotFound only
                _ => return Err(ReviewStorageError::CredentialUnavailable),
            }
            let item = Owned::checked(item, ReviewStorageError::CredentialUnavailable)?;
            exclusive_daemon_acl_for(
                item.0,
                if account_name.starts_with(BACKUP_IDENTITY) {
                    BACKUP_KEYCHAIN_DESCRIPTOR
                } else {
                    KEYCHAIN_DESCRIPTOR
                },
            )?;
            Ok(Some(item))
        }
    }

    fn runtime_item_for(account_name: &str) -> Result<Owned, ReviewStorageError> {
        runtime_item_in_keychain(account_name, None)
    }

    pub(super) fn runtime_password() -> Result<Password, ReviewStorageError> {
        let item = runtime_item_for(RUNTIME_IDENTITY)?;
        let password = item_password(item.0)?;
        signed_identity()?;
        Ok(password)
    }

    fn runtime_connection_identity_in_keychain(
        keychain: Option<Ref>,
    ) -> Result<BoundConnectionIdentity, ReviewStorageError> {
        let item = runtime_item_in_keychain(CONNECTION_IDENTITY, keychain)?;
        let bytes = item_password(item.0)?;
        BoundConnectionIdentity::parse(&bytes.0)
    }

    pub(super) fn runtime_connection_identity(
    ) -> Result<BoundConnectionIdentity, ReviewStorageError> {
        runtime_connection_identity_in_keychain(None)
    }

    pub(super) fn backup_material(
        probe_override: bool,
    ) -> Result<(BoundConnectionIdentity, Password), ReviewStorageError> {
        signed_identity()?;
        let _interaction = no_interaction()?;
        let keychain = if probe_override {
            std::env::var_os("CHAINWORKS_REVIEW_STORAGE_PROBE_KEYCHAIN")
                .map(|path| open_probe_keychain(Path::new(&path)))
                .transpose()?
        } else {
            None
        };
        let kc_ref = keychain.as_ref().map(|kc| kc.0);
        let connection = runtime_item_in_keychain(BACKUP_CONNECTION_IDENTITY, kc_ref)?;
        let bytes = item_password_for(connection.0, BACKUP_KEYCHAIN_DESCRIPTOR)?;
        let binding = BoundConnectionIdentity::parse(&bytes.0)?;
        if binding.username != BACKUP_IDENTITY {
            return Err(ReviewStorageError::ServerBinding);
        }
        let item = runtime_item_in_keychain(BACKUP_IDENTITY, kc_ref)?;
        let password = item_password_for(item.0, BACKUP_KEYCHAIN_DESCRIPTOR)?;
        signed_identity()?;
        Ok((binding, password))
    }

    fn item_password(item: Ref) -> Result<Password, ReviewStorageError> {
        item_password_for(item, KEYCHAIN_DESCRIPTOR)
    }
    fn item_password_for(item: Ref, descriptor: &str) -> Result<Password, ReviewStorageError> {
        exclusive_daemon_acl_for(item, descriptor)?;
        unsafe {
            let query = dictionary(&[
                (kSecValueRef, item),
                (kSecReturnData, kCFBooleanTrue),
                (kSecUseAuthenticationUI, kSecUseAuthenticationUIFail),
            ])?;
            let mut data = null();
            if SecItemCopyMatching(query.0, &mut data) != 0 {
                return Err(ReviewStorageError::CredentialUnavailable);
            }
            let data = Owned::checked(data, ReviewStorageError::CredentialUnavailable)?;
            if CFGetTypeID(data.0) != CFDataGetTypeID() {
                return Err(ReviewStorageError::CredentialUnavailable);
            }
            let len = CFDataGetLength(data.0);
            if len <= 0 || len > 65536 {
                return Err(ReviewStorageError::CredentialUnavailable);
            }
            // Revalidate after read before the client can use the bytes.
            exclusive_daemon_acl_for(item, descriptor)?;
            Ok(Password(
                std::slice::from_raw_parts(CFDataGetBytePtr(data.0), len as usize).to_vec(),
            ))
        }
    }

    struct TemporaryKeychain {
        keychain: Owned,
        root: std::path::PathBuf,
    }
    impl Drop for TemporaryKeychain {
        fn drop(&mut self) {
            unsafe {
                SecKeychainDelete(self.keychain.0);
            }
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    struct InteractionGuard(u8);
    impl Drop for InteractionGuard {
        fn drop(&mut self) {
            unsafe {
                SecKeychainSetUserInteractionAllowed(self.0);
            }
        }
    }
    fn no_interaction() -> Result<InteractionGuard, ReviewStorageError> {
        let mut allowed = 0;
        unsafe {
            if SecKeychainGetUserInteractionAllowed(&mut allowed) != 0
                || SecKeychainSetUserInteractionAllowed(0) != 0
            {
                return Err(ReviewStorageError::CredentialAcl);
            }
        }
        Ok(InteractionGuard(allowed))
    }

    fn find_password(keychain: Ref, service: &str, account: &str) -> Result<Password, i32> {
        let mut len = 0;
        let mut password = std::ptr::null_mut();
        let status = unsafe {
            SecKeychainFindGenericPassword(
                keychain,
                service.len() as u32,
                service.as_ptr().cast(),
                account.len() as u32,
                account.as_ptr().cast(),
                &mut len,
                &mut password,
                std::ptr::null_mut(),
            )
        };
        if status != 0 {
            return Err(status);
        }
        if password.is_null() || len == 0 || len > 4096 {
            if !password.is_null() {
                unsafe {
                    SecKeychainItemFreeContent(null(), password);
                }
            }
            return Err(-50);
        }
        let bytes = unsafe { std::slice::from_raw_parts_mut(password.cast::<u8>(), len as usize) };
        let result = Password(bytes.to_vec());
        for byte in bytes {
            unsafe { std::ptr::write_volatile(byte, 0) };
        }
        unsafe {
            SecKeychainItemFreeContent(null(), password);
        }
        Ok(result)
    }

    /// Only the ad-hoc child uses this path. It returns a boolean denial and
    /// never serializes credential data, including an unexpected granted read.
    pub(super) fn provider_denied(path: &Path, service: &str) -> Result<bool, ReviewStorageError> {
        use std::os::unix::ffi::OsStrExt;
        let path = std::ffi::CString::new(path.as_os_str().as_bytes())
            .map_err(|_| ReviewStorageError::CredentialAcl)?;
        let _interaction = no_interaction()?;
        let mut keychain = null();
        unsafe {
            if SecKeychainOpen(path.as_ptr(), &mut keychain) != 0 {
                return Err(ReviewStorageError::CredentialAcl);
            }
            let keychain = Owned::checked(keychain, ReviewStorageError::CredentialAcl)?;
            let mut status = 0;
            // A locked/missing keychain is not evidence that the signed ACL
            // denied an otherwise available synthetic credential.
            if SecKeychainGetStatus(keychain.0, &mut status) != 0 || status & 1 == 0 {
                return Err(ReviewStorageError::CredentialAcl);
            }
            match find_password(keychain.0, service, "provider-probe") {
                Ok(password) => {
                    drop(password);
                    Ok(false)
                }
                // errSecAuthFailed / errSecInteractionNotAllowed are actual
                // denied reads. Missing item and transport errors prove nothing.
                Err(-25293 | -25308) => Ok(true),
                Err(_) => Err(ReviewStorageError::CredentialAcl),
            }
        }
    }

    fn run_child(mut command: std::process::Command) -> Result<Vec<u8>, ReviewStorageError> {
        // A qualification peer needs normal OS discovery but no developer,
        // model-provider, or PostgreSQL credentials from the parent.
        command.env_clear().env("PATH", "/usr/bin:/bin");
        for key in ["HOME", "TMPDIR"] {
            if let Some(value) = std::env::var_os(key) {
                command.env(key, value);
            }
        }
        command
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null());
        let mut child = command
            .spawn()
            .map_err(|_| ReviewStorageError::CredentialAcl)?;
        let end = std::time::Instant::now() + Duration::from_secs(10);
        loop {
            match child.try_wait() {
                Ok(Some(status)) if status.success() => {
                    return child
                        .wait_with_output()
                        .map(|output| output.stdout)
                        .map_err(|_| ReviewStorageError::CredentialAcl);
                }
                Ok(Some(_)) | Err(_) => return Err(ReviewStorageError::CredentialAcl),
                Ok(None) if std::time::Instant::now() < end => {
                    std::thread::sleep(Duration::from_millis(25))
                }
                Ok(None) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(ReviewStorageError::CredentialAcl);
                }
            }
        }
    }

    fn make_provider_copy(binary: &Path) -> Result<(), ReviewStorageError> {
        std::fs::copy(
            std::env::current_exe().map_err(|_| ReviewStorageError::NativeIdentity)?,
            binary,
        )
        .map_err(|_| ReviewStorageError::CredentialAcl)?;
        // Give the child a genuinely different signing identity. Reusing the
        // signed helper would test the authorized daemon, not a provider.
        let mut resign = std::process::Command::new("/usr/bin/codesign");
        resign
            .args([
                "--force",
                "--sign",
                "-",
                "--identifier",
                "com.chainworks.forge.synthetic-provider",
            ])
            .arg(binary);
        run_child(resign)?;
        Ok(())
    }

    fn verify_provider_connection_denial(
        binary: &Path,
        directory: &Path,
        binding: &BoundConnectionIdentity,
    ) -> Result<AuthenticationDenial, ReviewStorageError> {
        let binding_path = directory.join("connection.json");
        let binding_json =
            serde_json::to_vec(binding).map_err(|_| ReviewStorageError::ServerBinding)?;
        std::fs::write(&binding_path, binding_json)
            .map_err(|_| ReviewStorageError::ServerBinding)?;
        let mut connection_probe = std::process::Command::new(binary);
        connection_probe
            .arg("--review-storage-provider-connection-probe")
            .arg(&binding_path);
        let output = run_child(connection_probe)?;
        #[derive(Deserialize)]
        struct Denial {
            username: String,
            provider_connection_denied: bool,
            authentication_sqlstate: AuthenticationDenial,
        }
        let result: Denial =
            serde_json::from_slice(&output).map_err(|_| ReviewStorageError::CredentialAcl)?;
        if result.username != binding.username || !result.provider_connection_denied {
            return Err(ReviewStorageError::CredentialAcl);
        }
        Ok(result.authentication_sqlstate)
    }

    // Only the distinct, ad-hoc-signed child runs this check. Return one bit
    // and distinguish ACL denial from an absent item or any other error.
    pub(super) fn fixed_accounts_denied() -> Result<bool, ReviewStorageError> {
        let _interaction = no_interaction()?;
        for account in [
            RUNTIME_IDENTITY,
            CONNECTION_IDENTITY,
            BACKUP_IDENTITY,
            BACKUP_CONNECTION_IDENTITY,
        ] {
            match find_password(null(), KEYCHAIN_SERVICE, account) {
                Err(-25293 | -25308) => (),
                Ok(_) => return Ok(false),
                Err(_) => return Err(ReviewStorageError::CredentialAcl),
            }
        }
        Ok(true)
    }

    pub(super) fn provisioned_denials(
        runtime: &BoundConnectionIdentity,
        backup: &BoundConnectionIdentity,
    ) -> Result<[AuthenticationDenial; 2], ReviewStorageError> {
        use std::os::unix::fs::DirBuilderExt;
        signed_identity()?;
        let root =
            std::env::temp_dir().join(format!("review-storage-read-only-{}", uuid::Uuid::new_v4()));
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&root)
            .map_err(|_| ReviewStorageError::CredentialAcl)?;
        let result = (|| {
            let binary = root.join("provider-probe");
            make_provider_copy(&binary)?;
            let mut child = std::process::Command::new(&binary);
            child.arg("--review-storage-provisioned-keychain-denial");
            let output = run_child(child)?;
            if serde_json::from_slice::<bool>(&output).ok() != Some(true) {
                return Err(ReviewStorageError::CredentialAcl);
            }
            Ok([
                verify_provider_connection_denial(&binary, &root, runtime)?,
                verify_provider_connection_denial(&binary, &root, backup)?,
            ])
        })();
        std::fs::remove_dir_all(root).map_err(|_| ReviewStorageError::CredentialAcl)?;
        result
    }

    pub(super) fn synthetic_provider_denial(mode: DaemonMode) -> Result<(), ReviewStorageError> {
        use std::os::unix::ffi::OsStrExt;
        use std::os::unix::fs::PermissionsExt;
        signed_identity()?;
        if !mode.is_packaged() {
            return Err(ReviewStorageError::NativeIdentity);
        }
        let _interaction = no_interaction()?;
        let probe_keychain = match std::env::var_os("CHAINWORKS_REVIEW_STORAGE_PROBE_KEYCHAIN") {
            Some(path) => Some(open_probe_keychain(Path::new(&path))?),
            None => None,
        };
        let kc_ref = probe_keychain.as_ref().map(|kc| kc.0);
        // Inspect only the actual runtime item's access metadata. Acceptance
        // never extracts a real runtime password; all read tests use a canary.
        let _runtime_item = runtime_item_in_keychain(RUNTIME_IDENTITY, kc_ref)?;
        let config_path = std::env::var_os("CHAINWORKS_REVIEW_STORAGE_CONFIG")
            .ok_or(ReviewStorageError::Configuration)?;
        let config = read_configuration(Path::new(&config_path))?;
        config.validate(mode, false)?;
        if config.fixture {
            return Err(ReviewStorageError::FixtureNotAuthorized);
        }
        let binding = runtime_connection_identity_in_keychain(kc_ref)?;
        let _bound_options = binding.options(&config)?;
        let root = std::env::temp_dir().join(format!(
            "chainworks-review-storage-keychain-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir(&root).map_err(|_| ReviewStorageError::CredentialAcl)?;
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700))
            .map_err(|_| ReviewStorageError::CredentialAcl)?;
        let keychain_path = root.join("synthetic.keychain-db");
        let path = std::ffi::CString::new(keychain_path.as_os_str().as_bytes())
            .map_err(|_| ReviewStorageError::CredentialAcl)?;
        let keychain_password = Password(uuid::Uuid::new_v4().to_string().into_bytes());
        let canary = Password(uuid::Uuid::new_v4().to_string().into_bytes());
        let service = format!("review-storage-synthetic-{}", uuid::Uuid::new_v4());
        let mut keychain = null();
        unsafe {
            if SecKeychainCreate(
                path.as_ptr(),
                keychain_password.0.len() as u32,
                keychain_password.0.as_ptr().cast(),
                0,
                null(),
                &mut keychain,
            ) != 0
            {
                let _ = std::fs::remove_dir_all(&root);
                return Err(ReviewStorageError::CredentialAcl);
            }
            let temporary = TemporaryKeychain {
                keychain: Owned::checked(keychain, ReviewStorageError::CredentialAcl)?,
                root,
            };
            let access = expected_daemon_access()?;
            let service_value = text(&service)?;
            let account_value = text("provider-probe")?;
            let canary_value = Owned::checked(
                CFDataCreate(null(), canary.0.as_ptr(), canary.0.len() as isize),
                ReviewStorageError::CredentialAcl,
            )?;
            let attributes = dictionary(&[
                (kSecClass, kSecClassGenericPassword),
                (kSecAttrService, service_value.0),
                (kSecAttrAccount, account_value.0),
                (kSecValueData, canary_value.0),
                (kSecAttrAccess, access.0),
                (kSecUseKeychain, temporary.keychain.0),
                (kSecReturnRef, kCFBooleanTrue),
                (kSecUseAuthenticationUI, kSecUseAuthenticationUIFail),
            ])?;
            let mut item = null();
            if SecItemAdd(attributes.0, &mut item) != 0 {
                return Err(ReviewStorageError::CredentialAcl);
            }
            let item = Owned::checked(item, ReviewStorageError::CredentialAcl)?;
            exclusive_daemon_acl(item.0)?;
            let observed = find_password(temporary.keychain.0, &service, "provider-probe")
                .map_err(|_| ReviewStorageError::CredentialAcl)?;
            if observed.0 != canary.0 {
                return Err(ReviewStorageError::CredentialAcl);
            }
            drop(observed);
            let binary = temporary.root.join("provider-probe");
            make_provider_copy(&binary)?;
            let mut probe = std::process::Command::new(&binary);
            probe
                .arg("--review-storage-provider-keychain-probe")
                .arg(&keychain_path)
                .arg(&service);
            let output = run_child(probe)?;
            let result: serde_json::Value =
                serde_json::from_slice(&output).map_err(|_| ReviewStorageError::CredentialAcl)?;
            if result
                .get("provider_denied")
                .and_then(|value| value.as_bool())
                != Some(true)
            {
                return Err(ReviewStorageError::CredentialAcl);
            }
            verify_provider_connection_denial(&binary, &temporary.root, &binding)?;
            // A post-probe self read distinguishes ACL denial from an item that
            // disappeared or a keychain that became inaccessible mid-test.
            let observed = find_password(temporary.keychain.0, &service, "provider-probe")
                .map_err(|_| ReviewStorageError::CredentialAcl)?;
            if observed.0 != canary.0 {
                return Err(ReviewStorageError::CredentialAcl);
            }
            Ok(())
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn provider_denial_requires_the_requested_role_and_authentication_sqlstate() {
            use std::os::unix::fs::PermissionsExt;
            let root = tempfile::tempdir().unwrap();
            let child = root.path().join("provider-result-fixture");
            let backup = BoundConnectionIdentity {
                contract_version: "review_storage_v1".into(), host: "127.0.0.1".into(),
                port: 4193, database: "review_storage".into(), username: BACKUP_IDENTITY.into(),
                execution_store_id: Some(uuid::Uuid::from_u128(115)), recovery_point:None,
            tls_root_certificate_pem: "owned fixture".into(),
            };
            for (role, denied, state, expected) in [
                (BACKUP_IDENTITY, true, Some("28P01"), true),
                (BACKUP_IDENTITY, true, Some("28000"), true),
                (RUNTIME_IDENTITY, true, Some("28P01"), false),
                (BACKUP_IDENTITY, false, None, false),
                (BACKUP_IDENTITY, true, Some("08006"), false),
            ] {
                let observation = serde_json::json!({"username":role,
                    "provider_connection_denied":denied, "authentication_sqlstate":state});
                std::fs::write(&child, format!("#!/bin/sh\nprintf '%s\\n' '{observation}'\n")).unwrap();
                std::fs::set_permissions(&child, std::fs::Permissions::from_mode(0o700)).unwrap();
                assert_eq!(
                    verify_provider_connection_denial(&child, root.path(), &backup).is_ok(),
                    expected, "{observation}"
                );
            }
        }

        // Ad-hoc unit binaries never satisfy the fixed production product rule.
        // This generic constructor exists only in tests and cannot be selected
        // by any runtime environment or serialized credential configuration.
        fn fixture_access(descriptor: &str) -> Owned {
            access_for_application(exact_trusted_application(None, "true").unwrap(), descriptor)
                .unwrap()
        }
        fn fixture_password(item: Ref, descriptor: &str) -> Password {
            unsafe {
                let expected = fixture_access(descriptor);
                let mut actual = null();
                assert_eq!(SecKeychainItemCopyAccess(item, &mut actual), 0);
                let actual = Owned::checked(actual, ReviewStorageError::CredentialAcl).unwrap();
                let (owner, subjects) = access_subjects(actual.0).unwrap();
                assert!(access_matches_expected(&owner, &subjects, expected.0).unwrap());
                let query = dictionary(&[
                    (kSecValueRef, item),
                    (kSecReturnData, kCFBooleanTrue),
                    (kSecUseAuthenticationUI, kSecUseAuthenticationUIFail),
                ])
                .unwrap();
                let mut data = null();
                assert_eq!(SecItemCopyMatching(query.0, &mut data), 0);
                let data = Owned::checked(data, ReviewStorageError::CredentialAcl).unwrap();
                assert_eq!(CFGetTypeID(data.0), CFDataGetTypeID());
                let len = CFDataGetLength(data.0);
                assert!(len > 0 && len <= 65536);
                Password(
                    std::slice::from_raw_parts(CFDataGetBytePtr(data.0), len as usize).to_vec(),
                )
            }
        }

        #[test]
        fn review_storage_native_fixture_roundtrips_acl_without_production_attestation() {
            use std::os::unix::ffi::OsStrExt;
            let root = tempfile::tempdir().unwrap();
            let path = root.path().join("synthetic.keychain-db");
            let path = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
            let password = Password(uuid::Uuid::new_v4().to_string().into_bytes());
            let canary = Password(b"synthetic-native-fixture-canary".to_vec());
            let _interaction = no_interaction().unwrap();
            let access = fixture_access(KEYCHAIN_DESCRIPTOR);
            unsafe {
                let mut keychain = null();
                assert_eq!(
                    SecKeychainCreate(
                        path.as_ptr(),
                        password.0.len() as u32,
                        password.0.as_ptr().cast(),
                        0,
                        access.0,
                        &mut keychain
                    ),
                    0
                );
                let temporary = TemporaryKeychain {
                    keychain: Owned::checked(keychain, ReviewStorageError::CredentialAcl).unwrap(),
                    root: root.path().to_owned(),
                };
                let service = text("review-storage-synthetic-fixture").unwrap();
                let account = text("provider-probe").unwrap();
                let data = Owned::checked(
                    CFDataCreate(null(), canary.0.as_ptr(), canary.0.len() as isize),
                    ReviewStorageError::CredentialAcl,
                )
                .unwrap();
                let attrs = dictionary(&[
                    (kSecClass, kSecClassGenericPassword),
                    (kSecAttrService, service.0),
                    (kSecAttrAccount, account.0),
                    (kSecValueData, data.0),
                    (kSecAttrAccess, access.0),
                    (kSecUseKeychain, temporary.keychain.0),
                    (kSecReturnRef, kCFBooleanTrue),
                    (kSecUseAuthenticationUI, kSecUseAuthenticationUIFail),
                ])
                .unwrap();
                let mut item = null();
                assert_eq!(SecItemAdd(attrs.0, &mut item), 0);
                let item = Owned::checked(item, ReviewStorageError::CredentialAcl).unwrap();
                assert_eq!(
                    exclusive_daemon_acl(item.0),
                    Err(ReviewStorageError::CredentialAcl)
                );
                let client_read = fixture_password(item.0, KEYCHAIN_DESCRIPTOR);
                assert_eq!(client_read.0, canary.0);
                let read = find_password(
                    temporary.keychain.0,
                    "review-storage-synthetic-fixture",
                    "provider-probe",
                )
                .unwrap();
                assert_eq!(read.0, canary.0);

                // Backup credentials use a distinct native ACL descriptor on
                // both sides of the protected read.
                let backup_access = fixture_access(BACKUP_KEYCHAIN_DESCRIPTOR);
                let backup_account = text("backup-probe").unwrap();
                let backup_attrs = dictionary(&[
                    (kSecClass, kSecClassGenericPassword),
                    (kSecAttrService, service.0),
                    (kSecAttrAccount, backup_account.0),
                    (kSecValueData, data.0),
                    (kSecAttrAccess, backup_access.0),
                    (kSecUseKeychain, temporary.keychain.0),
                    (kSecReturnRef, kCFBooleanTrue),
                    (kSecUseAuthenticationUI, kSecUseAuthenticationUIFail),
                ])
                .unwrap();
                let mut backup_item = null();
                assert_eq!(SecItemAdd(backup_attrs.0, &mut backup_item), 0);
                let backup_item =
                    Owned::checked(backup_item, ReviewStorageError::CredentialAcl).unwrap();
                assert_eq!(
                    exclusive_daemon_acl(backup_item.0),
                    Err(ReviewStorageError::CredentialAcl)
                );
                let backup_read = fixture_password(backup_item.0, BACKUP_KEYCHAIN_DESCRIPTOR);
                assert_eq!(backup_read.0, canary.0);
            }
            // No production eligibility or signature claim is derived here.
            assert_eq!(identity_for_test(), Err(ReviewStorageError::NativeIdentity));
        }

        #[test]
        fn review_storage_native_partition_accepts_only_one_product_team() {
            let plist = |values: &str| {
                format!("<?xml version=\"1.0\" encoding=\"UTF-8\"?><plist version=\"1.0\"><dict><key>Partitions</key><array>{values}</array></dict></plist>")
            };
            validate_partition_payload(plist("<string>teamid:R859U8DTY9</string>").as_bytes())
                .unwrap();
            for values in [
                "",
                "<string>apple:</string>",
                "<string>unsigned:</string>",
                "<string>cdhash:deadbeef</string>",
                "<string>teamid:OTHER</string>",
                "<string>teamid:R859U8DTY9</string><string>apple:</string>",
            ] {
                assert_eq!(
                    validate_partition_payload(plist(values).as_bytes()),
                    Err(ReviewStorageError::CredentialAcl)
                );
            }
            for bytes in [b"not XML".as_slice(), b"<?xml broken".as_slice(),
                b"<?xml?><!DOCTYPE x [<!ENTITY x 'expanded'>]><plist/>".as_slice(),
                b"<?xml?><plist><dict><key>Unknown</key><array><string>teamid:R859U8DTY9</string></array></dict></plist>".as_slice(),
                b"<?xml?><!DOCTYPE plist SYSTEM \"https://example.invalid/evil\"><plist/>".as_slice(),
                b"<?xml?><plist><dict><key>Partitions</key><array><string>apple:</string></array><key>Partitions</key><array><string>teamid:R859U8DTY9</string></array></dict></plist>".as_slice(),
                &[b'x';4097]] {
                assert_eq!(validate_partition_payload(bytes), Err(ReviewStorageError::CredentialAcl));
            }
        }

        #[test]
        fn review_storage_native_partition_rejects_unknown_subject_shape() {
            let xml = b"<?xml version=\"1.0\"?><plist version=\"1.0\"><dict><key>Partitions</key><array><string>teamid:R859U8DTY9</string></array></dict></plist>";
            let mut payload = Element {
                next: null(),
                word_id: 0,
                kind: 0,
                value: ElementValue {
                    data: Data {
                        len: xml.len(),
                        bytes: xml.as_ptr(),
                    },
                },
            };
            let mut word = Element {
                next: std::ptr::addr_of!(payload),
                word_id: 65548,
                kind: 2,
                value: ElementValue {
                    data: Data {
                        len: 0,
                        bytes: null(),
                    },
                },
            };
            let list = List {
                kind: 2,
                head: std::ptr::addr_of!(word),
                tail: std::ptr::addr_of!(payload),
            };
            unsafe {
                validate_partition_subject(&list).unwrap();
            }
            word.word_id = 65549;
            assert_eq!(
                unsafe { validate_partition_subject(&list) },
                Err(ReviewStorageError::CredentialAcl)
            );
            word.word_id = 65548;
            payload.next = std::ptr::addr_of!(word);
            assert_eq!(
                unsafe { validate_partition_subject(&list) },
                Err(ReviewStorageError::CredentialAcl)
            );
            payload.next = null();
            payload.value = ElementValue {
                data: Data {
                    len: 4097,
                    bytes: xml.as_ptr(),
                },
            };
            assert_eq!(
                unsafe { validate_partition_subject(&list) },
                Err(ReviewStorageError::CredentialAcl)
            );
        }

        #[test]
        fn review_storage_native_acl_rejects_allow_all_owner_and_readers() {
            // In-memory native ACL objects only. This exercises the public
            // native subject representation; it does not claim signed proof.
            let actual = expected_daemon_access().unwrap();
            let (owner, readers) = unsafe { access_subjects(actual.0).unwrap() };
            assert!(
                readers.contains(&owner),
                "ACL owner must carry the same native signed-self subject as the credential reader"
            );
            exclusive_access(actual.0).unwrap();
            unsafe {
                let mut acls = null();
                assert_eq!(SecAccessCopyACLList(actual.0, &mut acls), 0);
                let acls = Owned::checked(acls, ReviewStorageError::CredentialAcl).unwrap();
                let description = text(KEYCHAIN_DESCRIPTOR).unwrap();
                for i in 0..CFArrayGetCount(acls.0) {
                    assert_eq!(
                        SecACLSetContents(
                            CFArrayGetValueAtIndex(acls.0, i),
                            null(),
                            description.0,
                            0
                        ),
                        0
                    );
                }
            }
            assert_eq!(
                exclusive_access(actual.0),
                Err(ReviewStorageError::CredentialAcl)
            );
        }

        #[test]
        fn review_storage_native_acl_accepts_current_exe_trusted_application_and_rejects_foreign_path(
        ) {
            let exe = current_exe_cstr().expect("current_exe cstr");
            let exe_access = expected_daemon_access_for(Some(&exe)).unwrap();
            exclusive_access(exe_access.0).unwrap();

            let foreign = std::ffi::CString::new("/usr/bin/true").unwrap();
            let foreign_access = expected_daemon_access_for(Some(&foreign)).unwrap();
            assert_eq!(
                exclusive_access(foreign_access.0),
                Err(ReviewStorageError::CredentialAcl)
            );
        }
    }

    #[cfg(test)]
    pub(super) fn identity_for_test() -> Result<(), ReviewStorageError> {
        signed_identity()
    }

    #[cfg(test)]
    pub(super) fn validate_probe_keychain_for_test(path: &Path) -> Result<(), ReviewStorageError> {
        validate_probe_keychain_path(path).map(|_| ())
    }
}

/// The probe reports observations from this executable, never supplied proof
/// flags. Native signature, synthetic Keychain self/provider reads, and an
/// actual provider-side no-password connection attempt must all be observed.
#[derive(serde::Serialize)]
pub struct CredentialProbe {
    pub contract_version: &'static str,
    pub fixture: bool,
    pub probe_keychain_override: bool,
    pub signed_hardened_daemon_and_acl_verified: bool,
    pub provider_keychain_denial_verified: bool,
    pub provider_connection_denial_verified: bool,
    pub backup_export_restore_verified: bool,
    pub backup_export_format: &'static str,
    pub production_eligible: bool,
    pub runtime_identity: &'static str,
    pub migration_identity: &'static str,
    pub backup_identity: &'static str,
    pub error_code: Option<String>,
}

/// This command runs before mode, configuration, authentication and DB startup.
pub fn build_identity() -> anyhow::Result<serde_json::Value> {
    use sha2::{Digest, Sha256};
    let mut sha = Sha256::new();
    std::io::copy(
        &mut std::fs::File::open(std::env::current_exe()?)?,
        &mut sha,
    )?;
    Ok(serde_json::json!({
        "schema_version": "review_storage_build_identity_v1",
        "source_sha256": engine::review_storage_activation::compiled_source_fingerprint(),
        "binary_sha256": format!("{:x}", sha.finalize()),
    }))
}

pub fn provisioned_keychain_denial() -> bool {
    native::fixed_accounts_denied().unwrap_or(false)
}

fn verify_paired_bindings(
    runtime: &BoundConnectionIdentity,
    backup: &BoundConnectionIdentity,
) -> Result<(), ReviewStorageError> {
    if runtime.username != RUNTIME_IDENTITY
        || backup.username != BACKUP_IDENTITY
        || runtime.host != backup.host
        || runtime.port != backup.port
        || runtime.database != backup.database
        || runtime.execution_store_id.is_none_or(|id|id.is_nil())
        || runtime.execution_store_id != backup.execution_store_id
        || runtime.tls_root_certificate_pem != backup.tls_root_certificate_pem
    {
        return Err(ReviewStorageError::ServerBinding);
    }
    Ok(())
}

async fn read_only_role_pool(
    binding: &BoundConnectionIdentity,
    password: &Password,
) -> Result<PgPool, ReviewStorageError> {
    if password.0.is_empty() || password.0.len() > 4096 {
        return Err(ReviewStorageError::CredentialUnavailable);
    }
    let text =
        std::str::from_utf8(&password.0).map_err(|_| ReviewStorageError::CredentialUnavailable)?;
    let options = binding
        .provider_options()?
        .password(text)
        .options([("default_transaction_read_only", "on")]);
    PgPoolOptions::new()
        .max_connections(1)
        .acquire_timeout(DEADLINE)
        .connect_with(options)
        .await
        .map_err(|_| ReviewStorageError::Unavailable)
}

/// Read the same normally discovered credentials as the daemon, verify both
/// authenticated roles, and observe an independent provider's denied reads.
/// Recovery/export and negative mutations run only on the isolated fixture.
pub async fn provisioned_boundary(
    mode: DaemonMode,
) -> Result<serde_json::Value, ReviewStorageError> {
    if !mode.is_packaged()
        || std::env::var_os("CHAINWORKS_REVIEW_STORAGE_TEST_CONFIG").is_some()
        || std::env::var_os("CHAINWORKS_REVIEW_STORAGE_PROBE_KEYCHAIN").is_some()
        || std::env::vars_os()
            .any(|(key, _)| key.to_string_lossy().to_ascii_uppercase().starts_with("PG"))
    {
        return Err(ReviewStorageError::Configuration);
    }
    let path = std::env::var_os("CHAINWORKS_REVIEW_STORAGE_CONFIG")
        .ok_or(ReviewStorageError::Configuration)?;
    let config = read_configuration(Path::new(&path))?;
    config.validate(mode, false)?;
    if config.fixture {
        return Err(ReviewStorageError::FixtureNotAuthorized);
    }
    let runtime = native::runtime_connection_identity()?;
    runtime.options(&config)?;
    let (backup, backup_password) = native::backup_material(false)?;
    verify_paired_bindings(&runtime, &backup)?;
    let runtime_password = native::runtime_password()?;
    let runtime_pool = read_only_role_pool(&runtime, &runtime_password).await?;
    let backup_pool = read_only_role_pool(&backup, &backup_password).await?;
    tokio::time::timeout(DEADLINE, async {
        verify_runtime_role(&runtime_pool).await?;
        verify_backup_role(&backup_pool).await?;
        for pool in [&runtime_pool, &backup_pool] {
            db::review_storage::verify_backend(pool)
                .await
                .map_err(|_| ReviewStorageError::Unavailable)?;
        }
        Ok(())
    })
    .await
    .map_err(|_| ReviewStorageError::Unavailable)??;
    let [runtime_denial, backup_denial] = native::provisioned_denials(&runtime, &backup)?;
    use sha2::{Digest, Sha256};
    let identity = serde_json::to_vec(&runtime).map_err(|_| ReviewStorageError::ServerBinding)?;
    Ok(serde_json::json!({
        "server_binding_sha256": format!("{:x}", Sha256::digest(identity)),
        "contract_version": "review_storage_provisioned_boundary_v1",
        "normal_keychain": true, "authenticated_runtime_and_backup": true,
        "provider_keychain_denied": true, "provider_connection_denied": true,
        "provider_auth_denial_sqlstates": {
            (RUNTIME_IDENTITY): runtime_denial, (BACKUP_IDENTITY): backup_denial,
        },
    }))
}

fn build_credential_probe(
    mode: DaemonMode,
    result: Result<(), ReviewStorageError>,
    probe_keychain_override: bool,
) -> CredentialProbe {
    CredentialProbe {
        contract_version: "review_storage_v1",
        fixture: mode == DaemonMode::Test,
        probe_keychain_override,
        signed_hardened_daemon_and_acl_verified: result.is_ok(),
        provider_keychain_denial_verified: result.is_ok(),
        provider_connection_denial_verified: result.is_ok(),
        backup_export_restore_verified: result.is_ok(),
        backup_export_format: "native_logical_v1",
        production_eligible: result.is_ok() && !probe_keychain_override,
        runtime_identity: RUNTIME_IDENTITY,
        migration_identity: MIGRATION_IDENTITY,
        backup_identity: BACKUP_IDENTITY,
        error_code: result.err().map(|error| error.to_string()),
    }
}

pub fn credential_probe(mode: DaemonMode) -> CredentialProbe {
    let probe_keychain_override =
        std::env::var_os("CHAINWORKS_REVIEW_STORAGE_PROBE_KEYCHAIN").is_some();
    let result = if mode == DaemonMode::Test {
        #[cfg(target_os = "macos")]
        {
            native::signed_identity().and_then(|()| Err(ReviewStorageError::FixtureNotAuthorized))
        }
        #[cfg(not(target_os = "macos"))]
        {
            Err(ReviewStorageError::NativeIdentity)
        }
    } else {
        native::synthetic_provider_denial(mode).and_then(|()| {
            // Explicit administrative proof, separate from ordinary runtime
            // initialization. A private override can never authorize admission.
            std::thread::spawn(move || {
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .map_err(|_| ReviewStorageError::Unavailable)?;
                runtime.block_on(async {
                    let session = open_backup_session(PgPoolOptions::new(), probe_keychain_override).await?;
                    db::review_storage::recovery::prove_authenticated_backup_export(&session)
                        .await
                        .map_err(|_| ReviewStorageError::Unavailable)
                })
            })
            .join()
            .map_err(|_| ReviewStorageError::Unavailable)?
        })
    };
    build_credential_probe(mode, result, probe_keychain_override)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    #[ignore = "requires the isolated PostgreSQL fixture in scripts/review-storage-backup-acl-check.py"]
    async fn backup_role_rejects_effective_column_grants() {
        let port = std::env::var("CHAINWORKS_TEST_BACKUP_ACL_PORT")
            .unwrap()
            .parse()
            .unwrap();
        let password = std::env::var("CHAINWORKS_TEST_BACKUP_ACL_PASSWORD").unwrap();
        let mut outcomes = Vec::new();
        for database in [
            "readonly",
            "column_insert",
            "column_update",
            "session_column_update",
            "progress_column_update",
            "completion_column_insert",
        ] {
            let options = fixture()
                .options()
                .port(port)
                .database(database)
                .username(BACKUP_IDENTITY)
                .password(&password);
            let pool = PgPoolOptions::new()
                .max_connections(1)
                .connect_with(options)
                .await
                .unwrap();
            let grants: (bool, bool, bool, bool, bool, bool) = sqlx::query_as(
                "SELECT HAS_COLUMN_PRIVILEGE('review_storage_outputs','body','INSERT'),
                        HAS_COLUMN_PRIVILEGE('review_storage_decisions','body','UPDATE'),
                        HAS_COLUMN_PRIVILEGE('session_events','details_json','UPDATE'),
                        HAS_COLUMN_PRIVILEGE('run_progress','applied_revision','UPDATE'),
                        HAS_COLUMN_PRIVILEGE('work_item_completions','receipt_id','INSERT'),
                        HAS_TABLE_PRIVILEGE('review_storage_outputs','INSERT') OR
                        HAS_TABLE_PRIVILEGE('review_storage_decisions','UPDATE') OR
                        HAS_TABLE_PRIVILEGE('session_events','UPDATE') OR
                        HAS_TABLE_PRIVILEGE('run_progress','UPDATE') OR
                        HAS_TABLE_PRIVILEGE('work_item_completions','INSERT')",
            )
            .fetch_one(&pool)
            .await
            .unwrap();
            assert_eq!(
                grants,
                (
                    database == "column_insert",
                    database == "column_update",
                    database == "session_column_update",
                    database == "progress_column_update",
                    database == "completion_column_insert",
                    false,
                )
            );
            outcomes.push(verify_backup_role(&pool).await);
            pool.close().await;
        }
        assert_eq!(
            outcomes,
            [
                Ok(()),
                Err(ReviewStorageError::CredentialUnavailable),
                Err(ReviewStorageError::CredentialUnavailable),
                Err(ReviewStorageError::CredentialUnavailable),
                Err(ReviewStorageError::CredentialUnavailable),
                Err(ReviewStorageError::CredentialUnavailable),
            ]
        );
    }

    #[test]
    fn provisioned_boundary_requires_paired_roles_endpoint_and_tls_root() {
        let binding = |role: &str| BoundConnectionIdentity {
            contract_version: "review_storage_v1".into(),
            host: "127.0.0.1".into(),
            port: 4193,
            database: "review_storage".into(),
            username: role.into(),
            execution_store_id: Some(uuid::Uuid::from_u128(115)), recovery_point:None,
            tls_root_certificate_pem: "owned test CA".into(),
        };
        let runtime = binding(RUNTIME_IDENTITY);
        assert!(verify_paired_bindings(&runtime, &binding(BACKUP_IDENTITY)).is_ok());
        let mut other = binding(BACKUP_IDENTITY);
        other.port += 1;
        assert!(verify_paired_bindings(&runtime, &other).is_err());
        other = binding(BACKUP_IDENTITY);
        other.tls_root_certificate_pem.push('2');
        assert!(verify_paired_bindings(&runtime, &other).is_err());
        assert!(verify_paired_bindings(&runtime, &binding(RUNTIME_IDENTITY)).is_err());
    }

    fn fixture() -> Configuration {
        serde_json::from_str(r#"{"contract_version":"review_storage_v1","fixture":true,"host":"127.0.0.1","port":32769,"database":"review_storage","username":"postgres","fixture_owner":"da59bfaa-1ad8-4b9e-9e21-ed34cae64a54"}"#).unwrap()
    }

    #[test]
    fn review_storage_fixture_cannot_enable_production_or_use_runtime_credentials() {
        let mut config = fixture();
        assert!(config.validate(DaemonMode::Test, true).is_ok());
        assert_eq!(
            config.validate(DaemonMode::Dev, true),
            Err(ReviewStorageError::FixtureNotAuthorized)
        );
        assert_eq!(
            config.validate(DaemonMode::PackagedApp, true),
            Err(ReviewStorageError::FixtureNotAuthorized)
        );
        assert_eq!(
            config.validate(DaemonMode::Test, false),
            Err(ReviewStorageError::FixtureNotAuthorized)
        );
        for value in [true, false] {
            let switch=serde_json::json!({"contract_version":"review_storage_v1","enabled":value,
                "fixture":true,"host":"127.0.0.1","port":32769,"database":"review_storage",
                "username":"postgres","fixture_owner":uuid::Uuid::new_v4()});
            assert!(serde_json::from_value::<Configuration>(switch).is_err());
        }
        config.username = RUNTIME_IDENTITY.into();
        assert_eq!(
            config.validate(DaemonMode::Test, true),
            Err(ReviewStorageError::FixtureNotAuthorized)
        );
    }

    #[test]
    fn review_storage_config_rejects_embedded_secrets_and_non_loopback_fixture() {
        let source = r#"{"contract_version":"review_storage_v1","fixture":true,"host":"127.0.0.1","port":32769,"database":"review_storage","username":"postgres","password":"synthetic-canary"}"#;
        assert!(serde_json::from_str::<Configuration>(source).is_err());
        let mut config = fixture();
        config.host = "database.example".into();
        assert_eq!(
            config.validate(DaemonMode::Test, true),
            Err(ReviewStorageError::Configuration)
        );
    }

    #[test]
    fn review_storage_runtime_cannot_use_migration_or_backup_identity() {
        for username in [MIGRATION_IDENTITY, BACKUP_IDENTITY, "postgres"] {
            let mut config = fixture();
            config.fixture = false;
        config.fixture_owner = None;
            config.username = username.into();
            assert_eq!(
                config.validate(DaemonMode::PackagedApp, false),
                Err(ReviewStorageError::NativeIdentity)
            );
        }
    }

    #[test]
    fn review_storage_failure_diagnostics_do_not_reveal_configuration_or_password() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("synthetic-canary-config");
        std::fs::write(
            &file,
            br#"{"password":"synthetic-canary","dsn":"postgres://synthetic-canary"}"#,
        )
        .unwrap();
        let error = read_configuration(&file).err().unwrap();
        let output = format!("{error} {error:?}");
        assert_eq!(error, ReviewStorageError::Configuration);
        assert!(!output.contains("synthetic-canary"));
        assert!(!output.contains("postgres://"));
    }

    #[cfg(target_os = "macos")]
    fn probe_keychain_env_lock() -> &'static std::sync::Mutex<()> {
        static LOCK: std::sync::OnceLock<std::sync::Mutex<()>> = std::sync::OnceLock::new();
        LOCK.get_or_init(|| std::sync::Mutex::new(()))
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn review_storage_unsigned_test_executable_does_not_manufacture_native_identity() {
        let _guard = probe_keychain_env_lock()
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        assert_eq!(
            native::identity_for_test(),
            Err(ReviewStorageError::NativeIdentity)
        );
        for mode in [DaemonMode::Test, DaemonMode::Dev, DaemonMode::PackagedApp] {
            let result = credential_probe(mode);
            assert!(!result.production_eligible);
            assert!(!result.probe_keychain_override);
            assert!(!result.signed_hardened_daemon_and_acl_verified);
            assert!(!result.provider_keychain_denial_verified);
            assert!(!result.provider_connection_denial_verified);
            assert_eq!(
                result.error_code.as_deref(),
                Some("review_storage_native_identity_unverified")
            );
        }
    }

    #[test]
    fn review_storage_probe_keychain_override_cannot_report_production_eligible() {
        for mode in [DaemonMode::Test, DaemonMode::Dev, DaemonMode::PackagedApp] {
            let probe = build_credential_probe(mode, Ok(()), true);
            assert!(probe.probe_keychain_override);
            assert!(probe.signed_hardened_daemon_and_acl_verified);
            assert!(probe.provider_keychain_denial_verified);
            assert!(probe.provider_connection_denial_verified);
            assert!(
                !probe.production_eligible,
                "CHAINWORKS_REVIEW_STORAGE_PROBE_KEYCHAIN must never yield production_eligible=true"
            );
        }

        #[cfg(target_os = "macos")]
        {
            struct RestoreEnv(Option<std::ffi::OsString>);
            impl Drop for RestoreEnv {
                fn drop(&mut self) {
                    if let Some(prev) = self.0.take() {
                        std::env::set_var("CHAINWORKS_REVIEW_STORAGE_PROBE_KEYCHAIN", prev);
                    } else {
                        std::env::remove_var("CHAINWORKS_REVIEW_STORAGE_PROBE_KEYCHAIN");
                    }
                }
            }
            let _guard = probe_keychain_env_lock()
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let _restore = RestoreEnv(std::env::var_os("CHAINWORKS_REVIEW_STORAGE_PROBE_KEYCHAIN"));
            std::env::set_var(
                "CHAINWORKS_REVIEW_STORAGE_PROBE_KEYCHAIN",
                "/tmp/synthetic-probe.keychain-db",
            );
            let probe = credential_probe(DaemonMode::PackagedApp);
            assert!(probe.probe_keychain_override);
            assert!(!probe.production_eligible);
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn review_storage_probe_keychain_path_validation_rejects_unsafe_paths() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        assert_eq!(
            native::validate_probe_keychain_for_test(Path::new("relative.keychain-db")),
            Err(ReviewStorageError::CredentialAcl)
        );
        let missing = tmp.path().join("missing.keychain-db");
        assert_eq!(
            native::validate_probe_keychain_for_test(&missing),
            Err(ReviewStorageError::CredentialAcl)
        );
        let real = tmp.path().join("probe.keychain-db");
        std::fs::write(&real, b"fixture").unwrap();
        std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(native::validate_probe_keychain_for_test(&real), Ok(()));
        std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o644)).unwrap();
        // 0644 is owner-writable only, still valid; 0660 is group-writable, rejected.
        std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o660)).unwrap();
        assert_eq!(
            native::validate_probe_keychain_for_test(&real),
            Err(ReviewStorageError::CredentialAcl)
        );
        std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o600)).unwrap();
        let link = tmp.path().join("link.keychain-db");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        assert_eq!(
            native::validate_probe_keychain_for_test(&link),
            Err(ReviewStorageError::CredentialAcl)
        );
    }

    fn protected_identity() -> BoundConnectionIdentity {
        BoundConnectionIdentity {
            contract_version: "review_storage_v1".into(),
            host: "127.0.0.1".into(),
            port: 32769,
            database: "review_storage".into(),
            username: RUNTIME_IDENTITY.into(),
            execution_store_id: Some(uuid::Uuid::from_u128(115)), recovery_point:None,
            tls_root_certificate_pem:
                "-----BEGIN CERTIFICATE-----\nfixture\n-----END CERTIFICATE-----".into(),
        }
    }

    #[test]
    fn review_storage_protected_binding_rejects_mutable_endpoint_redirection() {
        let binding = protected_identity();
        let mut config = fixture();
        config.fixture = false;
        config.fixture_owner = None;
        config.username = RUNTIME_IDENTITY.into();
        assert!(matches!(
            binding.options(&config).unwrap().get_ssl_mode(),
            PgSslMode::VerifyFull
        ));
        config.port += 1;
        assert!(matches!(
            binding.options(&config),
            Err(ReviewStorageError::ServerBinding)
        ));
        config.port = binding.port;
        config.host = "::1".into();
        assert!(matches!(
            binding.options(&config),
            Err(ReviewStorageError::ServerBinding)
        ));
        assert!(matches!(
            BoundConnectionIdentity::parse(b"old-plain-password-canary"),
            Err(ReviewStorageError::ServerBinding)
        ));
    }

    #[tokio::test]
    async fn review_storage_client_never_sends_password_to_plaintext_spoofed_server() {
        use sqlx::Connection;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut binding = protected_identity();
        binding.port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            let (mut socket, _) = tokio::time::timeout(DEADLINE, listener.accept())
                .await
                .unwrap()
                .unwrap();
            let mut initial = [0; 8];
            socket.read_exact(&mut initial).await.unwrap();
            socket.write_all(b"N").await.unwrap(); // attacker refuses TLS
            let mut observed = initial.to_vec();
            let mut rest = Vec::new();
            let _ = tokio::time::timeout(DEADLINE, socket.read_to_end(&mut rest)).await;
            observed.extend(rest);
            observed
        });
        let options = binding
            .provider_options()
            .unwrap()
            .password("synthetic-password-canary");
        assert!(
            tokio::time::timeout(DEADLINE, sqlx::PgConnection::connect_with(&options))
                .await
                .unwrap()
                .is_err()
        );
        let wire = server.await.unwrap();
        assert_eq!(wire, vec![0, 0, 0, 8, 4, 210, 22, 47]); // PostgreSQL SSLRequest only
        assert!(!wire
            .windows(25)
            .any(|bytes| bytes == b"synthetic-password-canary"));
    }

    #[tokio::test]
    async fn review_storage_fixture_is_not_postgres_authentication_denial_proof() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("fixture.json");
        std::fs::write(&path, r#"{"contract_version":"review_storage_v1","fixture":true,"host":"127.0.0.1","port":32769,"database":"review_storage","username":"postgres","fixture_owner":"da59bfaa-1ad8-4b9e-9e21-ed34cae64a54"}"#).unwrap();
        let result = provider_connection_probe(&path).await;
        assert_eq!(result["provider_connection_denied"], false);
        assert_eq!(
            result["error_code"],
            "review_storage_server_binding_unverified"
        );
    }

    #[tokio::test]
    async fn review_storage_unreachable_server_is_not_authentication_denial_proof() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("runtime.json");
        let socket = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = socket.local_addr().unwrap().port();
        drop(socket);
        let source = serde_json::json!({"contract_version":"review_storage_v1","host":"127.0.0.1","port":port,"execution_store_id":uuid::Uuid::new_v4(),"database":"review_storage","username":"review_storage_runtime","tls_root_certificate_pem":"-----BEGIN CERTIFICATE-----\nfixture\n-----END CERTIFICATE-----"});
        std::fs::write(&path, source.to_string()).unwrap();
        let result = provider_connection_probe(&path).await;
        assert_eq!(result["provider_connection_denied"], false);
        assert_eq!(result["error_code"], "review_storage_unavailable");
    }

    #[tokio::test]
    async fn review_storage_absent_configuration_does_not_touch_postgres_or_writer() {
        let error = tokio::time::timeout(
            Duration::from_secs(1),
            connect_profile(DaemonMode::PackagedApp, None, None),
        )
        .await
        .expect("missing profile must fail before network or writer acquisition")
        .err()
        .expect("missing profile cannot create a reader");
        assert_eq!(error.to_string(), "session_store_configuration_required");
    }
}

/// Narrow child interface for the native synthetic credential acceptance probe.
/// The result contains no password bytes even if an unexpected read succeeds.
pub fn provider_keychain_probe(path: &Path, service: &str) -> serde_json::Value {
    match native::provider_denied(path, service) {
        Ok(denied) => serde_json::json!({"provider_denied": denied}),
        Err(error) => {
            serde_json::json!({"provider_denied": false, "error_code": error.to_string()})
        }
    }
}

/// Exercise PostgreSQL authentication from the isolated provider child with no
/// password. A failed network connection or missing schema is not an auth denial.
pub async fn provider_connection_probe(path: &Path) -> serde_json::Value {
    use sqlx::Connection;
    let result = async {
        let bytes = std::fs::read(path).map_err(|_| ReviewStorageError::ServerBinding)?;
        let binding = BoundConnectionIdentity::parse(&bytes)?;
        if std::env::vars_os().any(|(name, _)| {
            name.to_string_lossy()
                .to_ascii_uppercase()
                .starts_with("PG")
        }) {
            return Err(ReviewStorageError::Configuration);
        }
        let options = binding.provider_options()?.password("");
        let denial = match tokio::time::timeout(DEADLINE, sqlx::PgConnection::connect_with(&options)).await {
            Ok(Ok(connection)) => {
                drop(connection);
                None
            }
            Ok(Err(sqlx::Error::Database(error))) => match error.code().as_deref() {
                Some("28P01") => Some(AuthenticationDenial::InvalidPassword),
                Some("28000") => Some(AuthenticationDenial::InvalidAuthorization),
                _ => None,
            },
            _ => return Err(ReviewStorageError::Unavailable),
        };
        Ok((binding.username, denial))
    }
    .await;
    match result {
        Ok((username, denial)) => serde_json::json!({
            "username": username, "provider_connection_denied": denial.is_some(),
            "authentication_sqlstate": denial,
        }),
        Err(error) => {
            serde_json::json!({"provider_connection_denied": false,"error_code": error.to_string()})
        }
    }
}
