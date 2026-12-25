//! Immutable workflow results. The engine is the sole acceptance authority.
//! MCP submits only private candidates, which are guarded by the claimed work item.
pub mod approval_link;
pub mod scoped_body_read;
#[cfg(test)]
mod crash_tests;
mod diagnostics;
pub mod drafts;
mod input_provenance;
pub mod native;
mod native_read;
pub(crate) use native_read::exact as exact_version;
pub(super) mod objects;
mod patch;
pub mod proofs;
pub use diagnostics::{read_diagnostic, store_diagnostic};
pub(crate) mod response;
mod submissions;
pub(crate) use submissions::verify_private_submission;
pub use submissions::{
    accepted_submission_generation,
    current_submission, interrupted_submission, latest_submission_for_task, read_submission, submit, OutputSubmission,
};

use std::collections::{BTreeMap, BTreeSet};

use anyhow::Result;
use chrono::Utc;
use domain::ids::RunId;
use serde::Serialize;
use sqlx::{Connection, Row, PgConnection, PgPool};

use crate::evidence_spool::sha256_hex;
use crate::review_storage::{self, bodies, candidates, routes, PreparedCandidate, StorageError};
use crate::session_store::authority::publication;
use crate::write_class::WriteLane;
use crate::writer::{begin_registered_immediate_transaction, class_a_operation};
use objects::{object_root, Objects};

#[derive(thiserror::Error, Debug)]
pub enum OutputError {
    #[error("invalid workflow output request")]
    InvalidRequest,
    #[error("workflow output execution is out of scope or no longer active")]
    Scope,
    #[error("workflow output is not declared for this execution")]
    Undeclared,
    #[error("workflow output generation conflict")]
    GenerationConflict,
    #[error("workflow output idempotency conflict")]
    IdempotencyConflict,
    #[error("workflow output version not found")]
    NotFound,
    #[error("workflow output integrity check failed")]
    Corrupt,
}

pub struct CommitOutputs<'a> {
    pub run_id: RunId,
    pub stage_execution_id: &'a str,
    pub agent_execution_id: Option<&'a str>,
    pub expected_generation: i64,
    pub idempotency_key: &'a str,
    pub inputs: &'a [String],
    pub outputs: &'a BTreeMap<String, String>,
}

#[derive(Debug, Serialize)]
pub struct OutputVersion {
    pub schema_version: u32,
    pub run_id: RunId,
    pub generation: i64,
    pub base_generation: i64,
    pub stage_execution_id: String,
    pub agent_execution_id: Option<String>,
    pub stage_id: String,
    pub iteration: i64,
    pub attempt_number: i64,
    pub inputs: Vec<String>,
    pub name: String,
    pub sha256: String,
    pub content: String,
}

pub async fn current_generation(pool: &PgPool, run_id: RunId) -> Result<i64> {
    if let Some(head) = native_read::head(pool, run_id).await? {
        return Ok(head);
    }
    let projected = head(&mut *pool.acquire().await?, run_id).await?;
    publication::head(pool, run_id, projected).await
}

/// Read a daemon-created artifact pointer within its owner run. A pointer
/// identifies the producing generation, never a later visible snapshot.
pub async fn read_artifact_uri(
    pool: &PgPool,
    run_id: RunId,
    uri: &str,
) -> Result<OutputVersion> {
    let (generation, name) = artifact_key(run_id, uri)?;
    let record = read_at(pool, run_id, name, generation)
        .await?
        .ok_or(OutputError::NotFound)?;
    if record.generation != generation {
        return Err(OutputError::NotFound.into());
    }
    Ok(record)
}

pub fn artifact_key(run_id: RunId, uri: &str) -> Result<(i64, &str)> {
    let prefix = format!("chainworks://runs/{run_id}/workflow-outputs/");
    let (generation, name) = uri
        .strip_prefix(&prefix)
        .and_then(|tail| tail.split_once('/'))
        .ok_or(OutputError::Scope)?;
    let generation: i64 = generation
        .parse()
        .map_err(|_| OutputError::InvalidRequest)?;
    if generation < 1 || name.is_empty() {
        return Err(OutputError::InvalidRequest.into());
    }
    Ok((generation, name))
}

