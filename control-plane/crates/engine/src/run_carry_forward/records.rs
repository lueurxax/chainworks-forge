//! Accepted API versions that a continuation carries by reference. The output
//! store never changes a version, so its address and digest are enough: the
//! body stays in the store and no file is written for the successor.
use super::manifest::InputProvenanceV1;
use anyhow::{ensure, Context, Result};
use db::{
    repos::workflow_outputs::{OutputError, OutputVersion},
    review_storage::StorageError,
};
use domain::{ids::RunId, run_carry_forward::ContentDigest};
use sqlx::PgPool;
use std::path::{Path, PathBuf};

/// A version is not a file and has no mode bits.
pub(super) const MODE: u32 = 0;

/// `root(run)` joined with `workflow-outputs/{generation}/{name}` is the
/// address under which the artifact index lists the version.
pub(super) fn root(run: RunId) -> PathBuf {
    format!("chainworks://runs/{run}").into()
}

pub(super) fn is_record(path: &Path) -> bool {
    path.to_str()
        .is_some_and(|path| path.starts_with("chainworks://"))
}

/// Read one pinned version of `run`. An unreachable store stays a storage
/// failure; anything else means that the version does not prove the content.
pub(super) async fn read(
    pool: &PgPool,
    run: RunId,
    address: &Path,
    sha256: &ContentDigest,
    bytes: u64,
) -> Result<OutputVersion> {
    let address = address.to_str().context("unsafe_path: version address")?;
    let version = db::repos::workflow_outputs::read_artifact_uri(pool, run, address)
        .await
        .map_err(|error| {
            let unproven = error.is::<OutputError>()
                || matches!(
                    error.downcast_ref::<StorageError>(),
                    Some(StorageError::Missing | StorageError::Integrity)
                );
            if unproven {
                error.context("artifact_provenance_invalid: accepted version")
            } else {
                error
            }
        })?;
    ensure!(
        ContentDigest::of(version.content.as_bytes()) == *sha256
            && version.content.len() as u64 == bytes,
        "artifact_provenance_invalid: accepted version content"
    );
    Ok(version)
}

/// The version that a manifest entry refers to.
pub(super) async fn carried(pool: &PgPool, from: &InputProvenanceV1) -> Result<OutputVersion> {
    let (run, address) = (from.original_run_id, from.source_path());
    read(pool, run, &address, &from.content_sha256, from.bytes).await
}
