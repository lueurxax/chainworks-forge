use anyhow::{ensure, Context, Result};
use domain::ids::AgentExecutionId;
use ring::digest::{self, SHA256};
use std::{
    fs::{self, DirBuilder, File, OpenOptions},
    io::{Read, Write},
    os::unix::fs::{DirBuilderExt, FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
};

pub struct SourceRuntime {
    pub(super) cleanup: Arc<super::cleanup::DrainPlan>,
    supervisor: Arc<super::cleanup::Supervisor>,
    controller: super::SourceProcessIdentity,
    state: PathBuf,
    control: PathBuf,
    seal: PathBuf,
    pub(super) label: AgentExecutionId,
    pub(super) key: [u8; 32],
    claimed: AtomicBool,
    pub(super) revoked: AtomicBool,
}

/// One-process plan. It owns no filesystem objects until the daemon has
/// durably recorded cleanup custody. The key authenticates cleanup markers only.
pub struct SourceRuntimePlan {
    scope_id: String,
    controller: super::SourceProcessIdentity,
    label: AgentExecutionId,
    custody_key: [u8; 32],
}

const CREATION_WORKERS: u32 = 4;
static CREATION_BUDGET: tokio::sync::Semaphore =
    tokio::sync::Semaphore::const_new(CREATION_WORKERS as usize);

async fn creation_worker<T: Send + 'static>(
    f: impl FnOnce() -> Result<T> + Send + 'static,
) -> Result<T> {
    let permit = CREATION_BUDGET.acquire().await?;
    let (result, receive) = tokio::sync::oneshot::channel();
    tokio::task::spawn_blocking(move || {
        let _owned_permit = permit;
        // A cancelled receiver drops the unsent runtime here, scheduling its
        // physical cleanup before a graceful shutdown can acquire the budget.
        drop(result.send(f()));
    })
    .await?;
    receive.await?
}

impl SourceRuntimePlan {
    /// Called after daemon dispatch admission closes. Includes operations whose
    /// requesting async task was cancelled while the physical worker was live.
    pub async fn drain_creation_workers() -> Result<()> {
        drop(CREATION_BUDGET.acquire_many(CREATION_WORKERS).await?);
        Ok(())
    }
    pub async fn plan(scope_id: String) -> Result<Self> {
        creation_worker(move || Self::generate(&scope_id)).await
    }
    fn generate(scope_id: &str) -> Result<Self> {
        ensure!(
            !scope_id.is_empty()
                && scope_id.len() <= 128
                && scope_id
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_')),
            "invalid_source_scope_id"
        );
        let controller = super::native::identity(std::process::id())?;
        let mut custody_key = [0; 32];
        File::open("/dev/urandom")?.read_exact(&mut custody_key)?;
        Ok(Self {
            scope_id: scope_id.into(),
            controller,
            label: AgentExecutionId::new(),
            custody_key,
        })
    }
    pub fn root(&self) -> PathBuf {
        super::restart::root_path(
            &self.scope_id,
            self.label,
            self.controller.pid,
            self.controller.uid,
            self.controller.start_seconds,
            self.controller.start_micros,
        )
    }
    pub fn scope_id(&self) -> &str {
        &self.scope_id
    }
    pub fn lifetime_label(&self) -> AgentExecutionId {
        self.label
    }
    pub fn controller(&self) -> &super::SourceProcessIdentity {
        &self.controller
    }
    pub fn custody_key(&self) -> &[u8; 32] {
        &self.custody_key
    }
    pub async fn create(self) -> Result<Arc<SourceRuntime>> {
        creation_worker(move || SourceRuntime::create_plan(self, true)).await
    }
}