async fn head(conn: &mut PgConnection, run_id: RunId) -> Result<i64> {
    let value = sqlx::query_scalar(
        "SELECT COALESCE((SELECT MAX(generation) FROM workflow_output_generations WHERE run_id = r.id), 0)
         FROM runs r WHERE r.id = $1",
    )
    .bind(run_id.to_string())
    .fetch_optional(conn)
    .await?;
    value.ok_or_else(|| OutputError::NotFound.into())
}

/// Resolve an accepted version without loading its object bytes. The native
/// file consumer uses the returned identity and checksum to verify its pinned
/// catalog. The returned `content` is empty.
pub async fn read_at_metadata(
    pool: &PgPool,
    run_id: RunId,
    name: &str,
    at_generation: i64,
) -> Result<Option<OutputVersion>> {
    if let native_read::Read::Settled(record) =
        native_read::version(pool, run_id, name, at_generation, false).await?
    {
        return Ok(record);
    }
    let projected = read_at_metadata_conn(&mut *pool.acquire().await?, run_id, name, at_generation).await?;
    publication::version(pool, run_id, name, at_generation, projected.as_ref(), None).await?;
    Ok(projected)
}

/// Read the version visible at a particular accepted run frontier. A future
/// frontier is never interpreted as a request for the current head.
pub async fn read_at(
    pool: &PgPool,
    run_id: RunId,
    name: &str,
    at_generation: i64,
) -> Result<Option<OutputVersion>> {
    if let native_read::Read::Settled(record) =
        native_read::version(pool, run_id, name, at_generation, true).await?
    {
        return Ok(record);
    }
    let mut conn = pool.acquire().await?;
    let Some(mut record) = read_at_metadata_conn(&mut conn, run_id, name, at_generation).await?
    else {
        drop(conn);
        publication::version(pool,run_id,name,at_generation,None,None).await?;
        return Ok(None);
    };
    let route = routes::route_conn(&mut conn, run_id).await?;
    if route.backend == review_storage::POSTGRES_BACKEND && review_storage::is_review_output(name) {
        let location = candidates::location_tx(&mut conn, run_id, name, record.generation)
            .await?
            .ok_or(StorageError::Missing)?;
        anyhow::ensure!(location.reference.sha256 == record.sha256, StorageError::Integrity);
        let backend = review_storage::backend_for_conn(&mut conn)
            .await?
            .ok_or(StorageError::Unavailable)?;
        let body_root = bodies::root_for_conn(&mut conn).await?;
        drop(conn);
        publication::version(pool,run_id,name,at_generation,Some(&record),Some(&location)).await?;
        let bytes = candidates::read_postgres(&backend, run_id, name, &location).await?;
        review_storage::body_cache::remember(&body_root, &location.reference, &bytes)?;
        record.content = String::from_utf8(bytes).map_err(|_| StorageError::Integrity)?;
    } else {
        let read = objects::prepare_read(&mut conn, &record.sha256).await?;
        drop(conn);
        publication::version(pool,run_id,name,at_generation,Some(&record),None).await?;
        record.content = read.read_detached().await?;
    }
    Ok(Some(record))
}

/// Validate and pin only an exact accepted review body while repairing a
/// missing version index. No bytes escape this boundary. The caller must
/// recheck the same manifest and recipient policy before any delivery.
pub async fn pin_retained_review_body(
    conn: &mut PgConnection,
    source: &domain::review_context::SourceReference,
) -> Result<()> {
    anyhow::ensure!(review_storage::body_cache::in_preflight()
        && !conn.is_in_transaction() && review_storage::is_review_output(&source.name)
        && source.producing_generation > 0, OutputError::Scope);
    source.validate()?;
    objects::content_for_output(conn, source.run_id, &source.name,
        source.producing_generation, &source.source_sha256).await?;
    Ok(())
}

