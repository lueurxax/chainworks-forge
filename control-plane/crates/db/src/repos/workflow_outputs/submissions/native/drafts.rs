use super::{bounded, sha256_hex, verify_private_submission, RunId, StorageError};
use crate::session_store::Store;
use anyhow::{ensure, Result};
use serde_json::Value;
use sqlx::{Executor, Postgres};
use std::collections::BTreeMap;

pub(super) struct Verified {
    pub receipt: Value,
    pub objects: BTreeMap<String, (i64, Option<String>)>,
    pub remote: BTreeMap<String, String>,
}

/// One statement resolves both the receipt and its exact private or accepted
/// bytes. A concurrent settlement can only be observed on one side of commit.
pub(super) async fn resolve<'e>(
    executor: impl Executor<'e, Database = Postgres>,
    store: &Store,
    run: RunId,
    agent: &str,
) -> Result<Option<Verified>> {
    type Record = (Option<String>, String, Vec<String>, Vec<Vec<u8>>, bool);
    let (receipt, rows, names, bytes, valid): Record = bounded(
        sqlx::query_as(include_str!("remote.sql"))
            .bind(&store.id)
            .bind(&store.digest)
            .bind(run.to_string())
            .bind(agent)
            .bind(store.execution_confirmed())
            .fetch_one(executor),
    )
    .await?;
    ensure!(valid && names.len() == bytes.len(), StorageError::Integrity);
    let Some(receipt) = receipt else {
        ensure!(names.is_empty(), StorageError::Integrity);
        return Ok(None);
    };
    let receipt: Value = serde_json::from_str(&receipt)?;
    let submission = &receipt["submission"];
    let remote = verify_private_submission(submission, &receipt["origin"])?;
    ensure!(remote.iter().eq(names.iter()), StorageError::Integrity);
    let hashes: BTreeMap<String, String> = serde_json::from_str(
        submission["output_hashes_json"]
            .as_str()
            .ok_or(StorageError::Integrity)?,
    )?;
    let objects: BTreeMap<String, (i64, Option<String>)> = serde_json::from_str(&rows)?;
    ensure!(
        hashes.values().all(|sha| objects.contains_key(sha)),
        StorageError::Integrity
    );
    let mut verified = BTreeMap::new();
    for (name, body) in names.into_iter().zip(bytes) {
        let hash = hashes.get(&name).ok_or(StorageError::Integrity)?;
        let (size, _) = objects.get(hash).ok_or(StorageError::Integrity)?;
        ensure!(
            body.len() as i64 == *size && sha256_hex(&body) == *hash,
            StorageError::Integrity
        );
        verified.insert(
            name,
            String::from_utf8(body).map_err(|_| StorageError::Integrity)?,
        );
    }
    Ok(Some(Verified {
        receipt,
        objects,
        remote: verified,
    }))
}
