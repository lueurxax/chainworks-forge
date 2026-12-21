//! Native restart cleanup. The caller owns durable revocation and epoch fencing.
//! No path here can construct a launch, socket grant, observed proof or prompt.
use super::{native, runtime::checked_file, SourceCleanupManifest};
use anyhow::{ensure, Context, Result};
use domain::ids::AgentExecutionId;
use serde::Deserialize;
use std::{
    collections::HashSet,
    fs::{self, File, OpenOptions},
    io::{ErrorKind, Read, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

const LIMIT: usize = 16 * 1024;
pub(super) const MARKER: &str = ".source-cleanup-v1";
const INVALID: &str = "source_cleanup_manifest_invalid";

#[derive(Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Controller {
    pid: u32,
    uid: u32,
    parent_pid: u32,
    process_group_id: u32,
    start_seconds: u64,
    start_micros: u64,
    executable: PathBuf,
}

#[derive(Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Directory {
    path: PathBuf,
    device: u64,
    inode: u64,
}

#[derive(Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Receipt {
    version: u32,
    scope_id: String,
    lifetime_label: AgentExecutionId,
    runtime_root: PathBuf,
    controller: Controller,
    directories: [Directory; 4],
}

/// The basename also identifies a proven empty root after the last marker
/// unlink. A bare, caller-named cws directory cannot satisfy that final step.
pub(super) fn root_path(
    scope: &str,
    label: AgentExecutionId,
    pid: u32,
    uid: u32,
    start_seconds: u64,
    start_micros: u64,
) -> PathBuf {
    let identity =
        format!("source-runtime-v1/{scope}/{label}/{pid}/{uid}/{start_seconds}/{start_micros}");
    Path::new("/private/tmp").join(format!("cws-{}", &super::digest(identity)[..32]))
}

impl Controller {
    fn require_dead(&self) -> Result<()> {
        let c = self;
        if let Ok(now) = native::identity(c.pid) {
            // exec, reparenting, and uid changes do not end a process lifetime.
            ensure!(
                (now.start_seconds, now.start_micros) != (c.start_seconds, c.start_micros),
                "source_cleanup_controller_live"
            );
        } else {
            // proc_pidinfo/exec-path lookup failure alone is not proof of death.
            let rc = unsafe { libc::kill(c.pid as i32, 0) };
            ensure!(
                rc == -1 && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH),
                "source_cleanup_controller_uncertain"
            );
        }
        Ok(())
    }
}

impl Receipt {
    fn parse(bytes: &[u8]) -> Result<Self> {
        ensure!(!bytes.is_empty() && bytes.len() <= LIMIT, INVALID);
        let receipt: Self = serde_json::from_slice(bytes).context(INVALID)?;
        let controller = &receipt.controller;
        let root = &receipt.runtime_root;
        let id = root
            .file_name()
            .and_then(|n| n.to_str())
            .and_then(|n| n.strip_prefix("cws-"))
            .context(INVALID)?;
        ensure!(
            receipt.version == 1
                && !receipt.scope_id.is_empty()
                && receipt.scope_id.len() <= 128
                && receipt
                    .scope_id
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
                && id.len() == 32
                && id
                    .bytes()
                    .all(|c| c.is_ascii_digit() || matches!(c, b'a'..=b'f'))
                && root.as_os_str()
                    == Path::new("/private/tmp")
                        .join(format!("cws-{id}"))
                        .as_os_str()
                && receipt.lifetime_label.0.get_version_num() == 4
                && receipt.lifetime_label.0.get_variant() == uuid::Variant::RFC4122
                && controller.pid > 1
                && controller.pid <= i32::MAX as u32
                && controller.uid == unsafe { libc::geteuid() }
                && controller.parent_pid > 0
                && controller.process_group_id > 0
                && controller.start_seconds > 0
                && controller.start_micros < 1_000_000
                && controller.executable.is_absolute()
                && controller.executable.as_os_str().len() <= 4096,
            INVALID
        );
        let expected = [
            root.clone(),
            root.join("state"),
            root.join("control"),
            root.join("seal"),
        ];
        let mut ids = HashSet::new();
        for (dir, path) in receipt.directories.iter().zip(expected) {
            ensure!(
                dir.path.as_os_str() == path.as_os_str()
                    && dir.inode > 0
                    && ids.insert((dir.device, dir.inode)),
                INVALID
            );
        }
        Ok(receipt)
    }

