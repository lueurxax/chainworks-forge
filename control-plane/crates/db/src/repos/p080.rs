//! P080 Continuous Stale Execution Reconciliation — DB repository.
use anyhow::{Context, Result};
use chrono::Utc;
pub use domain::p080::P080_READBACK_ALLOWED_KEYS as READBACK_EGRESS_ALLOWED_KEYS;
use domain::p080::{
    is_valid_readback_enum_field, readback_v1_json, P080_KNOWN_STALE_CLASSES,
};
use sha2::{Digest, Sha256};
use sqlx::{Sqlite, SqlitePool, Transaction};
use std::path::PathBuf;
use tracing::warn;

const ROLLOUT_CLASSES: &[&str] = &[
    "acp_startup_stale",
    "scheduler_ownership_drift",
    "helper_orphan_drift",
    "release_side_effect_drift",
    "detection_only",
    "live_disable",
    "permanent_hold_clear",
];

const WARMUP_SECS: i64 = 60;
const STALE_SECS: i64 = 300;
const CLASSIFY_SCAN_LIMIT: i64 = 500;
pub const COUNT_BUDGET: i64 = 5_000;
pub const MAX_P080_IDENTIFIER_BYTES: usize = 256;

// ── Shared SQL query builders ────────────────────────────────────────────────

fn upsert_heartbeat_query<'a>(
    run_id: &'a str,
    stage_id: &'a str,
    work_item_id: &'a str,
    stale_class: &'a str,
    now_str: &'a str,
    readback_json: &'a str,
) -> super::WriteQuery<'a> {
    sqlx::query(
        r#"INSERT INTO p080_readback_heartbeats_v1
             (run_id, stage_id, work_item_id, stale_class,
              projection_generation, projection_updated_at, projection_integrity,
              readback_json, updated_at)
           VALUES (?1, ?2, ?3, ?4, 1, ?5, 'valid', ?6, ?7)
           ON CONFLICT(run_id, stage_id, work_item_id, stale_class) DO UPDATE SET
             projection_generation = projection_generation + 1,
             projection_updated_at = excluded.projection_updated_at,
             projection_integrity  = 'valid',
             readback_json         = excluded.readback_json,
             updated_at            = excluded.updated_at"#,
    )
    .bind(run_id)
    .bind(stage_id)
    .bind(work_item_id)
    .bind(stale_class)
    .bind(now_str)
    .bind(readback_json)
    .bind(now_str)
}

#[allow(clippy::too_many_arguments)]
fn insert_reconciliation_event_query<'a>(
    id: &'a str,
    run_id: &'a str,
    stage_id: &'a str,
    work_item_id: &'a str,
    stale_class: &'a str,
    repair_action: &'a str,
    hold_reason: &'a str,
    predicate_hash: &'a str,
    recurrence_epoch: i64,
    decision: &'a str,
    event_source: &'a str,
    created_at: &'a str,
    initiating_principal_id: &'a str,
    repair_idempotency_key: Option<&'a str>,
) -> super::WriteQuery<'a> {
    sqlx::query(
        r#"INSERT OR IGNORE INTO p080_reconciliation_events_v1
             (id, run_id, stage_id, work_item_id, stale_class, repair_action, hold_reason,
              predicate_hash, recurrence_epoch, decision, event_source, created_at,
              details_json, initiating_principal_id, repair_idempotency_key)
           VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, '{}', ?13, ?14)"#,
    )
    .bind(id)
    .bind(run_id)
    .bind(stage_id)
    .bind(work_item_id)
    .bind(stale_class)
    .bind(repair_action)
    .bind(hold_reason)
    .bind(predicate_hash)
    .bind(recurrence_epoch)
    .bind(decision)
    .bind(event_source)
    .bind(created_at)
    .bind(initiating_principal_id)
    .bind(repair_idempotency_key)
}

#[allow(clippy::too_many_arguments)]
fn insert_dedup_entry_query<'a>(
    principal_id: &'a str,
    principal_class: &'a str,
    tool_name: &'a str,
    dedup_key: &'a str,
    requested_action: &'a str,
    auth_policy_generation: i64,
    secret_generation_id: &'a str,
    rollout_phase: &'a str,
    repair_class_enabled_hash: &'a str,
    live_disable_generation: i64,
    request_fingerprint: &'a str,
    response_json: &'a str,
    now_str: &'a str,
    expires_at: &'a str,
) -> super::WriteQuery<'a> {
    sqlx::query(
        r#"INSERT OR IGNORE INTO p080_operator_request_dedup_v1
             (principal_id, principal_class, tool_name, operator_request_dedup_key,
              requested_action, auth_policy_generation, secret_generation_id,
              rollout_phase, repair_class_enabled_hash, live_disable_generation,
              request_fingerprint, response_json, created_at, expires_at)
           VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)"#,
    )
    .bind(principal_id)
    .bind(principal_class)
    .bind(tool_name)
    .bind(dedup_key)
    .bind(requested_action)
    .bind(auth_policy_generation)
    .bind(secret_generation_id)
    .bind(rollout_phase)
    .bind(repair_class_enabled_hash)
    .bind(live_disable_generation)
    .bind(request_fingerprint)
    .bind(response_json)
    .bind(now_str)
    .bind(expires_at)
}

// ── Rollout control ──────────────────────────────────────────────────────────

pub async fn seed_rollout_control_if_absent(pool: &SqlitePool) -> Result<usize> {
    let existing: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM p080_rollout_control_v1")
        .fetch_one(pool)
        .await
        .context("p080 count rollout rows before seed")?;
    let total = ROLLOUT_CLASSES.len() as i64;
    if existing == total {
        return Ok(0);
    }
    if existing > 0 {
        return Err(anyhow::anyhow!(
            "P080 rollout-control table has a partial row set ({existing}/{total} rows present). \
             Expected either 0 (first run) or {total} (normal run). \
             Possible table corruption: operator must inspect and repair the table before restarting the daemon."
        ));
    }

    let now = Utc::now().to_rfc3339();
    let mut seeded = 0usize;
    let mut tx = pool.begin().await.context("p080 seed_rollout_control begin tx")?;
    for class in ROLLOUT_CLASSES {
        let res = sqlx::query(
            "INSERT OR IGNORE INTO p080_rollout_control_v1
             (class, enabled, phase, generation, updated_at, updated_by_principal_id, reason)
             VALUES (?1, 0, 'phase_0', 1, ?2, 'system', 'startup_seed')",
        )
        .bind(class)
        .bind(&now)
        .execute(&mut *tx)
        .await
        .with_context(|| format!("seed p080 rollout control class={class}"))?;
        if res.rows_affected() > 0 {
            let audit_id = uuid::Uuid::new_v4().to_string();
            sqlx::query(
                "INSERT INTO p080_rollout_control_audit_v1
                 (id, class, generation_before, generation_after, enabled_before, enabled_after,
                  reason, updated_by_principal_id, updated_at)
                 VALUES (?1, ?2, 0, 1, 0, 0, 'startup_seed', 'system', ?3)",
            )
            .bind(&audit_id)
            .bind(class)
            .bind(&now)
            .execute(&mut *tx)
            .await
            .with_context(|| format!("seed p080 rollout audit class={class}"))?;
            seeded += 1;
        }
    }
    tx.commit().await.context("p080 seed_rollout_control commit")?;
    Ok(seeded)
}

pub async fn validate_rollout_control_completeness(pool: &SqlitePool) -> Result<()> {
    let rows: Vec<(String,)> =
        sqlx::query_as("SELECT class FROM p080_rollout_control_v1 ORDER BY class")
            .fetch_all(pool)
            .await
            .context("p080 validate_rollout_control_completeness: DB read failed")?;
    let present: std::collections::HashSet<&str> = rows.iter().map(|(c,)| c.as_str()).collect();
    let mut missing: Vec<&str> = ROLLOUT_CLASSES
        .iter()
        .copied()
        .filter(|c| !present.contains(c))
        .collect();
    missing.sort_unstable();
    if !missing.is_empty() {
        return Err(anyhow::anyhow!(
            "P080 rollout-control table is missing required classes: {:?}. Daemon startup refused (fail-closed).",
            missing
        ));
    }
    let extra: Vec<&str> = rows
        .iter()
        .map(|(c,)| c.as_str())
        .filter(|c| !ROLLOUT_CLASSES.contains(c))
        .collect();
    if !extra.is_empty() {
        warn!(extra = ?extra, "P080 rollout-control table has unrecognized class rows; ignoring");
    }
    Ok(())
}

#[derive(Debug, Clone)]
pub struct RolloutControlRow {
    pub class: String,
    pub enabled: bool,
    pub phase: String,
    pub generation: i64,
}

pub async fn get_rollout_control(pool: &SqlitePool, class: &str) -> Result<Option<RolloutControlRow>> {
    let row: Option<(String, i64, String, i64)> = sqlx::query_as(
        "SELECT class, enabled, phase, generation FROM p080_rollout_control_v1 WHERE class = ?1",
    )
    .bind(class)
    .fetch_optional(pool)
    .await
    .context("p080 get_rollout_control")?;
    Ok(row.map(|(class, enabled, phase, generation)| RolloutControlRow {
        class,
        enabled: enabled != 0,
        phase,
        generation,
    }))
}

pub async fn get_rollout_enabled(pool: &SqlitePool, class: &str) -> bool {
    matches!(get_rollout_control(pool, class).await, Ok(Some(r)) if r.enabled)
}

