//! Explicit administrative enrollment, separate from zero-uncertainty bootstrap.
//! No journal rows, historical grants, or uncertainty holds are changed here.
use crate::xcode_admin::{
    process_inventory, verify_legacy_process_inventory, LegacyLock, XcodeAdminCommand,
};
use acp::xcode_coordinator::{CoordinatorError, JournalAuthority};
use anyhow::{bail, ensure, Result};
use auth::Principal;
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, OpenOptions},
    io::Read,
    os::{
        fd::AsRawFd,
        unix::fs::{MetadataExt, OpenOptionsExt},
    },
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

const MAX_ROWS: i64 = 100_000;
const MAX_BYTES: u64 = 32 * 1024 * 1024;
const MAX_TRUST_FILES: usize = 4096;

pub async fn execute(
    command: &XcodeAdminCommand,
    principal: &Principal,
    pool: &sqlx::PgPool,
    trust_root: &Path,
) -> Result<serde_json::Value> {
    execute_at(
        command,
        principal,
        pool,
        trust_root,
        &AuthorityLocation::Production,
        StopProof::Native,
    )
    .await
}

enum AuthorityLocation {
    Production,
    #[cfg(test)]
    Fixture(PathBuf),
    #[cfg(test)]
    FixtureWithMaintenanceProbe {
        root: PathBuf,
        probe: fn(&Path),
    },
}
impl AuthorityLocation {
    fn inspect(
        &self,
        database: &Path,
        inventory: &str,
    ) -> Result<acp::xcode_coordinator::AuthorityRecoveryPlan, CoordinatorError> {
        match self {
            Self::Production => JournalAuthority::inspect_recovery(database, inventory),
            #[cfg(test)]
            Self::Fixture(root) | Self::FixtureWithMaintenanceProbe { root, .. } => {
                acp::xcode_coordinator::FixtureJournalAuthority::inspect_recovery(
                    root, database, inventory,
                )
            }
        }
    }
    fn enroll(
        &self,
        database: &Path,
        approved: &str,
        operator: &str,
        check: impl FnMut(&Path) -> Result<String, CoordinatorError>,
    ) -> Result<acp::xcode_coordinator::AuthorityRecoveryReceipt, CoordinatorError> {
        match self {
            Self::Production => {
                JournalAuthority::enroll_current_database(database, approved, operator, check)
            }
            #[cfg(test)]
            Self::Fixture(root) => {
                acp::xcode_coordinator::FixtureJournalAuthority::enroll_current_database(
                    root, database, approved, operator, check,
                )
            }
            #[cfg(test)]
            Self::FixtureWithMaintenanceProbe { root, probe } => {
                let mut check = check;
                acp::xcode_coordinator::FixtureJournalAuthority::enroll_current_database(
                    root,
                    database,
                    approved,
                    operator,
                    |path| {
                        probe(path);
                        check(path)
                    },
                )
            }
        }
    }
}
enum StopProof {
    Native,
    #[cfg(test)]
    Fixture(String),
}
impl StopProof {
    async fn read(self) -> Result<String> {
        match self {
            Self::Native => process_inventory().await,
            #[cfg(test)]
            Self::Fixture(value) => Ok(value),
        }
    }
}

fn authorize(principal: &Principal) -> Result<()> {
    ensure!(
        principal.class == domain::PrincipalClass::Operator
            && principal.run_scope.is_none()
            && principal
                .tool_capabilities
                .contains(&domain::CapabilityToolId::XcodeGlobalAdmin)
            && principal
                .tool_capabilities
                .contains(&domain::CapabilityToolId::XcodeProjectTrust),
        "xcode_authority_global_operator_required"
    );
    auth::require_xcode_operator(principal, domain::CapabilityToolId::XcodeProjectTrust, None)
        .map_err(anyhow::Error::msg)
}

