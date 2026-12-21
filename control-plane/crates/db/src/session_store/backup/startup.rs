//! Reconcile startup readbacks only after a proved controller rotation.
//! Never replace control, access or work history with the live namespace.
use super::Snapshot;
use crate::session_store::authority::native::transition::readback;
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use sqlx::PgConnection;
use std::{collections::HashMap, ops::RangeInclusive};

const HEALTH: &str = "control_runtime_health_summary";
const INVALIDATION: &str = "record_projection_invalidation_log";

fn observation(row: &Value, interval: &RangeInclusive<i64>) -> Result<()> {
    let facts = &row["facts"];
    let id = row["identity"]
        .as_str()
        .context("missing_restart_identity")?;
    ensure!(
        facts["id"] == id && uuid::Uuid::parse_str(id)?.get_version_num() == 4,
        "invalid_restart_identity"
    );
    let at = match row["relation"].as_str() {
        Some("record_maintenance_operations") => {
            let at = facts["created_at_ms"]
                .as_i64()
                .context("missing_reaper_time")?;
            ensure!(
                *facts
                    == json!({
                        "id":id, "operation_kind":"restart_reaper", "status":"completed",
                        "idempotency_key":format!("reaper-run-{at}"), "slot_generation":1,
                        "metadata_json":null, "started_at_ms":null, "completed_at_ms":null,
                        "error":null, "created_at_ms":at, "updated_at_ms":at
                    }),
                "invalid_restart_reaper"
            );
            at
        }
        Some("record_startup_recovery_readbacks") => chrono::DateTime::parse_from_rfc3339(
            facts["updated_at"]
                .as_str()
                .context("missing_startup_time")?,
        )?
        .timestamp_millis(),
        Some("record_toolchain_cache_housekeeping_readbacks") => {
            chrono::DateTime::parse_from_rfc3339(
                facts["created_at"]
                    .as_str()
                    .context("missing_housekeeping_time")?,
            )?
            .timestamp_millis()
        }
        _ => anyhow::bail!("unexpected_startup_record"),
    };
    ensure!(interval.contains(&at), "restart_observation_out_of_range");
    Ok(())
}

fn consumed(old: &Value, new: &Value, interval: &RangeInclusive<i64>) -> Result<()> {
    let at = new["consumed_at_ms"]
        .as_i64()
        .context("missing_consumption_time")?;
    ensure!(
        old["projection_name"] == "runtime_health_summary"
            && old["source_name"] == "runtime"
            && old["is_consumed"] == 0
            && old["consumed_at_ms"].is_null()
            && old["created_at_ms"]
                .as_i64()
                .is_some_and(|created| created <= at)
            && interval.contains(&at),
        "unexpected_runtime_invalidation"
    );
    let mut expected = old.clone();
    expected["is_consumed"] = json!(1);
    expected["consumed_at_ms"] = json!(at);
    ensure!(expected == *new, "changed_runtime_invalidation");
    Ok(())
}

pub(super) async fn reconcile(
    conn: &mut PgConnection,
    sealed: &mut Snapshot,
    live: &Snapshot,
    interval: RangeInclusive<i64>,
) -> Result<()> {
    ensure!(
        sealed.tables["execution_source_epochs"] == live.tables["execution_source_epochs"],
        "source_epoch_mismatch"
    );
    let rows = sealed
        .tables
        .get_mut("publication_guards")
        .context("missing_publication_guards")?;
    let positions: HashMap<_, _> = rows
        .iter()
        .enumerate()
        .map(|(i, r)| ((r["relation"].clone(), r["identity"].clone()), i))
        .collect();
    let mut consumed_health = false;
    let mut new_health = None;
    for row in &live.tables["publication_guards"] {
        let relation = row["relation"].as_str().context("missing_guard_relation")?;
        let key = (row["relation"].clone(), row["identity"].clone());
        let Some(&index) = positions.get(&key) else {
            if matches!(
                relation,
                "record_maintenance_operations"
                    | "record_startup_recovery_readbacks"
                    | "record_toolchain_cache_housekeeping_readbacks"
            ) {
                observation(row, &interval)?;
                rows.push(row.clone());
            }
            continue;
        };
        let old = &rows[index]["facts"];
        let new = &row["facts"];
        if old == new {
            continue;
        }
        match relation {
            INVALIDATION => {
                consumed(old, new, &interval)?;
                consumed_health = true;
                rows[index] = row.clone();
            }
            HEALTH => {
                let at = new["updated_at_ms"]
                    .as_i64()
                    .context("missing_runtime_health_time")?;
                ensure!(
                    row["identity"] == "1"
                        && interval.contains(&at)
                        && old["updated_at_ms"]
                            .as_i64()
                            .is_some_and(|prior| prior <= at),
                    "invalid_runtime_health_time"
                );
                new_health = Some(row);
            }
            _ => {}
        }
    }
    if new_health.is_some() || consumed_health {
        let index = *positions
            .get(&(json!(HEALTH), json!("1")))
            .context("missing_health_projection")?;
        let actual = new_health.unwrap_or(&rows[index]);
        let mut expected = readback::health_sample(conn, &sealed.binding.store_id).await?;
        expected["updated_at_ms"] = actual["facts"]["updated_at_ms"].clone();
        ensure!(
            expected == actual["facts"],
            "invalid_runtime_health_projection"
        );
        rows[index]["facts"] = expected;
    }
    rows.sort_by_cached_key(|r| r.to_string());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_completed_reaper_can_be_added_at_restart() -> Result<()> {
        let id = uuid::Uuid::new_v4().to_string();
        let row = json!({"identity":id, "relation":"record_maintenance_operations",
            "facts":{"id":id, "operation_kind":"restart_reaper", "status":"completed",
                "idempotency_key":"reaper-run-102", "slot_generation":1,
                "metadata_json":null, "started_at_ms":null, "completed_at_ms":null,
                "error":null, "created_at_ms":102, "updated_at_ms":102}});
        observation(&row, &(100..=105))?;
        assert!(observation(&row, &(103..=105)).is_err());
        assert!(observation(&row, &(99..=101)).is_err());
        for (key, value) in [
            ("operation_kind", json!("repair_slot")),
            ("slot_generation", json!(2)),
            ("status", json!("running")),
            ("metadata_json", json!("{}")),
            ("id", json!(uuid::Uuid::new_v4().to_string())),
        ] {
            let mut changed = row.clone();
            changed["facts"][key] = value;
            assert!(observation(&changed, &(100..=105)).is_err());
        }
        Ok(())
    }

    #[test]
    fn consuming_a_health_invalidation_preserves_its_source() -> Result<()> {
        let old = json!({"projection_name":"runtime_health_summary","source_name":"runtime",
            "primary_key":"original","created_at_ms":80,"is_consumed":0,"consumed_at_ms":null});
        let mut new = old.clone();
        new["is_consumed"] = json!(1);
        new["consumed_at_ms"] = json!(101);
        consumed(&old, &new, &(100..=102))?;
        assert!(consumed(&old, &new, &(102..=103)).is_err());
        assert!(consumed(&new, &old, &(100..=102)).is_err());
        new["primary_key"] = json!("replacement");
        assert!(consumed(&old, &new, &(100..=102)).is_err());
        Ok(())
    }
}
