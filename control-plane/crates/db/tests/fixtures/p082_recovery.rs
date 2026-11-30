use chrono::Utc;
use db::repos::{command_journal, startup_repairs};
use domain::{ids::RunId, recovery_matrix};

#[path = "registered_pool.rs"]
mod pool_fixture;
pub(super) use pool_fixture::registered_pool as setup_db;

/// Inserts a minimal idea + run row so stage_executions FKs are satisfied.
pub(super) async fn insert_test_run(pool: &sqlx::SqlitePool, run_id: &str, ts: &str) {
    let idea_id = format!("idea-for-{run_id}");
    sqlx::query(
        r#"INSERT OR IGNORE INTO ideas (id, title, body, status, created_at)
           VALUES (?1, 'test', 'test', 'active', ?2)"#,
    )
    .bind(&idea_id)
    .bind(ts)
    .execute(pool)
    .await
    .expect("insert idea for test run");

    sqlx::query(
        r#"INSERT OR IGNORE INTO runs
           (id, idea_id, status, workflow_id, workflow_title, workspace_root, artifact_root, started_at)
           VALUES (?1, ?2, 'running', 'wf-test', 'Test Run', '/', '/', ?3)"#,
    )
    .bind(run_id)
    .bind(&idea_id)
    .bind(ts)
    .execute(pool)
    .await
    .expect("insert test run");
}

pub(super) enum RecoveryJournalOrigin {
    EngineInvoke,
    McpStart,
    McpRetry,
    LegacyRetry,
}

pub(super) async fn record_recovery_journal(
    pool: &sqlx::SqlitePool,
    id: &str,
    run_id: &str,
    now: chrono::DateTime<Utc>,
    payload_json: &str,
    origin: RecoveryJournalOrigin,
) -> anyhow::Result<()> {
    let (command, surface, principal, principal_class, tool) = match origin {
        RecoveryJournalOrigin::EngineInvoke => (
            "InvokeAgent",
            Some("engine"),
            None,
            Some("operator"),
            Some("engine.invoke"),
        ),
        RecoveryJournalOrigin::McpStart => (
            "InvokeAgent",
            Some("mcp"),
            Some("operator-1"),
            Some("operator"),
            Some("runs.start"),
        ),
        RecoveryJournalOrigin::McpRetry => (
            "RetryStage",
            Some("mcp"),
            Some("operator-1"),
            Some("operator"),
            Some("runs.retry"),
        ),
        RecoveryJournalOrigin::LegacyRetry => ("RetryStage", None, None, None, None),
    };
    command_journal::record(
        pool,
        id,
        command,
        payload_json,
        Some(run_id),
        now,
        surface,
        principal,
        principal_class,
        tool,
        None,
        None,
        None,
        None,
    )
    .await
}

pub(super) enum RunningInvokeRow {
    Scheduled,
    Started,
    StartedImplementation,
}

pub(super) async fn insert_running_invoke(
    pool: &sqlx::SqlitePool,
    id: &str,
    run_id: &str,
    payload_json: impl AsRef<str>,
    date: &str,
    row: RunningInvokeRow,
) -> sqlx::Result<sqlx::sqlite::SqliteQueryResult> {
    // Match the original column sets, including which rows omit started_at and stage_id.
    let insert = match row {
        RunningInvokeRow::Scheduled => {
            r#"INSERT INTO work_items
            (id, run_id, kind, payload_json, status, created_at, scheduled_at, attempt_count)
            VALUES (?1, ?2, 'invoke_agent', ?3, 'running', ?4, ?4, 1)"#
        }
        RunningInvokeRow::Started => {
            r#"INSERT INTO work_items
            (id, run_id, kind, payload_json, status, created_at, scheduled_at, started_at, attempt_count)
            VALUES (?1, ?2, 'invoke_agent', ?3, 'running', ?4, ?4, ?4, 1)"#
        }
        RunningInvokeRow::StartedImplementation => {
            r#"INSERT INTO work_items
            (id, kind, payload_json, status, run_id, stage_id, created_at, scheduled_at, started_at, attempt_count)
            VALUES (?1, 'invoke_agent', ?3, 'running', ?2, 'implement', ?4, ?4, ?4, 1)"#
        }
    };
    sqlx::query(insert)
        .bind(id)
        .bind(run_id)
        .bind(payload_json.as_ref())
        .bind(date)
        .execute(pool)
        .await
}