async fn execute_at(
    command: &XcodeAdminCommand,
    principal: &Principal,
    pool: &sqlx::PgPool,
    trust_root: &Path,
    authority: &AuthorityLocation,
    stop: StopProof,
) -> Result<serde_json::Value> {
    authorize(principal)?;
    let approved = match command {
        XcodeAdminCommand::AuthorityInspect {} => None,
        XcodeAdminCommand::AuthorityEnroll {
            approved_plan_digest,
            confirm_stopped_writers: true,
            ..
        } => {
            ensure!(
                approved_plan_digest.len() == 64
                    && approved_plan_digest
                        .bytes()
                        .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c)),
                "xcode_authority_invalid_plan_digest"
            );
            Some(approved_plan_digest.as_str())
        }
        _ => bail!("xcode_authority_stopped_writers_required"),
    };
    let database = match authority {
        AuthorityLocation::Production => crate::xcode_admin::owner_marker(pool, false)?,
        #[cfg(test)]
        AuthorityLocation::Fixture(root) | AuthorityLocation::FixtureWithMaintenanceProbe { root, .. } =>
            root.parent().unwrap().join("xcode-journal-owner"),
    };
    let pinned_database = SecureNode::open_database(&database)?;
    let singleton = approved.map(|_| LegacyLock::acquire(&database)).transpose()?;
    let trust = TrustInventory::open(trust_root, approved.is_some())?;
    // The caller holds the execution lease. Read one stable snapshot for
    // inspection. Enrollment also excludes command writers until publication.
    let mut snapshot = pool.begin().await?;
    if approved.is_some() {
        sqlx::query("SET LOCAL lock_timeout='100ms'").execute(&mut *snapshot).await?;
        sqlx::query("SELECT forge.control_lock()").execute(&mut *snapshot).await?;
    } else {
        sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY")
            .execute(&mut *snapshot).await?;
    }
    pinned_database.check()?;
    let journal = journal_inventory(&mut snapshot).await?;
    let trust_files = trust.inventory()?;
    let inventory_digest = digest_json(&(&journal, &trust_files))?;
    let plan = authority.inspect(&database, &inventory_digest);
    if approved.is_none() {
        trust.check()?;
        pinned_database.check()?;
        snapshot.rollback().await?;
        let mut blockers = Vec::new();
        if !trust_files.available { blockers.push("project_trust_store_missing".to_owned()); }
        let plan = match plan {
            Ok(plan) => Some(plan),
            Err(error) => { blockers.push(error.to_string()); None }
        };
        return Ok(serde_json::json!({"plan": plan, "inventory": {"journal": journal, "trust": trust_files}, "blockers": blockers,
            "required_decision": "enroll-current-database-as-new-authority", "requires_stopped_writers": true,
            "fresh_project_trust_required": true}));
    }
    ensure!(trust_files.available, "xcode_authority_trust_lock_required");
    let plan = plan?;
    ensure!(
        Some(plan.plan_digest.as_str()) == approved,
        "xcode_authority_stale_plan"
    );
    let proved_at = Instant::now();
    let inventory = stop.read().await?;
    verify_legacy_process_inventory(&inventory, unsafe { libc::geteuid() }, std::process::id())?;
    // The execution lease and writer lock remain held. The synchronous
    // publication callback additionally checks every opened filesystem handle.
    let receipt = authority.enroll(&database, approved.unwrap(), &principal.id, |path| {
        let verify = || -> Result<String> {
            ensure!(
                proved_at.elapsed() < Duration::from_secs(2),
                "xcode_authority_stop_proof_expired"
            );
            ensure!(path == database, "xcode_authority_database_changed");
            pinned_database.check()?;
            singleton
                .as_ref()
                .ok_or_else(|| anyhow::anyhow!("xcode_authority_singleton_required"))?
                .check()?;
            let current_trust = trust.inventory()?;
            ensure!(
                current_trust == trust_files,
                "xcode_authority_trust_changed"
            );
            ensure!(
                proved_at.elapsed() < Duration::from_secs(2),
                "xcode_authority_stop_proof_expired"
            );
            Ok(inventory_digest.clone())
        };
        verify().map_err(|_| CoordinatorError::LegacyTransitionUnproven)
    })?;
    // The transaction was used only to exclude writers, and is always rolled back.
    snapshot.rollback().await?;
    Ok(
        serde_json::json!({"enrolled": true, "receipt": receipt, "journal_unchanged": true, "trust_unchanged": true, "fresh_project_trust_required": true}),
    )
}

fn digest_json(value: &impl Serialize) -> Result<String> {
    Ok(format!("{:x}", Sha256::digest(serde_json::to_vec(value)?)))
}

