use chrono::Utc;
use db::repos::{command_journal, startup_repairs};
use domain::{ids::RunId, recovery_matrix};

#[path = "registered_pool.rs"]
mod pool_fixture;
pub(super) use pool_fixture::registered_pool as setup_db;

/// Inserts a minimal idea + run row so stage_executions FKs are satisfied.
pub(super) async fn insert_test_run(pool: &sqlx::PgPool, run_id: &str, ts: &str) {
    let idea_id = format!("idea-for-{run_id}");
    sqlx::query(
        r#"WITH proposed AS MATERIALIZED (
    SELECT ($1)::text AS id, ('test')::text AS title, ('test')::text AS body, ('active')::text AS status, ($2)::text AS created_at
)
INSERT INTO ideas (id,title,body,status,created_at)
    SELECT excluded.id,excluded.title,excluded.body,excluded.status,excluded.created_at FROM proposed excluded
    WHERE NOT EXISTS (SELECT 1 FROM ideas WHERE (ideas.id=excluded.id))"#,
    )
    .bind(&idea_id)
    .bind(ts)
    .execute(pool)
    .await
    .expect("insert idea for test run");

    sqlx::query(
        r#"WITH proposed AS MATERIALIZED (
    SELECT ($1)::text AS id, ($2)::text AS idea_id, ('running')::text AS status, ('wf-test')::text AS workflow_id, ('Test Run')::text AS workflow_title, ('/')::text AS workspace_root, ('/')::text AS artifact_root, ($3)::text AS started_at
)
INSERT INTO runs (id,idea_id,status,workflow_id,workflow_title,workspace_root,artifact_root,started_at)
    SELECT excluded.id,excluded.idea_id,excluded.status,excluded.workflow_id,excluded.workflow_title,excluded.workspace_root,excluded.artifact_root,excluded.started_at FROM proposed excluded
    WHERE NOT EXISTS (SELECT 1 FROM runs WHERE (runs.id=excluded.id))"#,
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
    pool: &sqlx::PgPool,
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
    pool: &sqlx::PgPool,
    id: &str,
    run_id: &str,
    payload_json: impl AsRef<str>,
    date: &str,
    row: RunningInvokeRow,
) -> sqlx::Result<sqlx::postgres::PgQueryResult> {
    // Match the original column sets, including which rows omit started_at and stage_id.
    let insert = match row {
        RunningInvokeRow::Scheduled => {
            r#"INSERT INTO work_items
            (id, run_id, kind, payload_json, status, created_at, scheduled_at, attempt_count)
            VALUES ($1, $2, 'invoke_agent', $3, 'running', $4, $4, 1)"#
        }
        RunningInvokeRow::Started => {
            r#"INSERT INTO work_items
            (id, run_id, kind, payload_json, status, created_at, scheduled_at, started_at, attempt_count)
            VALUES ($1, $2, 'invoke_agent', $3, 'running', $4, $4, $4, 1)"#
        }
        RunningInvokeRow::StartedImplementation => {
            r#"INSERT INTO work_items
            (id, kind, payload_json, status, run_id, stage_id, created_at, scheduled_at, started_at, attempt_count)
            VALUES ($1, 'invoke_agent', $3, 'running', $2, 'implement', $4, $4, $4, 1)"#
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

pub(super) enum RepairNotes {
    Readback(serde_json::Value),
    FirstGeneration(serde_json::Value),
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
    pub(super) async fn insert(&self, pool: &sqlx::PgPool, run: &str, started_at: &str) {
        sqlx::query(
            "INSERT INTO session_lineages
                (id, run_id, agent_id, lineage_id, session_reuse_scope, session_family_id,
                 active_generation_id, created_at, closed_at)
             VALUES ($1, $2, $3, $1, 'run', NULL, $4, $5, NULL)",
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
             VALUES ($1, $2, 1, $3, NULL, $4, NULL, '/', 'read_write', $5, $6, 'active', $7, NULL)"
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
             VALUES ($1, $2, $3, 'running', $4, $5, $6, 'lead_conflict_mediation', $1)",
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

/// Owns the database, run identity and clock shared by the writes and restart in one scenario.
pub(super) struct RecoveryRun {
    pub(super) pool: sqlx::PgPool,
    pub(super) id: RunId,
    pub(super) now: chrono::DateTime<Utc>,
}

impl RecoveryRun {
    /// Allocates a run ID without inserting a run or an idea.
    pub(super) async fn unpersisted() -> Self {
        let pool = setup_db().await;
        let now = Utc::now();
        Self {
            pool,
            id: RunId::new(),
            now,
        }
    }

    pub(super) async fn persisted() -> Self {
        let run = Self::unpersisted().await;
        insert_test_run(&run.pool, &run.id.to_string(), &run.now.to_rfc3339()).await;
        run
    }

    pub(super) async fn journal_command(
        &self,
        id: &str,
        origin: RecoveryJournalOrigin,
        stage: Option<&str>,
    ) -> anyhow::Result<()> {
        let mut payload = serde_json::json!({ "run_id": self.id.to_string() });
        if let Some(stage) = stage {
            payload["stage_id"] = serde_json::json!(stage);
        }
        record_recovery_journal(
            &self.pool,
            id,
            &self.id.to_string(),
            self.now,
            &payload.to_string(),
            origin,
        )
        .await
    }

    pub(super) async fn scheduled_invoke(
        &self,
        work_id: &str,
        journal_id: &str,
    ) -> sqlx::Result<sqlx::postgres::PgQueryResult> {
        insert_running_invoke(
            &self.pool,
            work_id,
            &self.id.to_string(),
            serde_json::json!({"run_id": self.id.to_string(), "journal_id": journal_id})
                .to_string(),
            &self.now.to_rfc3339(),
            RunningInvokeRow::Scheduled,
        )
        .await
    }

    pub(super) async fn insert_stage_snapshot(
        &self,
        stage: &str,
        status: &str,
        snapshot: String,
    ) -> Result<sqlx::postgres::PgQueryResult, sqlx::Error> {
        sqlx::query(
            r#"INSERT OR IGNORE INTO stage_executions
           (id, run_id, stage_id, label, status, iteration, attempt_number,
            started_at, owner_agent, provider, model, stage_type,
            recovery_snapshot_json)
           VALUES ($1, $2, 'implement', 'impl', $5, 1, 1,
                   $3, 'agent-1', 'provider-1', 'model-1', 'standard', $4)"#,
        )
        .bind(stage)
        .bind(self.id.to_string())
        .bind(self.now.to_rfc3339())
        .bind(snapshot)
        .bind(status)
        .execute(&self.pool)
        .await
    }

    pub(super) async fn set_cancellation_log(
        &self,
        log: &str,
    ) -> Result<sqlx::postgres::PgQueryResult, sqlx::Error> {
        sqlx::query("UPDATE runs SET cancellation_settlement_log = $1, cancellation_requested_at = $2 WHERE id = $3")
            .bind(log)
            .bind(self.now.to_rfc3339())
            .bind(self.id.to_string())
            .execute(&self.pool)
            .await
    }

    pub(super) async fn record_readback_notes(
        &self,
        repair_id: &str,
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
            &self.pool,
            repair_id,
            &self.id.to_string(),
            action,
            now,
            Some(&notes.to_string()),
        )
        .await
    }

    /// The caller sets up the precise crash boundary before advancing this run's clock.
    pub(super) async fn restart_after_seconds(&self, seconds: i64) -> anyhow::Result<u64> {
        db::repos::work_items::requeue_running_invoke_agent_on_startup(
            &self.pool,
            self.now + chrono::Duration::seconds(seconds),
            "startup_repair_abandoned_invoke_agent",
        )
        .await
    }

    pub(super) async fn record_projection_notes(
        &self,
        key: &str,
        notes: RepairNotes,
    ) -> anyhow::Result<()> {
        self.record_readback_notes(key, "requeue_once", self.now, notes)
            .await
    }

    pub(super) async fn readbacks_expecting(&self, context: &str) -> Vec<serde_json::Value> {
        db::repos::p082_recovery_matrix::readbacks_for_run(&self.pool, self.id)
            .await
            .expect(context)
    }

    /// A Claude/default session whose work-item payload requests the Xcode grace period.
    pub(super) async fn xcode_payload_session(
        &self,
        fixture: &str,
        at: chrono::DateTime<Utc>,
    ) -> sqlx::Result<String> {
        let run = self.id.to_string();
        let at = at.to_rfc3339();
        let execution = format!("p082-{fixture}-ae-{run}");
        let work = format!("p082-{fixture}-wi-{run}");
        RunningSession {
            agent: &format!("agent-{fixture}"),
            execution: &execution,
            lineage: &format!("p082-{fixture}-lineage-{run}"),
            generation: &format!("p082-{fixture}-generation-{run}"),
            invocation_owner: &work,
            binding: &format!("binding-{fixture}"),
            provider: "claude",
            model: "default",
        }
        .insert(&self.pool, &run, &at)
        .await;
        let payload = serde_json::json!({
            "run_id": run,
            "xcode_broker_required": true,
            "p058_claimed": { "agent_execution_id": execution },
        });
        insert_running_invoke(
            &self.pool,
            &work,
            &run,
            payload.to_string(),
            &at,
            RunningInvokeRow::Started,
        )
        .await?;
        Ok(work)
    }

    pub(super) fn scheduled_repair_readback(
        &self,
        key: &str,
        work: &str,
        journal: &str,
        scope: &str,
    ) -> serde_json::Value {
        let at = self.now.to_rfc3339();
        recovery_matrix::set_readback_startup_repair(
            startup_repair_notes(key, &at, "Startup requeue scheduled."),
            startup_summary(key, work, journal, false, &at, scope),
            None,
        )
    }

    pub(super) fn first_invoke_readback(
        &self,
        key: &str,
        work: &str,
        journal: &str,
    ) -> serde_json::Value {
        let at = self.now.to_rfc3339();
        recovery_matrix::set_readback_startup_repair(
            startup_invoke_readback(key, &at),
            startup_summary(key, work, journal, false, &at, "global"),
            None,
        )
    }
    pub(super) async fn readbacks(&self) -> Vec<serde_json::Value> {
        self.readbacks_expecting("readbacks_for_run must not fail")
            .await
    }
}

pub(super) async fn work_payload(pool: &sqlx::PgPool, work_id: &str) -> sqlx::Result<String> {
    sqlx::query_scalar("SELECT payload_json FROM work_items WHERE id = $1")
        .bind(work_id)
        .fetch_one(pool)
        .await
}

pub(super) async fn work_status(pool: &sqlx::PgPool, work_id: &str) -> sqlx::Result<String> {
    sqlx::query_scalar("SELECT status FROM work_items WHERE id = $1")
        .bind(work_id)
        .fetch_one(pool)
        .await
}

pub(super) async fn count_repairs_for_run(
    pool: &sqlx::PgPool,
    run_id: &str,
) -> sqlx::Result<i64> {
    sqlx::query_scalar("SELECT COUNT(*) FROM startup_repairs WHERE run_id = $1")
        .bind(run_id)
        .fetch_one(pool)
        .await
}

pub(super) async fn count_repairs_for_key(
    pool: &sqlx::PgPool,
    repair_id: &str,
) -> sqlx::Result<i64> {
    sqlx::query_scalar("SELECT COUNT(*) FROM startup_repairs WHERE id = $1")
        .bind(repair_id)
        .fetch_one(pool)
        .await
}

pub(super) fn cancelled_agent_entry(
    action_id: Option<&str>,
    execution_id: &str,
    agent_id: &str,
    at: chrono::DateTime<Utc>,
    readback: serde_json::Value,
) -> serde_json::Value {
    let mut entry = serde_json::json!({
        "agent_execution_id": execution_id,
        "agent_id": agent_id,
        "prior_status": "running",
        "terminal_status": "cancelled",
        "session_close_attempted": false,
        "session_close_succeeded": null,
        "settled_at": at.to_rfc3339(),
        "p082_recovery_matrix_readback": readback,
    });
    if let Some(id) = action_id {
        entry["action_id"] = serde_json::json!(id);
    }
    entry
}

/// Readback expectations require every listed field to be a present JSON string.
macro_rules! assert_text_fields {
    ($row:expr, $($field:literal => $expected:expr),+ $(,)?) => {{
        let row = &$row;
        $(
            assert_eq!(
                row.get($field).and_then(serde_json::Value::as_str),
                Some($expected),
                "readback field {}", $field
            );
        )+
    }};
}
pub(super) use assert_text_fields;

#[track_caller]
pub(super) fn assert_redacted(output: &str, forbidden: &[&str]) {
    for value in forbidden {
        assert!(
            !output.contains(value),
            "recovery readback exposed {value:?}"
        );
    }
}
