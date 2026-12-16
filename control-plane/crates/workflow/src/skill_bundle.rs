use anyhow::{anyhow, bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::ffi::CString;
use std::fs::{File, Metadata};
use std::io::{self, Read};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path};

pub(crate) const MAX_SKILL_BYTES: u64 = 65_536;
const MAX_SKILL_BODY_LINES: usize = 500;
const DIR_OPEN_FLAGS: libc::c_int =
    libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK;
const FILE_OPEN_FLAGS: libc::c_int =
    libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct EmbeddedSkillBundle {
    pub source_encoding: String,
    pub skill_md: String,
    pub skill_bundle_sha256: String,
}

#[derive(Debug)]
pub(crate) struct LoadedSkillBundle {
    pub embedded: EmbeddedSkillBundle,
    pub body: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
struct SkillFrontmatter {
    name: String,
    description: String,
    #[serde(default)]
    compatibility: Option<String>,
    #[serde(default)]
    metadata: BTreeMap<String, String>,
}

pub(crate) fn load_skill_bundle(
    catalog_base: &Path,
    relative_path: &str,
) -> Result<LoadedSkillBundle> {
    load_skill_bundle_with_hook(catalog_base, relative_path, || {})
}

fn expected_skill_name(relative_path: &str) -> Result<&str> {
    validate_relative_path(relative_path)?;
    Path::new(relative_path)
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| anyhow!("external skill path must end in a UTF-8 directory name"))
}

fn load_skill_bundle_with_hook<F: FnOnce()>(
    catalog_base: &Path,
    relative_path: &str,
    after_file_open: F,
) -> Result<LoadedSkillBundle> {
    let expected_name = expected_skill_name(relative_path)?;
    let dir = open_bundle_directory(catalog_base, relative_path)?;

    let before_entries = enumerate_directory(dir.as_raw_fd())?;
    ensure!(
        before_entries == [b"SKILL.md".to_vec()],
        "external skill bundle must contain exactly one regular SKILL.md entry"
    );

    let mut file = File::from(openat_flags(dir.as_raw_fd(), b"SKILL.md", FILE_OPEN_FLAGS)?);
    after_file_open();
    let before = file.metadata().context("reading SKILL.md metadata")?;
    ensure!(before.is_file(), "SKILL.md must be a regular file");
    ensure!(
        before.len() <= MAX_SKILL_BYTES,
        "SKILL.md exceeds {MAX_SKILL_BYTES} bytes"
    );

    let mut bytes = Vec::with_capacity(before.len() as usize);
    (&mut file)
        .take(MAX_SKILL_BYTES + 1)
        .read_to_end(&mut bytes)
        .context("reading bounded SKILL.md bytes")?;
    ensure!(
        bytes.len() as u64 <= MAX_SKILL_BYTES,
        "SKILL.md exceeds {MAX_SKILL_BYTES} bytes"
    );
    ensure!(
        bytes.len() as u64 == before.len(),
        "SKILL.md changed size while it was being read"
    );

    let after = file.metadata().context("re-reading SKILL.md metadata")?;
    ensure!(
        metadata_identity(&before) == metadata_identity(&after),
        "SKILL.md changed while it was being read"
    );
    ensure!(
        enumerate_directory(dir.as_raw_fd())? == before_entries,
        "external skill bundle entries changed while SKILL.md was read"
    );
    let rebound_dir = open_bundle_directory(catalog_base, relative_path)
        .context("revalidating external skill bundle path")?;
    ensure!(
        descriptor_identity(dir.as_raw_fd())? == descriptor_identity(rebound_dir.as_raw_fd())?,
        "external skill bundle path changed while SKILL.md was read"
    );
    ensure!(
        enumerate_directory(rebound_dir.as_raw_fd())? == before_entries,
        "external skill bundle entries changed while SKILL.md was read"
    );
    let rebound_file = File::from(
        openat_flags(rebound_dir.as_raw_fd(), b"SKILL.md", FILE_OPEN_FLAGS)
            .context("revalidating SKILL.md path")?,
    );
    let rebound_meta = rebound_file
        .metadata()
        .context("revalidating SKILL.md metadata")?;
    ensure!(
        metadata_identity(&after) == metadata_identity(&rebound_meta),
        "SKILL.md path changed while it was being read"
    );

    let skill_md = String::from_utf8(bytes).context("SKILL.md must be valid UTF-8")?;
    let body = parse_and_validate_skill_document(&skill_md, expected_name)?;
    let skill_bundle_sha256 = format!("{:x}", Sha256::digest(skill_md.as_bytes()));
    Ok(LoadedSkillBundle {
        embedded: EmbeddedSkillBundle {
            source_encoding: "utf-8".into(),
            skill_md,
            skill_bundle_sha256,
        },
        body,
    })
}