pub(super) fn startup_repair_notes(
    id: &str,
    updated_at: &str,
    next_action: &str,
) -> serde_json::Value {
    recovery_matrix::build_readback_v1(
        "P082-R01",
        "repaired",
        "retry",
        recovery_matrix::REASON_STARTUP_REQUEUE_ONCE,
        next_action,
        "startup_repairs",
        "startup_repairs, work_items",
        id,
        Some("startup_repairs.notes.p082_recovery_matrix_readback"),
        "valid",
        updated_at,
    )
}

pub(super) fn retry_identifier_readback(
    id: &str,
    updated_at: &str,
    next_action: &str,
) -> serde_json::Value {
    recovery_matrix::build_readback_v1(
        "P082-R08",
        "rejected",
        "no_mutation",
        recovery_matrix::REASON_VALID_IDENTIFIER_GUIDANCE,
        next_action,
        "command_journal",
        "command_journal",
        id,
        Some("command_journal.error.p082_recovery_matrix_readback"),
        "valid",
        updated_at,
    )
}

pub(super) fn startup_invoke_readback(id: &str, updated_at: &str) -> serde_json::Value {
    recovery_matrix::build_readback_v1(
        "P082-R01",
        "repaired",
        "retry",
        recovery_matrix::REASON_STARTUP_REQUEUE_ONCE,
        "Startup recovery requeued abandoned InvokeAgent work item.",
        "startup_repairs, work_items, command_journal",
        "startup_repairs, work_items",
        id,
        Some("startup_repairs.notes.p082_recovery_matrix_readback"),
        "valid",
        updated_at,
    )
}

pub(super) fn late_output_readback(id: &str, updated_at: &str) -> serde_json::Value {
    recovery_matrix::build_readback_v1(
        "P082-R03",
        "repaired",
        "no_mutation",
        recovery_matrix::REASON_IGNORED_LATE_OUTPUTS,
        "Late output from superseded source ignored; active projection unchanged.",
        "agent_execution_runtime_facts, artifact_source_generation_claims, work_items",
        "agent_execution_runtime_facts, artifact_contracts, work_items",
        id,
        Some("stage_executions.recovery_snapshot_json.p082_recovery_matrix_readback"),
        "valid",
        updated_at,
    )
}

pub(super) fn cancelled_stage_readback(id: &str, updated_at: &str) -> serde_json::Value {
    recovery_matrix::build_readback_v1(
        "P082-R11",
        "cancelled",
        "cancel",
        recovery_matrix::REASON_CANCEL_ACTIVE_STAGE_REQUESTED,
        "Active stage execution settled by cancellation.",
        "runs, work_items, session_generations, session_events",
        "runs, work_items, sessions",
        id,
        Some("runs.cancellation_settlement_log.p082_recovery_matrix_readback"),
        "valid",
        updated_at,
    )
}

pub(super) fn startup_summary(
    repair: &str,
    work: &str,
    journal: &str,
    replayed: bool,
    cutoff: &str,
    scope: &str,
) -> serde_json::Value {
    recovery_matrix::build_startup_repair_summary(
        repair, work, journal, 1, 1, replayed, 60_000, cutoff, false, None, scope,
    )
}

pub(super) fn find_scenario<'a>(
    rows: &'a [serde_json::Value],
    id: &str,
) -> Option<&'a serde_json::Value> {
    rows.iter()
        .find(|row| row.get("scenario_id").and_then(serde_json::Value::as_str) == Some(id))
}

pub(super) async fn run_readbacks(pool: &sqlx::SqlitePool, id: RunId) -> Vec<serde_json::Value> {
    db::repos::p082_recovery_matrix::readbacks_for_run(pool, id)
        .await
        .expect("readbacks_for_run must not fail")
}

pub(super) enum RepairNotes {
    Readback(serde_json::Value),
    FirstGeneration(serde_json::Value),
}

