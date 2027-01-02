//! Verify the native P091 predecessor, target and retry wake as a unit.
//!
//! Two callers retry a whole stage: an operator, with a command receipt, and
//! the daemon itself after a provider quota reset, with a journal entry only.
use crate::repos::command_journal::RestoredRetry;
use crate::session_store::authority::{advance, native::manual_retry as retry};
use anyhow::{ensure, Context, Result};
use domain::commands::{CallerContext, RetryStageCmd};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};

const OPERATOR_RETRY: &str = "operator_full_stage_retry";
const QUOTA_RETRY: &str = "quota_ledger_reset_elapsed_auto_retry";
const QUOTA_CALLER: &str = "system:auto_resume_elapsed_quota";

/// A committed operator lease: its identity, its row and its outcome.
type Lease<'a> = (&'a str, &'a Value, Value);

/// Check the operator's receipt and return the run and the stage it names.
fn operator_receipt(
    journal: &str,
    entry: &Value,
    target: &str,
    (lease_id, lease, outcome): &Lease<'_>,
) -> Result<(String, String)> {
    let request = lease["request_id"]
        .as_str()
        .context("missing_retry_request")?;
    let principal = lease["principal_id"]
        .as_str()
        .context("missing_retry_principal")?;
    let generation = lease["lease_generation"]
        .as_i64()
        .context("missing_retry_generation")?;
    let recorded = super::operator::data(entry, "payload_json")?["RetryStage"].clone();
    let c: RetryStageCmd = serde_json::from_value(recorded.clone())?;
    let run = c.run_id.to_string();
    // The journal hides the instruction and the hash of a discovery override
    // used another text form, so compare the records that they created.
    let instructed = !recorded["operator_instruction"].is_null();
    let overridden = !recorded["legacy_discovery_override_policy"].is_null();
    let has_id = |field: &str| outcome[field].as_str().is_some_and(|s| !s.is_empty());
    let same_intent = has_id("retry_instruction_binding_id") == instructed
        && has_id("legacy_discovery_override_id") == overridden
        && (instructed || overridden || lease["intent_hash"] == retry::stage_intent(&c)?);
    ensure!(
        !principal.is_empty()
            && c.agent_execution_id.is_none()
            && c.request_id.as_deref() == Some(request)
            && generation >= 1
            && *lease_id == json!([principal, request, generation]).to_string()
            && same_intent
            && entry["command_type"] == "RetryStage"
            && entry["result_status"] == "completed"
            && entry["caller_principal_class"] == "operator"
            && entry["id"] == journal
            && entry["run_id"] == run
            && entry["caller_principal_id"] == principal
            && outcome["request_id"] == request
            && outcome["run_id"] == run
            && outcome["stage_id"] == c.stage_id
            && outcome["command"] == "stages.retry"
            && outcome["advance_work_item_id"] == target,
        "retry_receipt_mismatch"
    );
    Ok((run, c.stage_id))
}

/// Check the journal entry of an automatic retry after a quota reset.
fn quota_receipt(journal: &str, entry: &Value) -> Result<(String, String)> {
    let recorded = super::operator::data(entry, "payload_json")?;
    let text = |field: &str| recorded[field].as_str().filter(|text| !text.is_empty());
    let run = text("run_id").context("missing_retry_run")?;
    let stage = text("stage_id").context("missing_retry_stage")?;
    let ledger = text("source_quota_ledger_id").context("missing_retry_quota")?;
    ensure!(
        recorded["retry_reason"] == QUOTA_RETRY
            && journal == format!("quota-auto-retry:{ledger}")
            && entry["command_type"] == "RetryStage"
            && entry["result_status"] == "completed"
            && entry["caller_principal_class"] == "System"
            && entry["caller_class"] == "system"
            && entry["caller_principal_id"] == QUOTA_CALLER
            && entry["id"] == journal
            && entry["run_id"] == run,
        "retry_receipt_mismatch"
    );
    Ok((run.to_owned(), stage.to_owned()))
}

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
        let body = super::operator::data(w, "payload_json")?;
        let reason = body["reason"].as_str().context("missing_retry_reason")?;
        let (run, stage) = match reason {
            OPERATOR_RETRY => operator_receipt(
                journal,
                j,
                target,
                leases.get(journal).context("missing_retry_lease")?,
            )?,
            QUOTA_RETRY => quota_receipt(journal, j)?,
            _ => anyhow::bail!("retry_wake_mismatch"),
        };
        ensure!(consumed.insert(journal), "retry_receipt_mismatch");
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
                && a["stage_id"] == stage
                && w["run_id"] == run
                && w["stage_id"] == stage
                && body
                    == json!({"schema_version":"advance_run_payload.v1","run_id":run,"stage_id":stage,
               "target_stage_execution_id":target,"retry_authority_id":id,"source_stage_execution_id":source,
               "source_work_item_id":target,"enqueue_reason":"retry_stage","reason":reason}),
            "retry_wake_mismatch"
        );
        let attempt = |id: &str| -> Result<&Value> {
            let row = index
                .get(&("control_stage_executions", id))
                .context("missing_retry_attempt")?;
            let small = index
                .get(&("stage_executions", id))
                .context("missing_retry_guard")?;
            ensure!(
                row["id"] == id
                    && row["run_id"] == run
                    && row["stage_id"] == stage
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
            Ok(row)
        };
        let (before, after) = (attempt(source)?, attempt(target)?);
        let number = |row: &Value| row["attempt_number"].as_i64().filter(|n| *n >= 1);
        ensure!(
            before["status"] == "skipped"
                && before["settlement_kind"] == "skipped"
                && before["stage_type"] == after["stage_type"]
                && before["iteration"] == after["iteration"]
                && number(before).is_some_and(|n| number(after) > Some(n)),
            "retry_attempt_changed"
        );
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
        let body = super::operator::data(w, "payload_json")?;
        if body["reason"] == OPERATOR_RETRY || body["reason"] == QUOTA_RETRY {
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
    let request = super::operator::validate_operator_request(
        caller,
        c.request_id.as_deref(),
        "missing_retry_request_id",
        "operator_required",
    )?;
    let intent = retry::intent(c)?;
    let Some(outcome) =
        super::operator::find_committed_outcome(guards, caller, request, "stages.retry", Some(&intent))?
    else {
        return Ok(None);
    };
    ensure!(
        outcome["request_id"] == request
            && outcome["run_id"] == c.run_id.to_string()
            && outcome["stage_id"] == c.stage_id
            && outcome["command"] == "stages.retry",
        "REQUEST_INTENT_MISMATCH"
    );
    Ok(Some(RestoredRetry {
        journal_id: outcome["journal_id"]
            .as_str()
            .context("missing_retry_journal")?
            .into(),
        advance_work_item_id: outcome["advance_work_item_id"]
            .as_str()
            .context("missing_retry_wake")?
            .into(),
    }))
}

#[cfg(test)]
mod tests;
