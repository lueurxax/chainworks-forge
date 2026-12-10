//! Review history storage is optional and initialized off the SQLite startup
//! path. Connection settings are non-secret; only the native database client
//! receives a runtime password, obtained after native signature and ACL checks.

use std::io::Read;
use std::path::Path;
use std::time::Duration;

use serde::Deserialize;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions, PgSslMode};
use sqlx::{ConnectOptions, PgPool, SqlitePool};

use crate::packaging::DaemonMode;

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
    enabled: bool,
    #[serde(default)]
    fixture: bool,
    host: String,
    port: u16,
    database: String,
    username: String,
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
                || self.enabled
                || self.username != "postgres"
            {
                return Err(ReviewStorageError::FixtureNotAuthorized);
            }
        } else if self.username != RUNTIME_IDENTITY || !mode.is_packaged() {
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
            enabled: true,
            fixture: false,
            host: self.host.clone(),
            port: self.port,
            database: self.database.clone(),
            username: self.username.clone(),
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

#[derive(Clone, Copy, PartialEq, Eq)]
enum BackendUse {
    Runtime,
    HistoryReader,
}

async fn open_backend(
    config: &Configuration,
    mode: DaemonMode,
    fixture_source: bool,
    purpose: BackendUse,
) -> Result<PgPool, ReviewStorageError> {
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
    if !config.fixture {
        let binding = tokio::task::spawn_blocking(native::runtime_connection_identity)
            .await
            .map_err(|_| ReviewStorageError::ServerBinding)??;
        options = binding.options(config)?;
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
    if purpose == BackendUse::HistoryReader {
        options = options.options([("default_transaction_read_only", "on")]);
    }
    let pool = PgPoolOptions::new()
        .max_connections(32)
        .min_connections(0)
        .acquire_timeout(DEADLINE)
        .connect_lazy_with(options);
    if config.fixture && purpose == BackendUse::Runtime {
        // Administrative schema creation exists only in this test-owned path.
        tokio::time::timeout(DEADLINE, db::review_storage::initialize_backend(&pool))
            .await
            .map_err(|_| ReviewStorageError::Unavailable)?
            .map_err(|_| ReviewStorageError::Unavailable)?;
    }
    tokio::time::timeout(DEADLINE, db::review_storage::verify_backend(&pool))
        .await
        .map_err(|_| ReviewStorageError::Unavailable)?
        .map_err(|_| ReviewStorageError::Unavailable)?;
    if !config.fixture {
        tokio::time::timeout(DEADLINE, verify_runtime_role(&pool))
            .await
            .map_err(|_| ReviewStorageError::Unavailable)??;
    }
    Ok(pool)
}

async fn verify_runtime_role(pool: &PgPool) -> Result<(), ReviewStorageError> {
    // Membership and inherited grants count too. The runtime cannot acquire a
    // migration/backup role, own schemas/relations, create objects, truncate,
    // or read other app data.
    let permitted: bool = sqlx::query_scalar(
        "SELECT current_user = 'review_storage_runtime' AND NOT (rolsuper OR rolcreaterole OR rolcreatedb OR rolreplication OR rolbypassrls)
         AND NOT EXISTS (SELECT 1 FROM pg_auth_members m WHERE m.member=r.oid)
         AND NOT has_database_privilege(current_user, current_database(), 'CREATE')
         AND NOT has_schema_privilege(current_user, 'public', 'CREATE')
         AND NOT EXISTS (SELECT 1 FROM pg_namespace n WHERE n.nspowner = r.oid)
         AND NOT EXISTS (SELECT 1 FROM pg_namespace n WHERE n.nspname NOT LIKE 'pg_%' AND n.nspname <> 'information_schema' AND has_schema_privilege(current_user,n.oid,'CREATE'))
         AND NOT EXISTS (SELECT 1 FROM pg_class c JOIN pg_namespace n ON n.oid=c.relnamespace
           WHERE n.nspname NOT LIKE 'pg_%' AND n.nspname <> 'information_schema'
           AND c.relowner = r.oid)
         AND NOT EXISTS (SELECT 1 FROM pg_class c JOIN pg_namespace n ON n.oid=c.relnamespace
           WHERE n.nspname='public'
           AND c.relname IN ('review_storage_candidates','review_storage_outputs','review_storage_decisions','review_storage_search_segments','review_storage_search_applied','review_storage_projection_events_v1','review_storage_projection_cursors_v1')
           AND c.relkind IN ('r','p')
           AND has_table_privilege(current_user,c.oid,'TRUNCATE,TRIGGER'))
         AND NOT EXISTS (SELECT 1 FROM pg_class c JOIN pg_namespace n ON n.oid=c.relnamespace
           WHERE n.nspname NOT LIKE 'pg_%' AND n.nspname <> 'information_schema'
           AND c.relkind IN ('r','p','v','m','f')
           AND NOT (n.nspname='public' AND c.relname IN ('review_storage_candidates','review_storage_outputs','review_storage_decisions','review_storage_search_segments','review_storage_search_applied','review_storage_projection_events_v1','review_storage_projection_cursors_v1'))
           AND (has_table_privilege(current_user,c.oid,'SELECT,INSERT,UPDATE,DELETE,TRUNCATE,REFERENCES,TRIGGER')
             OR has_any_column_privilege(current_user,c.oid,'SELECT,INSERT,UPDATE,REFERENCES')))
         FROM pg_roles r WHERE rolname=current_user"
    ).fetch_one(pool).await.map_err(|_| ReviewStorageError::CredentialUnavailable)?;
    if !permitted {
        return Err(ReviewStorageError::CredentialUnavailable);
    }
    Ok(())
}

async fn open_backup_session(probe_override: bool) -> Result<db::review_storage::backend::BackupSession, ReviewStorageError> {
    if std::env::vars_os().any(|(name, _)| name.to_string_lossy().to_ascii_uppercase().starts_with("PG")) {
        return Err(ReviewStorageError::Configuration);
    }
    let (binding, password) = tokio::task::spawn_blocking(move || native::backup_material(probe_override))
        .await.map_err(|_| ReviewStorageError::CredentialUnavailable)??;
    if binding.username != BACKUP_IDENTITY || password.0.is_empty() || password.0.len() > 4096 {
        return Err(ReviewStorageError::CredentialUnavailable);
    }
    let options = binding.provider_options()?.password(std::str::from_utf8(&password.0)
        .map_err(|_| ReviewStorageError::CredentialUnavailable)?);
    let pool = tokio::time::timeout(DEADLINE, PgPoolOptions::new().max_connections(2)
        .acquire_timeout(DEADLINE).connect_with(options)).await
        .map_err(|_| ReviewStorageError::Unavailable)?.map_err(|_| ReviewStorageError::Unavailable)?;
    let valid: bool = sqlx::query_scalar("SELECT current_user='review_storage_backup' AND NOT (rolsuper OR rolcreaterole OR rolcreatedb OR rolreplication OR rolbypassrls) AND NOT EXISTS(SELECT 1 FROM pg_auth_members WHERE member=r.oid) AND NOT has_schema_privilege(current_user,'public','CREATE') AND NOT has_database_privilege(current_user,current_database(),'CREATE') AND NOT EXISTS(SELECT 1 FROM pg_class c JOIN pg_namespace n ON n.oid=c.relnamespace WHERE n.nspname='public' AND c.relname IN ('review_storage_candidates','review_storage_outputs','review_storage_decisions') AND (NOT has_table_privilege(current_user,c.oid,'SELECT') OR has_table_privilege(current_user,c.oid,'INSERT,UPDATE,DELETE,TRUNCATE,TRIGGER'))) FROM pg_roles r WHERE rolname=current_user")
        .fetch_one(&pool).await.map_err(|_| ReviewStorageError::CredentialUnavailable)?;
    if !valid { return Err(ReviewStorageError::CredentialUnavailable); }
    db::review_storage::backend::BackupSession::native(pool)
        .map_err(|_| ReviewStorageError::CredentialUnavailable)
}

/// No connection, Keychain call, or PostgreSQL await occurs on the startup
/// caller. Independent API and SQLite runs can finish startup during an outage.
/// A bounded worker retries connection/verification without a DbWriter lease.
pub fn spawn_backend_initializer(
    pool: SqlitePool,
    mode: DaemonMode,
) -> tokio::task::JoinHandle<()> {
    spawn_backend_connection(pool, mode, BackendUse::Runtime)
}

/// Connect only to an existing store. No DDL, prefetch, projection, or backup
/// capability is needed to read immutable PostgreSQL bodies in quarantine.
pub fn spawn_history_reader(pool: SqlitePool, mode: DaemonMode) -> tokio::task::JoinHandle<()> {
    spawn_backend_connection(pool, mode, BackendUse::HistoryReader)
}

fn spawn_backend_connection(pool: SqlitePool, mode: DaemonMode, purpose: BackendUse) -> tokio::task::JoinHandle<()> {
    let fixture_path = std::env::var_os("CHAINWORKS_REVIEW_STORAGE_TEST_CONFIG");
    let normal_path = std::env::var_os("CHAINWORKS_REVIEW_STORAGE_CONFIG");
    tokio::spawn(async move {
        let (path, fixture_source) = match (fixture_path, normal_path) {
            (None, None) => return, // SQLite is the default.
            (Some(path), None) => (path, true),
            (None, Some(path)) => (path, false),
            (Some(_), Some(_)) => {
                log_failure(ReviewStorageError::Configuration);
                return;
            }
        };
        let config = match read_configuration(Path::new(&path)).and_then(|config| {
            config.validate(mode, fixture_source)?;
            Ok(config)
        }) {
            Ok(config) => config,
            Err(error) => {
                log_failure(error);
                return;
            }
        };
        if !config.enabled && !config.fixture {
            return;
        }
        loop {
            match open_backend(&config, mode, fixture_source, purpose).await {
                Ok(backend) => {
                    let installed = if purpose == BackendUse::HistoryReader {
                        db::review_storage::backend::install_history_reader(&pool, backend, !config.fixture).await
                    } else if config.fixture {
                        db::review_storage::install_backend(&pool, backend).await
                    } else {
                        db::review_storage::install_verified_backend(&pool, backend).await
                    };
                    if let Err(_) = installed {
                        log_failure(ReviewStorageError::Unavailable);
                        break;
                    }
                    if !config.fixture && purpose == BackendUse::Runtime {
                        // Register capability only: backup credentials are loaded
                        // lazily for explicit backup/archive administration.
                        if db::review_storage::backend::register_native_backup_loader(&pool, std::sync::Arc::new(|| {
                            Box::pin(async { open_backup_session(false).await.map_err(anyhow::Error::from) })
                        })).await.is_err() {
                            log_failure(ReviewStorageError::Unavailable);
                        }
                    }
                    tracing::info!(
                        fixture = config.fixture,
                        native_credentials_verified = !config.fixture,
                        "review-storage backend verified; admission remains separately controlled"
                    );
                    break;
                }
                Err(error) => {
                    log_failure(error);
                    if error != ReviewStorageError::Unavailable {
                        break;
                    }
                    tokio::time::sleep(Duration::from_secs(10)).await;
                }
            }
        }
    })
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
    pub(super) fn backup_material(_: bool) -> Result<(BoundConnectionIdentity, Password), ReviewStorageError> {
        Err(ReviewStorageError::NativeIdentity)
    }
    pub(super) fn synthetic_provider_denial(_: DaemonMode) -> Result<(), ReviewStorageError> {
        Err(ReviewStorageError::NativeIdentity)
    }
    pub(super) fn runtime_connection_identity(
    ) -> Result<BoundConnectionIdentity, ReviewStorageError> {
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
        fn SecItemAdd(attributes: Ref, result: *mut Ref) -> i32;
        fn SecKeychainItemCopyAccess(item: Ref, access: *mut Ref) -> i32;
        fn SecAccessCreate(descriptor: Ref, applications: Ref, access: *mut Ref) -> i32;
        fn SecAccessCopyACLList(access: Ref, acls: *mut Ref) -> i32;
        fn SecACLCopyAuthorizations(acl: Ref) -> Ref;
        fn SecACLSetContents(acl: Ref, applications: Ref, description: Ref, selector: u16) -> i32;
        fn SecTrustedApplicationCreateFromPath(path: *const i8, app: *mut Ref) -> i32;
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

    pub(super) fn signed_identity() -> Result<(), ReviewStorageError> {
        // These are product signing identities, not environment-controlled
        // allowlists. A linker/ad-hoc signature never satisfies this rule.
        let rule = text("anchor apple generic and certificate leaf[subject.OU] = \"R859U8DTY9\" and identifier \"chainworks-forge-daemon\"")?;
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
        for entry in std::slice::from_raw_parts(entries, count as usize) {
            let prototype = &entry.prototype;
            let auth = &prototype.authorization;
            if auth.count == 0 || auth.count > 64 || auth.tags.is_null() {
                return Err(ReviewStorageError::CredentialAcl);
            }
            let tags = std::slice::from_raw_parts(auth.tags, auth.count as usize);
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

    fn expected_daemon_access_for_descriptor(
        path: Option<&std::ffi::CStr>, descriptor: &str,
    ) -> Result<Owned, ReviewStorageError> {
        let path_ptr = path.map_or(null(), |value| value.as_ptr());
        unsafe {
            let mut application = null();
            if SecTrustedApplicationCreateFromPath(path_ptr, &mut application) != 0 {
                return Err(ReviewStorageError::CredentialAcl);
            }
            let application = Owned::checked(application, ReviewStorageError::CredentialAcl)?;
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
        if let Some(exe) = current_exe_cstr() {
            if let Ok(expected_exe) = expected_daemon_access_for_descriptor(Some(&exe), descriptor) {
                if access_matches_expected(&actual_owner, &actual_subjects, expected_exe.0)? {
                    return Ok(());
                }
            }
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

    fn runtime_item_in_keychain(
        account_name: &str,
        keychain: Option<Ref>,
    ) -> Result<Owned, ReviewStorageError> {
        signed_identity()?;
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
            if SecItemCopyMatching(query.0, &mut item) != 0 {
                return Err(ReviewStorageError::CredentialUnavailable);
            }
            let item = Owned::checked(item, ReviewStorageError::CredentialUnavailable)?;
            exclusive_daemon_acl_for(item.0, if account_name.starts_with(BACKUP_IDENTITY) { BACKUP_KEYCHAIN_DESCRIPTOR } else { KEYCHAIN_DESCRIPTOR })?;
            Ok(item)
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

    pub(super) fn backup_material(probe_override: bool) -> Result<(BoundConnectionIdentity, Password), ReviewStorageError> {
        signed_identity()?;
        let _interaction = no_interaction()?;
        let keychain = if probe_override {
            std::env::var_os("CHAINWORKS_REVIEW_STORAGE_PROBE_KEYCHAIN")
                .map(|path| open_probe_keychain(Path::new(&path))).transpose()?
        } else { None };
        let kc_ref = keychain.as_ref().map(|kc| kc.0);
        let connection = runtime_item_in_keychain(BACKUP_CONNECTION_IDENTITY, kc_ref)?;
        let bytes = item_password_for(connection.0, BACKUP_KEYCHAIN_DESCRIPTOR)?;
        let binding = BoundConnectionIdentity::parse(&bytes.0)?;
        if binding.username != BACKUP_IDENTITY { return Err(ReviewStorageError::ServerBinding); }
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
        command
            .env_clear()
            .envs(
                acp::storage_credentials::provider_environment(&[])
                    .map_err(|_| ReviewStorageError::CredentialAcl)?,
            )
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
        if !config.enabled || config.fixture {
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
            std::fs::copy(
                std::env::current_exe().map_err(|_| ReviewStorageError::NativeIdentity)?,
                &binary,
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
                .arg(&binary);
            run_child(resign)?;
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
            let binding_path = temporary.root.join("connection.json");
            let binding_json =
                serde_json::to_vec(&binding).map_err(|_| ReviewStorageError::ServerBinding)?;
            std::fs::write(&binding_path, binding_json)
                .map_err(|_| ReviewStorageError::ServerBinding)?;
            let mut connection_probe = std::process::Command::new(&binary);
            connection_probe
                .arg("--review-storage-provider-connection-probe")
                .arg(&binding_path);
            let output = run_child(connection_probe)?;
            let result: serde_json::Value =
                serde_json::from_slice(&output).map_err(|_| ReviewStorageError::CredentialAcl)?;
            if result
                .get("provider_connection_denied")
                .and_then(|value| value.as_bool())
                != Some(true)
            {
                return Err(ReviewStorageError::CredentialAcl);
            }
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
        fn review_storage_native_fixture_roundtrips_acl_without_production_attestation() {
            use std::os::unix::ffi::OsStrExt;
            let root = tempfile::tempdir().unwrap();
            let path = root.path().join("synthetic.keychain-db");
            let path = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
            let password = Password(uuid::Uuid::new_v4().to_string().into_bytes());
            let canary = Password(b"synthetic-native-fixture-canary".to_vec());
            let _interaction = no_interaction().unwrap();
            let access = expected_daemon_access().unwrap();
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
                exclusive_daemon_acl(item.0).unwrap();
                let client_read = item_password(item.0).unwrap();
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
                let backup_access =
                    expected_daemon_access_for_descriptor(None, BACKUP_KEYCHAIN_DESCRIPTOR)
                        .unwrap();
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
                let backup_read =
                    item_password_for(backup_item.0, BACKUP_KEYCHAIN_DESCRIPTOR).unwrap();
                assert_eq!(backup_read.0, canary.0);
            }
            // No production eligibility or signature claim is derived here.
            assert_eq!(identity_for_test(), Err(ReviewStorageError::NativeIdentity));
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
                let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()
                    .map_err(|_| ReviewStorageError::Unavailable)?;
                runtime.block_on(async {
                    let session = open_backup_session(probe_keychain_override).await?;
                    db::review_storage::recovery::prove_authenticated_backup_export(&session).await
                        .map_err(|_| ReviewStorageError::Unavailable)
                })
            }).join().map_err(|_| ReviewStorageError::Unavailable)?
        })
    };
    build_credential_probe(mode, result, probe_keychain_override)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> Configuration {
        serde_json::from_str(r#"{"contract_version":"review_storage_v1","enabled":false,"fixture":true,"host":"127.0.0.1","port":32769,"database":"review_storage","username":"postgres"}"#).unwrap()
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
        config.enabled = true;
        assert_eq!(
            config.validate(DaemonMode::Test, true),
            Err(ReviewStorageError::FixtureNotAuthorized)
        );
        config.enabled = false;
        config.username = RUNTIME_IDENTITY.into();
        assert_eq!(
            config.validate(DaemonMode::Test, true),
            Err(ReviewStorageError::FixtureNotAuthorized)
        );
    }

    #[test]
    fn review_storage_config_rejects_embedded_secrets_and_non_loopback_fixture() {
        let source = r#"{"contract_version":"review_storage_v1","enabled":false,"fixture":true,"host":"127.0.0.1","port":32769,"database":"review_storage","username":"postgres","password":"synthetic-canary"}"#;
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
            config.enabled = true;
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
            tls_root_certificate_pem:
                "-----BEGIN CERTIFICATE-----\nfixture\n-----END CERTIFICATE-----".into(),
        }
    }

    #[test]
    fn review_storage_protected_binding_rejects_mutable_endpoint_redirection() {
        let binding = protected_identity();
        let mut config = fixture();
        config.fixture = false;
        config.enabled = true;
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
        std::fs::write(&path, r#"{"contract_version":"review_storage_v1","enabled":false,"fixture":true,"host":"127.0.0.1","port":32769,"database":"review_storage","username":"postgres"}"#).unwrap();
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
        let source = serde_json::json!({"contract_version":"review_storage_v1","host":"127.0.0.1","port":port,"database":"review_storage","username":"review_storage_runtime","tls_root_certificate_pem":"-----BEGIN CERTIFICATE-----\nfixture\n-----END CERTIFICATE-----"});
        std::fs::write(&path, source.to_string()).unwrap();
        let result = provider_connection_probe(&path).await;
        assert_eq!(result["provider_connection_denied"], false);
        assert_eq!(result["error_code"], "review_storage_unavailable");
    }

    #[tokio::test]
    async fn review_storage_absent_configuration_does_not_touch_postgres_or_writer() {
        // The worker is spawned independently, including while SQLite has no
        // writer registered. No configured PostgreSQL backend is the default.
        let config = fixture();
        assert!(!config.enabled);
        let pool = SqlitePool::connect("sqlite::memory:").await.unwrap();
        let handle = spawn_backend_initializer(pool.clone(), DaemonMode::Dev);
        tokio::time::timeout(Duration::from_secs(1), handle)
            .await
            .unwrap()
            .unwrap();
        pool.close().await;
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
        match tokio::time::timeout(DEADLINE, sqlx::PgConnection::connect_with(&options)).await {
            Ok(Ok(connection)) => {
                drop(connection);
                Ok(false)
            }
            Ok(Err(sqlx::Error::Database(error))) => {
                Ok(matches!(error.code().as_deref(), Some("28P01" | "28000")))
            }
            _ => Err(ReviewStorageError::Unavailable),
        }
    }
    .await;
    match result {
        Ok(denied) => serde_json::json!({"provider_connection_denied": denied}),
        Err(error) => {
            serde_json::json!({"provider_connection_denied": false,"error_code": error.to_string()})
        }
    }
}
