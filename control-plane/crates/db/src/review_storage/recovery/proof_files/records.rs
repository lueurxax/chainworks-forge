//! Small, atomic head pointer and immutable archive records. The same open
//! directory owns the nonblocking writer lock and all descriptor-relative I/O.
use super::{open_at, Directory};
use anyhow::{ensure, Context, Result};
use ring::digest::{self, SHA256};
use std::ffi::CString;
use std::fs::File;
use std::io::{Error, ErrorKind, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

const HEAD: &str = "last_verified_backup";
pub(in crate::review_storage::recovery) struct Locked {
    dir: Directory,
    path: PathBuf,
    pub(in crate::review_storage::recovery) lifecycle: super::Owner,
    pub(in crate::review_storage::recovery) object_pin: super::Owner,
}

fn private(file: &File) -> Result<()> {
    let m = file.metadata()?;
    // SAFETY: geteuid has no arguments or preconditions.
    ensure!(
        m.uid() == unsafe { libc::geteuid() } && m.mode() & 0o077 == 0,
        "archive_permissions"
    );
    Ok(())
}

// Full logical images can be hundreds of MiB. Use the same SHA-256
// implementation as the PostgreSQL TLS stack for both paths, preserving
// the exact lower-case digest used by every existing seal.
fn hex(hash: digest::Digest) -> String {
    use std::fmt::Write as _;
    let mut value = String::with_capacity(64);
    for byte in hash.as_ref() {
        write!(value, "{byte:02x}").expect("writing to a String");
    }
    value
}

pub(in crate::review_storage::recovery) fn sha256_hex(bytes: &[u8]) -> String {
    hex(digest::digest(&SHA256, bytes))
}

impl Locked {
    pub(in crate::review_storage::recovery) fn open(path: &Path, create: bool) -> Result<Self> {
        let dir = Directory::open(path, create)?;
        private(&dir.0)?;
        dir.0.try_lock().context("archive_busy")?;
        Ok(Self {
            dir,
            path: path.into(),
            lifecycle: None,
            object_pin: None,
        })
    }

    pub(in crate::review_storage::recovery) fn check(&self) -> Result<()> {
        let current = Directory::open(&self.path, false)?;
        let a = current.0.metadata()?;
        let b = self.dir.0.metadata()?;
        ensure!(
            (a.dev(), a.ino()) == (b.dev(), b.ino()),
            "archive_root_changed"
        );
        private(&current.0)
    }

    pub(in crate::review_storage::recovery) fn head(&self) -> Result<Option<Vec<u8>>> {
        let f = match open_at(self.dir.0.as_raw_fd(), HEAD, libc::O_RDONLY, 0) {
            Ok(f) => f,
            Err(e)
                if e.downcast_ref::<Error>()
                    .is_some_and(|e| e.kind() == ErrorKind::NotFound) =>
            {
                return Ok(None)
            }
            Err(e) => return Err(e),
        };
        let size = f.metadata()?.len();
        ensure!(size > 0 && size <= 1024, "archive_head_invalid");
        Ok(Some(Self::bytes(f, size)?))
    }

    fn checked_file(f: File, length: u64) -> Result<std::io::Take<File>> {
        private(&f)?;
        let m = f.metadata()?;
        ensure!(
            m.is_file() && m.nlink() == 1 && m.len() == length,
            "archive_length"
        );
        Ok(f.take(length.checked_add(1).context("archive_length")?))
    }

    fn bytes(f: File, length: u64) -> Result<Vec<u8>> {
        let mut bytes = vec![];
        Self::checked_file(f, length)?.read_to_end(&mut bytes)?;
        ensure!(bytes.len() as u64 == length, "archive_length");
        Ok(bytes)
    }

    // A cached ancestor only needs its decoded metadata after the full
    // file has been read again from the locked directory. Keep the extra
    // byte bound from read() to reject growth as well as truncation.
    pub(in crate::review_storage::recovery) fn verify(
        &self,
        hash: &str,
        length: u64,
    ) -> Result<()> {
        let mut file = Self::checked_file(self.dir.file(hash)?, length)?;
        let mut state = digest::Context::new(&SHA256);
        let mut buffer = vec![0_u8; 128 * 1024];
        loop {
            let count = match file.read(&mut buffer) {
                Ok(0) => break,
                Ok(n) => n,
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                Err(e) => return Err(e.into()),
            };
            state.update(&buffer[..count]);
        }
        ensure!(file.limit() == 1, "archive_length");
        ensure!(hex(state.finish()) == hash, "archive_hash");
        Ok(())
    }

    pub(in crate::review_storage::recovery) fn read(
        &self,
        hash: &str,
        length: u64,
    ) -> Result<Vec<u8>> {
        let bytes = Self::bytes(self.dir.file(hash)?, length)?;
        ensure!(sha256_hex(&bytes) == hash, "archive_hash");
        Ok(bytes)
    }

    pub(in crate::review_storage::recovery) fn append(&self, bytes: &[u8]) -> Result<String> {
        let hash = sha256_hex(bytes);
        self.stage(&hash, bytes, None)?;
        ensure!(
            self.read(&hash, bytes.len() as u64)? == bytes,
            "archive_conflict"
        );
        Ok(hash)
    }

    pub(in crate::review_storage::recovery) fn publish(
        &self,
        expected: Option<&[u8]>,
        bytes: &[u8],
        deadline: std::time::Instant,
    ) -> Result<()> {
        self.check()?;
        ensure!(self.head()?.as_deref() == expected, "archive_head_changed");
        self.stage(HEAD, bytes, Some(deadline))?;
        ensure!(
            self.head()?.as_deref() == Some(bytes),
            "archive_head_changed"
        );
        Ok(())
    }

    fn stage(&self, name: &str, bytes: &[u8], deadline: Option<std::time::Instant>) -> Result<()> {
        let replace = deadline.is_some();
        let fd = self.dir.0.as_raw_fd();
        let staging = format!(".incoming-{}", uuid::Uuid::new_v4());
        let src = CString::new(staging.as_str())?;
        let dst = CString::new(name)?;
        let mut file = open_at(
            fd,
            &staging,
            libc::O_WRONLY | libc::O_EXCL | libc::O_CREAT,
            0o600,
        )?;
        let result = (|| -> Result<()> {
            file.write_all(bytes)?;
            file.sync_all()?;
            if let Some(deadline) = deadline {
                ensure!(
                    std::time::Instant::now() < deadline,
                    "backup_window_expired"
                );
            }
            // SAFETY: both single-component names and the anchored directory
            // descriptor remain owned here. Only the head can be replaced.
            let rc = unsafe {
                if replace {
                    libc::renameat(fd, src.as_ptr(), fd, dst.as_ptr())
                } else {
                    libc::linkat(fd, src.as_ptr(), fd, dst.as_ptr(), 0)
                }
            };
            if rc != 0 {
                let err = Error::last_os_error();
                if replace || err.kind() != ErrorKind::AlreadyExists {
                    return Err(err.into());
                }
            }
            Ok(())
        })();
        if result.is_err() || !replace {
            // SAFETY: this name was created by this call with O_EXCL.
            let rc = unsafe { libc::unlinkat(fd, src.as_ptr(), 0) };
            if rc != 0 {
                return Err(Error::last_os_error().into());
            }
        }
        result?;
        self.dir.0.sync_all()?;
        Ok(())
    }
}

#[cfg(test)]
#[test]
fn streamed_ancestors_match_existing_seals_and_reject_a_changed_tail() -> Result<()> {
    use std::io::{Seek, SeekFrom};
    use std::time::Instant;

    let root = tempfile::tempdir()?;
    let folder = root.path().canonicalize()?.join("archive");
    let archive = Locked::open(&folder, true)?;
    // Cross multiple buffer boundaries and finish with an incomplete block.
    let bytes = (0..=255_u8)
        .cycle()
        .take(8 * 1024 * 1024 + 3)
        .collect::<Vec<_>>();
    let size = bytes.len() as u64;
    let start = Instant::now();
    let expected = crate::evidence_spool::sha256_hex(&bytes);
    let previous = start.elapsed();
    let start = Instant::now();
    assert_eq!(sha256_hex(&bytes), expected);
    let current = start.elapsed();
    assert_eq!(archive.append(&bytes)?, expected);
    assert_eq!(archive.read(&expected, size)?, bytes);
    let start = Instant::now();
    archive.verify(&expected, size)?;
    eprintln!(
        "archive bytes={size} legacy_digest_us={} record_digest_us={} streamed_read_digest_us={}",
        previous.as_micros(),
        current.as_micros(),
        start.elapsed().as_micros()
    );
    for wrong in [size - 1, size + 1] {
        assert_eq!(
            archive.verify(&expected, wrong).unwrap_err().to_string(),
            "archive_length"
        );
    }
    let path = folder.join(&expected);
    let alias = folder.join("linked");
    std::fs::hard_link(&path, &alias)?;
    assert!(archive.verify(&expected, size).is_err());
    std::fs::remove_file(alias)?;
    let mut file = File::options().write(true).open(path)?;
    file.seek(SeekFrom::End(-1))?;
    file.write_all(&[bytes[bytes.len() - 1] ^ 1])?;
    assert_eq!(
        archive.verify(&expected, size).unwrap_err().to_string(),
        "archive_hash"
    );
    Ok(())
}
