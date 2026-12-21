//! Bind the expanded P113 graph authorized for a protected prompt to the
//! observed process. The handle pins only identity and digest. A submitter
//! must still find the receipt, original edges and current policy in PostgreSQL.
use super::{
    AccessError, AuthorizationReceipt, Recipient, ScopeRecord, SourceProvenance, SourceReference,
};
use crate::{evidence_spool::sha256_hex, session_store::authority::native::Tx};
use anyhow::{ensure, Result};
use futures_util::{Stream, TryStreamExt};
use serde::{Deserialize, Serialize};
use sqlx::{PgConnection, PgPool};
use std::collections::{BTreeSet, HashSet};

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Graph {
    scope_id: String,
    expanded: Vec<SourceProvenance>,
    metadata_sha256: String,
    rules_sha256: String,
}

pub(super) struct Snapshot {
    metadata_sha256: String,
    rules_sha256: String,
}

fn generations(sources: &[SourceProvenance]) -> BTreeSet<i64> {
    sources
        .iter()
        .filter_map(|edge| match edge {
            SourceProvenance::WorkflowOutput { source } => Some(source.producing_generation),
            _ => None,
        })
        .collect()
}

/// Preserve multiplicity without retaining raw admission payloads or relying
/// on matching database collations. Include declared but absent inputs in
/// policy checks, just like the original authorized graph walk.
async fn digest(
    mut rows: impl Stream<Item = Result<String, sqlx::Error>> + Unpin,
    expected: &BTreeSet<i64>,
    run: domain::ids::RunId,
    expanded: &[SourceProvenance],
) -> Result<(String, BTreeSet<String>)> {
    let mut found = BTreeSet::new();
    let mut hashes = Vec::new();
    let mut names = BTreeSet::new();
    let admitted: HashSet<_> = expanded.iter().collect();
    while let Some(raw) = rows.try_next().await? {
        let row: serde_json::Value = serde_json::from_str(&raw)?;
        match row[0].as_str() {
            Some("generation") => {
                let generation = row[1].as_i64().ok_or(AccessError::NotFound)?;
                ensure!(found.insert(generation), AccessError::NotFound);
                ensure!(
                    row[3].is_null() || row[9].as_str().is_some_and(|s| !s.is_empty()),
                    AccessError::NotFound
                );
                let inputs: Vec<String> =
                    serde_json::from_str(row[5].as_str().ok_or(AccessError::NotFound)?)?;
                ensure!(inputs.len() <= 1024, AccessError::NotFound);
                names.extend(inputs);
            }
            Some("provenance") if row[3] == "workflow_output" => {
                let mut name = row[2].as_str().ok_or(AccessError::NotFound)?.to_string();
                if name.starts_with("@p113_system_delivery_receipt/") {
                    let basis: serde_json::Value =
                        serde_json::from_str(row[6].as_str().ok_or(AccessError::NotFound)?)?;
                    ensure!(
                        basis["purpose"] == "system_delivery_source_v1",
                        AccessError::NotFound
                    );
                    name = basis["source_name"]
                        .as_str()
                        .ok_or(AccessError::NotFound)?
                        .to_string();
                }
                let edge = SourceProvenance::WorkflowOutput {
                    source: SourceReference {
                        run_id: run,
                        name,
                        producing_generation: row[4].as_i64().ok_or(AccessError::NotFound)?,
                        source_sha256: row[5].as_str().ok_or(AccessError::NotFound)?.to_string(),
                    },
                };
                ensure!(admitted.contains(&edge), AccessError::NotFound);
            }
            Some("provenance") if row[3] == "inline_idea" => {
                let basis: serde_json::Value =
                    serde_json::from_str(row[6].as_str().ok_or(AccessError::NotFound)?)?;
                let idea_id = basis["idea_id"]
                    .as_str()
                    .and_then(|id| id.parse().ok())
                    .ok_or(AccessError::NotFound)?;
                ensure!(
                    admitted.contains(&SourceProvenance::IdeaSeed {
                        run_id: run,
                        idea_id
                    }),
                    AccessError::NotFound
                );
            }
            Some("provenance")
                if matches!(
                    row[3].as_str(),
                    Some("missing_required" | "absent_first_review")
                ) =>
            {
                ()
            }
            Some("release") => {
                let released: Vec<SourceProvenance> =
                    serde_json::from_str(row[4].as_str().ok_or(AccessError::NotFound)?)?;
                ensure!(
                    released.iter().all(|edge| admitted.contains(edge)),
                    AccessError::NotFound
                );
            }
            _ => return Err(AccessError::NotFound.into()),
        }
        hashes.push(sha256_hex(&serde_json::to_vec(&row)?));
    }
    ensure!(&found == expected, AccessError::NotFound);
    hashes.sort_unstable();
    Ok((sha256_hex(&serde_json::to_vec(&hashes)?), names))
}

