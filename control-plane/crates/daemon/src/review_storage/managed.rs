//! Before touching PGDATA, distinguish an absent first installation from
//! lost authoritative state. Never create a directory over an unknown path.
use super::*;
use anyhow::{ensure, Context, Result};
use sha2::{Digest, Sha256};
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use uuid::Uuid;

#[cfg(test)]
mod tests;

fn private(path: &Path) -> Result<()> {
    let m = path.symlink_metadata()?;
    ensure!(
        m.is_dir()
            && m.uid() == unsafe { libc::geteuid() }
            && m.mode() & 0o077 == 0
            && path.canonicalize()? == path,
        "managed_storage_untrusted_directory"
    );
    Ok(())
}

fn check_path(path: &Path, bound: bool) -> Result<()> {
    match path.symlink_metadata() {
        Ok(_) if bound => private(path),
        Err(e) if !bound && e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        _ => anyhow::bail!("managed_storage_owner_mismatch_or_missing_restore_required"),
    }
}

fn mkdir(path: &Path) -> Result<()> {
    fs::DirBuilder::new().mode(0o700).create(path)?;
    private(path)
}

fn lock(support: &Path) -> Result<File> {
    let m = support.symlink_metadata()?;
    ensure!(
        m.is_dir()
            && m.uid() == unsafe { libc::geteuid() }
            && m.mode() & 0o022 == 0
            && support.canonicalize()? == support,
        "managed_support_untrusted"
    );
    let file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(support.join("postgresql.lock"))?;
    let m = file.metadata()?;
    ensure!(
        m.is_file()
            && m.nlink() == 1
            && m.mode() & 0o077 == 0
            && m.uid() == unsafe { libc::geteuid() },
        "managed_lock_invalid"
    );
    fs2::FileExt::try_lock_exclusive(&file).context("managed_service_already_running")?;
    Ok(file)
}

fn reserve(path: &Path, bytes: u64) -> Result<u64> {
    let free = fs2::available_space(path)?;
    ensure!(
        free.saturating_sub(bytes) >= 10 * 1024 * 1024 * 1024,
        "managed_storage_insufficient_space"
    );
    Ok(free)
}

fn put(path: &Path, data: &[u8]) -> Result<()> {
    let parent = path.parent().context("missing_parent")?;
    let tmp = parent.join(format!(".new-{}", Uuid::new_v4()));
    let mut file = OpenOptions::new()
        .mode(0o600)
        .create_new(true)
        .write(true)
        .open(&tmp)?;
    file.write_all(data)?;
    file.sync_all()?;
    fs::rename(tmp, path)?;
    File::open(parent)?.sync_all()?;
    Ok(())
}

// Snapshot only with the postmaster stopped. Never follow tablespace links,
// object aliases, sockets, or files outside this store.
fn visit(path: &Path, dst: Option<&Path>, sha: &mut Sha256) -> Result<u64> {
    let m = path.symlink_metadata()?;
    ensure!(
        m.uid() == unsafe { libc::geteuid() } && m.mode() & 0o022 == 0,
        "unowned_backup_entry"
    );
    if m.is_file() {
        ensure!(m.nlink() == 1, "linked_backup_entry");
        let mut file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(path)?;
        sha.update(b"file");
        sha.update(m.len().to_be_bytes());
        if let Some(dest) = dst {
            let mut out = OpenOptions::new()
                .mode(0o600)
                .create_new(true)
                .write(true)
                .open(dest)?;
            std::io::copy(&mut file, &mut out)?;
            out.sync_all()?;
        } else {
            ensure!(
                std::io::copy(&mut file, sha)? == m.len(),
                "unstable_backup_entry"
            );
        }
        return Ok(m.len());
    }
    ensure!(m.is_dir(), "unexpected_backup_entry");
    if let Some(dir) = dst {
        mkdir(dir)?;
    }
    let mut entries = fs::read_dir(path)?.collect::<std::io::Result<Vec<_>>>()?;
    entries.sort_by_key(|e| e.file_name());
    sha.update(b"directory");
    sha.update((entries.len() as u64).to_be_bytes());
    let mut total = 0u64;
    for entry in entries {
        let name = entry.file_name();
        sha.update((name.len() as u64).to_be_bytes());
        sha.update(name.as_encoded_bytes());
        total = total
            .checked_add(visit(
                &entry.path(),
                dst.map(|d| d.join(&name)).as_deref(),
                sha,
            )?)
            .context("invalid_storage_size")?;
    }
    if let Some(dir) = dst {
        File::open(dir)?.sync_all()?;
    }
    Ok(total)
}

