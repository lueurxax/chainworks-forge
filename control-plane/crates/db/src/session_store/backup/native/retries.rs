//! Verify the native P091 predecessor, target and retry wake as a unit.
use crate::repos::command_journal::RestoredRetry;
use crate::session_store::authority::{advance, native::manual_retry as retry};
use anyhow::{ensure, Context, Result};
use domain::commands::{CallerContext, PrincipalClass, RetryStageCmd};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};

pub(super) fn verify(items: &[Value], guards: &[Value]) -> Result<()> {
    let queue: HashMap<_, _> = items
        .iter()
        .filter_map(|row| Some((row["id"].as_str()?, row)))
        .collect();
    let mut index = HashMap::new();
    let mut leases = HashMap::new();
    for row in guards {
        let rel = row["relation"]
            .as_str()
            .context("missing_operator_relation")?;
        let key = row["identity"]
            .as_str()
            .context("missing_operator_identity")?;
        let facts = &row["facts"];
        ensure!(
            index.insert((rel, key), facts).is_none(),
            "repeated_operator_identity"
        );
        if rel == "control_command_idempotency"
            && facts["command"] == "stages.retry"
            && facts["lease_state"] == "committed"
        {
            let outcome = super::operator::data(facts, "outcome_json")?;
            let journal = outcome["journal_id"]
                .as_str()
                .context("missing_retry_journal")?;
            ensure!(
                leases
                    .insert(journal.to_owned(), (key, facts, outcome))
                    .is_none(),
                "duplicate_retry_journal"
            );
        }
    }
    let mut targeted = HashSet::new();
    let mut consumed = HashSet::new();
    let mut predecessors = HashSet::new();
    for ((rel, id), a) in &index {
        if *rel != "control_retry_stage_execution_authorities"
            || a["entry_kind"] != "full_stage_retry"
        {
            continue;
        }
        let target = a["source_retry_work_item_id"]
            .as_str()
            .context("missing_retry_wake")?;
        let w = queue.get(target).context("missing_retry_wake")?;
        if !advance::native_row(w) {
            continue;
        }
        let journal = a["source_command_journal_id"]
            .as_str()
            .context("missing_retry_journal")?;
        let j = index
            .get(&("control_command_journal", journal))
            .context("missing_retry_journal")?;
        let (lease_id, lease, outcome) = leases.get(journal).context("missing_retry_lease")?;
        let request = lease["request_id"]
            .as_str()
            .context("missing_retry_request")?;
        let principal = lease["principal_id"]
            .as_str()
            .context("missing_retry_principal")?;
        let generation = lease["lease_generation"]
            .as_i64()
            .context("missing_retry_generation")?;
        let c: RetryStageCmd = serde_json::from_value(
            super::operator::data(j, "payload_json")?["RetryStage"].clone(),
        )?;
        let run = c.run_id.to_string();
        ensure!(
            !principal.is_empty()
                && c.request_id.as_deref() == Some(request)
                && generation == 1
                && *lease_id == json!([principal, request, generation]).to_string()
                && lease["intent_hash"] == retry::intent(&c)?
                && j["command_type"] == "RetryStage"
                && j["result_status"] == "completed"
                && j["caller_principal_class"] == "operator"
                && j["id"] == journal
                && j["run_id"] == run
                && j["caller_principal_id"] == principal
                && outcome["request_id"] == request
                && outcome["run_id"] == run
                && outcome["stage_id"] == c.stage_id
                && outcome["command"] == "stages.retry"
                && outcome["advance_work_item_id"] == target
                && consumed.insert(journal),
            "retry_receipt_mismatch"
        );
        let body = super::operator::data(w, "payload_json")?;
        let source = body["source_stage_execution_id"]
            .as_str()
            .context("missing_retry_predecessor")?;
        ensure!(
            source != target
                && predecessors.insert(source.to_owned())
                && targeted.insert(target)
                && a["id"] == *id
                && *id == format!("p091-retry-authority:{target}")
                && a["target_stage_execution_id"] == target
                && a["run_id"] == run
                && a["stage_id"] == c.stage_id
                && w["run_id"] == run
                && w["stage_id"] == c.stage_id
                && body
                    == json!({"schema_version":"advance_run_payload.v1","run_id":run,"stage_id":c.stage_id,
               "target_stage_execution_id":target,"retry_authority_id":id,"source_stage_execution_id":source,
               "source_work_item_id":target,"enqueue_reason":"retry_stage","reason":"operator_full_stage_retry"}),
            "retry_wake_mismatch"
        );
        for (stage, number) in [(source, 1), (target, 2)] {
            let row = index
                .get(&("control_stage_executions", stage))
                .context("missing_retry_attempt")?;
            let small = index
                .get(&("stage_executions", stage))
                .context("missing_retry_guard")?;
            ensure!(
                row["id"] == stage
                    && row["run_id"] == run
                    && row["stage_id"] == c.stage_id
                    && row["stage_type"] == "manual_gate"
                    && row["attempt_number"] == number
                    && (number == 2
                        || (row["status"] == "skipped" && row["settlement_kind"] == "skipped"))
                    && [
                        "id",
                        "run_id",
                        "stage_id",
                        "status",
                        "attempt_number",
                        "iteration",
                        "stage_type",
                        "completed_at"
                    ]
                    .iter()
                    .all(|field| row[*field] == small[*field]),
                "retry_attempt_changed"
            );
        }
        let current = index.get(&("retry_stage_execution_authorities", *id));
        match a["authority_state"].as_str() {
            Some("active") => {
                let active = current.context("retry_authority_missing")?;
                ensure!(
                    active["run_id"] == run
                        && active["target_stage_execution_id"] == target
                        && active["authority_state"] == "active",
                    "retry_authority_changed"
                );
            }
            Some("terminalized" | "superseded") => {
                ensure!(
                    current.is_none()
                        && a["terminal_reason"].is_string()
                        && matches!(
                            w["status"].as_str(),
                            Some("completed" | "failed" | "cancelled")
                        ),
                    "retired_retry_still_live"
                );
            }
            _ => anyhow::bail!("invalid_retry_authority"),
        }
    }
    for w in items.iter().filter(|w| advance::native_row(w)) {
        if super::operator::data(w, "payload_json")?["reason"] == "operator_full_stage_retry" {
            ensure!(
                w["id"].as_str().is_some_and(|id| targeted.contains(id)),
                "retry_authority_missing"
            );
        }
    }
    for (journal, (_, _, outcome)) in leases {
        if outcome["advance_work_item_id"]
            .as_str()
            .and_then(|id| queue.get(id))
            .is_some_and(|w| advance::native_row(w))
        {
            ensure!(
                consumed.contains(journal.as_str()),
                "retry_receipt_disconnected"
            );
        }
    }
    Ok(())
}