struct SecureNode {
    path: PathBuf,
    file: File,
    directory: bool,
}
impl SecureNode {
    fn open(path: &Path, directory: bool) -> Result<Self> {
        Self::open_mode(path, directory, false)
    }
    fn open_database(path: &Path) -> Result<Self> {
        Self::open_mode(path, false, true)
    }
    fn open_mode(path: &Path, directory: bool, for_lock: bool) -> Result<Self> {
        ensure!(
            path.is_absolute() && path.canonicalize()? == path,
            "xcode_authority_insecure_path"
        );
        let file = OpenOptions::new()
            .read(true)
            .write(for_lock)
            .custom_flags(
                libc::O_NOFOLLOW
                    | libc::O_NONBLOCK
                    | libc::O_CLOEXEC
                    | if directory { libc::O_DIRECTORY } else { 0 },
            )
            .open(path)?;
        let node = Self {
            path: path.into(),
            file,
            directory,
        };
        node.check()?;
        Ok(node)
    }
    fn check(&self) -> Result<()> {
        ensure!(
            self.path.canonicalize()? == self.path,
            "xcode_authority_path_changed"
        );
        let named = fs::symlink_metadata(&self.path)?;
        let opened = self.file.metadata()?;
        for node in [&named, &opened] {
            ensure!(
                node.uid() == unsafe { libc::geteuid() }
                    && node.mode() & 0o7777 == if self.directory { 0o700 } else { 0o600 }
                    && if self.directory {
                        node.is_dir()
                    } else {
                        node.is_file() && node.nlink() == 1
                    },
                "xcode_authority_insecure_node"
            );
        }
        ensure!(
            named.dev() == opened.dev() && named.ino() == opened.ino(),
            "xcode_authority_path_changed"
        );
        Ok(())
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
struct TrustFile {
    name: String,
    sha256: String,
    device: u64,
    inode: u64,
    length: u64,
}
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
struct TrustFiles {
    available: bool,
    root: String,
    directory_device: Option<u64>,
    directory_inode: Option<u64>,
    files: Vec<TrustFile>,
}
struct TrustInventory {
    root: PathBuf,
    directory: Option<SecureNode>,
    lock: Option<SecureNode>,
}
impl TrustInventory {
    fn open(root: &Path, exclusive: bool) -> Result<Self> {
        if let Err(error) = fs::symlink_metadata(root) {
            if error.kind() == std::io::ErrorKind::NotFound {
                ensure!(!exclusive, "xcode_authority_trust_lock_required");
                return Ok(Self {
                    root: root.into(),
                    directory: None,
                    lock: None,
                });
            }
            return Err(error.into());
        }
        let directory = SecureNode::open(root, true)?;
        let lock = SecureNode::open(&root.join("trust.lock"), false)?;
        ensure!(
            unsafe {
                libc::flock(
                    lock.file.as_raw_fd(),
                    (if exclusive {
                        libc::LOCK_EX
                    } else {
                        libc::LOCK_SH
                    }) | libc::LOCK_NB,
                )
            } == 0,
            "xcode_authority_trust_busy"
        );
        let store = Self {
            root: root.into(),
            directory: Some(directory),
            lock: Some(lock),
        };
        store.check()?;
        Ok(store)
    }
    fn check(&self) -> Result<()> {
        if let (Some(directory), Some(lock)) = (&self.directory, &self.lock) {
            directory.check()?;
            lock.check()?;
        } else {
            ensure!(
                matches!(fs::symlink_metadata(&self.root), Err(error) if error.kind() == std::io::ErrorKind::NotFound),
                "xcode_authority_trust_changed"
            );
        }
        Ok(())
    }
    fn inventory(&self) -> Result<TrustFiles> {
        self.check()?;
        if self.directory.is_none() {
            return Ok(TrustFiles {
                available: false,
                root: self.root.display().to_string(),
                directory_device: None,
                directory_inode: None,
                files: Vec::new(),
            });
        }
        let mut paths = Vec::new();
        for entry in fs::read_dir(&self.root)? {
            let entry = entry?;
            ensure!(
                paths.len() < MAX_TRUST_FILES,
                "xcode_authority_inventory_limit"
            );
            paths.push(entry.path());
        }
        paths.sort();
        let mut files = Vec::new();
        let mut total = 0;
        for path in &paths {
            let node = SecureNode::open(path, false)?;
            let before = node.file.metadata()?;
            ensure!(before.len() <= 65536, "xcode_authority_inventory_limit");
            total += before.len();
            ensure!(total <= MAX_BYTES, "xcode_authority_inventory_limit");
            let mut bytes = Vec::new();
            (&node.file).take(65537).read_to_end(&mut bytes)?;
            let after = node.file.metadata()?;
            ensure!(
                bytes.len() as u64 == before.len()
                    && before.len() == after.len()
                    && before.mtime() == after.mtime()
                    && before.mtime_nsec() == after.mtime_nsec(),
                "xcode_authority_trust_changed"
            );
            node.check()?;
            let name = path
                .file_name()
                .and_then(|name| name.to_str())
                .ok_or_else(|| anyhow::anyhow!("xcode_authority_insecure_path"))?;
            files.push(TrustFile {
                name: name.into(),
                sha256: format!("{:x}", Sha256::digest(&bytes)),
                device: before.dev(),
                inode: before.ino(),
                length: before.len(),
            });
        }
        let mut after: Vec<_> = fs::read_dir(&self.root)?
            .map(|entry| entry.map(|entry| entry.path()))
            .collect::<std::io::Result<_>>()?;
        after.sort();
        ensure!(paths == after, "xcode_authority_trust_changed");
        self.check()?;
        let directory = self.directory.as_ref().unwrap().file.metadata()?;
        Ok(TrustFiles {
            available: true,
            root: self.root.display().to_string(),
            directory_device: Some(directory.dev()),
            directory_inode: Some(directory.ino()),
            files,
        })
    }
}

#[derive(Serialize)]
struct TableInventory {
    table: &'static str,
    rows: i64,
    sha256: String,
}
#[derive(Serialize)]
struct JournalInventory {
    store_id: String,
    schema_version: i64,
    tables: Vec<TableInventory>,
}

async fn journal_inventory(connection: &mut sqlx::PgConnection) -> Result<JournalInventory> {
    let (store_id, schema_version, durable): (String, i64, bool) = sqlx::query_as(
        "SELECT current_setting('chainworks.store_id'), forge.revision(),
            current_setting('synchronous_commit')='on' AND NOT pg_is_in_recovery()",
    ).fetch_one(&mut *connection).await?;
    ensure!(durable && schema_version == db::session_store::connection::REVISION,
        "xcode_authority_schema_unavailable");
    let mut tables = Vec::new();
    for (table, order) in [
        ("xcode_effect_attempts", "sequence"),
        ("xcode_project_holds", "project_key"),
        ("side_effects", "id"),
    ] {
        // The views enforce store scope. Count the same canonical PostgreSQL
        // representation that is hashed, with a bound before materializing it.
        let (count, bytes): (i64, i64) = sqlx::query_as(sqlx::AssertSqlSafe(format!(
            "SELECT count(*), coalesce(sum(octet_length(to_jsonb(t)::text)),0) FROM forge.{table} t"
        ))).fetch_one(&mut *connection).await?;
        ensure!((0..=MAX_ROWS).contains(&count) && (0..=MAX_BYTES as i64).contains(&bytes),
            "xcode_authority_inventory_limit");
        let rows: Vec<String> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT to_jsonb(t)::text FROM forge.{table} t ORDER BY {order}"
        ))).fetch_all(&mut *connection).await?;
        ensure!(rows.len() as i64 == count, "xcode_authority_inventory_changed");
        let mut digest = Sha256::new();
        hash_field(&mut digest, table.as_bytes());
        for row in rows { hash_field(&mut digest, row.as_bytes()); }
        tables.push(TableInventory { table, rows: count, sha256: format!("{:x}", digest.finalize()) });
    }
    Ok(JournalInventory { store_id, schema_version, tables })
}
fn hash_field(digest: &mut Sha256, bytes: &[u8]) {
    digest.update((bytes.len() as u64).to_le_bytes());
    digest.update(bytes);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{symlink, PermissionsExt};
    struct Fixture {
        _dir: tempfile::TempDir,
        root: PathBuf,
        database: PathBuf,
        pool: sqlx::PgPool,
    }
    impl Fixture {
        async fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path().canonicalize().unwrap();
            let database = root.join("xcode-journal-owner");
            let pool = crate::pg_fixture::registered("").await.unwrap();
            std::fs::write(&database, uuid::Uuid::new_v4().to_string()).unwrap();
            fs::set_permissions(&database, fs::Permissions::from_mode(0o600)).unwrap();
            let authority = acp::xcode_coordinator::FixtureJournalAuthority::open(
                &root.join("authority"),
                &database,
            )
            .unwrap();
            drop(authority);
            Self {
                _dir: dir,
                root,
                database,
                pool,
            }
        }
        fn trust(&self) {
            fs::create_dir(self.root.join("trust")).unwrap();
            fs::set_permissions(self.root.join("trust"), fs::Permissions::from_mode(0o700))
                .unwrap();
            self.file("trust/trust.lock", b"");
            self.file(
                "trust/legacy-grant.json",
                br#"{"version":2,"revoked_at":"preserved"}"#,
            );
        }
        fn file(&self, name: &str, bytes: &[u8]) {
            fs::write(self.root.join(name), bytes).unwrap();
            fs::set_permissions(self.root.join(name), fs::Permissions::from_mode(0o600)).unwrap();
        }
        async fn run(&self, command: &XcodeAdminCommand) -> Result<serde_json::Value> {
            self.run_as(command, &operator(), stopped()).await
        }
        async fn run_as(
            &self,
            command: &XcodeAdminCommand,
            principal: &Principal,
            stop: String,
        ) -> Result<serde_json::Value> {
            execute_at(
                command,
                principal,
                &self.pool,
                &self.root.join("trust"),
                &AuthorityLocation::Fixture(self.root.join("authority")),
                StopProof::Fixture(stop),
            )
            .await
        }
        async fn plan(&self) -> String {
            self.run(&XcodeAdminCommand::AuthorityInspect {})
                .await
                .unwrap()["plan"]["plan_digest"]
                .as_str()
                .unwrap()
                .into()
        }
        async fn connection(&self) -> sqlx::pool::PoolConnection<sqlx::Postgres> {
            self.pool.acquire().await.unwrap()
        }
        async fn journal(&self) -> String {
            let mut conn = self.connection().await;
            let result = digest_json(&journal_inventory(&mut conn).await.unwrap()).unwrap();
            drop(conn);
            result
        }
        async fn unknown(&self) {
            let mut connection = self.connection().await;
            let id = uuid::Uuid::new_v4().to_string();
            let operation = uuid::Uuid::new_v4().to_string();
            let key = serde_json::json!({"version":1,"uid":unsafe {libc::geteuid()},"canonical_path":"/fixture/App.xcodeproj","device":"7","inode":"11"});
            let intent = serde_json::json!({"owner_lineage":"fixture", "project_key":key,"operation_key":operation,"origin":"lifecycle","effect_class":"mutate","binding_digest":null,"operation":"workspace_open"});
            sqlx::query("INSERT INTO xcode_effect_attempts(attempt_id,nonce,owner_lineage,project_key,operation_key,intent_json,state,revision,created_at,updated_at,dispatched_at,uncertainty_reason) VALUES ($1,$2,'fixture',$3,$4,$5,'unknown',2,'before','before','before','restart')").bind(&id).bind(&id).bind(key.to_string()).bind(operation).bind(intent.to_string()).execute(&mut *connection).await.unwrap();
            sqlx::query("INSERT INTO xcode_project_holds(project_key,attempt_id,uid,canonical_path,device,inode) VALUES ($1,$2,$3,'/fixture/App.xcodeproj','7','11')").bind(key.to_string()).bind(id).bind(unsafe {libc::geteuid()} as i64).execute(&mut *connection).await.unwrap();
            sqlx::query("INSERT INTO side_effects(id,run_id,stage_execution_id,effect_kind,target_key,idempotency_key,request_fingerprint,status,external_write_attempted,created_at,updated_at) VALUES ('unknown-effect','run','stage','build_archive','target','key','fingerprint','executing',1,'before','before')").execute(&mut *connection).await.unwrap();
            drop(connection);
        }
    }
    fn operator() -> Principal {
        let mut principal = Principal::new("operator", domain::PrincipalClass::Operator);
        principal.has_explicit_surface_policies = true;
        principal.tool_capabilities = [
            domain::CapabilityToolId::XcodeGlobalAdmin,
            domain::CapabilityToolId::XcodeProjectTrust,
        ]
        .into();
        principal
    }
    fn stopped() -> String {
        format!("{} {} /fixture/maintenance\n", std::process::id(), unsafe {
            libc::geteuid()
        })
    }
    fn enroll(digest: String) -> XcodeAdminCommand {
        XcodeAdminCommand::AuthorityEnroll {
            approved_plan_digest: digest,
            decision:
                crate::xcode_admin::AuthorityEnrollmentDecision::EnrollCurrentDatabaseAsNewAuthority,
            confirm_stopped_writers: true,
        }
    }

    fn source_fingerprint(root: &Path) -> Vec<(std::ffi::OsString, String, u64, u64, i64, i64)> {
        let mut entries: Vec<_> = fs::read_dir(root)
            .unwrap()
            .map(|entry| {
                let entry = entry.unwrap();
                let metadata = entry.metadata().unwrap();
                (
                    entry.file_name(),
                    if metadata.is_file() {
                        format!("{:x}", Sha256::digest(fs::read(entry.path()).unwrap()))
                    } else {
                        String::new()
                    },
                    metadata.ino(),
                    metadata.len(),
                    metadata.mtime(),
                    metadata.mtime_nsec(),
                )
            })
            .collect();
        entries.sort_by(|a, b| a.0.cmp(&b.0));
        entries
    }

    #[tokio::test]
    async fn stopped_inspection_preserves_every_source_file() {
        let f = Fixture::new().await;
        f.trust();
        f.unknown().await;
        let before = source_fingerprint(&f.root);
        let result = f
            .run(&XcodeAdminCommand::AuthorityInspect {})
            .await
            .unwrap();
        assert!(result["plan"]["plan_digest"].is_string());
        assert_eq!(
            source_fingerprint(&f.root),
            before,
            "inspection must not alter source bytes/metadata"
        );
    }

    #[tokio::test]
    async fn inspection_missing_trust_does_not_create_a_store() {
        let f = Fixture::new().await;
        let before = f.journal().await;
        let db_before = fs::read(&f.database).unwrap();
        let names_before: Vec<_> = fs::read_dir(&f.root)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        let result = f
            .run(&XcodeAdminCommand::AuthorityInspect {})
            .await
            .unwrap();
        assert_eq!(result["inventory"]["trust"]["files"], serde_json::json!([]));
        assert_eq!(
            result["blockers"],
            serde_json::json!(["project_trust_store_missing"])
        );
        assert!(!f.root.join("trust").exists());
        assert!(!f.root.join("xcode-journal-owner.lock").exists());
        assert_eq!(fs::read(&f.database).unwrap(), db_before);
        let names_after: Vec<_> = fs::read_dir(&f.root)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(names_after, names_before);
        assert!(f.run(&enroll(f.plan().await)).await.is_err());
        assert!(!f.root.join("trust").exists());
        assert_eq!(f.journal().await, before);
    }
    #[tokio::test]
    async fn enrollment_preserves_unknown_holds_all_journal_bytes_and_legacy_grants() {
        let f = Fixture::new().await;
        f.trust();
        f.unknown().await;
        let journal = f.journal().await;
        let grant = fs::read(f.root.join("trust/legacy-grant.json")).unwrap();
        let original = fs::read(f.root.join("authority/authority.json")).unwrap();
        let result = f.run(&enroll(f.plan().await)).await.unwrap();
        assert_eq!(result["enrolled"], true);
        let backup = result["receipt"]["backup_file"].as_str().unwrap();
        assert_eq!(
            fs::read(f.root.join("authority").join(backup)).unwrap(),
            original
        );
        assert_eq!(f.journal().await, journal);
        assert_eq!(
            fs::read(f.root.join("trust/legacy-grant.json")).unwrap(),
            grant
        );
        assert_ne!(
            fs::read(f.root.join("authority/authority.json")).unwrap(),
            original
        );
        assert!(
            acp::xcode_coordinator::FixtureJournalAuthority::open_existing(
                &f.root.join("authority"),
                &f.database
            )
            .unwrap()
            .check()
            .is_ok()
        );
    }
    #[tokio::test]
    async fn stale_journal_trust_and_database_replacement_reject_without_publication() {
        let f = Fixture::new().await;
        f.trust();
        let original = fs::read(f.root.join("authority/authority.json")).unwrap();
        let plan = f.plan().await;
        f.unknown().await;
        assert!(f.run(&enroll(plan)).await.is_err());
        let plan = f.plan().await;
        f.file("trust/legacy-grant.json", b"changed");
        assert!(f.run(&enroll(plan)).await.is_err());
        let plan = f.plan().await;
        let authority = f.root.join("authority/authority.json");
        let mut record: serde_json::Value = serde_json::from_slice(&original).unwrap();
        record["database"]["device"] = serde_json::json!(999);
        f.file(
            "authority/authority.json",
            &serde_json::to_vec(&record).unwrap(),
        );
        assert!(f.run(&enroll(plan)).await.is_err());
        fs::write(&authority, &original).unwrap();
        let plan = f.plan().await;
        f.file("replacement", &fs::read(&f.database).unwrap());
        fs::rename(f.root.join("replacement"), &f.database).unwrap();
        assert!(f.run(&enroll(plan)).await.is_err());
        assert_eq!(
            fs::read(f.root.join("authority/authority.json")).unwrap(),
            original
        );
    }
    #[tokio::test]
    async fn recovery_requires_both_global_capabilities_and_no_run_scope() {
        let f = Fixture::new().await;
        f.trust();
        let plan = f.plan().await;
        for capability in [
            domain::CapabilityToolId::XcodeGlobalAdmin,
            domain::CapabilityToolId::XcodeProjectTrust,
        ] {
            let mut principal = operator();
            principal.tool_capabilities.remove(&capability);
            assert!(f
                .run_as(&enroll(plan.clone()), &principal, stopped())
                .await
                .is_err());
            assert!(f
                .run_as(
                    &XcodeAdminCommand::AuthorityInspect {},
                    &principal,
                    stopped()
                )
                .await
                .is_err());
        }
        let mut principal = operator();
        principal.run_scope = Some(vec![]);
        assert!(f
            .run_as(&enroll(plan), &principal, stopped())
            .await
            .is_err());
    }
    #[tokio::test]
    async fn invalid_confirmation_digest_and_nonoperator_fail_before_creating_locks() {
        let f = Fixture::new().await;
        f.trust();
        let mut command = enroll(f.plan().await);
        if let XcodeAdminCommand::AuthorityEnroll {
            confirm_stopped_writers,
            ..
        } = &mut command
        {
            *confirm_stopped_writers = false;
        }
        assert!(f.run(&command).await.is_err());
        assert!(f.run(&enroll("a".repeat(63))).await.is_err());
        let mut principal = operator();
        principal.class = domain::PrincipalClass::Agent;
        assert!(f
            .run_as(
                &XcodeAdminCommand::AuthorityInspect {},
                &principal,
                stopped()
            )
            .await
            .is_err());
        assert!(!f.root.join("xcode-journal-owner.lock").exists());
    }
    #[tokio::test]
    async fn enrollment_refuses_live_writer_processes_and_lock_contention() {
        let f = Fixture::new().await;
        f.trust();
        let plan = f.plan().await;
        let process = format!(
            "{}99 {} /Applications/Chainworks Forge.app/Contents/MacOS/Chainworks Forge\n",
            stopped(),
            unsafe { libc::geteuid() }
        );
        assert!(f
            .run_as(&enroll(plan.clone()), &operator(), process)
            .await
            .is_err());
        let singleton = LegacyLock::acquire(&f.database).unwrap();
        assert!(f.run(&enroll(plan.clone())).await.is_err());
        drop(singleton);
        let trust = TrustInventory::open(&f.root.join("trust"), true).unwrap();
        assert!(f.run(&enroll(plan.clone())).await.is_err());
        drop(trust);
        let coordinator = acp::xcode_coordinator::FixtureJournalAuthority::open_existing(
            &f.root.join("authority"),
            &f.database,
        )
        .unwrap();
        assert!(f.run(&enroll(plan.clone())).await.is_err());
        drop(coordinator);
        let mut connection = f.connection().await;
        let mut tx = f.pool.begin().await.unwrap();
        sqlx::query("SELECT forge.control_lock()").execute(&mut *tx).await.unwrap();
        assert!(f.run(&enroll(plan)).await.is_err());
        tx.rollback().await.unwrap();
        drop(connection);
    }
    #[tokio::test]
    async fn insecure_trust_inventory_and_missing_marker_fail_closed() {
        let f = Fixture::new().await;
        f.trust();
        symlink(&f.database, f.root.join("trust/alias")).unwrap();
        assert!(f
            .run(&XcodeAdminCommand::AuthorityInspect {})
            .await
            .is_err());
        fs::remove_file(f.root.join("trust/alias")).unwrap();
        fs::remove_file(&f.database).unwrap();
        assert!(f.run(&XcodeAdminCommand::AuthorityInspect {}).await.is_err());
        assert!(!f.database.exists());
    }
}