pub async fn read_at_conn(
    conn: &mut PgConnection,
    run_id: RunId,
    name: &str,
    at_generation: i64,
) -> Result<Option<OutputVersion>> {
    let Some(mut record) = read_at_metadata_conn(conn, run_id, name, at_generation).await? else {
        return Ok(None);
    };
    // Internal P113 validators use verified scoped memory populated outside
    // settlement. A miss defers bounded prefetch; this path performs neither
    // filesystem nor PostgreSQL reads for remotely placed bodies.
    record.content =
        objects::content_for_output(conn, run_id, name, record.generation, &record.sha256).await?;
    Ok(Some(record))
}

pub async fn read_at_metadata_conn(
    conn: &mut PgConnection,
    run_id: RunId,
    name: &str,
    at_generation: i64,
) -> Result<Option<OutputVersion>> {
    if at_generation < 0 || at_generation > head(conn, run_id).await? {
        return Err(OutputError::GenerationConflict.into());
    }
    let row = sqlx::query(
        "SELECT v.generation, v.sha256, g.base_generation, g.stage_execution_id, g.agent_execution_id,
                g.inputs_json, s.stage_id, s.iteration, s.attempt_number
         FROM workflow_output_versions v
         JOIN workflow_output_generations g ON g.run_id = v.run_id AND g.generation = v.generation
         JOIN stage_executions s ON s.id = g.stage_execution_id AND s.run_id = g.run_id
         WHERE v.run_id = $1 AND v.name = $2 AND v.generation <= $3
           AND NOT EXISTS (SELECT 1 FROM workflow_output_absences x WHERE x.run_id=v.run_id
               AND x.name=v.name AND x.generation > v.generation AND x.generation <= $3)
         ORDER BY v.generation DESC LIMIT 1",
    )
    .bind(run_id.to_string())
    .bind(name)
    .bind(at_generation)
    .fetch_optional(&mut *conn)
    .await?;
    let Some(row) = row else {
        return Ok(None);
    };
    let sha256 = row.try_get::<String, _>("sha256")?;
    Ok(Some(OutputVersion {
        schema_version: 1,
        run_id,
        generation: row.try_get("generation")?,
        base_generation: row.try_get("base_generation")?,
        stage_execution_id: row.try_get("stage_execution_id")?,
        agent_execution_id: row.try_get("agent_execution_id")?,
        stage_id: row.try_get("stage_id")?,
        iteration: row.try_get("iteration")?,
        attempt_number: row.try_get("attempt_number")?,
        inputs: serde_json::from_str(row.try_get("inputs_json")?)?,
        name: name.to_owned(),
        sha256,
        content: String::new(),
    }))
}

pub struct PreparedCommit<'a> {
    req: &'a CommitOutputs<'a>,
    objects: Objects<'a>,
    inputs: BTreeSet<&'a str>,
    request_hash: String,
    advisories: BTreeMap<&'a str, (Option<String>, Option<String>)>,
    candidate: Option<PreparedCandidate>,
    route: Option<routes::Route>,
    replay_generation: Option<i64>,
}

#[cfg(test)]
impl PreparedCommit<'_> {
    pub(crate) fn confirmed_replay(&self) -> Option<i64> {
        self.replay_generation
    }
}

impl<'a> PreparedCommit<'a> {
    fn new(req: &'a CommitOutputs<'a>, objects: Objects<'a>) -> Result<Self> {
        validate_request(req)?;
        if req.outputs.is_empty() {
            return Err(OutputError::InvalidRequest.into());
        }
        let inputs = req.inputs.iter().map(String::as_str).collect();
        let request_hash = fingerprint(req, &inputs, &objects)?;
        let advisories = req
            .outputs
            .iter()
            .filter_map(|(name, body)| {
                let json: serde_json::Value = serde_json::from_str(body).ok()?;
                let hint = |key: &str, alias: &str| {
                    json.get(key)
                        .or_else(|| json.get(alias))
                        .and_then(|v| v.as_str())
                        .filter(|s| !s.trim().is_empty())
                        .map(str::to_owned)
                };
                let stage = hint("next_stage", "nextStage");
                let action = hint("next_action", "nextAction");
                (stage.is_some() || action.is_some()).then_some((name.as_str(), (stage, action)))
            })
            .collect();
        Ok(Self {
            req,
            objects,
            inputs,
            request_hash,
            advisories,
            candidate: None,
            route: None,
            replay_generation: None,
        })
    }
}

