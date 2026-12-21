//! Validate the immutable report history independently of live scheduling.
//! Temporary restores check completion links against the sealed component,
//! since the completion catalog is populated after the execution tables.
use super::{Data, PgConnection, Value, SCHEDULER_REPORTS};
use crate::{
    repos::scheduler::{
        next_sustained_backpressure_state, p95_ms, SchedulerHealthSnapshot, SchedulerQueueSummary,
        SchedulerServiceState, DB_WRITER_OBSERVATION_LIMIT, STALE_AFTER_MS,
    },
    session_store::completion::Receipt,
};
use anyhow::{ensure, Context, Result};
use domain::provider::ProviderFamily;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Report<'a> {
    store_id: &'a str,
    revision: i64,
    receipt_id: Option<&'a str>,
    snapshot: SchedulerHealthSnapshot,
    summaries: Vec<SchedulerQueueSummary>,
    wait_ms: i64,
    operation: &'a str,
    service: Option<SchedulerServiceState>,
    #[serde(default, skip_serializing_if="Option::is_none")]
    monitor_witness: Option<Value>,
}

pub(super) async fn validate_live(pg: &mut PgConnection, store: &str, data: &Data) -> Result<()> {
    let receipts: Vec<Receipt> = sqlx::query_as(
        "SELECT c.work_item_id,c.attempt_count,c.kind,c.run_id,c.stage_id,
                c.agent_execution_id,c.completed_at,c.receipt_id
         FROM public.scheduler_reports h
         JOIN public.work_item_completions c USING(store_id,receipt_id)
         WHERE h.store_id=$1 AND h.receipt_id IS NOT NULL",
    )
    .bind(store)
    .fetch_all(pg)
    .await
    .context("read scheduler completion history")?;
    validate(store, data, &receipts)
}

pub(super) fn validate_snapshot(store: &str, data: &Data) -> Result<()> {
    let receipts = data
        .get("work_item_completions")
        .context("scheduler_completion_catalog_missing")?
        .iter()
        .map(|row| {
            ensure!(
                row.get("store_id").is_none(),
                "scheduler_completion_store_mismatch"
            );
            Ok(Receipt::deserialize(row)?)
        })
        .collect::<Result<Vec<_>>>()?;
    validate(store, data, &receipts)
}

