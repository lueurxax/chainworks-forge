//! Build into a fresh private product directory. Snapshot regular files through
//! pinned directory descriptors before giving the immutable copy to tar.
use super::process::run;
use anyhow::{ensure, Context, Result};
use rustix::fs::{openat, Dir, Mode, OFlags};
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::{self, Read, Seek};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::Path;
use std::process::Stdio;
use std::time::{Duration, UNIX_EPOCH};
use tokio::process::Command;

const LIMIT: u64 = 256 * 1024 * 1024;

fn copy_product(
    dir: &File,
    dest: &Path,
    depth: usize,
    total: &mut u64,
    files: &mut u32,
) -> Result<()> {
    ensure!(depth < 64, "build product directory depth exceeded");
    for entry in Dir::read_from(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        if matches!(name.to_bytes(), b"." | b"..") {
            continue;
        }
        let mut source = File::from(openat(
            dir,
            name,
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK,
            Mode::empty(),
        )?);
        let meta = source.metadata()?;
        let dest = dest.join(std::ffi::OsStr::from_bytes(name.to_bytes()));
        if meta.is_dir() {
            fs::create_dir(&dest)?;
            copy_product(&source, &dest, depth + 1, total, files)?;
        } else {
            ensure!(
                meta.is_file() && meta.nlink() == 1,
                "unsupported build product entry"
            );
            ensure!(
                meta.len() <= LIMIT - *total && *files < 65536,
                "build product exceeds receiver bounds"
            );
            let mut output = File::create_new(&dest)?;
            let n = io::copy(&mut (&mut source).take(meta.len() + 1), &mut output)?;
            ensure!(n == meta.len(), "build product changed during packaging");
            output.set_modified(UNIX_EPOCH)?;
            fs::set_permissions(dest, meta.permissions())?;
            *total += n;
            *files += 1;
        }
    }
    // Snapshot creation times are not part of the product. Give otherwise
    // identical builds identical archive metadata across independent runs.
    File::open(dest)?.set_modified(UNIX_EPOCH)?;
    Ok(())
}

fn private_directory() -> io::Result<tempfile::TempDir> {
    tempfile::Builder::new()
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir()
}

fn verify_source_links(checkout: &Path) -> Result<()> {
    let root = checkout.canonicalize()?;
    let mut directories = vec![root.clone()];
    while let Some(dir) = directories.pop() {
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            let kind = entry.file_type()?;
            if kind.is_dir() {
                directories.push(entry.path());
            } else if kind.is_symlink() {
                ensure!(
                    entry
                        .path()
                        .canonicalize()
                        .context("resolve verified build source link")?
                        .starts_with(&root),
                    "verified build source link leaves the pushed checkout"
                );
            }
        }
    }
    Ok(())
}

fn isolated_command(program: &str, root: &Path) -> Command {
    let mut command = Command::new(program);
    command
        .current_dir(root)
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    for name in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_COMMON_DIR",
        "GIT_INDEX_FILE",
        "GIT_OBJECT_DIRECTORY",
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
        "GIT_NAMESPACE",
    ] {
        command.env_remove(name);
    }
    command
}

async fn checkout_pushed_commit(source: &Path, root: &str, commit: &str) -> Result<()> {
    let git = || {
        let mut command = isolated_command("git", source);
        command
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_ALLOW_PROTOCOL", "file")
            .env("GIT_NO_REPLACE_OBJECTS", "1")
            .args(["-c", "core.hooksPath=/dev/null"]);
        command
    };
    let format = if commit.len() == 64 {
        "--object-format=sha256"
    } else {
        "--object-format=sha1"
    };
    ensure!(
        run(
            git().args(["init", "--quiet", "--template=", format]),
            Duration::from_secs(30)
        )
        .await?
        .status
        .success(),
        "initialize verified build repository"
    );
    // Only the pinned commit and its tree enter the private object store. Checkout
    // and Xcode get their own detached HEAD, index, config and working directory.
    let repo = fs::canonicalize(root).context("locate verified build source repository")?;
    ensure!(
        run(
            git()
                .args([
                    "fetch",
                    "--depth=1",
                    "--no-tags",
                    "--no-recurse-submodules",
                    "--"
                ])
                .arg(&repo)
                .arg(commit),
            Duration::from_secs(120)
        )
        .await?
        .status
        .success(),
        "read the pushed commit into verified build repository"
    );
    ensure!(
        run(
            git().args(["checkout", "--detach", commit]),
            Duration::from_secs(120)
        )
        .await?
        .status
        .success(),
        "verified build checkout of the pushed commit failed"
    );
    Ok(())
}

