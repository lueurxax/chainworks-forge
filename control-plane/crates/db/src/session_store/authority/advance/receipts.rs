//! A native coordinator has no projected completion reference. Prove the
//! bijection against the queue before comparing the remaining history.
use crate::session_store::completion::Receipt;
use anyhow::{ensure, Context, Result};
use serde_json::Value;
use std::collections::{HashMap, HashSet};

// The other scope fields are independently matched against the queue row.
// Length-delimited JSON keeps arbitrary caller item IDs unambiguous.
pub(crate) fn key(item: &str, attempt: i64, at: &str) -> Result<String> {
    let encoded = serde_json::to_vec(&("advance_run", item, attempt, at))?;
    Ok(crate::evidence_spool::sha256_hex(&encoded)[..32].to_owned())
}

pub(in crate::session_store) fn verify(
    queue: &[Value],
    receipts: &[Receipt],
) -> Result<HashSet<String>> {
    let mut native = HashSet::new();
    let mut expected = HashMap::new();
    for row in queue.iter().filter(|row| super::native_row(row)) {
        let id = row["id"].as_str().context("missing_advance_id")?;
        ensure!(
            !id.is_empty() && native.insert(id.to_owned()),
            "duplicate_advance"
        );
        let attempt = row["attempt_count"]
            .as_i64()
            .context("missing_advance_attempt")?;
        ensure!(attempt >= 0, "invalid_advance_attempt");
        match row["status"].as_str() {
            Some("completed") => {
                ensure!(row["completed_at"].is_null(), "duplicate_advance_timestamp");
                expected.insert(id, (attempt, row));
            }
            Some("running") => ensure!(attempt > 0, "unclaimed_advance"),
            Some("pending" | "cancelled" | "failed") => (),
            _ => anyhow::bail!("invalid_advance_status"),
        }
    }
    let mut ids = HashSet::new();
    for receipt in receipts {
        if !native.contains(&receipt.work_item_id) {
            continue;
        }
        let (attempt, row) = expected
            .remove(receipt.work_item_id.as_str())
            .context("unexpected_advance_receipt")?;
        ensure!(
            receipt.kind == "advance_run"
                && receipt.attempt_count == attempt
                && row["run_id"] == serde_json::to_value(&receipt.run_id)?
                && row["stage_id"] == serde_json::to_value(&receipt.stage_id)?
                && receipt.agent_execution_id.is_none()
                && receipt
                    .completed_at
                    .as_deref()
                    .is_some_and(|s| chrono::DateTime::parse_from_rfc3339(s).is_ok())
                && receipt.receipt_id
                    == key(
                        &receipt.work_item_id,
                        attempt,
                        receipt.completed_at.as_deref().unwrap_or_default()
                    )?
                && ids.insert(&receipt.receipt_id),
            "invalid_advance_receipt"
        );
    }
    ensure!(expected.is_empty(), "missing_advance_receipt");
    Ok(native)
}
