//! Proof payloads are separate objects from the small workflow descriptor.
//! Membership comes from the execution ledger, never from a directory listing or an archive's
//! optional references alone. All file access is anchored to directory FDs.
use super::*;
use crate::repos::workflow_outputs::proofs;
use sha2::{Digest, Sha256};
use std::{
    ffi::CString,
    fs::File,
    io::{Read, Write},
    os::fd::{AsRawFd, FromRawFd},
    path::Component,
    sync::Arc,
};

const PREFIX: &str = "workflow-objects/proofs/";
const CHUNK: usize = 128 * 1024;
pub(super) type Owner = Option<Arc<File>>;

/// A private operation/destination owner. Only proof I/O callers observe this
/// lock; it is not a claim that the generic cleanup worker takes the same lock.
/// Each blocking child retains its own Arc until all physical I/O has finished.
pub(super) async fn owner(pool: &PgPool, operation: &str, path: &Path) -> Result<Arc<File>> {
    let key = sha256_hex(format!("{operation}:{}", path.display()).as_bytes());
    Ok(Arc::new(
        super::super::cleanup::lifecycle_lock(pool, &format!("proof-{key}")).await?,
    ))
}

#[derive(Clone, Debug, Serialize, Deserialize, sqlx::FromRow, PartialEq, Eq)]
pub(super) struct ProofRef {
    run_id: String,
    stage_execution_id: String,
    agent_execution_id: String,
    base_generation: i64,
    name: String,
    sha256: String,
    byte_length: i64,
    created_at: String,
    accepted_generation: Option<i64>,
}

impl ProofRef {
    fn descriptor(&self) -> Result<String> {
        ensure!(self.base_generation >= 0, StorageError::Integrity);
        ensure!(
            self.accepted_generation
                .is_none_or(|g| g > self.base_generation),
            StorageError::Integrity
        );
        let value = format!(
            "chainworks://proofs/v1/{}/{}",
            self.sha256, self.byte_length
        );
        ensure!(
            proofs::descriptor(&self.name, &value)?.is_some(),
            StorageError::Integrity
        );
        Ok(value)
    }
}

pub(super) async fn requirements(pool: &PgPool) -> Result<Vec<ProofRef>> {
    let rows: Vec<ProofRef> = sqlx::query_as("SELECT run_id,stage_execution_id,agent_execution_id,base_generation,name,sha256,byte_length,created_at,accepted_generation FROM workflow_output_proofs ORDER BY run_id,stage_execution_id,agent_execution_id,base_generation,name")
        .fetch_all(pool).await?;
    for row in &rows {
        let descriptor = row.descriptor()?;
        if let Some(generation) = row.accepted_generation {
            let version: Option<(String, String, Option<String>, i64)> = sqlx::query_as(
                "SELECT v.sha256,g.stage_execution_id,g.agent_execution_id,g.base_generation
                 FROM workflow_output_versions v JOIN workflow_output_generations g
                   ON g.run_id=v.run_id AND g.generation=v.generation
                 WHERE v.run_id=$1 AND v.name=$2 AND v.generation=$3",
            )
            .bind(&row.run_id)
            .bind(&row.name)
            .bind(generation)
            .fetch_optional(pool)
            .await?;
            ensure!(
                version
                    == Some((
                        sha256_hex(descriptor.as_bytes()),
                        row.stage_execution_id.clone(),
                        Some(row.agent_execution_id.clone()),
                        row.base_generation
                    )),
                StorageError::Integrity
            );
        }
    }
    raw_set(&rows)?;
    Ok(rows)
}

pub(super) fn pinned_set(snapshot: &sessions::Snapshot) -> Result<BTreeMap<String, u64>> {
    let rows = snapshot.tables["workflow_output_proofs"].iter()
        .map(ProofRef::deserialize).collect::<Result<Vec<_>, _>>()?;
    let generations: BTreeMap<_,_> = snapshot.tables["workflow_output_generations"].iter()
        .map(|r| ((r["run_id"].as_str(), r["generation"].as_i64()), r)).collect();
    let versions: BTreeMap<_, _> = snapshot.tables["workflow_output_versions"].iter()
        .map(|r| ((r["run_id"].as_str(), r["generation"].as_i64(), r["name"].as_str()), r)).collect();
    for row in &rows {
        if let Some(generation) = row.accepted_generation {
            let run = Some(row.run_id.as_str());
            let g = generations.get(&(run,Some(generation))).context("missing_proof_generation")?;
            let v = versions.get(&(run,Some(generation),Some(&row.name))).context("missing_proof_version")?;
            ensure!(v["sha256"] == sha256_hex(row.descriptor()?.as_bytes())
                && g["stage_execution_id"] == row.stage_execution_id
                && g["agent_execution_id"] == row.agent_execution_id
                && g["base_generation"] == row.base_generation, StorageError::Integrity);
        }
    }
    raw_set(&rows)
}

