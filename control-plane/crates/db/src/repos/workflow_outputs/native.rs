//! Record publication is a single PostgreSQL transaction. The engine passes
//! the already validated attempt, never an identity supplied by its provider.
use super::*;
use crate::{
    repos::{
        agent_execution_discovery_diagnostics, agent_execution_runtime_facts,
        agent_execution_runtime_receipts, agent_executions, artifact_contracts,
    },
    session_store::authority::{finish, guards, native},
};
use anyhow::{Context, ensure};
use domain::{
    agent::{AgentExecutionRuntimeFacts, AgentExecutionRuntimeReceiptRecord, AgentStatus},
    artifact_contracts::ArtifactSourceGenerationClaimKey,
    discovery::AgentExecutionDiscoveryDiagnostics,
};
use serde::Deserialize;
use serde_json::{Value, json};

#[derive(Serialize, Deserialize)]
pub struct Settlement {
    pub claim: ArtifactSourceGenerationClaimKey,
    pub facts: AgentExecutionRuntimeFacts,
    pub receipt: Option<AgentExecutionRuntimeReceiptRecord>,
    pub diagnostics: Option<AgentExecutionDiscoveryDiagnostics>,
    pub completed_at: chrono::DateTime<Utc>,
    pub schemas: Value,
}

pub enum Outcome {
    Accepted,
    HostInterrupted,
    Coupled,
}

pub async fn accept(
    pool: &PgPool,
    prepared: &PreparedCommit<'_>,
    settlement: Settlement,
) -> Result<Outcome> {
    let Some(tx) = native::begin(pool).await? else {
        return Ok(Outcome::Coupled);
    };
    accept_tx(tx,prepared,settlement).await
}

