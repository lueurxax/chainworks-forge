//! A live content repair can straddle a non-disruptive monitor tick. Its
//! journal is the immutable scheduler report, bound in the original writer
//! transaction to the exact event, store and execution frontier. Nothing here
//! applies to cold recovery or to execution/authorization changes.
use super::{Data, SCHEDULER_REPORTS};
use crate::{evidence_spool::sha256_hex, repos::scheduler::HostInterruptionEpoch};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use sqlx::{PgConnection, PgPool};

const RELATION: &str = "control_host_interruption_epochs";
pub(in crate::session_store) const OP: &str = "host_interruption.record_non_disruptive_epoch";

fn seal(row: &Value, event: &Value, frontier: i64) -> Result<Value> {
    let mut report = row.clone();
    report
        .as_object_mut()
        .context("missing_monitor_report")?
        .remove("monitor_witness");
    let mut input = json!(["network_observation_v1", frontier, event, report]);
    input.sort_all_objects();
    Ok(json!({"frontier": frontier, "id":event["id"],
        "sha256":sha256_hex(&serde_json::to_vec(&input)?)}))
}

/// Only a report and event written together can justify an extension. A
/// measurement without a scheduler refresh remains an ordinary execution fact.
pub(in crate::session_store) async fn stamp(
    pg: &mut PgConnection,
    store: &str,
    event: &Value,
    frontier: i64,
) -> Result<()> {
    let (revision,body):(i64,String)=sqlx::query_as(
        "SELECT h.revision,to_jsonb(h)::text FROM public.scheduler_reports h
         JOIN public.publication_guards g ON g.store_id=h.store_id AND g.identity=$2
           AND g.relation='control_host_interruption_epochs' AND g.xmin=h.xmin
         WHERE h.store_id=$1 AND h.revision=(SELECT max(revision) FROM public.scheduler_reports WHERE store_id=$1)
           AND h.operation=$3 AND h.receipt_id IS NULL AND h.service IS NULL AND h.monitor_witness IS NULL
           AND g.facts=$4::jsonb")
        .bind(store).bind(event["id"].as_str()).bind(OP).bind(event.to_string())
        .fetch_one(&mut *pg).await?;
    let witness = seal(&serde_json::from_str(&body)?, event, frontier)?;
    let saved = sqlx::query(
        "UPDATE public.scheduler_reports SET monitor_witness=$3::jsonb
                   WHERE store_id=$1 AND revision=$2 AND monitor_witness IS NULL",
    )
    .bind(store)
    .bind(revision)
    .bind(witness.to_string())
    .execute(pg)
    .await?;
    ensure!(saved.rows_affected() == 1, "missing_monitor_report");
    Ok(())
}

pub(super) fn validate(report: &Value, event: &Value) -> Result<i64> {
    let witness = &report["monitor_witness"];
    let frontier = witness["frontier"]
        .as_i64()
        .context("missing_monitor_frontier")?;
    ensure!(
        frontier > 0
            && report["operation"] == OP
            && report["receipt_id"].is_null()
            && report["service"].is_null()
            && event["kind"] == "network_migration"
            && witness == &seal(report, event, frontier)?,
        "invalid_monitor_witness"
    );
    Ok(frontier)
}

/// Reconstruct only a contiguous suffix. The existing destination comparison
/// still covers every row, including the full original prefix and the exact
/// appended bytes. Any other change to the live image is a hard failure.
pub(in crate::session_store) async fn extend(
    pg: &PgPool,
    store: &str,
    data: &mut Data,
    cut: i64,
) -> Result<()> {
    let reports = data
        .get(SCHEDULER_REPORTS)
        .context("scheduler_reports_missing")?;
    let base = i64::try_from(reports.len())?;
    let suffix:Vec<(String,String,i64)>=sqlx::query_as(
        "SELECT to_jsonb(h)::text,g.facts::text,f.applied_seq FROM public.scheduler_reports h
         JOIN public.publication_guards g ON g.store_id=h.store_id AND g.identity=h.monitor_witness->>'id'
              AND g.relation='control_host_interruption_epochs' AND g.xmin=h.xmin
         JOIN public.execution_frontiers f ON f.store_id=h.store_id
         WHERE h.store_id=$1 AND h.revision>$2 ORDER BY h.revision")
        .bind(store).bind(base).fetch_all(pg).await?;
    if suffix.is_empty() {
        return Ok(());
    }
    let mut next = base;
    let mut prior = cut;
    for (row, facts, high) in suffix {
        let report: Value = serde_json::from_str(&row)?;
        let event: Value = serde_json::from_str(&facts)?;
        let epoch: HostInterruptionEpoch = serde_json::from_value(event.clone())?;
        let frontier = validate(&report, &event)?;
        next = next.checked_add(1).context("monitor_sequence_overflow")?;
        ensure!(
            report["store_id"] == store
                && report["revision"] == next
                && (prior..=high).contains(&frontier)
                && report["snapshot"]["last_host_interruption_epoch_id"] == epoch.id
                && uuid::Uuid::parse_str(&epoch.id)?.get_version_num() == 4
                && epoch.ended_at == Some(epoch.started_at)
                && epoch.monotonic_gap_ms.is_none()
                && epoch.wall_clock_gap_ms.is_none()
                && epoch.details_json.as_deref() == Some(r#"{"source":"network_path_change"}"#)
                && epoch.created_at >= epoch.started_at,
            "unexpected_monitor_transition"
        );
        prior = frontier;
        let guards = data
            .get_mut("publication_guards")
            .context("missing_publication_guards")?;
        ensure!(
            !guards
                .iter()
                .any(|g| g["relation"] == RELATION && g["identity"] == epoch.id),
            "duplicate_monitor_event"
        );
        guards.push(json!({"relation":RELATION,"identity":epoch.id,"facts":event}));
        data.get_mut(SCHEDULER_REPORTS).unwrap().push(report);
    }
    data.get_mut(SCHEDULER_REPORTS)
        .unwrap()
        .sort_by_cached_key(Value::to_string);
    super::scheduler::validate_snapshot(store, data)
}
