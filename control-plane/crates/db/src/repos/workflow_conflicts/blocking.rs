//! A missing blocker is a transition decision. Verify the execution owner and
//! the current run policy in the same snapshot as the selected conflict.
use super::{
    current_blocking_statuses, is_current_blocking_status, RunId, PgPool,
    WorkflowConflictRecord,
};
use crate::{
    repos::review_source_access::PolicyRule,
    review_storage::bounded,
    session_store::{authority::native, Store},
};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};

/// Reproduce the columns written by write_conflict_insert_tx and
/// write_conflict_update_tx, including explicit nulls and exact JSON text.
pub(super) fn facts(record: &WorkflowConflictRecord, ordinal: i64) -> Result<Value> {
    Ok(json!({
        "conflict_id": record.conflict_id,
        "conflict_fingerprint": record.conflict_fingerprint,
        "run_id": record.run_id,
        "stage_execution_id": record.stage_execution_id,
        "lineage_id": record.lineage_id,
        "current_state_id": record.current_state_id,
        "reason": record.reason.to_string(),
        "operator_label": record.operator_label,
        "status": record.status.to_string(),
        "candidate_transitions_json": serde_json::to_string(&record.candidate_transitions)?,
        "candidate_transition_hash": record.candidate_transition_hash,
        "advisory_evidence_refs_json": serde_json::to_string(&record.advisory_evidence_refs)?,
        "lead_agent_id": record.lead_agent_id,
        "mediation_record_id": record.mediation_record_id,
        "created_at": record.created_at.to_rfc3339(),
        "updated_at": record.updated_at.to_rfc3339(),
        "resolved_at": record.resolved_at.map(|dt| dt.to_rfc3339()),
        "superseded_by_conflict_id": record.superseded_by_conflict_id,
        "resolution_record_json": record.resolution_record_json.as_ref().map(ToString::to_string),
        "terminal_failure_reason": record.terminal_failure_reason,
        "diagnostic_redaction_tier": record.diagnostic_redaction_tier,
        "record_json": serde_json::to_string(record)?,
        "rowid": ordinal,
    }))
}

pub(super) fn decode(run: RunId, id: &str, raw: &str) -> Result<WorkflowConflictRecord> {
    let columns: Value = serde_json::from_str(raw)?;
    let body = columns["record_json"]
        .as_str()
        .context("missing_conflict_record")?;
    let record: WorkflowConflictRecord =
        serde_json::from_str(body).context("decode WorkflowConflictRecord")?;
    let ordinal = columns["rowid"]
        .as_i64()
        .context("missing_conflict_order")?;
    ensure!(
        record.run_id == run.to_string()
            && id == record.conflict_id
            && is_current_blocking_status(&record.status)
            && matches!(
                record.diagnostic_redaction_tier.as_str(),
                "operator_safe" | "debug" | "internal"
            )
            && columns == facts(&record, ordinal)?,
        "workflow_conflict_mismatch"
    );
    Ok(record)
}

pub(super) async fn read(
    pool: &PgPool,
    store: &Store,
    run: RunId,
) -> Result<Option<WorkflowConflictRecord>> {
    // The caller already resolved this pool to its admitted authority.
    ensure!(!pool.is_closed(), "conflict_owner_missing");
    // An open writer has published nothing yet, so the committed blocker still
    // stands and the read does not wait for it. Only a commit that moves the
    // frontier under the read sends it to the publication barrier. It joins
    // the barrier before borrowing a connection, like the transition cursor.
    if let Some(found) = at_frontier(pool, store, run).await? {
        return Ok(found);
    }
    let _admission = tokio::time::timeout(
        crate::review_storage::REMOTE_DEADLINE,
        store.publication_read(),
    )
    .await
    .context("conflict_read_timeout")?;
    native::require_confirmed(store)?;
    at_frontier(pool, store, run)
        .await?
        .context("conflict_frontier_changed")
}