fn validate_request(req: &CommitOutputs<'_>) -> Result<()> {
    if req.expected_generation < 0
        || req.idempotency_key.is_empty()
        || req.idempotency_key.len() > 1024
    {
        return Err(OutputError::InvalidRequest.into());
    }
    Ok(())
}

fn fingerprint(
    req: &CommitOutputs<'_>,
    inputs: &BTreeSet<&str>,
    objects: &Objects<'_>,
) -> Result<String> {
    publication_fingerprint(
        req.run_id,
        req.stage_execution_id,
        req.agent_execution_id,
        req.expected_generation,
        inputs,
        &objects.hashes,
    )
}

/// Original P117 request identity. Recovery uses the same canonical field
/// order and sorted names as acceptance, without opening any output bodies.
pub(super) fn publication_fingerprint(
    run: RunId,
    stage: &str,
    agent: Option<&str>,
    base: i64,
    inputs: &BTreeSet<&str>,
    hashes: &BTreeMap<&str, String>,
) -> Result<String> {
    let serialized = serde_json::to_vec(&(run, stage, agent, base, inputs, hashes))?;
    Ok(sha256_hex(&serialized))
}

/// Both native producers freeze identical inputs, absences and body identities.
fn candidate_manifest(
    prepared: &PreparedCommit<'_>,
    route:&routes::Route,
    task:Option<submissions::TaskPayload>,
    sources:BTreeMap<String,candidates::SourceBasis>,
    extracted_decisions: review_storage::decisions::ExtractedDecisions,
)->Result<(candidates::Manifest,BTreeMap<String,Vec<u8>>)> {
    let req = prepared.req;
    let mut inputs: BTreeSet<String> = req.inputs.iter().cloned().collect();
    let mut absences = BTreeSet::new();
    if let Some(task) = task {
        inputs.extend(task.task_inputs);
        for declared in task.declared_outputs {
            if let Some(alias) = declared.companion_output_name {
                if req.outputs.contains_key(&declared.output_name)
                    && !req.outputs.contains_key(&alias)
                {
                    absences.insert(alias);
                }
            }
        }
    }
    let remote_outputs: BTreeSet<String> = req
        .outputs
        .keys()
        .filter(|name| {
            route.backend == review_storage::POSTGRES_BACKEND
                && review_storage::is_review_output(name)
        })
        .cloned()
        .collect();
    // The route owns the index even when all bodies are ordinary
    // workflow objects. Their location never selects a database.
    let manifest = candidates::Manifest {
        schema_version: 1,
        run_id: req.run_id.to_string(),
        backend: route.backend.clone(),
        expected_generation: req.expected_generation,
        inputs: inputs.into_iter().collect(),
        absences: absences.into_iter().collect(),
        sources,
        remote_outputs,
        decisions: extracted_decisions.fragments,
        outputs: req
            .outputs
            .iter()
            .map(|(name, value)| {
                (
                    name.clone(),
                    bodies::BodyRef {
                        access_scope_id: format!("workflow-output:{}/{}", req.run_id, name),
                        sha256: prepared.objects.hashes[name.as_str()].clone(),
                        size_bytes: value.len() as i64,
                        mime_type: "text/plain; charset=utf-8".to_owned(),
                    },
                )
            })
            .collect(),
    };
    Ok((manifest,extracted_decisions.bytes))
}

