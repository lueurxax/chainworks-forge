use super::*;

pub async fn reserve_provider_send(pool: &PgPool, grant: &AmendmentGrant) -> Result<bool> {
    let request = &grant.request;
    let operation = class_a_operation(
        "workflow_outputs.draft_dispatch",
        WriteLane::CriticalBarrier,
        &grant.grant_id,
    );
    let mut transaction =
        begin_registered_immediate_transaction(pool, operation, "workflow_outputs.draft_dispatch")
            .await?;
    let stored: Option<String> = sqlx::query_scalar(
        "SELECT g.grant_json FROM workflow_proposal_draft_grants g
         WHERE g.grant_id=$1 AND g.run_id=$2",
    )
    .bind(&grant.grant_id)
    .bind(request.basis.run_id.to_string())
    .fetch_optional(&mut **transaction)
    .await?;
    let stored: AmendmentGrant = serde_json::from_str(&stored.ok_or(OutputError::Scope)?)?;
    if stored != *grant {
        return Err(OutputError::Scope.into());
    }
    let sent: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM workflow_proposal_draft_dispatches WHERE grant_id=$1)",
    )
    .bind(&grant.grant_id)
    .fetch_one(&mut **transaction)
    .await?;
    if sent {
        transaction.commit().await?;
        return Ok(false);
    }
    let available: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM workflow_proposal_draft_attempts
         WHERE grant_id=$1 AND outcome='reserved')",
    )
    .bind(&grant.grant_id)
    .fetch_one(&mut **transaction)
    .await?;
    if !available {
        return Err(DraftError::Grant.into());
    }
    let parent = parent_tip(
        &mut transaction,
        &request.basis,
        &request.parent_revision_id,
    )
    .await?;
    verify_current(
        &mut transaction,
        &request.basis,
        &request.current_stage_execution_id,
        &request.current_agent_execution_id,
        &parent.output_hashes,
    )
    .await?;
    let unresolved: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM workflow_proposal_draft_dispatches d
         JOIN workflow_proposal_draft_grants g ON g.grant_id=d.grant_id
         WHERE g.run_id=$1 AND g.root_revision_id=$2 AND d.reconciled_at IS NULL)",
    )
    .bind(request.basis.run_id.to_string())
    .bind(&parent.root_revision_id)
    .fetch_one(&mut **transaction)
    .await?;
    if unresolved {
        return Err(OutputError::Scope.into());
    }
    sqlx::query(
        "INSERT INTO workflow_proposal_draft_dispatches (grant_id,run_id,agent_execution_id,sent_at) VALUES ($1,$2,$3,$4)",
    ).bind(&grant.grant_id).bind(request.basis.run_id.to_string())
        .bind(&request.current_agent_execution_id).bind(Utc::now().to_rfc3339())
        .execute(&mut **transaction).await?;
    transaction.commit().await?;
    Ok(true)
}