fn raw_set(rows: &[ProofRef]) -> Result<BTreeMap<String, u64>> {
    let mut required = BTreeMap::new();
    for row in rows {
        row.descriptor()?;
        if let Some(previous) = required.insert(row.sha256.clone(), row.byte_length as u64) {
            ensure!(previous == row.byte_length as u64, StorageError::Integrity);
        }
    }
    Ok(required)
}

pub(super) fn is_proof_path(relative: &str) -> bool {
    relative.starts_with("workflow-objects/proofs")
        || Path::new(relative)
            .components()
            .any(|c| c.as_os_str() == "proofs")
}

/// Walk the namespace one descriptor at a time. Never follow a symlink
/// or chmod an existing, possibly unrelated directory.
pub(super) async fn private_root(path: &Path) -> Result<()> {
    use std::os::unix::fs::MetadataExt;
    let path=path.to_owned();
    tokio::task::spawn_blocking(move || {
        let directory = Directory::open(&path, true)?;
        let metadata = directory.0.metadata()?;
        // SAFETY: geteuid has no preconditions.
        ensure!(metadata.uid() == unsafe { libc::geteuid() } && metadata.mode() & 0o077 == 0,
            "execution_root_permissions");
        Ok(())
    }).await?
}

/// Derive the complete accepted proof set independently of optional archive
/// refs. Small nonremote descriptors remain in the ledger. Remote review bodies
/// come from the already hash-checked candidate. Missing metadata is a gap.
pub(super) async fn accepted_requirements(
    pool: &PgPool,
    run: &str,
    generation: i64,
    manifest: &Manifest,
    candidate: Option<&CapturedCandidate>,
) -> Result<Vec<ProofRef>> {
    ensure!(manifest.run_id == run, StorageError::Integrity);
    if let Some(store) = crate::session_store::get(pool) {
        return archive::remote(accepted_postgres(&store, run, generation, manifest, candidate)).await;
    }
    let mut expected = Vec::new();
    for (name, reference) in &manifest.outputs {
        // A canonical proof descriptor is shorter than 256 bytes. Text larger
        // than this cannot be a valid proof descriptor accepted by P117.
        if reference.size_bytes > 256 {
            continue;
        }
        let version: Option<String> = sqlx::query_scalar(
            "SELECT sha256 FROM workflow_output_versions WHERE run_id=$1 AND name=$2 AND generation=$3")
            .bind(run).bind(name).bind(generation).fetch_optional(pool).await?;
        ensure!(
            version.as_ref() == Some(&reference.sha256),
            StorageError::Integrity
        );
        let bytes = if let Some(output) =
            candidate.and_then(|c| c.outputs.iter().find(|o| o.name == *name))
        {
            ensure!(output.body_ref == *reference, StorageError::Integrity);
            output.bytes.clone()
        } else {
            let inline: Option<(Option<Vec<u8>>, i64)> = sqlx::query_as(
                "SELECT CASE WHEN length(inline_body)<=256 THEN inline_body END,size_bytes FROM workflow_output_objects WHERE sha256=$1")
                .bind(&reference.sha256).fetch_optional(pool).await?;
            let (body, length) = inline.ok_or(StorageError::Missing)?;
            ensure!(length == reference.size_bytes, StorageError::Integrity);
            body.ok_or(StorageError::Missing)?
        };
        ensure!(
            bytes.len() as i64 == reference.size_bytes && sha256_hex(&bytes) == reference.sha256,
            StorageError::Integrity
        );
        let value = std::str::from_utf8(&bytes)?;
        if let Some(proof) = proofs::descriptor(name, value)? {
            let row: ProofRef = sqlx::query_as("SELECT run_id,stage_execution_id,agent_execution_id,base_generation,name,sha256,byte_length,created_at,accepted_generation FROM workflow_output_proofs WHERE run_id=$1 AND accepted_generation=$2 AND name=$3")
                .bind(run).bind(generation).bind(name).fetch_optional(pool).await?.ok_or(StorageError::Missing)?;
            ensure!(
                row.descriptor()? == value
                    && row.sha256 == proof.sha256
                    && row.byte_length == proof.byte_length as i64
                    && row.base_generation == manifest.expected_generation,
                StorageError::Integrity
            );
            let producer: Option<(String, Option<String>, i64)> = sqlx::query_as(
                "SELECT stage_execution_id,agent_execution_id,base_generation FROM workflow_output_generations WHERE run_id=$1 AND generation=$2")
                .bind(run).bind(generation).fetch_optional(pool).await?;
            ensure!(
                producer
                    == Some((
                        row.stage_execution_id.clone(),
                        Some(row.agent_execution_id.clone()),
                        row.base_generation
                    )),
                StorageError::Integrity
            );
            expected.push(row);
        }
    }
    expected.sort_by(|a, b| a.name.cmp(&b.name));
    {
        let mut stored: Vec<ProofRef> = sqlx::query_as("SELECT run_id,stage_execution_id,agent_execution_id,base_generation,name,sha256,byte_length,created_at,accepted_generation FROM workflow_output_proofs WHERE run_id=$1 AND accepted_generation=$2 ORDER BY name")
            .bind(run).bind(generation).fetch_all(pool).await?;
        stored.sort_by(|a, b| a.name.cmp(&b.name));
        ensure!(stored == expected, StorageError::Integrity);
    }
    raw_set(&expected)?;
    Ok(expected)
}

