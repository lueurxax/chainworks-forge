use std::collections::{BTreeMap, BTreeSet};

use crate::repos::execution_source_scopes::{ScopeRecord, ScopeStorage};
use crate::session_store::authority::native as authority;
use anyhow::{Context, Result};
use chrono::Utc;
use domain::ids::RunId;
use sqlx::{postgres::PgRow, Row, PgConnection, PgPool};

use super::{
    check_base, fingerprint, objects, publication, validate_request, CommitOutputs, OutputError,
};
use crate::write_class::WriteLane;
use crate::writer::{begin_registered_immediate_transaction, class_a_operation};

pub(super) mod native;
mod receipt;
pub use receipt::accepted_submission_generation;
mod recovery;
pub(super) use native::projected as projected_task;
pub(crate) use native::verify_private_submission;
#[cfg(test)]
mod native_tests;
pub use recovery::{current_submission, interrupted_submission};

#[derive(Debug)]
pub struct OutputSubmission {
    pub stage_execution_id: String,
    pub agent_execution_id: String,
    pub expected_generation: i64,
    pub idempotency_key: String,
    pub outputs: BTreeMap<String, String>,
}

pub(super) use crate::repos::execution_source_scopes::TaskPayload;

impl TaskPayload {
    pub(in crate::repos) async fn check_input_generation(
        &self,
        conn: &mut PgConnection,
        run_id: RunId,
        stage: &str,
        agent: &str,
    ) -> Result<()> {
        let outputs = BTreeMap::new();
        let req = CommitOutputs {
            run_id,
            stage_execution_id: stage,
            agent_execution_id: Some(agent),
            expected_generation: self.workflow_output_generation,
            idempotency_key: "",
            inputs: &[],
            outputs: &outputs,
        };
        let inputs = self.task_inputs.iter().map(String::as_str).collect();
        check_base(conn, &req, &inputs).await?;
        Ok(())
    }
}

/// Recover a private draft for this execution only. A draft can be incomplete
/// and is never visible to `read_at` or to transition predicates.
pub async fn read_submission(
    pool: &PgPool,
    run_id: RunId,
    stage_execution_id: &str,
    agent_execution_id: &str,
) -> Result<Option<OutputSubmission>> {
    if let Some(store) = crate::session_store::get(pool) {
        return native::read(pool, &store, run_id, stage_execution_id, agent_execution_id).await;
    }
    let mut conn = pool.acquire().await?;
    let row = sqlx::query(
        "SELECT stage_execution_id, agent_execution_id, expected_generation, idempotency_key, request_hash, output_hashes_json
         FROM workflow_output_submissions WHERE run_id = $1 AND stage_execution_id = $2 AND agent_execution_id = $3",
    ).bind(run_id.to_string()).bind(stage_execution_id).bind(agent_execution_id)
     .fetch_optional(&mut *conn).await?;
    drop(conn);
    if row.is_none() {
        publication::submission(pool, run_id, agent_execution_id, None, None).await?;
    }
    decode_submission(pool, run_id, row, None).await
}

