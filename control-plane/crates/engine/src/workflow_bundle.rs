//! Atomic proposal cohorts for accepted workflow generations.
//! SQLite acceptance authorizes an immutable catalog, and the durable file
//! pointer can be restored from that acceptance after a crash.

use std::{
    collections::BTreeMap,
    ffi::{CString, OsStr},
    fs::File,
    io::{Read, Write},
    os::unix::{
        ffi::OsStrExt,
        io::{AsRawFd, FromRawFd},
    },
    path::{Component, Path, PathBuf},
    sync::Arc,
};

use anyhow::{ensure, Context, Result};
use db::{
    evidence_spool::{sha256_hex, write_spool_file},
    lock_file::LockFile,
    repos::workflow_outputs,
};
use domain::ids::RunId;
use serde::{Deserialize, Serialize};
use sqlx::{PgConnection, PgPool};

mod native;
pub use native::*;

pub(crate) const NAMES: [&str; 3] = [
    "proposal_current",
    "proposal_revision_summary",
    "proposal_feedback_coverage",
];
const MAX_OUTPUT_BYTES: u64 = 64 * 1024 * 1024;
const MAX_MANIFEST_BYTES: u64 = 64 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    schema_version: u32,
    run_id: RunId,
    generation: i64,
    stage_execution_id: String,
    agent_execution_id: Option<String>,
    hashes: BTreeMap<String, String>,
    sizes: BTreeMap<String, u64>,
}

/// A reader pins a directory descriptor once, before reading any output. A
/// subsequent pointer switch cannot change the directory or expected hashes.
#[derive(Debug, Clone)]
pub struct PinnedFileBundle {
    pub run_id: RunId,
    pub generation: i64,
    pub stage_execution_id: String,
    pub agent_execution_id: Option<String>,
    hashes: BTreeMap<String, String>,
    directory: Arc<File>,
    sizes: BTreeMap<String, u64>,
}

impl PinnedFileBundle {
    pub fn hashes(&self) -> &BTreeMap<String, String> {
        &self.hashes
    }

    pub fn read(&self, name: &str) -> Result<String> {
        ensure!(NAMES.contains(&name), "file_bundle_undeclared_output");
        let expected = self
            .sizes
            .get(name)
            .context("file_bundle_invalid_manifest")?;
        let bytes = read_regular_at(&self.directory, name, MAX_OUTPUT_BYTES)?;
        ensure!(
            bytes.len() as u64 == *expected,
            "file_bundle_output_integrity"
        );
        ensure!(
            self.hashes.get(name) == Some(&sha256_hex(&bytes)),
            "file_bundle_output_integrity"
        );
        String::from_utf8(bytes).context("file_bundle_output_encoding")
    }
}

/// Export one complete, accepted proposal generation. No candidate paths are
/// accepted and no SQLite acceptance record is created or changed by export.
pub async fn export_accepted_bundle(
    pool: &PgPool,
    run: RunId,
    generation: i64,
    export_root: &Path,
) -> Result<PinnedFileBundle> {
    open_directory(export_root)?;
    let (manifest, contents) = accepted_bundle(pool, run, generation).await?;
    let relative = format!("evidence/runs/{run}/workflow-bundles/{generation}");
    for name in NAMES {
        // The shared spool primitive performs an immutable, checksum-checked,
        // no-replace install with file and parent-directory durability barriers.
        write_spool_file(
            export_root,
            &run.to_string(),
            &format!("{relative}/{name}"),
            contents[name].as_bytes(),
        )
        .await?;
    }
    write_spool_file(
        export_root,
        &run.to_string(),
        &format!("{relative}/manifest.json"),
        &serde_json::to_vec(&manifest)?,
    )
    .await?;
    // The spool writer syncs each file's immediate directory. Persist the
    // newly created directory spine as well, before publishing its pointer.
    let mut directory_path = export_root.join(&relative);
    loop {
        open_directory(&directory_path)?.sync_all()?;
        if directory_path == export_root {
            break;
        }
        ensure!(directory_path.pop(), "file_bundle_invalid_path");
        ensure!(
            directory_path.starts_with(export_root),
            "file_bundle_invalid_path"
        );
    }
    let base_path = bundle_root(export_root, run);
    let base = open_directory(&base_path)?;
    let _lock = export_lock(&base)?;
    ensure!(
        latest_proposal_generation(&mut *pool.acquire().await?, run).await? == Some(generation),
        "file_bundle_export_pending_or_superseded"
    );
    // Validate every installed file before the single visibility switch.
    pin_directory(export_root, &manifest)?;
    write_pointer(&base, &manifest)?;
    pin_file_bundle(pool, run, export_root).await
}

