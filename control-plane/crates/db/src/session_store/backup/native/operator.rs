//! Verify a committed resolution against the command journal, the two
//! decision records and the durable queue before admitting restored work.
use crate::evidence_spool::sha256_hex;
use anyhow::{ensure, Context, Result};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, HashSet};

#[derive(Deserialize)]
struct Outcome {
    approval_id: String,
    run_id: String,
    stage_id: String,
    decision: String,
    request_id: String,
    journal_id: String,
    advance_work_item_id: Option<String>,
}

pub(super) fn data(row: &Value, field: &str) -> Result<Value> {
    serde_json::from_str(row[field].as_str().context("missing_operator_document")?)
        .context("invalid_operator_document")
}

pub(in crate::session_store) fn approvals(items: &[Value], guards: &[Value]) -> Result<()> {
    let queue: HashMap<_, _> = items
        .iter()
        .filter_map(|row| Some((row["id"].as_str()?, row)))
        .collect();
    let mut index = HashMap::new();
    for row in guards {
        let Some(rel @ ("control_approvals" | "approvals" | "control_command_journal")) =
            row["relation"].as_str()
        else {
            continue;
        };
        let id = row["identity"]
            .as_str()
            .context("missing_operator_identity")?;
        ensure!(
            index.insert((rel, id), &row["facts"]).is_none(),
            "repeated_operator_identity"
        );
    }
    let mut decisions = HashSet::new();
    let mut work = HashSet::new();
    let mut requests = HashSet::new();
    let mut journals = HashSet::new();
    for row in guards.iter().filter(|row| {
        row["relation"] == "control_command_idempotency"
            && row["facts"]["command"] == "approvals.resolve"
            && row["facts"]["lease_state"] == "committed"
    }) {
        let lease = &row["facts"];
        let key = lease["request_id"]
            .as_str()
            .context("missing_operator_key")?;
        let principal = lease["principal_id"]
            .as_str()
            .context("missing_operator_principal")?;
        let generation = lease["lease_generation"]
            .as_i64()
            .context("missing_operator_generation")?;
        let outcome: Outcome = serde_json::from_value(data(lease, "outcome_json")?)?;
        let Outcome {
            approval_id,
            run_id,
            stage_id,
            decision,
            request_id,
            journal_id,
            advance_work_item_id,
        } = outcome;
        let (expected, command) = match decision.as_str() {
            "approve" => ("granted", "approved"),
            "reject" => ("rejected", "rejected"),
            _ => anyhow::bail!("invalid_approval_outcome"),
        };
        let intent = BTreeMap::from([
            ("approval_id", approval_id.as_str()),
            ("command", "approvals.resolve"),
            ("decision", decision.as_str()),
        ]);
        ensure!(
            !principal.is_empty()
                && !key.is_empty()
                && generation > 0
                && request_id == key
                && row["identity"] == json!([principal, key, generation]).to_string()
                && lease["intent_hash"] == sha256_hex(&serde_json::to_vec(&intent)?)
                && requests.insert((principal, key))
                && decisions.insert(approval_id.clone())
                && journals.insert(journal_id.clone()),
            "invalid_approval_lease"
        );
        let j = index
            .get(&("control_command_journal", journal_id.as_str()))
            .context("missing_approval_journal")?;
        let body = data(j, "payload_json")?;
        let payload = &body["ResolveApproval"];
        ensure!(
            j["id"] == journal_id
                && j["run_id"] == run_id
                && j["caller_principal_id"] == principal
                && j["caller_principal_class"] == "operator"
                && j["command_type"] == "ResolveApproval"
                && j["result_status"] == "completed"
                && payload["run_id"] == run_id
                && payload["stage_id"] == stage_id
                && payload["approval_id"] == approval_id
                && payload["request_id"] == key
                && payload["decision"] == command,
            "approval_journal_mismatch"
        );
        let approval = index
            .get(&("control_approvals", approval_id.as_str()))
            .context("missing_approval_record")?;
        let compact = index
            .get(&("approvals", approval_id.as_str()))
            .context("missing_approval_guard")?;
        ensure!(
            approval["id"] == approval_id
                && approval["run_id"] == run_id
                && approval["stage_id"] == stage_id
                && approval["decision"] == expected
                && approval["decided_at"].is_string()
                && ["id", "run_id", "stage_id", "decision", "decided_at"]
                    .iter()
                    .all(|field| approval[*field] == compact[*field]),
            "approval_record_mismatch"
        );
        if let Some(id) = advance_work_item_id {
            let item = queue
                .get(id.as_str())
                .context("missing_approval_continuation")?;
            ensure!(
                work.insert(id)
                    && item["run_id"] == run_id
                    && item["kind"] == "advance_run"
                    && item["stage_id"].is_null()
                    && data(item, "payload_json")? == json!({"run_id":run_id}),
                "approval_continuation_mismatch"
            );
        } else {
            ensure!(decision == "reject", "missing_approval_continuation");
        }
    }
    for ((rel, id), row) in index {
        if rel == "control_command_journal"
            && row["command_type"] == "ResolveApproval"
            && row["result_status"] == "completed"
            && data(row, "payload_json")?["ResolveApproval"]["request_id"].is_string()
        {
            ensure!(journals.contains(id), "missing_approval_lease");
        }
    }
    Ok(())
}