/// Hash and durably install large objects before acquiring the writer barrier.
pub async fn prepare<'a>(
    pool: &PgPool,
    req: &'a CommitOutputs<'a>,
) -> Result<PreparedCommit<'a>> {
    let owner = crate::session_store::get(pool);
    let root = match &owner {
        Some(store) => store.object_root.clone(),
        None => object_root(&mut *pool.acquire().await?).await?,
    };
    let mut prepared = PreparedCommit::new(req, Objects::new(root, req.outputs)?)?;
    // Parse outside admission. A replay still returns before interpreting
    // the parsed result, and the final transaction rechecks every fence.
    let decisions = review_storage::decisions::extract(req.run_id, req.outputs);
    let (route, task, sources, body_root, reservation) = if let Some(store) = &owner {
        use crate::session_store::authority::guards;
        let native::Basis { task, sources, mut reservation } =
            native::basis(pool, req, &mut prepared).await?;
        if prepared.replay_generation.is_some() { return Ok(prepared); }
        let route = match reservation.as_mut() {
            Some(tx) => guards::route_in_transaction(tx, req.run_id).await?,
            None => guards::route(pool, req.run_id).await?,
        };
        anyhow::ensure!(route.state=="active",StorageError::RouteChanged);
        (route, task, sources, store.body_root.clone(), reservation)
    } else {
        let mut conn = pool.acquire().await?;
        // Replay precedes route and task liveness checks. A bound store must
        // confirm the exact existing generation before it can be returned.
        if let Some(generation) = replay_tx(&mut conn, req, &prepared.request_hash).await? {
            drop(conn);
            publication::replay(pool, req.run_id, req.idempotency_key, generation, &prepared.request_hash, &prepared.objects.hashes).await?;
            prepared.replay_generation = Some(generation);
            return Ok(prepared);
        }
        super::review_source_access::require_source_production(&mut conn).await?;
        proofs::validate(&mut conn, req, true).await?;
        let route = routes::route_conn(&mut conn, req.run_id).await?;
        anyhow::ensure!(route.state == "active", StorageError::RouteChanged);
        let task = if req.agent_execution_id.is_some() {
            Some(submissions::active_task(&mut conn, req).await?)
        } else {
            None
        };
        let mut inputs:BTreeSet<_>=req.inputs.iter().cloned().collect();
        if let Some(task)=&task { inputs.extend(task.task_inputs.iter().cloned()); }
        let mut sources = BTreeMap::new();
        for input in &inputs {
            if let Some(value) =
                read_at_metadata_conn(&mut conn, req.run_id, input, req.expected_generation).await?
            {
                sources.insert(
                    input.clone(),
                    candidates::SourceBasis {
                        generation: value.generation,
                        sha256: value.sha256,
                    },
                );
            }
        }
        let body_root = bodies::root_for_conn(&mut conn).await?;
        (route, task, sources, body_root, None)
    };
    let (manifest, decision_bytes) = candidate_manifest(&prepared, &route, task, sources, decisions?)?;
    // Exact validation preflights and the bounded worker warm required history.
    // Fresh preparation materializes this request without scanning unrelated versions.
    let candidate = match reservation {
        Some(tx) => candidates::reserve_postgres(
            tx, &route, manifest, req.idempotency_key, &prepared.request_hash,
        ).await?,
        None => candidates::reserve(
            pool, &route, manifest, req.idempotency_key, &prepared.request_hash,
        ).await?,
    };
    // A PostgreSQL review object can own the shared digest row without an
    // inline value. An ordinary output with the same bytes must remain readable
    // from its own spool, independently of registration order and body cache.
    let remote_hashes = candidate.manifest.remote_outputs.iter()
        .map(|name| prepared.objects.hashes[name.as_str()].clone())
        .collect();
    prepared.objects.require_private_spool(&remote_hashes);
    // Reservation is durably committed before either body producer starts.
    prepared
        .objects
        .make_durable_except(&candidate.manifest.remote_outputs)
        .await?;
    if candidate.manifest.requires_postgres_bodies() {
        let remote = candidates::publish_postgres(pool, &candidate, req.outputs);
        let published = if owner.is_some() {
            // The producer checks its lease after acquiring the PostgreSQL
            // candidate lock, verifies the rows and commits synchronously.
            // Validation pins carry no durability or release authority.
            candidate.retain_for_validation(&body_root, req.outputs, &decision_bytes)?;
            remote.await
        } else {
            let local = async {
                let owner =
                    review_storage::cleanup::producer_lock(&body_root, &candidate.candidate_id)
                        .await?;
                candidates::ensure_publication_lease(pool, &candidate).await?;
                for name in &candidate.manifest.remote_outputs {
                    bodies::put_prepared(
                        &body_root,
                        &candidate.manifest.outputs[name],
                        req.outputs[name].as_bytes(),
                        &owner,
                    )
                    .await?;
                }
                for (id, fragment) in &candidate.manifest.decisions {
                    bodies::put_prepared(
                        &body_root,
                        &fragment.body,
                        &decision_bytes[id],
                        &owner,
                    )
                    .await?;
                }
                Ok::<_, anyhow::Error>(())
            };
            // Unbound stores also own a local recovery spool. Drain both
            // producers even on error so retries can reuse their results.
            let (spooled, published) = tokio::join!(local, remote);
            spooled.and(published)
        };
        if let Err(error) = published {
            if owner.is_some() {
                if let Some(generation) = native::confirmed_replay(pool, &prepared).await? {
                    prepared.replay_generation = Some(generation);
                    return Ok(prepared);
                }
                return Err(error);
            }
            let mut conn = pool.acquire().await?;
            if let Some(generation) = replay_tx(&mut conn, req, &prepared.request_hash).await? {
                drop(conn);
                publication::replay(pool, req.run_id, req.idempotency_key, generation, &prepared.request_hash, &prepared.objects.hashes).await?;
                prepared.replay_generation = Some(generation);
                return Ok(prepared);
            }
            return Err(error);
        }
    }
    candidates::mark_prepared(pool, &candidate).await?;
    prepared.route = Some(route);
    prepared.candidate = Some(candidate);
    Ok(prepared)
}

