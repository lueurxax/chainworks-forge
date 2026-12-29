//! Shared build-time/runtime fingerprint for native review-context proof.
use anyhow::Result;
use sha2::{Digest, Sha256};
use std::path::Path;

fn add_tree(root: &Path, path: &Path, digest: &mut Sha256, total: &mut u64) -> Result<()> {
    let metadata = std::fs::symlink_metadata(path)
        .map_err(|_| anyhow::anyhow!("review_context_gate_source_unavailable"))?;
    if metadata.file_type().is_symlink() {
        return Err(anyhow::anyhow!("review_context_gate_source_unavailable").into());
    }
    if metadata.is_dir() {
        // Providers and test runs write runtime state under this directory.
        if path.file_name().is_some_and(|name| name == ".chainworks") {
            return Ok(());
        }
        let mut children = std::fs::read_dir(path)?.collect::<std::io::Result<Vec<_>>>()?;
        children.sort_by_key(|entry| entry.file_name());
        for entry in children {
            // These are generated caches/build products, not gate source.
            // Managed Cargo targets live outside the source checkout as well.
            if matches!(
                entry.file_name().to_str(),
                Some(
                    "__pycache__"
                        | "target"
                        | "node_modules"
                        | ".pytest_cache"
                        | ".mypy_cache"
                        | ".ruff_cache"
                        | ".DS_Store"
                )
            ) {
                continue;
            }
            add_tree(root, &entry.path(), digest, total)?;
        }
    } else if metadata.is_file() {
        // Keep the shared build independent of the retired SQL archive.
        if path.extension().is_some_and(|ext| ext == "sql")
            && (path.parent() == Some(root.join("control-plane/crates/db/migrations").as_path())
                || path.parent() == Some(root.join("control-plane/crates/db/historical-migrations").as_path()))
        {
            return Ok(());
        }
        *total = total
            .checked_add(metadata.len())
            .ok_or(anyhow::anyhow!("review_context_gate_source_unavailable"))?;
        if *total > 128 * 1024 * 1024 || metadata.len() > 16 * 1024 * 1024 {
            return Err(anyhow::anyhow!("review_context_gate_source_unavailable").into());
        }
        let relative = path
            .strip_prefix(root)
            .map_err(|_| anyhow::anyhow!("review_context_gate_source_unavailable"))?
            .to_string_lossy();
        digest.update((relative.len() as u64).to_le_bytes());
        digest.update(relative.as_bytes());
        digest.update(metadata.len().to_le_bytes());
        digest.update(std::fs::read(path)?);
    } else {
        return Err(anyhow::anyhow!("review_context_gate_source_unavailable").into());
    }
    Ok(())
}

pub fn source_fingerprint(root: &Path) -> Result<String> {
    let mut digest = Sha256::new();
    let mut total = 0;
    for relative in [
        "control-plane/Cargo.toml",
        "control-plane/Cargo.lock",
        "control-plane/crates",
        "scripts",
        "examples",
        "docs/reference",
        // boundary-no-op: wavead-ad1 relocate rollout contracts to control-plane/contracts/rollout
        "control-plane/contracts/rollout/review-context",
    ] {
        add_tree(root, &root.join(relative), &mut digest, &mut total)?;
    }
    Ok(format!("{:x}", digest.finalize()))
}
