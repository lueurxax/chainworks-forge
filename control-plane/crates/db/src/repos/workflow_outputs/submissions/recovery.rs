use super::*;

/// Resume the immutable private response of this exact running read-only
/// invocation. A present but invalid draft must never authorize another ACP
/// response under the same execution/idempotency identity.
pub async fn current_submission(
    pool: &PgPool,
    run: RunId,
    stage: &str,
    item: &str,
    execution: &str,
    generation: i64,
) -> Result<Option<OutputSubmission>> {
    if let Some(store) = crate::session_store::get(pool) {
        return native::recovery::resume(pool, &store, run, stage, item, execution, generation, false).await;
    }
    authority::visible(pool).await?;
    let mut conn = pool.acquire().await?;
    let row = sqlx::query(
        "SELECT stage_execution_id,agent_execution_id,expected_generation,idempotency_key,request_hash,output_hashes_json
         FROM workflow_output_submissions WHERE run_id=$1 AND agent_execution_id=$2",
    ).bind(run.to_string()).bind(execution).fetch_optional(&mut *conn).await?;
    let Some(row) = row else {
        drop(conn);
        publication::submission(pool, run, execution, None, None).await?;
        return Ok(None);
    };
    anyhow::ensure!(
        row.get::<String, _>("stage_execution_id") == stage
            && row.get::<i64, _>("expected_generation") == generation,
        OutputError::Scope
    );
    let original_hash: String = row.get("request_hash");
    // The map's values are hashes here; the authority check only uses names.
    let names: BTreeMap<String, String> = serde_json::from_str(row.get("output_hashes_json"))?;
    anyhow::ensure!(!names.is_empty(), OutputError::InvalidRequest);
    let request = CommitOutputs {
        run_id: run,
        stage_execution_id: stage,
        agent_execution_id: Some(execution),
        expected_generation: generation,
        idempotency_key: row.get("idempotency_key"),
        inputs: &[],
        outputs: &names,
    };
    current_submission_authority(&mut conn, &request, item).await?;
    // Body reads stay outside the serialized writer. Recheck all authority
    // afterwards; ordinary publication repeats its own claim/base fences.
    drop(conn);
    let draft = decode_submission(pool, run, Some(row), None)
        .await?
        .ok_or(OutputError::Scope)?;
    let request = CommitOutputs {
        run_id: run,
        stage_execution_id: stage,
        agent_execution_id: Some(execution),
        expected_generation: generation,
        idempotency_key: &draft.idempotency_key,
        inputs: &[],
        outputs: &draft.outputs,
    };
    let objects = objects::Objects::new(None, &draft.outputs)?;
    anyhow::ensure!(
        fingerprint(&request, &BTreeSet::new(), &objects)? == original_hash,
        OutputError::Corrupt
    );
    current_submission_authority(&mut *pool.acquire().await?, &request, item).await?;
    Ok(Some(draft))
}

async fn current_submission_authority(
    conn: &mut PgConnection,
    request: &CommitOutputs<'_>,
    item: &str,
) -> Result<()> {
    let task = active_task(conn, request).await?;
    let origin: Option<(String, String)> = sqlx::query_as(
        "SELECT source_work_item_id,task_payload_json FROM workflow_output_submission_origins
         WHERE run_id=$1 AND stage_execution_id=$2 AND agent_execution_id=$3",
    )
    .bind(request.run_id.to_string())
    .bind(request.stage_execution_id)
    .bind(request.agent_execution_id)
    .fetch_optional(&mut *conn)
    .await?;
    let (source, basis) = origin.ok_or(OutputError::Scope)?;
    let payload = match projected_task(
        conn,
        request.run_id,
        request.agent_execution_id.ok_or(OutputError::Scope)?,
    )
    .await?
    {
        Some(verified) => verified,
        None => serde_json::from_str(&basis)?,
    };
    anyhow::ensure!(
        source == item && payload == serde_json::to_value(&task)?,
        OutputError::Scope
    );
    let owns: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM artifact_source_generation_claims c
         JOIN work_items w ON w.id=c.source_work_item_id AND w.status='running'
         WHERE c.run_id=$1 AND c.stage_execution_id=$2 AND c.agent_execution_id=$3
           AND c.source_work_item_id=$4 AND c.claim_state='active' AND c.closed_at IS NULL
           AND COALESCE(CASE forge.field(w.payload_json,'$.worktree_write_enabled') WHEN 'true' THEN 1::bigint WHEN 'false' THEN 0::bigint ELSE forge.field(w.payload_json,'$.worktree_write_enabled')::bigint END,0)=0
           AND COALESCE(CASE forge.field(w.payload_json,'$.requires_xcode_host_execution') WHEN 'true' THEN 1::bigint WHEN 'false' THEN 0::bigint ELSE forge.field(w.payload_json,'$.requires_xcode_host_execution')::bigint END,0)=0
           AND COALESCE(CASE forge.field(w.payload_json,'$.xcode_broker_required') WHEN 'true' THEN 1::bigint WHEN 'false' THEN 0::bigint ELSE forge.field(w.payload_json,'$.xcode_broker_required')::bigint END,0)=0
           AND COALESCE(forge.field(w.payload_json,'$.xcode_shim_injection_signal'),0)=0
           AND NOT EXISTS(SELECT 1 FROM forge.entries(forge.field(w.payload_json,'$.requested_mcp_server_ids')) WHERE value='xcode')
           AND NOT EXISTS(SELECT 1 FROM host_interruption_affected_executions h WHERE h.agent_execution_id=c.agent_execution_id)
           AND NOT EXISTS(SELECT 1 FROM workflow_output_generations g WHERE g.run_id=c.run_id AND g.agent_execution_id=c.agent_execution_id))",
    ).bind(request.run_id.to_string()).bind(request.stage_execution_id)
        .bind(request.agent_execution_id).bind(item).fetch_one(&mut *conn).await?;
    anyhow::ensure!(owns, OutputError::Scope);
    check_base(
        conn,
        request,
        &task.task_inputs.iter().map(String::as_str).collect(),
    )
    .await?;
    Ok(())
}

