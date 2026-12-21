//! Keep membership, body and source authorization on one confirmed snapshot.
//! No list reader joins the serial command writer.
use super::*;
use crate::{
    review_storage::{is_fixture_backend, REMOTE_DEADLINE},
    session_store::Store,
};

pub(super) async fn list(
    pool: Option<&PgPool>,
    store: &Store,
    recipient: &Recipient,
    request: &ListRequest,
    after: Option<Key>,
) -> Result<ListPage> {
    let mut phase = "begin";
    let mut passes = 0;
    let started = std::time::Instant::now();
    let result = tokio::time::timeout(REMOTE_DEADLINE, async {
        let mut ordered = false;
        let mut original = None;
        loop {
            passes += 1;
            phase = "begin";
            let mut attempt = access::search_postgres::ReleaseAttempt::begin_page(
                store,
                ordered,
                original.as_ref().map(|_| recipient.run_id()),
            ).await?;
            let result = snapshot(
                &mut phase,
                &mut attempt.tx,
                attempt.frontier,
                pool,
                store,
                recipient,
                request,
                after.clone(),
            ).await;
            phase = "admission";
            let Some(mut page) = attempt.admit(result).await? else {
                ordered = true;
                continue;
            };
            // Only a serialization abort at the final locks can re-enter here.
            // Verify the exact authority, traversal, visible bytes, lookahead and
            // cursor before attempting the locks in a fresh transaction.
            ensure!(original.as_ref().is_none_or(|prior| prior == &page.value), "search_snapshot_expired");
            phase = "final_locks";
            let locked = sqlx::query(
                "SELECT 1 FROM public.execution_frontiers f
                JOIN public.publication_guards p ON p.store_id=f.store_id
                WHERE f.store_id=$1 AND f.applied_seq=$2 AND p.relation='review_source_access_policies'
                  AND p.identity=$3 FOR SHARE OF f,p",
            )
            .bind(&store.id)
            .bind(page.frontier)
            .bind(recipient.run_id().to_string())
            .fetch_one(&mut *page.tx)
            .await;
            if let Some((page,_)) = page.locked(locked,&mut original).await? {
                phase = "commit";
                return Ok(page.commit().await?.page);
            }
            tracing::debug!(target:"db::pool",passes,"accepted list serialization abort before release");
            ordered=true;
        }
    })
    .await;
    if !matches!(result, Ok(Ok(_))) {
        let reason = match &result {
            Err(_) => "deadline",
            Ok(Err(err)) if err.is::<sqlx::Error>() => "postgres",
            _ => "rejected",
        };
        tracing::warn!(target:"db::pool",phase,reason,passes,elapsed_ms=started.elapsed().as_millis() as u64,
            "accepted list stopped before release");
    }
    result
        .map_err(|_| StorageError::Unavailable)?
        .map_err(|err: anyhow::Error| {
            if err.is::<AccessError>() {
                access_failure(err)
            } else if err.is::<sqlx::Error>() {
                StorageError::Unavailable.into()
            } else {
                err
            }
        })
}

#[derive(PartialEq, Eq)]
struct Snapshot {
    frontier: i64,
    page: ListPage,
    visible: access::search_postgres::SearchGraph,
    lookahead: Option<access::search_postgres::SearchGraph>,
}

#[derive(sqlx::FromRow)]
struct Member {
    scope: String,
    pass: String,
    item: String,
    revision: i64,
    membership_key: String,
    status: String,
    generation: i64,
    sources: String,
    held: Option<String>,
    digest: Option<String>,
    legacy: String,
    body: Option<String>,
    revision_key: Option<String>,
}

impl Member {
    fn key(&self) -> Key {
        (
            self.scope.clone(),
            self.pass.clone(),
            self.item.clone(),
            self.revision,
        )
    }

    async fn verified_body(
        &self,
        conn: &mut sqlx::PgConnection,
        store: &Store,
        pool: Option<&PgPool>,
        recipient: &Recipient,
        canonical: &mut CanonicalItems,
    ) -> Result<Option<ReviewItemRevision>> {
        let run = recipient.run_id().to_string();
        let membership: accepted_list_normalization::MembershipKey =
            serde_json::from_str(&self.membership_key).map_err(|_| StorageError::Integrity)?;
        let revision: Key =
            serde_json::from_str(self.revision_key.as_deref().ok_or(StorageError::Missing)?)
                .map_err(|_| StorageError::Integrity)?;
        ensure!(
            membership.0 == run
                && membership.1 == self.scope
                && membership.2 == self.pass
                && membership.3 == self.item
                && membership.4 == self.revision
                && revision.0 == run
                && revision.1 == self.scope
                && revision.2 == self.item
                && revision.3 == self.revision,
            StorageError::Integrity
        );
        let body = self.body.as_deref().ok_or(StorageError::Missing)?;
        let historical_hash;
        let hash = if let Some(hash) = &self.digest {
            ensure!(self.legacy.is_empty(), StorageError::Integrity);
            hash
        } else {
            // Only the isolated pre-normalization control has inline bodies.
            // Verify its frozen plan, decisions and exact original sources.
            let Some(pool) = pool else {
                return Err(StorageError::Integrity.into());
            };
            if !is_fixture_backend(pool).await?
                || self.legacy != body
                || !accepted_list_normalization::postgres::readable(
                    conn,
                    &store.id,
                    &membership,
                    body,
                    &self.sources,
                    &self.status,
                    self.generation,
                )
                .await
                .map_err(|_| StorageError::Unavailable)?
            {
                return Ok(None);
            }
            historical_hash = crate::evidence_spool::sha256_hex(body.as_bytes());
            &historical_hash
        };
        Ok(Some(canonical.read(
            Some(body.as_bytes()),
            hash.as_bytes(),
            recipient,
            &self.key(),
        )?))
    }
}

