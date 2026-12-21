//! Direct PostgreSQL dispatch for a frozen manual gate and an empty end.
//! Compile the original snapshot before taking database locks. Recheck its
//! exact bytes, the original command, stage, policy and lease inside them.
use super::{gate::Boundary, stage, Basis, Cursor, Run, RunStatus, Store, WorkItem};
use crate::{
    evidence_spool::sha256_hex,
    repos::{
        review_source_access::search_postgres, work_items::PreparedAdvanceClaim, workflow_conflicts,
    },
    session_store::backup::native::operator,
};
use anyhow::{ensure, Context, Result};
use chrono::Utc;
use domain::{
    ids::StageExecutionId,
    stage::{StageExecution, StageSettlementKind, StageStatus},
    workflow_conflict::{
        transition_id_for, CandidateTransitionEvaluation, CandidateTransitionResult,
    },
};
use serde_json::Value;
use sqlx::PgConnection;
use std::sync::Arc;
use workflow::{
    condition::{parse, Expression},
    plan::CompiledState,
};

fn validate<'a>(store: &Store, prepared: &PreparedAdvanceClaim, run: &'a Run) -> Result<&'a str> {
    let owner = &prepared.claim().owner;
    super::validate_claim(owner, prepared.item(), run.id)?;
    ensure!(
        owner.key().store == store.id
            && run.status == RunStatus::Running
            && run.completed_at.is_none()
            && run.cancellation_requested_at.is_none()
            && prepared.item().stage_id.is_none(),
        "continuation_owner_changed"
    );
    run.current_state
        .as_deref()
        .context("missing_continuation_state")
}

fn empty(state: &CompiledState) -> bool {
    state.tasks.is_empty()
        && state.post_approval_tasks.is_empty()
        && state.dynamic_parallel.is_none()
        && state.loop_config.is_none()
        && state.system_task.is_none()
}

pub(super) fn terminal(state: &CompiledState) -> bool {
    state.is_end && !state.is_manual_gate && state.transitions.is_empty() && empty(state)
}

pub(crate) async fn advance(
    store: &Arc<Store>,
    prepared: &PreparedAdvanceClaim,
    run: &Run,
) -> Result<String> {
    let state = validate(store, prepared, run)?;
    let plan = super::compiled(run)?;
    let gate = plan.states.get(state).context("missing_granted_state")?;
    let [edge] = gate.transitions.as_slice() else {
        anyhow::bail!("grant_requires_graph_evaluation")
    };
    ensure!(
        gate.is_manual_gate
            && !gate.is_end
            && empty(gate)
            && plan.review_context_contract_version.is_none()
            && matches!(
                parse(&edge.condition, plan.versioned_outputs),
                Some(Expression::Approval { granted: true })
            )
            && plan.states.get(&edge.to).is_some_and(terminal),
        "grant_requires_graph_evaluation"
    );
    let basis = super::capture(store, prepared.item().clone(), run, state, None)
        .await?
        .with_approval(Some(Some("granted".to_owned())));
    // The condition is a single approval predicate. select() rechecks the
    // decision and its exact stage before this cursor can become visible.
    let cursor = single_match(run, state, &edge.to);
    let committed = basis
        .publish_claimed(store.clone(), prepared.claim().owner.clone(), run, &cursor, super::ParentReceipt::Inline)
        .await
        .map_err(super::transport)?;
    Ok(committed.id)
}

pub(super) fn single_match(run: &Run, state: &str, to: &str) -> Cursor {
    let id = transition_id_for(state, to, 0);
    Cursor::selected(
        run.id.to_string(),
        state,
        &id,
        to,
        &[CandidateTransitionEvaluation {
            transition_id: id.clone(),
            from_state_id: state.into(),
            to_state_id: to.to_owned(),
            condition_expression_id: Some("transition_condition_0".into()),
            result: CandidateTransitionResult::Matched,
            required_artifacts: vec![],
            missing_artifacts: vec![],
            missing_fields: vec![],
            source_artifact_ids: vec![],
            source_agent_execution_id: None,
            sanitized_diagnostic: None,
        }],
    )
}

pub(super) async fn lock_snapshot(
    pg: &mut PgConnection,
    store: &Store,
    run: &Run,
    target: &str,
) -> Result<()> {
    let key = run.id.to_string();
    sqlx::query(include_str!("../grant/lock.sql"))
        .bind(&store.id)
        .bind(&key)
        .bind(target)
        .bind(&run.workflow_snapshot_json)
        .bind(&run.catalog_snapshot_json)
        .bind(&run.agent_catalog_yaml_path)
        .bind(&run.workflow_snapshot_hash)
        .bind(&run.catalog_snapshot_hash)
        .bind("running")
        .fetch_optional(&mut *pg)
        .await?
        .context("transition_plan_changed")?;
    search_postgres::bound_policy(pg, store, store.execution_confirmed(), &key).await?;
    Ok(())
}

