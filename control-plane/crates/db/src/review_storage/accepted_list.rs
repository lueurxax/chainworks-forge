//! Accepted membership is independent of the FTS projection and its lag.
//! Bound readers require the execution owner even for empty pages.
mod postgres;
use crate::{
    repos::review_context::accepted_list_normalization,
    repos::review_source_access::{self as access, AccessError, Recipient},
    review_storage::StorageError,
    writer::begin_repository_transaction,
};
use anyhow::{ensure, Result};
use domain::{
    ids::RunId,
    review_context::{ReviewItemRevision, SourceReference},
};
use serde::{Deserialize, Serialize};
use sqlx::{Row, PgPool};
use std::collections::{HashMap, HashSet};

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ListRequest {
    pub scope: Option<String>,
    pub review_pass_id: Option<String>,
    /// Producing generation of the proposal examined by the accepted review.
    pub generation: Option<i64>,
    pub status: Option<String>,
    pub limit: u32,
    pub after: Option<String>,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcceptedItem {
    pub scope: String,
    pub review_pass_id: String,
    pub proposal_generation: i64,
    pub status: String,
    pub item: ReviewItemRevision,
    pub sources: Vec<SourceReference>,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListPage {
    pub items: Vec<AcceptedItem>,
    pub next_after: Option<String>,
}
type Key = (String, String, String, i64);

pub(crate) const MAX_CACHED_SOURCES: usize = 256;
pub(crate) const MAX_CACHED_SOURCE_BYTES: usize = 256 * 1024;
const MAX_CACHED_REVISIONS: usize = 32;
const MAX_CACHED_REVISION_BYTES: usize = 512 * 1024;

/// Positive authority is reusable only within this recipient's one page read.
/// The current writer release still revalidates the complete visible union.
struct AuthorizedSources {
    recipient: Recipient,
    policy_version: i64,
    sources: HashSet<SourceReference>,
    bytes: usize,
}

impl AuthorizedSources {
    fn new(receipt: &access::AuthorizationReceipt) -> Self {
        Self {
            recipient: receipt.recipient.clone(),
            policy_version: receipt.policy_version,
            sources: HashSet::new(),
            bytes: 0,
        }
    }

    fn covers(&self, sources: &[SourceReference]) -> bool {
        if sources.len() > MAX_CACHED_SOURCES {
            return false;
        }
        // The ordinary graph walk counts duplicate roots in its input budget.
        // Keep that behavior for duplicate or oversized source vectors.
        let mut distinct = HashSet::with_capacity(sources.len());
        sources
            .iter()
            .all(|source| distinct.insert(source) && self.sources.contains(source))
    }

    fn remember(&mut self, receipt: access::AuthorizationReceipt) -> Result<()> {
        ensure!(
            receipt.recipient == self.recipient && receipt.policy_version == self.policy_version,
            "search_snapshot_expired"
        );
        for provenance in receipt.sources {
            let access::SourceProvenance::WorkflowOutput { source } = provenance else {
                continue;
            };
            if self.sources.contains(&source) {
                continue;
            }
            let bytes = std::mem::size_of::<SourceReference>()
                + source.name.len()
                + source.source_sha256.len();
            if self.sources.len() >= MAX_CACHED_SOURCES
                || self.bytes.saturating_add(bytes) > MAX_CACHED_SOURCE_BYTES
            {
                break;
            }
            self.bytes += bytes;
            self.sources.insert(source);
        }
        Ok(())
    }
}

type RevisionKey = (RunId, String, String, i64, [u8; 64]);

#[derive(Default)]
struct CanonicalItems {
    entries: HashMap<RevisionKey, (Vec<u8>, ReviewItemRevision)>,
    bytes: usize,
}

impl CanonicalItems {
    fn read(
        &mut self,
        body: Option<&[u8]>,
        hash: &[u8],
        recipient: &Recipient,
        key: &Key,
    ) -> std::result::Result<ReviewItemRevision, StorageError> {
        let (Some(body), Ok(hash)) = (body, <[u8; 64]>::try_from(hash)) else {
            return canonical_item(body, hash, recipient, key);
        };
        if body.len() > MAX_CACHED_REVISION_BYTES {
            return canonical_item(Some(body), &hash, recipient, key);
        }
        let revision = (
            recipient.run_id(),
            key.0.clone(),
            key.2.clone(),
            key.3,
            hash,
        );
        if let Some((bytes, item)) = self.entries.get(&revision) {
            // A later SQLite chunk can observe a changed canonical row. Never
            // let an earlier valid body conceal those freshly selected bytes.
            if bytes == body {
                return Ok(item.clone());
            }
        }
        let item = canonical_item(Some(body), &hash, recipient, key)?;
        let old_bytes = self
            .entries
            .get(&revision)
            .map_or(0, |(bytes, _)| bytes.len());
        let bytes = self.bytes - old_bytes + body.len();
        if (self.entries.contains_key(&revision) || self.entries.len() < MAX_CACHED_REVISIONS)
            && bytes <= MAX_CACHED_REVISION_BYTES
        {
            self.entries.insert(revision, (body.to_vec(), item.clone()));
            self.bytes = bytes;
        }
        Ok(item)
    }
}

fn validate(request: &ListRequest) -> Result<Option<Key>> {
    ensure!(
        (1..=100).contains(&request.limit)
            && request.generation.is_none_or(|g| g >= 1)
            && request
                .status
                .as_deref()
                .is_none_or(|s| matches!(s, "verified" | "open" | "unverified"))
            && [request.scope.as_ref(), request.review_pass_id.as_ref()]
                .iter()
                .flatten()
                .all(|s| !s.is_empty() && s.len() <= 1024)
            && request.after.as_ref().is_none_or(|s| s.len() <= 4096),
        "invalid_list_request"
    );
    let after: Option<Key> = request
        .after
        .as_deref()
        .map(serde_json::from_str)
        .transpose()
        .map_err(|_| anyhow::anyhow!("invalid_list_request"))?;
    Ok(after)
}

pub(crate) async fn list_owned(
    store: &crate::session_store::Store,
    recipient: &Recipient,
    request: &ListRequest,
) -> Result<ListPage> {
    postgres::list(None, store, recipient, request, validate(request)?).await
}

pub async fn list(
    pool: &PgPool,
    recipient: &Recipient,
    request: &ListRequest,
) -> Result<ListPage> {
    let mut after=validate(request)?;
    if let Some(store) = crate::session_store::get(pool) {
        return postgres::list(Some(pool), &store, recipient, request, after).await;
    }
    ensure!(!crate::session_store::bound(pool).await.map_err(|_| StorageError::Unavailable)?,
        StorageError::Unavailable);
    let receipt = access::authorize(pool, recipient, &[])
        .await
        .map_err(access_failure)?;
    let mut authorized = AuthorizedSources::new(&receipt);
    let mut canonical = CanonicalItems::default();
    let mut items = Vec::new();
    let mut keys = Vec::new();
    let mut checked = 0usize;
    loop {
        let mut query = sqlx::QueryBuilder::<sqlx::Postgres>::new(
            "SELECT a.source_review_pass_id,a.review_pass_id,a.proposal_generation,a.item_id,
                    a.item_revision,a.status,convert_to(r.payload_json,'UTF8'),a.sources_json,convert_to(a.revision_sha256,'UTF8'),
                    a.legacy_item_json,a.normalization_error
             FROM review_storage_accepted_items a
             LEFT JOIN review_item_revisions r USING(run_id,source_review_pass_id,item_id,item_revision)
             WHERE a.run_id="
        );
        query.push_bind(recipient.run_id().to_string());
        if let Some(scope) = &request.scope {
            query.push(" AND source_review_pass_id=").push_bind(scope);
        }
        if let Some(pass) = &request.review_pass_id {
            query.push(" AND review_pass_id=").push_bind(pass);
        }
        if let Some(generation) = request.generation {
            query
                .push(" AND proposal_generation=")
                .push_bind(generation);
        }
        if let Some(status) = &request.status {
            query.push(" AND status=").push_bind(status);
        }
        if let Some((scope, pass, item, revision)) = &after {
            query
                .push(" AND (source_review_pass_id,review_pass_id,item_id,item_revision)>(")
                .push_bind(scope)
                .push(",")
                .push_bind(pass)
                .push(",")
                .push_bind(item)
                .push(",")
                .push_bind(*revision)
                .push(")");
        }
        query
            .push(" ORDER BY source_review_pass_id,review_pass_id,item_id,item_revision LIMIT 128");
        let rows = query
            .build()
            .fetch_all(pool)
            .await
            .map_err(|_| StorageError::Unavailable)?;
        let exhausted = rows.len() < 128;
        for row in rows {
            checked += 1;
            ensure!(checked <= 16384, "list_overloaded");
            let scope: String = row.try_get(0)?;
            let pass: String = row.try_get(1)?;
            let item_id: String = row.try_get(3)?;
            let revision: i64 = row.try_get(4)?;
            let key = (scope.clone(), pass.clone(), item_id.clone(), revision);
            after = Some(key.clone());
            // A held row has no trusted source set. Keep its membership and
            // original bytes in storage without exposing it through the API.
            if row.try_get::<Option<&str>, _>(10)?.is_some() {
                continue;
            }
            let Ok(source_json) = row.try_get::<&str, _>(7) else {
                continue;
            };
            let Ok(sources) = serde_json::from_str::<Vec<SourceReference>>(source_json) else {
                continue;
            };
            if sources.is_empty() {
                continue;
            }
            let authorization = if authorized.covers(&sources) {
                None
            } else {
                match access::authorize(pool, recipient, &sources).await {
                    Ok(receipt) => Some(receipt),
                    Err(error) => {
                        match error.downcast_ref::<AccessError>() {
                            Some(AccessError::NotFound) => continue,
                            Some(AccessError::IntegrityMismatch) => {
                                check_release(pool, recipient, &sources, receipt.policy_version)
                                    .await?;
                            }
                            _ => {}
                        }
                        return Err(access_failure(error));
                    }
                }
            };
            let generation = row.try_get(2)?;
            let status: &str = row.try_get(5)?;
            let item = if let Some(hash) = row.try_get::<Option<&[u8]>, _>(8)? {
                let body = row.try_get::<Option<&[u8]>, _>(6)?;
                let verified = canonical.read(body, hash, recipient, &key);
                match verified {
                    Ok(item) => item,
                    Err(error) => {
                        check_release(pool, recipient, &sources, receipt.policy_version).await?;
                        return Err(error.into());
                    }
                }
            } else {
                let Ok(legacy) = row.try_get::<&str, _>(9) else {
                    continue;
                };
                let membership = (
                    recipient.run_id().to_string(),
                    scope.clone(),
                    pass.clone(),
                    item_id,
                    revision,
                );
                if !accepted_list_normalization::readable_legacy(
                    pool,
                    &membership,
                    legacy,
                    source_json,
                    status,
                    generation,
                )
                .await
                .map_err(|_| StorageError::Unavailable)?
                {
                    continue;
                }
                serde_json::from_str(legacy).map_err(|_| StorageError::Integrity)?
            };
            // Only a materialized member can contribute reusable authority.
            // Skipped legacy/quarantined rows cannot enlarge this page's basis.
            if let Some(authorization) = authorization {
                authorized.remember(authorization)?;
            }
            keys.push(key);
            items.push(AcceptedItem {
                scope,
                review_pass_id: pass,
                proposal_generation: generation,
                status: status.to_owned(),
                item,
                sources,
            });
            if items.len() > request.limit as usize {
                break;
            }
        }
        if exhausted || items.len() > request.limit as usize {
            break;
        }
    }
    let next_after = if items.len() > request.limit as usize {
        items.pop();
        keys.pop();
        keys.last().map(serde_json::to_string).transpose()?
    } else {
        None
    };
    let mut sources = Vec::new();
    for item in &items {
        for source in &item.sources {
            if !sources.contains(source) {
                sources.push(source.clone());
            }
        }
    }
    check_release(pool, recipient, &sources, receipt.policy_version).await?;
    Ok(ListPage { items, next_after })
}

fn canonical_item(
    body: Option<&[u8]>,
    hash: &[u8],
    recipient: &Recipient,
    key: &Key,
) -> std::result::Result<ReviewItemRevision, StorageError> {
    let body = body.ok_or(StorageError::Missing)?;
    if crate::evidence_spool::sha256_hex(body).as_bytes() != hash {
        return Err(StorageError::Integrity);
    }
    let item: ReviewItemRevision =
        serde_json::from_slice(body).map_err(|_| StorageError::Integrity)?;
    if item.run_id != recipient.run_id()
        || item.source_review_pass_id != key.0
        || item.item_id != key.2
        || item.item_revision != key.3
    {
        return Err(StorageError::Integrity);
    }
    Ok(item)
}

fn access_failure(error: anyhow::Error) -> anyhow::Error {
    if matches!(error.downcast_ref::<StorageError>(), Some(StorageError::Integrity)) {
        return error;
    }
    match error.downcast_ref::<AccessError>() {
        Some(AccessError::NotFound) => error,
        Some(AccessError::IntegrityMismatch) => StorageError::Integrity.into(),
        Some(AccessError::StaleAuthorization) => anyhow::anyhow!("search_snapshot_expired"),
        _ => StorageError::Unavailable.into(),
    }
}

async fn check_release(
    pool: &PgPool,
    recipient: &Recipient,
    sources: &[SourceReference],
    policy_version: i64,
) -> Result<()> {
    let mut tx = begin_repository_transaction(pool, "review_storage.search_snapshot")
        .await
        .map_err(|_| StorageError::Unavailable)?;
    let current = access::authorize_sources_queued(
        &mut tx,
        recipient,
        &sources.iter().cloned().map(Into::into).collect::<Vec<_>>(),
    )
    .await
    .map_err(access_failure)?;
    ensure!(
        current.policy_version == policy_version,
        "search_snapshot_expired"
    );
    tx.commit().await.map_err(|_| StorageError::Unavailable)?;
    Ok(())
}

#[cfg(test)]
mod memo_tests {
    use super::*;

    #[test]
    fn canonical_memo_rechecks_current_body_bytes_and_missing_targets() {
        let run = RunId::new();
        let recipient = Recipient::Principal {
            run_id: run,
            principal_id: "reader".into(),
        };
        let key = ("source-R1".into(), "pass-00".into(), "item".into(), 1);
        let body = serde_json::to_vec(&serde_json::json!({
            "run_id": run, "source_review_pass_id": "source-R1", "item_id": "item",
            "item_revision": 1, "previous_item_revision": null, "criteria": []
        }))
        .unwrap();
        let hash = crate::evidence_spool::sha256_hex(&body);
        let mut memo = CanonicalItems::default();
        let first = memo
            .read(Some(&body), hash.as_bytes(), &recipient, &key)
            .unwrap();
        assert_eq!(
            memo.read(Some(&body), hash.as_bytes(), &recipient, &key)
                .unwrap(),
            first
        );
        let mut changed = body.clone();
        changed[0] = b'!';
        assert!(matches!(
            memo.read(Some(&changed), hash.as_bytes(), &recipient, &key),
            Err(StorageError::Integrity)
        ));
        assert!(matches!(
            memo.read(None, hash.as_bytes(), &recipient, &key),
            Err(StorageError::Missing)
        ));
    }

    #[test]
    fn canonical_memo_keeps_run_and_source_origin_in_its_identity() {
        let run = RunId::new();
        let recipient = Recipient::Principal {
            run_id: run,
            principal_id: "reader".into(),
        };
        let key = ("source-R1".into(), "pass-00".into(), "item".into(), 1);
        let body = serde_json::to_vec(&serde_json::json!({
            "run_id": run, "source_review_pass_id": "source-R1", "item_id": "item",
            "item_revision": 1, "previous_item_revision": null, "criteria": []
        }))
        .unwrap();
        let hash = crate::evidence_spool::sha256_hex(&body);
        let mut memo = CanonicalItems::default();
        memo.read(Some(&body), hash.as_bytes(), &recipient, &key)
            .unwrap();
        let other_run = Recipient::Principal {
            run_id: RunId::new(),
            principal_id: "reader".into(),
        };
        assert!(matches!(
            memo.read(Some(&body), hash.as_bytes(), &other_run, &key),
            Err(StorageError::Integrity)
        ));
        let other_origin = ("source-R2".into(), key.1.clone(), key.2.clone(), key.3);
        assert!(matches!(
            memo.read(Some(&body), hash.as_bytes(), &recipient, &other_origin),
            Err(StorageError::Integrity)
        ));
    }
}