/// Recover only an interrupted invocation of this exact work item. Manual
/// retries have a new work-item ID and cannot choose a source by task name.
pub async fn interrupted_submission(
    pool: &PgPool,
    run: RunId,
    stage: &str,
    item: &str,
    execution: &str,
    generation: i64,
) -> Result<Option<OutputSubmission>> {
    if let Some(store) = crate::session_store::get(pool) {
        return native::recovery::resume(pool, &store, run, stage, item, execution, generation, true).await;
    }
    authority::visible(pool).await?;
    let operation = class_a_operation(
        "workflow_outputs.recover_source",
        WriteLane::OperatorCommand,
        execution,
    );
    let mut tx =
        begin_registered_immediate_transaction(pool, operation, "workflow_outputs.recover_source")
            .await?;
    let outputs = BTreeMap::new();
    let request = CommitOutputs {
        run_id: run,
        stage_execution_id: stage,
        agent_execution_id: Some(execution),
        expected_generation: generation,
        idempotency_key: "",
        inputs: &[],
        outputs: &outputs,
    };
    let task = verify_current_claim(&mut tx, &request, item).await?;
    let existing: Option<(String, String, String, i64)> = sqlx::query_as(
        "SELECT source_agent_execution_id,stage_execution_id,source_work_item_id,expected_generation
         FROM workflow_output_recovery_sources WHERE run_id=$1 AND agent_execution_id=$2",
    ).bind(run.to_string()).bind(execution).fetch_optional(&mut **tx).await?;
    let source = if let Some((source, saved_stage, saved_item, saved_generation)) = existing {
        if saved_stage != stage || saved_item != item || saved_generation != generation {
            return Err(OutputError::Scope.into());
        }
        Some(source)
    } else {
        sqlx::query_scalar(
        "SELECT COALESCE(r.source_agent_execution_id,d.agent_execution_id)
         FROM workflow_output_submissions d
         JOIN workflow_output_submission_origins o ON o.run_id=d.run_id AND o.agent_execution_id=d.agent_execution_id
            AND o.stage_execution_id=d.stage_execution_id AND o.source_work_item_id=$3
         JOIN artifact_source_generation_claims c ON c.run_id=d.run_id AND c.stage_execution_id=d.stage_execution_id
            AND c.agent_execution_id=d.agent_execution_id AND c.source_work_item_id=$3 AND c.claim_state='superseded'
         JOIN agent_executions a ON a.id=d.agent_execution_id AND a.status='cancelled'
         JOIN work_items w ON w.id=c.source_work_item_id AND w.status='running' AND w.attempt_count>1
         LEFT JOIN workflow_output_recovery_sources r ON r.run_id=d.run_id AND r.agent_execution_id=d.agent_execution_id
             AND r.stage_execution_id=d.stage_execution_id AND r.source_work_item_id=$3 AND r.expected_generation=$5
         WHERE d.run_id=$1 AND d.stage_execution_id=$2 AND d.agent_execution_id<>$4 AND d.expected_generation=$5
         AND d.task_name=forge.field($6,'$.task_name')
         AND NOT EXISTS(SELECT 1 FROM workflow_output_generations g WHERE g.run_id=d.run_id AND g.agent_execution_id=d.agent_execution_id)
         ORDER BY d.created_at DESC LIMIT 1",
    ).bind(run.to_string()).bind(stage).bind(item).bind(execution).bind(generation)
        .bind(serde_json::to_string(&task)?)
        .fetch_optional(&mut **tx).await?
    };
    let Some(source) = source else {
        tx.commit().await?;
        return Ok(None);
    };
    // Both ends must belong to this exact reclaimed work item. A durable
    // association never grants authority across a task, stage or input change.
    let row = sqlx::query(
        "SELECT d.stage_execution_id,d.agent_execution_id,d.expected_generation,d.idempotency_key,d.request_hash,d.output_hashes_json
         FROM workflow_output_submissions d
         JOIN workflow_output_submission_origins o ON o.run_id=d.run_id AND o.agent_execution_id=d.agent_execution_id
           AND o.stage_execution_id=d.stage_execution_id AND o.source_work_item_id=$3
         JOIN artifact_source_generation_claims c ON c.run_id=d.run_id AND c.stage_execution_id=d.stage_execution_id
           AND c.agent_execution_id=d.agent_execution_id AND c.source_work_item_id=$3 AND c.claim_state='superseded'
         JOIN agent_executions a ON a.id=d.agent_execution_id AND a.status='cancelled'
         WHERE d.run_id=$1 AND d.stage_execution_id=$2 AND d.agent_execution_id=$4 AND d.expected_generation=$5
           AND d.task_name=$6
           AND NOT EXISTS(SELECT 1 FROM workflow_output_generations g WHERE g.run_id=d.run_id AND g.agent_execution_id=d.agent_execution_id)",
    ).bind(run.to_string()).bind(stage).bind(item).bind(&source).bind(generation).bind(&task.task_name)
        .fetch_optional(&mut **tx).await?.ok_or(OutputError::Scope)?;
    projected_task(&mut tx, run, &source).await?;
    super::super::proofs::recover_tx(
        &mut tx, &request, &source, row.try_get("output_hashes_json")?,
    ).await?;
    sqlx::query(
        "WITH proposed AS MATERIALIZED (
    SELECT ($1)::text AS run_id, ($2)::text AS agent_execution_id, ($3)::text AS stage_execution_id, ($4)::text AS source_work_item_id, ($5)::text AS source_agent_execution_id, ($6)::bigint AS expected_generation
)
INSERT INTO workflow_output_recovery_sources (run_id,agent_execution_id,stage_execution_id,source_work_item_id,source_agent_execution_id,expected_generation)
    SELECT excluded.run_id,excluded.agent_execution_id,excluded.stage_execution_id,excluded.source_work_item_id,excluded.source_agent_execution_id,excluded.expected_generation FROM proposed excluded
    WHERE NOT EXISTS (SELECT 1 FROM workflow_output_recovery_sources WHERE (workflow_output_recovery_sources.run_id=excluded.run_id AND workflow_output_recovery_sources.agent_execution_id=excluded.agent_execution_id))",
    ).bind(run.to_string()).bind(execution).bind(stage).bind(item).bind(source).bind(generation)
        .execute(&mut **tx).await?;
    tx.commit().await?;
    // The association contains only immutable metadata. Object I/O must not
    // hold the shared writer, and a closed claim cannot receive these bytes.
    let original = decode_submission(pool, run, Some(row), Some(execution)).await?;
    verify_current_claim(&mut *pool.acquire().await?, &request, item).await?;
    Ok(original)
}

async fn verify_current_claim(
    conn: &mut PgConnection,
    request: &CommitOutputs<'_>,
    item: &str,
) -> Result<TaskPayload> {
    let task = active_task(conn, request).await?;
    check_base(
        conn,
        request,
        &task.task_inputs.iter().map(String::as_str).collect(),
    )
    .await?;
    let owns_item: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM artifact_source_generation_claims
         WHERE run_id=$1 AND stage_execution_id=$2 AND agent_execution_id=$3
           AND source_work_item_id=$4 AND claim_state='active' AND closed_at IS NULL)",
    )
    .bind(request.run_id.to_string())
    .bind(request.stage_execution_id)
    .bind(request.agent_execution_id)
    .bind(item)
    .fetch_one(conn)
    .await?;
    if !owns_item {
        return Err(OutputError::Scope.into());
    }
    Ok(task)
}