pub(super) async fn verify_grant(
    pg: &mut PgConnection,
    store: &Store,
    basis: &Basis,
    run: &Run,
    cursor: &Cursor,
) -> Result<()> {
    // select() has already changed current_state in this transaction.
    lock_snapshot(pg, store, run, super::destination(cursor)?).await?;
    let source: Value = serde_json::from_str(&basis.source)?;
    let row: Vec<String> = sqlx::query_scalar(include_str!("continuation/grant.sql"))
        .bind(&store.id)
        .bind(run.id.to_string())
        .bind(&basis.parent.id)
        .bind(&cursor.current_state_id)
        .bind(source["id"].as_str())
        .fetch_all(pg)
        .await?;
    ensure!(row.len() == 1, "grant_continuation_not_unique");
    let guards: Vec<Value> = serde_json::from_str(&row[0])?;
    operator::approvals(&[serde_json::to_value(&basis.parent)?], &guards)?;
    Ok(())
}

pub(crate) async fn finish(
    store: &Arc<Store>,
    prepared: &PreparedAdvanceClaim,
    run: &Run,
) -> Result<StageExecutionId> {
    let state = validate(store, prepared, run)?;
    let plan = super::compiled(run)?;
    let end = plan.states.get(state).context("missing_terminal_state")?;
    ensure!(
        terminal(end) && plan.review_context_contract_version.is_none(),
        "terminal_requires_execution"
    );
    let at = Utc::now();
    let stage = StageExecution {
        id: StageExecutionId::new(),
        run_id: run.id,
        stage_id: state.to_owned(),
        label: end.label.clone(),
        status: StageStatus::Completed,
        iteration: 1,
        attempt_number: 1,
        settlement_kind: Some(StageSettlementKind::Completed),
        started_at: at,
        completed_at: Some(at),
        owner_agent: Some(end.owner.agent_id.clone()),
        provider: Some(end.owner.provider.clone()),
        model: end.owner.model.clone(),
        stage_type: end.state_type.clone(),
        validation_failure_json: None,
        evidence_packet_json: None,
        recovery_snapshot_json: None,
        retry_reason: None,
    };
    stage::write_claimed(
        store.clone(),
        prepared.item(),
        prepared.claim().owner.clone(),
        stage::Edit::Insert(&stage),
        Some(Boundary::End(run, at)),
        stage::Delivery::CompleteTerminal,
    )
    .await?;
    Ok(stage.id)
}

pub(super) async fn verify_destination(
    pg: &mut PgConnection,
    store: &Store,
    item: &WorkItem,
    run: &Run,
) -> Result<()> {
    let state = run.current_state.as_deref().context("missing_end_state")?;
    lock_snapshot(pg, store, run, state).await?;
    let payload: Value = serde_json::from_str(&item.payload_json)?;
    let mut parent = item.clone();
    parent.id = payload["parent"]
        .as_str()
        .context("missing_end_parent")?
        .into();
    ensure!(
        payload["reason"] == "state_transition"
            && payload["run_id"] == run.id.to_string()
            && payload["effects"] == false
            && payload["to"] == state
            && super::child_id(store, &parent)? == item.id
            && super::seal(store, &payload)? == payload["seal"],
        "invalid_end_work"
    );
    let (raw, body, attempt): (String, String, i64) =
        sqlx::query_as(include_str!("continuation/end.sql"))
            .bind(&store.id)
            .bind(run.id.to_string())
            .bind(&parent.id)
            .bind(state)
            .fetch_optional(&mut *pg)
            .await?
            .context("end_predecessor_changed")?;
    let cursor = workflow_conflicts::decode_cursor(run.id, &raw)?;
    ensure!(
        payload["parent_sha256"] == sha256_hex(body.as_bytes())
            && payload["parent_attempt"] == attempt
            && attempt > 0
            && payload["cursor_sha256"] == sha256_hex(&serde_json::to_vec(&cursor)?)
            && payload["from"] == cursor.current_state_id
            && super::destination(&cursor)? == state,
        "end_predecessor_changed"
    );
    Ok(())
}

