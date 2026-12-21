//! The cursor determines whether recovery may advance a run. A missing cursor
//! is meaningful only in a confirmed, available execution store.
use super::{RunId, PgPool, WorkflowTransitionCursorRecord};
use crate::{
    review_storage::{bounded, REMOTE_DEADLINE},
    session_store::{self, authority::native, Store},
};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};

/// Match the complete persistent row from upsert_transition_cursor_tx. The
/// timestamp column uses an explicit UTC offset and the record keeps serde's
/// original spelling. Control replay compares every field, including nulls.
pub(crate) fn transition_facts(cursor: &WorkflowTransitionCursorRecord) -> Result<Value> {
    Ok(json!({
        "run_id": cursor.run_id,
        "current_state_id": cursor.current_state_id,
        "cursor_status": cursor.cursor_status,
        "resume_policy": cursor.resume_policy,
        "selected_transition_id": cursor.selected_transition_id,
        "selected_next_state_id": cursor.selected_next_state_id,
        "conflict_id": cursor.conflict_id,
        "conflict_fingerprint": cursor.conflict_fingerprint,
        "candidate_transition_hash": cursor.candidate_transition_hash,
        "terminal_failure_reason": cursor.terminal_failure_reason,
        "updated_at": cursor.updated_at.to_rfc3339(),
        "record_json": serde_json::to_string(cursor)?,
    }))
}

pub(crate) fn decode(run: RunId, raw: &str) -> Result<WorkflowTransitionCursorRecord> {
    let facts: Value = serde_json::from_str(raw)?;
    let body = facts["record_json"]
        .as_str()
        .context("transition_record_missing")?;
    let cursor: WorkflowTransitionCursorRecord =
        serde_json::from_str(body).context("transition_record_invalid")?;
    ensure!(
        cursor.run_id == run.to_string()
            && cursor.schema_version == WorkflowTransitionCursorRecord::SCHEMA_VERSION
            && !cursor.current_state_id.trim().is_empty()
            && facts == transition_facts(&cursor)?,
        "transition_record_mismatch"
    );
    let selection = cursor.selected_transition_id.as_deref();
    let next = cursor.selected_next_state_id.as_deref();
    let present = |v: Option<&str>| v.is_some_and(|s| !s.trim().is_empty());
    let valid = match (cursor.cursor_status.as_str(), cursor.resume_policy.as_str()) {
        (
            "graph_transition_selected" | "operator_transition_selected",
            "continue_from_selected_transition",
        ) => present(selection) && present(next),
        (
            "stage_retry_scheduled" | "manual_release_rejection_loopback",
            "continue_from_selected_transition",
        ) => selection.is_none() && present(next),
        ("awaiting_conflict_resolution", "await_conflict_resolution")
        | ("lead_mediation_pending", "await_mediation_settlement")
        | ("terminal_unverifiable", "terminal_failure") => selection.is_none() && next.is_none(),
        _ => false,
    };
    ensure!(valid, "transition_state_invalid");
    Ok(cursor)
}

pub(super) async fn read(
    pool: &PgPool,
    store: &Store,
    run: RunId,
) -> Result<Option<WorkflowTransitionCursorRecord>> {
    let _admission = tokio::time::timeout(REMOTE_DEADLINE, session_store::publication_read(pool))
        .await
        .context("transition_read_timeout")?
        .context("transition_owner_missing")?;
    native::require_confirmed(store)?;
    let frontier = store.execution_confirmed();
    // Check both keys so that moving a guard cannot turn a parked transition
    // into an empty result. Never accept two different rows for the same run.
    let rows = bounded(
        sqlx::query_as::<_, (Option<String>, Option<String>)>(
            r#"SELECT c.identity,c.facts::text
               FROM public.session_stores s JOIN public.execution_frontiers f USING(store_id)
               LEFT JOIN public.publication_guards c ON c.store_id=s.store_id
                 AND c.relation='control_workflow_transition_cursors'
                 AND (c.identity=$4 OR c.facts->>'run_id'=$4)
               LEFT JOIN public.publication_guards g ON g.store_id=s.store_id
                 AND g.relation='runs' AND g.identity=$4
               LEFT JOIN public.publication_guards r ON r.store_id=s.store_id
                 AND r.relation='control_runs' AND r.identity=$4
               LEFT JOIN public.publication_guards p ON p.store_id=s.store_id
                 AND p.relation='control_run_snapshots' AND p.identity=$4
               WHERE s.store_id=$1 AND s.import_sha256=$2 AND f.applied_seq=$3
                 AND current_setting('synchronous_commit')='on'
                 AND NOT EXISTS (SELECT 1 FROM public.publication_guards q
                     WHERE q.store_id=$1 AND q.relation='review_source_quarantine')
                 AND ((g.identity IS NULL AND r.identity IS NULL AND p.identity IS NULL AND c.identity IS NULL)
                   OR (g.facts->>'id'=$4 AND r.facts->>'id'=$4 AND p.facts->>'id'=$4
                     AND g.facts->'context_valid'='1'::jsonb
                     AND g.facts->'context_version' IN ('null'::jsonb,'"v1"'::jsonb)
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
                     AND p.facts->'catalog_snapshot_hash'=r.facts->'catalog_snapshot_hash'))
               LIMIT 2"#,
        )
        .bind(&store.id)
        .bind(&store.digest)
        .bind(frontier)
        .bind(run.to_string())
        .fetch_all(&store.pg),
    )
    .await
    .context("read_postgresql_transition")?;
    native::require_confirmed(store)?;
    ensure!(
        store.execution_confirmed() == frontier,
        "transition_frontier_changed"
    );
    match rows.as_slice() {
        [(None, None)] => Ok(None),
        [(Some(id), Some(raw))] if id == &run.to_string() => Ok(Some(decode(run, raw)?)),
        [] => anyhow::bail!("transition_owner_unavailable"),
        _ => anyhow::bail!("transition_identity_mismatch"),
    }
}