pub(super) async fn accept_tx(
    mut tx: native::Tx,
    prepared: &PreparedCommit<'_>,
    settlement: Settlement,
) -> Result<Outcome> {
    let req = prepared.req;
    let run = req.run_id.to_string();
    let exec = req.agent_execution_id.ok_or(OutputError::Scope)?;
    let claim = &settlement.claim;
    ensure!(
        claim.run_id == req.run_id
            && claim.agent_execution_id.to_string() == exec
            && claim.owner_id == req.stage_execution_id
            && claim.owner_kind == domain::mediation::OwnerKind::StageExecution
            && claim.stage_execution_id.map(|x| x.to_string()).as_deref()
                == Some(req.stage_execution_id)
            && settlement.facts.agent_execution_id == claim.agent_execution_id
            && settlement.receipt.as_ref().is_none_or(|r| r.agent_execution_id == claim.agent_execution_id)
            && settlement.facts.valid_required_outputs,
        OutputError::Scope
    );
    // Acquire the run lock before taking the statement snapshot. Another
    // sibling may have consumed an input or destination since preparation.
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1 || ':' || $2, 1))")
        .bind(&tx.id)
        .bind(&run)
        .execute(&mut *tx.pg)
        .await?;
    if let Some(generation) = replay_state(&mut tx, &run, prepared).await? {
        // Accepted also tells the executor that the attempt's continuation
        // already exists. Never infer that from the generation alone, or
        // treat an incomplete native settlement as a coupled publication.
        let terminal: Option<bool> = sqlx::query_scalar(
            "SELECT z.agent_execution_id=$4 AND g.stage_execution_id=$5 AND
                    z.terminal->'claim'=$6::jsonb AND
                    (z.terminal->>'receipt' IS NULL OR (
                       z.terminal->'receipt'->>'agent_execution_id'=z.agent_execution_id AND EXISTS (
                          SELECT 1 FROM public.publication_guards prompt
                          WHERE prompt.store_id=z.store_id AND prompt.relation='control_agent_execution_runtime_receipts'
                            AND prompt.identity=$8 AND prompt.facts->>'agent_execution_id'=z.agent_execution_id
                            AND prompt.facts->>'prompt_kind'='original' AND prompt.facts->'turn_index'='0'::jsonb
                            AND prompt.facts->>'runtime_receipt_id'=$9))) AND EXISTS (
                      SELECT 1 FROM public.work_item_completions c
                      JOIN public.work_items i ON i.store_id=c.store_id AND i.id=c.work_item_id
                      JOIN public.work_items w ON w.store_id=c.store_id AND w.id='advance-after-invoke:'||c.work_item_id
                      WHERE c.store_id=z.store_id AND c.run_id=z.run_id AND c.agent_execution_id=z.agent_execution_id
                        AND c.work_item_id=z.terminal->'claim'->>'source_work_item_id'
                        AND c.kind='invoke_agent' AND c.attempt_count>0 AND c.receipt_id<>''
                        AND i.kind=c.kind AND i.run_id=c.run_id AND i.attempt_count=c.attempt_count
                        AND i.status='completed' AND i.stage_id IS NOT DISTINCT FROM c.stage_id
                        AND w.kind='advance_run' AND w.run_id=c.run_id AND w.payload_json=$7
                        AND w.queue_rowid>=4611686018427387904
                    ) AND
                    z.terminal->'publication'->>'request_hash'=g.request_hash AND
                    z.terminal->'publication'->>'candidate_id'=a.candidate_id AND
                    z.terminal->'publication'->>'manifest_hash'=a.manifest_hash
             FROM public.workflow_output_generations g
             JOIN public.publication_settlements z USING(store_id,run_id,agent_execution_id,generation)
             JOIN public.publication_acceptances a USING(store_id,run_id,generation)
             WHERE g.store_id=$1 AND g.run_id=$2 AND g.generation=$3")
            .bind(&tx.id).bind(&run).bind(generation).bind(exec).bind(req.stage_execution_id)
            .bind(serde_json::to_string(claim)?)
            .bind(finish::advance(&run, &claim.source_work_item_id))
            .bind(agent_execution_runtime_receipts::original_identity(claim.agent_execution_id))
            .bind(agent_execution_runtime_receipts::default_runtime_receipt_id(claim.agent_execution_id,"original",0))
            .fetch_optional(&mut *tx.pg).await?;
        match terminal {
            None => return Ok(Outcome::Coupled),
            Some(false) => return Err(StorageError::Integrity.into()),
            Some(true) => {}
        }
        tx.commit(None).await?;
        return Ok(Outcome::Accepted);
    }
    let candidate = prepared.candidate.as_ref().ok_or(StorageError::Integrity)?;
    let manifest = &candidate.manifest;
    if sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT 1 FROM public.publication_guards
        WHERE store_id=$1 AND relation='host_interruption_affected_executions' AND facts->>'agent_execution_id'=$2)")
        .bind(&tx.id).bind(exec).fetch_one(&mut *tx.pg).await? {
        return Ok(Outcome::HostInterrupted);
    }
    let active = guards::active(&mut tx, req.run_id, req.stage_execution_id, exec, None).await?;
    ensure!(
        active.try_get::<&str, _>("work_item_id")? == claim.source_work_item_id,
        OutputError::Scope
    );
    let payload: &str = active.try_get("payload_json")?;
    if active.try_get::<Option<&str>, _>("context_version")? == Some("v1")
        || !finish::eligible(&mut tx, &run, req.stage_execution_id, payload).await?
    {
        return Ok(Outcome::Coupled);
    }
    let task: submissions::TaskPayload = serde_json::from_str(payload)?;
    let attempt: i64 = active.try_get("attempt_count")?;
    ensure!(
        task.workflow_output_generation == req.expected_generation,
        OutputError::GenerationConflict
    );
    let allowed = task.allowed_outputs()?;
    ensure!(
        req.outputs.keys().all(|n| allowed.contains(n.as_str())),
        OutputError::Undeclared
    );
    candidates::verify_native_fences(&mut tx, candidate).await?;
    let mut inputs = prepared.inputs.clone();
    inputs.extend(task.task_inputs.iter().map(String::as_str));
    let absences = task
        .declared_outputs
        .iter()
        .filter_map(|d| {
            d.companion_output_name.as_deref().filter(|n| {
                req.outputs.contains_key(&d.output_name) && !req.outputs.contains_key(*n)
            })
        })
        .collect::<BTreeSet<_>>();
    ensure!(
        inputs
            .iter()
            .copied()
            .eq(manifest.inputs.iter().map(String::as_str))
            && absences
                .iter()
                .copied()
                .eq(manifest.absences.iter().map(String::as_str)),
        StorageError::Integrity
    );
    let provenance = provenance(
        &mut tx,
        req,
        manifest,
        &task,
        active.try_get("iteration")?,
        active.try_get("idea_id")?,
    )
    .await?;
    let mut touched = inputs.clone();
    touched.extend(absences.iter().copied());
    touched.extend(req.outputs.keys().map(String::as_str));
    let hashes = serde_json::to_string(&prepared.objects.hashes)?;
    let mut versions = Vec::new();
    for (name, hash) in &prepared.objects.hashes {
        let advisory = prepared.advisories.get(*name);
        let proof = proofs::descriptor(name, &req.outputs[*name])?;
        versions.push(
            json!({"name":name,"sha256":hash,"size_bytes":req.outputs[*name].len(),
            "next_stage_hint":advisory.and_then(|a|a.0.as_deref()),
            "next_action_hint":advisory.and_then(|a|a.1.as_deref()),"proof":proof}),
        );
    }
    let mut locations = Vec::new();
    for name in &manifest.remote_outputs {
        let mut row = serde_json::to_value(&manifest.outputs[name])?;
        row["name"] = json!(name);
        locations.push(row);
    }
    let mut decisions = Vec::new();
    for (id, fragment) in &manifest.decisions {
        let mut row = serde_json::to_value(&fragment.body)?;
        row["name"] = json!(fragment.output_name);
        row["decision_id"] = json!(fragment.decision_id);
        row["fragment_id"] = json!(id);
        row["selector"] = json!(fragment.selector);
        row["source_sha256"] = json!(fragment.source_sha256);
        decisions.push(row);
    }
    let runtime = agent_execution_runtime_facts::publication_image(&settlement.facts)?;
    let info = json!({"claim":claim.source_work_item_id,"attempt":attempt,"payload":payload,
        "runtime":runtime,
        "prompt_identity":agent_execution_runtime_receipts::original_identity(claim.agent_execution_id),
        "prompt_id":agent_execution_runtime_receipts::default_runtime_receipt_id(claim.agent_execution_id,"original",0),
        "hashes":hashes,"inputs":serde_json::to_string(&inputs)?,"touched":touched,
        "versions":versions,"absences":absences,"provenance":provenance,"locations":locations,
        "agent_completed_at":settlement.completed_at.to_rfc3339(),
        "decisions":decisions,"terminal":settlement,"manifest":serde_json::to_string(manifest)?});
    // These rows are private to the transaction holding the run lock.
    // Other runs can stage concurrently before the allocator is needed.
    let now = Utc::now();
    let (generation, lease_until_ms, valid): (Option<i64>, Option<i64>, bool) =
        sqlx::query_as(include_str!("native.sql"))
            .bind(&tx.id)
            .bind(&run)
            .bind(req.stage_execution_id)
            .bind(exec)
            .bind(req.expected_generation)
            .bind(req.idempotency_key)
            .bind(&prepared.request_hash)
            .bind(&candidate.candidate_id)
            .bind(candidate.route_epoch)
            .bind(&candidate.manifest_hash)
            .bind(now.to_rfc3339())
            .bind(now.timestamp_millis())
            .bind(info.to_string())
            .fetch_one(&mut *tx.pg)
            .await?;
    let generation = generation.ok_or(OutputError::GenerationConflict)?;
    ensure!(valid, StorageError::Integrity);
    let publication = finish::StagedPublication {
        generation,
        lease_until_ms: lease_until_ms.ok_or(StorageError::Integrity)?,
        candidate,
        attempt,
        payload,
    };
    finish::finish(&mut tx, &claim.source_work_item_id, exec, &run, publication).await?;
    tx.commit(None).await?;
    Ok(Outcome::Accepted)
}