pub(super) async fn build(
    root: &str,
    commit: &str,
    artifact_root: &Path,
    run_id: domain::ids::RunId,
) -> Result<(String, String, i64)> {
    let build = private_directory()?;
    ensure!(
        super::git::valid_oid(commit),
        "verified build requires a full commit ID"
    );
    let checkout = build.path().join("source");
    fs::create_dir(&checkout)?;
    checkout_pushed_commit(&checkout, root, commit).await?;
    let checked = checkout.clone();
    tokio::task::spawn_blocking(move || verify_source_links(&checked)).await??;
    let products = build.path().join("products");
    fs::create_dir(&products)?;
    let source = File::open(&products)?;
    let status = run(
        isolated_command("xcodebuild", &checkout)
            .arg("build")
            .arg(format!("CONFIGURATION_BUILD_DIR={}", products.display()))
            .arg(format!("OBJROOT={}", build.path().join("obj").display()))
            .arg(format!("SYMROOT={}", build.path().join("sym").display()))
            .arg("CODE_SIGNING_ALLOWED=NO"),
        Duration::from_secs(
            domain::side_effect::EffectKind::BuildArchive.deadline_seconds() as u64,
        ),
    )
    .await
    .context("launch versioned release build")?;
    ensure!(status.status.success(), "current release build failed");
    let snapshot = tokio::task::spawn_blocking(move || {
        let snapshot = private_directory()?;
        let (mut bytes, mut entries) = (0, 0);
        copy_product(&source, snapshot.path(), 0, &mut bytes, &mut entries)?;
        ensure!(bytes > 0, "current release build produced no product bytes");
        Ok::<_, anyhow::Error>(snapshot)
    })
    .await??;
    // This directory belongs to the run's retained release evidence. Temporary
    // checkout/product directories can disappear immediately after settlement.
    fs::create_dir_all(artifact_root)?;
    let owner = tempfile::Builder::new()
        .prefix(&format!("native-archive-{run_id}-"))
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir_in(artifact_root)?;
    let mut output = tempfile::Builder::new()
        .prefix("product-")
        .suffix(".tar")
        .tempfile_in(owner.path())?;
    let status = run(
        Command::new("/usr/bin/tar")
            .arg(if cfg!(target_os = "macos") {
                "--format=gnutar"
            } else {
                "--format=gnu"
            })
            .arg("-C")
            .arg(snapshot.path())
            .args(["-cf", "-", "."])
            .stdout(output.as_file().try_clone()?)
            .stderr(Stdio::piped()),
        Duration::from_secs(120),
    )
    .await?;
    ensure!(
        status.status.success(),
        "current release archive packaging failed"
    );
    let (output, hash, size) = tokio::task::spawn_blocking(move || {
        let size = output.as_file().metadata()?.len();
        ensure!(size <= LIMIT, "archive exceeds receiver limit");
        output.as_file_mut().rewind()?;
        let mut hash = Sha256::new();
        io::copy(output.as_file_mut(), &mut hash)?;
        output.as_file().sync_all()?;
        Ok::<_, anyhow::Error>((output, hash, size))
    })
    .await??;
    let (_, path) = output.keep()?;
    File::open(owner.path())?.sync_all()?;
    File::open(artifact_root)?.sync_all()?;
    let _retained = owner.keep();
    Ok((
        path.to_string_lossy().into_owned(),
        format!("{:x}", hash.finalize()),
        i64::try_from(size)?,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;
    use std::process::Command;

    #[test]
    fn p117_build_snapshot_source_links_resolve_inside_the_pushed_checkout() {
        let temp = tempfile::tempdir().unwrap();
        let checkout = temp.path().join("source");
        fs::create_dir(&checkout).unwrap();
        fs::write(checkout.join("tracked.c"), "tracked").unwrap();
        symlink("tracked.c", checkout.join("source.c")).unwrap();
        verify_source_links(&checkout).unwrap();
        fs::write(temp.path().join("other.c"), "other checkout").unwrap();
        symlink("../other.c", checkout.join("other.c")).unwrap();
        assert!(verify_source_links(&checkout).is_err());
    }

    #[test]
    fn p117_build_snapshot_private_under_shared_tmp_with_permissive_umask() {
        use std::os::unix::fs::PermissionsExt;
        const CHILD: &str = "P117_CHECK_PRIVATE_TMP";
        if std::env::var_os(CHILD).is_some() {
            let dir = private_directory().unwrap();
            assert_eq!(dir.path().parent().unwrap(), std::env::temp_dir());
            assert_eq!(
                dir.path().metadata().unwrap().permissions().mode() & 0o777,
                0o700
            );
            return;
        }
        let shared = tempfile::tempdir().unwrap();
        fs::set_permissions(shared.path(), fs::Permissions::from_mode(0o1777)).unwrap();
        let status = Command::new("/bin/sh")
            .args(["-c", r#"umask 000; exec "$@""#, "child"])
            .arg(std::env::current_exe().unwrap())
            .args(["--exact", "release::verified_build::tests::p117_build_snapshot_private_under_shared_tmp_with_permissive_umask", "--nocapture"])
            .env(CHILD,"1").env("TMPDIR",shared.path()).status().unwrap();
        assert!(status.success());
    }

    #[test]
    fn p117_build_snapshot_stays_with_its_open_product_directory() {
        let temp = tempfile::tempdir().unwrap();
        let product = temp.path().join("product");
        let outside = temp.path().join("other");
        let copy = temp.path().join("copy");
        for path in [&product, &outside, &copy] {
            fs::create_dir(path).unwrap();
        }
        fs::write(product.join("current"), b"current build").unwrap();
        fs::write(outside.join("unrelated"), b"untouched").unwrap();
        let original = File::open(&product).unwrap();
        fs::rename(&product, temp.path().join("original")).unwrap();
        symlink(&outside, &product).unwrap();
        copy_product(&original, &copy, 0, &mut 0, &mut 0).unwrap();
        assert_eq!(fs::read(copy.join("current")).unwrap(), b"current build");
        assert!(!copy.join("unrelated").exists());
        for hard in [false, true] {
            let from = temp.path().join(if hard { "hard" } else { "symbolic" });
            fs::create_dir(&from).unwrap();
            let link = from.join("link");
            if hard {
                fs::hard_link(outside.join("unrelated"), &link).unwrap();
            } else {
                symlink(&outside, &link).unwrap();
            }
            assert!(copy_product(&File::open(from).unwrap(), &copy, 0, &mut 0, &mut 0).is_err());
            assert!(!copy.join("link").exists());
        }
        assert_eq!(fs::read(outside.join("unrelated")).unwrap(), b"untouched");
    }
}