pub async fn commit(pool: &PgPool, req: &CommitOutputs<'_>) -> Result<i64> {
    let prepared = prepare(pool, req).await?;
    let op = class_a_operation(
        "workflow_outputs.commit",
        WriteLane::CriticalBarrier,
        req.idempotency_key,
    );
    let mut tx =
        begin_registered_immediate_transaction(pool, op, "workflow_outputs.commit").await?;
    let generation = commit_prepared_tx(&mut tx, &prepared).await?;
    tx.commit().await?;
    Ok(generation)
}

/// For an engine transaction that already holds the writer. For large payloads,
/// prepare before acquiring the transaction and call `commit_prepared_tx`.
pub async fn commit_tx(conn: &mut PgConnection, req: &CommitOutputs<'_>) -> Result<i64> {
    let mut prepared =
        PreparedCommit::new(req, Objects::new(object_root(conn).await?, req.outputs)?)?;
    if let Some(generation) = replay_tx(conn, req, &prepared.request_hash).await? {
        return Ok(generation);
    }
    super::review_source_access::require_source_production(conn).await?;
    // Streaming payloads must be verified outside the settlement writer.
    proofs::require_preparation(req)?;
    let route = routes::route_conn(conn, req.run_id).await?;
    let embedded_decisions = review_storage::decisions::extract(req.run_id, req.outputs)?;
    anyhow::ensure!(
        route.state == "active"
            && route.backend == review_storage::POSTGRES_BACKEND
            && (req
                    .outputs
                    .keys()
                    .all(|name| !review_storage::is_review_output(name))
                    && embedded_decisions.fragments.is_empty()),
        StorageError::RouteChanged
    );
    prepared.route = Some(route);
    prepared.objects.make_durable().await?;
    commit_prepared_tx(conn, &prepared).await
}