fn tree_digest(path: &Path) -> Result<String> {
    let mut hash = Sha256::new();
    visit(path, None, &mut hash)?;
    Ok(format!("{:x}", hash.finalize()))
}

fn snapshot(path: &Path, dest: &Path) -> Result<()> {
    let mut hash = Sha256::new();
    let needed = visit(path, None, &mut hash)?;
    reserve(path, needed)?;
    visit(path, Some(dest), &mut Sha256::new())?;
    ensure!(
        format!("{:x}", hash.finalize()) == tree_digest(dest)?,
        "invalid_snapshot"
    );
    Ok(())
}

pub(super) const JOURNAL: &str = "review_storage_managed_instance_v1";
const PG_SOURCE: &str = "441dfae4280cae3e0425e5f876f80559fb0731c140f1aae22b3e5a54d0411bfd";
const SERVER_VERSION: &str = "18.7";

fn program(path: impl AsRef<std::ffi::OsStr>) -> Command {
    let mut cmd = Command::new(path);
    cmd.env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("LC_ALL", "C")
        .env("OPENSSL_CONF", "/dev/null")
        .current_dir("/")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    cmd
}

fn verify_bundle(app: &Path, identifier: &str) -> Result<()> {
    let requirement = format!(
        r#"-R=anchor apple generic and certificate leaf[subject.OU] = "R859U8DTY9" and identifier "{identifier}""#
    );
    ensure!(
        program("/usr/bin/codesign")
            .args(["--verify", "--strict", &requirement])
            .arg(app)
            .status()?
            .success(),
        "managed_package_signature_invalid"
    );
    Ok(())
}

struct Bundle {
    root: PathBuf,
    build: String,
    proof: bool,
}

impl Bundle {
    fn verify(support: &Path) -> Result<Self> {
        native::signed_identity()?;
        let exe = std::env::current_exe()?.canonicalize()?;
        let app = exe.ancestors().nth(3).context("packaged_daemon_required")?;
        ensure!(
            app.extension().is_some_and(|s| s == "app")
                && app.join("Contents/MacOS/chainworks-forge-daemon") == exe,
            "packaged_daemon_required"
        );
        let proof = verify_bundle(app, "xax.Chainworks-Forge").is_err();
        if proof {
            verify_bundle(app, "xax.Chainworks-Forge.InstallProof")?;
            let parent = app.parent().context("missing_proof_directory")?;
            private(parent)?;
            let home = parent.join("profile");
            private(&home)?;
            ensure!(
                support == home.join("Library/Application Support/Chainworks Forge")
                    && home.canonicalize()? == home,
                "invalid_isolated_installation"
            );
            native::select_installation_keychain(&parent.join("installation.keychain-db"))?;
        } else {
            // HOME is caller-controlled. Bind system installation to the account
            // home known to the OS before reading any existing service record.
            let user = unsafe { libc::getpwuid(libc::geteuid()) };
            ensure!(!user.is_null(), "managed_user_unknown");
            let home = unsafe { std::ffi::CStr::from_ptr((*user).pw_dir) }.to_str()?;
            ensure!(
                support == Path::new(home).join("Library/Application Support/Chainworks Forge"),
                "managed_home_mismatch"
            );
        }
        let root = app.join("Contents/Resources/ForgePostgreSQL");
        ensure!(
            root.canonicalize()? == root
                && fs::read_to_string(root.join("VERSION"))?.trim() == SERVER_VERSION
                && fs::read_to_string(root.join("SOURCE_SHA256"))?.trim() == PG_SOURCE,
            "managed_postgres_provenance"
        );
        for name in ["postgres", "initdb", "pg_controldata"] {
            let path = root.join("bin").join(name);
            ensure!(path.canonicalize()? == path, "managed_tool_mismatch");
            verify_bundle(&path, &format!("com.chainworks.forge.postgresql.{name}"))?;
        }
        let version = program(root.join("bin/postgres"))
            .arg("--version")
            .stdout(Stdio::piped())
            .output()?;
        ensure!(
            version.status.success()
                && String::from_utf8(version.stdout)?.trim()
                    == format!("postgres (PostgreSQL) {SERVER_VERSION}"),
            "managed_postgres_version"
        );
        let mut hash = Sha256::new();
        hash.update(
            build_identity()?["binary_sha256"]
                .as_str()
                .context("invalid_build")?,
        );
        hash.update(fs::read(root.join("bin/postgres"))?);
        hash.update(fs::read(app.join("Contents/Info.plist"))?);
        Ok(Self {
            root,
            build: format!("{:x}", hash.finalize()),
            proof,
        })
    }
}

