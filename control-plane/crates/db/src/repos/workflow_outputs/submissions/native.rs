//! Private responses are committed by PostgreSQL. The full protected source
//! graph, when needed, is checked under the shared policy admission guard.
use super::*;
use crate::{
    evidence_spool::sha256_hex,
    review_storage::{bounded, StorageError},
    session_store::authority::guards,
};
use anyhow::ensure;
use domain::review_context::SourceReference;
use serde_json::{json, Value};

mod drafts;
pub(super) mod recovery;
mod sources;

#[derive(Clone,Copy)]
pub(in crate::repos::workflow_outputs) enum Writer<'a> {
    Broker(&'a std::sync::Arc<crate::session_store::Store>),
    Execution(&'a super::super::response::Response<'a>),
}

const DIGEST: &str = "submission_receipt_sha256";
const PLACEMENT: &str = "postgres_draft_names";

/// The request fingerprint intentionally omits the arrival time and
/// idempotency key. Bind those and the exact frozen origin independently.
fn receipt_sha256(
    submission: &Value,
    item: &str,
    task: &TaskPayload,
    remote: &BTreeSet<String>,
) -> Result<String> {
    let fields = [
        "run_id",
        "stage_execution_id",
        "agent_execution_id",
        "task_name",
        "expected_generation",
        "idempotency_key",
        "request_hash",
        "output_hashes_json",
        "created_at",
        "received_at_ms",
    ]
    .map(|key| &submission[key]);
    Ok(sha256_hex(&serde_json::to_vec(&(
        "private_submission_v2",
        fields,
        item,
        task,
        remote,
    ))?))
}

pub(crate) fn verify_private_submission(
    submission: &Value,
    origin: &Value,
) -> Result<BTreeSet<String>> {
    Ok(verify_receipt(submission, origin)?.1)
}

fn verify_receipt(submission: &Value, origin: &Value) -> Result<(Value, BTreeSet<String>)> {
    for field in ["run_id", "stage_execution_id", "agent_execution_id"] {
        ensure!(
            origin[field].is_string() && origin[field] == submission[field],
            StorageError::Integrity
        );
    }
    let item = origin["source_work_item_id"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or(StorageError::Integrity)?;
    let raw = origin["task_payload_json"]
        .as_str()
        .ok_or(StorageError::Integrity)?;
    let mut payload: Value = serde_json::from_str(raw)?;
    let seal = payload
        .as_object_mut()
        .and_then(|object| object.remove(DIGEST))
        .ok_or(StorageError::Integrity)?;
    let names = payload
        .as_object_mut()
        .and_then(|object| object.remove(PLACEMENT))
        .ok_or(StorageError::Integrity)?;
    let remote: BTreeSet<String> = serde_json::from_value(names.clone())?;
    ensure!(
        serde_json::to_value(&remote)? == names,
        StorageError::Integrity
    );
    let task: TaskPayload = serde_json::from_value(payload.clone())?;
    ensure!(
        serde_json::to_value(&task)? == payload
            && submission["task_name"] == task.task_name
            && submission["expected_generation"] == task.workflow_output_generation
            && seal == receipt_sha256(submission, item, &task, &remote)?,
        StorageError::Integrity
    );
    let hashes: BTreeMap<String, String> = serde_json::from_str(
        submission["output_hashes_json"]
            .as_str()
            .ok_or(StorageError::Integrity)?,
    )?;
    let allowed = task.allowed_outputs()?;
    ensure!(
        hashes.keys().all(|name| allowed.contains(name.as_str()))
            && (remote.is_empty()
                || remote.iter().eq(hashes
                    .keys()
                    .filter(|name| crate::review_storage::is_review_output(name)))),
        StorageError::Integrity
    );
    let values = hashes
        .iter()
        .map(|(name, hash)| (name.as_str(), hash.clone()))
        .collect();
    let fingerprint = super::super::publication_fingerprint(
        submission["run_id"]
            .as_str()
            .ok_or(StorageError::Integrity)?
            .parse()?,
        submission["stage_execution_id"]
            .as_str()
            .ok_or(StorageError::Integrity)?,
        submission["agent_execution_id"].as_str(),
        task.workflow_output_generation,
        &BTreeSet::new(),
        &values,
    )?;
    ensure!(
        submission["request_hash"] == fingerprint,
        StorageError::Integrity
    );
    Ok((payload, remote))
}

/// The same physical transaction must see the submission and its
/// producer. Look up both components using the server-bound namespace.
pub(in crate::repos::workflow_outputs) async fn projected(
    conn: &mut PgConnection,
    run: RunId,
    agent: &str,
) -> Result<Option<Value>> {
    let raw: String = sqlx::query_scalar(
        "SELECT jsonb_build_object('submission',to_jsonb(s)-'store_id',
                                   'origin',to_jsonb(o)-'store_id')::text
         FROM public.workflow_output_submissions s
         JOIN public.workflow_output_submission_origins o USING(store_id,run_id,agent_execution_id)
         WHERE s.store_id=current_setting('chainworks.store_id') AND s.run_id=$1
            AND s.agent_execution_id=$2 AND o.stage_execution_id=s.stage_execution_id",
    ).bind(run.to_string()).bind(agent).fetch_optional(conn).await?.ok_or(StorageError::Missing)?;
    let receipt: Value = serde_json::from_str(&raw)?;
    Ok(Some(
        verify_receipt(&receipt["submission"], &receipt["origin"])?.0,
    ))
}

