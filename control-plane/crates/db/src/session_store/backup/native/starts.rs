//! New StartRun entries bind the assigned run and the first AdvanceRun.
//! Imported journals without a run reference cannot establish this binding.
use crate::session_store::authority::advance;
use anyhow::{ensure, Context, Result};
use domain::commands::Command;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};

pub(super) fn verify(items: &[Value], guards: &[Value]) -> Result<()> {
    let mut dispatched = HashMap::new();
    for item in items {
        if let Some(key) = item["id"]
            .as_str()
            .and_then(|id| id.strip_prefix("advance-after-start:"))
        {
            ensure!(
                advance::native_row(item) && dispatched.insert(key, item).is_none(),
                "invalid_first_advance"
            );
        }
    }
    let mut history = HashMap::new();
    for g in guards {
        let rel = g["relation"].as_str().context("missing_start_relation")?;
        if matches!(
            rel,
            "ideas" | "control_runs" | "control_run_snapshots" | "review_storage_routes"
        ) {
            let key = g["identity"].as_str().context("missing_start_key")?;
            ensure!(
                history.insert((rel, key), &g["facts"]).is_none(),
                "duplicate_start_key"
            );
        }
    }
    let mut started = HashSet::new();
    for g in guards {
        let cmd = &g["facts"];
        if g["relation"] != "control_command_journal"
            || cmd["command_type"] != "StartRun"
            || cmd["run_id"].is_null()
        {
            continue;
        }
        let key = g["identity"].as_str().context("missing_start_id")?;
        let id = cmd["run_id"].as_str().context("missing_start_target")?;
        let command = serde_json::from_str::<Command>(
            cmd["payload_json"]
                .as_str()
                .context("missing_start_payload")?,
        )?;
        let Command::StartRun(request) = command else {
            anyhow::bail!("wrong_start_request")
        };
        let seed = request.idea_id.to_string();
        let launch = dispatched.remove(key).context("missing_first_advance")?;
        let run = history
            .get(&("control_runs", id))
            .context("missing_started_run")?;
        let plan = history
            .get(&("control_run_snapshots", id))
            .context("missing_started_plan")?;
        ensure!(
            started.insert(id)
                && cmd["id"] == key
                && cmd["result_status"] == "completed"
                && cmd["caller_principal_class"] == "operator"
                && cmd["caller_principal_id"]
                    .as_str()
                    .is_some_and(|p| !p.is_empty())
                && cmd["completed_at"].is_string()
                && cmd["error"].is_null()
                && history
                    .get(&("ideas", &seed))
                    .is_some_and(|v| v["id"] == seed)
                && history
                    .get(&("review_storage_routes", id))
                    .is_some_and(|v| v["run_id"] == id)
                && run["id"] == id
                && run["idea_id"] == seed
                && run["workflow_id"] == request.workflow_id
                && plan["id"] == id
                && plan["versioned_api"] == 1
                && launch["run_id"] == id
                && launch["stage_id"].is_null()
                && launch["created_at"] == run["started_at"]
                && launch["payload_json"] == json!({"run_id":id}).to_string(),
            "start_binding_mismatch"
        );
        for (hash, body) in [
            ("workflow_snapshot_hash", "workflow_snapshot_json"),
            ("catalog_snapshot_hash", "catalog_snapshot_json"),
        ] {
            let raw = plan[body].as_str().context("missing_started_plan")?;
            ensure!(
                run[hash] == plan[hash]
                    && plan[hash] == crate::evidence_spool::sha256_hex(raw.as_bytes()),
                "start_plan_mismatch"
            );
        }
    }
    ensure!(dispatched.is_empty(), "orphan_first_advance");
    Ok(())
}