#[derive(serde::Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Binding {
    owner: Uuid,
    system_id: u64,
    port: u16,
    version: String,
    build: String,
    root_certificate: String,
    config_sha: String,
    // Only while finishing an interrupted first install. Cleared in the
    // Keychain immediately after all four independently protected items exist.
    enrollment: Option<[String; 2]>,
    verified_snapshot: Option<Snapshot>,
}

#[derive(serde::Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Snapshot {
    id: Uuid,
    epoch: i64,
    server: String,
    execution: String,
}

impl Snapshot {
    // The protected binding identifies one complete, stopped and rehearsed
    // image. Neither a newer directory nor matching file sizes authorize it.
    fn verify(&self, support: &Path, owner: Uuid) -> Result<()> {
        let root = support.join(format!("snapshot-{}", self.id));
        let data = root.join("data");
        let execution = execution_root(&root, owner);
        private(&root)?;
        private(&data)?;
        private(&execution)?;
        ensure!(
            tree_digest(&data)? == self.server && tree_digest(&execution)? == self.execution,
            "managed_backup_unverified"
        );
        Ok(())
    }
}

impl Binding {
    fn identity(&self, user: &str) -> BoundConnectionIdentity {
        BoundConnectionIdentity {
            contract_version: "review_storage_v1".into(),
            host: "127.0.0.1".into(),
            port: self.port,
            database: "review_storage".into(),
            username: user.into(),
            tls_root_certificate_pem: self.root_certificate.clone(),
            execution_store_id: Some(self.owner),
            recovery_point: None,
        }
    }

    fn register(&mut self, before: &[u8]) -> Result<()> {
        let Some([rt, bk]) = self.enrollment.take() else {
            return Ok(());
        };
        for (name, data) in [
            (RUNTIME_IDENTITY, rt.into_bytes()),
            (BACKUP_IDENTITY, bk.into_bytes()),
            (
                CONNECTION_IDENTITY,
                serde_json::to_vec(&self.identity(RUNTIME_IDENTITY))?,
            ),
            (
                BACKUP_CONNECTION_IDENTITY,
                serde_json::to_vec(&self.identity(BACKUP_IDENTITY))?,
            ),
        ] {
            let bytes = Password(data);
            match native::managed_read(name)? {
                Some(current) => ensure!(current.0 == bytes.0, "conflicting_service_credential"),
                None => native::managed_add(name, &bytes.0)?,
            }
        }
        native::update_journal(before, &serde_json::to_vec(&self)?)?;
        Ok(())
    }

    fn options(&self, user: &str, password: &str) -> PgConnectOptions {
        PgConnectOptions::new_without_pgpass()
            .host("127.0.0.1")
            .port(self.port)
            .database("review_storage")
            .username(user)
            .password(password)
            .ssl_mode(PgSslMode::VerifyFull)
            .ssl_root_cert_from_pem(self.root_certificate.as_bytes().to_vec())
            .options([("chainworks.store_id", self.owner.to_string())])
            .disable_statement_logging()
    }
}

// Bootstrap never uses the operator's PATH, libpq environment or server.
// initdb receives its one-time random password on stdin. The signing key
// for the loopback TLS certificate is discarded before publishing PGDATA.
fn tls(dir: &Path) -> Result<String> {
    put(
        &dir.join("tls.conf"),
        br#"
[req]
distinguished_name=dn
prompt=no
[dn]
CN=Forge Local PostgreSQL
[ca_ext]
basicConstraints=critical,CA:TRUE
keyUsage=critical,keyCertSign,cRLSign
subjectKeyIdentifier=hash
[server]
basicConstraints=critical,CA:FALSE
keyUsage=critical,digitalSignature,keyEncipherment
extendedKeyUsage=serverAuth
subjectAltName=IP:127.0.0.1
"#,
    )?;
    for args in [
        "req -config tls.conf -x509 -extensions ca_ext -newkey rsa:3072 -nodes -days 3650 -keyout ca.key -out root.crt",
        "req -config tls.conf -new -newkey rsa:3072 -nodes -keyout server.key -out req.csr -subj /CN=127.0.0.1",
        "x509 -req -in req.csr -CA root.crt -CAkey ca.key -CAcreateserial -out server.crt -days 3650 -extfile tls.conf -extensions server"
    ] {
        ensure!(program("/usr/bin/openssl").current_dir(dir).args(args.split_whitespace()).status()?.success(),"managed_local_tls_failure");
    }
    fs::remove_file(dir.join("ca.key"))?;
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(dir.join("server.key"), fs::Permissions::from_mode(0o600))?;
    Ok(fs::read_to_string(dir.join("root.crt"))?)
}

fn random_secret() -> String {
    format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple())
}