/// New readers hold while the exported pointer disagrees with the latest
/// accepted proposal generation. Already pinned readers remain coherent.
pub async fn pin_file_bundle(
    pool: &PgPool,
    run: RunId,
    export_root: &Path,
) -> Result<PinnedFileBundle> {
    let base = open_directory(&bundle_root(export_root, run))?;
    let pointer: Manifest =
        serde_json::from_slice(&read_regular_at(&base, "current.json", MAX_MANIFEST_BYTES)?)
            .context("file_bundle_invalid_pointer")?;
    ensure!(
        pointer.schema_version == 1 && pointer.run_id == run,
        "file_bundle_pointer_scope"
    );
    let (accepted, _) = accepted_bundle(pool, run, pointer.generation).await?;
    ensure!(pointer == accepted, "file_bundle_pointer_not_accepted");
    pin_directory(export_root, &accepted)
}

fn bundle_root(root: &Path, run: RunId) -> PathBuf {
    root.join(format!("evidence/runs/{run}/workflow-bundles"))
}

async fn latest_proposal_generation(
    conn: &mut PgConnection,
    run: RunId,
) -> Result<Option<i64>> {
    Ok(sqlx::query_scalar(
        "SELECT MAX(generation) FROM (
           SELECT generation FROM workflow_output_versions WHERE run_id=$1
             AND name IN ('proposal_current','proposal_revision_summary','proposal_feedback_coverage')
           UNION ALL
           SELECT generation FROM workflow_output_absences WHERE run_id=$1
             AND name IN ('proposal_current','proposal_revision_summary','proposal_feedback_coverage')
         )",
    )
    .bind(run.to_string())
    .fetch_one(conn)
    .await?)
}

async fn accepted_bundle(
    pool: &PgPool,
    run: RunId,
    generation: i64,
) -> Result<(Manifest, BTreeMap<String, String>)> {
    ensure!(generation > 0, "file_bundle_invalid_generation");
    let mut tx = pool.begin().await?;
    ensure!(
        latest_proposal_generation(&mut tx, run).await? == Some(generation),
        "file_bundle_export_pending_or_superseded"
    );
    let mut manifest = Manifest {
        schema_version: 1,
        run_id: run,
        generation,
        stage_execution_id: String::new(),
        agent_execution_id: None,
        hashes: BTreeMap::new(),
        sizes: BTreeMap::new(),
    };
    let mut contents = BTreeMap::new();
    for name in NAMES {
        let version = workflow_outputs::read_at_conn(&mut tx, run, name, generation)
            .await?
            .context("file_bundle_missing_accepted_output")?;
        ensure!(
            version.generation == generation,
            "file_bundle_mixed_generations"
        );
        if contents.is_empty() {
            manifest.stage_execution_id = version.stage_execution_id;
            manifest.agent_execution_id = version.agent_execution_id;
        } else {
            ensure!(
                version.stage_execution_id == manifest.stage_execution_id
                    && version.agent_execution_id == manifest.agent_execution_id,
                "file_bundle_mixed_producers"
            );
        }
        manifest.hashes.insert(name.to_owned(), version.sha256);
        manifest
            .sizes
            .insert(name.to_owned(), version.content.len() as u64);
        contents.insert(name.to_owned(), version.content);
    }
    tx.commit().await?;
    Ok((manifest, contents))
}

fn pin_directory(root: &Path, expected: &Manifest) -> Result<PinnedFileBundle> {
    let directory =
        open_directory(&bundle_root(root, expected.run_id).join(expected.generation.to_string()))?;
    let manifest: Manifest = serde_json::from_slice(&read_regular_at(
        &directory,
        "manifest.json",
        MAX_MANIFEST_BYTES,
    )?)
    .context("file_bundle_invalid_manifest")?;
    ensure!(&manifest == expected, "file_bundle_manifest_not_accepted");
    let pinned = PinnedFileBundle {
        run_id: manifest.run_id,
        generation: manifest.generation,
        stage_execution_id: manifest.stage_execution_id,
        agent_execution_id: manifest.agent_execution_id,
        hashes: manifest.hashes,
        sizes: manifest.sizes,
        directory: Arc::new(directory),
    };
    for name in NAMES {
        pinned.read(name)?;
    }
    Ok(pinned)
}

