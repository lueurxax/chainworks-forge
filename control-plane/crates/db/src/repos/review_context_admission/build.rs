use std::sync::OnceLock;

use anyhow::Result;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::{AdmissionError, RuntimeLaneProof};

/// macOS supplies the active CodeDirectory hash for this process, even if its
/// executable has since been replaced at the original path.
#[cfg(target_os = "macos")]
fn process_image() -> Result<String> {
    extern "C" {
        fn csops(pid: libc::pid_t, op: u32, data: *mut libc::c_void, size: usize) -> libc::c_int;
    }
    const CS_OPS_CDHASH: u32 = 5;
    let mut cdhash = [0u8; 20];
    // SAFETY: the kernel writes at most the length of this live mutable buffer.
    let result = unsafe {
        csops(
            std::process::id() as _,
            CS_OPS_CDHASH,
            cdhash.as_mut_ptr().cast(),
            cdhash.len(),
        )
    };
    if result != 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    anyhow::ensure!(cdhash != [0; 20], "missing kernel code identity");
    let mut identity = Sha256::new();
    identity.update(b"chainworks:macos:kernel-cdhash:v1\0");
    identity.update(cdhash);
    Ok(format!("{:x}", identity.finalize()))
}

#[cfg(target_os = "linux")]
fn process_image() -> Result<String> {
    // This kernel descriptor follows the mapped inode across atomic replacement.
    let mut image = std::fs::File::open("/proc/self/exe")?;
    let mut digest = Sha256::new();
    std::io::copy(&mut image, &mut digest)?;
    Ok(format!("{:x}", digest.finalize()))
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn process_image() -> Result<String> {
    anyhow::bail!("review_context_process_image_unavailable")
}

/// The linker UUID and mapped instruction bytes survive Xcode's re-signing.
/// The receipt separately binds the exact signed deployment through csops.
#[cfg(target_os = "macos")]
#[expect(
    deprecated,
    reason = "use the pinned libc 0.2 Mach-O ABI for this isolated dyld inspection"
)]
fn linked_program() -> Result<String> {
    extern "C" {
        fn getsectiondata(
            header: *const libc::mach_header_64,
            segment: *const libc::c_char,
            section: *const libc::c_char,
            size: *mut libc::c_ulong,
        ) -> *const u8;
    }
    // SAFETY: dyld retains the main 64-bit executable and all of its loader-
    // validated load commands and mapped __TEXT sections for the process life.
    let header = unsafe {
        libc::_dyld_get_image_header(0)
            .cast::<libc::mach_header_64>()
            .as_ref()
    }
    .ok_or(AdmissionError::InvalidProof)?;
    anyhow::ensure!(
        header.filetype == 2 && header.magic == 0xfeedfacf,
        "invalid main image"
    );
    let mut commands = unsafe {
        std::slice::from_raw_parts(
            std::ptr::from_ref(header).add(1).cast::<u8>(),
            header.sizeofcmds as usize,
        )
    };
    for _ in 0..header.ncmds {
        anyhow::ensure!(commands.len() >= 8, "truncated load command");
        let kind = u32::from_ne_bytes(commands[..4].try_into()?);
        let len = u32::from_ne_bytes(commands[4..8].try_into()?) as usize;
        anyhow::ensure!((8..=commands.len()).contains(&len), "invalid load command");
        if kind == 0x1b {
            // LC_UUID
            anyhow::ensure!(len == 24, "invalid linker UUID");
            let mut size = 0;
            let code = unsafe {
                getsectiondata(header, c"__TEXT".as_ptr(), c"__text".as_ptr(), &mut size)
            };
            anyhow::ensure!(
                !code.is_null() && size > 0 && size <= isize::MAX as u64,
                "invalid text section"
            );
            let mut digest = Sha256::new();
            digest.update(b"chainworks:mach-o:uuid-text:v1\0");
            digest.update(&commands[8..24]);
            digest.update(unsafe { std::slice::from_raw_parts(code, size as usize) });
            return Ok(format!("{:x}", digest.finalize()));
        }
        commands = &commands[len..];
    }
    Err(AdmissionError::InvalidProof.into())
}

pub(super) fn linked_program_identity() -> Result<&'static str> {
    #[cfg(target_os = "macos")]
    {
        static LINKED: OnceLock<Option<String>> = OnceLock::new();
        LINKED
            .get_or_init(|| linked_program().ok())
            .as_deref()
            .ok_or_else(|| AdmissionError::InvalidProof.into())
    }
    #[cfg(not(target_os = "macos"))]
    executing_build_identity()
}

pub fn executing_build_identity() -> Result<&'static str> {
    static IMAGE: OnceLock<Option<String>> = OnceLock::new();
    IMAGE
        .get_or_init(|| process_image().ok())
        .as_deref()
        .ok_or_else(|| AdmissionError::InvalidProof.into())
}

pub fn compiled_source_fingerprint() -> &'static str {
    env!("CHAINWORKS_REVIEW_CONTEXT_COMPILED_SOURCE")
}

pub fn canonical_gate_profile() -> &'static str {
    env!("CHAINWORKS_REVIEW_CONTEXT_GATE_PROFILE")
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NativeBuild {
    pub source_tree_sha256: String,
    pub shared_build_sha256: String,
    pub process_image: String,
    pub linked_program_sha256: String,
    pub debug_assertions: bool,
}

impl NativeBuild {
    /// The caller records cfg!(debug_assertions) at its own final Rust target.
    pub fn capture(debug_assertions: bool) -> Result<Self> {
        Ok(Self {
            source_tree_sha256: compiled_source_fingerprint().into(),
            shared_build_sha256: env!("CHAINWORKS_REVIEW_CONTEXT_BUILD_ID").into(),
            process_image: executing_build_identity()?.into(),
            linked_program_sha256: linked_program_identity()?.into(),
            debug_assertions,
        })
    }

    pub fn matches_linked_program(&self) -> Result<bool> {
        Ok(self.linked_program_sha256 == linked_program_identity()?)
    }

    pub fn matches_current_compilation(&self) -> bool {
        self.source_tree_sha256 == compiled_source_fingerprint()
            && self.shared_build_sha256 == env!("CHAINWORKS_REVIEW_CONTEXT_BUILD_ID")
    }

    pub fn verify_lanes(&self, lanes: &[RuntimeLaneProof]) -> Result<()> {
        if lanes.is_empty()
            || !super::gate::digest(&self.process_image)
            || !super::gate::digest(&self.shared_build_sha256)
            || !super::gate::digest(&self.linked_program_sha256)
            || !super::gate::digest(&self.source_tree_sha256)
        {
            return Err(AdmissionError::InvalidProof.into());
        }
        let tested = lanes[0]
            .tested_build
            .as_ref()
            .ok_or(AdmissionError::InvalidProof)?;
        if lanes.iter().any(|lane| lane.tested_build.as_ref() != Some(tested))
            || !super::gate::digest(&tested.process_image)
            || !super::gate::digest(&tested.linked_program_sha256)
            || tested.source_tree_sha256 != self.source_tree_sha256
            || tested.shared_build_sha256 != self.shared_build_sha256
            || tested.debug_assertions != self.debug_assertions
        {
            return Err(AdmissionError::InvalidProof.into());
        }
        Ok(())
    }
}