fn config_digest(data: &Path) -> Result<String> {
    let mut sha = Sha256::new();
    for file in [
        "PG_VERSION",
        "postgresql.conf",
        "postgresql.auto.conf",
        "pg_hba.conf",
        "pg_ident.conf",
        "server.crt",
        "server.key",
        "root.crt",
    ] {
        let path = data.join(file);
        let m = path.symlink_metadata()?;
        ensure!(
            m.is_file()
                && m.nlink() == 1
                && m.uid() == unsafe { libc::geteuid() }
                && m.mode() & 0o022 == 0,
            "unowned_service_configuration"
        );
        let body = fs::read(path)?;
        sha.update((body.len() as u64).to_be_bytes());
        sha.update(body);
    }
    Ok(format!("{:x}", sha.finalize()))
}

fn system_id(bundle: &Bundle, data: &Path) -> Result<u64> {
    private(data)?;
    ensure!(
        fs::read_to_string(data.join("PG_VERSION"))?.trim() == "18",
        "unsupported_major_version_restore_required"
    );
    let path = data.join("global/pg_control");
    ensure!(
        path.canonicalize()? == path && path.is_file(),
        "managed_control_file_missing"
    );
    let r = program(bundle.root.join("bin/pg_controldata"))
        .arg(data)
        .stdout(Stdio::piped())
        .output()?;
    ensure!(r.status.success(), "managed_control_unreadable");
    let s = String::from_utf8(r.stdout)?;
    Ok(s.lines()
        .find_map(|l| l.strip_prefix("Database system identifier:"))
        .context("managed_system_identifier_missing")?
        .trim()
        .parse()?)
}

struct Server(Option<Child>);
impl Server {
    fn spawn(bundle: &Bundle, data: &Path, binding: &Binding) -> Result<Self> {
        ensure!(
            system_id(bundle, data)? == binding.system_id
                && config_digest(data)? == binding.config_sha,
            "managed_storage_binding_mismatch"
        );
        // No configured preload libraries, external tablespaces, sockets or
        // recovery commands. An unowned server is never stopped or signalled.
        for name in ["standby.signal", "recovery.signal", "backup_label"] {
            ensure!(!data.join(name).try_exists()?, "managed_recovery_required");
        }
        ensure!(
            fs::read_dir(data.join("pg_tblspc"))?.next().is_none(),
            "managed_tablespace_untrusted"
        );
        let socket = std::net::SocketAddrV4::new(std::net::Ipv4Addr::LOCALHOST, binding.port);
        if std::net::TcpListener::bind(socket).is_err() {
            // The previous daemon may have crashed. Accept only the process
            // that still owns this exact data directory after TLS, SCRAM and
            // owner checks. Never adopt its PID for signalling.
            let pid = fs::read_to_string(data.join("postmaster.pid"))
                .context("managed_address_in_use")?;
            ensure!(
                pid.lines().nth(1) == data.to_str()
                    && pid.lines().nth(3) == Some(binding.port.to_string().as_str()),
                "managed_address_in_use"
            );
            return Ok(Self(None));
        }
        let child = program(bundle.root.join("bin/postgres"))
            .arg("-D")
            .arg(data)
            .args([
                "-p",
                &binding.port.to_string(),
                "-h",
                "127.0.0.1",
                "-k",
                "",
                "-c",
                "ssl=on",
                "-c",
                "fsync=on",
                "-c",
                "full_page_writes=on",
                "-c",
                "synchronous_commit=on",
                "-c",
                "autovacuum=on",
                "-c",
                "log_min_error_statement=panic",
                "-c",
                "log_statement=none",
            ])
            .spawn()?;
        Ok(Self(Some(child)))
    }