    fn inventory_empty(&self) -> bool {
        crate::p114_lifetime::tree_is_empty(self.lifetime_label, self.controller.uid)
    }

    fn drain(&self) -> Result<()> {
        let deadline = Instant::now() + Duration::from_secs(2);
        while !self.inventory_empty() {
            if let Err(error) = native::terminate_members(self.lifetime_label) {
                if self.inventory_empty() {
                    return Ok(());
                }
                return Err(error.context("source_cleanup_drain_incomplete"));
            }
            ensure!(Instant::now() < deadline, "source_cleanup_drain_incomplete");
            std::thread::sleep(Duration::from_millis(40));
        }
        Ok(())
    }

    fn directory_present(&self, dir: &Directory) -> Result<bool> {
        let meta = match fs::symlink_metadata(&dir.path) {
            Ok(meta) => meta,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(false),
            Err(error) => return Err(error.into()),
        };
        ensure!(
            meta.is_dir()
                && meta.uid() == self.controller.uid
                && meta.mode() & 0o7777 == 0o700
                && meta.dev() == dir.device
                && meta.ino() == dir.inode
                && dir.path.canonicalize()?.as_os_str() == dir.path.as_os_str(),
            "source_cleanup_layout_changed"
        );
        Ok(true)
    }

    fn remove_verified_layout(
        &self,
        before_marker_unlink: impl FnOnce(&Directory) -> Result<()>,
    ) -> Result<()> {
        let root = &self.runtime_root;
        if !self.directory_present(&self.directories[0])? {
            ensure!(
                self.inventory_empty(),
                "source_cleanup_missing_root_with_unconfirmed_inventory"
            );
            return Ok(());
        }
        // Verify every surviving directory, and inspect only the root's closed
        // entry set, before touching any process or deleting any file.
        let mut missing = false;
        for dir in &self.directories[1..] {
            missing |= !self.directory_present(dir)?;
        }
        let mut marker_present = false;
        for entry in fs::read_dir(root)? {
            let name = entry?.file_name();
            if name == MARKER {
                marker_present = true;
            } else {
                ensure!(
                    matches!(name.to_str(), Some("state" | "control" | "seal")),
                    "source_cleanup_unknown_root_entry"
                );
            }
        }
        if !marker_present {
            // Crash between unlink of the verified marker and final rmdir.
            let c = &self.controller;
            let expected = root_path(
                &self.scope_id,
                self.lifetime_label,
                c.pid,
                c.uid,
                c.start_seconds,
                c.start_micros,
            );
            ensure!(
                root == &expected && self.inventory_empty() && fs::read_dir(root)?.next().is_none(),
                "source_cleanup_marker_missing"
            );
            fs::remove_dir(root)?;
            return Ok(());
        }
        let marker = root.join(MARKER);
        let mut file = checked_file(&marker, LIMIT as u64)?;
        let meta = file.metadata()?;
        ensure!(
            meta.uid() == self.controller.uid && meta.mode() & 0o7777 == 0o400,
            "source_cleanup_marker_changed"
        );
        let mut bytes = Vec::new();
        (&mut file)
            .take((LIMIT + 1) as u64)
            .read_to_end(&mut bytes)?;
        ensure!(
            Self::parse(&bytes)? == *self,
            "source_cleanup_marker_mismatch"
        );
        if missing {
            ensure!(self.inventory_empty(), "source_cleanup_incomplete_layout");
        }
        self.drain()?;
        // Keep the marker until all children have been removed. Interrupted
        // deletion can resume from the remaining pinned directory identities.
        for dir in &self.directories[1..] {
            if self.directory_present(dir)? {
                fs::remove_dir_all(&dir.path)?;
            }
        }
        before_marker_unlink(&self.directories[0])?;
        ensure!(
            self.directory_present(&self.directories[0])?,
            "source_cleanup_layout_changed"
        );
        let current = fs::symlink_metadata(&marker)?;
        ensure!(
            current.dev() == meta.dev() && current.ino() == meta.ino(),
            "source_cleanup_marker_changed"
        );
        fs::remove_file(marker)?;
        fs::remove_dir(root)?;
        Ok(())
    }
}

pub(super) fn write_marker(
    manifest: &SourceCleanupManifest,
    custody: Option<&[u8; 32]>,
) -> Result<()> {
    let root = &manifest.runtime_root;
    let bytes = serde_json::to_vec(manifest)?;
    ensure!(bytes.len() <= LIMIT, INVALID);
    let mut file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(if custody.is_some() { 0o600 } else { 0o400 })
        .open(root.join(MARKER))?;
    file.write_all(&bytes)?;
    if let Some(key) = custody {
        set_marker_tag(&file, key, &bytes)?;
        file.set_permissions(fs::Permissions::from_mode(0o400))?;
    }
    file.sync_all()?;
    File::open(root)?.sync_all()?;
    Ok(())
}

