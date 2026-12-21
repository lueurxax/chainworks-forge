use anyhow::{ensure, Result};
use domain::ids::AgentExecutionId;
use serde::Serialize;
use std::os::fd::BorrowedFd;
use std::path::PathBuf;

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct SourceProcessIdentity {
    pub pid: u32,
    pub uid: u32,
    pub parent_pid: u32,
    pub process_group_id: u32,
    pub start_seconds: u64,
    pub start_micros: u64,
    pub executable: PathBuf,
}

#[cfg(target_os = "macos")]
mod platform {
    use super::*;
    use std::{ffi::CStr, mem::size_of, os::fd::AsRawFd};
    pub fn identity(pid: u32) -> Result<SourceProcessIdentity> {
        ensure!(pid > 1 && pid <= i32::MAX as u32, "invalid_source_pid");
        fn info(pid: u32) -> Result<libc::proc_bsdinfo> {
            let mut out = std::mem::MaybeUninit::<libc::proc_bsdinfo>::zeroed();
            let size = size_of::<libc::proc_bsdinfo>() as i32;
            ensure!(
                unsafe {
                    libc::proc_pidinfo(
                        pid as i32,
                        libc::PROC_PIDTBSDINFO,
                        0,
                        out.as_mut_ptr().cast(),
                        size,
                    )
                } == size,
                "source_native_identity_unavailable"
            );
            Ok(unsafe { out.assume_init() })
        }
        let before = info(pid)?;
        let mut path = [0u8; 4096];
        let length = unsafe { libc::proc_pidpath(pid as i32, path.as_mut_ptr().cast(), 4096) };
        ensure!(
            length > 0 && length < 4096,
            "source_native_path_unavailable"
        );
        let after = info(pid)?;
        ensure!(
            after.pbi_status != libc::SZOMB
                && after.pbi_pid == pid
                && after.pbi_uid == after.pbi_ruid
                && after.pbi_uid == before.pbi_uid
                && after.pbi_ppid == before.pbi_ppid
                && after.pbi_start_tvsec == before.pbi_start_tvsec
                && after.pbi_start_tvusec == before.pbi_start_tvusec,
            "source_native_process_changed"
        );
        Ok(SourceProcessIdentity {
            pid,
            uid: after.pbi_uid,
            parent_pid: after.pbi_ppid,
            process_group_id: after.pbi_pgid,
            start_seconds: after.pbi_start_tvsec,
            start_micros: after.pbi_start_tvusec,
            executable: CStr::from_bytes_until_nul(&path)?.to_str()?.into(),
        })
    }

    pub fn verify_peer(
        fd: BorrowedFd<'_>,
        root: &SourceProcessIdentity,
        label: AgentExecutionId,
    ) -> Result<SourceProcessIdentity> {
        // LOCAL_PEERTOKEN carries the connecting task's pidversion, unlike LOCAL_PEERPID alone.
        unsafe extern "C" {
            fn proc_pidpath_audittoken(
                token: *mut [u32; 8],
                buf: *mut libc::c_void,
                size: u32,
            ) -> i32;
        }
        let mut token = [0u32; 8];
        let mut len = size_of::<[u32; 8]>() as libc::socklen_t;
        ensure!(
            unsafe {
                libc::getsockopt(
                    fd.as_raw_fd(),
                    0,
                    libc::LOCAL_PEERTOKEN,
                    token.as_mut_ptr().cast(),
                    &mut len,
                )
            } == 0
                && len as usize == size_of::<[u32; 8]>()
                && token[1] == root.uid,
            "source_peer_token_unavailable"
        );
        let path_for_token = |mut token: [u32; 8]| -> Result<PathBuf> {
            let mut path = [0u8; 4096];
            ensure!(
                unsafe { proc_pidpath_audittoken(&mut token, path.as_mut_ptr().cast(), 4096) } > 0,
                "source_peer_lifetime_changed"
            );
            Ok(CStr::from_bytes_until_nul(&path)?.to_str()?.into())
        };
        let peer = identity(token[5])?;
        ensure!(
            path_for_token(token)? == peer.executable,
            "source_peer_executable_changed"
        );
        let mut lineage = vec![peer.clone()];
        loop {
            let process = lineage.last().unwrap();
            ensure!(
                process.uid == root.uid
                    && crate::p114_lifetime::contains_process(label, process.pid as i32)
                        == Some(true),
                "source_peer_label_mismatch"
            );
            if process.pid == root.pid {
                ensure!(process == root, "source_peer_root_changed");
                break;
            }
            ensure!(
                lineage.len() < 64 && process.parent_pid > 1,
                "source_peer_ancestry_missing"
            );
            lineage.push(identity(process.parent_pid)?);
        }
        for process in lineage.iter().rev() {
            ensure!(
                identity(process.pid)? == *process,
                "source_peer_ancestry_changed"
            );
        }
        ensure!(
            path_for_token(token)? == peer.executable,
            "source_peer_lifetime_changed"
        );
        Ok(peer)
    }
}
#[cfg(target_os = "macos")]
pub(super) use platform::{identity, verify_peer};
#[cfg(not(target_os = "macos"))]
pub(super) fn identity(_: u32) -> Result<SourceProcessIdentity> {
    anyhow::bail!("source_native_unsupported")
}
#[cfg(not(target_os = "macos"))]
pub(super) fn verify_peer(
    _: BorrowedFd<'_>,
    _: &SourceProcessIdentity,
    _: AgentExecutionId,
) -> Result<SourceProcessIdentity> {
    anyhow::bail!("source_native_unsupported")
}

#[cfg(target_os = "macos")]
pub(super) fn terminate_members(label: AgentExecutionId) -> Result<()> {
    unsafe extern "C" {
        fn chainworks_source_task_token(pid: i32, token: *mut [u32; 8]) -> bool;
        fn proc_signal_with_audittoken(token: *mut [u32; 8], signal: i32) -> i32;
    }
    let uid = unsafe { libc::geteuid() };
    let members = crate::p114_lifetime::label_members(label, uid)
        .ok_or_else(|| anyhow::anyhow!("source_drain_inventory_unavailable"))?;
    ensure!(!members.is_empty(), "source_drain_inventory_inconclusive");
    let mut unconfirmed = 0;
    for pid in members {
        let mut token = [0; 8];
        if !unsafe { chainworks_source_task_token(pid, &mut token) }
            || token[1] != uid
            || crate::p114_lifetime::contains_process(label, pid) != Some(true)
            || unsafe { proc_signal_with_audittoken(&mut token, libc::SIGKILL) } != 0
        {
            unconfirmed += 1;
        }
    }
    ensure!(
        unconfirmed == 0,
        "source_drain_signal_unconfirmed ({unconfirmed} members)"
    );
    Ok(())
}
#[cfg(not(target_os = "macos"))]
pub(super) fn terminate_members(_: AgentExecutionId) -> Result<()> {
    anyhow::bail!("source_drain_native_unsupported")
}