pub(in crate::session_store) fn verify_cursors(
    store: &str,
    guards: &[Value],
    items: &[Value],
) -> Result<()> {
    use std::collections::HashMap;
    for row in items.iter().filter(|w| !w["transition_export_sha256"].is_null()) {
        let id = row["id"].as_str().context("missing_export_id")?;
        let run = row["run_id"].as_str().context("missing_export_run")?;
        let attempt = row["attempt_count"].as_i64().context("missing_export_attempt")?;
        let payload = row["payload_json"].as_str().context("missing_export_payload")?;
        let data: Value = serde_json::from_str(payload)?;
        let parent = data["parent"].as_str().context("missing_transition_parent")?;
        ensure!(row["kind"] == "advance_run" && row["status"] == "failed" && attempt > 0
            && data["run_id"] == run && data["reason"] == "state_transition" && data["effects"] == true
            && data["seal"] == super::successor_seal(store, &data)?
            && id == format!("transition-export:{}", super::successor_id(store, parent)?)
            && row["transition_export_sha256"] == super::export_digest(store, id, run, attempt, payload),
            "failed_transition_export_mismatch");
    }
    let mut cursors = HashMap::new();
    for row in guards
        .iter()
        .filter(|g| g["relation"] == "control_workflow_transition_cursors")
    {
        let id = row["identity"]
            .as_str()
            .context("missing_cursor_key")?
            .parse()?;
        let cursor = workflow_conflicts::decode_cursor(id, &row["facts"].to_string())?;
        ensure!(
            cursors.insert(id.to_string(), cursor).is_none(),
            "duplicate_cursor_key"
        );
    }
    let queue: HashMap<_, _> = items
        .iter()
        .filter_map(|row| Some((row["id"].as_str()?, row)))
        .collect();
    for row in items
        .iter()
        .filter(|w| w["kind"] == "advance_run" && w["status"] == "pending")
    {
        let data: Value = serde_json::from_str(
            row["payload_json"]
                .as_str()
                .context("missing_pending_payload")?,
        )?;
        // Only a graph continuation carries a sealed parent with its cursor
        // hash. A running child may itself already have selected another edge.
        if data.get("parent").is_none() && data.get("cursor_sha256").is_none() {
            continue;
        }
        let source = data["parent"]
            .as_str()
            .context("missing_transition_parent")?;
        let parent = queue.get(source).context("unknown_transition_parent")?;
        let key = row["run_id"].as_str().context("missing_transition_run")?;
        let current = cursors.get(key).context("missing_pending_cursor")?;
        let child = super::successor_id(store, source)?;
        let expected = if data["effects"] == true {
            format!("transition-export:{child}")
        } else {
            child
        };
        let attempt = data["parent_attempt"]
            .as_i64()
            .context("missing_transition_attempt")?;
        let raw = parent["payload_json"]
            .as_str()
            .context("missing_parent_payload")?;
        // If a committed export lost its reply, the one pending successor
        // is the receipt. Verify the entire link before accepting an older
        // cursor. The successor itself must still match the live cursor.
        let prior;
        let cursor = if data["cursor_sha256"] == sha256_hex(&serde_json::to_vec(current)?) {
            if let Some(snapshot) = data.get("export_cursor") {
                ensure!(data["effects"] == true && snapshot == &serde_json::to_value(current)?,
                    "pending_transition_mismatch");
            }
            current
        } else {
            ensure!(data["effects"] == true && row["last_error"] == "transition_publication_pending"
                && row["attempt_count"].as_i64().is_some_and(|n| n > 0),
                "pending_transition_mismatch");
            prior = serde_json::from_value::<super::Cursor>(data["export_cursor"].clone())?;
            let id = row["id"].as_str().context("missing_pending_id")?;
            let suffix = super::successor_id(store,id)?;
            let receipt = format!("transition-export:{suffix}");
            let next = queue.get(receipt.as_str()).context("missing_export_successor")?;
            let next_data: Value = serde_json::from_str(next["payload_json"].as_str()
                .context("missing_pending_payload")?)?;
            ensure!(prior.run_id == key && serde_json::to_value(&prior)? == data["export_cursor"]
                && next["kind"] == "advance_run" && next["status"] == "pending"
                && next["attempt_count"] == 0 && next["run_id"] == key
                && next_data["parent"] == id && next_data["parent_attempt"] == row["attempt_count"]
                && next_data["effects"] == true && next_data["from"] == data["to"]
                && next_data["cursor_sha256"] == sha256_hex(&serde_json::to_vec(current)?)
                && next_data["seal"] == super::successor_seal(store,&next_data)?,
                "pending_transition_mismatch");
            &prior
        };
        ensure!(
            data["reason"] == "state_transition"
                && data["seal"] == super::successor_seal(store, &data)?
                && data["effects"].is_boolean()
                && expected == row["id"]
                && row["stage_id"].is_null()
                && data["run_id"] == key
                && parent["run_id"] == key
                && parent["kind"] == "advance_run"
                && attempt > 0
                && parent["attempt_count"]
                    .as_i64()
                    .is_some_and(|v| v >= attempt)
                && data["parent_sha256"] == sha256_hex(raw.as_bytes())
                && data["from"] == cursor.current_state_id
                && data["to"] == super::destination(cursor)?
                && data["cursor_sha256"] == sha256_hex(&serde_json::to_vec(cursor)?),
            "pending_transition_mismatch"
        );
    }
    Ok(())
}