pub(crate) async fn project(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    row: Value,
) -> Result<()> {
    let generation = row["generation"]
        .as_i64()
        .context("settlement_generation")?;
    let terminal: Settlement = serde_json::from_value(row["terminal"].clone())?;
    let exec = terminal.claim.agent_execution_id;
    ensure!(
        row["agent_execution_id"] == exec.to_string()
            && row["run_id"] == terminal.claim.run_id.to_string()
            && terminal.facts.agent_execution_id == exec,
        OutputError::Scope
    );
    let publication = &row["terminal"]["publication"];
    let artifact_ids = publication["artifact_ids"]
        .as_object()
        .context("missing_artifact_ids")?;
    let mut schemas = serde_json::Map::new();
    for version in publication["versions"]
        .as_array()
        .context("missing_versions")?
    {
        let name = version["name"].as_str().context("missing_version_name")?;
        if let Some(schema) = terminal.schemas.get(name) {
            let id = artifact_ids
                .get(name)
                .and_then(Value::as_str)
                .context("missing_artifact_id")?;
            ensure!(
                uuid::Uuid::parse_str(id)?.to_string() == id,
                OutputError::Scope
            );
            schemas.insert(name.to_owned(), json!([schema[0], schema[1], id]));
        }
    }
    ensure!(schemas.len() == artifact_ids.len(), OutputError::Scope);
    index_with_ids(
        tx,
        &terminal.claim.run_id.to_string(),
        generation,
        &Value::Object(schemas),
    )
    .await?;
    if let Some(d) = terminal.diagnostics.as_ref() {
        agent_execution_discovery_diagnostics::upsert_tx(tx, d).await?;
    }
    if let Some(r) = terminal.receipt.as_ref() {
        agent_execution_runtime_receipts::upsert_tx(tx, r).await?;
    }
    agent_execution_runtime_facts::upsert_tx(tx, &terminal.facts).await?;
    agent_executions::update_completed_tx(tx, exec, AgentStatus::Completed, terminal.completed_at)
        .await?;
    artifact_contracts::close_source_generation_claim_tx(tx, &terminal.claim).await
}

