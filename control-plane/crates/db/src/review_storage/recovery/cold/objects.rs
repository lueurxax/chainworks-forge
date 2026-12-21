//! Only ledger references can cause object I/O. External files are
//! content-addressed and copied by the descriptor-anchored proof transport.
use super::super::{proof_files, sessions::Snapshot, sha256_hex};
use anyhow::{ensure, Context, Result};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

fn required(snapshot: &Snapshot) -> Result<BTreeMap<String, u64>> {
    let tables = &snapshot.tables;
    let mut objects = BTreeMap::new();
    for row in &tables["workflow_output_objects"] {
        let hash = row["sha256"].as_str().context("missing_object_hash")?;
        let size = row["size_bytes"].as_u64().context("missing_object_size")?;
        ensure!(
            hash.len() == 64
                && hash
                    .bytes()
                    .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
                && size <= 64 * 1024 * 1024
                && objects
                    .insert(hash, (size, row["inline_body"].is_null()))
                    .is_none(),
            "invalid_object_metadata"
        );
        if let Some(encoded) = row["inline_body"].as_str() {
            ensure!(
                encoded.len() == 2 * size as usize && encoded.is_ascii(),
                "invalid_inline_body"
            );
            let data = (0..encoded.len())
                .step_by(2)
                .map(|i| u8::from_str_radix(&encoded[i..i + 2], 16))
                .collect::<Result<Vec<_>, _>>()?;
            ensure!(sha256_hex(&data) == hash, "inline_body_mismatch");
        }
    }
    let mut external = BTreeMap::new();
    let mut require = |hash: &str, remote: bool| -> Result<()> {
        let (size, detached) = objects.get(hash).context("missing_object_metadata")?;
        if *detached && !remote {
            external.insert(hash.to_owned(), *size);
        }
        Ok(())
    };
    let mut locations: BTreeSet<_> = tables["publication_locations"]
        .iter()
        .map(|r| {
            (
                r["run_id"].as_str(),
                r["generation"].as_i64(),
                r["name"].as_str(),
                r["sha256"].as_str(),
            )
        })
        .collect();
    for v in &tables["workflow_output_versions"] {
        let hash = v["sha256"].as_str().context("missing_version_hash")?;
        let remote = locations.remove(&(
            v["run_id"].as_str(),
            v["generation"].as_i64(),
            v["name"].as_str(),
            Some(hash),
        ));
        require(hash, remote)?;
    }
    ensure!(locations.is_empty(), "unbound_publication_location");
    for d in &tables["workflow_diagnostics"] {
        require(
            d["sha256"].as_str().context("missing_diagnostic_hash")?,
            false,
        )?;
    }
    let drafts: BTreeSet<_> = tables["publication_drafts"]
        .iter()
        .map(|r| {
            (
                r["run_id"].as_str(),
                r["agent_execution_id"].as_str(),
                r["name"].as_str(),
                r["sha256"].as_str(),
            )
        })
        .collect();
    for s in &tables["workflow_output_submissions"] {
        let hashes: BTreeMap<String, String> = serde_json::from_str(
            s["output_hashes_json"]
                .as_str()
                .context("missing_submission_hashes")?,
        )?;
        for (name, hash) in hashes {
            let remote = drafts.contains(&(
                s["run_id"].as_str(),
                s["agent_execution_id"].as_str(),
                Some(name.as_str()),
                Some(hash.as_str()),
            ));
            require(&hash, remote)?;
        }
    }
    Ok(external)
}

pub(super) struct Inventory {
    objects: BTreeMap<String, u64>,
    proofs: BTreeMap<String, u64>,
}

impl Inventory {
    pub(super) fn from_image(snapshot: &Snapshot) -> Result<Self> {
        Ok(Self {
            objects: required(snapshot)?,
            proofs: proof_files::pinned_set(snapshot)?,
        })
    }

    pub(super) fn len(&self) -> usize {
        self.objects.len() + self.proofs.len()
    }

    pub(super) async fn verify(&self, root: &Path) -> Result<()> {
        for (directory, files) in [
            (root.to_owned(), &self.objects),
            (root.join("proofs"), &self.proofs),
        ] {
            for (hash, length) in files {
                proof_files::verify_file(directory.clone(), hash.clone(), *length, None).await?;
            }
        }
        Ok(())
    }
}

pub(super) async fn verify(snapshot: &Snapshot, root: &Path) -> Result<()> {
    Inventory::from_image(snapshot)?.verify(root).await
}

pub(super) async fn copy(snapshot: &Snapshot, from: &Path, to: &Path) -> Result<()> {
    copy_held(snapshot, from, to, None).await
}

pub(super) async fn copy_held(
    snapshot: &Snapshot, from: &Path, to: &Path,
    folder: Option<&std::sync::Arc<proof_files::records::Locked>>,
) -> Result<()> {
    let objects = required(snapshot)?;
    let proofs = proof_files::pinned_set(snapshot)?;
    for (root, dest, files) in [
        (from.to_owned(), to.to_owned(), objects),
        (from.join("proofs"), to.join("proofs"), proofs),
    ] {
        for (hash, length) in files {
            proof_files::copy_held(root.clone(), dest.clone(), hash, length, folder.cloned()).await?;
        }
    }
    Ok(())
}