/// Return an earlier private draft of the same frozen task for explicit repair.
/// A different run, task, stage or agent cannot contribute a correction basis.
pub async fn latest_submission_for_task(
    pool: &PgPool,
    run_id: RunId,
    stage_id: &str,
    agent_id: &str,
    task_name: &str,
    before_exec: &str,
) -> Result<Option<OutputSubmission>> {
    authority::visible(pool).await?;
    let latest = || {
        sqlx::query(
        "SELECT d.stage_execution_id, d.agent_execution_id, d.expected_generation, d.idempotency_key, d.request_hash, d.output_hashes_json
         FROM workflow_output_submissions d
         JOIN workflow_output_submission_origins origin ON origin.run_id=d.run_id
            AND origin.agent_execution_id=d.agent_execution_id AND origin.stage_execution_id=d.stage_execution_id
         JOIN agent_executions old ON old.id = d.agent_execution_id AND old.stage_execution_id = d.stage_execution_id
         JOIN stage_executions s ON s.id = d.stage_execution_id AND s.run_id = d.run_id
         JOIN agent_executions cur ON cur.id = $1 AND cur.agent_id = old.agent_id AND old.rowid < cur.rowid
         JOIN stage_executions cur_stage ON cur_stage.id = cur.stage_execution_id
                                        AND cur_stage.run_id = d.run_id AND cur_stage.stage_id = s.stage_id
                                        AND cur_stage.iteration = s.iteration
         JOIN artifact_source_generation_claims claim ON claim.run_id=d.run_id
            AND claim.stage_execution_id=cur_stage.id AND claim.agent_execution_id=cur.id
            AND claim.claim_state='active' AND claim.closed_at IS NULL
         JOIN work_items current_item ON current_item.id=claim.source_work_item_id
            AND current_item.run_id=d.run_id AND current_item.status='running'
         WHERE d.run_id = $2 AND s.stage_id = $3 AND old.agent_id = $4 AND d.task_name = $5
           AND forge.field(current_item.payload_json,'$.workflow_output_execution')=cur.id
           AND forge.field(current_item.payload_json,'$.task_name')=d.task_name
           AND jsonb_typeof(origin.task_payload_json::jsonb->'task_inputs')='array'
           AND origin.task_payload_json::jsonb->'task_inputs' = current_item.payload_json::jsonb->'task_inputs'
           AND jsonb_typeof(origin.task_payload_json::jsonb->'task_outputs')='array'
           AND origin.task_payload_json::jsonb->'task_outputs' = current_item.payload_json::jsonb->'task_outputs'
         ORDER BY old.rowid DESC LIMIT 1",
    ).bind(before_exec).bind(run_id.to_string()).bind(stage_id).bind(agent_id).bind(task_name)
    };
    let row = latest().fetch_optional(pool).await?;
    let draft = decode_submission(pool, run_id, row, None).await?;
    // The local claim must still be active after reading PostgreSQL and the object spool.
    if let Some(record) = &draft {
        let current = latest()
            .fetch_optional(pool)
            .await?
            .ok_or(OutputError::Scope)?;
        anyhow::ensure!(
            current.try_get::<String, _>("agent_execution_id")? == record.agent_execution_id,
            OutputError::Scope
        );
    }
    Ok(draft)
}

async fn decode_submission(
    pool: &PgPool,
    run: RunId,
    row: Option<PgRow>,
    recovered: Option<&str>,
) -> Result<Option<OutputSubmission>> {
    let Some(row) = row else {
        return Ok(None);
    };
    let raw: &str = row.try_get("output_hashes_json")?;
    publication::submission(
        pool,
        run,
        row.try_get("agent_execution_id")?,
        Some(publication::Submission {
            stage: row.try_get("stage_execution_id")?,
            generation: row.try_get("expected_generation")?,
            key: row.try_get("idempotency_key")?,
            request_hash: row.try_get("request_hash")?,
            output_hashes: raw,
        }),
        recovered,
    )
    .await?;
    let hashes: BTreeMap<String, String> = serde_json::from_str(raw)?;
    let mut conn = pool.acquire().await?;
    projected_task(&mut conn, run, row.try_get("agent_execution_id")?).await?;
    if let Some(store) = crate::session_store::get(pool) {
        drop(conn);
        let draft = native::read(
            pool,
            &store,
            run,
            row.try_get("stage_execution_id")?,
            row.try_get("agent_execution_id")?,
        )
        .await?
        .ok_or(OutputError::Corrupt)?;
        anyhow::ensure!(
            draft.expected_generation == row.try_get::<i64, _>("expected_generation")?
                && draft.idempotency_key == row.try_get::<&str, _>("idempotency_key")?
                && draft.outputs.len() == hashes.len()
                && draft
                    .outputs
                    .iter()
                    .all(|(name, value)| hashes.get(name).is_some_and(|hash| {
                        crate::evidence_spool::sha256_hex(value.as_bytes()) == *hash
                    })),
            OutputError::Corrupt
        );
        return Ok(Some(draft));
    }
    let mut outputs = BTreeMap::new();
    for (name, hash) in hashes {
        outputs.insert(name, objects::content(&mut conn, &hash).await?);
    }
    Ok(Some(OutputSubmission {
        stage_execution_id: row.try_get("stage_execution_id")?,
        agent_execution_id: row.try_get("agent_execution_id")?,
        expected_generation: row.try_get("expected_generation")?,
        idempotency_key: row.try_get("idempotency_key")?,
        outputs,
    }))
}