pub(super) async fn record_readback_notes(
    pool: &sqlx::SqlitePool,
    repair_id: &str,
    run_id: &str,
    action: &str,
    now: chrono::DateTime<Utc>,
    notes: RepairNotes,
) -> anyhow::Result<()> {
    let notes = match notes {
        RepairNotes::Readback(readback) => serde_json::json!({
            "p082_recovery_matrix_readback": readback,
        }),
        RepairNotes::FirstGeneration(readback) => serde_json::json!({
            "requeue_generation": 1,
            "max_requeue_generation": 1,
            "p082_recovery_matrix_readback": readback,
        }),
    };
    startup_repairs::record(
        pool,
        repair_id,
        run_id,
        action,
        now,
        Some(&notes.to_string()),
    )
    .await
}

/// A running execution whose first session generation has no recorded activity.
pub(super) struct RunningSession<'a> {
    pub(super) agent: &'a str,
    pub(super) execution: &'a str,
    pub(super) lineage: &'a str,
    pub(super) generation: &'a str,
    pub(super) invocation_owner: &'a str,
    pub(super) binding: &'a str,
    pub(super) provider: &'a str,
    pub(super) model: &'a str,
}

impl RunningSession<'_> {
    pub(super) async fn insert(&self, pool: &sqlx::SqlitePool, run: &str, started_at: &str) {
        sqlx::query(
            "INSERT INTO session_lineages
                (id, run_id, agent_id, lineage_id, session_reuse_scope, session_family_id,
                 active_generation_id, created_at, closed_at)
             VALUES (?1, ?2, ?3, ?1, 'run', NULL, ?4, ?5, NULL)",
        )
        .bind(self.lineage)
        .bind(run)
        .bind(self.agent)
        .bind(self.generation)
        .bind(started_at)
        .execute(pool)
        .await
        .expect("insert session lineage");
        sqlx::query(
            "INSERT INTO session_generations
                (id, lineage_id, generation, invocation_owner_key, provider_session_id,
                 binding_fingerprint, rehydrated_from_checkpoint_artifact_id, working_directory,
                 workspace_mode, runtime_provider, runtime_model, status, created_at, last_activity_at)
             VALUES (?1, ?2, 1, ?3, NULL, ?4, NULL, '/', 'read_write', ?5, ?6, 'active', ?7, NULL)"
        )
        .bind(self.generation)
        .bind(self.lineage)
        .bind(self.invocation_owner)
        .bind(self.binding)
        .bind(self.provider)
        .bind(self.model)
        .bind(started_at)
        .execute(pool)
        .await
        .expect("insert session generation");
        sqlx::query(
            "INSERT INTO agent_executions
                (id, agent_id, provider, status, started_at, session_generation_id,
                 session_lineage_id, owner_kind, owner_id)
             VALUES (?1, ?2, ?3, 'running', ?4, ?5, ?6, 'lead_conflict_mediation', ?1)",
        )
        .bind(self.execution)
        .bind(self.agent)
        .bind(self.provider)
        .bind(started_at)
        .bind(self.generation)
        .bind(self.lineage)
        .execute(pool)
        .await
        .expect("insert running agent execution");
    }
}

pub(super) async fn insert_stage_snapshot(
    pool: &sqlx::SqlitePool,
    stage: &str,
    run: &str,
    status: &str,
    started_at: &str,
    snapshot: String,
) -> Result<sqlx::sqlite::SqliteQueryResult, sqlx::Error> {
    sqlx::query(
        r#"INSERT OR IGNORE INTO stage_executions
           (id, run_id, stage_id, label, status, iteration, attempt_number,
            started_at, owner_agent, provider, model, stage_type,
            recovery_snapshot_json)
           VALUES (?1, ?2, 'implement', 'impl', ?5, 1, 1,
                   ?3, 'agent-1', 'provider-1', 'model-1', 'standard', ?4)"#,
    )
    .bind(stage)
    .bind(run)
    .bind(started_at)
    .bind(snapshot)
    .bind(status)
    .execute(pool)
    .await
}

pub(super) async fn set_cancellation_log(
    pool: &sqlx::SqlitePool,
    run: &str,
    log: &str,
    requested_at: &str,
) -> Result<sqlx::sqlite::SqliteQueryResult, sqlx::Error> {
    sqlx::query("UPDATE runs SET cancellation_settlement_log = ?1, cancellation_requested_at = ?2 WHERE id = ?3")
        .bind(log)
        .bind(requested_at)
        .bind(run)
        .execute(pool)
        .await
}
