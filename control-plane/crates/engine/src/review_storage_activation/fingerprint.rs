use anyhow::Result;
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

pub fn digest_file(path: &Path) -> Result<String> {
    use std::io::Read;
    let mut file = std::fs::File::open(path)?;
    let mut digest = Sha256::new();
    let mut buffer = [0; 65536];
    loop {
        let length = file.read(&mut buffer)?;
        if length == 0 {
            break;
        }
        digest.update(&buffer[..length]);
    }
    Ok(format!("{:x}", digest.finalize()))
}

pub fn source_fingerprint(root: &Path) -> Result<String> {
    fn collect(root: &Path, path: &Path, paths: &mut Vec<PathBuf>) -> Result<()> {
        for entry in std::fs::read_dir(path)? {
            let entry = entry?;
            let path = entry.path();
            let metadata = entry.file_type()?;
            // Only historical SQL files are inert. Native definitions and the
            // live P083 invariant queries remain bound to the executable.
            if path.extension().is_some_and(|ext| ext == "sql")
                && (path.parent() == Some(root.join("control-plane/crates/db/migrations").as_path())
                    || path.parent() == Some(root.join("control-plane/crates/db/historical-migrations").as_path()))
            {
                continue;
            }
            if metadata.is_symlink() {
                continue;
            }
            if metadata.is_dir() {
                if matches!(
                    entry.file_name().to_str(),
                    Some("target" | ".git" | "__pycache__" | ".chainworks")
                ) {
                    continue;
                }
                collect(root, &path, paths)?;
            } else if path
                .extension()
                .and_then(|v| v.to_str())
                .is_some_and(|v| matches!(v, "rs" | "c" | "h" | "sql" | "toml" | "lock"))
                || (path.starts_with(root.join("control-plane"))
                    && path.extension().and_then(|v| v.to_str()).is_some_and(|v| matches!(v, "py" | "json" | "yaml" | "yml")))
                || (path.starts_with(root.join("scripts"))
                    && path.file_name().and_then(|v| v.to_str()).is_some_and(|v| {
                        path.starts_with(root.join("scripts/review_storage_pg")) || v.contains("review-storage")
                            || v.contains("execution-isolation")
                            || matches!(
                                v,
                                "test-gate.sh" | "review_storage_fixture.py" | "build-forge-postgresql.sh" | "embed-control-plane-daemon.sh"
                                    | "cargo-managed"
                                    | "cargo-cache-env.sh"
                                    | "maybe-clean-build-caches.sh"
                                    | "with-build-scratch"
                            )
                    }))
            {
                paths.push(path);
            }
        }
        Ok(())
    }
    let mut paths = Vec::new();
    collect(root, &root.join("control-plane"), &mut paths)?;
    collect(root, &root.join("scripts"), &mut paths)?;
    // boundary-no-op: wavead-ad1 relocate rollout contracts to control-plane/contracts/rollout
    // P114 admission also depends on its compiled declaration and executable
    // proving inputs. Mutable model-study output is deliberately excluded.
    for relative in [
        "Chainworks Forge/Resources/LaunchDaemons/com.chainworks.forge.daemon.plist",
        "control-plane/contracts/rollout/p114-rollout-contract.json",
        "control-plane/contracts/rollout/review-storage/rollout-contract.json",
        "control-plane/contracts/rollout/review-storage/failure-cases.fixture.json",
        "control-plane/contracts/rollout/review-storage/operator-readback.fixture.json",
        "control-plane/contracts/rollout/negative/p114-unproven-recovery.json",
        "control-plane/contracts/rollout/operator-readback/p114-full-surface.fixture.json",
        "scripts/validate-p114-fixtures.py",
        "control-plane/crates/acp/tests/fixtures/source_confinement/peer.py",
    ] {
        let path = root.join(relative);
        if path.is_file() { paths.push(path); }
    }
    // The gate hashes relative POSIX path bytes. Component ordering puts a
    // nested file before its sibling module (publication/rows.rs vs publication.rs).
    // Each path has the same root prefix, so its full byte ordering is identical.
    paths.sort_unstable_by(|a, b| {
        a.as_os_str().as_encoded_bytes().cmp(b.as_os_str().as_encoded_bytes())
    });
    paths.dedup();
    let mut digest = Sha256::new();
    for path in paths {
        digest.update(path.strip_prefix(root)?.to_string_lossy().as_bytes());
        digest.update([0]);
        digest.update(digest_file(&path)?.as_bytes());
        digest.update(b"\n");
    }
    Ok(format!("{:x}", digest.finalize()))
}