/// Return the claimed work item on first submission. On identical redelivery,
/// return the original result, including after the execution has terminated.
async fn admission(
    conn: &mut PgConnection,
    req: &CommitOutputs<'_>,
    digest: &str,
) -> Result<Option<TaskPayload>> {
    let run = req.run_id.to_string();
    let agent = req.agent_execution_id.ok_or(OutputError::Scope)?;
    if let Some((key, original)) = sqlx::query_as::<_, (String, String)>(
        "SELECT idempotency_key, request_hash FROM workflow_output_submissions
         WHERE run_id = $1 AND (idempotency_key = $2 OR agent_execution_id = $3) LIMIT 1",
    )
    .bind(&run)
    .bind(req.idempotency_key)
    .bind(agent)
    .fetch_optional(&mut *conn)
    .await?
    {
        if key == req.idempotency_key && original == digest {
            return Ok(None);
        }
        return Err(OutputError::IdempotencyConflict.into());
    }
    let task = active_task(conn, req).await?;
    validate_task(conn, req, &task).await?;
    Ok(Some(task))
}

async fn validate_task(
    conn: &mut PgConnection,
    req: &CommitOutputs<'_>,
    task: &TaskPayload,
) -> Result<()> {
    let allowed = task.allowed_outputs()?;
    if req
        .outputs
        .keys()
        .any(|name| !allowed.contains(name.as_str()))
    {
        return Err(OutputError::Undeclared.into());
    }
    let inputs = task.task_inputs.iter().map(String::as_str).collect();
    check_base(conn, req, &inputs).await?;
    super::proofs::validate(conn, req, false).await?;
    Ok(())
}

pub(super) async fn active_task(
    conn: &mut PgConnection,
    req: &CommitOutputs<'_>,
) -> Result<TaskPayload> {
    let agent = req.agent_execution_id.ok_or(OutputError::Scope)?;
    let row = crate::repos::execution_source_scopes::active_row(
        conn,
        req.run_id,
        req.stage_execution_id,
        agent,
        None,
    )
    .await?;
    let json: &str = row.try_get("payload_json")?;
    let task: TaskPayload = serde_json::from_str(json)?;
    if task.workflow_output_generation != req.expected_generation {
        return Err(OutputError::GenerationConflict.into());
    }
    Ok(task)
}

pub async fn submit(pool: &PgPool, req: &CommitOutputs<'_>) -> Result<()> {
    let store=crate::session_store::operator_owner(pool).await?.ok_or(OutputError::Scope)?;
    // Another run's COMMIT in flight is not an unknown outcome. Wait for it.
    crate::session_store::authority::native::wait_confirmed(&store).await?;
    let storage=ScopeStorage(store);
    submit_inner(&storage, req, Utc::now().timestamp_millis(), None, None).await
}

impl ScopeRecord {
    // Isolate the DB claim/epoch fences in the lower-level tests.
    #[cfg(test)]
    pub(crate) async fn submit(
        &self,
        idempotency_key: &str,
        outputs: &BTreeMap<String, String>,
        received_at_ms: i64,
    ) -> Result<()> {
        let visible = self.active().facts().visible_inputs.values().cloned().collect::<Vec<_>>();
        self.submit_scoped(idempotency_key, outputs, received_at_ms, Some(&visible), None).await
    }

    /// The broker supplies the complete trusted protected prompt provenance.
    pub async fn submit_with_agent_sources(
        &self,
        idempotency_key: &str,
        outputs: &BTreeMap<String, String>,
        received_at_ms: i64,
        sources: &[domain::review_context::SourceReference],
        report_first_arrival: impl FnOnce() + Send + 'static,
    ) -> Result<()> {
        self.submit_scoped(
            idempotency_key,
            outputs,
            received_at_ms,
            Some(sources),
            Some(Box::new(report_first_arrival)),
        )
        .await
    }