impl SourceRuntime {
    pub fn create(scope_id: &str) -> Result<Arc<Self>> {
        Self::create_plan(SourceRuntimePlan::generate(scope_id)?, false)
    }
    fn create_plan(plan: SourceRuntimePlan, durable: bool) -> Result<Arc<Self>> {
        let root = plan.root();
        let SourceRuntimePlan {
            scope_id,
            controller,
            label,
            custody_key,
        } = plan;
        let supervisor = super::cleanup::Supervisor::get()?;
        DirBuilder::new().mode(0o700).create(&root)?;
        let mut key = [0; 32];
        let created = (|| -> Result<Self> {
            File::open("/dev/urandom")?.read_exact(&mut key)?;
            let state = root.join("state");
            let control = root.join("control");
            let seal = root.join("seal");
            let mut directories = Vec::new();
            for dir in [&root, &state, &control, &seal] {
                if dir != &root {
                    DirBuilder::new().mode(0o700).create(dir)?;
                }
                let m = fs::symlink_metadata(dir)?;
                directories.push((dir.clone(), m.dev(), m.ino()));
            }
            let cleanup = Arc::new(super::cleanup::DrainPlan {
                scope_id: scope_id.to_owned(),
                root: root.clone(),
                directories,
                label,
                custody_key: durable.then_some(custody_key),
                launched: AtomicBool::new(false),
                empty: AtomicBool::new(false),
            });
            Ok(Self {
                supervisor,
                cleanup,
                controller,
                state,
                control,
                seal,
                key,
                label,
                claimed: AtomicBool::new(false),
                revoked: AtomicBool::new(false),
            })
        })();
        let runtime = match created {
            Ok(runtime) => Arc::new(runtime),
            Err(error) => {
                // A durable intent retains partial construction; a path alone
                // is insufficient proof of custody for recursive removal.
                if !durable {
                    let _ = fs::remove_dir_all(&root);
                }
                return Err(error);
            }
        };
        super::restart::write_marker(&runtime.cleanup_manifest(), durable.then_some(&custody_key))?;
        Ok(runtime)
    }
    pub(super) fn verify_layout(&self) -> Result<()> {
        self.cleanup.verify(false)
    }
    pub fn cleanup_manifest(&self) -> super::SourceCleanupManifest {
        super::SourceCleanupManifest {
            version: 1,
            scope_id: self.scope_id().into(),
            lifetime_label: self.label,
            runtime_root: self.root().into(),
            controller: self.controller.clone(),
            directories: self
                .cleanup
                .directories
                .iter()
                .map(|(path, device, inode)| super::SourceDirectoryIdentity {
                    path: path.clone(),
                    device: *device,
                    inode: *inode,
                })
                .collect(),
        }
    }
    pub fn scope_id(&self) -> &str {
        &self.cleanup.scope_id
    }
    pub fn root(&self) -> &Path {
        &self.cleanup.root
    }
    pub fn state_dir(&self) -> &Path {
        &self.state
    }
    pub fn control_dir(&self) -> &Path {
        &self.control
    }
    pub fn seal_dir(&self) -> &Path {
        &self.seal
    }
    pub fn socket_path(&self) -> PathBuf {
        self.control.join("broker.sock")
    }
    pub fn config_path(&self) -> PathBuf {
        self.control.join("broker.json")
    }
    pub fn revoke(&self) {
        self.revoked.store(true, Ordering::Release);
    }
    pub(super) fn drain(&self) {
        self.revoke();
        if self.cleanup.launched.load(Ordering::Acquire) {
            self.supervisor.schedule(&self.cleanup, false);
        }
    }
    pub(super) fn claim_once(&self) -> Result<()> {
        ensure!(
            !self.claimed.swap(true, Ordering::AcqRel) && !self.revoked.load(Ordering::Acquire),
            "source_runtime_already_used"
        );
        Ok(())
    }
}
impl Drop for SourceRuntime {
    fn drop(&mut self) {
        self.supervisor.schedule(&self.cleanup, true);
    }
}

/// Attaches the server's own private endpoint and config. No client-supplied path grants.
pub struct SourceBrokerAttachment {
    pub(super) runtime: Arc<SourceRuntime>,
    pub(super) bridge: Arc<SourceBridgeInstallation>,
}
/// A reviewed stdio bridge can be installed once at daemon startup. Individual
/// launches still bind its exact image into a separate sealed runtime.
pub struct SourceBridgeInstallation {
    file: SealedFile,
}
impl SourceBridgeInstallation {
    pub fn from_path(path: &Path) -> Result<Arc<Self>> {
        let file = SealedFile::open(path.into(), 1024 * 1024 * 1024)?;
        super::closure::check_native(&file)?;
        Ok(Arc::new(Self { file }))
    }
    pub(super) fn seal_into(&self, runtime: &SourceRuntime) -> Result<SealedFile> {
        self.file.copy_verified(runtime.seal_dir().join("bridge"))
    }
}
impl SourceBrokerAttachment {
    pub fn new(runtime: &Arc<SourceRuntime>, bridge: &Path) -> Result<Self> {
        Self::from_installation(runtime, SourceBridgeInstallation::from_path(bridge)?)
    }
    pub fn from_installation(
        runtime: &Arc<SourceRuntime>,
        bridge: Arc<SourceBridgeInstallation>,
    ) -> Result<Self> {
        runtime.verify_layout()?;
        let socket = fs::symlink_metadata(runtime.socket_path())?;
        ensure!(
            socket.file_type().is_socket() && socket.uid() == unsafe { libc::geteuid() },
            "source_broker_socket_invalid"
        );
        checked_file(&runtime.config_path(), 128 * 1024)?;
        Ok(Self {
            runtime: runtime.clone(),
            bridge,
        })
    }
}