#[cfg(test)]
mod p114_native_source_tests {
    #[test]
    fn source_fingerprint_ignores_generated_chainworks_files() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let root = directory.path();
        for path in ["control-plane", "scripts"] {
            std::fs::create_dir_all(root.join(path))?;
        }
        let source = root.join("control-plane/source.rs");
        std::fs::write(&source, "fn original_source() {}")?;
        let before = super::source_fingerprint(root)?;
        for generated in [
            "control-plane/.chainworks/worktrees/run/src/lib.rs",
            "control-plane/crates/engine/.chainworks/output/run.toml",
        ] {
            let path = root.join(generated);
            std::fs::create_dir_all(path.parent().unwrap())?;
            std::fs::write(&path, "original runtime output")?;
            let after_creation = super::source_fingerprint(root)?;
            std::fs::write(&path, "changed runtime output")?;
            assert_eq!(
                after_creation,
                super::source_fingerprint(root)?,
                "changing {generated} must preserve the admission fingerprint"
            );
            assert_eq!(
                before, after_creation,
                "creating {generated} must preserve the admission fingerprint"
            );
        }
        std::fs::write(&source, "fn changed_source() {}")?;
        assert_ne!(before, super::source_fingerprint(root)?);
        Ok(())
    }

    #[test]
    fn source_fingerprint_covers_p114_declaration_and_gate_inputs() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let root = directory.path();
        for path in ["control-plane", "scripts"] {
            std::fs::create_dir_all(root.join(path))?;
        }
        for name in ["control-plane/contracts/rollout/p114-rollout-contract.json",
            "control-plane/contracts/rollout/negative/p114-unproven-recovery.json",
            "control-plane/contracts/rollout/operator-readback/p114-full-surface.fixture.json",
            "scripts/validate-p114-fixtures.py",
        "control-plane/crates/acp/tests/fixtures/source_confinement/peer.py",
            "control-plane/crates/auth/src/boundary/embedded_fixture.json",
            "control-plane/crates/workflow/tests/fixtures/catalog.yaml",
            "scripts/execution-isolation-gate.py",
            "scripts/execution-isolation-keychain-check.py",
             "Chainworks Forge/Resources/LaunchDaemons/com.chainworks.forge.daemon.plist",
        "control-plane/crates/engine/src/review_storage_activation/postgresql-reference-v1.json",
        "scripts/review_storage_pg/source_fixture.py",
        "scripts/review_storage_pg/peer.py",
        "scripts/review_storage_pg/trial-budgets.json",
        "scripts/review_storage_fixture.py",
        "scripts/build-forge-postgresql.sh"] {
            let path = root.join(name);
            std::fs::create_dir_all(path.parent().unwrap())?;
            std::fs::write(&path, "original proving input")?;
            let before = super::source_fingerprint(root)?;
            std::fs::write(&path, "different proving input")?;
            assert_ne!(before, super::source_fingerprint(root)?, "{name} must invalidate attestation");
        }
        Ok(())
    }

    #[test]
    fn source_fingerprint_covers_native_permission_code() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let root = directory.path();
        for path in ["control-plane", "scripts"] {
            std::fs::create_dir_all(root.join(path))?;
        }
        let source = root.join("control-plane/p114_lifetime_snapshot.c");
        let header = root.join("control-plane/p114_lifetime_snapshot.h");
        std::fs::write(&source, "original lifetime boundary")?;
        std::fs::write(&header, "original native ABI")?;
        let first = super::source_fingerprint(root)?;
        std::fs::write(&source, "different lifetime boundary")?;
        let second = super::source_fingerprint(root)?;
        assert_ne!(first, second, "changed native permission code must invalidate admission attestation");
        std::fs::write(&header, "different native ABI")?;
        assert_ne!(second, super::source_fingerprint(root)?);
        Ok(())
    }
}
