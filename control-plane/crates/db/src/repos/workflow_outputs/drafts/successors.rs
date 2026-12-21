use super::*;

/// Bind an ordinary stage retry before disclosing its retained tip. The method
/// takes the current execution's basis. A previously bound retry always
/// resolves to the same original root and reads that root's current tip.
pub async fn bind_retry_successor(
    pool: &PgPool,
    current: &DraftBasis,
    work_item: &str,
) -> Result<Option<DraftRevision>> {
    validate_basis(current)?;
    let stage = &current.source_stage_execution_id;
    let agent = &current.source_agent_execution_id;
    let operation = class_a_operation(
        "workflow_outputs.draft_successor",
        WriteLane::OperatorCommand,
        agent,
    );
    let mut tx =
        begin_registered_immediate_transaction(pool, operation, "workflow_outputs.draft_successor")
            .await?;
    verify_current(&mut tx, current, stage, agent, &BTreeMap::new()).await?;
    let owned: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM artifact_source_generation_claims
         WHERE run_id=$1 AND stage_execution_id=$2 AND agent_execution_id=$3 AND source_work_item_id=$4
           AND owner_kind='stage_execution' AND owner_id=stage_execution_id
           AND claim_state='active' AND closed_at IS NULL)",
    )
    .bind(current.run_id.to_string())
    .bind(stage)
    .bind(agent)
    .bind(work_item)
    .fetch_one(&mut **tx)
    .await?;
    if !owned {
        return Err(OutputError::Scope.into());
    }

    let existing: Option<(String, String, String)> = sqlx::query_as(
        "SELECT root_revision_id,stage_execution_id,source_work_item_id
         FROM workflow_proposal_draft_successors WHERE run_id=$1 AND agent_execution_id=$2",
    )
    .bind(current.run_id.to_string())
    .bind(agent)
    .fetch_optional(&mut **tx)
    .await?;
    let root = match existing {
        Some((root, saved_stage, saved_item))
            if saved_stage == *stage && saved_item == work_item =>
        {
            Some(root)
        }
        Some(_) => return Err(OutputError::Scope.into()),
        None => prior_retry_root(&mut tx, current, work_item).await?,
    };
    let Some(id) = root else {
        tx.commit().await?;
        return Ok(None);
    };
    let root = revision_metadata(&mut tx, current.run_id, &id)
        .await?
        .ok_or(OutputError::NotFound)?;
    if root.basis.task_name != current.task_name
        || root.basis.review_pass_id != current.review_pass_id
        || root.basis.input_generation != current.input_generation
        || root.basis.input_hashes != current.input_hashes
    {
        tx.commit().await?;
        return Ok(None);
    }
    let source = source_task(&mut tx, &root.basis).await?;
    let request = CommitOutputs {
        run_id: current.run_id,
        stage_execution_id: stage,
        agent_execution_id: Some(agent),
        expected_generation: current.input_generation,
        idempotency_key: "",
        inputs: &[],
        outputs: &root.output_hashes,
    };
    let successor = submissions::active_task(&mut tx, &request).await?;
    let same_manifest = source.task_outputs == successor.task_outputs
        && serde_json::to_value(source.declared_outputs)?
            == serde_json::to_value(&successor.declared_outputs)?
        && input_versions(&mut tx, current, &successor).await? == root.input_versions;
    if !same_manifest {
        tx.commit().await?;
        return Ok(None);
    }
    sqlx::query(
        "WITH proposed AS MATERIALIZED (
    SELECT ($1)::text AS run_id, ($2)::text AS stage_execution_id, ($3)::text AS agent_execution_id, ($4)::text AS source_work_item_id, ($5)::text AS root_revision_id
)
INSERT INTO workflow_proposal_draft_successors (run_id,stage_execution_id,agent_execution_id,source_work_item_id,root_revision_id)
    SELECT excluded.run_id,excluded.stage_execution_id,excluded.agent_execution_id,excluded.source_work_item_id,excluded.root_revision_id FROM proposed excluded
    WHERE NOT EXISTS (SELECT 1 FROM workflow_proposal_draft_successors WHERE (workflow_proposal_draft_successors.run_id=excluded.run_id AND workflow_proposal_draft_successors.agent_execution_id=excluded.agent_execution_id))",
    )
    .bind(current.run_id.to_string())
    .bind(stage)
    .bind(agent)
    .bind(work_item)
    .bind(id)
    .execute(&mut **tx)
    .await?;
    // The association must never increase authority over the source basis.
    verify_current(&mut tx, &root.basis, stage, agent, &root.output_hashes).await?;
    tx.commit().await?;
    selected_revision(pool, &root.basis, stage, agent).await
}