pub(crate) fn validate_embedded_skill_bundle(
    bundle: &EmbeddedSkillBundle,
    relative_path: &str,
) -> Result<String> {
    let expected_name = expected_skill_name(relative_path)?;
    ensure!(
        bundle.source_encoding == "utf-8",
        "embedded skill source_encoding must be utf-8"
    );
    ensure!(
        bundle.skill_md.len() as u64 <= MAX_SKILL_BYTES,
        "embedded SKILL.md exceeds {MAX_SKILL_BYTES} bytes"
    );
    let actual_hash = format!("{:x}", Sha256::digest(bundle.skill_md.as_bytes()));
    ensure!(
        bundle.skill_bundle_sha256 == actual_hash,
        "embedded skill bundle digest mismatch"
    );
    parse_and_validate_skill_document(&bundle.skill_md, expected_name)
}

fn parse_and_validate_skill_document(content: &str, expected_name: &str) -> Result<String> {
    let mut lines = content.split_inclusive('\n');
    let first = lines.next().ok_or_else(|| anyhow!("SKILL.md is empty"))?;
    let mut offset = first.len();
    ensure!(
        first.trim_end_matches(['\r', '\n']) == "---",
        "SKILL.md must start with YAML frontmatter"
    );

    let (mut frontmatter, mut closed) = (String::new(), false);
    for line in lines {
        offset += line.len();
        if line.trim_end_matches(['\r', '\n']) == "---" {
            closed = true;
            break;
        }
        frontmatter.push_str(line);
    }
    ensure!(closed, "SKILL.md frontmatter is not closed");

    let fm: SkillFrontmatter =
        serde_yaml::from_str(&frontmatter).context("parsing SKILL.md frontmatter")?;
    validate_skill_name(&fm.name)?;
    ensure!(
        fm.name == expected_name,
        "SKILL.md name '{}' must match bundle directory '{expected_name}'",
        fm.name
    );
    let desc_len = fm.description.trim().chars().count();
    ensure!(
        (1..=1024).contains(&desc_len),
        "SKILL.md description must contain 1..=1024 characters"
    );
    ensure!(
        fm.compatibility
            .as_ref()
            .is_none_or(|v| v.chars().count() <= 500),
        "SKILL.md compatibility exceeds 500 characters"
    );
    let _ = fm.metadata;

    let body = &content[offset..];
    ensure!(!body.trim().is_empty(), "SKILL.md body must not be empty");
    ensure!(
        body.lines().count() <= MAX_SKILL_BODY_LINES,
        "SKILL.md body exceeds {MAX_SKILL_BODY_LINES} lines"
    );
    Ok(body.to_string())
}

fn validate_skill_name(name: &str) -> Result<()> {
    let b = name.as_bytes();
    ensure!(
        (1..=64).contains(&b.len()),
        "SKILL.md name must contain 1..=64 ASCII characters"
    );
    ensure!(
        b[0] != b'-' && b[b.len() - 1] != b'-' && !name.contains("--"),
        "SKILL.md name must use single, non-edge hyphens"
    );
    ensure!(
        b.iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'-'),
        "SKILL.md name must use lowercase ASCII letters, digits, and hyphens"
    );
    Ok(())
}

fn validate_relative_path(path: &str) -> Result<()> {
    let path = Path::new(path);
    ensure!(
        !path.as_os_str().is_empty() && !path.is_absolute(),
        "external skill path must be a non-empty relative path"
    );
    ensure!(
        path.components().all(|c| matches!(c, Component::Normal(_))),
        "external skill path may not contain '.', '..', or root components"
    );
    Ok(())
}

fn open_directory(path: &Path) -> io::Result<OwnedFd> {
    let c = CString::new(path.as_os_str().as_bytes())
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
    owned_fd(unsafe {
        libc::open(
            c.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    })
}

fn open_bundle_directory(catalog_base: &Path, relative_path: &str) -> Result<OwnedFd> {
    let mut dir = open_directory_tree(catalog_base)?;
    for component in Path::new(relative_path).components() {
        let Component::Normal(name) = component else {
            bail!("external skill path contains an invalid component");
        };
        dir = openat_flags(dir.as_raw_fd(), name.as_bytes(), DIR_OPEN_FLAGS)
            .with_context(|| format!("opening external skill path component {:?}", name))?;
    }
    Ok(dir)
}

fn open_directory_tree(path: &Path) -> Result<OwnedFd> {
    let mut dir = open_directory(Path::new(if path.is_absolute() { "/" } else { "." }))?;
    for component in path.components() {
        match component {
            Component::RootDir | Component::CurDir => {}
            Component::Normal(name) => {
                dir = openat_flags(dir.as_raw_fd(), name.as_bytes(), DIR_OPEN_FLAGS).with_context(
                    || format!("opening agent catalog parent component {:?}", name),
                )?;
            }
            Component::ParentDir => {
                dir = openat_flags(dir.as_raw_fd(), b"..", DIR_OPEN_FLAGS).context(
                    "opening agent catalog parent component '..' without following symlinks",
                )?;
            }
            Component::Prefix(_) => {
                bail!("agent catalog parent must not contain platform-prefix components");
            }
        }
    }
    Ok(dir)
}

fn openat_flags(parent: RawFd, name: &[u8], flags: libc::c_int) -> io::Result<OwnedFd> {
    let c = CString::new(name).map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
    owned_fd(unsafe { libc::openat(parent, c.as_ptr(), flags) })
}

fn owned_fd(fd: RawFd) -> io::Result<OwnedFd> {
    if fd < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(unsafe { OwnedFd::from_raw_fd(fd) })
    }
}