pub async fn reconcile_source_cleanup(manifest_json: &[u8]) -> Result<()> {
    #[cfg(not(target_os = "macos"))]
    anyhow::bail!("source_cleanup_native_unsupported");
    #[cfg(target_os = "macos")]
    {
        let receipt = Receipt::parse(manifest_json)?;
        static BUDGET: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);
        let permit = BUDGET.acquire().await.context("source_cleanup_shutdown")?;
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            receipt.controller.require_dead()?;
            receipt.remove_verified_layout(|_| Ok(()))
        })
        .await
        .context("source_cleanup_worker_interrupted")?
    }
}

#[cfg(target_os = "macos")]
const CUSTODY_TAG: &std::ffi::CStr = c"com.chainworks.source-creation-v1";

#[cfg(target_os = "macos")]
const FINAL_ROOT_TAG: &std::ffi::CStr = c"com.chainworks.source-final-rmdir-v1";

#[cfg(target_os = "macos")]
fn set_tag(file: &File, name: &std::ffi::CStr, tag: &str, flags: i32) -> Result<()> {
    use std::os::fd::AsRawFd;
    if unsafe {
        libc::fsetxattr(
            file.as_raw_fd(),
            name.as_ptr(),
            tag.as_ptr().cast(),
            tag.len(),
            0,
            flags,
        )
    } != 0
    {
        return Err(std::io::Error::last_os_error().into());
    }
    Ok(())
}
#[cfg(target_os = "macos")]
fn require_tag(file: &File, name: &std::ffi::CStr, expected: &str) -> Result<()> {
    use std::os::fd::AsRawFd;
    use subtle::ConstantTimeEq;
    let mut tag = [0u8; 64];
    let n = unsafe {
        libc::fgetxattr(
            file.as_raw_fd(),
            name.as_ptr(),
            tag.as_mut_ptr().cast(),
            tag.len(),
            0,
            0,
        )
    };
    ensure!(
        n == tag.len() as isize && bool::from(tag.as_slice().ct_eq(expected.as_bytes())),
        "source_cleanup_custody_mismatch"
    );
    Ok(())
}
#[cfg(target_os = "macos")]
fn set_marker_tag(file: &File, key: &[u8; 32], bytes: &[u8]) -> Result<()> {
    set_tag(
        file,
        CUSTODY_TAG,
        &super::launch::environment_digest(key, bytes),
        libc::XATTR_CREATE,
    )
}
#[cfg(not(target_os = "macos"))]
fn set_marker_tag(_: &File, _: &[u8; 32], _: &[u8]) -> Result<()> {
    anyhow::bail!("source_cleanup_native_unsupported")
}

/// A pending pre-creation intent names exactly one root. It has no provider,
/// launch or read authority. An incomplete marker remains held for inspection.
pub async fn reconcile_source_creation(
    scope: &str,
    label: AgentExecutionId,
    expected_root: &str,
    controller: &str,
    key: &[u8; 32],
) -> Result<()> {
    #[cfg(not(target_os = "macos"))]
    anyhow::bail!("source_cleanup_native_unsupported");
    #[cfg(target_os = "macos")]
    {
        ensure!(
            scope.len() == 36
                && uuid::Uuid::parse_str(scope)?.get_version_num() == 4
                && label.0.get_version_num() == 4
                && controller.len() <= 8192,
            INVALID
        );
        let c: Controller = serde_json::from_str(controller)?;
        ensure!(
            c.pid > 1
                && c.pid <= i32::MAX as u32
                && c.uid == unsafe { libc::geteuid() }
                && c.start_seconds > 0
                && c.start_micros < 1_000_000,
            INVALID
        );
        let root = root_path(scope, label, c.pid, c.uid, c.start_seconds, c.start_micros);
        ensure!(root.as_os_str() == std::ffi::OsStr::new(expected_root), INVALID);
        let scope = scope.to_owned();
        let key = *key;
        static BUDGET: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);
        let permit = BUDGET.acquire().await?;
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            c.require_dead()?;
            remove_authenticated_creation(&root, &scope, label, c.uid, &key, |owner| owner == &c)
        })
        .await?
    }
}