/// Recover a recorded retry association by current execution. No historical
/// payload is exposed when the active claim or pinned basis has changed.
pub async fn bound_retry_revision(
    pool: &PgPool,
    run: RunId,
    stage: &str,
    agent: &str,
) -> Result<Option<DraftRevision>> {
    let basis: Option<String> = sqlx::query_scalar(
        "SELECT r.basis_json
         FROM workflow_proposal_draft_successors b
         JOIN workflow_proposal_draft_revisions r ON r.run_id=b.run_id AND r.draft_revision_id=b.root_revision_id
         WHERE b.run_id=$1 AND b.stage_execution_id=$2 AND b.agent_execution_id=$3",
    )
    .bind(run.to_string())
    .bind(stage)
    .bind(agent)
    .fetch_optional(pool)
    .await?;
    match basis {
        Some(basis) => selected_revision(pool, &serde_json::from_str(&basis)?, stage, agent).await,
        None => Ok(None),
    }
}

async fn prior_retry_root(
    conn: &mut PgConnection,
    current: &DraftBasis,
    work_item: &str,
) -> Result<Option<String>> {
    // Include a predecessor already associated with a root, so a retry of a
    // retry or a restarted work item still leads directly to the original.
    let root = sqlx::query_scalar(
        "WITH candidates AS (
            SELECT r.root_revision_id,old.stage_execution_id,old.agent_id,old.rowid AS old_rowid,
                   origin.source_work_item_id
            FROM workflow_proposal_draft_revisions r
            JOIN agent_executions old ON old.id=r.source_agent_execution_id
            JOIN workflow_output_submission_origins origin
              ON origin.run_id=r.run_id AND origin.agent_execution_id=old.id
            WHERE r.run_id=$1 AND r.parent_revision_id IS NULL
            UNION ALL
            SELECT b.root_revision_id,old.stage_execution_id,old.agent_id,old.rowid,b.source_work_item_id
            FROM workflow_proposal_draft_successors b
            JOIN agent_executions old ON old.id=b.agent_execution_id
            WHERE b.run_id=$1
         )
         SELECT candidate.root_revision_id FROM candidates candidate
         JOIN stage_executions old ON old.id=candidate.stage_execution_id
         JOIN stage_executions cur ON cur.id=$2 AND cur.run_id=old.run_id
           AND cur.stage_id=old.stage_id AND cur.iteration=old.iteration
         JOIN agent_executions a ON a.id=$3 AND a.stage_execution_id=cur.id AND a.agent_id=candidate.agent_id
         WHERE cur.run_id=$1 AND cur.attempt_number>1 AND candidate.old_rowid<a.rowid
           AND (old.attempt_number<cur.attempt_number
             OR (old.id=cur.id AND candidate.source_work_item_id=$4
               AND EXISTS (SELECT 1 FROM artifact_source_generation_claims c
                           JOIN agent_executions old_agent ON old_agent.id=c.agent_execution_id
                           WHERE c.source_work_item_id=$4 AND c.claim_state='superseded'
                             AND old_agent.rowid=candidate.old_rowid AND old_agent.status='cancelled')))
           AND NOT EXISTS (SELECT 1 FROM workflow_output_generations g
                           JOIN workflow_proposal_draft_revisions rev ON rev.root_revision_id=candidate.root_revision_id
                           WHERE g.run_id=$1 AND g.agent_execution_id=rev.settling_agent_execution_id)
         ORDER BY old.attempt_number DESC,candidate.old_rowid DESC LIMIT 1",
    )
    .bind(current.run_id.to_string())
    .bind(&current.source_stage_execution_id)
    .bind(&current.source_agent_execution_id)
    .bind(work_item)
    .fetch_optional(conn)
    .await?;
    Ok(root)
}

pub(super) async fn verify_successor(
    conn: &mut PgConnection,
    basis: &DraftBasis,
    stage: &str,
    agent: &str,
) -> Result<()> {
    if stage == basis.source_stage_execution_id {
        return Ok(());
    }
    let bound: bool = sqlx::query_scalar(
        "SELECT EXISTS(
            SELECT 1 FROM workflow_proposal_draft_successors b
            JOIN artifact_source_generation_claims c ON c.run_id=b.run_id AND c.stage_execution_id=b.stage_execution_id
              AND c.agent_execution_id=b.agent_execution_id AND c.source_work_item_id=b.source_work_item_id
              AND c.claim_state='active' AND c.closed_at IS NULL
            JOIN workflow_proposal_draft_revisions r ON r.run_id=b.run_id AND r.draft_revision_id=b.root_revision_id
            WHERE b.run_id=$1 AND b.stage_execution_id=$2 AND b.agent_execution_id=$3 AND r.basis_hash=$4)",
    )
    .bind(basis.run_id.to_string())
    .bind(stage)
    .bind(agent)
    .bind(digest(basis)?)
    .fetch_one(conn)
    .await?;
    if !bound {
        return Err(OutputError::Scope.into());
    }
    Ok(())
}
