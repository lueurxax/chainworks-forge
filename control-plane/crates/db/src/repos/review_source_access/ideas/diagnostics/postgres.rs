//! PostgreSQL release of unversioned diagnostics. Every current origin of a
//! displayed Idea participates in both snapshots, including sibling runs.
use super::{DiagnosticBasis, DiagnosticRead, Recipient};
use crate::{
    repos::review_source_access::{
        ideas::postgres::links, search_postgres::ReleaseAttempt, AccessError,
    },
    review_storage::{StorageError, REMOTE_DEADLINE},
    session_store::Store,
};
use anyhow::{ensure, Result};
use domain::ids::{IdeaId, RunId};
use sqlx::PgConnection;
use std::collections::{HashMap, HashSet};

async fn select(
    conn: &mut PgConnection,
    store: &Store,
    targets: &[(RunId, IdeaId)],
) -> Result<Vec<DiagnosticBasis>> {
    let ids: Vec<_> = targets.iter().map(|x| x.1).collect();
    let mut protected = HashSet::new();
    let mut rows = Vec::new();
    for (id, idea, workflow, evidence, version, rules, valid) in links(conn, store, &ids).await? {
        ensure!(valid == Some(true), AccessError::StaleAuthorization);
        let pair = (id.parse()?, idea.parse()?);
        if evidence || version > 0 || !super::access::unversioned_workflow(workflow.as_deref()) {
            protected.insert(idea.clone());
        }
        if targets.contains(&pair) {
            rows.push(DiagnosticBasis {
                id,
                idea_id: idea,
                workflow_snapshot_json: workflow,
                version: Some(version),
                rules_json: rules,
                no_protected_origin: false,
            });
        }
    }
    for row in &mut rows {
        row.no_protected_origin = !protected.contains(&row.idea_id);
    }
    Ok(rows)
}

pub(super) async fn capture(
    store: &Store,
    targets: &[(RunId, IdeaId)],
) -> Result<Vec<DiagnosticBasis>> {
    tokio::time::timeout(REMOTE_DEADLINE, async {
        let mut read = ReleaseAttempt::begin(store, false).await?;
        let rows = select(&mut read.tx, store, targets).await?;
        read.tx.rollback().await?;
        Ok(rows)
    })
    .await
    .map_err(|_| StorageError::Unavailable)?
}

pub(super) async fn record(store: &Store, reads: &[&DiagnosticRead]) -> Result<HashSet<String>> {
    tokio::time::timeout(REMOTE_DEADLINE, async {
        let mut ordered = false;
        let mut original = None;
        let targets: Vec<_> = reads
            .iter()
            .map(|r| (r.recipient.run_id(), r.idea))
            .collect();
        loop {
            let mut attempt = ReleaseAttempt::begin(store, ordered).await?;
            let result = async {
                let mut current: HashMap<_, _> = select(&mut attempt.tx, store, &targets)
                    .await?
                    .into_iter()
                    .map(|r| (r.id.clone(), r))
                    .collect();
                let mut records = Vec::new();
                for read in reads {
                    let Recipient::Principal {
                        run_id,
                        principal_id,
                    } = &read.recipient
                    else {
                        return Err(AccessError::NotFound.into());
                    };
                    let run = run_id.to_string();
                    let Some(basis) = current.remove(&run) else {
                        continue;
                    };
                    if !basis.no_protected_origin
                        || basis.version != Some(0)
                        || basis.rules_json.is_some()
                        || basis.workflow_snapshot_json != read.captured_workflow
                        || basis.idea_id != read.idea.to_string()
                    {
                        continue;
                    }
                    crate::session_store::authority::validate_principal_release(
                        *run_id,
                        principal_id,
                        &[],
                    )?;
                    records.push((
                        run,
                        basis.idea_id,
                        principal_id.clone(),
                        basis.workflow_snapshot_json,
                    ));
                }
                Ok(records)
            }
            .await;
            let Some(mut page) = attempt.admit(result).await? else {
                ordered = true;
                continue;
            };
            ensure!(
                original.as_ref().is_none_or(|old| old == &page.value),
                AccessError::StaleAuthorization
            );
            if page.value.is_empty() {
                return Ok(HashSet::new());
            }
            // The control frontier orders associations, revocations and new
            // protected origins. Recheck exact run, Idea, policy and workflow
            // at release. Any missing member rolls back the entire statement.
            let result = sqlx::query_scalar::<_, String>(include_str!("diagnostic_receipts.sql"))
                .bind(&store.id)
                .bind(&store.digest)
                .bind(page.frontier)
                .bind(serde_json::to_string(&page.value)?)
                .bind(chrono::Utc::now().to_rfc3339())
                .fetch_all(&mut *page.tx)
                .await;
            let Some((page, admitted)) = page.locked(result, &mut original).await? else {
                ordered = true;
                continue;
            };
            let ids: HashSet<_> = admitted.into_iter().collect();
            ensure!(
                ids.len() == page.value.len() && page.value.iter().all(|row| ids.contains(&row.0)),
                AccessError::StaleAuthorization
            );
            page.commit().await?;
            return Ok(ids);
        }
    })
    .await
    .map_err(|_| StorageError::Unavailable)?
}
