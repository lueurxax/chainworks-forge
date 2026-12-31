//! Advisory file locks with an explicit end of ownership.
use std::{fs::File, io, ops::Deref, os::fd::AsRawFd};

/// Releases its flock when dropped. Closing the descriptor is not enough: until
/// it execs, a child forked by another thread shares the open file description
/// and keeps the lock held, so the next owner would find it busy.
#[derive(Debug)]
pub struct LockFile(File);

impl LockFile {
    /// Takes `LOCK_EX` or `LOCK_SH` without waiting. A lock held elsewhere is
    /// reported as `WouldBlock`.
    pub fn try_lock(file: File, mode: libc::c_int) -> io::Result<Self> {
        // SAFETY: the descriptor stays open for the whole call.
        if unsafe { libc::flock(file.as_raw_fd(), mode | libc::LOCK_NB) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self(file))
    }
}

impl Deref for LockFile {
    type Target = File;

    fn deref(&self) -> &File {
        &self.0
    }
}

impl Drop for LockFile {
    fn drop(&mut self) {
        // SAFETY: the owned descriptor is closed only after this call.
        unsafe { libc::flock(self.0.as_raw_fd(), libc::LOCK_UN) };
    }
}