/// Bind descriptors to their exact immutable generation and producer. A
/// missing proof row is as much a gap as an unexpected or mismatched one.
pub(super) async fn accepted_postgres(
    store: &crate::session_store::Store,
    run: &str,
    generation: i64,
    manifest: &Manifest,
    candidate: Option<&CapturedCandidate>,
) -> Result<Vec<ProofRef>> {
    let mut tx = archive::begin(store).await?;
    let mut stored: Vec<ProofRef> = sqlx::query_as(
        "SELECT run_id,stage_execution_id,agent_execution_id,base_generation,name,
                sha256,byte_length,created_at,accepted_generation
         FROM public.workflow_output_proofs
         WHERE store_id=$1 AND run_id=$2 AND accepted_generation=$3",
    )
    .bind(&store.id).bind(run).bind(generation)
    .fetch_all(&mut *tx).await?;
    if !stored.is_empty() {
        let producer: (String, Option<String>, i64) = sqlx::query_as(
            "SELECT stage_execution_id,agent_execution_id,base_generation
             FROM public.workflow_output_generations
             WHERE store_id=$1 AND run_id=$2 AND generation=$3",
        )
        .bind(&store.id).bind(run).bind(generation)
        .fetch_optional(&mut *tx).await?.ok_or(StorageError::Missing)?;
        ensure!(stored.iter().all(|row| row.stage_execution_id == producer.0
            && producer.1.as_ref() == Some(&row.agent_execution_id)
            && row.base_generation == producer.2
            && row.base_generation == manifest.expected_generation), StorageError::Integrity);
    }
    let mut found = 0;
    for (name, reference) in &manifest.outputs {
        if reference.size_bytes > 256 {
            continue;
        }
        let (version, inline): (String, Option<Vec<u8>>) = sqlx::query_as(
            "SELECT v.sha256,CASE WHEN o.size_bytes <= 256 THEN DECODE(o.inline_body,'hex') END
             FROM public.workflow_output_versions v
             LEFT JOIN public.workflow_output_objects o USING(store_id,sha256)
             WHERE v.store_id=$1 AND v.run_id=$2 AND v.generation=$3 AND v.name=$4",
        )
        .bind(&store.id).bind(run).bind(generation).bind(name)
        .fetch_optional(&mut *tx).await?.ok_or(StorageError::Missing)?;
        ensure!(version == reference.sha256, StorageError::Integrity);
        let bytes = if let Some(output) =
            candidate.and_then(|c| c.outputs.iter().find(|o| o.name == *name))
        {
            ensure!(output.body_ref == *reference, StorageError::Integrity);
            output.bytes.as_slice()
        } else {
            inline.as_deref().ok_or(StorageError::Missing)?
        };
        ensure!(
            bytes.len() as i64 == reference.size_bytes && sha256_hex(bytes) == version,
            StorageError::Integrity
        );
        let value = std::str::from_utf8(bytes)?;
        if let Some(proof) = proofs::descriptor(name, value)? {
            let row = stored.iter().find(|p| p.name == *name).ok_or(StorageError::Missing)?;
            ensure!(row.descriptor()? == value && row.sha256 == proof.sha256
                && row.byte_length == proof.byte_length as i64, StorageError::Integrity);
            found += 1;
        }
    }
    ensure!(found == stored.len(), StorageError::Integrity);
    stored.sort_by(|a, b| a.name.cmp(&b.name));
    raw_set(&stored)?;
    tx.commit().await?;
    Ok(stored)
}