/// Atomic with the caller's settlement transaction, including execution status.
pub async fn commit_prepared_tx(
    conn: &mut PgConnection,
    prepared: &PreparedCommit<'_>,
) -> Result<i64> {
    anyhow::ensure!(
        conn.is_in_transaction(),
        "workflow output acceptance requires a writer transaction"
    );
    let req = prepared.req;
    let run = req.run_id.to_string();
    if let Some(generation) = replay_tx(conn, req, &prepared.request_hash).await? {
        return Ok(generation);
    }
    super::review_source_access::require_source_production(conn).await?;
    if prepared.replay_generation.is_some() {
        return Err(OutputError::Corrupt.into());
    }
    if let Some(candidate) = &prepared.candidate {
        candidates::verify_for_acceptance_tx(conn, candidate).await?;
    } else if let Some(route) = &prepared.route {
        anyhow::ensure!(
            &routes::route_conn(conn, req.run_id).await? == route && route.state == "active",
            StorageError::RouteChanged
        );
    }
    let active: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM stage_executions s JOIN runs r ON r.id = s.run_id
          WHERE s.id = $1 AND s.run_id = $2 AND r.status NOT IN ('completed','cancelled','failed','cancelling')
            AND r.cancellation_requested_at IS NULL
            AND s.status NOT IN ('completed','failed','skipped')
            AND ($3::text IS NULL OR EXISTS (SELECT 1 FROM agent_executions a
              WHERE a.id = $3 AND a.stage_execution_id = s.id AND a.status = 'running')))",
    ).bind(req.stage_execution_id).bind(&run).bind(req.agent_execution_id).fetch_one(&mut *conn).await?;
    if !active {
        return Err(OutputError::Scope.into());
    }
    let task = if req.agent_execution_id.is_some() {
        Some(submissions::active_task(conn, req).await?)
    } else {
        None
    };
    let mut accepted_inputs = prepared.inputs.clone();
    let mut absences = BTreeSet::new();
    if let Some(task) = &task {
        // The task declaration owns its read set and optional companions even
        // if a caller only sent a subset of names in the transport payload.
        accepted_inputs.extend(task.task_inputs.iter().map(String::as_str));
        for declared in &task.declared_outputs {
            if let Some(alias) = &declared.companion_output_name {
                if req.outputs.contains_key(&declared.output_name)
                    && !req.outputs.contains_key(alias)
                {
                    absences.insert(alias.as_str());
                }
            }
        }
    }
    let read_set = accepted_inputs.union(&absences).copied().collect();
    let current = check_base(conn, req, &read_set).await?;
    let generation = current
        .checked_add(1)
        .ok_or(OutputError::GenerationConflict)?;
    let local_candidate;
    let candidate = if let Some(candidate) = &prepared.candidate {
        anyhow::ensure!(
            candidate.manifest.inputs
                == accepted_inputs
                    .iter()
                    .map(|name| (*name).to_owned())
                    .collect::<Vec<_>>()
                && candidate.manifest.absences
                    == absences
                        .iter()
                        .map(|name| (*name).to_owned())
                        .collect::<Vec<_>>(),
            StorageError::Integrity
        );
        candidate
    } else {
        let route = prepared.route.as_ref().ok_or(StorageError::RouteChanged)?;
        let mut sources = BTreeMap::new();
        for name in &accepted_inputs {
            if let Some(value) =
                read_at_metadata_conn(conn, req.run_id, name, req.expected_generation).await?
            {
                sources.insert(
                    (*name).to_owned(),
                    candidates::SourceBasis {
                        generation: value.generation,
                        sha256: value.sha256,
                    },
                );
            }
        }
        let manifest = candidates::Manifest {
            schema_version: 1,
            run_id: run.clone(),
            backend: review_storage::POSTGRES_BACKEND.to_owned(),
            expected_generation: req.expected_generation,
            inputs: accepted_inputs
                .iter()
                .map(|name| (*name).to_owned())
                .collect(),
            absences: absences.iter().map(|name| (*name).to_owned()).collect(),
            sources,
            remote_outputs: BTreeSet::new(),
            decisions: review_storage::decisions::extract(req.run_id, req.outputs)?.fragments,
            outputs: req
                .outputs
                .iter()
                .map(|(name, value)| {
                    (
                        name.clone(),
                        bodies::BodyRef {
                            access_scope_id: format!("workflow-output:{}/{}", req.run_id, name),
                            sha256: sha256_hex(value.as_bytes()),
                            size_bytes: value.len() as i64,
                            mime_type: "text/plain; charset=utf-8".to_owned(),
                        },
                    )
                })
                .collect(),
        };
        local_candidate = candidates::local_candidate_tx(
            conn,
            route,
            manifest,
            req.idempotency_key,
            &prepared.request_hash,
        )
        .await?;
        &local_candidate
    };
    prepared
        .objects
        .register_partitioned(conn, &candidate.manifest.remote_outputs)
        .await?;
    sqlx::query(
        "INSERT INTO workflow_output_generations
         (run_id, generation, stage_execution_id, agent_execution_id, base_generation, inputs_json,
          idempotency_key, request_hash, created_at) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)",
    )
    .bind(&run)
    .bind(generation)
    .bind(req.stage_execution_id)
    .bind(req.agent_execution_id)
    .bind(req.expected_generation)
    .bind(serde_json::to_string(&accepted_inputs)?)
    .bind(req.idempotency_key)
    .bind(&prepared.request_hash)
    .bind(Utc::now().to_rfc3339())
    .execute(&mut *conn)
    .await?;
    input_provenance::record_tx(conn, req, generation, &accepted_inputs, task.as_ref()).await?;
    for name in absences {
        sqlx::query(
            "INSERT INTO workflow_output_absences (run_id, name, generation) VALUES ($1, $2, $3)",
        )
        .bind(&run)
        .bind(name)
        .bind(generation)
        .execute(&mut *conn)
        .await?;
    }
    for (name, hash) in &prepared.objects.hashes {
        let advisory = prepared.advisories.get(*name);
        sqlx::query(
            "INSERT INTO workflow_output_versions
             (run_id,generation,name,sha256,next_stage_hint,next_action_hint) VALUES ($1,$2,$3,$4,$5,$6)",
        )
        .bind(&run)
        .bind(generation)
        .bind(*name)
        .bind(hash)
        .bind(advisory.and_then(|(stage, _)| stage.as_deref()))
        .bind(advisory.and_then(|(_, action)| action.as_deref()))
        .execute(&mut *conn)
        .await?;
    }
    proofs::accept_tx(conn, req, generation).await?;
    candidates::accept_tx(conn, candidate, generation).await?;
    Ok(generation)
}

