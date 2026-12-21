//! Principal reads do not contribute inputs to a provider. Their receipts
//! belong to the execution store and cannot serve as producer admissions.
use super::{search_postgres, AccessError, AuthorizationReceipt, Recipient, SourceProvenance};
use crate::{
    review_storage::{StorageError, REMOTE_DEADLINE},
    session_store::{self, Store},
};
use anyhow::{ensure, Result};
use sqlx::PgPool;

pub(super) async fn admit(
    pool: &PgPool,
    recipient: &Recipient,
    sources: &[SourceProvenance],
    cached: Option<&AuthorizationReceipt>,
) -> Result<Option<AuthorizationReceipt>> {
    let Recipient::Principal { .. } = recipient else {
        return Ok(None);
    };
    let Some(store) = session_store::get(pool) else {
        return Ok(None);
    };
    release(&store, recipient, sources, cached).await.map(Some)
}

pub(crate) async fn release(
    store: &Store,
    recipient: &Recipient,
    sources: &[SourceProvenance],
    cached: Option<&AuthorizationReceipt>,
) -> Result<AuthorizationReceipt> {
    let Recipient::Principal { principal_id, .. } = recipient else {
        return Err(AccessError::NotFound.into());
    };
    let result = tokio::time::timeout(
        REMOTE_DEADLINE,
        record(store, principal_id, recipient, sources, cached),
    )
    .await
    .map_err(|_| StorageError::Unavailable)?;
    result.map_err(|error| {
        if matches!(
            error.downcast_ref::<AccessError>(),
            Some(AccessError::IntegrityMismatch)
        ) {
            StorageError::Integrity.into()
        } else if error.is::<AccessError>() || error.is::<StorageError>() {
            error
        } else {
            StorageError::Unavailable.into()
        }
    })
}

async fn record(
    store: &Store,
    principal: &str,
    recipient: &Recipient,
    sources: &[SourceProvenance],
    cached: Option<&AuthorizationReceipt>,
) -> Result<AuthorizationReceipt> {
    let staged = stage(store, principal, recipient, sources, cached).await?;
    let (receipt, ..) = staged.commit().await?;
    Ok(receipt)
}

/// The caller must commit before exposing any bytes. Diagnostic pages
/// additionally check every current origin of the captured Idea in this tx.
pub(super) async fn stage<'a>(
    store: &'a Store,
    principal: &str,
    recipient: &Recipient,
    sources: &[SourceProvenance],
    cached: Option<&AuthorizationReceipt>,
) -> Result<search_postgres::PreparedRelease<'a, (AuthorizationReceipt,String,String,String)>> {
    ensure!(matches!(recipient,Recipient::Principal{principal_id,..} if principal_id==principal),
        AccessError::NotFound);
    let mut ordered = false;
    let mut original = None;
    let (release, inserted) = loop {
        let mut attempt = search_postgres::ReleaseAttempt::begin(store, ordered).await?;
        let result = async {
            let graph = search_postgres::source_graph(
                &mut attempt.tx,
                store,
                attempt.frontier,
                recipient,
                sources,
            )
            .await?;
            session_store::authority::validate_principal_release(
                recipient.run_id(),
                principal,
                sources,
            )
            .map_err(|_| AccessError::NotFound)?;
            ensure!(
                cached.is_none_or(|original| original == &graph.receipt),
                AccessError::StaleAuthorization
            );
            let versions = serde_json::to_string(
                &graph
                    .receipt
                    .sources
                    .iter()
                    .filter_map(|s| match s {
                        SourceProvenance::WorkflowOutput { source } => Some(source),
                        _ => None,
                    })
                    .chain(graph.mirrors.iter())
                    .collect::<Vec<_>>(),
            )?;
            Ok((
                graph.receipt,
                graph.idea,
                serde_json::to_string(&graph.policy)?,
                versions,
            ))
        }
        .await;
        let Some(mut release) = attempt.admit(result).await? else {
            ordered = true;
            continue;
        };
        ensure!(
            original
                .as_ref()
                .is_none_or(|value| value == &release.value),
            AccessError::StaleAuthorization
        );
        let (_, idea, policy, versions) = &release.value;
        let locked = sqlx::query(include_str!("principal_release.sql"))
            .bind(&store.id)
            .bind(&store.digest)
            .bind(release.frontier)
            .bind(recipient.run_id().to_string())
            .bind(idea)
            .bind(policy)
            .bind(versions)
            .bind(uuid::Uuid::new_v4().to_string())
            .bind(principal)
            .bind(serde_json::to_string(sources)?)
            .bind(chrono::Utc::now().to_rfc3339())
            .execute(&mut *release.tx)
            .await;
        if let Some(locked) = release.locked(locked, &mut original).await? {
            break locked;
        }
        ordered = true;
    };
    ensure!(inserted.rows_affected() == 1, StorageError::Integrity);
    Ok(release)
}