fn validate(store: &str, data: &Data, receipts: &[Receipt]) -> Result<()> {
    let mut rows: Vec<_> = data
        .get(SCHEDULER_REPORTS)
        .context("scheduler_reports_missing")?
        .iter()
        .collect();
    if rows.is_empty() {
        return Ok(());
    }
    // Export order is canonical JSON order, not numeric revision order.
    rows.sort_unstable_by_key(|row| row["revision"].as_i64());
    for (index, row) in rows.iter().enumerate() {
        ensure!(
            row["revision"].as_i64() == Some(i64::try_from(index)? + 1),
            "scheduler_revision_gap"
        );
    }
    let mut work = HashMap::new();
    for row in data.get("work_items").context("scheduler_queue_missing")? {
        let id = row["id"].as_str().context("scheduler_work_identity")?;
        ensure!(
            row.get("store_id").is_none() && work.insert(id, row).is_none(),
            "scheduler_work_identity"
        );
    }
    let mut settlements = HashMap::new();
    for row in data
        .get("publication_settlements")
        .context("scheduler_settlements_missing")?
    {
        let run = row["run_id"]
            .as_str()
            .context("scheduler_settlement_identity")?;
        let agent = row["agent_execution_id"]
            .as_str()
            .context("scheduler_settlement_identity")?;
        ensure!(
            row.get("store_id").is_none() && settlements.insert((run, agent), row).is_none(),
            "scheduler_settlement_identity"
        );
    }
    let mut linked = HashMap::new();
    for receipt in receipts {
        ensure!(
            linked
                .insert(receipt.receipt_id.as_str(), receipt)
                .is_none(),
            "scheduler_duplicate_receipt"
        );
    }
    let epochs: HashMap<_,_> = data.get("publication_guards").context("missing_publication_guards")?
        .iter().filter(|g|g["relation"]=="control_host_interruption_epochs")
        .filter_map(|g| Some((g["identity"].as_str()?, &g["facts"]))).collect();
    let mut observed = HashSet::new();
    let mut ids = HashSet::new();
    let mut previous = None;
    let mut waits = Vec::new();
    for row in rows {
        let report = Report::deserialize(row).context("scheduler_report_shape")?;
        ensure!(
            serde_json::to_value(&report)? == *row,
            "scheduler_report_shape"
        );
        ensure!(report.store_id == store, "scheduler_restore_store_mismatch");
        if let Some(proof)=&report.monitor_witness {
            let id=proof["id"].as_str().context("missing_monitor_identity")?;
            ensure!(observed.insert(id.to_owned()),"duplicate_monitor_event");
            let facts=epochs.get(id).context("missing_monitor_epoch")?;
            super::observations::validate(row, facts)?;
        }
        ensure!(
            report.wait_ms >= 0 && !report.operation.trim().is_empty(),
            "scheduler_report_operation"
        );
        ensure!(
            report.service.is_some() == (report.operation == "scheduler.commit_invoke_start"),
            "scheduler_service_operation"
        );
        if let Some(service) = &report.service {
            let item = service
                .last_claimed_work_item_id
                .as_deref()
                .filter(|id| !id.is_empty())
                .and_then(|id| work.get(id))
                .context("scheduler_service_work_missing")?;
            ensure!(
                service.scope == "run"
                    && !service.scope_id.is_empty()
                    && service.last_served_at.is_some()
                    && item["kind"] == "invoke_agent"
                    && item["run_id"] == service.scope_id,
                "scheduler_service_scope"
            );
        }
        if let Some(id) = report.receipt_id {
            ensure!(
                report.operation == "work_items.complete" && !id.is_empty(),
                "scheduler_receipt_operation"
            );
            let receipt = linked.remove(id).context("scheduler_receipt_missing")?;
            validate_receipt(receipt, &work, &settlements)?;
        }
        let snapshot = &report.snapshot;
        ensure!(
            uuid::Uuid::parse_str(&snapshot.id).is_ok_and(|id| id.to_string() == snapshot.id)
                && ids.insert(snapshot.id.clone()),
            "scheduler_snapshot_identity"
        );
        waits.push(report.wait_ms);
        let start = waits
            .len()
            .saturating_sub(DB_WRITER_OBSERVATION_LIMIT as usize);
        let p95 = p95_ms(waits[start..].to_vec());
        let next = next_sustained_backpressure_state(
            previous.as_ref(),
            snapshot.queued_count,
            snapshot.oldest_queued_age_ms,
        );
        ensure!(
            snapshot.db_writer_wait_p95_ms == p95
                && snapshot.sustained_backpressure_state == next.state
                && snapshot.fire_consecutive_snapshots == next.fire_consecutive_snapshots
                && snapshot.clear_consecutive_snapshots == next.clear_consecutive_snapshots,
            "scheduler_history_mismatch"
        );
        validate_snapshot_counts(snapshot, &report.summaries)?;
        previous = Some(report.snapshot);
    }
    Ok(())
}

fn validate_receipt(
    receipt: &Receipt,
    work: &HashMap<&str, &Value>,
    settlements: &HashMap<(&str, &str), &Value>,
) -> Result<()> {
    let run = receipt.run_id.as_deref().context("scheduler_receipt_run")?;
    let agent = receipt
        .agent_execution_id
        .as_deref()
        .context("scheduler_receipt_agent")?;
    let item = work
        .get(receipt.work_item_id.as_str())
        .context("scheduler_receipt_work")?;
    let settlement = settlements
        .get(&(run, agent))
        .context("scheduler_receipt_not_native")?;
    let payload: Value = serde_json::from_str(
        item["payload_json"]
            .as_str()
            .context("scheduler_work_payload")?,
    )?;
    ensure!(
        receipt.kind == "invoke_agent"
            && receipt.attempt_count > 0
            && item["kind"] == receipt.kind
            && item["status"] == "completed"
            && item["run_id"] == run
            && item["stage_id"] == serde_json::to_value(&receipt.stage_id)?
            && item["attempt_count"] == receipt.attempt_count
            && receipt
                .completed_at
                .as_deref()
                .is_some_and(|at| chrono::DateTime::parse_from_rfc3339(at).is_ok())
            && payload["p058_claimed"]["agent_execution_id"] == agent
            && payload["workflow_output_execution"] == agent
            && settlement["terminal"]["claim"]["source_work_item_id"] == receipt.work_item_id
            && settlement["terminal"]["claim"]["agent_execution_id"] == agent
            && settlement["terminal"]["claim"]["run_id"] == run,
        "scheduler_receipt_mismatch"
    );
    Ok(())
}