fn archive_root(path: &Path) -> Result<PathBuf> {
    let name = path
        .file_name()
        .and_then(OsStr::to_str)
        .ok_or(StorageError::Integrity)?;
    let (event, hash) = name
        .strip_prefix("accepted-")
        .and_then(|s| s.strip_suffix(".json"))
        .and_then(|s| s.split_once('-'))
        .ok_or(StorageError::Integrity)?;
    let number: i64 = event.parse()?;
    ensure!(
        number > 0
            && number.to_string() == event
            && hash.len() == 64
            && hash
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
        StorageError::Integrity
    );
    Ok(path.with_file_name(format!("{name}.proofs")))
}

pub(super) async fn capture_archive(
    source: super::ArchiveSource<'_>,
    path: &Path,
    refs: &[ProofRef],
    ownership: Owner,
) -> Result<()> {
    for (hash, length) in raw_set(refs)? {
        copy(
            source.proofs().await?,
            archive_root(path)?,
            hash,
            length,
            ownership.clone(),
        )
        .await?;
    }
    Ok(())
}

pub(super) async fn restore_archive(
    pool: &PgPool,
    path: &Path,
    generation: i64,
    candidate: &CapturedCandidate,
) -> Result<()> {
    let ownership = if candidate.proofs.is_empty() {
        None
    } else {
        Some(owner(pool, "archive-restore", path).await?)
    };
    verify_archive(pool, path, generation, candidate, ownership.clone()).await?;
    for (hash, length) in raw_set(&candidate.proofs)? {
        copy(
            archive_root(path)?,
            crate::session_store::connection::objects(pool)?.join("proofs"),
            hash,
            length,
            ownership.clone(),
        )
        .await?;
    }
    Ok(())
}

pub(super) async fn verify_archive(
    pool: &PgPool,
    path: &Path,
    generation: i64,
    candidate: &CapturedCandidate,
    ownership: Owner,
) -> Result<()> {
    let manifest: Manifest = serde_json::from_str(&candidate.manifest_json)?;
    let expected = accepted_requirements(
        pool,
        &candidate.run_id,
        generation,
        &manifest,
        Some(candidate),
    )
    .await?;
    check_archive_files(path,candidate,&expected,ownership).await
}

pub(super) async fn check_archive_files(path:&Path,candidate:&CapturedCandidate,expected:&[ProofRef],ownership:Owner)->Result<()> {
    ensure!(candidate.proofs == expected, StorageError::Integrity);
    for (hash, length) in raw_set(expected)? {
        verify_file(archive_root(path)?, hash, length, ownership.clone()).await?;
    }
    Ok(())
}

// Every ancestor is opened relative to the preceding directory FD. Only the
// fixed macOS system aliases are expanded lexically; user symlinks are rejected.
struct Directory(File);
#[path = "proof_files/records.rs"]
pub(super) mod records;
impl Directory {
    fn open(path: &Path, create: bool) -> Result<Self> {
        ensure!(path.is_absolute(), StorageError::Integrity);
        let path = if let Ok(tail) = path.strip_prefix("/var") {
            Path::new("/private/var").join(tail)
        } else if let Ok(tail) = path.strip_prefix("/tmp") {
            Path::new("/private/tmp").join(tail)
        } else {
            path.to_owned()
        };
        let mut directory = Self(open_at(
            libc::AT_FDCWD,
            "/",
            libc::O_RDONLY | libc::O_DIRECTORY,
            0,
        )?);
        for component in path.components() {
            match component {
                Component::RootDir => (),
                Component::Normal(name) => {
                    let name = name.to_str().ok_or(StorageError::Integrity)?;
                    let mut created = false;
                    if create {
                        let c = CString::new(name)?;
                        // SAFETY: CString and the owned directory FD remain live.
                        if unsafe { libc::mkdirat(directory.0.as_raw_fd(), c.as_ptr(), 0o700) } != 0
                        {
                            let error = std::io::Error::last_os_error();
                            if error.kind() != std::io::ErrorKind::AlreadyExists {
                                return Err(error.into());
                            }
                        } else {
                            created = true;
                        }
                    }
                    let next = open_at(
                        directory.0.as_raw_fd(),
                        name,
                        libc::O_RDONLY | libc::O_DIRECTORY,
                        0,
                    )?;
                    ensure!(next.metadata()?.is_dir(), StorageError::Integrity);
                    if created {
                        directory.0.sync_all()?;
                    }
                    directory = Self(next);
                }
                _ => anyhow::bail!(StorageError::Integrity),
            }
        }
        Ok(directory)
    }
    fn file(&self, hash: &str) -> Result<File> {
        ensure!(
            hash.len() == 64
                && hash
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
            StorageError::Integrity
        );
        open_at(self.0.as_raw_fd(), hash, libc::O_RDONLY, 0)
    }
}