/// Read once at the confirmed frontier. The outer `None` means that the
/// frontier was unconfirmed or moved, so nothing was decided.
async fn at_frontier(
    pool: &PgPool,
    store: &Store,
    run: RunId,
) -> Result<Option<Option<WorkflowConflictRecord>>> {
    // The operator reads only committed state. A single statement verifies
    // both the token and sequence in the same snapshot as the conflict.
    if native::require_confirmed(store).is_err() {
        return Ok(None);
    }
    let frontier = store.execution_confirmed();
    let token = store.execution_token();
    let statuses = current_blocking_statuses().map(|status| status.to_string());
    // The historical selector orders by the stored timestamp strings, not
    // their parsed instants. A damaged status must not hide a live blocker.
    let row = bounded(
        sqlx::query_as::<_, (Option<String>, Option<String>, Option<String>)>(
            r#"SELECT c.identity,c.facts::text,a.facts->>'rules_json'
               FROM public.session_stores s JOIN public.execution_frontiers f USING(store_id)
               LEFT JOIN public.publication_guards g ON g.store_id=s.store_id
                 AND g.relation='runs' AND g.identity=$4
               LEFT JOIN public.publication_guards r ON r.store_id=s.store_id
                 AND r.relation='control_runs' AND r.identity=$4
               LEFT JOIN public.publication_guards p ON p.store_id=s.store_id
                 AND p.relation='control_run_snapshots' AND p.identity=$4
               LEFT JOIN public.publication_guards a ON a.store_id=s.store_id
                 AND a.relation='review_source_access_policies' AND a.identity=$4
               LEFT JOIN public.publication_guards b ON b.store_id=s.store_id
                 AND b.relation='control_review_source_access_policies' AND b.identity=$4
               LEFT JOIN LATERAL (
                 SELECT x.identity,x.facts FROM public.publication_guards x
                 WHERE x.store_id=s.store_id AND x.relation='control_workflow_conflicts'
                   AND (x.facts->>'run_id'=$4 OR CASE WHEN STRPOS(x.facts->>'record_json',$4)>0
                        THEN (x.facts->>'record_json')::jsonb->>'run_id'=$4 ELSE FALSE END)
                   AND CASE WHEN x.facts->>'status'=ANY($5::text[]) OR x.facts->>'status' IS NULL THEN TRUE
                         ELSE (x.facts->>'record_json')::jsonb->>'status'
                                IS DISTINCT FROM x.facts->>'status' END
                 ORDER BY (x.facts->>'updated_at') COLLATE "C" DESC,
                          (x.facts->>'created_at') COLLATE "C" DESC,
                          (x.facts->>'rowid')::bigint ASC,x.identity ASC LIMIT 1
               ) c ON TRUE
               WHERE s.store_id=$1 AND s.import_sha256=$2 AND f.applied_seq=$3 AND f.token=$6
                 AND CURRENT_SETTING('synchronous_commit')='on'
                 AND NOT EXISTS (SELECT 1 FROM public.publication_guards q
                     WHERE q.store_id=$1 AND q.relation='review_source_quarantine')
                 AND ((g.identity IS NULL AND r.identity IS NULL AND p.identity IS NULL
                       AND a.identity IS NULL AND b.identity IS NULL AND c.identity IS NULL)
                   OR (g.facts->>'id'=$4 AND r.facts->>'id'=$4 AND p.facts->>'id'=$4
                     AND g.facts->'context_valid'='1'::jsonb
                     AND g.facts->'context_version'=ANY(ARRAY['null'::jsonb,'"v1"'::jsonb])
                     AND g.facts->'context_version'=COALESCE(
                       (p.facts->>'workflow_snapshot_json')::jsonb #> '{workflow,review_context_contract_version}',
                       'null'::jsonb)
                     AND g.facts->'idea_id'=r.facts->'idea_id'
                     AND g.facts->'status'=r.facts->'status'
                     AND g.facts->'current_state'=r.facts->'current_state'
                     AND g.facts->'cancellation_requested_at'=r.facts->'cancellation_requested_at'
                     AND g.facts->'workflow_snapshot_hash'=r.facts->'workflow_snapshot_hash'
                     AND g.facts->'catalog_snapshot_hash'=r.facts->'catalog_snapshot_hash'
                     AND p.facts->'workflow_snapshot_hash'=r.facts->'workflow_snapshot_hash'
                     AND p.facts->'catalog_snapshot_hash'=r.facts->'catalog_snapshot_hash'
                     AND ((b.identity IS NULL AND a.facts=JSONB_BUILD_OBJECT(
                           'run_id',g.identity,'version',0,'rules_json',NULL))
                        OR (b.facts->>'run_id'=$4 AND (b.facts->>'version')::bigint>0
                           AND JSONB_TYPEOF(b.facts->'version')='number'
                           AND JSONB_TYPEOF(b.facts->'rules_json')='string'
                           AND a.facts=JSONB_BUILD_OBJECT('run_id',g.identity,
                               'version',b.facts->'version','rules_json',b.facts->'rules_json')))))"#,
        )
        .bind(&store.id)
        .bind(&store.digest)
        .bind(frontier)
        .bind(run.to_string())
        .bind(statuses.as_slice())
        .bind(&token)
        .fetch_optional(&store.pg),
    )
    .await
    .context("read_postgresql_workflow_conflict")?;
    ensure!(!pool.is_closed(), "conflict_owner_missing");
    if native::require_confirmed(store).is_err()
        || store.execution_confirmed() != frontier
        || store.execution_token() != token
    {
        return Ok(None);
    }
    let Some((id, raw, rules)) = row else {
        return Ok(None);
    };
    if let Some(rules) = rules {
        let rules: Vec<PolicyRule> =
            serde_json::from_str(&rules).context("conflict_policy_invalid")?;
        let mut keys = std::collections::BTreeSet::new();
        for rule in rules {
            ensure!(
                rule.recipient.run_id() == run
                    && !rule.source_name.is_empty()
                    && keys.insert((serde_json::to_string(&rule.recipient)?, rule.source_name)),
                "conflict_policy_mismatch"
            );
        }
    }
    match (id, raw) {
        (None, None) => Ok(Some(None)),
        (Some(id), Some(raw)) => Ok(Some(Some(decode(run, &id, &raw)?))),
        _ => anyhow::bail!("conflict_identity_mismatch"),
    }
}