fn validate_snapshot_counts(
    snapshot: &SchedulerHealthSnapshot,
    summaries: &[SchedulerQueueSummary],
) -> Result<()> {
    ensure!(
        snapshot.global_queue_depth == snapshot.queued_count
            && snapshot.queued_count >= 0
            && snapshot.active_agent_executions >= 0
            && snapshot.oldest_queued_age_ms >= 0
            && snapshot.stale_after_ms == STALE_AFTER_MS
            && snapshot.last_host_interruption_epoch_id.as_deref() != Some(""),
        "scheduler_snapshot_counts"
    );
    if let Some(raw) = &snapshot.command_latency_p95_ms_json {
        let latency: BTreeMap<String, i64> =
            serde_json::from_str(raw).context("scheduler_command_latency")?;
        ensure!(
            !latency.is_empty()
                && serde_json::to_string(&latency)? == *raw
                && latency.iter().all(|(label, ms)| *ms >= 0
                    && matches!(
                        label.as_str(),
                        "approve_stage" | "retry_stage" | "cancel_run"
                    )),
            "scheduler_command_latency"
        );
    }
    let mut previous = None;
    let mut global = 0_i64;
    let mut oldest = 0_i64;
    let mut groups = HashMap::new();
    let mut scoped = HashMap::new();
    for row in summaries {
        let group = (row.provider_family.as_deref(), row.top_reason.as_str());
        let key = (
            &row.scope,
            &row.scope_id,
            &row.run_id,
            &row.stage_execution_id,
            group,
        );
        ensure!(
            previous.is_none_or(|prior| prior < key),
            "scheduler_summary_order"
        );
        previous = Some(key);
        ensure!(
            row.updated_at == snapshot.updated_at
                && row.stale_after_ms == snapshot.stale_after_ms
                && row.global_queue_depth == snapshot.global_queue_depth
                && row.queued_count > 0
                && row.queued_count <= snapshot.queued_count
                && (0..=snapshot.oldest_queued_age_ms).contains(&row.oldest_queued_age_ms)
                && row.run_id.as_deref() != Some("")
                && row.provider_family.as_deref().is_none_or(|name| {
                    ProviderFamily::canonicalize_known_alias(name).as_deref() == Some(name)
                })
                && matches!(
                    row.top_reason.as_str(),
                    "queued"
                        | "global_capacity"
                        | "run_capacity"
                        | "provider_capacity"
                        | "provider_quota_wait"
                        | "xcode_mcp_capacity"
                        | "startup_recovery_backpressure"
                ),
            "scheduler_summary_shape"
        );
        match row.scope.as_str() {
            "global" => {
                ensure!(
                    row.scope_id.is_empty()
                        && row.run_id.is_none()
                        && row.stage_execution_id.is_none(),
                    "scheduler_summary_scope"
                );
                global = global
                    .checked_add(row.queued_count)
                    .context("scheduler_summary_overflow")?;
                oldest = oldest.max(row.oldest_queued_age_ms);
                groups.insert(
                    group,
                    (row.queued_count, row.queued_count, row.oldest_queued_age_ms),
                );
            }
            "run" => {
                ensure!(
                    row.run_id.as_ref() == Some(&row.scope_id) && row.stage_execution_id.is_none(),
                    "scheduler_summary_scope"
                );
                let (remaining, _, age) =
                    groups.get_mut(&group).context("scheduler_summary_parent")?;
                ensure!(
                    row.queued_count <= *remaining && row.oldest_queued_age_ms <= *age,
                    "scheduler_summary_parent"
                );
                *remaining -= row.queued_count;
                scoped.insert(
                    (group, &row.scope_id),
                    (row.queued_count, row.oldest_queued_age_ms),
                );
            }
            "stage" => {
                ensure!(
                    !row.scope_id.is_empty()
                        && row.stage_execution_id.as_ref() == Some(&row.scope_id),
                    "scheduler_summary_scope"
                );
                let (_, remaining, age) =
                    groups.get_mut(&group).context("scheduler_summary_parent")?;
                ensure!(
                    row.queued_count <= *remaining && row.oldest_queued_age_ms <= *age,
                    "scheduler_summary_parent"
                );
                *remaining -= row.queued_count;
                if let Some(run) = &row.run_id {
                    let (remaining, age) = scoped
                        .get_mut(&(group, run))
                        .context("scheduler_summary_parent")?;
                    ensure!(
                        row.queued_count <= *remaining && row.oldest_queued_age_ms <= *age,
                        "scheduler_summary_parent"
                    );
                    *remaining -= row.queued_count;
                }
            }
            _ => anyhow::bail!("scheduler_summary_scope"),
        }
    }
    ensure!(
        global == snapshot.queued_count && oldest == snapshot.oldest_queued_age_ms,
        "scheduler_summary_totals"
    );
    Ok(())
}
