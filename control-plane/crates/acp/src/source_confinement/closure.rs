use super::runtime::{checked_file, SealedFile};
use anyhow::{bail, ensure, Context, Result};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::Read,
    os::unix::{ffi::OsStrExt, fs::MetadataExt},
    path::{Path, PathBuf},
    process::Command,
    sync::OnceLock,
};

/// This closed bootstrap admits standard Apple platform dependencies only. No package
/// resolver or provider-selected command is ever invoked while inspecting code.
pub(super) fn check_native(file: &SealedFile) -> Result<()> {
    let mut magic = [0; 4];
    checked_file(&file.path, 1024 * 1024 * 1024)?.read_exact(&mut magic)?;
    ensure!(
        matches!(
            magic,
            [0xcf, 0xfa, 0xed, 0xfe] | [0xca, 0xfe, 0xba, 0xbe] | [0xca, 0xfe, 0xba, 0xbf]
        ),
        "source_runtime_not_macho"
    );
    let result = Command::new("/usr/bin/otool")
        .args(["-arch", "all", "-l"])
        .arg(&file.path)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .output()?;
    ensure!(result.status.success(), "source_runtime_inspection_failed");
    let info = std::str::from_utf8(&result.stdout)?;
    let mut required = 0;
    for block in info.split("Load command ").skip(1) {
        let cmd = block
            .lines()
            .map(str::trim)
            .find_map(|s| s.strip_prefix("cmd "))
            .context("source_invalid_macho_command")?;
        match cmd {
            "LC_LOAD_DYLIB"
            | "LC_LOAD_WEAK_DYLIB"
            | "LC_REEXPORT_DYLIB"
            | "LC_LOAD_UPWARD_DYLIB"
            | "LC_LAZY_LOAD_DYLIB"
            | "LC_LOAD_DYLINKER" => {
                let name = block
                    .lines()
                    .map(str::trim)
                    .find_map(|s| s.strip_prefix("name "))
                    .and_then(|s| s.rsplit_once(" (offset ").map(|(name, _)| name))
                    .context("source_invalid_macho_dependency")?;
                let path = Path::new(name);
                ensure!(
                    (path.starts_with("/usr/lib")
                        || path.starts_with("/System/Library/Frameworks")
                        || path.starts_with("/System/Library/PrivateFrameworks"))
                        && path.components().all(|c| matches!(
                            c,
                            std::path::Component::RootDir | std::path::Component::Normal(_)
                        )),
                    "source_unsupported_runtime_dependency"
                );
                required += 1;
            }
            "LC_RPATH" | "LC_DYLD_ENVIRONMENT" | "LC_FILESET_ENTRY" => {
                bail!("source_runtime_search_path_unsupported")
            }
            _ => {}
        }
    }
    ensure!(required > 0, "source_runtime_missing_system_dependency");
    file.verify()
}
const FRAMEWORK: &str =
    "/Library/Developer/CommandLineTools/Library/Frameworks/Python3.framework/Versions/3.9";
pub(super) fn python_binary() -> PathBuf {
    Path::new(FRAMEWORK).join("Resources/Python.app/Contents/MacOS/Python")
}
pub(super) fn python_library() -> PathBuf {
    Path::new(FRAMEWORK).join("Python3")
}
pub(super) fn stdlib() -> PathBuf {
    Path::new(FRAMEWORK).join("lib/python3.9")
}

fn immutable(path: &Path) -> Result<()> {
    let m = fs::symlink_metadata(path)?;
    let name = std::ffi::CString::new(path.as_os_str().as_bytes())?;
    ensure!(
        m.uid() == 0
            && m.mode() & 0o022 == 0
            && !m.is_symlink()
            && unsafe { libc::access(name.as_ptr(), libc::W_OK) } != 0,
        "source_python_dependency_mutable"
    );
    Ok(())
}

type DependencyIdentity = (u64, u64, u64, i64, i64);
fn dependency_identity(info: &fs::Metadata) -> DependencyIdentity {
    (
        info.dev(),
        info.ino(),
        info.len(),
        info.ctime(),
        info.ctime_nsec(),
    )
}

struct PythonInventory {
    digest: String,
    files: Vec<(PathBuf, DependencyIdentity)>,
}
impl PythonInventory {
    fn verify(&self) -> Result<()> {
        for (file, identity) in &self.files {
            ensure!(
                dependency_identity(&fs::symlink_metadata(file)?) == *identity,
                "source_python_installation_changed"
            );
        }
        Ok(())
    }
}
static PYTHON_INVENTORY: OnceLock<PythonInventory> = OnceLock::new();
pub(super) fn verify_python_closure() -> Result<()> {
    PYTHON_INVENTORY
        .get()
        .context("missing Python installation")?
        .verify()
}
pub(super) fn python_closure() -> Result<String> {
    if let Some(inventory) = PYTHON_INVENTORY.get() {
        inventory.verify()?;
        return Ok(inventory.digest.clone());
    }
    let bin = python_binary();
    for ancestor in bin.ancestors() {
        immutable(ancestor)?;
    }
    for ancestor in stdlib().ancestors() {
        immutable(ancestor)?;
    }
    let mut tree = vec![stdlib(), bin, python_library()];
    let mut hash = Sha256::new();
    let mut files = Vec::new();
    while let Some(file) = tree.pop() {
        let info = fs::symlink_metadata(&file)?;
        files.push((file.clone(), dependency_identity(&info)));
        if info.is_symlink() {
            ensure!(info.uid() == 0, "source_python_alias_mutable");
            let dest = file.canonicalize()?;
            ensure!(
                dest.starts_with(Path::new(FRAMEWORK)),
                "source_python_alias_outside_closure"
            );
            hash.update(dest.as_os_str().as_bytes());
            continue;
        }
        immutable(&file)?;
        hash.update(file.as_os_str().as_bytes());
        if info.is_file() {
            hash.update(Sha256::digest(fs::read(file)?));
        } else {
            ensure!(info.is_dir(), "source_python_special_dependency");
            let mut children = fs::read_dir(file)?
                .map(|e| e.map(|e| e.path()))
                .collect::<std::io::Result<Vec<_>>>()?;
            children.sort();
            tree.extend(children);
        }
    }
    let candidate = PythonInventory {
        digest: format!("{:x}", hash.finalize()),
        files,
    };
    candidate.verify()?;
    let inventory = PYTHON_INVENTORY.get_or_init(|| candidate);
    inventory.verify()?;
    Ok(inventory.digest.clone())
}