/// A cold owner has no in-memory command map. Look up only the original
/// request, after verifying the whole durable receipt graph in one snapshot.
/// Absence does not grant permission to resubmit an external action.
pub(super) fn validate_operator_request<'a>(
    caller: &domain::commands::CallerContext,
    request_id: Option<&'a str>,
    missing_err: &str,
    forbidden_err: &str,
) -> Result<&'a str> {
    ensure!(
        caller.principal_class == domain::commands::PrincipalClass::Operator
            && !caller.principal_id.is_empty(),
        "{forbidden_err}"
    );
    crate::session_store::authority::native::operator::validate_request_id(
        request_id,
        missing_err,
        "invalid_operator_request_id",
    )
}

pub(super) fn find_committed_outcome(
    guards: &[Value],
    caller: &domain::commands::CallerContext,
    request: &str,
    command: &str,
    expected_intent: Option<&str>,
) -> Result<Option<Value>> {
    let mut found = None;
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
        let intent_ok = expected_intent.map_or(true, |intent| lease["intent_hash"] == intent);
        ensure!(
            found.is_none() && lease["command"] == command && intent_ok,
            "REQUEST_INTENT_MISMATCH"
        );
        ensure!(
            lease["lease_state"] == "committed",
            "operator_outcome_not_committed"
        );
        found = Some(data(lease, "outcome_json")?);
    }
    Ok(found)
}

pub(crate) fn reconcile(
    guards: &[Value],
    caller: &domain::commands::CallerContext,
    c: &domain::commands::ResolveApprovalCmd,
) -> Result<Option<crate::repos::command_journal::RestoredApproval>> {
    use domain::commands::ApprovalResolutionDecision;
    let request = validate_operator_request(
        caller,
        c.request_id.as_deref(),
        "missing_operator_request_id",
        "forbidden: ResolveApproval requires operator principal",
    )?;
    let Some(outcome) =
        find_committed_outcome(guards, caller, request, "approvals.resolve", None)?
    else {
        return Ok(None);
    };
    let o: Outcome = serde_json::from_value(outcome)?;
    let expected = match c.decision {
        ApprovalResolutionDecision::Approved => "approve",
        ApprovalResolutionDecision::Rejected => "reject",
    };
    ensure!(
        o.request_id == request
            && o.approval_id == c.approval_id.to_string()
            && o.decision == expected
            && o.run_id == c.run_id.to_string()
            && o.stage_id == c.stage_id,
        "REQUEST_INTENT_MISMATCH"
    );
    Ok(Some(crate::repos::command_journal::RestoredApproval {
        journal_id: o.journal_id,
        advance_work_item_id: o.advance_work_item_id,
    }))
}