/// Read the native receipt and its complete object set without waiting for
/// SQLite projection. Check immutable identity before opening any spool file.
pub(super) async fn read(
    pool: &PgPool,
    store: &crate::session_store::Store,
    run: RunId,
    stage: &str,
    agent: &str,
) -> Result<Option<OutputSubmission>> {
    // A control writer marks its outcome uncertain before sending COMMIT.
    // Wait for that writer first. A remaining uncertainty still requires
    // reconciliation. Leave the barrier before any detached object I/O.
    let verified = {
        let _admission = authority::publication_read(pool)
            .await
            .ok_or(StorageError::Unavailable)?;
        authority::require_known(store)?;
        crate::session_store::authority::confirm(pool).await?;
        let verified = drafts::resolve(&store.pg, store, run, agent).await?;
        authority::require_known(store)?;
        verified
    };
    let Some(mut verified) = verified else {
        return Ok(None);
    };
    let submission = &verified.receipt["submission"];
    if submission["stage_execution_id"] != stage {
        return Ok(None);
    }
    let hashes: BTreeMap<String, String> = serde_json::from_str(
        submission["output_hashes_json"]
            .as_str()
            .ok_or(OutputError::Corrupt)?,
    )?;
    let mut outputs = BTreeMap::new();
    for (name, hash) in hashes {
        if let Some(value) = verified.remote.remove(&name) {
            outputs.insert(name, value);
            continue;
        }
        let (size, inline) = verified.objects.get(&hash).ok_or(StorageError::Integrity)?;
        let body = objects::OwnedRead::from_postgres(
            hash,
            *size,
            inline.as_deref(),
            store.object_root.clone(),
        )?;
        outputs.insert(name, body.read_detached().await?);
    }
    Ok(Some(OutputSubmission {
        stage_execution_id: stage.to_owned(),
        agent_execution_id: agent.to_owned(),
        expected_generation: submission["expected_generation"]
            .as_i64()
            .ok_or(OutputError::Corrupt)?,
        idempotency_key: submission["idempotency_key"]
            .as_str()
            .ok_or(OutputError::Corrupt)?
            .to_owned(),
        outputs,
    }))
}

struct Request<'a> {
    req: &'a CommitOutputs<'a>,
    digest: &'a str,
    hashes: String,
    created: String,
    received: i64,
    route: &'a crate::review_storage::Route,
    remote: &'a BTreeSet<String>,
}

