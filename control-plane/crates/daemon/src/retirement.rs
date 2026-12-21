use anyhow::Result;
use serde_json::json;

use db::repos::artifact_contracts;

/// Read under the authenticated operator's read-only execution lease.
pub(crate) async fn check(pool: &sqlx::PgPool) -> Result<()> {
    let check = artifact_contracts::v1_fallback_retirement_check(pool).await?;
    let active_run_ids: Vec<String> = check
        .active_non_terminal_v1_only_run_ids
        .iter()
        .map(ToString::to_string)
        .collect();

    let report = json!({
        "gate": "p054_v1_fallback_retirement",
        "safe_to_retire": check.safe_to_retire(),
        "active_non_terminal_v1_only_run_count": check.active_non_terminal_v1_only_run_count(),
        "active_non_terminal_v1_only_run_ids": active_run_ids
    });

    println!("{}", serde_json::to_string_pretty(&report)?);

    anyhow::ensure!(check.safe_to_retire(), "active_v1_runs");
    Ok(())
}