pub(crate) fn reconcile(
    guards: &[Value],
    caller: &CallerContext,
    c: &RetryStageCmd,
) -> Result<Option<RestoredRetry>> {
    ensure!(
        caller.principal_class == PrincipalClass::Operator && !caller.principal_id.is_empty(),
        "operator_required"
    );
    let request = c
        .request_id
        .as_deref()
        .context("missing_retry_request_id")?;
    let key = uuid::Uuid::parse_str(request)?;
    ensure!(
        key.get_version_num() == 4
            && key.get_variant() == uuid::Variant::RFC4122
            && key.to_string() == request,
        "invalid_operator_request_id"
    );
    let intent = retry::intent(c)?;
    let mut result = None;
    for row in guards {
        let lease = &row["facts"];
        if lease["principal_id"] != caller.principal_id || lease["request_id"] != request {
            continue;
        }
        ensure!(
            row["relation"] != "control_command_request_aliases",
            "original_request_required"
        );
        if row["relation"] != "control_command_idempotency" || lease["lease_state"] == "abandoned" {
            continue;
        }
        ensure!(
            result.is_none()
                && lease["command"] == "stages.retry"
                && lease["intent_hash"] == intent,
            "REQUEST_INTENT_MISMATCH"
        );
        ensure!(
            lease["lease_state"] == "committed",
            "operator_outcome_not_committed"
        );
        let outcome = super::operator::data(lease, "outcome_json")?;
        ensure!(
            outcome["request_id"] == request
                && outcome["run_id"] == c.run_id.to_string()
                && outcome["stage_id"] == c.stage_id
                && outcome["command"] == "stages.retry",
            "REQUEST_INTENT_MISMATCH"
        );
        result = Some(RestoredRetry {
            journal_id: outcome["journal_id"]
                .as_str()
                .context("missing_retry_journal")?
                .into(),
            advance_work_item_id: outcome["advance_work_item_id"]
                .as_str()
                .context("missing_retry_wake")?
                .into(),
        });
    }
    Ok(result)
}