    async fn submit_scoped(
        &self,
        idempotency_key: &str,
        outputs: &BTreeMap<String, String>,
        received_at_ms: i64,
        sources: Option<&[domain::review_context::SourceReference]>,
        notice: Option<crate::writer::CommitNotice>,
    ) -> Result<()> {
        let facts = self.active().facts();
        let req = CommitOutputs {
            run_id: facts.run_id,
            stage_execution_id: &facts.stage_execution_id,
            agent_execution_id: Some(&facts.agent_execution_id),
            expected_generation: facts.generation,
            idempotency_key,
            inputs: &[],
            outputs,
        };
        submit_inner(
            &self.storage,
            &req,
            received_at_ms,
            Some((self, sources)),
            notice,
        )
        .await
    }
}

type Scope<'a> = Option<(
    &'a ScopeRecord,
    Option<&'a [domain::review_context::SourceReference]>,
)>;

// The public response deliberately hides authorization and storage details.
// Keep the diagnostic vocabulary closed even for driver and context errors.
fn submission_failure(error: &anyhow::Error) -> &'static str {
    use crate::{repos::review_source_access::AccessError, review_storage::StorageError};
    if let Some(output) = error.downcast_ref::<OutputError>() {
        return match output {
            OutputError::Scope => "scope",
            OutputError::InvalidRequest => "invalid",
            OutputError::Undeclared => "undeclared",
            OutputError::GenerationConflict => "generation",
            OutputError::IdempotencyConflict => "idempotency",
            OutputError::NotFound => "missing",
            OutputError::Corrupt => "corrupt",
        };
    }
    if let Some(storage) = error.downcast_ref::<StorageError>() {
        return match storage {
            StorageError::Unavailable => "unavailable",
            StorageError::Missing => "missing",
            StorageError::Integrity => "integrity",
            StorageError::RouteChanged => "route",
            StorageError::CandidateExpired => "expired",
        };
    }
    if let Some(driver) = error.downcast_ref::<sqlx::Error>() {
        return crate::review_storage::failure_class(driver);
    }
    if error.is::<AccessError>() {
        return "access";
    }
    if error.is::<serde_json::Error>() {
        return "encoding";
    }
    if error.is::<std::io::Error>() {
        return "io";
    }
    match error.to_string().as_str() {
        "publication_outcome_unknown" | "publication_commit_unknown" => "uncertain",
        "publication_owner_timeout" => "owner_timeout",
        "execution_commit_unconfirmed" => "unconfirmed",
        _ => "unknown",
    }
}

fn stopped(phase: &'static str) -> impl FnOnce(&anyhow::Error) {
    move |error| {
        tracing::warn!(target: "db::pool", phase, reason = submission_failure(error),
            "Native submission stopped");
    }
}

async fn submit_inner(
    storage: &ScopeStorage,
    req: &CommitOutputs<'_>,
    received_at_ms: i64,
    scope: Scope<'_>,
    arrival: Option<crate::writer::CommitNotice>,
) -> Result<()> {
    validate_request(req)?;
    let store=&storage.0;
    let (root,route)={
        // A provider can have performed external work before handing off
        // its draft. Bound the wait *before* opening the transaction. Never
        // cancel an in-flight COMMIT or classify an unknown outcome as new.
        let _admission = tokio::time::timeout(
            crate::review_storage::REMOTE_DEADLINE, store.publication_read(),
        ).await.map_err(|_| crate::review_storage::StorageError::Unavailable)
            .context("workflow_outputs.submit")?;
        let route = crate::session_store::authority::guards::route_for_store(store, req.run_id)
            .await
            .inspect_err(stopped("route"))?;
        (store.object_root.clone(), route)
    };
    let external: BTreeSet<String> = req
        .outputs
        .keys()
        .filter(|name| {
            route.backend == crate::review_storage::POSTGRES_BACKEND
                && crate::review_storage::is_review_output(name)
        })
        .cloned()
        .collect();
    let objects = objects::Objects::new_external(root, req.outputs, external.clone())?;
    // Frozen inputs are owned by the daemon and identical for the lifetime of
    // the execution. External clients never provide the trusted input set.
    let digest = fingerprint(req, &BTreeSet::new(), &objects)?;
        return native::submit(
            native::Writer::Broker(store),
            req,
            received_at_ms,
            scope,
            arrival,
            &digest,
            objects,
            &route,
            &external,
        )
        .await;
}