async fn replay_tx(
    conn: &mut PgConnection,
    req: &CommitOutputs<'_>,
    request_hash: &str,
) -> Result<Option<i64>> {
    if let Some((generation,digest))=sqlx::query_as::<_,(i64,String)>(
        "SELECT generation,request_hash FROM workflow_output_generations WHERE run_id=$1 AND idempotency_key=$2")
        .bind(req.run_id.to_string()).bind(req.idempotency_key).fetch_optional(conn).await? {
        if digest!=request_hash {return Err(OutputError::IdempotencyConflict.into());}
        return Ok(Some(generation));
    }
    Ok(None)
}

/// Verify the same work-item grant and inputs used for accepting outputs at the
/// point a native adapter acquires authority to start its external write.
pub async fn verify_dispatch_basis(
    conn: &mut PgConnection,
    run_id: RunId,
    stage: &str,
    execution: &str,
    generation: i64,
    inputs: &[String],
) -> Result<()> {
    let outputs = BTreeMap::new();
    let req = CommitOutputs {
        run_id,
        stage_execution_id: stage,
        agent_execution_id: Some(execution),
        expected_generation: generation,
        idempotency_key: "",
        inputs,
        outputs: &outputs,
    };
    let task = submissions::active_task(conn, &req).await?;
    let inputs = task
        .task_inputs
        .iter()
        .chain(inputs)
        .map(String::as_str)
        .collect();
    check_base(conn, &req, &inputs).await?;
    Ok(())
}

async fn check_base(
    conn: &mut PgConnection,
    req: &CommitOutputs<'_>,
    inputs: &BTreeSet<&str>,
) -> Result<i64> {
    let current = head(conn, req.run_id).await?;
    if current < req.expected_generation {
        return Err(OutputError::GenerationConflict.into());
    }
    if current > req.expected_generation {
        // Sibling tasks may publish unrelated results from the same snapshot.
        // A changed input (notably a review backlog) or destination invalidates it.
        let names: BTreeSet<&str> = inputs
            .iter()
            .copied()
            .chain(req.outputs.keys().map(String::as_str))
            .collect();
        let stale: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM workflow_output_versions WHERE run_id = $1
             AND name IN (SELECT value FROM forge.entries($2)) AND generation > $3)
             OR EXISTS(SELECT 1 FROM workflow_output_absences WHERE run_id = $1
             AND name IN (SELECT value FROM forge.entries($2)) AND generation > $3)",
        )
        .bind(req.run_id.to_string())
        .bind(serde_json::to_string(&names)?)
        .bind(req.expected_generation)
        .fetch_one(conn)
        .await?;
        if stale {
            return Err(OutputError::GenerationConflict.into());
        }
    }
    Ok(current)
}