/// Reconcile the original root's sends before admitting another provider call.
/// An unknown outcome holds; a durable response is consumed without resending.
/// This is engine-only: the ordinary amendment boundary never substitutes callers.
pub async fn reconcile_provider_sends(
    pool: &PgPool,
    basis: &DraftBasis,
    current_stage: &str,
    current_agent: &str,
) -> Result<bool> {
    let mut connection = pool.acquire().await?;
    verify_current(
        &mut connection,
        basis,
        current_stage,
        current_agent,
        &BTreeMap::new(),
    )
    .await?;
    let root = root_id(&mut connection, basis)
        .await?
        .ok_or(OutputError::NotFound)?;
    let rows: Vec<(String, Option<String>, String)> = sqlx::query_as(
        "SELECT d.grant_id,d.result_json,g.grant_json FROM workflow_proposal_draft_dispatches d
         JOIN workflow_proposal_draft_grants g ON g.grant_id=d.grant_id
         WHERE g.run_id=$1 AND g.root_revision_id=$2 AND d.reconciled_at IS NULL
         ORDER BY d.sent_at,d.grant_id",
    )
    .bind(basis.run_id.to_string())
    .bind(&root)
    .fetch_all(&mut *connection)
    .await?;
    drop(connection);
    for (grant_id, json, grant_json) in rows {
        let Some(json) = json else {
            return Ok(false);
        };
        let result: Value = serde_json::from_str(&json)?;
        let grant: AmendmentGrant = serde_json::from_str(&grant_json)?;
        let outcome = match result.get("status").and_then(Value::as_str) {
            // A transport failure does not establish whether the provider
            // received or completed the request. Preserve its send fence.
            Some("transport_failure") => return Ok(false),
            Some("failed" | "cancelled") => "failed",
            Some("completed") => {
                let amendments: Vec<_> = result
                    .get("returned_outputs")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter(|output| {
                        output.get("name").and_then(Value::as_str)
                            == Some("proposal_draft_amendment")
                    })
                    .collect();
                let request = (amendments.len() == 1)
                    .then(|| amendments[0])
                    .and_then(|output| {
                        serde_json::from_value::<Vec<u8>>(output.get("content")?.clone()).ok()
                    })
                    .and_then(|bytes| serde_json::from_slice::<AmendDraft>(&bytes).ok());
                match request {
                    Some(request) if response_matches_grant(&request, &grant, basis) => {
                        // Failed claims, stale parents, I/O errors and ambiguous applications
                        // retain the response for operator reconciliation rather than resend.
                        match super::apply_amendment(
                            pool,
                            &request,
                            current_stage,
                            current_agent,
                            true,
                        )
                        .await
                        {
                            Ok(AmendmentOutcome::Applied(_)) => "applied",
                            Ok(AmendmentOutcome::Rejected(_)) => "rejected",
                            Err(_) => return Ok(false),
                        }
                    }
                    _ => "rejected",
                }
            }
            _ => return Ok(false),
        };
        let operation = class_a_operation(
            "workflow_outputs.draft_dispatch_reconcile",
            WriteLane::CriticalBarrier,
            &grant_id,
        );
        let mut transaction = begin_registered_immediate_transaction(
            pool,
            operation,
            "workflow_outputs.draft_dispatch_reconcile",
        )
        .await?;
        verify_current(
            &mut transaction,
            basis,
            current_stage,
            current_agent,
            &BTreeMap::new(),
        )
        .await?;
        sqlx::query("UPDATE workflow_proposal_draft_dispatches SET reconciled_at=$1,reconciliation_outcome=$2 WHERE grant_id=$3 AND reconciled_at IS NULL")
            .bind(Utc::now().to_rfc3339()).bind(outcome).bind(&grant_id)
            .execute(&mut **transaction).await?;
        sqlx::query(
            "UPDATE workflow_proposal_draft_attempts SET outcome=$1 WHERE grant_id=$2 AND outcome='reserved'",
        )
        .bind(outcome)
        .bind(&grant_id)
        .execute(&mut **transaction)
        .await?;
        transaction.commit().await?;
    }
    Ok(true)
}

fn response_matches_grant(
    request: &AmendDraft,
    grant: &AmendmentGrant,
    basis: &DraftBasis,
) -> bool {
    request.schema_version == 1
        && !request.idempotency_key.is_empty()
        && request.idempotency_key.len() <= 1024
        && request.grant_id == grant.grant_id
        && &request.basis == basis
        && grant.request.basis == request.basis
        && grant.request.current_stage_execution_id == request.current_stage_execution_id
        && grant.request.current_agent_execution_id == request.current_agent_execution_id
        && grant.request.parent_revision_id == request.parent_revision_id
        && grant.parent_hashes == request.parent_hashes
}