/// Open only an unaliased bounded regular file. Record identity from the opened descriptor.
pub(super) fn checked_file(path: &Path, max: u64) -> Result<File> {
    ensure!(path.canonicalize()? == path, "source_file_alias");
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let m = file.metadata()?;
    ensure!(
        m.is_file() && m.nlink() == 1 && m.len() > 0 && m.len() <= max,
        "source_file_not_single_bounded_regular"
    );
    Ok(file)
}

#[derive(Clone, Debug)]
pub(super) struct SealedFile {
    pub path: PathBuf,
    pub hash: String,
    identity: (u64, u64, u64, i64, i64),
}

// The bridge can be the entire signed daemon. Stream the opened descriptor
// through the same SHA-256 implementation as the archive verifier. Reading
// one extra byte also rejects growth before the final identity check.
fn seal_digest(file: &File, length: u64) -> Result<String> {
    use std::fmt::Write as _;
    let mut reader = file.take(length.checked_add(1).context("invalid seal length")?);
    let mut state = digest::Context::new(&SHA256);
    let mut buffer = vec![0_u8; length.clamp(1, 128 * 1024) as usize];
    loop {
        match reader.read(&mut buffer) {
            Ok(0) => break,
            Ok(n) => state.update(&buffer[..n]),
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e.into()),
        }
    }
    ensure!(reader.limit() == 1, "source_sealed_file_changed");
    let mut hex = String::with_capacity(64);
    for byte in state.finish().as_ref() {
        write!(hex, "{byte:02x}").expect("writing to a String");
    }
    Ok(hex)
}

impl SealedFile {
    pub fn open(path: PathBuf, max: u64) -> Result<Self> {
        let file = checked_file(&path, max)?;
        let metadata = file.metadata()?;
        let seal = Self {
            path,
            hash: seal_digest(&file, metadata.len())?,
            identity: Self::identity(metadata),
        };
        seal.verify()?;
        Ok(seal)
    }
    fn identity(m: fs::Metadata) -> (u64, u64, u64, i64, i64) {
        (m.dev(), m.ino(), m.len(), m.ctime(), m.ctime_nsec())
    }
    pub fn verify(&self) -> Result<()> {
        let file = checked_file(&self.path, self.identity.2)?;
        ensure!(
            Self::identity(file.metadata()?) == self.identity,
            "source_sealed_file_changed"
        );
        Ok(())
    }
    fn copy_verified(&self, dest: PathBuf) -> Result<Self> {
        self.verify()?;
        #[cfg(target_os = "macos")]
        {
            use std::{
                ffi::CString,
                os::{fd::AsRawFd, unix::ffi::OsStrExt},
            };
            let source = checked_file(&self.path, self.identity.2)?;
            ensure!(
                Self::identity(source.metadata()?) == self.identity,
                "source_sealed_file_changed"
            );
            let parent = File::open(dest.parent().context("missing seal directory")?)?;
            let name = CString::new(
                dest.file_name()
                    .context("missing seal file name")?
                    .as_bytes(),
            )?;
            // APFS snapshots exactly this opened file. The before/after change
            // identity ties the clone to the already-hashed installation bytes.
            if unsafe {
                libc::fclonefileat(source.as_raw_fd(), parent.as_raw_fd(), name.as_ptr(), 0)
            } == 0
            {
                ensure!(
                    Self::identity(source.metadata()?) == self.identity,
                    "source_sealed_file_changed"
                );
                fs::set_permissions(&dest, fs::Permissions::from_mode(0o500))?;
                let cloned = checked_file(&dest, self.identity.2)?;
                ensure!(
                    cloned.metadata()?.len() == self.identity.2,
                    "source_sealed_copy_changed"
                );
                return Ok(Self {
                    identity: Self::identity(cloned.metadata()?),
                    path: dest,
                    hash: self.hash.clone(),
                });
            }
        }
        let sealed = Self::copy(&self.path, dest, self.identity.2)?;
        ensure!(sealed.hash == self.hash, "source_sealed_copy_changed");
        Ok(sealed)
    }
    pub fn copy(src: &Path, dest: PathBuf, max: u64) -> Result<Self> {
        let mut source = checked_file(src, max)?;
        let identity = Self::identity(source.metadata()?);
        let mut out = OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o500)
            .open(&dest)?;
        std::io::copy(&mut source, &mut out)?;
        out.flush()?;
        ensure!(
            Self::identity(source.metadata()?) == identity,
            "source_copy_changed"
        );
        fs::set_permissions(&dest, fs::Permissions::from_mode(0o500))?;
        Self::open(dest, max).context("seal runtime dependency")
    }
}