/// Descriptor-relative no-follow opens keep reads bound to their pinned
/// directory even if a pathname is replaced after pinning.
fn open_at(directory: &File, name: &OsStr, flags: i32, mode: libc::mode_t) -> Result<File> {
    let name = CString::new(name.as_bytes())?;
    let fd = unsafe {
        libc::openat(
            directory.as_raw_fd(),
            name.as_ptr(),
            flags | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK,
            mode as libc::c_uint,
        )
    };
    if fd < 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    Ok(unsafe { File::from_raw_fd(fd) })
}

fn open_directory(path: &Path) -> Result<File> {
    ensure!(path.is_absolute(), "file_bundle_root_must_be_absolute");
    let mut directory = File::open("/")?;
    for component in path.components() {
        match component {
            Component::RootDir => {}
            Component::Normal(name) => {
                directory = open_at(&directory, name, libc::O_RDONLY | libc::O_DIRECTORY, 0)?;
            }
            _ => anyhow::bail!("file_bundle_invalid_path"),
        }
    }
    Ok(directory)
}

fn read_regular_at(directory: &File, name: &str, limit: u64) -> Result<Vec<u8>> {
    let file = open_at(directory, OsStr::new(name), libc::O_RDONLY, 0)?;
    let metadata = file.metadata()?;
    ensure!(
        metadata.is_file() && metadata.len() <= limit,
        "file_bundle_invalid_file"
    );
    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    file.take(limit + 1).read_to_end(&mut bytes)?;
    ensure!(bytes.len() as u64 <= limit, "file_bundle_invalid_file");
    Ok(bytes)
}

// boundary-no-op: internal file lock ownership only; no API or authorization change.
fn export_lock(directory: &File) -> Result<LockFile> {
    let lock = open_at(
        directory,
        OsStr::new(".export.lock"),
        libc::O_RDWR | libc::O_CREAT,
        0o600,
    )?;
    ensure!(lock.metadata()?.is_file(), "file_bundle_invalid_lock");
    Ok(LockFile::try_lock(lock, libc::LOCK_EX)?)
}

fn write_pointer(directory: &File, manifest: &Manifest) -> Result<()> {
    write_pointer_value(directory, manifest)
}

fn write_pointer_value(directory: &File, value: &impl Serialize) -> Result<()> {
    match read_regular_at(directory, "current.json", MAX_MANIFEST_BYTES) {
        Ok(_) => {}
        Err(error)
            if error
                .downcast_ref::<std::io::Error>()
                .is_some_and(|error| error.kind() == std::io::ErrorKind::NotFound) => {}
        Err(error) => return Err(error),
    }
    let temp = CString::new(format!(".current-{}.tmp", uuid::Uuid::new_v4()))?;
    let result = (|| -> Result<()> {
        let mut file = open_at(
            directory,
            OsStr::from_bytes(temp.as_bytes()),
            libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL,
            0o600,
        )?;
        file.write_all(&serde_json::to_vec(value)?)?;
        file.sync_all()?;
        let target = CString::new("current.json")?;
        let renamed = unsafe {
            libc::renameat(
                directory.as_raw_fd(),
                temp.as_ptr(),
                directory.as_raw_fd(),
                target.as_ptr(),
            )
        };
        if renamed != 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        directory.sync_all()?;
        Ok(())
    })();
    if result.is_err() {
        unsafe {
            libc::unlinkat(directory.as_raw_fd(), temp.as_ptr(), 0);
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn released_export_lock_is_free_while_a_forked_child_still_shares_it() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let directory = open_directory(&temp.path().canonicalize()?)?;
        let lock = export_lock(&directory)?;
        // Until it execs, a child forked by another thread shares the open file
        // description of the lock, exactly like this duplicate.
        let inherited = lock.try_clone()?;
        assert!(
            export_lock(&directory).is_err(),
            "a held lock admits one owner"
        );
        drop(lock);
        drop(export_lock(&directory)?);
        drop(inherited);
        Ok(())
    }
}