    async fn ready(&mut self, options: PgConnectOptions) -> Result<PgPool> {
        let until = tokio::time::Instant::now() + Duration::from_secs(30);
        loop {
            if let Some(ref mut child) = self.0 {
                ensure!(child.try_wait()?.is_none(), "managed_server_exited");
            }
            if let Ok(pool) = PgPoolOptions::new()
                .max_connections(2)
                .acquire_timeout(DEADLINE)
                .connect_with(options.clone())
                .await
            {
                return Ok(pool);
            }
            ensure!(
                tokio::time::Instant::now() < until,
                "managed_server_unverified"
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        if let Some(child) = self.0.as_mut() {
            if let Ok(None) = child.try_wait() {
                // SIGINT requests PostgreSQL fast (transaction-safe) shutdown.
                unsafe {
                    libc::kill(child.id() as i32, libc::SIGINT);
                }
                let _ = child.wait();
            }
        }
    }
}

fn schema() -> String {
    let tables = db::review_storage::backend::REVIEW_STORAGE_TABLES
        .iter()
        .map(|s| format!("public.{s}"))
        .collect::<Vec<_>>()
        .join(",");
    let migration = [
        include_str!("../../../db/src/review_storage/postgres.sql"),
        include_str!("../../../db/src/review_storage/search/postgres.sql"),
        include_str!("../../../db/src/session_store/postgres.sql"),
        include_str!("../../../db/src/session_store/authority/schema.sql"),
        include_str!("../../../db/src/session_store/authority/scheduler.sql"),
        include_str!("../../../db/src/review_storage/recovery/archive.sql"),
        include_str!("../../../db/src/session_store/authority/drafts.sql"),
        include_str!("../../../db/src/session_store/authority/commit.sql"),
        include_str!("../../../db/src/review_storage/search/snapshot_store.sql"),
        &db::session_store::execution_schema_sql(),
    ]
    .join("\n");
    format!("
    BEGIN;
    REVOKE CREATE ON DATABASE review_storage FROM PUBLIC;
    REVOKE CREATE ON SCHEMA public FROM PUBLIC;
    GRANT USAGE,CREATE ON SCHEMA public TO review_storage_migration;
    GRANT USAGE ON SCHEMA public TO review_storage_runtime, review_storage_backup;
    CREATE SCHEMA forge AUTHORIZATION review_storage_migration;
    REVOKE ALL ON SCHEMA forge FROM PUBLIC;
    SET LOCAL ROLE review_storage_migration;
    SET LOCAL search_path TO public;
    {migration}
    REVOKE ALL ON TABLE {tables} FROM PUBLIC, review_storage_runtime, review_storage_backup;
    GRANT EXECUTE ON FUNCTION public.commit_execution(TEXT,TEXT,BIGINT,TEXT,JSONB) TO review_storage_runtime;
    GRANT SELECT,INSERT,UPDATE,DELETE ON TABLE {tables} TO review_storage_runtime;
    GRANT SELECT ON TABLE {tables} TO review_storage_backup;
    COMMIT;")
}

async fn prepare(bundle: &Bundle, support: &Path) -> Result<Binding> {
    // A foreign cluster, prior enrollment or missing live tree stops the
    // installation even when the remaining directory happens to be empty.
    for account in [
        RUNTIME_IDENTITY,
        CONNECTION_IDENTITY,
        BACKUP_IDENTITY,
        BACKUP_CONNECTION_IDENTITY,
        MIGRATION_IDENTITY,
    ] {
        ensure!(
            native::managed_read(account)?.is_none(),
            "existing_service_account"
        );
    }
    let owner = Uuid::new_v4();
    let stage = support.join(format!(".prepare-{owner}"));
    mkdir(&stage)?;
    let data = stage.join("data");
    let admin = random_secret();
    let mut init = program(bundle.root.join("bin/initdb"))
        .arg("-D")
        .arg(&data)
        .args([
            "-U",
            "postgres",
            "--encoding=UTF8",
            "--locale=C",
            "--data-checksums",
            "--auth-host=scram-sha-256",
            "--auth-local=scram-sha-256",
            "--pwfile=/dev/stdin",
        ])
        .stdin(Stdio::piped())
        .spawn()?;
    writeln!(init.stdin.take().context("missing_init_pipe")?, "{admin}")?;
    ensure!(init.wait()?.success(), "managed_initdb_failed");
    private(&data)?;
    let cert = tls(&data)?;
    put(&data.join("pg_hba.conf"),b"hostssl all postgres 127.0.0.1/32 scram-sha-256\nhostssl review_storage review_storage_runtime,review_storage_backup 127.0.0.1/32 scram-sha-256\n")?;
    let rt = random_secret();
    let bk = random_secret();
    let mut binding = Binding {
        owner,
        port: std::net::TcpListener::bind("127.0.0.1:0")?
            .local_addr()?
            .port(),
        system_id: system_id(bundle, &data)?,
        build: bundle.build.clone(),
        version: SERVER_VERSION.into(),
        root_certificate: cert,
        config_sha: config_digest(&data)?,
        enrollment: None,
        verified_snapshot: None,
    };
    let mut server = Server::spawn(bundle, &data, &binding)?;
    ensure!(server.0.is_some(), "managed_bootstrap_address_in_use");
    let options = binding.options("postgres", &admin);
    let initial = server.ready(options.clone().database("postgres")).await?;
    sqlx::query("CREATE DATABASE review_storage")
        .execute(&initial)
        .await
        .context("managed_create_database")?;
    initial.close().await;
    let provision = server.ready(options).await?;
    // Passwords are locally generated 64-digit hex. Disable statement logging
    // and never return server diagnostics from the credential-setting step.
    let roles = format!(
        "SET password_encryption='scram-sha-256';
        CREATE ROLE review_storage_migration LOGIN NOINHERIT PASSWORD NULL;
        CREATE ROLE review_storage_runtime LOGIN NOINHERIT PASSWORD '{rt}';
        CREATE ROLE review_storage_backup LOGIN NOINHERIT PASSWORD '{bk}';"
    );
    sqlx::raw_sql(sqlx::AssertSqlSafe(roles))
        .execute(&provision)
        .await
        .map_err(|_| anyhow::anyhow!("managed_role_creation_failed"))?;
    sqlx::raw_sql(sqlx::AssertSqlSafe(schema()))
        .execute(&provision)
        .await
        .context("managed_migration_failed")?;
    sqlx::query("ALTER ROLE postgres NOLOGIN PASSWORD NULL")
        .execute(&provision)
        .await?;
    provision.close().await;
    let pool = server.ready(binding.options(RUNTIME_IDENTITY, &rt)).await?;
    verify_runtime_role(&pool).await.context("managed_runtime_grants")?;
    let backup = server.ready(binding.options(BACKUP_IDENTITY, &bk)).await?;
    verify_backup_role(&backup).await.context("managed_backup_grants")?;
    backup.close().await;
    let mut storage = ExecutionStorage {
        owner,
        backend: pool,
        config: read_profile(&binding)?,
        lease: None,
        point: None,
    };
    let claim = storage
        .claim()
        .await?
        .context("managed_initial_owner_conflict")?;
    storage
        .administer(support, "provision", None)
        .await
        .context("managed_provision_failed")?;
    storage.backend.close().await;
    drop(claim);
    drop(server);
    ensure!(
        !data.join("postmaster.pid").try_exists()?,
        "managed_bootstrap_shutdown_failed"
    );
    put(&data.join("pg_hba.conf"),b"hostssl review_storage review_storage_runtime,review_storage_backup 127.0.0.1/32 scram-sha-256\n")?;
    binding.config_sha = config_digest(&data)?;
    binding.enrollment = Some([rt, bk]);
    put(
        &stage.join("profile.json"),
        &serde_json::to_vec(&profile(&binding))?,
    )?;
    native::managed_add(JOURNAL, &Password(serde_json::to_vec(&binding)?).0)?;
    Ok(binding)
}

fn profile(b: &Binding) -> serde_json::Value {
    serde_json::json!({"contract_version":"review_storage_v1","host":"127.0.0.1","port":b.port,
        "database":"review_storage","username":RUNTIME_IDENTITY})
}

fn read_profile(b: &Binding) -> Result<Configuration> {
    Ok(serde_json::from_value(profile(b))?)
}

fn status(
    support: &Path,
    state: &str,
    detail: &str,
    backup: Option<i64>,
    health: Option<serde_json::Value>,
) -> Result<()> {
    put(
        &support.join("postgresql-status.json"),
        &serde_json::to_vec(&serde_json::json!({
            "service":"postgresql","state":state,"detail":detail,
            "last_verified_backup":backup,"maintenance":health,
            "recovery":"Keep the original store. Verify its protected profile and restore only a verified backup."
        }))?,
    )
}

fn execution_root(root: &Path, id: Uuid) -> PathBuf {
    root.join("execution").join(id.to_string())
}

async fn validate_copy(bundle: &Bundle, b: &Binding, root: &Path) -> Result<()> {
    let mut server = Server::spawn(bundle, &root.join("data"), b)?;
    ensure!(server.0.is_some(), "managed_restore_address_conflict");
    let password = native::runtime_password()?;
    let pool = server
        .ready(b.options(RUNTIME_IDENTITY, std::str::from_utf8(&password.0)?))
        .await?;
    verify_runtime_role(&pool).await.context("managed_runtime_grants")?;
    let mut storage = ExecutionStorage {
        owner: b.owner,
        backend: pool,
        config: read_profile(b)?,
        point: None,
        lease: None,
    };
    let claim = storage
        .claim()
        .await?
        .context("managed_backup_owner_busy")?;
    let image = storage.inspect(root).await?;
    // The logical archive is a sibling of the accepted objects. An established
    // service must reopen the PostgreSQL-bound head and verify its entire image.
    // Only the very first snapshot predates the first continuous checkpoint.
    if b.verified_snapshot.is_some() {
        let point = db::review_storage::recovery::cold::continuous::receipt(&image).await?;
        ensure!(point.owner == b.owner, "managed_archive_owner_changed");
    }
    image.close().await;
    storage.backend.close().await;
    drop(claim);
    drop(server);
    ensure!(
        !root.join("data/postmaster.pid").try_exists()?,
        "managed_restore_unclean"
    );
    Ok(())
}

async fn save_snapshot(
    bundle: &Bundle,
    b: &Binding,
    support: &Path,
    data: &Path,
) -> Result<Snapshot> {
    let id = Uuid::new_v4();
    let copy = support.join(format!("snapshot-{id}"));
    mkdir(&copy)?;
    mkdir(&copy.join("execution"))?;
    let execution = execution_root(support, b.owner);
    ensure!(execution.canonicalize()? == execution, "managed_execution_path_untrusted");
    snapshot(&execution, &execution_root(&copy, b.owner))?;
    snapshot(data, &copy.join("data"))?;
    validate_copy(bundle, b, &copy)
        .await
        .context("managed_backup_restore_failed")?;
    File::open(copy.join("execution").join(b.owner.to_string()))?.sync_all()?;
    File::open(copy.join("execution"))?.sync_all()?;
    File::open(&copy)?.sync_all()?;
    File::open(support)?.sync_all()?;
    Ok(Snapshot {
        id,
        epoch: chrono::Utc::now().timestamp(),
        server: tree_digest(&copy.join("data"))?,
        execution: tree_digest(&execution_root(&copy, b.owner))?,
    })
}

async fn health(pool: &PgPool, support: &Path, data: &Path) -> Result<serde_json::Value> {
    let free = reserve(support, 0)?;
    let (version,durable,automatic,checkpoint,lsn,wal): (i32,bool,bool,i64,String,String)=
        sqlx::query_as("SELECT current_setting('server_version_num')::integer,
        current_setting('fsync')='on' AND current_setting('full_page_writes')='on' AND current_setting('synchronous_commit')='on',
        current_setting('autovacuum')='on',num_timed+num_requested,pg_current_wal_lsn()::text,
        current_setting('max_wal_size') FROM pg_catalog.pg_stat_checkpointer")
        .fetch_one(pool).await?;
    ensure!(
        version / 10000 == 18 && durable && automatic,
        "managed_storage_policy_mismatch"
    );
    let mut bytes = 0u64;
    for entry in fs::read_dir(data.join("pg_wal"))? {
        let entry = entry?;
        if entry.file_type()?.is_file() {
            bytes = bytes.saturating_add(entry.metadata()?.len());
        }
    }
    Ok(
        serde_json::json!({"version":version,"durable":durable,"autovacuum":automatic,"checkpoints":checkpoint,
        "wal_bytes":bytes,"wal_lsn":lsn,"max_wal_size":wal,"free_bytes":free}),
    )
}

pub struct Service {
    monitor: tokio::task::JoinHandle<()>,
    _server: Server,
    _lock: File,
}
impl Drop for Service {
    fn drop(&mut self) {
        self.monitor.abort();
    }
}

pub(super) async fn start(support: &Path) -> Result<(ExecutionStorage, Service)> {
    let bundle = Bundle::verify(support)?;
    let guard = lock(support)?;
    let mut backup_at = None;
    let proof=bundle.proof;
    let result = launch(bundle, support, &mut backup_at).await;
    match result {
        Ok((storage, server, monitor)) => Ok((
            storage,
            Service {
                monitor,
                _server: server,
                _lock: guard,
            },
        )),
        Err(error) => {
            // Only stable error codes, never connection settings or SQL details.
            let code = error
                .chain()
                .find_map(|e| {
                    let s = e.to_string();
                    (s.starts_with("managed_")
                        && s.bytes().all(|b| b.is_ascii_lowercase() || b == b'_'))
                    .then_some(s)
                })
                .unwrap_or_else(|| "managed_storage_unavailable".into());
            if proof {
                for cause in error.chain() {
                    if let Some(sqlx::Error::Database(e)) = cause.downcast_ref::<sqlx::Error>() {
                        if let Some(state)=e.code(){ eprintln!("Managed proof SQLSTATE {state}"); }
                    }
                    if let Some(cause)=cause.downcast_ref::<std::io::Error>(){
                        eprintln!("Managed proof IO {:?}",cause.kind());
                    }
                    if let Some(cause)=cause.downcast_ref::<ReviewStorageError>(){
                        eprintln!("Managed proof storage {cause}");
                    }
                }
            }
            let _ = status(support, "hold", &code, backup_at, None);
            Err(anyhow::anyhow!(code))
        }
    }
}

async fn launch(
    bundle: Bundle,
    support: &Path,
    backup_at: &mut Option<i64>,
) -> Result<(ExecutionStorage, Server, tokio::task::JoinHandle<()>)> {
    ensure!(
        !std::env::vars_os()
            .any(|(k, _)| k.to_string_lossy().to_ascii_uppercase().starts_with("PG")),
        "managed_untrusted_configuration"
    );
    if bundle.proof && support.join("insufficient-space").is_file() {
        reserve(support,u64::MAX)?;
    }
    let live = support.join("ManagedPostgreSQL");
    let current = native::managed_read(JOURNAL)?;
    let mut b: Binding = if let Some(current) = &current {
        serde_json::from_slice(&current.0).context("managed_protected_binding_invalid")?
    } else {
        check_path(&live, false)?;
        reserve(support, 256 * 1024 * 1024)?;
        prepare(&bundle, support).await?
    };
    if let Some(snapshot) = &b.verified_snapshot {
        snapshot.verify(support, b.owner).context("managed_backup_unverified")?;
        *backup_at = Some(snapshot.epoch);
    }
    ensure!(
        b.version.starts_with("18.") && !b.owner.is_nil(),
        "managed_incompatible_version"
    );
    if b.enrollment.is_some() {
        let stage = support.join(format!(".prepare-{}", b.owner));
        if bundle.proof && support.join("interrupt-preparation").is_file() {
            anyhow::bail!("managed_preparation_interrupted");
        }
        if stage.try_exists()? {
            check_path(&live, false)?;
            private(&stage)?;
            ensure!(
                system_id(&bundle, &stage.join("data"))? == b.system_id,
                "managed_stage_untrusted"
            );
            fs::rename(&stage, &live)?;
            File::open(support)?.sync_all()?;
        }
        check_path(&live, true)?;
        let before = Password(serde_json::to_vec(&b)?);
        b.register(&before.0)?;
    }
    check_path(&live, true)?;
    let data = live.join("data");
    ensure!(
        system_id(&bundle, &data)? == b.system_id && config_digest(&data)? == b.config_sha,
        "managed_storage_binding_mismatch"
    );
    let profile = live.join("profile.json");
    let config = read_configuration(&profile).context("managed_profile_invalid")?;
    config
        .validate(DaemonMode::PackagedApp, false)
        .context("managed_profile_invalid")?;
    let identity = native::runtime_connection_identity()?;
    identity
        .options(&config)
        .context("managed_profile_binding_mismatch")?;
    let (backup, pw) = native::backup_material(false)?;
    verify_paired_bindings(&identity, &backup)?;
    ensure!(
        identity.execution_store_id == Some(b.owner)
            && identity.port == b.port
            && identity.tls_root_certificate_pem == b.root_certificate,
        "managed_storage_owner_changed"
    );
    reserve(support, 0)?;
    let upgrade = b.build != bundle.build || b.version != SERVER_VERSION;
    let due = upgrade || backup_at.is_none_or(|t| chrono::Utc::now().timestamp() - t >= 86400);
    if due {
        ensure!(
            !data.join("postmaster.pid").try_exists()?,
            "managed_backup_requires_clean_stop"
        );
        let before = serde_json::to_vec(&b)?;
        let snapshot = save_snapshot(&bundle, &b, support, &data).await?;
        if upgrade && bundle.proof && support.join("interrupt-upgrade").is_file() {
            anyhow::bail!("managed_upgrade_interrupted");
        }
        *backup_at = Some(snapshot.epoch);
        b.verified_snapshot = Some(snapshot);
        b.build = bundle.build.clone();
        b.version = SERVER_VERSION.into();
        native::update_journal(&before, &serde_json::to_vec(&b)?)?;
    }
    let mut server = Server::spawn(&bundle, &data, &b)?;
    let check = server
        .ready(
            backup
                .provider_options()?
                .password(std::str::from_utf8(&pw.0)?),
        )
        .await?;
    verify_backup_role(&check).await?;
    let storage = connect_profile(DaemonMode::PackagedApp, None, Some(profile.into())).await?;
    ensure!(storage.owner == b.owner, "managed_runtime_owner_changed");
    let state = health(&storage.backend, support, &data).await.context("managed_service_health")?;
    status(support, "ready", "verified", *backup_at, Some(state))?;
    // claim() retires the preflight pool. Keep one independent, read-only
    // health session so lifecycle sampling survives the lease hand-off.
    let pool = check;
    let last = *backup_at;
    let root = support.to_path_buf();
    let monitor = tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(60)).await;
            if pool.is_closed() {
                break;
            }
            let _ = match health(&pool, &root, &data).await {
                Ok(state) => status(&root, "ready", "verified", last, Some(state)),
                Err(_) => status(&root, "hold", "managed_service_unavailable", last, None),
            };
        }
    });
    Ok((storage, server, monitor))
}