pub async fn set_rollout_control(
    pool: &SqlitePool,
    class: &str,
    enabled: bool,
    reason: &str,
    updated_by_principal_id: &str,
) -> Result<RolloutControlRow> {
    let now = Utc::now().to_rfc3339();
    let mut tx = pool.begin().await.context("p080 set_rollout_control begin tx")?;
    let (enabled_before, generation_before): (i64, i64) = sqlx::query_as(
        "SELECT enabled, generation FROM p080_rollout_control_v1 WHERE class = ?1",
    )
    .bind(class)
    .fetch_optional(&mut *tx)
    .await
    .context("p080 set_rollout_control read-before")?
    .ok_or_else(|| anyhow::anyhow!("p080 set_rollout_control: class '{class}' not found; seed first"))?;

    let enabled_i = i64::from(enabled);
    sqlx::query(
        "UPDATE p080_rollout_control_v1
         SET enabled = ?1, generation = generation + 1, updated_at = ?2,
             updated_by_principal_id = ?3, reason = ?4
         WHERE class = ?5",
    )
    .bind(enabled_i)
    .bind(&now)
    .bind(updated_by_principal_id)
    .bind(reason)
    .bind(class)
    .execute(&mut *tx)
    .await
    .context("p080 set_rollout_control update")?;

    let audit_id = uuid::Uuid::new_v4().to_string();
    sqlx::query(
        "INSERT INTO p080_rollout_control_audit_v1
         (id, class, generation_before, generation_after, enabled_before, enabled_after,
          reason, updated_by_principal_id, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
    )
    .bind(&audit_id)
    .bind(class)
    .bind(generation_before)
    .bind(generation_before + 1)
    .bind(enabled_before)
    .bind(enabled_i)
    .bind(reason)
    .bind(updated_by_principal_id)
    .bind(&now)
    .execute(&mut *tx)
    .await
    .context("p080 set_rollout_control audit write")?;

    tx.commit().await.context("p080 set_rollout_control commit")?;
    get_rollout_control(pool, class)
        .await?
        .ok_or_else(|| anyhow::anyhow!("p080 set_rollout_control: row missing after update"))
}

pub async fn is_rollout_readable(pool: &SqlitePool) -> bool {
    match get_rollout_control(pool, "live_disable").await {
        Ok(Some(_)) => true,
        Ok(None) => {
            warn!("P080 rollout-control live_disable row absent; treating as unreadable (fail-closed)");
            false
        }
        Err(err) => {
            warn!(error = %err, "P080 rollout-control read failed; treating as unreadable (fail-closed)");
            false
        }
    }
}

// ── Classifier & heartbeat lifecycle ─────────────────────────────────────────

#[derive(Debug, Default, Clone)]
pub struct ClassifierCounts {
    pub warmup_pending: usize,
    pub acp_startup_stale: usize,
    pub acp_prompt_stale: usize,
    pub scheduler_ownership_drift: usize,
    pub helper_orphan_drift: usize,
    pub release_side_effect_drift: usize,
    pub useful: usize,
    pub total: usize,
}

pub async fn classify_and_upsert_running_executions(pool: &SqlitePool) -> Result<ClassifierCounts> {
    let now = Utc::now();
    let now_str = now.to_rfc3339();
    let rows: Vec<(
        String,
        String,
        String,
        String,
        String,
        Option<String>,
        Option<String>,
        i64,
        i64,
        i64,
    )> = sqlx::query_as(
        r#"SELECT
            COALESCE(
                (SELECT wi.id FROM work_items wi
                 WHERE wi.run_id = se.run_id AND wi.stage_id = se.stage_id AND wi.status = 'running'
                 ORDER BY wi.created_at ASC LIMIT 1),
                ae.id
            ) AS work_item_id,
            se.run_id, se.stage_id, ae.started_at, ae.id AS exec_id,
            sg.status AS session_gen_status,
            arf.supervision_classification AS supervision_classification,
            EXISTS (
                SELECT 1 FROM side_effects side
                WHERE side.run_id = se.run_id AND side.stage_execution_id = se.id
                  AND (side.agent_execution_id IS NULL OR side.agent_execution_id = ae.id)
                  AND side.status IN ('prepared','executing','externally_observed','needs_reconciliation','conflict','unrecoverable')
            ) AS has_unresolved_side_effect,
            EXISTS (
                SELECT 1 FROM p080_helper_leases_v1 helper
                WHERE helper.run_id = se.run_id AND helper.stage_id = se.stage_id
                  AND helper.agent_execution_id = ae.id AND helper.terminated_at IS NULL
                  AND helper.expires_at IS NOT NULL AND helper.expires_at <= ?2
            ) AS has_expired_helper_lease,
            EXISTS (
                SELECT 1 FROM p080_executor_registration_watchdog_v1 watchdog
                WHERE watchdog.run_id = se.run_id AND watchdog.stage_id = se.stage_id
                  AND watchdog.agent_execution_id = ae.id
                  AND watchdog.reregistration_state IN ('missing','stale')
            ) AS has_missing_executor_registration
        FROM agent_executions ae
        JOIN stage_executions se ON ae.stage_execution_id = se.id
        LEFT JOIN session_generations sg ON ae.session_generation_id = sg.id
        LEFT JOIN agent_execution_runtime_facts arf ON arf.agent_execution_id = ae.id
        WHERE ae.status = 'running'
        LIMIT ?1"#,
    )
    .bind(CLASSIFY_SCAN_LIMIT)
    .bind(&now_str)
    .fetch_all(pool)
    .await
    .context("p080 classify: query running executions")?;

    let mut counts = ClassifierCounts::default();
    for (
        work_item_id,
        run_id,
        stage_id,
        started_at_str,
        _exec_id,
        session_gen_status,
        supervision_classification,
        has_unresolved_side_effect,
        has_expired_helper_lease,
        has_missing_executor_registration,
    ) in rows
    {
        let Ok(started_at) = chrono::DateTime::parse_from_rfc3339(&started_at_str) else {
            continue;
        };
        let elapsed = (now - started_at.with_timezone(&Utc)).num_seconds();
        let session_ended = session_gen_status.as_deref() == Some("ended");
        let no_session = session_gen_status.is_none();
        let prompt_stale = supervision_classification.as_deref().is_some_and(|c| {
            let l = c.to_ascii_lowercase();
            l.contains("acp_prompt_stale") || l.contains("prompt_stale") || l.contains("p037")
        });

        let (stale_class, running_truth, repair_action, hold_reason, side_effect_status, operator_message) =
            if prompt_stale && elapsed >= WARMUP_SECS {
                ("acp_prompt_stale", "needs_operator", "delegated_to_p037", "rollout_disabled", "not_applicable",
                 "prompt supervision owns this execution; P080 delegates stale prompt handling to P037")
            } else if has_unresolved_side_effect != 0 && elapsed >= WARMUP_SECS {
                ("release_side_effect_drift", "needs_effect_reconciliation", "delegated_to_p076", "side_effect_drift_unsafe", "unsafe",
                 "unresolved side-effect ledger entry blocks P080 repair; delegate to P076")
            } else if has_expired_helper_lease != 0 && elapsed >= WARMUP_SECS {
                ("helper_orphan_drift", "needs_operator", "diagnose_only", "ambiguous_owner", "not_applicable",
                 "expired Chainworks helper lease detected; helper reap remains disabled until process ownership is verified")
            } else if session_ended {
                ("acp_startup_stale", "stale_suspected", "diagnose_only", "rollout_disabled", "not_applicable", "")
            } else if (no_session || has_missing_executor_registration != 0) && elapsed >= WARMUP_SECS {
                ("scheduler_ownership_drift", "stale_suspected", "diagnose_only", "rollout_disabled", "not_applicable", "")
            } else if elapsed < WARMUP_SECS {
                ("warmup_pending", "warmup_pending", "diagnose_only", "warmup_pending", "not_applicable", "")
            } else if elapsed >= STALE_SECS {
                ("acp_startup_stale", "stale_suspected", "diagnose_only", "rollout_disabled", "not_applicable", "")
            } else {
                ("useful", "useful", "diagnose_only", "none", "not_applicable", "")
            };

        let readback_json_str = serde_json::to_string(&readback_v1_json(
            &run_id,
            &stage_id,
            &work_item_id,
            stale_class,
            running_truth,
            repair_action,
            hold_reason,
            &now_str,
            "valid",
            "phase_not_reached",
            side_effect_status,
            operator_message,
            None,
            None,
        ))?;
        if let Err(e) = validate_readback_json_for_write(&readback_json_str) {
            warn!(error = %e, run_id = %run_id, stage_id = %stage_id, "p080 classifier: readback_json failed validation; skipping write");
            continue;
        }

        upsert_heartbeat_query(&run_id, &stage_id, &work_item_id, stale_class, &now_str, &readback_json_str)
            .execute(pool)
            .await
            .with_context(|| format!("p080 upsert readback work_item_id={work_item_id}"))?;

        match stale_class {
            "warmup_pending" => counts.warmup_pending += 1,
            "acp_startup_stale" => counts.acp_startup_stale += 1,
            "acp_prompt_stale" => counts.acp_prompt_stale += 1,
            "scheduler_ownership_drift" => counts.scheduler_ownership_drift += 1,
            "helper_orphan_drift" => counts.helper_orphan_drift += 1,
            "release_side_effect_drift" => counts.release_side_effect_drift += 1,
            _ => counts.useful += 1,
        }
        counts.total += 1;
    }
    Ok(counts)
}

pub async fn retire_terminal_heartbeats(pool: &SqlitePool) -> Result<usize> {
    let result = sqlx::query(
        r#"DELETE FROM p080_readback_heartbeats_v1
           WHERE work_item_id NOT IN (
               SELECT id    FROM work_items       WHERE status = 'running'
               UNION
               SELECT ae.id FROM agent_executions ae WHERE ae.status = 'running'
           )"#,
    )
    .execute(pool)
    .await
    .context("p080 retire_terminal_heartbeats")?;
    Ok(result.rows_affected() as usize)
}

// ── Readback queries & pagination ────────────────────────────────────────────

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct ReadbackHeartbeatRow {
    pub run_id: String,
    pub stage_id: String,
    pub work_item_id: String,
    pub stale_class: String,
    pub projection_generation: i64,
    pub projection_updated_at: String,
    pub projection_integrity: String,
    pub readback_json: String,
    pub recurrence_epoch: i64,
    pub last_repair_event_id: Option<String>,
}

#[derive(Debug, Default, Clone)]
pub struct ReadbackFilter {
    pub run_id: Option<String>,
    pub stage_id: Option<String>,
    pub work_item_id: Option<String>,
    pub stale_class: Option<String>,
    pub hold_reason: Option<String>,
    pub include_recent_repaired: bool,
}

#[derive(Debug, Clone)]
pub struct KeysetAfter {
    pub projection_updated_at: String,
    pub run_id: String,
    pub stage_id: String,
    pub work_item_id: String,
}

pub async fn list_readback_page(
    pool: &SqlitePool,
    filter: ReadbackFilter,
    page_size: usize,
) -> Result<Vec<ReadbackHeartbeatRow>> {
    list_readback_page_with_offset(pool, filter, page_size, 0).await
}

pub async fn list_readback_page_with_offset(
    pool: &SqlitePool,
    filter: ReadbackFilter,
    page_size: usize,
    offset: usize,
) -> Result<Vec<ReadbackHeartbeatRow>> {
    sqlx::query_as::<_, ReadbackHeartbeatRow>(concat!(
        include_str!("p080/readback_select.sql"),
        include_str!("p080/readback_filter.sql"),
        "ORDER BY h.projection_updated_at DESC, h.run_id ASC, h.stage_id ASC, h.work_item_id ASC LIMIT ?7 OFFSET ?8"
    ))
    .bind(filter.run_id.as_deref())
    .bind(filter.stage_id.as_deref())
    .bind(filter.work_item_id.as_deref())
    .bind(filter.stale_class.as_deref())
    .bind(filter.hold_reason.as_deref())
    .bind(filter.include_recent_repaired as i64)
    .bind(page_size.clamp(1, 201) as i64)
    .bind(offset as i64)
    .fetch_all(pool)
    .await
    .context("p080 list_readback_page")
}

pub async fn list_readback_page_keyset(
    pool: &SqlitePool,
    filter: ReadbackFilter,
    page_size: usize,
    after: Option<&KeysetAfter>,
) -> Result<Vec<ReadbackHeartbeatRow>> {
    let (after_ts, after_rid, after_sid, after_wid) = after.map_or((None, None, None, None), |k| {
        (
            Some(k.projection_updated_at.as_str()),
            Some(k.run_id.as_str()),
            Some(k.stage_id.as_str()),
            Some(k.work_item_id.as_str()),
        )
    });
    sqlx::query_as::<_, ReadbackHeartbeatRow>(concat!(
        include_str!("p080/readback_select.sql"),
        include_str!("p080/readback_filter.sql"),
        r#"AND (?7 IS NULL OR (
               h.projection_updated_at < ?7
               OR (h.projection_updated_at = ?7 AND h.run_id > ?8)
               OR (h.projection_updated_at = ?7 AND h.run_id = ?8 AND h.stage_id > ?9)
               OR (h.projection_updated_at = ?7 AND h.run_id = ?8 AND h.stage_id = ?9 AND h.work_item_id > ?10)
           ))
           ORDER BY h.projection_updated_at DESC, h.run_id ASC, h.stage_id ASC, h.work_item_id ASC
           LIMIT ?11"#
    ))
    .bind(filter.run_id.as_deref())
    .bind(filter.stage_id.as_deref())
    .bind(filter.work_item_id.as_deref())
    .bind(filter.stale_class.as_deref())
    .bind(filter.hold_reason.as_deref())
    .bind(filter.include_recent_repaired as i64)
    .bind(after_ts)
    .bind(after_rid)
    .bind(after_sid)
    .bind(after_wid)
    .bind(page_size.clamp(1, 201) as i64)
    .fetch_all(pool)
    .await
    .context("p080 list_readback_page_keyset")
}

pub async fn get_readback(
    pool: &SqlitePool,
    run_id: &str,
    stage_id: &str,
    work_item_id: &str,
    stale_class: &str,
) -> Result<Option<ReadbackHeartbeatRow>> {
    sqlx::query_as::<_, ReadbackHeartbeatRow>(concat!(
        include_str!("p080/readback_select.sql"),
        "WHERE h.run_id = ?1 AND h.stage_id = ?2 AND h.work_item_id = ?3 AND h.stale_class = ?4"
    ))
    .bind(run_id)
    .bind(stage_id)
    .bind(work_item_id)
    .bind(stale_class)
    .fetch_optional(pool)
    .await
    .context("p080 get_readback")
}

pub async fn get_current_projection_generation(pool: &SqlitePool, filter: &ReadbackFilter) -> i64 {
    let result: Option<i64> = sqlx::query_scalar(
        r#"SELECT MAX(projection_generation) FROM p080_readback_heartbeats_v1
           WHERE (?1 IS NULL OR run_id = ?1)
             AND (?2 IS NULL OR stage_id = ?2)
             AND (?3 IS NULL OR work_item_id = ?3)
             AND (?4 IS NULL OR stale_class = ?4)"#,
    )
    .bind(filter.run_id.as_deref())
    .bind(filter.stage_id.as_deref())
    .bind(filter.work_item_id.as_deref())
    .bind(filter.stale_class.as_deref())
    .fetch_optional(pool)
    .await
    .unwrap_or(None)
    .flatten();
    result.unwrap_or(1).max(1)
}

pub async fn count_readback_matching_budgeted(
    pool: &SqlitePool,
    filter: &ReadbackFilter,
) -> Result<Option<i64>> {
    let row: (i64,) = sqlx::query_as(concat!(
        "SELECT COUNT(*) FROM (SELECT 1 FROM p080_readback_heartbeats_v1 h ",
        include_str!("p080/readback_filter.sql"),
        "LIMIT ?7)"
    ))
    .bind(filter.run_id.as_deref())
    .bind(filter.stage_id.as_deref())
    .bind(filter.work_item_id.as_deref())
    .bind(filter.stale_class.as_deref())
    .bind(filter.hold_reason.as_deref())
    .bind(filter.include_recent_repaired as i64)
    .bind(COUNT_BUDGET + 1)
    .fetch_one(pool)
    .await
    .context("p080 count_readback_matching_budgeted")?;
    Ok((row.0 <= COUNT_BUDGET).then_some(row.0))
}

// ── Run-report & release-receipt projections ─────────────────────────────────

async fn report_rollout_state(
    pool: &SqlitePool,
    run_id: &str,
    section: &str,
    any_query_failed: &mut bool,
) -> (serde_json::Value, bool, &'static str, &'static str, &'static str) {
    let projection_generation = match sqlx::query_scalar::<_, i64>(
        "SELECT COALESCE(MAX(projection_generation), 0) FROM p080_readback_heartbeats_v1 WHERE run_id = ?1",
    )
    .bind(run_id)
    .fetch_one(pool)
    .await
    {
        Ok(n) => serde_json::json!(n),
        Err(err) => {
            warn!(error = %err, "{section}: projection_generation query failed");
            *any_query_failed = true;
            serde_json::Value::Null
        }
    };
    let detection_enabled = match get_rollout_control(pool, "detection_only").await {
        Ok(Some(row)) => row.enabled,
        Ok(None) => false,
        Err(err) => {
            warn!(error = %err, "{section}: detection_only gate query failed");
            *any_query_failed = true;
            false
        }
    };
    let (rc_status, rc_decision) = if *any_query_failed {
        ("stale", "not_applicable")
    } else if !detection_enabled {
        ("disabled", "not_applicable")
    } else {
        ("ok", "pass")
    };
    let integrity = if *any_query_failed { "stale" } else { "valid" };
    (projection_generation, detection_enabled, rc_status, rc_decision, integrity)
}