pub(super) fn seal(
    id: &str,
    run: &str,
    recipient: &str,
    version: i64,
    delivered: &str,
    time: &str,
    graph: &str,
) -> Result<String> {
    Ok(sha256_hex(&serde_json::to_vec(&(
        "confined_source_graph_v1",
        id,
        run,
        recipient,
        version,
        delivered,
        time,
        graph,
    ))?))
}

pub(super) async fn prepare(
    pool: &PgPool,
    receipt: &AuthorizationReceipt,
    rules: Option<&str>,
) -> Result<Snapshot> {
    let rules_sha256 = sha256_hex(rules.unwrap_or_default().as_bytes());
    let reached = generations(&receipt.sources);
    if reached.is_empty() {
        return Ok(Snapshot {
            metadata_sha256: sha256_hex(b"[]"),
            rules_sha256,
        });
    }
    let mut tx = crate::session_store::authority::native::begin(pool)
        .await?
        .ok_or(AccessError::NotFound)?;
    let result = metadata(&mut tx, &receipt.recipient, &reached, &receipt.sources).await?;
    tx.pg.rollback().await?;
    Ok(Snapshot {
        metadata_sha256: result.0,
        rules_sha256,
    })
}

async fn metadata(
    tx: &mut Tx,
    recipient: &Recipient,
    reached: &BTreeSet<i64>,
    expanded: &[SourceProvenance],
) -> Result<(String, BTreeSet<String>)> {
    let rows = sqlx::query_scalar(include_str!("graph_postgres.sql"))
        .bind(&tx.id)
        .bind(recipient.run_id().to_string())
        .bind(reached.iter().copied().collect::<Vec<_>>())
        .fetch(&mut *tx.pg);
    digest(rows, reached, recipient.run_id(), expanded).await
}

pub(super) async fn proof(
    tx: &mut Tx,
    scope: &ScopeRecord,
    receipt: &AuthorizationReceipt,
    rules: Option<&str>,
) -> Result<String> {
    let reached = generations(&receipt.sources);
    let metadata_sha256 = if reached.is_empty() {
        sha256_hex(b"[]")
    } else {
        metadata(tx, &receipt.recipient, &reached, &receipt.sources).await?.0
    };
    Ok(serde_json::to_string(&Graph {
        scope_id: scope.scope_id().to_owned(),
        expanded: receipt.sources.clone(),
        metadata_sha256,
        rules_sha256: sha256_hex(rules.unwrap_or_default().as_bytes()),
    })?)
}