/// Reached only from the creator's in-process drain plan. Native start identity
/// fences inherited plans independently of the restart caller's death check.
pub(super) fn remove_owned_creation(
    plan: &super::cleanup::DrainPlan,
    key: &[u8; 32],
) -> Result<()> {
    #[cfg(not(target_os = "macos"))]
    anyhow::bail!("source_cleanup_native_unsupported");
    #[cfg(target_os = "macos")]
    {
        let owner = native::identity(std::process::id())?;
        let root = root_path(
            &plan.scope_id,
            plan.label,
            owner.pid,
            owner.uid,
            owner.start_seconds,
            owner.start_micros,
        );
        ensure!(root == plan.root, "source_cleanup_creator_changed");
        remove_authenticated_creation(&root, &plan.scope_id, plan.label, owner.uid, key, |c| {
            (c.pid, c.uid, c.start_seconds, c.start_micros)
                == (
                    owner.pid,
                    owner.uid,
                    owner.start_seconds,
                    owner.start_micros,
                )
        })
    }
}

/// Both the original creator and restart recovery use this custody transition.
/// Each caller independently proves the controller lifetime it is allowed to act for.
#[cfg(target_os = "macos")]
fn remove_authenticated_creation(
    root: &Path,
    scope: &str,
    label: AgentExecutionId,
    uid: u32,
    key: &[u8; 32],
    controller_matches: impl FnOnce(&Controller) -> bool,
) -> Result<()> {
    let directory = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_DIRECTORY)
        .open(root)
    {
        Err(e) if e.kind() == ErrorKind::NotFound => {
            ensure!(
                crate::p114_lifetime::tree_is_empty(label, uid),
                "source_cleanup_inventory_uncertain"
            );
            return Ok(());
        }
        Ok(file) => file,
        Err(e) => return Err(e.into()),
    };
    let meta = directory.metadata()?;
    ensure!(
        meta.uid() == uid
            && meta.mode() & 0o7777 == 0o700
            && root.canonicalize()?.as_os_str() == root.as_os_str(),
        "source_cleanup_layout_changed"
    );
    // This domain is disjoint from the authenticated JSON marker. The
    // birth time distinguishes successive allocations of an inode.
    let birth = meta
        .created()?
        .duration_since(std::time::UNIX_EPOCH)?
        .as_nanos();
    let identity = format!(
        "source-final-rmdir-v1/{scope}/{label}/{}/{}/{birth}",
        meta.dev(),
        meta.ino()
    );
    let tag = super::launch::environment_digest(key, identity.as_bytes());
    let marker_path = root.join(MARKER);
    if matches!(fs::symlink_metadata(&marker_path), Err(e) if e.kind() == ErrorKind::NotFound) {
        require_tag(&directory, FINAL_ROOT_TAG, &tag)?;
        ensure!(
            crate::p114_lifetime::tree_is_empty(label, uid) && fs::read_dir(root)?.next().is_none(),
            "source_cleanup_marker_missing"
        );
        let current = fs::symlink_metadata(root)?;
        ensure!(
            current.is_dir()
                && current.uid() == uid
                && current.mode() & 0o7777 == 0o700
                && (current.dev(), current.ino()) == (meta.dev(), meta.ino()),
            "source_cleanup_layout_changed"
        );
        fs::remove_dir(root)?;
        return Ok(());
    }
    let mut marker = checked_file(&marker_path, LIMIT as u64)?;
    let mut bytes = vec![];
    (&mut marker)
        .take((LIMIT + 1) as u64)
        .read_to_end(&mut bytes)?;
    let receipt = Receipt::parse(&bytes)?;
    ensure!(
        receipt.scope_id == scope
            && controller_matches(&receipt.controller)
            && receipt.lifetime_label == label
            && receipt.runtime_root == root,
        "source_cleanup_marker_mismatch"
    );
    require_tag(
        &marker,
        CUSTODY_TAG,
        &super::launch::environment_digest(key, &bytes),
    )?;
    receipt.remove_verified_layout(|verified_root| {
        ensure!(
            (verified_root.device, verified_root.inode) == (meta.dev(), meta.ino()),
            "source_cleanup_layout_changed"
        );
        // The next controller can verify this final step even if we die
        // immediately after unlinking the marker. rmdir disposes of both.
        set_tag(&directory, FINAL_ROOT_TAG, &tag, 0)?;
        directory.sync_all()?;
        Ok(())
    })
}