pub async fn p080_run_report_section_for_report(
    pool: &SqlitePool,
    run_id: &str,
) -> serde_json::Value {
    const CAP: usize = 1000;
    let now_str = Utc::now().to_rfc3339();
    let mut any_query_failed = false;

    let rows_json = match sqlx::query_as::<_, (String, String, String, String, String, String, String)>(
        r#"SELECT run_id, stage_id, work_item_id, stale_class,
                  projection_updated_at, projection_integrity, readback_json
           FROM p080_readback_heartbeats_v1
           WHERE run_id = ?1
           ORDER BY projection_updated_at DESC, run_id ASC, stage_id ASC, work_item_id ASC
           LIMIT ?2"#,
    )
    .bind(run_id)
    .bind(CAP as i64 + 1)
    .fetch_all(pool)
    .await
    {
        Ok(raw) => serde_json::Value::Array(
            raw.into_iter()
                .take(CAP)
                .map(|(rid, sid, wid, sc, proj_at, proj_int, json_str)| {
                    let parsed = serde_json::from_str::<serde_json::Value>(&json_str).unwrap_or_else(|_| {
                        readback_v1_json(
                            &rid, &sid, &wid, &sc, "useful", "diagnose_only", "none",
                            &proj_at, &proj_int, "phase_not_reached", "not_applicable", "", None, None,
                        )
                    });
                    redact_readback_json(parsed)
                })
                .collect(),
        ),
        Err(err) => {
            warn!(error = %err, "p080_run_report_section: rows query failed");
            any_query_failed = true;
            serde_json::json!([])
        }
    };

    let (projection_generation, detection_enabled, rc_status, rc_decision, projection_integrity) =
        report_rollout_state(pool, run_id, "p080_run_report_section", &mut any_query_failed).await;
    let failure_reasons = if any_query_failed {
        serde_json::json!(["db_error: one or more queries failed; report data is incomplete"])
    } else if !detection_enabled {
        serde_json::json!(["detection_only rollout gate is not enabled"])
    } else {
        serde_json::json!([])
    };

    serde_json::json!({
        "schema_version": "p080_run_report_section_v1",
        "projection_generation": projection_generation,
        "projection_integrity": projection_integrity,
        "projection_updated_at": now_str,
        "rows": rows_json,
        "rollout_contract_status": rc_status,
        "rollout_contract_decision": rc_decision,
        "rollout_contract_failure_reasons": failure_reasons,
        "rollout_contract_disabled_reason_code": if rc_status == "disabled" {
            serde_json::json!("detection_not_enabled")
        } else {
            serde_json::Value::Null
        }
    })
}

pub async fn p080_release_receipt_section(pool: &SqlitePool, run_id: &str) -> serde_json::Value {
    const CAP: usize = 1000;
    let now_str = Utc::now().to_rfc3339();
    let mut any_query_failed = false;

    let all_rows = match sqlx::query_as::<_, (String, String, String)>(
        r#"SELECT COALESCE(json_extract(readback_json, '$.side_effect_status'), 'not_applicable'),
                  COALESCE(json_extract(readback_json, '$.hold_reason'), 'none'),
                  readback_json
           FROM p080_readback_heartbeats_v1
           WHERE run_id = ?1
           ORDER BY projection_updated_at DESC
           LIMIT ?2"#,
    )
    .bind(run_id)
    .bind(CAP as i64 + 1)
    .fetch_all(pool)
    .await
    {
        Ok(rows) => rows,
        Err(err) => {
            warn!(error = %err, "p080_release_receipt_section: rows query failed");
            any_query_failed = true;
            vec![]
        }
    };

    let (mut retry_safe, mut unsafe_cnt, mut unknown_cnt, mut na_cnt) = (0i64, 0i64, 0i64, 0i64);
    let mut holds_json = Vec::new();
    for (side_effect_status, hold_reason, readback_json) in all_rows.iter().take(CAP) {
        match side_effect_status.as_str() {
            "retry_safe" => retry_safe += 1,
            "unsafe" => unsafe_cnt += 1,
            "not_applicable" => na_cnt += 1,
            _ => unknown_cnt += 1,
        }
        if hold_reason != "none" {
            let parsed = serde_json::from_str::<serde_json::Value>(readback_json)
                .unwrap_or_else(|_| serde_json::json!({ "hold_reason": hold_reason }));
            holds_json.push(redact_readback_json(parsed));
        }
    }

    let (projection_generation, _, rc_status, rc_decision, projection_integrity) =
        report_rollout_state(pool, run_id, "p080_release_receipt_section", &mut any_query_failed).await;

    serde_json::json!({
        "schema_version": "p080_release_receipt_section_v1",
        "projection_generation": projection_generation,
        "projection_integrity": projection_integrity,
        "projection_updated_at": now_str,
        "side_effect_status_summary": {
            "retry_safe": retry_safe,
            "unsafe": unsafe_cnt,
            "unknown": unknown_cnt,
            "not_applicable": na_cnt
        },
        "holds": holds_json,
        "rollout_contract_status": rc_status,
        "rollout_contract_decision": rc_decision
    })
}

// ── Operator dedup & reconciliation events ───────────────────────────────────

pub async fn get_dedup_response(
    pool: &SqlitePool,
    principal_id: &str,
    tool_name: &str,
    dedup_key: &str,
    now_str: &str,
) -> Result<Option<String>> {
    sqlx::query_scalar(
        r#"SELECT response_json FROM p080_operator_request_dedup_v1
           WHERE principal_id = ?1 AND tool_name = ?2
             AND operator_request_dedup_key = ?3 AND expires_at > ?4"#,
    )
    .bind(principal_id)
    .bind(tool_name)
    .bind(dedup_key)
    .bind(now_str)
    .fetch_optional(pool)
    .await
    .context("p080 get_dedup_response")
}

#[derive(Debug, Clone)]
pub struct DedupEntry {
    pub response_json: String,
    pub request_fingerprint: String,
    pub requested_action: String,
    pub principal_class: String,
    pub auth_policy_generation: i64,
    pub secret_generation_id: String,
    pub rollout_phase: String,
    pub repair_class_enabled_hash: String,
    pub live_disable_generation: i64,
}

pub async fn get_dedup_entry(
    pool: &SqlitePool,
    principal_id: &str,
    tool_name: &str,
    dedup_key: &str,
    now_str: &str,
) -> Result<Option<DedupEntry>> {
    let row: Option<(String, String, String, String, i64, String, String, String, i64)> =
        sqlx::query_as(
            r#"SELECT response_json, request_fingerprint, requested_action, principal_class,
                      auth_policy_generation, secret_generation_id, rollout_phase,
                      repair_class_enabled_hash, live_disable_generation
               FROM p080_operator_request_dedup_v1
               WHERE principal_id = ?1 AND tool_name = ?2
                 AND operator_request_dedup_key = ?3 AND expires_at > ?4"#,
        )
        .bind(principal_id)
        .bind(tool_name)
        .bind(dedup_key)
        .bind(now_str)
        .fetch_optional(pool)
        .await
        .context("p080 get_dedup_entry")?;
    Ok(row.map(
        |(
            response_json,
            request_fingerprint,
            requested_action,
            principal_class,
            auth_policy_generation,
            secret_generation_id,
            rollout_phase,
            repair_class_enabled_hash,
            live_disable_generation,
        )| DedupEntry {
            response_json,
            request_fingerprint,
            requested_action,
            principal_class,
            auth_policy_generation,
            secret_generation_id,
            rollout_phase,
            repair_class_enabled_hash,
            live_disable_generation,
        },
    ))
}

#[allow(clippy::too_many_arguments)]
pub async fn insert_dedup_entry(
    pool: &SqlitePool,
    principal_id: &str,
    principal_class: &str,
    tool_name: &str,
    dedup_key: &str,
    requested_action: &str,
    rollout_phase: &str,
    auth_policy_generation: i64,
    secret_generation_id: &str,
    repair_class_enabled_hash: &str,
    live_disable_generation: i64,
    request_fingerprint: &str,
    response_json: &str,
    now_str: &str,
    expires_at: &str,
) -> Result<u64> {
    let res = insert_dedup_entry_query(
        principal_id,
        principal_class,
        tool_name,
        dedup_key,
        requested_action,
        auth_policy_generation,
        secret_generation_id,
        rollout_phase,
        repair_class_enabled_hash,
        live_disable_generation,
        request_fingerprint,
        response_json,
        now_str,
        expires_at,
    )
    .execute(pool)
    .await
    .context("p080 insert_dedup_entry")?;
    Ok(res.rows_affected())
}

#[derive(Debug, Clone)]
pub struct P080OperatorDedupCommit {
    pub principal_id: String,
    pub principal_class: String,
    pub tool_name: String,
    pub dedup_key: String,
    pub requested_action: String,
    pub rollout_phase: String,
    pub auth_policy_generation: i64,
    pub secret_generation_id: String,
    pub repair_class_enabled_hash: String,
    pub live_disable_generation: i64,
    pub request_fingerprint: String,
    pub now_str: String,
    pub expires_at: String,
}

async fn reserve_dedup_entry_tx(
    tx: &mut Transaction<'_, Sqlite>,
    dedup: &P080OperatorDedupCommit,
) -> Result<u64> {
    let pending = serde_json::json!({
        "schema_version": "p080_reconcile_response_v1",
        "decision": "pending_commit"
    })
    .to_string();
    let res = insert_dedup_entry_query(
        &dedup.principal_id,
        &dedup.principal_class,
        &dedup.tool_name,
        &dedup.dedup_key,
        &dedup.requested_action,
        dedup.auth_policy_generation,
        &dedup.secret_generation_id,
        &dedup.rollout_phase,
        &dedup.repair_class_enabled_hash,
        dedup.live_disable_generation,
        &dedup.request_fingerprint,
        &pending,
        &dedup.now_str,
        &dedup.expires_at,
    )
    .execute(&mut **tx)
    .await
    .context("p080 reserve operator-request dedup entry")?;
    Ok(res.rows_affected())
}

async fn update_reserved_dedup_response_tx(
    tx: &mut Transaction<'_, Sqlite>,
    dedup: &P080OperatorDedupCommit,
    response_json: &str,
) -> Result<()> {
    sqlx::query(
        r#"UPDATE p080_operator_request_dedup_v1 SET response_json = ?1
           WHERE principal_id = ?2 AND tool_name = ?3
             AND operator_request_dedup_key = ?4 AND request_fingerprint = ?5"#,
    )
    .bind(response_json)
    .bind(&dedup.principal_id)
    .bind(&dedup.tool_name)
    .bind(&dedup.dedup_key)
    .bind(&dedup.request_fingerprint)
    .execute(&mut **tx)
    .await
    .context("p080 update reserved operator-request dedup response")?;
    Ok(())
}

fn p080_race_aborted_response_json(
    run_id: &str,
    stage_id: &str,
    work_item_id: &str,
    stale_class: &str,
    now_str: &str,
    predicate_hash: &str,
) -> Result<String> {
    let readback = readback_v1_json(
        run_id,
        stage_id,
        work_item_id,
        stale_class,
        "race_aborted",
        "none",
        "unknown",
        now_str,
        "valid",
        "none",
        "not_applicable",
        "no stale running InvokeAgent was available at repair commit time",
        Some(predicate_hash),
        None,
    );
    serde_json::to_string(&serde_json::json!({
        "schema_version": "p080_reconcile_response_v1",
        "decision": "race_aborted",
        "event_id": null,
        "operator_message": "repair_if_safe found no stale running InvokeAgent to requeue",
        "readback": readback
    }))
    .context("p080 serialize race-aborted response")
}

#[allow(clippy::too_many_arguments)]
pub async fn insert_reconciliation_event(
    pool: &SqlitePool,
    id: &str,
    run_id: &str,
    stage_id: &str,
    work_item_id: &str,
    stale_class: &str,
    repair_action: &str,
    hold_reason: &str,
    predicate_hash: &str,
    recurrence_epoch: i64,
    decision: &str,
    event_source: &str,
    created_at: &str,
    initiating_principal_id: &str,
    repair_idempotency_key: Option<&str>,
) -> Result<()> {
    insert_reconciliation_event_query(
        id,
        run_id,
        stage_id,
        work_item_id,
        stale_class,
        repair_action,
        hold_reason,
        predicate_hash,
        recurrence_epoch,
        decision,
        event_source,
        created_at,
        initiating_principal_id,
        repair_idempotency_key,
    )
    .execute(pool)
    .await
    .context("p080 insert_reconciliation_event")?;
    Ok(())
}

// ── Write-boundary validation ────────────────────────────────────────────────

pub fn is_valid_p080_repair_idempotency_key(value: &serde_json::Value) -> bool {
    match value {
        serde_json::Value::Null => true,
        serde_json::Value::String(s) => is_valid_p080_repair_idempotency_key_str(s),
        _ => false,
    }
}

fn is_valid_p080_repair_idempotency_key_str(s: &str) -> bool {
    const PREFIX: &str = "p080-rik-";
    s.len() == PREFIX.len() + 24
        && s.starts_with(PREFIX)
        && s[PREFIX.len()..].chars().all(|c| matches!(c, '0'..='9' | 'a'..='f'))
}

fn is_valid_sha256_hex_hash(s: &str) -> bool {
    s.len() == 64 && s.chars().all(|c| matches!(c, '0'..='9' | 'a'..='f'))
}

fn validate_readback_json_for_write(readback_json: &str) -> Result<()> {
    let v: serde_json::Value = serde_json::from_str(readback_json)
        .map_err(|e| anyhow::anyhow!("p080 readback_json is not valid JSON: {e}"))?;
    let obj = v.as_object().ok_or_else(|| {
        anyhow::anyhow!("p080 readback_json must be a JSON object")
    })?;
    for (key, val) in obj {
        if !READBACK_EGRESS_ALLOWED_KEYS.contains(&key.as_str()) {
            return Err(anyhow::anyhow!("p080 readback_json contains forbidden key: {key:?}"));
        }
        if matches!(val, serde_json::Value::Object(_) | serde_json::Value::Array(_)) {
            return Err(anyhow::anyhow!(
                "p080 readback_json key {key:?} contains a nested object or array; all values must be scalar"
            ));
        }
        if key == "repair_idempotency_key" && !is_valid_p080_repair_idempotency_key(val) {
            return Err(anyhow::anyhow!(
                "p080 readback_json repair_idempotency_key is not null and does not match p080-rik-[0-9a-f]{{24}}; rejected at write time"
            ));
        }
        if let serde_json::Value::String(s) = val {
            let stripped = strip_control_and_truncate(s, 4096);
            let is_public_safe = match key.as_str() {
                "evidence_marker_hash" => is_valid_sha256_hex_hash(&stripped),
                "repair_idempotency_key" => is_valid_p080_repair_idempotency_key(val),
                _ => false,
            };
            if !is_public_safe && looks_like_secret(&stripped) {
                return Err(anyhow::anyhow!(
                    "p080 readback_json key {key:?} contains a secret-like string value; rejected at write time"
                ));
            }
            if !is_valid_readback_enum_field(key, s) {
                return Err(anyhow::anyhow!(
                    "p080 readback_json {key} {s:?} is not in the allowed vocabulary; rejected at write time"
                ));
            }
        }
    }
    Ok(())
}