pub(super) async fn record(
    conn: &mut PgConnection,
    scope: &ScopeRecord,
    receipt: &AuthorizationReceipt,
    delivered: &[SourceProvenance],
    snapshot: Snapshot,
) -> Result<(String, String)> {
    let run = receipt.recipient.run_id().to_string();
    let id = uuid::Uuid::new_v4().to_string();
    let time = chrono::Utc::now().to_rfc3339();
    let recipient = serde_json::to_string(&receipt.recipient)?;
    let sources = serde_json::to_string(delivered)?;
    let graph = serde_json::to_string(&Graph {
        scope_id: scope.scope_id().to_owned(),
        expanded: receipt.sources.clone(),
        metadata_sha256: snapshot.metadata_sha256,
        rules_sha256: snapshot.rules_sha256,
    })?;
    let pin = seal(
        &id,
        &run,
        &recipient,
        receipt.policy_version,
        &sources,
        &time,
        &graph,
    )?;
    let written = sqlx::query(
        "INSERT INTO review_source_release_admissions
         (admission_id,run_id,recipient_json,policy_version,sources_json,admitted_at,confined_graph_json)
         VALUES ($1,$2,$3,$4,$5,$6,$7)",
    )
    .bind(&id)
    .bind(run)
    .bind(recipient)
    .bind(receipt.policy_version)
    .bind(sources)
    .bind(time)
    .bind(graph)
    .execute(conn)
    .await?;
    ensure!(written.rows_affected() == 1, AccessError::NotFound);
    Ok((id, pin))
}

/// This function is called only after active() has matched the scope, claim,
/// immutable workflow, catalog, task payload, stage and controller epoch.
pub(in crate::repos) async fn confirmed_graph(
    tx: &mut Tx,
    scope: &ScopeRecord,
    roots: &[SourceReference],
    current: &Recipient,
    policy_version: i64,
    rules_sha256: &str,
    handoff: bool,
) -> Result<(Vec<SourceProvenance>, BTreeSet<String>)> {
    let (id, expected) = scope.admission.get().ok_or(AccessError::NotFound)?;
    let run = current.run_id().to_string();
    let recipient = serde_json::to_string(current)?;
    let (version, sources, time, graph): (i64, String, String, String) = sqlx::query_as(
        "SELECT (facts->>'policy_version')::BIGINT, facts->>'sources_json',
                facts->>'admitted_at',facts->>'confined_graph_json'
         FROM public.publication_guards WHERE store_id=$1
           AND relation='control_review_source_release_admissions' AND identity=$2
           AND facts->>'admission_id'=$2 AND facts->>'run_id'=$3
           AND facts->>'recipient_json'=$4 AND facts->>'recipient_shape_valid'='1'",
    )
    .bind(&tx.id)
    .bind(id)
    .bind(&run)
    .bind(&recipient)
    .fetch_optional(&mut *tx.pg)
    .await?
    .ok_or(AccessError::NotFound)?;
    ensure!(
        version >= 0
            && version <= policy_version
            && seal(id, &run, &recipient, version, &sources, &time, &graph)? == *expected,
        AccessError::NotFound
    );
    let graph: Graph = serde_json::from_str(&graph)?;
    // A nonblocking send may continue only the same disclosure. A provider
    // response can arrive later and must satisfy today's complete policy.
    ensure!(
        (version == policy_version && graph.rules_sha256 == rules_sha256)
            || (!handoff && version < policy_version),
        AccessError::StaleAuthorization
    );
    let delivered: Vec<SourceProvenance> = serde_json::from_str(&sources)?;
    ensure!(
        graph.scope_id == scope.scope_id()
            && graph.expanded.starts_with(&delivered)
            && delivered
                .iter()
                .filter_map(|edge| match edge {
                    SourceProvenance::WorkflowOutput { source } => Some(source),
                    _ => None,
                })
                .eq(roots),
        AccessError::NotFound
    );
    let reached = generations(&graph.expanded);
    let (hash, names) = if reached.is_empty() {
        (sha256_hex(b"[]"), BTreeSet::new())
    } else {
        metadata(tx, current, &reached, &graph.expanded).await?
    };
    ensure!(hash == graph.metadata_sha256, AccessError::NotFound);
    Ok((graph.expanded, names))
}