pub async fn index_artifacts(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    run: &str,
    generation: i64,
    schemas: &Value,
) -> Result<()> {
    let mut indexed = serde_json::Map::new();
    for (name, schema) in schemas.as_object().context("missing_artifact_schemas")? {
        indexed.insert(
            name.clone(),
            json!([schema[0], schema[1], uuid::Uuid::new_v4().to_string()]),
        );
    }
    index_with_ids(tx, run, generation, &Value::Object(indexed)).await
}

async fn index_with_ids(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    run: &str,
    generation: i64,
    schemas: &Value,
) -> Result<()> {
    sqlx::query("INSERT INTO artifacts
         (id,run_id,stage_id,agent_id,name,contract_id,format,file_path,checksum_sha256,size_bytes,
          provider,model,created_at,is_pinned,agent_execution_id)
         SELECT info.value ->> 2,
          v.run_id,s.stage_id,COALESCE(a.agent_id,'system'),v.name,info.value ->> 0,info.value ->> 1,
          'chainworks://runs/'||v.run_id||'/workflow-outputs/'||v.generation||'/'||v.name,
          v.sha256,o.size_bytes,COALESCE(a.provider,'control_plane'),a.model,g.created_at,0,a.id
         FROM workflow_output_versions v
         JOIN workflow_output_generations g USING(run_id,generation)
         JOIN workflow_output_objects o USING(sha256)
         JOIN stage_executions s ON s.id=g.stage_execution_id
         LEFT JOIN agent_executions a ON a.id=g.agent_execution_id
         JOIN json_each($3::json) info ON info.key=v.name
         WHERE v.run_id=$1 AND v.generation=$2 AND NOT EXISTS
            (SELECT 1 FROM artifacts old WHERE old.run_id=v.run_id AND old.name=v.name
             AND old.file_path LIKE 'chainworks://%/workflow-outputs/%' AND
             old.file_path='chainworks://runs/'||v.run_id||'/workflow-outputs/'||v.generation||'/'||v.name)")
        .bind(run).bind(generation).bind(schemas.to_string())
        .execute(&mut **tx).await?;
    Ok(())
}
pub(super) async fn replay_state(
    tx: &mut native::Tx,
    run: &str,
    prepared: &PreparedCommit<'_>,
) -> Result<Option<i64>> {
    let req = prepared.req;
    let replay:Option<(i64,String,bool)>=sqlx::query_as(
        "SELECT g.generation,g.request_hash,
          (SELECT JSONB_OBJECT_AGG(v.name,v.sha256) FROM public.workflow_output_versions v
            WHERE v.store_id=g.store_id AND v.run_id=g.run_id AND v.generation=g.generation)=$4::JSONB
          AND EXISTS(SELECT 1 FROM public.publication_acceptances a
            JOIN public.publication_candidates c USING(store_id,candidate_id,run_id)
            WHERE a.store_id=g.store_id AND a.run_id=g.run_id AND a.generation=g.generation
            AND a.request_hash=g.request_hash AND a.manifest_hash=c.manifest_hash
            AND c.idempotency_key=g.idempotency_key AND c.request_hash=g.request_hash
            AND c.manifest_hash=ENCODE(SHA256(CONVERT_TO(c.manifest_json,'UTF8')),'hex')
            AND c.state='accepted')
         FROM public.workflow_output_generations g WHERE g.store_id=$1 AND g.run_id=$2 AND g.idempotency_key=$3")
        .bind(&tx.id).bind(run).bind(req.idempotency_key).bind(serde_json::to_string(&prepared.objects.hashes)?)
        .fetch_optional(&mut *tx.pg).await?;
    let Some((generation, hash, complete)) = replay else {
        return Ok(None);
    };
    ensure!(
        hash == prepared.request_hash,
        OutputError::IdempotencyConflict
    );
    ensure!(complete, StorageError::Integrity);
    Ok(Some(generation))
}

/// A competing publisher may have accepted the same request while this
/// producer was waiting for its lease. The local projection may still lag.
pub(super) async fn confirmed_replay(
    pool: &PgPool,
    prepared: &PreparedCommit<'_>,
) -> Result<Option<i64>> {
    let mut tx = native::begin(pool)
        .await?
        .context("missing_publication_owner")?;
    replay_state(&mut tx, &prepared.req.run_id.to_string(), prepared).await
}

pub(super) struct Basis {
    pub task: Option<submissions::TaskPayload>,
    pub sources: BTreeMap<String, candidates::SourceBasis>,
    pub reservation: Option<native::Tx>,
}

pub(super) async fn basis(
    pool: &PgPool,
    req: &CommitOutputs<'_>,
    prepared: &mut PreparedCommit<'_>,
) -> Result<Basis> {
    let tx = native::begin(pool)
        .await?
        .context("missing_publication_owner")?;
    basis_tx(tx,req,prepared).await
}

pub(super) async fn basis_tx(
    mut tx: native::Tx,
    req: &CommitOutputs<'_>,
    prepared: &mut PreparedCommit<'_>,
) -> Result<Basis> {
    let run = req.run_id.to_string();
    if let Some(generation) = replay_state(&mut tx, &run, prepared).await? {
        prepared.replay_generation = Some(generation);
        return Ok(Basis { task: None, sources: BTreeMap::new(), reservation: None });
    }
    let mut inputs: BTreeSet<_> = req.inputs.iter().cloned().collect();
    let task = if let Some(agent) = req.agent_execution_id {
        let row = guards::active(&mut tx, req.run_id, req.stage_execution_id, agent, None).await?;
        let task: submissions::TaskPayload = serde_json::from_str(row.try_get("payload_json")?)?;
        ensure!(
            task.workflow_output_generation == req.expected_generation,
            OutputError::GenerationConflict
        );
        inputs.extend(task.task_inputs.iter().cloned());
        Some(task)
    } else {
        None
    };
    let mut sources = BTreeMap::new();
    if !inputs.is_empty() {
        let rows: Vec<(String,i64,String)>=sqlx::query_as("SELECT DISTINCT ON (v.name) v.name,v.generation,v.sha256
            FROM public.workflow_output_versions v WHERE v.store_id=$1 AND v.run_id=$2 AND v.name=ANY($3)
            AND v.generation<=$4 AND NOT EXISTS(SELECT 1 FROM public.workflow_output_absences a
              WHERE a.store_id=v.store_id AND a.run_id=v.run_id AND a.name=v.name AND a.generation>v.generation
              AND a.generation<=$4) ORDER BY v.name,v.generation DESC")
            .bind(&tx.id).bind(&run).bind(inputs.into_iter().collect::<Vec<_>>())
            .bind(req.expected_generation).fetch_all(&mut *tx.pg).await?;
        for (name, generation, sha256) in rows {
            sources.insert(name, candidates::SourceBasis { generation, sha256 });
        }
    }
    let mut verify = Vec::new();
    for (name, value) in req.outputs {
        if let Some(proof) = proofs::descriptor(name, value)? {
            let staged:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM public.workflow_output_proofs
                WHERE store_id=$1 AND run_id=$2 AND stage_execution_id=$3 AND agent_execution_id=$4
                AND base_generation=$5 AND name=$6 AND sha256=$7 AND byte_length=$8 AND accepted_generation IS NULL)")
                .bind(&tx.id).bind(&run).bind(req.stage_execution_id).bind(req.agent_execution_id)
                .bind(req.expected_generation).bind(name).bind(&proof.sha256).bind(proof.byte_length as i64)
                .fetch_one(&mut *tx.pg).await?;
            ensure!(staged, OutputError::Scope);
            verify.push(proof);
        }
    }
    // With no file reads pending, reserve in the same transaction that
    // checked the live task. No admission or connection may span proof I/O.
    if verify.is_empty() {
        return Ok(Basis { task, sources, reservation: Some(tx) });
    }
    let owner = tx.owner_store();
    drop(tx);
    for proof in verify {
        proofs::verified(
            &owner
                .object_root
                .as_ref()
                .ok_or(OutputError::InvalidRequest)?
                .join("proofs"),
            &proof,
        )
        .await?;
    }
    Ok(Basis { task, sources, reservation: None })
}

async fn provenance(
    tx: &mut native::Tx,
    req: &CommitOutputs<'_>,
    manifest: &candidates::Manifest,
    task: &submissions::TaskPayload,
    iteration: i64,
    idea: &str,
) -> Result<Vec<Value>> {
    let mut result = Vec::new();
    for name in &manifest.inputs {
        let declared = task.task_inputs.contains(name);
        let (kind, generation, sha, basis) = if let Some(source) = manifest.sources.get(name) {
            (
                "workflow_output",
                Some(source.generation),
                Some(source.sha256.clone()),
                json!({"input_generation":req.expected_generation}),
            )
        } else if declared && matches!(name.as_str(), "input.idea" | "idea") {
            let (title,body):(String,String)=sqlx::query_as("SELECT facts->>'title',facts->>'body'
                FROM public.publication_guards WHERE store_id=$1 AND relation='ideas' AND identity=$2")
                .bind(&tx.id).bind(idea).fetch_one(&mut *tx.pg).await?;
            let digest = sha256_hex(&serde_json::to_vec(&(idea, title, body))?);
            (
                "inline_idea",
                None,
                Some(digest),
                json!({"kind":"declared_initial_idea","idea_id":idea,"task_name":task.task_name}),
            )
        } else if declared
            && iteration == 1
            && task.task_name.starts_with("dynamic_review_")
            && matches!(
                name.as_str(),
                "proposal_feedback_coverage" | "reviewer_scope_plan" | "score_lift_backlog"
            )
        {
            (
                "absent_first_review",
                None,
                None,
                json!({"kind":"first_review_observation","iteration":iteration,"task_name":task.task_name}),
            )
        } else {
            (
                "missing_required",
                None,
                None,
                json!({"input_generation":req.expected_generation}),
            )
        };
        result.push(json!({"name":name,"kind":kind,"source_generation":generation,"source_sha256":sha,"basis_json":basis.to_string()}));
    }
    Ok(result)
}

#[cfg(test)]
#[path = "native_tests.rs"]
mod tests;