fn open_at(parent: i32, name: &str, flags: i32, mode: u32) -> Result<File> {
    let name = CString::new(name)?;
    // O_NONBLOCK prevents a hostile FIFO from hanging before fstat rejects it.
    // SAFETY: CString is NUL terminated; a successful FD becomes uniquely owned.
    let fd = unsafe {
        libc::openat(
            parent,
            name.as_ptr(),
            flags | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC,
            mode as libc::c_uint,
        )
    };
    if fd < 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    Ok(unsafe { File::from_raw_fd(fd) })
}

fn stream(
    mut source: File,
    mut destination: Option<&mut File>,
    hash: &str,
    length: u64,
) -> Result<()> {
    // ProofRef::descriptor requires a positive size. A workflow response
    // placed externally can additionally contain the exact empty object.
    ensure!(
        length <= proofs::MAX_BYTES && (length > 0 || hash == sha256_hex(b"")),
        StorageError::Integrity
    );
    let metadata = source.metadata()?;
    ensure!(
        metadata.is_file() && metadata.len() == length,
        StorageError::Integrity
    );
    let mut digest = Sha256::new();
    let mut buffer = [0u8; CHUNK];
    let mut remaining = length;
    while remaining > 0 {
        let bound = remaining.min(CHUNK as u64) as usize;
        let count = source.read(&mut buffer[..bound])?;
        ensure!(count > 0, StorageError::Integrity);
        digest.update(&buffer[..count]);
        if let Some(output) = destination.as_deref_mut() {
            output.write_all(&buffer[..count])?;
        }
        remaining -= count as u64;
    }
    ensure!(
        source.read(&mut buffer[..1])? == 0
            && source.metadata()?.len() == length
            && format!("{:x}", digest.finalize()) == hash,
        StorageError::Integrity
    );
    Ok(())
}

pub(super) async fn verify_file(
    root: PathBuf,
    hash: String,
    length: u64,
    ownership: Owner,
) -> Result<()> {
    tokio::task::spawn_blocking(move || {
        let _physical_owner = ownership;
        let directory = Directory::open(&root, false)?;
        stream(directory.file(&hash)?, None, &hash, length)
    })
    .await?
}

pub(super) async fn copy(
    source: PathBuf,
    destination: PathBuf,
    hash: String,
    length: u64,
    ownership: Owner,
) -> Result<()> {
    copy_held(source, destination, hash, length, ownership).await
}