impl Request<'_> {
    async fn claim(
        &self,
        tx: &mut authority::Tx,
        scope: Scope<'_>,
    ) -> Result<(String, Vec<SourceReference>)> {
        let req = self.req;
        let agent = req.agent_execution_id.ok_or(OutputError::Scope)?;
        let row = guards::active(
            tx,
            req.run_id,
            req.stage_execution_id,
            agent,
            scope.map(|s| s.0),
        )
        .await?;
        let payload: &str = row.try_get("payload_json")?;
        let task: TaskPayload = serde_json::from_str(payload)?;
        ensure!(
            task.workflow_output_generation == req.expected_generation,
            OutputError::GenerationConflict
        );
        let allowed = task.allowed_outputs()?;
        ensure!(
            req.outputs
                .keys()
                .all(|name| allowed.contains(name.as_str())),
            OutputError::Undeclared
        );
        let mut proofs = Vec::new();
        for (name, value) in req.outputs {
            if let Some(proof) = super::super::proofs::descriptor(name, value)? {
                proofs.push(
                    json!({"name":name, "sha256":proof.sha256,"byte_length":proof.byte_length}),
                );
            }
        }
        let item: &str = row.try_get("work_item_id")?;
        let metadata = json!({
            "run_id": req.run_id, "stage_execution_id": req.stage_execution_id,
            "agent_execution_id": agent, "task_name": task.task_name,
            "expected_generation": req.expected_generation, "idempotency_key": req.idempotency_key,
            "request_hash": self.digest, "output_hashes_json": self.hashes,
            "created_at": self.created, "received_at_ms": self.received,
        });
        let mut basis = serde_json::to_value(&task)?;
        basis[PLACEMENT] = serde_json::to_value(self.remote)?;
        basis[DIGEST] = json!(receipt_sha256(&metadata, item, &task, self.remote)?);
        let names: BTreeSet<_> = task.task_inputs.iter().chain(req.outputs.keys()).collect();
        let claim = json!({
            "item": item, "stage": row.try_get::<&str, _>("stage_id")?,
            "attempt": row.try_get::<i64, _>("attempt_count")?, "payload": payload,
            "task_name": task.task_name, "task_json": basis.to_string(),
            "names": names, "proofs": proofs,
            "inputs": scope.map(|(record, _)| &record.active().facts().visible_inputs),
        })
        .to_string();
        Ok((claim, sources::authorize(tx, scope, &row).await?))
    }

    async fn attempt(
        &self,
        writer: Writer<'_>,
        scope: Scope<'_>,
        arrival: &mut Option<crate::writer::CommitNotice>,
        rows: String,
        durable: bool,
    ) -> Result<Option<BTreeSet<String>>> {
        let req = self.req;
        let agent = req.agent_execution_id.ok_or(OutputError::Scope)?;
        let mut tx = match writer {
            Writer::Broker(store) => authority::standalone(store)
                .await
                .inspect_err(super::stopped("begin"))?,
            Writer::Execution(response) => response.transaction(req).await?,
        };
        let guard = match scope {
            Some((record, _)) => Some(record.operation().await.inspect_err(super::stopped("scope"))?),
            None => None,
        };
        let run = req.run_id.to_string();
        // Keep the lock and the decision in separate READ COMMITTED statements.
        bounded(
            sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1 || ':' || $2, 1))")
                .bind(&tx.id)
                .bind(&run)
                .execute(&mut *tx.pg),
        )
        .await?;
        let (active, sources, denied) = match self
            .claim(&mut tx, scope)
            .await
            .inspect_err(|error| {
                if scope.is_some() {
                    super::stopped("claim")(error);
                }
            })
        {
            Ok((active, sources)) => (Some(active), sources, None),
            // An unscoped caller may redeliver the unchanged first receipt
            // after termination. Only an exact replay can bypass a closed claim.
            Err(error) if scope.is_none() && error.is::<OutputError>() => {
                (None, Vec::new(), Some(error))
            }
            Err(error) => return Err(error),
        };
        let (verdict, prior, external): (String, Option<String>, Vec<String>) = bounded(
            sqlx::query_as(include_str!("native.sql"))
                .bind(&tx.id)
                .bind(run)
                .bind(req.stage_execution_id)
                .bind(agent)
                .bind(req.expected_generation)
                .bind(req.idempotency_key)
                .bind(self.digest)
                .bind(&self.hashes)
                .bind(&self.created)
                .bind(self.received)
                .bind(rows)
                .bind(active)
                .bind(serde_json::to_string(&sources)?)
                .bind(scope.is_some())
                .bind(durable)
                .bind(self.remote.iter().map(String::as_str).collect::<Vec<_>>())
                .bind(
                    self.remote
                        .iter()
                        .map(|name| req.outputs[name].as_bytes())
                        .collect::<Vec<_>>(),
                )
                .bind(serde_json::to_string(self.route)?)
                .fetch_one(&mut *tx.pg),
        )
        .await?;
        let notice = match verdict.as_str() {
            "created" => arrival.take(),
            "replay" => {
                let prior = prior.ok_or(StorageError::Integrity)?;
                let store = tx.owner_store();
                ensure!(store.id == tx.id, StorageError::Integrity);
                let stored = drafts::resolve(&mut *tx.pg, &store, req.run_id, agent)
                    .await?
                    .ok_or(StorageError::Integrity)?;
                ensure!(
                    stored.receipt == serde_json::from_str::<Value>(&prior)?,
                    StorageError::Integrity
                );
                None
            }
            "spool" => {
                bounded(tx.pg.rollback()).await?;
                return Ok(Some(external.into_iter().collect()));
            }
            "conflict" => return Err(OutputError::IdempotencyConflict.into()),
            "scope" => return Err(denied.unwrap_or_else(|| OutputError::Scope.into())),
            "route" => return Err(StorageError::RouteChanged.into()),
            "generation" => return Err(OutputError::GenerationConflict.into()),
            _ => return Err(StorageError::Integrity.into()),
        };
        tx.commit_guarded(notice, guard)
            .await
            .inspect_err(super::stopped("commit"))?;
        #[cfg(test)]
        if let Ok(reached) = crate::writer::PAUSE_SCOPED_SUBMIT_ACK.try_with(std::sync::Arc::clone)
        {
            reached.notify_one();
            std::future::pending::<()>().await;
        }
        Ok(None)
    }
}