#[cfg(test)]
mod creation_tests {
    use super::*;

    #[test]
    fn bridge_seal_reads_the_entire_bounded_image_and_rechecks_identity() -> Result<()> {
        let home = tempfile::tempdir()?;
        let path = home.path().canonicalize()?.join("bridge");
        for size in [1, 8191, 8192, 8193, 131072, 262149] {
            let bytes: Vec<_> = (0..size).map(|i| (i % 251) as u8).collect();
            fs::write(&path, &bytes)?;
            let seal = SealedFile::open(path.clone(), size as u64)?;
            assert_eq!(seal.hash, super::super::digest(&bytes));
            assert!(seal_digest(&File::open(&path)?, size as u64 - 1).is_err());
            assert!(seal_digest(&File::open(&path)?, size as u64 + 1).is_err());
            assert!(SealedFile::open(path.clone(), size as u64 - 1).is_err());
            let replacement = path.with_extension("new");
            fs::write(&replacement, &bytes)?;
            fs::rename(&replacement, &path)?;
            assert!(seal.verify().is_err());
        }
        Ok(())
    }

    #[test]
    #[ignore = "read-only timing on a retained signed test image"]
    fn measure_retained_bridge_seal() -> Result<()> {
        use sha2::{Digest, Sha256};
        let path = PathBuf::from(std::env::var("CHAINWORKS_TEST_SEALED_BRIDGE")?);
        let mut file = checked_file(&path, 1024 * 1024 * 1024)?;
        let mut reference = Sha256::new();
        let start = std::time::Instant::now();
        let length = std::io::copy(&mut file, &mut reference)?;
        let elapsed = start.elapsed();
        let start = std::time::Instant::now();
        let seal = SealedFile::open(path, length)?;
        println!(
            "bytes={length} sha256={} reference_us={} seal_us={}",
            seal.hash,
            elapsed.as_micros(),
            start.elapsed().as_micros()
        );
        assert_eq!(seal.hash, format!("{:x}", reference.finalize()));
        Ok(())
    }

    #[tokio::test]
    async fn cancellation_keeps_creation_owned_until_physical_worker_drops_result() -> Result<()> {
        struct Created(Arc<AtomicBool>);
        impl Drop for Created {
            fn drop(&mut self) {
                self.0.store(true, Ordering::Release);
            }
        }
        let dropped = Arc::new(AtomicBool::new(false));
        let created = Created(dropped.clone());
        let (entered, ready) = tokio::sync::oneshot::channel();
        let (release, gate) = std::sync::mpsc::channel();
        let caller = tokio::spawn(creation_worker(move || {
            entered.send(()).unwrap();
            gate.recv()?;
            Ok(created)
        }));
        ready.await?;
        caller.abort();
        assert!(caller.await.is_err_and(|e| e.is_cancelled()));
        let mut drain = Box::pin(SourceRuntimePlan::drain_creation_workers());
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(20), &mut drain)
                .await
                .is_err()
        );
        assert!(!dropped.load(Ordering::Acquire));
        release.send(())?;
        drain.await?;
        assert!(dropped.load(Ordering::Acquire));
        Ok(())
    }
}