// Cancelling the async caller cannot stop physical I/O. Retain the same
// lifecycle and directory locks until the blocking closure drops its files.
pub(super) async fn copy_held(
    source: PathBuf,
    destination: PathBuf,
    hash: String,
    length: u64,
    ownership: impl Send + 'static,
) -> Result<()> {
    tokio::task::spawn_blocking(move || {
        #[cfg(test)]
        let completion = copy_test::Completion(copy_test::take(&destination));
        let _physical_owner = ownership;
        let source = Directory::open(&source, false)?;
        let destination = Directory::open(&destination, true)?;
        let incoming = format!(".incoming-{}", uuid::Uuid::new_v4());
        let mut staged = open_at(
            destination.0.as_raw_fd(),
            &incoming,
            libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL,
            0o600,
        )?;
        let name = CString::new(incoming)?;
        let result: Result<()> = (|| {
            stream(source.file(&hash)?, Some(&mut staged), &hash, length)?;
            staged.sync_all()?;
            #[cfg(test)]
            if let Some(pause) = &completion.0 {
                pause.pause.block();
            }
            let final_name = CString::new(hash.as_str())?;
            // Atomically install without replacing an existing object. Existing
            // content must independently verify; it is never overwritten.
            if unsafe {
                libc::linkat(
                    destination.0.as_raw_fd(),
                    name.as_ptr(),
                    destination.0.as_raw_fd(),
                    final_name.as_ptr(),
                    0,
                )
            } != 0
            {
                let error = std::io::Error::last_os_error();
                if error.kind() != std::io::ErrorKind::AlreadyExists {
                    return Err(error.into());
                }
            }
            stream(destination.file(&hash)?, None, &hash, length)?;
            destination.0.sync_all()?;
            Ok(())
        })();
        // SAFETY: name and directory FD are still owned by this scope.
        let removed = unsafe { libc::unlinkat(destination.0.as_raw_fd(), name.as_ptr(), 0) };
        result?;
        ensure!(removed == 0, StorageError::Integrity);
        destination.0.sync_all()?;
        Ok(())
    })
    .await?
}

#[cfg(test)]
pub(super) mod copy_test {
    use super::*;
    use crate::review_storage::publication::physical_pause::Pause;
    use std::{
        collections::BTreeMap,
        sync::{Mutex, OnceLock},
    };
    use tokio::sync::Notify;

    pub(in crate::review_storage::recovery) struct State {
        pub(super) pause: Pause,
        finished: Notify,
    }
    pub(in crate::review_storage::recovery) struct Installed(Arc<State>);
    impl Installed {
        pub(in crate::review_storage::recovery) async fn entered(&self) {
            self.0.pause.entered().await;
        }
        pub(in crate::review_storage::recovery) fn release(&self) {
            self.0.pause.release();
        }
        pub(in crate::review_storage::recovery) async fn finished(&self) {
            self.0.finished.notified().await;
        }
    }
    impl Drop for Installed {
        fn drop(&mut self) {
            self.0.pause.release();
        }
    }
    fn registry() -> &'static Mutex<BTreeMap<PathBuf, Arc<State>>> {
        static REG: OnceLock<Mutex<BTreeMap<PathBuf, Arc<State>>>> = OnceLock::new();
        REG.get_or_init(Default::default)
    }
    pub(in crate::review_storage::recovery) fn on(destination: PathBuf) -> Installed {
        let state = Arc::new(State {
            pause: Pause::default(),
            finished: Notify::new(),
        });
        assert!(registry()
            .lock()
            .unwrap()
            .insert(destination, state.clone())
            .is_none());
        Installed(state)
    }
    pub(super) fn take(destination: &Path) -> Option<Arc<State>> {
        registry().lock().unwrap().remove(destination)
    }
    pub(super) struct Completion(pub(super) Option<Arc<State>>);
    impl Drop for Completion {
        fn drop(&mut self) {
            // Declared before the physical owner and open files in copy():
            // this ACK follows their destruction and all I/O/cleanup.
            if let Some(state) = &self.0 {
                state.finished.notify_one();
            }
        }
    }
}

#[cfg(test)]
mod fd_tests {
    use super::*;

    #[test]
    fn proof_directory_descriptor_stays_anchored_after_parent_replacement() -> Result<()> {
        use std::os::unix::fs::symlink;
        let root = tempfile::tempdir()?;
        let parent = root.path().join("owned");
        let outside = root.path().join("outside");
        std::fs::create_dir(&parent)?;
        std::fs::create_dir(&outside)?;
        let bytes = b"anchored object";
        let hash = sha256_hex(bytes);
        std::fs::write(parent.join(&hash), bytes)?;
        std::fs::write(outside.join(&hash), b"outside sentinel")?;
        let directory = Directory::open(&parent, false)?;
        std::fs::rename(&parent, root.path().join("original-parent"))?;
        symlink(&outside, &parent)?;
        // The held FD reads the original directory, even after its pathname is
        // redirected. A fresh traversal rejects the replacement symlink.
        stream(directory.file(&hash)?, None, &hash, bytes.len() as u64)?;
        ensure!(
            Directory::open(&parent, false).is_err(),
            StorageError::Integrity
        );
        ensure!(
            std::fs::read(outside.join(hash))? == b"outside sentinel",
            StorageError::Integrity
        );
        Ok(())
    }
}
