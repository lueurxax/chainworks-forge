use sha2::{Digest, Sha384};
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

static TEMPORARY_ID: AtomicU64 = AtomicU64::new(0);
const FENCE: &str = include_str!("fence-trigger.sql");

// boundary-no-op: expansion preserves historical SQL bytes and pinned SQLx checksums.
pub fn materialize(db_root: &Path) -> io::Result<()> {
    let sources = db_root.join("migration-sources");
    let manifest = fs::read_to_string(sources.join("sha384.txt"))?;
    for entry in manifest.lines() {
        let (expected, name) = entry.split_once("  ").ok_or_else(|| {
            io::Error::other("migration checksum manifest entry must contain a filename")
        })?;
        let source = fs::read_to_string(sources.join(name))?;
        let sql = expand(&sources, &source)?;
        if format!("{:x}", Sha384::digest(sql.as_bytes())) != expected {
            return Err(io::Error::other(format!(
                "expanded historical migration {name} differs from its pinned SQLx checksum"
            )));
        }
        write_if_changed(&db_root.join("migrations").join(name), sql.as_bytes())?;
    }
    Ok(())
}

fn expand(sources: &Path, source: &str) -> io::Result<String> {
    let mut result = String::new();
    let mut lines = source.split_inclusive('\n');
    while let Some(line) = lines.next() {
        if let Some(fragment) = line.strip_prefix("-- @include ") {
            result.push_str(&fs::read_to_string(sources.join(fragment.trim_end()))?);
        } else if let Some(fence) = line.strip_prefix("-- @fence ") {
            let fields: Vec<_> = fence.split_ascii_whitespace().collect();
            if fields.len() != 3 {
                return Err(io::Error::other(
                    "migration fence needs name, event and table",
                ));
            }
            let predicate = lines.next().ok_or_else(|| {
                io::Error::other("migration fence is missing its original WHERE predicate")
            })?;
            result.push_str(
                &FENCE
                    .replace("{name}", fields[0])
                    .replace("{event}", fields[1])
                    .replace("{table}", fields[2])
                    .replace("{predicate}", predicate.trim_end_matches('\n')),
            );
        } else {
            result.push_str(line);
        }
    }
    Ok(result)
}

fn write_if_changed(path: &Path, bytes: &[u8]) -> io::Result<()> {
    match fs::read(path) {
        Ok(existing) if existing == bytes => return Ok(()),
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    let (temporary, mut file) = loop {
        let temporary = path.with_file_name(format!(
            ".migration-{}-{}",
            std::process::id(),
            TEMPORARY_ID.fetch_add(1, Ordering::Relaxed)
        ));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)
        {
            Ok(file) => break (temporary, file),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    };
    let result = (|| {
        file.write_all(bytes)?;
        file.sync_all()?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            file.set_permissions(fs::Permissions::from_mode(0o644))?;
        }
        drop(file);
        fs::rename(&temporary, path)
    })();
    let _ = fs::remove_file(&temporary);
    result
}
