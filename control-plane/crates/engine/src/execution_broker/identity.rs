use anyhow::{ensure, Result};
use std::os::fd::BorrowedFd;

#[cfg(target_os = "macos")]
pub(super) fn own_token() -> Result<[u32; 8]> {
    let mut token = [0u32; 8];
    let mut count = 8;
    // TASK_AUDIT_TOKEN from mach/task_info.h. The server queries only itself.
    #[allow(deprecated)]
    let status = unsafe {
        libc::task_info(
            libc::mach_task_self(),
            15,
            token.as_mut_ptr().cast(),
            &mut count,
        )
    };
    ensure!(
        status == 0
            && count == 8
            && token[5] == std::process::id()
            && token[1] == unsafe { libc::geteuid() },
        "source_controller_identity_unavailable"
    );
    Ok(token)
}

#[cfg(target_os = "macos")]
pub(super) fn verify_server(fd: BorrowedFd<'_>, expected: &[u32; 8]) -> Result<()> {
    use std::{mem::size_of_val, os::fd::AsRawFd};
    let mut actual = [0u32; 8];
    let mut size = size_of_val(&actual) as libc::socklen_t;
    let status = unsafe {
        libc::getsockopt(
            fd.as_raw_fd(),
            0,
            libc::LOCAL_PEERTOKEN,
            actual.as_mut_ptr().cast(),
            &mut size,
        )
    };
    ensure!(
        status == 0 && size as usize == size_of_val(&actual) && &actual == expected,
        "source_controller_peer_changed"
    );
    Ok(())
}

#[cfg(not(target_os = "macos"))]
pub(super) fn own_token() -> Result<[u32; 8]> {
    anyhow::bail!("source_native_unsupported")
}
#[cfg(not(target_os = "macos"))]
pub(super) fn verify_server(_: BorrowedFd<'_>, _: &[u32; 8]) -> Result<()> {
    anyhow::bail!("source_native_unsupported")
}

#[cfg(target_os = "macos")]
pub fn current_controller_identity() -> Result<db::repos::execution_source_scopes::ProcessIdentity>
{
    use std::{
        ffi::CStr,
        mem::{size_of, MaybeUninit},
    };
    let pid = std::process::id() as i32;
    let mut bsd = MaybeUninit::<libc::proc_bsdinfo>::zeroed();
    let size = size_of::<libc::proc_bsdinfo>() as i32;
    ensure!(
        unsafe {
            libc::proc_pidinfo(
                pid,
                libc::PROC_PIDTBSDINFO,
                0,
                bsd.as_mut_ptr().cast(),
                size,
            )
        } == size,
        "source_controller_unavailable"
    );
    let bsd = unsafe { bsd.assume_init() };
    let mut path = [0u8; 4096];
    ensure!(
        unsafe { libc::proc_pidpath(pid, path.as_mut_ptr().cast(), 4096) } > 0,
        "source_controller_path_unavailable"
    );
    Ok(db::repos::execution_source_scopes::ProcessIdentity {
        pid: bsd.pbi_pid,
        uid: bsd.pbi_uid,
        parent_pid: bsd.pbi_ppid,
        process_group_id: bsd.pbi_pgid,
        start_seconds: bsd.pbi_start_tvsec,
        start_micros: bsd.pbi_start_tvusec,
        executable: CStr::from_bytes_until_nul(&path)?.to_str()?.into(),
    })
}
#[cfg(not(target_os = "macos"))]
pub fn current_controller_identity() -> Result<db::repos::execution_source_scopes::ProcessIdentity>
{
    anyhow::bail!("source_native_unsupported")
}