pub(in crate::repos::workflow_outputs) async fn submit(
    writer: Writer<'_>,
    req: &CommitOutputs<'_>,
    received_at_ms: i64,
    scope: Scope<'_>,
    mut arrival: Option<crate::writer::CommitNotice>,
    digest: &str,
    mut objects: objects::Objects<'_>,
    route: &crate::review_storage::Route,
    remote: &BTreeSet<String>,
) -> Result<()> {
    let request = Request {
        req,
        digest,
        hashes: serde_json::to_string(&objects.hashes)?,
        created: Utc::now().to_rfc3339(),
        received: received_at_ms,
        route,
        remote,
    };
    // The global object row is keyed by hash, not by name. If an ordinary
    // output shares a digest with a remote review it still needs local bytes.
    let hashes = remote
        .iter()
        .map(|name| objects.hashes[name.as_str()].clone())
        .collect();
    objects.require_private_spool(&hashes);
    let durable = !objects.needs_private_spool(remote);
    if let Some(external) = request
        .attempt(writer, scope, &mut arrival, objects.private_rows()?, durable)
        .await
        .inspect_err(super::stopped("preflight"))?
    {
        // The preflight rolled back. No SQL lease or permission guard spans
        // physical body I/O. The full admission is repeated before committing.
        objects.require_private_spool(&external);
        objects
            .make_durable_except(remote)
            .await
            .inspect_err(super::stopped("spool"))?;
        ensure!(
            request
                .attempt(writer, scope, &mut arrival, objects.private_rows()?, true)
                .await
                .inspect_err(super::stopped("durable"))?
                .is_none(),
            StorageError::Unavailable
        );
    }
    Ok(())
}