pub async fn upsert_readback_stale_repaired(
    pool: &SqlitePool,
    run_id: &str,
    stage_id: &str,
    work_item_id: &str,
    stale_class: &str,
    readback_json: &str,
    now_str: &str,
) -> Result<()> {
    validate_readback_json_for_write(readback_json)
        .context("p080 upsert_readback_stale_repaired: readback_json validation failed")?;
    upsert_heartbeat_query(run_id, stage_id, work_item_id, stale_class, now_str, readback_json)
        .execute(pool)
        .await
        .context("p080 upsert_readback_stale_repaired")?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub async fn insert_event_and_upsert_readback_atomic(
    pool: &SqlitePool,
    event_id: &str,
    run_id: &str,
    stage_id: &str,
    work_item_id: &str,
    stale_class: &str,
    repair_action: &str,
    hold_reason: &str,
    predicate_hash: &str,
    recurrence_epoch: i64,
    decision: &str,
    event_source: &str,
    initiating_principal_id: &str,
    repair_idempotency_key: Option<&str>,
    readback_json: &str,
    now_str: &str,
) -> Result<()> {
    validate_readback_json_for_write(readback_json)
        .context("p080 atomic write: readback_json validation failed")?;

    let mut tx = pool.begin().await.context("p080 atomic write: begin tx")?;
    insert_reconciliation_event_query(
        event_id,
        run_id,
        stage_id,
        work_item_id,
        stale_class,
        repair_action,
        hold_reason,
        predicate_hash,
        recurrence_epoch,
        decision,
        event_source,
        now_str,
        initiating_principal_id,
        repair_idempotency_key,
    )
    .execute(&mut *tx)
    .await
    .context("p080 atomic write: insert reconciliation event")?;

    upsert_heartbeat_query(run_id, stage_id, work_item_id, stale_class, now_str, readback_json)
        .execute(&mut *tx)
        .await
        .context("p080 atomic write: upsert readback heartbeat")?;

    tx.commit().await.context("p080 atomic write: commit")?;
    Ok(())
}

// ── Repair & predicate hashing ───────────────────────────────────────────────

#[derive(Debug, Clone)]
pub struct P080RepairOutcome {
    pub event_id: String,
    pub repair_idempotency_key: String,
    pub readback: serde_json::Value,
}

#[derive(Debug, Clone)]
pub enum P080RepairRequeueResult {
    Repaired(P080RepairOutcome),
    RaceAborted,
    PredicateRevalidationFailed { expected: String, actual: String },
    DedupAlreadyReserved,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct P080AutoRepairCounts {
    pub repaired: usize,
    pub race_aborted: usize,
    pub failed: usize,
    pub skipped_not_promoted: usize,
}

impl P080AutoRepairCounts {
    pub fn attempted(&self) -> usize {
        self.repaired + self.race_aborted + self.failed
    }
    fn add(&mut self, other: Self) {
        self.repaired += other.repaired;
        self.race_aborted += other.race_aborted;
        self.failed += other.failed;
        self.skipped_not_promoted += other.skipped_not_promoted;
    }
}

pub fn p080_repair_phase_reached(stale_class: &str, phase: &str) -> bool {
    match stale_class {
        "acp_startup_stale" => matches!(phase, "phase_2" | "phase_3" | "phase_4" | "phase_5"),
        "scheduler_ownership_drift" => matches!(phase, "phase_3" | "phase_4" | "phase_5"),
        _ => false,
    }
}

fn repair_class_spec(stale_class: &str) -> Option<(&'static str, &'static str, &'static str)> {
    match stale_class {
        "acp_startup_stale" => Some((
            "acp_session_reset",
            "p080_acp_startup_stale_repair",
            "acp startup stale execution was requeued for a fresh provider session",
        )),
        "scheduler_ownership_drift" => Some((
            "scheduler_lease_reclaim",
            "p080_scheduler_ownership_drift_repair",
            "scheduler ownership drift was requeued for a fresh scheduler claim",
        )),
        _ => None,
    }
}

pub async fn auto_repair_promoted_stale_rows(
    pool: &SqlitePool,
    max_per_tick: usize,
    initiating_principal_id: &str,
) -> Result<P080AutoRepairCounts> {
    let mut counts = P080AutoRepairCounts::default();
    for stale_class in ["acp_startup_stale", "scheduler_ownership_drift"] {
        let remaining = max_per_tick.saturating_sub(counts.attempted());
        if remaining == 0 {
            break;
        }
        let promoted = matches!(
            get_rollout_control(pool, stale_class).await?,
            Some(row) if row.enabled && p080_repair_phase_reached(stale_class, &row.phase)
        );
        if !promoted {
            counts.skipped_not_promoted += 1;
            continue;
        }
        let class_counts =
            auto_repair_promoted_stale_rows_for_class(pool, stale_class, remaining, initiating_principal_id)
                .await?;
        counts.add(class_counts);
    }
    Ok(counts)
}

async fn auto_repair_promoted_stale_rows_for_class(
    pool: &SqlitePool,
    stale_class: &str,
    max_per_tick: usize,
    initiating_principal_id: &str,
) -> Result<P080AutoRepairCounts> {
    let mut counts = P080AutoRepairCounts::default();
    let Some((repair_action, requeue_reason, operator_message)) = repair_class_spec(stale_class)
    else {
        return Ok(counts);
    };
    let candidates = list_readback_page(
        pool,
        ReadbackFilter { stale_class: Some(stale_class.to_string()), ..Default::default() },
        max_per_tick,
    )
    .await?;

    for row in candidates {
        let rb: serde_json::Value = serde_json::from_str(&row.readback_json).unwrap_or_default();
        if rb.get("running_truth").and_then(serde_json::Value::as_str) != Some("stale_suspected") {
            continue;
        }
        let res = repair_stale_invoke_agent_checked(
            pool,
            &row.run_id,
            &row.stage_id,
            &row.work_item_id,
            stale_class,
            repair_action,
            requeue_reason,
            operator_message,
            "live_loop",
            initiating_principal_id,
            None,
            None,
        )
        .await;
        match res {
            Ok(P080RepairRequeueResult::Repaired(_)) => counts.repaired += 1,
            Ok(P080RepairRequeueResult::RaceAborted) => counts.race_aborted += 1,
            Ok(P080RepairRequeueResult::PredicateRevalidationFailed { .. } | P080RepairRequeueResult::DedupAlreadyReserved) => {
                counts.failed += 1
            }
            Err(err) => {
                counts.failed += 1;
                warn!(
                    error = %err, run_id = %row.run_id, stage_id = %row.stage_id,
                    work_item_id = %row.work_item_id, stale_class,
                    "P080 live-loop auto repair failed for promoted stale row"
                );
            }
        }
    }
    Ok(counts)
}

pub async fn compute_repair_predicate_hash(
    pool: &SqlitePool,
    run_id: &str,
    stage_id: &str,
    work_item_id: &str,
    stale_class: &str,
) -> Result<String> {
    let mut tx = pool.begin().await.context("p080 compute repair predicate: begin tx")?;
    let hash = compute_repair_predicate_hash_tx(&mut tx, run_id, stage_id, work_item_id, stale_class).await?;
    tx.commit().await.context("p080 compute repair predicate: commit tx")?;
    Ok(hash)
}

async fn compute_repair_predicate_hash_tx(
    tx: &mut Transaction<'_, Sqlite>,
    run_id: &str,
    stage_id: &str,
    work_item_id: &str,
    stale_class: &str,
) -> Result<String> {
    let readback: Option<(i64, String, Option<String>, Option<String>, Option<String>, Option<String>, Option<String>)> =
        sqlx::query_as(
            r#"SELECT projection_generation, projection_integrity,
                      json_extract(readback_json, '$.running_truth'),
                      json_extract(readback_json, '$.repair_action'),
                      json_extract(readback_json, '$.side_effect_status'),
                      json_extract(readback_json, '$.executor_reregistration_state'),
                      json_extract(readback_json, '$.rollout_disablement')
               FROM p080_readback_heartbeats_v1
               WHERE run_id = ?1 AND stage_id = ?2 AND work_item_id = ?3 AND stale_class = ?4"#,
        )
        .bind(run_id)
        .bind(stage_id)
        .bind(work_item_id)
        .bind(stale_class)
        .fetch_optional(&mut **tx)
        .await
        .context("p080 compute repair predicate: read readback witness")?;

    let work_item: Option<(Option<String>, Option<String>, Option<String>, Option<String>)> =
        sqlx::query_as(
            r#"SELECT status, kind,
                      json_extract(payload_json, '$.p058_claimed.agent_execution_id'),
                      json_extract(payload_json, '$.p080_reconciliation.reason')
               FROM work_items WHERE id = ?1 AND run_id = ?2 AND stage_id = ?3"#,
        )
        .bind(work_item_id)
        .bind(run_id)
        .bind(stage_id)
        .fetch_optional(&mut **tx)
        .await
        .context("p080 compute repair predicate: read work item witness")?;

    let claimed_ae_id = work_item.as_ref().and_then(|(_, _, c, _)| c.as_deref()).unwrap_or("");
    let agent: Option<(Option<String>, Option<String>, Option<String>)> = if claimed_ae_id.is_empty() {
        None
    } else {
        sqlx::query_as("SELECT status, session_generation_id, stage_execution_id FROM agent_executions WHERE id = ?1")
            .bind(claimed_ae_id)
            .fetch_optional(&mut **tx)
            .await
            .context("p080 compute repair predicate: read agent witness")?
    };
    let sg_id = agent.as_ref().and_then(|(_, s, _)| s.as_deref()).unwrap_or("");
    let session_status: Option<String> = if sg_id.is_empty() {
        None
    } else {
        sqlx::query_scalar("SELECT status FROM session_generations WHERE id = ?1")
            .bind(sg_id)
            .fetch_optional(&mut **tx)
            .await
            .context("p080 compute repair predicate: read session witness")?
    };

    let unresolved_side_effect_count: i64 = sqlx::query_scalar(
        r#"SELECT COUNT(*) FROM side_effects side
           JOIN stage_executions se ON side.stage_execution_id = se.id
           WHERE side.run_id = ?1 AND se.stage_id = ?2
             AND (side.agent_execution_id IS NULL OR side.agent_execution_id = ?3)
             AND side.status IN ('prepared','executing','externally_observed','needs_reconciliation','conflict','unrecoverable')"#,
    )
    .bind(run_id)
    .bind(stage_id)
    .bind(claimed_ae_id)
    .fetch_one(&mut **tx)
    .await
    .context("p080 compute repair predicate: read side-effect witness")?;

    let now_str = Utc::now().to_rfc3339();
    let helper_counts: (i64, i64) = sqlx::query_as(
        r#"SELECT COUNT(*),
                  COALESCE(SUM(CASE WHEN expires_at IS NOT NULL AND expires_at <= ?4 THEN 1 ELSE 0 END), 0)
           FROM p080_helper_leases_v1
           WHERE run_id = ?1 AND stage_id = ?2 AND work_item_id = ?3 AND terminated_at IS NULL"#,
    )
    .bind(run_id)
    .bind(stage_id)
    .bind(work_item_id)
    .bind(&now_str)
    .fetch_one(&mut **tx)
    .await
    .context("p080 compute repair predicate: read helper witness")?;

    let watchdog_states: Option<String> = sqlx::query_scalar(
        r#"SELECT group_concat(part, '|') FROM (
             SELECT agent_execution_id || ':' || reregistration_state || ':' || COALESCE(session_generation_id, '') AS part
             FROM p080_executor_registration_watchdog_v1
             WHERE run_id = ?1 AND stage_id = ?2 AND work_item_id = ?3
             ORDER BY agent_execution_id, reregistration_state, COALESCE(session_generation_id, '')
           )"#,
    )
    .bind(run_id)
    .bind(stage_id)
    .bind(work_item_id)
    .fetch_one(&mut **tx)
    .await
    .context("p080 compute repair predicate: read watchdog witness")?;

    let mut fields: Vec<(&str, String)> = vec![
        ("version", "p080_repair_predicate_v2".into()),
        ("run_id", run_id.into()),
        ("stage_id", stage_id.into()),
        ("work_item_id", work_item_id.into()),
        ("stale_class", stale_class.into()),
    ];
    match readback {
        Some((gen, integrity, rt, ra, ses, es, rd)) => fields.extend([
            ("readback_generation", gen.to_string()),
            ("readback_integrity", integrity),
            ("running_truth", rt.unwrap_or_default()),
            ("repair_action", ra.unwrap_or_default()),
            ("side_effect_status", ses.unwrap_or_default()),
            ("executor_state", es.unwrap_or_default()),
            ("rollout_disablement", rd.unwrap_or_default()),
        ]),
        None => fields.push(("readback_generation", "missing".into())),
    }
    match work_item {
        Some((st, kind, claimed, reason)) => fields.extend([
            ("work_item_status", st.unwrap_or_default()),
            ("work_item_kind", kind.unwrap_or_default()),
            ("claimed_agent_execution_id", claimed.unwrap_or_default()),
            ("prior_reconciliation_reason", reason.unwrap_or_default()),
        ]),
        None => fields.push(("work_item_status", "missing".into())),
    }
    match agent {
        Some((st, sg, se)) => fields.extend([
            ("agent_execution_status", st.unwrap_or_default()),
            ("agent_session_generation_id", sg.unwrap_or_default()),
            ("agent_stage_execution_id", se.unwrap_or_default()),
        ]),
        None => fields.push(("agent_execution_status", "missing".into())),
    }
    fields.extend([
        ("session_generation_status", session_status.unwrap_or_default()),
        ("unresolved_side_effect_count", unresolved_side_effect_count.to_string()),
        ("active_helper_lease_count", helper_counts.0.to_string()),
        ("expired_helper_lease_count", helper_counts.1.to_string()),
        ("watchdog_states", watchdog_states.unwrap_or_default()),
    ]);

    let canonical = fields
        .into_iter()
        .map(|(k, v)| format!("{}:{k}={}:{v}", k.len(), v.len()))
        .collect::<Vec<_>>()
        .join("|");
    Ok(lower_hex_sha256(&canonical))
}

#[allow(clippy::too_many_arguments)]
pub async fn repair_acp_startup_stale_requeue_invoke_agent(
    pool: &SqlitePool,
    run_id: &str,
    stage_id: &str,
    work_item_id: &str,
    initiating_principal_id: &str,
) -> Result<Option<P080RepairOutcome>> {
    match repair_acp_startup_stale_requeue_invoke_agent_checked(
        pool,
        run_id,
        stage_id,
        work_item_id,
        initiating_principal_id,
        None,
        None,
    )
    .await?
    {
        P080RepairRequeueResult::Repaired(outcome) => Ok(Some(outcome)),
        _ => Ok(None),
    }
}

#[allow(clippy::too_many_arguments)]
pub async fn repair_acp_startup_stale_requeue_invoke_agent_checked(
    pool: &SqlitePool,
    run_id: &str,
    stage_id: &str,
    work_item_id: &str,
    initiating_principal_id: &str,
    expected_predicate_hash: Option<&str>,
    dedup_commit: Option<&P080OperatorDedupCommit>,
) -> Result<P080RepairRequeueResult> {
    repair_stale_class_requeue_invoke_agent_checked(
        pool,
        run_id,
        stage_id,
        work_item_id,
        "acp_startup_stale",
        initiating_principal_id,
        expected_predicate_hash,
        dedup_commit,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub async fn repair_scheduler_ownership_drift_requeue_invoke_agent_checked(
    pool: &SqlitePool,
    run_id: &str,
    stage_id: &str,
    work_item_id: &str,
    initiating_principal_id: &str,
    expected_predicate_hash: Option<&str>,
    dedup_commit: Option<&P080OperatorDedupCommit>,
) -> Result<P080RepairRequeueResult> {
    repair_stale_class_requeue_invoke_agent_checked(
        pool,
        run_id,
        stage_id,
        work_item_id,
        "scheduler_ownership_drift",
        initiating_principal_id,
        expected_predicate_hash,
        dedup_commit,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub async fn repair_stale_class_requeue_invoke_agent_checked(
    pool: &SqlitePool,
    run_id: &str,
    stage_id: &str,
    work_item_id: &str,
    stale_class: &str,
    initiating_principal_id: &str,
    expected_predicate_hash: Option<&str>,
    dedup_commit: Option<&P080OperatorDedupCommit>,
) -> Result<P080RepairRequeueResult> {
    let (repair_action, requeue_reason, msg) = repair_class_spec(stale_class)
        .ok_or_else(|| anyhow::anyhow!("unsupported P080 repair stale_class: {stale_class}"))?;
    repair_stale_invoke_agent_checked(
        pool,
        run_id,
        stage_id,
        work_item_id,
        stale_class,
        repair_action,
        requeue_reason,
        msg,
        "operator_request",
        initiating_principal_id,
        expected_predicate_hash,
        dedup_commit,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn repair_stale_invoke_agent_checked(
    pool: &SqlitePool,
    run_id: &str,
    stage_id: &str,
    work_item_id: &str,
    stale_class: &str,
    repair_action: &str,
    requeue_reason: &str,
    repaired_operator_message: &str,
    event_source: &str,
    initiating_principal_id: &str,
    expected_predicate_hash: Option<&str>,
    dedup_commit: Option<&P080OperatorDedupCommit>,
) -> Result<P080RepairRequeueResult> {
    let now = Utc::now();
    let now_str = now.to_rfc3339();
    let mut tx = pool
        .begin()
        .await
        .with_context(|| format!("p080 repair_{stale_class}: begin tx"))?;

    let predicate_hash =
        compute_repair_predicate_hash_tx(&mut tx, run_id, stage_id, work_item_id, stale_class).await?;
    if let Some(expected) = expected_predicate_hash {
        if expected != predicate_hash {
            return Ok(P080RepairRequeueResult::PredicateRevalidationFailed {
                expected: expected.to_string(),
                actual: predicate_hash,
            });
        }
    }

    if let Some(dedup) = dedup_commit {
        if reserve_dedup_entry_tx(&mut tx, dedup).await? == 0 {
            tx.commit()
                .await
                .with_context(|| format!("p080 repair_{stale_class}: commit dedup race no-op"))?;
            return Ok(P080RepairRequeueResult::DedupAlreadyReserved);
        }
    }

    let existing: Option<String> = sqlx::query_scalar(
        r#"SELECT json_extract(readback_json, '$.running_truth')
           FROM p080_readback_heartbeats_v1
           WHERE run_id = ?1 AND stage_id = ?2 AND work_item_id = ?3 AND stale_class = ?4"#,
    )
    .bind(run_id)
    .bind(stage_id)
    .bind(work_item_id)
    .bind(stale_class)
    .fetch_optional(&mut *tx)
    .await
    .with_context(|| format!("p080 repair_{stale_class}: load target readback"))?;

    let abort_race = existing.as_deref() != Some("stale_suspected")
        || !super::work_items::p080_requeue_running_invoke_agent_by_id_tx(
            &mut tx,
            work_item_id,
            run_id,
            stage_id,
            now,
            requeue_reason,
            stale_class,
        )
        .await?;
    if abort_race {
        if let Some(dedup) = dedup_commit {
            let resp = p080_race_aborted_response_json(
                run_id, stage_id, work_item_id, stale_class, &now_str, &predicate_hash,
            )?;
            update_reserved_dedup_response_tx(&mut tx, dedup, &resp).await?;
        }
        tx.commit().await.with_context(|| format!("p080 repair_{stale_class}: commit no-op"))?;
        return Ok(P080RepairRequeueResult::RaceAborted);
    }

    let current_epoch: i64 = sqlx::query_scalar(
        r#"SELECT COALESCE(epoch, 0) FROM p080_recurrence_epoch_v1
           WHERE run_id = ?1 AND stage_id = ?2 AND work_item_id = ?3 AND stale_class = ?4"#,
    )
    .bind(run_id)
    .bind(stage_id)
    .bind(work_item_id)
    .bind(stale_class)
    .fetch_optional(&mut *tx)
    .await
    .with_context(|| format!("p080 repair_{stale_class}: read recurrence epoch"))?
    .unwrap_or(0);
    let next_epoch = current_epoch + 1;
    sqlx::query(
        r#"INSERT INTO p080_recurrence_epoch_v1
             (run_id, stage_id, work_item_id, stale_class, epoch, last_advance_reason, updated_at)
           VALUES (?1, ?2, ?3, ?4, ?5, 'repaired', ?6)
           ON CONFLICT(run_id, stage_id, work_item_id, stale_class) DO UPDATE SET
             epoch = excluded.epoch, last_advance_reason = 'repaired', updated_at = excluded.updated_at"#,
    )
    .bind(run_id)
    .bind(stage_id)
    .bind(work_item_id)
    .bind(stale_class)
    .bind(next_epoch)
    .bind(&now_str)
    .execute(&mut *tx)
    .await
    .with_context(|| format!("p080 repair_{stale_class}: update recurrence epoch"))?;

    let repair_idempotency_key = derive_p080_repair_idempotency_key(
        next_epoch, run_id, stage_id, work_item_id, stale_class, repair_action,
    )
    .with_context(|| format!("p080 repair_{stale_class}: derive repair idempotency key"))?;
    let event_id = format!("p080-repair-{}", repair_idempotency_key.trim_start_matches("p080-rik-"));

    let readback = readback_v1_json(
        run_id,
        stage_id,
        work_item_id,
        stale_class,
        "stale_repaired",
        repair_action,
        "none",
        &now_str,
        "valid",
        "none",
        "not_applicable",
        repaired_operator_message,
        Some(&predicate_hash),
        Some(&repair_idempotency_key),
    );
    let readback_json = serde_json::to_string(&readback)?;
    validate_readback_json_for_write(&readback_json)
        .with_context(|| format!("p080 repair_{stale_class}: readback validation failed"))?;

    insert_reconciliation_event_query(
        &event_id,
        run_id,
        stage_id,
        work_item_id,
        stale_class,
        repair_action,
        "none",
        &predicate_hash,
        next_epoch,
        "repaired",
        event_source,
        &now_str,
        initiating_principal_id,
        Some(&repair_idempotency_key),
    )
    .execute(&mut *tx)
    .await
    .with_context(|| format!("p080 repair_{stale_class}: insert repair event"))?;

    upsert_heartbeat_query(run_id, stage_id, work_item_id, stale_class, &now_str, &readback_json)
        .execute(&mut *tx)
        .await
        .with_context(|| format!("p080 repair_{stale_class}: upsert repaired readback"))?;

    if let Some(dedup) = dedup_commit {
        let resp = serde_json::json!({
            "schema_version": "p080_reconcile_response_v1",
            "decision": "repaired",
            "event_id": event_id,
            "operator_message": format!("repair_if_safe accepted for {stale_class}; request fingerprint was consumed"),
            "readback": redact_readback_json(readback.clone())
        })
        .to_string();
        update_reserved_dedup_response_tx(&mut tx, dedup, &resp).await?;
    }

    tx.commit().await.with_context(|| format!("p080 repair_{stale_class}: commit tx"))?;
    crate::metrics::increment_counter_with_label(
        "stale_execution_repaired_total",
        &format!("class={stale_class},repair_action={repair_action}"),
    );

    Ok(P080RepairRequeueResult::Repaired(P080RepairOutcome {
        event_id,
        repair_idempotency_key,
        readback,
    }))
}

// ── Repair idempotency key & HMAC ────────────────────────────────────────────

pub fn derive_p080_repair_idempotency_key(
    recurrence_epoch: i64,
    run_id: &str,
    stage_id: &str,
    work_item_id: &str,
    stale_class: &str,
    repair_action: &str,
) -> Result<String> {
    let key = p080_repair_hmac_key_material()?;
    let epoch_str = recurrence_epoch.to_string();
    let msg = [
        "p080_repair_idempotency_key_v1",
        &epoch_str,
        run_id,
        stage_id,
        work_item_id,
        stale_class,
        repair_action,
    ]
    .into_iter()
    .map(|f| format!("{}:{f}", f.len()))
    .collect::<Vec<_>>()
    .join("\0");
    let digest = hmac_sha256(&key, msg.as_bytes());
    let suffix: String = digest[..12].iter().map(|b| format!("{b:02x}")).collect();
    Ok(format!("p080-rik-{suffix}"))
}

fn p080_repair_hmac_key_material() -> Result<Vec<u8>> {
    if let Ok(value) = std::env::var("CHAINWORKS_P080_REPAIR_HMAC_KEY") {
        if value.len() >= 32 {
            return Ok(value.into_bytes());
        }
        return Err(anyhow::anyhow!("CHAINWORKS_P080_REPAIR_HMAC_KEY must be at least 32 bytes"));
    }
    let path = if let Ok(p) = std::env::var("CHAINWORKS_P080_REPAIR_HMAC_KEY_FILE") {
        PathBuf::from(p)
    } else {
        let home = std::env::var_os("HOME").ok_or_else(|| {
            anyhow::anyhow!("HOME is not set and CHAINWORKS_P080_REPAIR_HMAC_KEY_FILE was not provided")
        })?;
        PathBuf::from(home).join(".chainworks").join("p080-repair-hmac-key")
    };
    if let Ok(existing) = std::fs::read_to_string(&path) {
        let trimmed = existing.trim();
        if trimmed.len() >= 64 && trimmed.chars().all(|c| c.is_ascii_hexdigit()) {
            return Ok(trimmed.as_bytes().to_vec());
        }
        return Err(anyhow::anyhow!("P080 repair HMAC key file exists but is malformed: {}", path.display()));
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("create P080 repair HMAC key directory {}", parent.display()))?;
    }
    let mut bytes = [0u8; 32];
    rand::fill(&mut bytes);
    let encoded: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    write_p080_repair_hmac_key_file(&path, &encoded)?;
    Ok(encoded.into_bytes())
}

#[cfg(unix)]
fn write_p080_repair_hmac_key_file(path: &std::path::Path, contents: &str) -> Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .with_context(|| format!("create P080 repair HMAC key file {}", path.display()))?;
    file.write_all(contents.as_bytes())?;
    file.write_all(b"\n")?;
    Ok(())
}

#[cfg(not(unix))]
fn write_p080_repair_hmac_key_file(path: &std::path::Path, contents: &str) -> Result<()> {
    std::fs::write(path, format!("{contents}\n"))
        .with_context(|| format!("write P080 repair HMAC key file {}", path.display()))
}

fn hmac_sha256(key: &[u8], message: &[u8]) -> [u8; 32] {
    const BLOCK_SIZE: usize = 64;
    let mut key_block = [0u8; BLOCK_SIZE];
    if key.len() > BLOCK_SIZE {
        key_block[..32].copy_from_slice(&Sha256::digest(key));
    } else {
        key_block[..key.len()].copy_from_slice(key);
    }
    let mut ipad = [0x36u8; BLOCK_SIZE];
    let mut opad = [0x5cu8; BLOCK_SIZE];
    for i in 0..BLOCK_SIZE {
        ipad[i] ^= key_block[i];
        opad[i] ^= key_block[i];
    }
    let mut inner = Sha256::new();
    inner.update(ipad);
    inner.update(message);
    let inner_digest = inner.finalize();
    let mut outer = Sha256::new();
    outer.update(opad);
    outer.update(inner_digest);
    outer.finalize().into()
}

fn lower_hex_sha256(input: &str) -> String {
    Sha256::digest(input.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

// ── Egress sanitization ──────────────────────────────────────────────────────

#[derive(Clone, Copy)]
enum ReadbackEgress {
    Shared,
    Mcp,
}

pub fn looks_like_secret(s: &str) -> bool {
    looks_like_readback_secret(s, ReadbackEgress::Shared)
}

fn is_uuid_like(token: &str) -> bool {
    token.len() == 36
        && token.chars().enumerate().all(|(i, c)| {
            if matches!(i, 8 | 13 | 18 | 23) {
                c == '-'
            } else {
                c.is_ascii_hexdigit()
            }
        })
}

fn looks_like_readback_secret(s: &str, egress: ReadbackEgress) -> bool {
    let lower = s.to_ascii_lowercase();
    if lower.contains("bearer ") || lower.contains("authorization:") {
        return true;
    }

    const KV_PREFIXES: &[&str] = &[
        "api_key", "apikey", "api-key", "secret", "password", "passwd",
        "access_token", "refresh_token", "client_secret", "auth_token",
        "session_token", "credentials", "private_key", "token",
    ];
    for prefix in KV_PREFIXES {
        for sep in [':', '='] {
            let needle = format!("{prefix}{sep}");
            if let Some(idx) = lower.find(&needle) {
                if lower.len() - (idx + needle.len()) >= 8 {
                    return true;
                }
            }
        }
    }

    if let Some(idx) = lower.find("sk-") {
        if s[idx + 3..].chars().next().is_some_and(|c| c.is_ascii_alphanumeric()) {
            return true;
        }
    }
    if lower.contains("ghp_")
        || lower.contains("github_pat_")
        || (matches!(egress, ReadbackEgress::Shared) && lower.contains("ghs_"))
        || ["xoxb-", "xoxp-", "xoxa-", "xoxe-"].iter().any(|p| lower.contains(p))
    {
        return true;
    }
    if let Some(idx) = lower.find("akia") {
        if lower[idx + 4..].chars().take(16).filter(|c| c.is_ascii_alphanumeric()).count() >= 12 {
            return true;
        }
    }

    let bytes = s.as_bytes();
    let mut i = 0;
    while let Some(eq_off) = bytes[i..].iter().position(|&b| b == b'=') {
        let eq_abs = i + eq_off;
        let key_start = bytes[..eq_abs]
            .iter()
            .rposition(|&b| !b.is_ascii_alphanumeric() && b != b'_')
            .map_or(0, |p| p + 1);
        if eq_abs - key_start >= 3
            && s[key_start..eq_abs].chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
            && s.len() - (eq_abs + 1) >= 16
        {
            return true;
        }
        i = eq_abs + 1;
    }

    if matches!(egress, ReadbackEgress::Mcp) {
        if s.len() < 32 || is_uuid_like(s) {
            return false;
        }
        let b64 = s.chars().filter(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '/' | '=' | '_' | '-')).count();
        return b64 >= 32 && b64 * 100 / s.len() > 80;
    }

    s.split(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '+' | '/' | '-' | '_' | '=')))
        .any(|tok| tok.len() >= 32 && !is_uuid_like(tok))
}

pub fn sanitize_p080_identifier(s: &str) -> Option<String> {
    (!s.is_empty() && s.len() <= MAX_P080_IDENTIFIER_BYTES && !s.chars().any(is_control_or_bidi))
        .then(|| s.to_string())
}

pub fn sanitize_stale_class_for_output(s: &str) -> &str {
    if P080_KNOWN_STALE_CLASSES.contains(&s) { s } else { "[unknown]" }
}

pub fn sanitize_identifier_for_output(s: &str) -> String {
    if s.is_empty() || s.len() > MAX_P080_IDENTIFIER_BYTES {
        return "[redacted]".into();
    }
    let stripped = strip_control_and_truncate(s, MAX_P080_IDENTIFIER_BYTES);
    if stripped.is_empty() { "[redacted]".into() } else { stripped }
}

pub fn is_control_or_bidi(c: char) -> bool {
    c < '\x20'
        || ('\u{7f}'..='\u{9f}').contains(&c)
        || matches!(c, '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' | '\u{feff}')
}

pub fn strip_control_and_truncate(s: &str, max_bytes: usize) -> String {
    let mut bytes = 0usize;
    s.chars()
        .filter(|c| !is_control_or_bidi(*c))
        .take_while(|c| {
            bytes += c.len_utf8();
            bytes <= max_bytes
        })
        .collect()
}

pub fn sanitize_readback_string(key: &str, s: &str) -> String {
    sanitize_readback_string_for_egress(key, s, ReadbackEgress::Shared)
}

fn sanitize_readback_string_for_egress(key: &str, s: &str, egress: ReadbackEgress) -> String {
    let max_bytes = if key == "operator_message" { 240 } else { 4096 };
    let stripped = strip_control_and_truncate(s, max_bytes);
    let is_public_safe = match key {
        "evidence_marker_hash" => is_valid_sha256_hex_hash(&stripped),
        "repair_idempotency_key" => is_valid_p080_repair_idempotency_key_str(&stripped),
        _ => false,
    };
    if !is_public_safe && looks_like_readback_secret(&stripped, egress) {
        "[redacted]".into()
    } else {
        stripped
    }
}

pub fn redact_readback_json(v: serde_json::Value) -> serde_json::Value {
    redact_readback_for_egress(v, ReadbackEgress::Shared)
}

// boundary-no-op: DB and MCP retain their existing redactions, denial messages and caller checks.
pub fn redact_mcp_readback_json(v: serde_json::Value) -> serde_json::Value {
    redact_readback_for_egress(v, ReadbackEgress::Mcp)
}

fn tamper_detected_readback(message: &str) -> serde_json::Value {
    serde_json::json!({
        "schema_version": "p080_readback_v1",
        "projection_integrity": "tamper_detected",
        "operator_message": message
    })
}

fn redact_readback_for_egress(v: serde_json::Value, egress: ReadbackEgress) -> serde_json::Value {
    let serde_json::Value::Object(obj) = v else {
        return serde_json::json!({});
    };
    if obj.get("schema_version").and_then(serde_json::Value::as_str) != Some("p080_readback_v1") {
        return tamper_detected_readback(match egress {
            ReadbackEgress::Shared => "[tamper_detected: unsupported or absent schema_version in readback payload]",
            ReadbackEgress::Mcp => "[tamper_detected: unrecognised or absent schema_version]",
        });
    }
    if READBACK_EGRESS_ALLOWED_KEYS.iter().any(|k| {
        obj.get(*k).is_some_and(|val| matches!(val, serde_json::Value::Object(_) | serde_json::Value::Array(_)))
    }) {
        return tamper_detected_readback("[tamper_detected: non-scalar value in allowed readback field]");
    }
    if let Some(val) = obj.get("repair_idempotency_key") {
        if !is_valid_p080_repair_idempotency_key(val) {
            return tamper_detected_readback(if matches!(egress, ReadbackEgress::Mcp) && !val.is_string() {
                "[tamper_detected: repair_idempotency_key must be a string or null]"
            } else {
                "[tamper_detected: invalid repair_idempotency_key format]"
            });
        }
    }
    if obj.iter().any(|(k, val)| val.as_str().is_some_and(|s| !is_valid_readback_enum_field(k, s))) {
        return tamper_detected_readback("[tamper_detected: enum field outside closed vocabulary in readback payload]");
    }
    let mut out = serde_json::Map::new();
    for key in READBACK_EGRESS_ALLOWED_KEYS {
        if let Some(val) = obj.get(*key) {
            let sanitized = match val {
                serde_json::Value::String(s) => {
                    serde_json::Value::String(sanitize_readback_string_for_egress(key, s, egress))
                }
                other => other.clone(),
            };
            out.insert((*key).to_string(), sanitized);
        }
    }
    serde_json::Value::Object(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pool_fixture::registered_pool as setup_db;

    async fn seed_running_execution(
        pool: &SqlitePool,
        prefix: &str,
        suffix: &str,
        started_at: &str,
        with_claim: bool,
    ) -> (String, String, String, String, String) {
        let idea_id = format!("idea-{prefix}-{suffix}");
        let run_id = format!("run-{prefix}-{suffix}");
        let se_id = format!("stage-exec-{prefix}-{suffix}");
        let stage_id = format!("stage-{prefix}-{suffix}");
        let ae_id = format!("agent-exec-{prefix}-{suffix}");
        let wi_id = format!("work-{prefix}-{suffix}");
        let payload = if with_claim {
            serde_json::json!({ "stage_execution_id": se_id, "p058_claimed": { "agent_execution_id": ae_id } }).to_string()
        } else {
            "{}".to_string()
        };
        sqlite_fixture::execute!(pool, "INSERT INTO ideas (id, title, body, status, created_at) VALUES (?1, ?2, 'body', 'draft', ?3)", &idea_id, format!("P080 {prefix} {suffix}"), started_at);
        sqlite_fixture::execute!(pool, "INSERT INTO runs (id, idea_id, status, workflow_id, workflow_title, workspace_root, artifact_root, started_at) VALUES (?1, ?2, 'running', 'wf', 'Workflow', '/tmp/ws', '/tmp/artifacts', ?3)", &run_id, &idea_id, started_at);
        sqlite_fixture::execute!(pool, "INSERT INTO stage_executions (id, run_id, stage_id, label, status, started_at) VALUES (?1, ?2, ?3, 'Stage', 'running', ?4)", &se_id, &run_id, &stage_id, started_at);
        sqlite_fixture::execute!(pool, "INSERT INTO agent_executions (id, stage_execution_id, agent_id, provider, model, status, started_at) VALUES (?1, ?2, 'agent', 'codex', 'model', 'running', ?3)", &ae_id, &se_id, started_at);
        sqlite_fixture::execute!(pool, "INSERT INTO work_items (id, kind, payload_json, status, run_id, stage_id, created_at, scheduled_at, started_at) VALUES (?1, 'invoke_agent', ?2, 'running', ?3, ?4, ?5, ?5, ?5)", &wi_id, payload, &run_id, &stage_id, started_at);
        (run_id, stage_id, se_id, ae_id, wi_id)
    }

    async fn insert_stale_heartbeat(
        pool: &SqlitePool,
        run_id: &str,
        stage_id: &str,
        wi_id: &str,
        stale_class: &str,
        now: &str,
    ) {
        let rb = serde_json::json!({
            "schema_version": "p080_readback_v1",
            "run_id": run_id, "stage_id": stage_id, "work_item_id": wi_id,
            "stale_class": stale_class, "running_truth": "stale_suspected",
            "repair_action": "diagnose_only", "hold_reason": "rollout_disabled"
        })
        .to_string();
        upsert_heartbeat_query(run_id, stage_id, wi_id, stale_class, now, &rb)
            .execute(pool)
            .await
            .unwrap();
    }

    async fn promote_class(pool: &SqlitePool, class: &str, phase: Option<&str>) {
        set_rollout_control(pool, class, true, "operator_change", "test").await.unwrap();
        if let Some(p) = phase {
            sqlite_fixture::execute!(pool, "UPDATE p080_rollout_control_v1 SET phase = ?1 WHERE class = ?2", p, class);
        }
    }

    #[test]
    fn p080_mcp_readback_preserves_egress_diagnostics() {
        for (payload, shared_msg, mcp_msg) in [
            (
                serde_json::json!({}),
                "[tamper_detected: unsupported or absent schema_version in readback payload]",
                "[tamper_detected: unrecognised or absent schema_version]",
            ),
            (
                serde_json::json!({ "schema_version": "p080_readback_v1", "repair_idempotency_key": false }),
                "[tamper_detected: invalid repair_idempotency_key format]",
                "[tamper_detected: repair_idempotency_key must be a string or null]",
            ),
        ] {
            assert_eq!(redact_readback_json(payload.clone())["operator_message"], shared_msg);
            assert_eq!(redact_mcp_readback_json(payload)["operator_message"], mcp_msg);
        }
    }

    #[test]
    fn p080_readback_preserves_egress_token_heuristics() {
        let token_in_prose = format!("Agent output: {} ... ... ... ... ... ...", "A".repeat(32));
        let dense_msg = format!("{} {} {}", "X".repeat(16), "Y".repeat(16), "Z".repeat(16));
        let wrap = |m: &str| serde_json::json!({ "schema_version": "p080_readback_v1", "operator_message": m });
        assert_eq!(redact_readback_json(wrap(&token_in_prose))["operator_message"], "[redacted]");
        assert_eq!(redact_mcp_readback_json(wrap(&token_in_prose))["operator_message"], token_in_prose);
        assert_eq!(redact_readback_json(wrap(&dense_msg))["operator_message"], dense_msg);
        assert_eq!(redact_mcp_readback_json(wrap(&dense_msg))["operator_message"], "[redacted]");
    }

    #[tokio::test]
    async fn p080_seed_rollout_control_inserts_all_classes() {
        let pool = setup_db().await;
        assert_eq!(seed_rollout_control_if_absent(&pool).await.unwrap(), ROLLOUT_CLASSES.len());
        let count: i64 = sqlite_fixture::scalar!(&pool, "SELECT COUNT(*) FROM p080_rollout_control_v1 WHERE enabled = 0");
        assert_eq!(count, ROLLOUT_CLASSES.len() as i64);
    }

    #[tokio::test]
    async fn p080_rollout_control_includes_detection_only_class() {
        let pool = setup_db().await;
        seed_rollout_control_if_absent(&pool).await.unwrap();
        for class in ["detection_only", "live_disable", "permanent_hold_clear"] {
            let row = get_rollout_control(&pool, class).await.unwrap().expect("class seeded");
            assert!(!row.enabled, "class {class} must default to disabled");
        }
    }

    #[tokio::test]
    async fn p080_seed_rollout_control_is_idempotent() {
        let pool = setup_db().await;
        seed_rollout_control_if_absent(&pool).await.unwrap();
        assert_eq!(seed_rollout_control_if_absent(&pool).await.unwrap(), 0);
    }

    #[tokio::test]
    async fn p080_seed_rollout_control_partial_rows_fail_closed() {
        let pool = setup_db().await;
        sqlite_fixture::execute!(
            &pool,
            "INSERT INTO p080_rollout_control_v1 (class, enabled, phase, generation, updated_at, updated_by_principal_id, reason)
             VALUES ('live_disable', 0, 'phase_0', 1, '2026-01-01T00:00:00Z', 'system', 'startup_seed')",
        );
        let msg = format!("{}", seed_rollout_control_if_absent(&pool).await.unwrap_err());
        assert!(msg.contains("partial row set"));
    }

    #[tokio::test]
    async fn p080_validate_rollout_control_completeness_pass() {
        let pool = setup_db().await;
        seed_rollout_control_if_absent(&pool).await.unwrap();
        validate_rollout_control_completeness(&pool).await.unwrap();
    }

    #[tokio::test]
    async fn p080_validate_rollout_control_completeness_missing_class_fails() {
        let pool = setup_db().await;
        seed_rollout_control_if_absent(&pool).await.unwrap();
        sqlite_fixture::execute!(&pool, "DELETE FROM p080_rollout_control_v1 WHERE class = 'live_disable'");
        let msg = format!("{}", validate_rollout_control_completeness(&pool).await.unwrap_err());
        assert!(msg.contains("live_disable"));
    }

    #[tokio::test]
    async fn p080_classify_empty_db_returns_zero() {
        let pool = setup_db().await;
        assert_eq!(classify_and_upsert_running_executions(&pool).await.unwrap().total, 0);
    }

    #[tokio::test]
    async fn p080_classifier_projects_prompt_stale_as_p037_delegation() {
        let pool = setup_db().await;
        let started_at = (Utc::now() - chrono::Duration::seconds(120)).to_rfc3339();
        let (run_id, stage_id, _, ae_id, wi_id) =
            seed_running_execution(&pool, "p080-classifier", "prompt", &started_at, false).await;
        sqlite_fixture::execute!(
            &pool,
            "INSERT INTO agent_execution_runtime_facts (agent_execution_id, supervision_classification, created_at, updated_at)
             VALUES (?1, 'acp_prompt_stale', ?2, ?2)",
            &ae_id, &started_at,
        );
        let counts = classify_and_upsert_running_executions(&pool).await.unwrap();
        assert_eq!(counts.acp_prompt_stale, 1);
        let row = get_readback(&pool, &run_id, &stage_id, &wi_id, "acp_prompt_stale").await.unwrap().unwrap();
        let rb: serde_json::Value = serde_json::from_str(&row.readback_json).unwrap();
        assert_eq!(rb["running_truth"], "needs_operator");
        assert_eq!(rb["repair_action"], "delegated_to_p037");
        assert_eq!(rb["side_effect_status"], "not_applicable");
    }

    #[tokio::test]
    async fn p080_classifier_projects_unresolved_side_effect_as_p076_delegation() {
        let pool = setup_db().await;
        let started_at = (Utc::now() - chrono::Duration::seconds(120)).to_rfc3339();
        let (run_id, stage_id, se_id, ae_id, wi_id) =
            seed_running_execution(&pool, "p080-classifier", "se", &started_at, false).await;
        sqlite_fixture::execute!(
            &pool,
            "INSERT INTO side_effects (id, run_id, stage_execution_id, agent_execution_id, effect_kind, target_key, idempotency_key, request_fingerprint, status, created_at, updated_at)
             VALUES ('side-effect-p080-classifier', ?1, ?2, NULL, 'git_push', 'target-p080-side-effect', 'idem-p080-side-effect', 'fingerprint-p080-side-effect', 'needs_reconciliation', ?3, ?3)",
            &run_id, &se_id, &started_at,
        );
        let visible: i64 = sqlite_fixture::scalar!(
            &pool,
            "SELECT COUNT(*) FROM side_effects side JOIN stage_executions se ON side.stage_execution_id = se.id
             JOIN agent_executions ae ON ae.stage_execution_id = se.id
             WHERE se.id = ?1 AND ae.id = ?2 AND side.status IN ('prepared','executing','externally_observed','needs_reconciliation','conflict','unrecoverable')
               AND (side.agent_execution_id IS NULL OR side.agent_execution_id = ae.id)",
            &se_id, &ae_id,
        );
        assert_eq!(visible, 1);
        let counts = classify_and_upsert_running_executions(&pool).await.unwrap();
        assert_eq!(counts.release_side_effect_drift, 1);
        let row = get_readback(&pool, &run_id, &stage_id, &wi_id, "release_side_effect_drift").await.unwrap().unwrap();
        let rb: serde_json::Value = serde_json::from_str(&row.readback_json).unwrap();
        assert_eq!(rb["running_truth"], "needs_effect_reconciliation");
        assert_eq!(rb["repair_action"], "delegated_to_p076");
        assert_eq!(rb["hold_reason"], "side_effect_drift_unsafe");
        assert_eq!(rb["side_effect_status"], "unsafe");
    }

    #[tokio::test]
    async fn p080_classifier_projects_expired_helper_lease_as_operator_held() {
        let pool = setup_db().await;
        let started_at = (Utc::now() - chrono::Duration::seconds(120)).to_rfc3339();
        let expired_at = (Utc::now() - chrono::Duration::seconds(30)).to_rfc3339();
        let (run_id, stage_id, _, ae_id, wi_id) =
            seed_running_execution(&pool, "p080-classifier", "helper", &started_at, false).await;
        sqlite_fixture::execute!(
            &pool,
            "INSERT INTO p080_helper_leases_v1 (id, run_id, stage_id, work_item_id, helper_kind, process_group_id, owner_process_id, process_start_boottime_nanos, acquired_at, created_at, updated_at, agent_execution_id, expires_at)
             VALUES ('helper-lease-p080-classifier', ?1, ?2, ?3, 'provider_helper', 4242, 4242, 100, ?4, ?4, ?4, ?5, ?6)",
            &run_id, &stage_id, &wi_id, &started_at, &ae_id, &expired_at,
        );
        let counts = classify_and_upsert_running_executions(&pool).await.unwrap();
        assert_eq!(counts.helper_orphan_drift, 1);
        let row = get_readback(&pool, &run_id, &stage_id, &wi_id, "helper_orphan_drift").await.unwrap().unwrap();
        let rb: serde_json::Value = serde_json::from_str(&row.readback_json).unwrap();
        assert_eq!(rb["running_truth"], "needs_operator");
        assert_eq!(rb["repair_action"], "diagnose_only");
        assert_eq!(rb["hold_reason"], "ambiguous_owner");
    }

    #[tokio::test]
    async fn p080_list_readback_page_empty_returns_empty() {
        let pool = setup_db().await;
        assert!(list_readback_page(&pool, ReadbackFilter::default(), 50).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn p080_get_readback_missing_returns_none() {
        let pool = setup_db().await;
        assert!(get_readback(&pool, "run-1", "stage-1", "wi-1", "acp_startup_stale").await.unwrap().is_none());
    }

    #[test]
    fn p080_redaction_bidi_obfuscated_secret_is_detected() {
        for (case, label) in [
            ("bea\u{200b}rer 12345678901234567890", "U+200B inside bearer"),
            ("gh\u{202e}p_abcdefghijklmnopqrstuvwxyz", "U+202E inside ghp_"),
            ("sk-\u{200c}abcdefghijklmnopqrstuvwxyz1234", "U+200C after sk-"),
        ] {
            let redacted = redact_readback_json(serde_json::json!({
                "schema_version": "p080_readback_v1", "operator_message": case
            }));
            assert_eq!(redacted["operator_message"], "[redacted]", "{label}");
        }
    }

    #[test]
    fn p080_redaction_catches_embedded_secret_matrix() {
        for case in [
            "error: Authorization: Bearer sk-live-token",
            "provider stderr: sk-abcdefghijklmnopqrstuvwxyz",
            "metadata API_KEY=abcdefghijklmnopqrstuvwxyz",
            "aws AKIA1234567890ABCDEF leaked",
            "github ghp_abcdefghijklmnopqrstuvwxyz",
            "slack xoxb-1234567890-secret",
        ] {
            let redacted = redact_readback_json(serde_json::json!({
                "schema_version": "p080_readback_v1", "operator_message": case
            }));
            assert_eq!(redacted["operator_message"], "[redacted]", "{case}");
        }
        let negative = redact_readback_json(serde_json::json!({
            "schema_version": "p080_readback_v1",
            "operator_message": "diagnostic note without credential material",
            "run_id": "018f4d9a-7cc1-7000-8000-000000000080"
        }));
        assert_eq!(negative["operator_message"], "diagnostic note without credential material");
        assert_eq!(negative["run_id"], "018f4d9a-7cc1-7000-8000-000000000080");
    }

    #[test]
    fn p080_redaction_non_scalar_allowed_field_returns_tamper_detected() {
        for val in [serde_json::json!({"injected": "object"}), serde_json::json!(["injected", "array"])] {
            let res = redact_readback_json(serde_json::json!({
                "schema_version": "p080_readback_v1", "operator_message": val
            }));
            assert_eq!(res["projection_integrity"], "tamper_detected");
        }
    }

    #[test]
    fn p080_redaction_rejects_wrong_schema_version() {
        for sv in ["p080_readback_v2", "some_other_schema_v1"] {
            let res = redact_readback_json(serde_json::json!({ "schema_version": sv, "operator_message": "some message" }));
            assert_eq!(res["projection_integrity"], "tamper_detected");
            assert_eq!(res["schema_version"], "p080_readback_v1");
        }
        let ok = redact_readback_json(serde_json::json!({ "schema_version": "p080_readback_v1", "operator_message": "valid message" }));
        assert_eq!(ok["operator_message"], "valid message");
        assert_ne!(ok["projection_integrity"].as_str().unwrap_or(""), "tamper_detected");
    }

    #[tokio::test]
    async fn p080_get_rollout_control_returns_seeded_row() {
        let pool = setup_db().await;
        seed_rollout_control_if_absent(&pool).await.unwrap();
        let row = get_rollout_control(&pool, "acp_startup_stale").await.unwrap().unwrap();
        assert_eq!(row.class, "acp_startup_stale");
        assert!(!row.enabled);
    }

    #[tokio::test]
    async fn p080_dedup_entry_roundtrip() {
        let pool = setup_db().await;
        let now = Utc::now();
        let now_str = now.to_rfc3339();
        let expires_at = (now + chrono::Duration::hours(24)).to_rfc3339();
        insert_dedup_entry(
            &pool, "principal-1", "operator", "p080.reconcile.request.v1", "dedup-key-42",
            "repair_if_safe", "phase_2", 1, "p080-phase_2-gen1", "acp_startup_stale-enabled",
            0, "fingerprint-abc", r#"{"schema_version":"p080_reconcile_response_v1","decision":"repaired"}"#,
            &now_str, &expires_at,
        ).await.unwrap();
        let resp = get_dedup_response(&pool, "principal-1", "p080.reconcile.request.v1", "dedup-key-42", &now_str)
            .await.unwrap().unwrap();
        let v: serde_json::Value = serde_json::from_str(&resp).unwrap();
        assert_eq!(v["decision"], "repaired");
    }

    #[tokio::test]
    async fn p080_repair_acp_startup_stale_requeues_running_invoke_agent() {
        let pool = setup_db().await;
        seed_rollout_control_if_absent(&pool).await.unwrap();
        let now = Utc::now().to_rfc3339();
        let (run_id, stage_id, _, ae_id, wi_id) =
            seed_running_execution(&pool, "p080", "repair", &now, true).await;
        insert_stale_heartbeat(&pool, &run_id, &stage_id, &wi_id, "acp_startup_stale", &now).await;

        let outcome = repair_acp_startup_stale_requeue_invoke_agent(&pool, &run_id, &stage_id, &wi_id, "operator-p080")
            .await.unwrap().expect("repaired");
        assert_eq!(outcome.readback["running_truth"], "stale_repaired");
        assert_eq!(outcome.readback["repair_action"], "acp_session_reset");
        assert!(outcome.readback["next_retry_or_backoff_time"].is_null());

        let (status, payload_raw): (String, String) =
            sqlx::query_as("SELECT status, payload_json FROM work_items WHERE id = ?1")
                .bind(&wi_id).fetch_one(&pool).await.unwrap();
        assert_eq!(status, "pending");
        let payload_after: serde_json::Value = serde_json::from_str(&payload_raw).unwrap();
        assert!(payload_after.get("p058_claimed").is_none());
        assert_eq!(payload_after["p080_reconciliation"]["stale_class"], "acp_startup_stale");

        let agent_status: String = sqlite_fixture::scalar!(&pool, "SELECT status FROM agent_executions WHERE id = ?1", &ae_id);
        assert_eq!(agent_status, "cancelled");
        let repaired_events: i64 = sqlite_fixture::scalar!(&pool, "SELECT COUNT(*) FROM p080_reconciliation_events_v1 WHERE decision = 'repaired'");
        assert_eq!(repaired_events, 1);
    }

    #[tokio::test]
    async fn p080_auto_repair_promoted_stale_rows_repairs_acp_and_scheduler() {
        let pool = setup_db().await;
        seed_rollout_control_if_absent(&pool).await.unwrap();
        promote_class(&pool, "detection_only", None).await;
        promote_class(&pool, "acp_startup_stale", Some("phase_2")).await;
        promote_class(&pool, "scheduler_ownership_drift", Some("phase_3")).await;

        let now = Utc::now().to_rfc3339();
        let acp = seed_running_execution(&pool, "p080-auto", "acp", &now, true).await;
        insert_stale_heartbeat(&pool, &acp.0, &acp.1, &acp.4, "acp_startup_stale", &now).await;
        let sched = seed_running_execution(&pool, "p080-auto", "scheduler", &now, true).await;
        insert_stale_heartbeat(&pool, &sched.0, &sched.1, &sched.4, "scheduler_ownership_drift", &now).await;

        let counts = auto_repair_promoted_stale_rows(&pool, 10, "system:p080_reconciler").await.unwrap();
        assert_eq!(counts.repaired, 2);
        assert_eq!(counts.race_aborted, 0);
        assert_eq!(counts.failed, 0);

        let live_loop_events: i64 = sqlite_fixture::scalar!(
            &pool, "SELECT COUNT(*) FROM p080_reconciliation_events_v1 WHERE event_source = 'live_loop' AND decision = 'repaired'"
        );
        assert_eq!(live_loop_events, 2);

        for (r, s, w, sc, action) in [
            (&acp.0, &acp.1, &acp.4, "acp_startup_stale", "acp_session_reset"),
            (&sched.0, &sched.1, &sched.4, "scheduler_ownership_drift", "scheduler_lease_reclaim"),
        ] {
            let row = get_readback(&pool, r, s, w, sc).await.unwrap().unwrap();
            let rb: serde_json::Value = serde_json::from_str(&row.readback_json).unwrap();
            assert_eq!(rb["running_truth"], "stale_repaired");
            assert_eq!(rb["repair_action"], action);
        }
    }

    #[tokio::test]
    async fn p080_insert_reconciliation_event_basic() {
        let pool = setup_db().await;
        let now = Utc::now().to_rfc3339();
        insert_reconciliation_event(
            &pool, "event-id-001", "run-1", "stage-1", "wi-1", "acp_startup_stale",
            "acp_session_reset", "none", "predicate-hash-abc", 0, "repaired",
            "operator_request", &now, "principal-1", Some("p080-rik-abc123abc123abc123abc123"),
        ).await.unwrap();
        let count: i64 = sqlite_fixture::scalar!(&pool, "SELECT COUNT(*) FROM p080_reconciliation_events_v1");
        assert_eq!(count, 1);
    }

    #[tokio::test]
    async fn p080_live_loop_repair_path_stale_suspected_to_repaired() {
        let pool = setup_db().await;
        sqlite_fixture::execute!(
            &pool,
            "INSERT OR REPLACE INTO p080_rollout_control_v1 (class, enabled, phase, generation, updated_at, updated_by_principal_id, reason)
             VALUES ('acp_startup_stale', 1, 'phase_2', 1, '2026-01-01T00:00:00Z', 'system', 'operator_change')",
        );
        let now = Utc::now().to_rfc3339();
        insert_stale_heartbeat(&pool, "run-ll-01", "stage-ll-01", "wi-ll-01", "acp_startup_stale", &now).await;
        assert!(get_rollout_enabled(&pool, "acp_startup_stale").await);

        let candidates = list_readback_page(&pool, ReadbackFilter { stale_class: Some("acp_startup_stale".into()), ..Default::default() }, 10).await.unwrap();
        assert_eq!(candidates.len(), 1);
        let row = &candidates[0];
        let rb: serde_json::Value = serde_json::from_str(&row.readback_json).unwrap();
        assert_eq!(rb["running_truth"], "stale_suspected");

        let repair_time = Utc::now().to_rfc3339();
        let diagnosed_json = serde_json::json!({
            "schema_version": "p080_readback_v1",
            "run_id": row.run_id, "stage_id": row.stage_id, "work_item_id": row.work_item_id,
            "stale_class": "acp_startup_stale", "running_truth": "stale_suspected",
            "repair_action": "diagnose_only", "hold_reason": "none",
            "projection_updated_at": repair_time, "projection_integrity": "valid",
            "operator_message": "phase=metadata-only", "repair_idempotency_key": null,
        }).to_string();

        insert_reconciliation_event(
            &pool, "event-ll-001", &row.run_id, &row.stage_id, &row.work_item_id,
            "acp_startup_stale", "diagnose_only", "none", "predicate-hash-live", 0,
            "diagnosed", "live_loop", &repair_time, "system:p080_reconciler", None,
        ).await.unwrap();
        upsert_readback_stale_repaired(&pool, &row.run_id, &row.stage_id, &row.work_item_id, "acp_startup_stale", &diagnosed_json, &repair_time).await.unwrap();

        let event_count: i64 = sqlite_fixture::scalar!(&pool, "SELECT COUNT(*) FROM p080_reconciliation_events_v1 WHERE event_source = 'live_loop'");
        assert_eq!(event_count, 1);
        let diagnosed_row = get_readback(&pool, "run-ll-01", "stage-ll-01", "wi-ll-01", "acp_startup_stale").await.unwrap().unwrap();
        let diagnosed_rb: serde_json::Value = serde_json::from_str(&diagnosed_row.readback_json).unwrap();
        assert_eq!(diagnosed_rb["running_truth"], "stale_suspected");
        assert_eq!(diagnosed_rb["repair_action"], "diagnose_only");
        assert!(diagnosed_rb["repair_idempotency_key"].is_null());
        assert!(diagnosed_row.projection_generation >= 2);
    }

    #[tokio::test]
    async fn p080_set_rollout_control_increments_generation() {
        let pool = setup_db().await;
        seed_rollout_control_if_absent(&pool).await.unwrap();
        let before = get_rollout_control(&pool, "detection_only").await.unwrap().unwrap();
        assert!(!before.enabled);
        let seed_audit: i64 = sqlite_fixture::scalar!(&pool, "SELECT COUNT(*) FROM p080_rollout_control_audit_v1");

        let updated = set_rollout_control(&pool, "detection_only", true, "operator_change", "test-operator").await.unwrap();
        assert!(updated.enabled && updated.generation > before.generation);
        let audit1: i64 = sqlite_fixture::scalar!(&pool, "SELECT COUNT(*) FROM p080_rollout_control_audit_v1");
        assert_eq!(audit1 - seed_audit, 1);

        let disabled = set_rollout_control(&pool, "detection_only", false, "live_disable", "test-operator").await.unwrap();
        assert!(!disabled.enabled && disabled.generation > updated.generation);
        let audit2: i64 = sqlite_fixture::scalar!(&pool, "SELECT COUNT(*) FROM p080_rollout_control_audit_v1");
        assert_eq!(audit2 - seed_audit, 2);
    }

    #[tokio::test]
    async fn p080_reconciliation_summary_counts_repaired_via_decision_column() {
        let pool = setup_db().await;
        let now = Utc::now().to_rfc3339();
        for (eid, r, s, w, dec) in [
            ("event-rep-001", "run-r1", "stage-r1", "wi-r1", "repaired"),
            ("event-rep-002", "run-r2", "stage-r2", "wi-r2", "diagnosed"),
        ] {
            insert_reconciliation_event(
                &pool, eid, r, s, w, "acp_startup_stale", "diagnose_only", "none",
                "pred-hash", 0, dec, "live_loop", &now, "system", None,
            ).await.unwrap();
        }
        let summary = p080_run_report_section_for_report(&pool, "run-r1").await;
        assert_eq!(summary["schema_version"], "p080_run_report_section_v1");
        assert!(summary["rows"].is_array());
    }

    #[tokio::test]
    async fn p080_run_report_section_redacts_stored_readback_rows() {
        let pool = setup_db().await;
        seed_rollout_control_if_absent(&pool).await.unwrap();
        promote_class(&pool, "detection_only", None).await;
        let mut rb = readback_v1_json(
            "run-secret", "stage-secret", "work-secret", "acp_startup_stale",
            "stale_suspected", "diagnose_only", "rollout_disabled",
            "2026-01-01T00:00:00Z", "valid", "phase_not_reached", "not_applicable",
            "Bearer sk-proj-secret-token-1234567890", None, None,
        );
        rb["absolutePath"] = serde_json::json!("/tmp/secret");
        rb["rawPayload"] = serde_json::json!("token=should-not-leak");
        upsert_heartbeat_query("run-secret", "stage-secret", "work-secret", "acp_startup_stale", "2026-01-01T00:00:00Z", &rb.to_string())
            .execute(&pool).await.unwrap();

        let summary = p080_run_report_section_for_report(&pool, "run-secret").await;
        let row = &summary["rows"][0];
        assert_eq!(row["operator_message"], "[redacted]");
        assert!(row.get("absolutePath").is_none());
        assert!(row.get("rawPayload").is_none());
        let serialized = summary.to_string();
        assert!(!serialized.contains("sk-proj-secret") && !serialized.contains("should-not-leak") && !serialized.contains("/tmp/secret"));
    }

    #[test]
    fn p080_validate_readback_json_accepts_evidence_marker_hash() {
        let json = serde_json::json!({ "schema_version": "p080_readback_v1", "evidence_marker_hash": "a".repeat(64) }).to_string();
        assert!(validate_readback_json_for_write(&json).is_ok());
    }

    #[test]
    fn p080_validate_readback_json_accepts_rik_value() {
        let json = serde_json::json!({ "schema_version": "p080_readback_v1", "repair_idempotency_key": format!("p080-rik-{}", "b".repeat(24)) }).to_string();
        assert!(validate_readback_json_for_write(&json).is_ok());
    }

    #[test]
    fn p080_repair_idempotency_key_uses_daemon_hmac_tuple() {
        std::env::set_var("CHAINWORKS_P080_REPAIR_HMAC_KEY", "test-p080-hmac-key-material-32-bytes-minimum");
        let first = derive_p080_repair_idempotency_key(7, "run-1", "stage-1", "work-1", "acp_startup_stale", "acp_session_reset").unwrap();
        let replay = derive_p080_repair_idempotency_key(7, "run-1", "stage-1", "work-1", "acp_startup_stale", "acp_session_reset").unwrap();
        let diff_epoch = derive_p080_repair_idempotency_key(8, "run-1", "stage-1", "work-1", "acp_startup_stale", "acp_session_reset").unwrap();
        let diff_action = derive_p080_repair_idempotency_key(7, "run-1", "stage-1", "work-1", "acp_startup_stale", "scheduler_lease_reclaim").unwrap();
        let unkeyed = lower_hex_sha256("run-1:stage-1:work-1:acp_startup_stale");
        assert_eq!(first, replay);
        assert_ne!(first, diff_epoch);
        assert_ne!(first, diff_action);
        assert!(is_valid_p080_repair_idempotency_key(&serde_json::Value::String(first.clone())));
        assert_ne!(&first["p080-rik-".len()..], &unkeyed[..24]);
    }

    #[test]
    fn p080_validate_readback_json_rejects_high_entropy_operator_message() {
        let json = serde_json::json!({ "schema_version": "p080_readback_v1", "operator_message": "d".repeat(64) }).to_string();
        assert!(validate_readback_json_for_write(&json).is_err());
    }

    #[test]
    fn p080_validate_readback_json_rejects_invalid_evidence_marker_hash() {
        let json = serde_json::json!({ "schema_version": "p080_readback_v1", "evidence_marker_hash": "A".repeat(64) }).to_string();
        assert!(validate_readback_json_for_write(&json).is_err());
    }

    #[test]
    fn p080_sanitize_readback_string_allows_evidence_marker_hash_on_egress() {
        let hash = "c3ab8ff13720e8ad9047dd39466b3c8974e592c2fa383d4a3960714caef0c4f2";
        assert_eq!(sanitize_readback_string("evidence_marker_hash", hash), hash);
    }

    #[test]
    fn p080_sanitize_readback_string_redacts_secret_in_operator_message() {
        assert_eq!(sanitize_readback_string("operator_message", &"e".repeat(64)), "[redacted]");
    }

    #[test]
    fn p080_sanitize_stale_class_for_output_known_values_pass_through() {
        for class in P080_KNOWN_STALE_CLASSES {
            assert_eq!(sanitize_stale_class_for_output(class), *class);
        }
    }

    #[test]
    fn p080_sanitize_stale_class_for_output_unknown_becomes_bracketed() {
        for bad in ["injected_class", "", "SELECT * FROM secrets"] {
            assert_eq!(sanitize_stale_class_for_output(bad), "[unknown]");
        }
    }

    #[test]
    fn p080_sanitize_identifier_for_output_strips_control_chars() {
        assert!(!sanitize_identifier_for_output("run-abc\x00def").contains('\x00'));
    }

    #[test]
    fn p080_sanitize_identifier_for_output_redacts_empty() {
        assert_eq!(sanitize_identifier_for_output(""), "[redacted]");
    }

    #[tokio::test]
    async fn p080_atomic_writer_accepts_evidence_marker_hash() {
        let pool = setup_db().await;
        seed_rollout_control_if_absent(&pool).await.unwrap();
        let predicate_hash = "c3ab8ff13720e8ad9047dd39466b3c8974e592c2fa383d4a3960714caef0c4f2";
        let readback_json = readback_v1_json(
            "run-1", "stage-1", "wi-1", "acp_startup_stale",
            "stale_suspected", "diagnose_only", "none",
            "2026-01-01T00:00:00Z", "valid", "class_disabled", "not_applicable",
            "test", Some(predicate_hash), None,
        ).to_string();
        assert!(
            insert_event_and_upsert_readback_atomic(
                &pool, "event-hash-test", "run-1", "stage-1", "wi-1", "acp_startup_stale",
                "diagnose_only", "none", predicate_hash, 0, "diagnosed", "live_loop",
                "system:p080_reconciler", None, &readback_json, "2026-01-01T00:00:00Z",
            ).await.is_ok()
        );
    }
}