async fn snapshot(
    phase: &mut &'static str,
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    frontier: i64,
    pool: Option<&PgPool>,
    store: &Store,
    recipient: &Recipient,
    request: &ListRequest,
    mut after: Option<Key>,
) -> Result<Snapshot> {
    let run = recipient.run_id().to_string();
    *phase = "initial_graph";
    let mut graph = access::search_postgres::PageSources::new(tx, store, frontier, recipient);
    let initial = graph.check(&[]).await.map_err(access_failure)?;
    let mut authorized = AuthorizedSources::new(&initial.receipt);
    let mut canonical = CanonicalItems::default();
    let mut checked = 0;
    let mut items = Vec::new();
    let mut last = None;
    let mut roots = Vec::new();
    // The empty graph was already checked. Reuse a later traversal only when
    // its original roots match the full visible union in the same order.
    let mut verified = None;
    let mut lookahead = None;
    let mut next_after = None;
    'pages: loop {
        *phase = "membership_page";
        let rows = sqlx::query_as::<_, Member>(include_str!("page.sql"))
            .bind(&store.id)
            .bind(&run)
            .bind(&request.scope)
            .bind(&request.review_pass_id)
            .bind(request.generation)
            .bind(&request.status)
            .bind(after.as_ref().map(|k| &k.0))
            .bind(after.as_ref().map(|k| &k.1))
            .bind(after.as_ref().map(|k| &k.2))
            .bind(after.as_ref().map(|k| k.3))
            .fetch_all(graph.connection())
            .await?;
        let exhausted = rows.len() < 128;
        for row in rows {
            checked += 1;
            ensure!(checked <= 16384, "list_overloaded");
            after = Some(row.key());
            if row.held.is_some() {
                continue;
            }
            let Ok(sources) = serde_json::from_str::<Vec<SourceReference>>(&row.sources) else {
                continue;
            };
            if sources.is_empty() {
                continue;
            }
            *phase = "source_graph";
            let checked = if authorized.covers(&sources) {
                None
            } else {
                match graph.check(&sources).await {
                    Ok(graph) => {
                        ensure!(
                            graph.policy == initial.policy && graph.idea == initial.idea,
                            "search_snapshot_expired"
                        );
                        Some(graph)
                    }
                    Err(err)
                        if matches!(
                            err.downcast_ref::<AccessError>(),
                            Some(AccessError::NotFound)
                        ) =>
                    {
                        continue;
                    }
                    Err(err) => return Err(access_failure(err)),
                }
            };
            *phase = if row.digest.is_some() {
                "canonical_body"
            } else {
                "inline_provenance"
            };
            let Some(item) = row
                .verified_body(graph.connection(), store, pool, recipient, &mut canonical)
                .await?
            else {
                continue;
            };
            if let Some(ref graph) = checked {
                authorized.remember(graph.receipt.clone())?;
            }
            // The lookahead was authorized on this same snapshot. Its roots
            // must not consume the separate source budget of the visible page.
            if items.len() == request.limit as usize {
                lookahead = checked;
                next_after = last.as_ref().map(serde_json::to_string).transpose()?;
                break 'pages;
            }
            let prior_len = roots.len();
            for source in &sources {
                if !roots.contains(source) {
                    roots.push(source.clone());
                }
            }
            if roots.len() != prior_len {
                verified = checked.filter(|_| roots == sources);
            }
            last = after.clone();
            items.push(AcceptedItem {
                scope: row.scope,
                review_pass_id: row.pass,
                proposal_generation: row.generation,
                status: row.status,
                item,
                sources,
            });
        }
        if exhausted {
            break;
        }
    }
    let visible = if roots.is_empty() {
        initial
    } else if let Some(graph) = verified {
        graph
    } else {
        *phase = "visible_graph";
        let final_graph = graph.check(&roots).await.map_err(access_failure)?;
        ensure!(
            final_graph.policy == initial.policy
                && final_graph.idea == initial.idea
                && final_graph.receipt.policy_version == initial.receipt.policy_version,
            "search_snapshot_expired"
        );
        final_graph
    };
    Ok(Snapshot {
        frontier,
        page: ListPage { items, next_after },
        visible,
        lookahead,
    })
}