fn enumerate_directory(fd: RawFd) -> io::Result<Vec<Vec<u8>>> {
    let stream_fd = openat_flags(fd, b".", DIR_OPEN_FLAGS)?;
    let raw_stream_fd = std::os::fd::IntoRawFd::into_raw_fd(stream_fd);
    let directory = unsafe { libc::fdopendir(raw_stream_fd) };
    if directory.is_null() {
        unsafe { libc::close(raw_stream_fd) };
        return Err(io::Error::last_os_error());
    }
    let mut names = Vec::new();
    loop {
        let entry = unsafe { libc::readdir(directory) };
        if entry.is_null() {
            break;
        }
        let bytes = unsafe {
            let start = (*entry).d_name.as_ptr() as *const u8;
            let mut len = 0usize;
            while *start.add(len) != 0 {
                len += 1;
            }
            std::slice::from_raw_parts(start, len).to_vec()
        };
        if bytes != b"." && bytes != b".." {
            names.push(bytes);
        }
    }
    unsafe { libc::closedir(directory) };
    names.sort();
    Ok(names)
}

fn metadata_identity(m: &Metadata) -> (u64, u64, u64, i64, i64) {
    (m.dev(), m.ino(), m.len(), m.mtime(), m.mtime_nsec())
}

fn descriptor_identity(fd: RawFd) -> io::Result<(u64, u64, u32)> {
    let mut stat = std::mem::MaybeUninit::<libc::stat>::uninit();
    if unsafe { libc::fstat(fd, stat.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let s = unsafe { stat.assume_init() };
    Ok((s.st_dev as u64, s.st_ino as u64, s.st_mode as u32))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static TEST_COUNTER: AtomicUsize = AtomicUsize::new(0);

    struct TestDir(std::path::PathBuf);

    impl TestDir {
        fn new() -> Self {
            let p = std::env::temp_dir().join(format!(
                "chainworks_skill_bundle_unit_{}_{}",
                std::process::id(),
                TEST_COUNTER.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir_all(&p).unwrap();
            Self(fs::canonicalize(p).unwrap())
        }

        fn write_skill(&self, root: &str, body: &str) {
            let dir = self.0.join(root).join("test-skill");
            fs::create_dir_all(&dir).unwrap();
            fs::write(
                dir.join("SKILL.md"),
                format!("---\nname: test-skill\ndescription: Stable test skill.\n---\n{body}\n"),
            )
            .unwrap();
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn final_entry_rename_swap_fails_closed() {
        let root = TestDir::new();
        root.write_skill("skills", "original bytes");
        let dir = root.0.join("skills/test-skill");
        let res = load_skill_bundle_with_hook(&root.0, "skills/test-skill", || {
            fs::rename(dir.join("SKILL.md"), dir.join("SKILL.old")).unwrap();
            fs::write(
                dir.join("SKILL.md"),
                "---\nname: test-skill\ndescription: Replacement skill.\n---\nreplacement bytes\n",
            )
            .unwrap();
            fs::remove_file(dir.join("SKILL.old")).unwrap();
        });
        assert!(res.is_err(), "renamed final entry must fail closed");
    }

    #[cfg(unix)]
    #[test]
    fn intermediate_directory_symlink_swap_fails_closed() {
        use std::os::unix::fs::symlink;
        let root = TestDir::new();
        root.write_skill("skills", "original bytes");
        root.write_skill("outside", "outside bytes");
        let (skills, orig, outside) = (
            root.0.join("skills"),
            root.0.join("skills-original"),
            root.0.join("outside"),
        );
        let res = load_skill_bundle_with_hook(&root.0, "skills/test-skill", || {
            fs::rename(&skills, &orig).unwrap();
            symlink(&outside, &skills).unwrap();
        });
        assert!(
            res.is_err(),
            "swapped intermediate directory must fail closed"
        );
    }

    #[cfg(unix)]
    #[test]
    fn catalog_parent_symlink_is_rejected_without_following() {
        use std::os::unix::fs::symlink;
        let root = TestDir::new();
        root.write_skill("real-catalog/skills", "original bytes");
        let alias = root.0.join("catalog-alias");
        symlink(root.0.join("real-catalog"), &alias).unwrap();
        assert!(
            load_skill_bundle(&alias, "skills/test-skill").is_err(),
            "catalog parent symlink must fail closed"
        );
    }
}