/// Engine-only diagnostic readback from rejected, durably received responses.
/// A new execution may reuse diagnostics only for its exact selected parent.
pub async fn rejected_amendment_responses(
    pool: &PgPool,
    revision: &DraftRevision,
    current_stage: &str,
    current_agent: &str,
) -> Result<Vec<(AmendmentGrant, Vec<u8>)>> {
    let mut transaction = pool.begin().await?;
    let parent = parent_tip(
        &mut transaction,
        &revision.basis,
        &revision.draft_revision_id,
    )
    .await?;
    if parent.output_hashes != revision.output_hashes {
        return Err(OutputError::GenerationConflict.into());
    }
    verify_current(
        &mut transaction,
        &revision.basis,
        current_stage,
        current_agent,
        &parent.output_hashes,
    )
    .await?;
    let rows: Vec<(String, String)> = sqlx::query_as(
        "SELECT g.grant_json,d.result_json FROM workflow_proposal_draft_dispatches d
         JOIN workflow_proposal_draft_grants g ON g.grant_id=d.grant_id
         WHERE g.run_id=$1 AND g.root_revision_id=$2 AND g.parent_revision_id=$3
           AND d.reconciliation_outcome='rejected' AND d.result_json IS NOT NULL
         ORDER BY d.sent_at DESC,d.grant_id DESC LIMIT 2",
    )
    .bind(revision.basis.run_id.to_string())
    .bind(&revision.root_revision_id)
    .bind(&revision.draft_revision_id)
    .fetch_all(&mut *transaction)
    .await?;
    let mut responses = Vec::new();
    for (grant, result) in rows {
        let grant: AmendmentGrant = serde_json::from_str(&grant)?;
        if grant.request.basis != revision.basis || grant.parent_hashes != revision.output_hashes {
            return Err(OutputError::Scope.into());
        }
        let result: Value = serde_json::from_str(&result)?;
        let outputs: Vec<_> = result
            .get("returned_outputs")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter(|output| {
                output.get("name").and_then(Value::as_str) == Some("proposal_draft_amendment")
            })
            .collect();
        if outputs.len() == 1 {
            if let Some(content) = outputs[0].get("content") {
                if let Ok(bytes) = serde_json::from_value::<Vec<u8>>(content.clone()) {
                    responses.push((grant, bytes));
                }
            }
        }
    }
    transaction.commit().await?;
    Ok(responses)
}

pub async fn finish_provider_send(pool: &PgPool, grant_id: &str, result: &Value) -> Result<()> {
    let serialized = serde_json::to_string(result)?;
    if !result.is_object() || serialized.len() > 64 * 1024 * 1024 {
        return Err(OutputError::InvalidRequest.into());
    }
    let operation = class_a_operation(
        "workflow_outputs.draft_dispatch_finish",
        WriteLane::CriticalBarrier,
        grant_id,
    );
    let mut transaction = begin_registered_immediate_transaction(
        pool,
        operation,
        "workflow_outputs.draft_dispatch_finish",
    )
    .await?;
    let prior: Option<Option<String>> = sqlx::query_scalar(
        "SELECT result_json FROM workflow_proposal_draft_dispatches WHERE grant_id=$1",
    )
    .bind(grant_id)
    .fetch_optional(&mut **transaction)
    .await?;
    match prior {
        None => return Err(OutputError::NotFound.into()),
        Some(Some(json)) => {
            if serde_json::from_str::<Value>(&json)? != *result {
                return Err(OutputError::IdempotencyConflict.into());
            }
        }
        Some(None) => {
            sqlx::query(
                "UPDATE workflow_proposal_draft_dispatches SET result_json=$1 WHERE grant_id=$2",
            )
            .bind(serialized)
            .bind(grant_id)
            .execute(&mut **transaction)
            .await?;
        }
    }
    transaction.commit().await?;
    Ok(())
}

/// Safe report projection. Returned patches and validator evidence stay private.
pub async fn summary(pool: &PgPool, run_id: RunId) -> Result<Value> {
    let mut connection = pool.acquire().await?;
    let revisions: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM workflow_proposal_draft_revisions WHERE run_id=$1")
            .bind(run_id.to_string())
            .fetch_one(&mut *connection)
            .await?;
    let grants: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM workflow_proposal_draft_attempts WHERE run_id=$1")
            .bind(run_id.to_string())
            .fetch_one(&mut *connection)
            .await?;
    let rows = sqlx::query(
        "SELECT grant_id,agent_execution_id,sent_at,
         forge.field(result_json,'$.status') AS status,
         COALESCE(forge.field(result_json,'$.duration_ms')::bigint,forge.field(result_json,'$.elapsed_ms')::bigint) AS duration_ms,
         forge.field(result_json,'$.usage.input_tokens')::bigint AS input_count,
         forge.field(result_json,'$.usage.output_tokens')::bigint AS output_count,
         forge.field(result_json,'$.usage.cached_input_tokens')::bigint AS cached_count,
         forge.field(result_json,'$.cost_cents')::bigint AS cost_cents,
         reconciliation_outcome
         FROM workflow_proposal_draft_dispatches WHERE run_id=$1 ORDER BY sent_at,grant_id",
    ).bind(run_id.to_string()).fetch_all(&mut *connection).await?;
    let mut attempts = Vec::new();
    for row in rows {
        let status: Option<String> = row.try_get("status")?;
        let status = status
            .as_deref()
            .filter(|value| {
                matches!(
                    *value,
                    "completed" | "failed" | "cancelled" | "transport_failure"
                )
            })
            .unwrap_or("awaiting_reconciliation");
        attempts.push(serde_json::json!({
            "grant_id": row.try_get::<String, _>("grant_id")?,
            "agent_execution_id": row.try_get::<String, _>("agent_execution_id")?,
            "sent_at": row.try_get::<String, _>("sent_at")?,
            "status": status,
            "duration_ms": row.try_get::<Option<i64>, _>("duration_ms")?,
            "input_tokens": row.try_get::<Option<i64>, _>("input_count")?,
            "output_tokens": row.try_get::<Option<i64>, _>("output_count")?,
            "cached_input_tokens": row.try_get::<Option<i64>, _>("cached_count")?,
            "cost_cents": row.try_get::<Option<i64>, _>("cost_cents")?,
            "reconciliation_outcome": row.try_get::<Option<String>, _>("reconciliation_outcome")?,
        }));
    }
    let rows = sqlx::query(
        "SELECT r.draft_revision_id,r.parent_revision_id,r.source_agent_execution_id,
         r.settling_agent_execution_id,r.output_hashes_json,
         (SELECT CASE forge.field(c.checks_json,'$.passed') WHEN 'true' THEN 1::bigint WHEN 'false' THEN 0::bigint ELSE forge.field(c.checks_json,'$.passed')::bigint END FROM workflow_proposal_draft_checks c
          WHERE c.draft_revision_id=r.draft_revision_id ORDER BY c.created_at DESC,c.checks_hash DESC LIMIT 1) AS checks_passed,
         (SELECT forge.field(c.checks_json,'$.check_version') FROM workflow_proposal_draft_checks c
          WHERE c.draft_revision_id=r.draft_revision_id ORDER BY c.created_at DESC,c.checks_hash DESC LIMIT 1) AS check_version
         FROM workflow_proposal_draft_revisions r WHERE r.run_id=$1 ORDER BY r.created_at,r.draft_revision_id",
    ).bind(run_id.to_string()).fetch_all(&mut *connection).await?;
    let mut revision_evidence = Vec::new();
    for row in rows {
        let hashes: BTreeMap<String, String> =
            serde_json::from_str(&row.try_get::<String, _>("output_hashes_json")?)?;
        // Only engine-owned version labels enter the ordinary report.
        let version: Option<String> = row.try_get("check_version")?;
        revision_evidence.push(serde_json::json!({
            "draft_revision_id": row.try_get::<String, _>("draft_revision_id")?,
            "parent_revision_id": row.try_get::<Option<String>, _>("parent_revision_id")?,
            "source_agent_execution_id": row.try_get::<String, _>("source_agent_execution_id")?,
            "settling_agent_execution_id": row.try_get::<String, _>("settling_agent_execution_id")?,
            "output_hashes": hashes,
            "checks_passed": row.try_get::<Option<bool>, _>("checks_passed")?,
            "check_version": version.filter(|value| value == "p114_refinement_v1"),
        }));
    }
    Ok(serde_json::json!({
        "schema_version": 1, "private_revision_count": revisions,
        "reserved_attempt_count": grants, "repair_provider_calls": attempts.len(),
        "attempts": attempts, "revisions": revision_evidence,
    }))
}
