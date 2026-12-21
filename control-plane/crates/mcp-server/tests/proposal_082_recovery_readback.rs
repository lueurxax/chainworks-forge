//! P082: MCP operator readback lane proof.

#[path = "../../domain/test-support/records.rs"]
mod test_records;

#[path = "../../../test-support/northbound/pool.rs"]
mod pool_fixture;
use pool_fixture::test_pool;

use chrono::Utc;
use db::repos::{artifact_contracts, artifacts, command_journal, ideas, runs, startup_repairs};
use domain::artifact::Artifact;
use domain::artifact_contracts::{ActiveArtifactGenerationInput, ArtifactContractOverrideInput};
use domain::idea::Idea;
use domain::ids::{ArtifactId, IdeaId, RunId};
use domain::recovery_matrix;
use domain::run::Run;
use engine::{command_handler::CommandHandler, event_bus, work_queue::WorkQueue};
use mcp_server::tools::{reports, runs as mcp_runs};
use serde_json::{json, Value};

const FORBIDDEN_PATHS: &[&str] = &[
    "/Users/",
    "/home/",
    "/private/",
    "/tmp/",
    "/var/",
    "/root/",
    "file://",
];

fn op() -> auth::Principal {
    auth::Principal::new("test-operator", auth::PrincipalClass::Operator)
}

fn command_handler(pool: sqlx::PgPool) -> CommandHandler {
    CommandHandler::new(pool.clone(), event_bus::new_bus(64), WorkQueue::new(pool))
}

fn make_run(run_id: RunId, idea_id: IdeaId) -> Run {
    Run {
        id: run_id,
        workflow_id: "wf-p082".into(),
        workflow_title: "P082 Readback Test".into(),
        workspace_root: "cw-test/ws".into(),
        artifact_root: "cw-test/artifacts".into(),
        current_state: Some("implement".into()),
        ..crate::test_records::test_run(idea_id)
    }
}

async fn seed_run(pool: &sqlx::PgPool) -> RunId {
    let (idea_id, run_id) = (IdeaId::new(), RunId::new());
    ideas::insert(
        pool,
        &Idea {
            id: idea_id,
            title: "P082 readback".into(),
            body: "P082 readback test".into(),
            ..crate::test_records::test_idea()
        },
    )
    .await
    .unwrap();
    runs::insert(pool, &make_run(run_id, idea_id))
        .await
        .unwrap();
    run_id
}

fn p082_attach_startup_summary(
    readback: Value,
    repair_id: &str,
    work_item: &str,
    journal: &str,
) -> Value {
    let summary = recovery_matrix::build_startup_repair_summary(
        repair_id,
        work_item,
        journal,
        1,
        1,
        false,
        180_000,
        "2026-05-21T10:03:00Z",
        false,
        None,
        "run",
    );
    recovery_matrix::set_readback_startup_repair(readback, summary, None)
}

async fn seed_p082_readback_for_reason(
    pool: &sqlx::PgPool,
    run_id: RunId,
    index: usize,
    reason_code: &str,
) {
    let repair_id = format!("p082-reason-{index:02}-{run_id}");
    let readback = p082_attach_startup_summary(
        recovery_matrix::build_readback_v1(
            "P082-R01",
            "repaired",
            "wait",
            reason_code,
            "Operator readback coverage for canonical P082 recovery reason code.",
            "startup_repairs",
            "startup_repairs",
            &repair_id,
            Some("startup_repairs.notes.p082_recovery_matrix_readback"),
            "valid",
            "2026-05-21T10:03:01Z",
        ),
        &repair_id,
        &format!("wi-reason-{index:02}"),
        &format!("cj-reason-{index:02}"),
    );
    assert!(recovery_matrix::validate_readback_v1_shape(&readback));
    let notes = json!({ "p082_recovery_matrix_readback": readback }).to_string();
    startup_repairs::record(
        pool,
        &repair_id,
        &run_id.to_string(),
        "p082_reason_coverage",
        Utc::now() + chrono::Duration::seconds(index as i64),
        Some(&notes),
    )
    .await
    .expect("seed P082 reason readback");
}

fn p082_reason_set(readbacks: &[Value]) -> std::collections::BTreeSet<String> {
    readbacks
        .iter()
        .filter_map(|r| {
            r.get("recovery_reason_code")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .collect()
}

fn requeue_metric(lane: &str) -> u64 {
    db::metrics::get_counter_with_label(
        "p082_recovery_reason_readback_total",
        &format!("{}:{lane}", recovery_matrix::REASON_STARTUP_REQUEUE_ONCE),
    )
}

fn latest_applicable(result: &Value) -> &Value {
    result["p082_recovery_matrix_readbacks"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|r| r["scenario_status"].as_str() != Some("not_applicable"))
        .last()
        .expect("latest applicable P082 row")
}

fn sorted_scenario_ids(arr: &[Value]) -> Vec<&str> {
    let mut v: Vec<&str> = arr.iter().filter_map(|r| r["scenario_id"].as_str()).collect();
    v.sort_unstable();
    v
}

async fn insert_running_work_item(pool: &sqlx::PgPool, id: &str, run_id: RunId, payload: Value, at: &str) {
    sqlx::query(
        r#"INSERT INTO work_items
           (id, run_id, kind, payload_json, status, created_at, scheduled_at, started_at, attempt_count)
           VALUES ($1, $2, 'invoke_agent', $3, 'running', $4, $4, $4, 1)"#,
    )
    .bind(id).bind(run_id.to_string()).bind(payload.to_string()).bind(at)
    .execute(pool).await.unwrap();
}

async fn assert_reports_require_operator(run: &ReadbackRun, classes: &[auth::PrincipalClass]) {
    for class in classes {
        let err = run.get_report(&auth::Principal::new("test-non-operator", class.clone()))
            .await.expect_err("reports.get must reject non-Operator").to_string();
        assert!(err.contains("requires Operator"));
    }
}

fn find_report<'a>(result: &'a Value, key: &str, val: &str) -> &'a Value {
    result["reports"]
        .as_array()
        .expect("reports array")
        .iter()
        .find(|r| r[key] == json!(val))
        .unwrap_or_else(|| panic!("report {key}={val} must exist"))
}

// boundary-no-op: each scenario still supplies its principal and calls the same MCP tool.
struct ReadbackRun {
    pool: sqlx::PgPool,
    id: RunId,
    handler: CommandHandler,
}

impl ReadbackRun {
    async fn new() -> Self {
        let pool = test_pool().await;
        let id = seed_run(&pool).await;
        let handler = command_handler(pool.clone());
        Self { pool, id, handler }
    }

    async fn get_run(&self, principal: &auth::Principal) -> anyhow::Result<Value> {
        mcp_runs::execute(
            "runs.get",
            json!({ "run_id": self.id.to_string() }),
            &self.pool,
            &self.handler,
            principal,
        )
        .await
    }

    async fn get_report(&self, principal: &auth::Principal) -> anyhow::Result<Value> {
        reports::execute(
            "reports.get",
            json!({ "run_id": self.id.to_string() }),
            &self.pool,
            &self.handler,
            principal,
        )
        .await
    }

    async fn record_repair(
        &self,
        repair_id: &str,
        kind: &str,
        recorded_at: chrono::DateTime<Utc>,
        notes: &str,
    ) -> anyhow::Result<()> {
        startup_repairs::record(
            &self.pool,
            repair_id,
            &self.id.to_string(),
            kind,
            recorded_at,
            Some(notes),
        )
        .await
    }

    async fn seed_requeue_repair(
        &self,
        tag: &str,
        kind: &str,
        next_action: &str,
        now: chrono::DateTime<Utc>,
    ) {
        let repair_id = format!("p082-requeue:cj-{tag}:{}:1", self.id);
        let rb = startup_requeue_readback(
            &repair_id,
            &format!("wi-{tag}"),
            &format!("cj-{tag}"),
            next_action,
            &now.to_rfc3339(),
        );
        self.record_repair(&repair_id, kind, now, &requeue_notes(&rb))
            .await
            .expect("seed startup_repair");
    }

    async fn seed_run_report(&self, file_path: &str, now: chrono::DateTime<Utc>) {
        artifacts::insert(
            &self.pool,
            &Artifact {
                stage_id: "state_12_workflow_complete".into(),
                agent_id: "lead_orchestrator".into(),
                name: "run_report".into(),
                contract_id: "run_report_v1".into(),
                file_path: file_path.into(),
                size_bytes: Some(2),
                provider: "system".into(),
                created_at: now,
                report_kind: Some("run_report".into()),
                report_version: Some(1),
                ..crate::test_records::test_artifact(self.id)
            },
        )
        .await
        .expect("insert run_report artifact");
    }

    async fn record_retry_journal(
        &self,
        journal_id: &str,
        stage_id: &str,
        caller: Option<&str>,
        now: chrono::DateTime<Utc>,
    ) {
        command_journal::record(
            &self.pool,
            journal_id,
            "RetryStage",
            &json!({"run_id": self.id.to_string(), "stage_id": stage_id}).to_string(),
            Some(&self.id.to_string()),
            now,
            Some("mcp"),
            caller,
            Some("operator"),
            Some("runs.retry"),
            None,
            None,
            None,
            None,
        )
        .await
        .expect("record command journal");
    }
}

fn startup_requeue_readback(
    repair_id: &str,
    work_item: &str,
    journal: &str,
    next_action: &str,
    observed_at: &str,
) -> Value {
    p082_attach_startup_summary(
        recovery_matrix::build_readback_v1(
            "P082-R01",
            "repaired",
            "retry",
            recovery_matrix::REASON_STARTUP_REQUEUE_ONCE,
            next_action,
            "startup_repairs",
            "startup_repairs, work_items",
            repair_id,
            Some("startup_repairs.notes.p082_recovery_matrix_readback"),
            "valid",
            observed_at,
        ),
        repair_id,
        work_item,
        journal,
    )
}

fn requeue_notes(readback: &Value) -> String {
    json!({
        "requeue_generation": 1,
        "max_requeue_generation": 1,
        "p082_recovery_matrix_readback": readback,
    })
    .to_string()
}

#[tokio::test]
async fn p082_runs_get_includes_singular_and_plural_readback() {
    let run = ReadbackRun::new().await;
    let result = run.get_run(&op()).await.unwrap();
    assert!(result.get("p082_recovery_matrix_readback").is_some());
    assert!(result["p082_recovery_matrix_readbacks"].is_array());
}

#[tokio::test]
async fn p082_runs_get_singular_matches_latest_plural_dynamic_readback() {
    let run = ReadbackRun::new().await;
    let run_id = run.id;
    let stale_at = Utc::now() - chrono::Duration::minutes(5);
    let work_item_id = format!("wi-p082-dynamic-r06-{run_id}");

    insert_running_work_item(
        &run.pool,
        &work_item_id,
        run_id,
        serde_json::json!({"run_id": run_id.to_string()}),
        &stale_at.to_rfc3339(),
    )
    .await;
    sqlx::query(
        r#"INSERT INTO side_effects
           (id, run_id, stage_execution_id, effect_kind, target_key,
            idempotency_key, idempotency_key_version, request_fingerprint,
            request_fingerprint_version, status, external_write_attempted,
            attempt_budget_remaining, created_at, updated_at)
           VALUES ($1, $2, $3, 'git_commit', 'p082-dynamic-r06',
                   $4, 1, 'fp-p082-dynamic-r06', 1, 'prepared', 0, 3, $5, $5)"#,
    )
    .bind(format!("se-p082-dynamic-r06-{run_id}"))
    .bind(run_id.to_string())
    .bind(uuid::Uuid::new_v4().to_string())
    .bind(format!("idem-p082-dynamic-r06-{run_id}"))
    .bind(Utc::now().to_rfc3339())
    .execute(&run.pool)
    .await
    .unwrap();

    let result = run.get_run(&op()).await.unwrap();
    let latest = latest_applicable(&result);
    assert_eq!(latest["scenario_id"].as_str(), Some("P082-R06"));
    assert_eq!(&result["p082_recovery_matrix_readback"], latest);
}

#[tokio::test]
async fn p082_runs_cancel_rejects_missing_caller_request_id_before_mutation() {
    let run = ReadbackRun::new().await;
    let err = mcp_runs::execute(
        "runs.cancel",
        json!({ "run_id": run.id.to_string() }),
        &run.pool,
        &run.handler,
        &op(),
    )
    .await
    .expect_err("runs.cancel must reject missing caller_request_id");
    assert!(err.to_string().contains("Missing 'caller_request_id'"));
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM command_journal")
        .fetch_one(&run.pool)
        .await
        .unwrap();
    assert_eq!(count, 0);
}

#[tokio::test]
async fn p082_mcp_readbacks_cover_all_recovery_reason_codes() {
    let run = ReadbackRun::new().await;
    for (index, reason_code) in recovery_matrix::ALL_REASON_CODES.iter().enumerate() {
        seed_p082_readback_for_reason(&run.pool, run.id, index, reason_code).await;
    }
    let expected: std::collections::BTreeSet<String> = recovery_matrix::ALL_REASON_CODES
        .iter()
        .map(|r| (*r).to_string())
        .collect();
    let runs_rb = run.get_run(&op()).await.unwrap()["p082_recovery_matrix_readbacks"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(p082_reason_set(&runs_rb), expected);
    let reports_rb = run.get_report(&op()).await.unwrap()["p082_recovery_matrix_readbacks"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(p082_reason_set(&reports_rb), expected);
}

#[tokio::test]
async fn p082_reports_get_includes_plural_not_singular() {
    let run = ReadbackRun::new().await;
    let result = run.get_report(&op()).await.unwrap();
    assert!(result.get("p082_recovery_matrix_readbacks").is_some());
    assert!(result.get("p082_recovery_matrix_readback").is_none());
    let mcp_truth = find_report(&result, "report_kind", "mcp_execution_truth");
    assert!(mcp_truth["p082_recovery_matrix_readbacks"].is_array());
    assert!(mcp_truth.get("p082_recovery_matrix_readback").is_none());
}

#[tokio::test]
async fn p082_runs_get_returns_non_empty_readback_when_startup_repair_row_exists() {
    let run = ReadbackRun::new().await;
    run.seed_requeue_repair(
        "mcp-test",
        "requeue_once",
        "Startup requeue scheduled; startup_repairs row created with requeue_generation=1.",
        Utc::now(),
    )
    .await;

    let result = run.get_run(&op()).await.unwrap();
    let singular = &result["p082_recovery_matrix_readback"];
    assert!(!singular.is_null());
    assert_eq!(singular["scenario_id"].as_str(), Some("P082-R01"));
    assert_eq!(singular["scenario_status"].as_str(), Some("repaired"));
    assert_eq!(singular["recovery_decision"].as_str(), Some("retry"));
    assert_eq!(
        singular["recovery_reason_code"].as_str(),
        Some("startup_requeue_once")
    );
    assert_eq!(
        result["p082_recovery_matrix_readbacks"]
            .as_array()
            .unwrap()
            .len(),
        1
    );

    let reports_result = run.get_report(&op()).await.unwrap();
    let mcp_truth = find_report(&reports_result, "report_kind", "mcp_execution_truth");
    assert_eq!(
        mcp_truth["p082_recovery_matrix_readbacks"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
}

#[tokio::test]
async fn p082_runs_get_singular_is_latest_row_from_same_plural_snapshot() {
    let run = ReadbackRun::new().await;
    let run_id = run.id;
    let stale = (Utc::now() - chrono::Duration::minutes(4)).to_rfc3339();
    let (lineage_id, generation_id, owner_key) = (
        format!("p082-mcp-r05-lineage-{run_id}"),
        format!("p082-mcp-r05-generation-{run_id}"),
        format!("p082-mcp-r05-owner-{run_id}"),
    );

    sqlx::query(
        r#"INSERT INTO session_lineages
           (id, run_id, agent_id, lineage_id, session_reuse_scope, session_family_id,
            active_generation_id, created_at, closed_at)
           VALUES ($1, $2, 'agent-r05-mcp', $1, 'run', NULL, $3, $4, NULL)"#,
    )
    .bind(&lineage_id)
    .bind(run_id.to_string())
    .bind(&generation_id)
    .bind(&stale)
    .execute(&run.pool)
    .await
    .unwrap();
    sqlx::query(
        r#"INSERT INTO session_generations
           (id, lineage_id, generation, invocation_owner_key, provider_session_id,
            binding_fingerprint, rehydrated_from_checkpoint_artifact_id, working_directory,
            workspace_mode, runtime_provider, runtime_model, status, created_at, last_activity_at)
           VALUES ($1, $2, 1, $3, NULL, 'binding-r05-mcp', NULL, '/', 'read_write',
                   'codex', 'gpt-5.6', 'active', $4, NULL)"#,
    )
    .bind(&generation_id)
    .bind(&lineage_id)
    .bind(&owner_key)
    .bind(&stale)
    .execute(&run.pool)
    .await
    .unwrap();
    sqlx::query(
        r#"INSERT INTO agent_executions
           (id, agent_id, provider, status, started_at, session_generation_id,
            session_lineage_id, owner_kind, owner_id)
           VALUES ('p082-mcp-r05-ae', 'agent-r05-mcp', 'codex', 'running', $1,
                   $2, $3, 'lead_conflict_mediation', 'p082-mcp-r05-ae')"#,
    )
    .bind(&stale)
    .bind(&generation_id)
    .bind(&lineage_id)
    .execute(&run.pool)
    .await
    .expect("insert stale startup agent execution");

    insert_running_work_item(
        &run.pool,
        &owner_key,
        run_id,
        serde_json::json!({
            "run_id": run_id.to_string(),
            "p061_startup_recovery": { "reason": "startup_stalled" },
            "p058_claimed": { "agent_execution_id": "p082-mcp-r05-ae" }
        }),
        &stale,
    )
    .await;

    let result = run.get_run(&op()).await.unwrap();
    let singular = &result["p082_recovery_matrix_readback"];
    assert_eq!(singular, latest_applicable(&result));
    assert_eq!(singular["scenario_id"].as_str(), Some("P082-R05"));
}

#[tokio::test]
async fn p082_runs_get_returns_readback_from_command_journal_rejected_envelope() {
    let run = ReadbackRun::new().await;
    let now = Utc::now();
    let journal_id = format!("p082-mcp-rejected-{}", run.id);
    run.record_retry_journal(&journal_id, "implement", Some("operator-1"), now)
        .await;
    let readback = recovery_matrix::build_readback_v1(
        "P082-R02",
        "rejected",
        "no_mutation",
        recovery_matrix::REASON_INVALID_STAGE_FOR_RETRY,
        "Stage is not in a retryable status. No mutation was performed.",
        "command_journal",
        "command_journal, stages",
        &journal_id,
        Some("command_journal.error.p082_recovery_matrix_readback"),
        "valid",
        &now.to_rfc3339(),
    );
    let envelope = recovery_matrix::build_rejected_command_error_envelope(
        recovery_matrix::REASON_INVALID_STAGE_FOR_RETRY,
        "RetryStage",
        "Stage is not in a retryable status.",
        readback,
    );
    sqlx::query(
        r#"UPDATE command_journal SET result_status = 'rejected', error = $1, completed_at = $2 WHERE id = $3"#,
    )
    .bind(&envelope)
    .bind(now.to_rfc3339())
    .bind(&journal_id)
    .execute(&run.pool)
    .await
    .unwrap();

    let result = run.get_run(&op()).await.unwrap();
    let singular = &result["p082_recovery_matrix_readback"];
    assert!(!singular.is_null());
    assert_eq!(singular["scenario_id"].as_str(), Some("P082-R02"));
    assert_eq!(singular["recovery_decision"].as_str(), Some("no_mutation"));
    assert_eq!(
        singular["recovery_reason_code"].as_str(),
        Some("invalid_stage_for_retry")
    );

    // Verify command_journal.payload_json was not mutated.
    let payload: Option<String> =
        sqlx::query_scalar("SELECT payload_json FROM command_journal WHERE id = $1")
            .bind(&journal_id)
            .fetch_one(&run.pool)
            .await
            .unwrap();
    let payload_str = payload.expect("command_journal payload_json");
    let payload_v: Value = serde_json::from_str(&payload_str).unwrap();
    assert_eq!(payload_v.get("schema_version"), None);
}

#[tokio::test]
async fn p082_runs_get_includes_legacy_fallback_row_with_unavailable_integrity() {
    let run = ReadbackRun::new().await;
    let now = Utc::now();
    let journal_id = format!("p082-mcp-legacy-{}", run.id);
    run.record_retry_journal(&journal_id, "deploy", Some("operator-1"), now)
        .await;
    command_journal::fail_entry(
        &run.pool,
        &journal_id,
        now,
        "Stage deploy is not retryable: current status is running",
    )
    .await
    .unwrap();

    let result = run.get_run(&op()).await.unwrap();
    let plural = result["p082_recovery_matrix_readbacks"].as_array().unwrap();
    assert_eq!(plural.len(), 1);
    let row = &plural[0];
    assert_eq!(
        row["recovery_projection_integrity"].as_str(),
        Some("unavailable")
    );
    assert_eq!(row["scenario_status"].as_str(), Some("held"));
    let row_str = row.to_string();
    assert!(!row_str.contains("not retryable"));
    assert!(!row_str.contains("current status is running"));
}

#[tokio::test]
async fn p082_runs_get_strips_injected_sensitive_keys_from_startup_repair_notes() {
    let run = ReadbackRun::new().await;
    let repair_id = format!("p082-requeue:cj-sec-mcp:{}:1", run.id);
    let mut obj = startup_requeue_readback(
        &repair_id,
        "wi-sec-mcp",
        "cj-sec-mcp",
        "Startup requeue scheduled.",
        "2026-05-21T10:03:01Z",
    )
    .as_object()
    .cloned()
    .unwrap();
    obj.insert("access_token".into(), json!("leaked-bearer-token"));
    obj.insert("raw_stderr".into(), json!("sensitive provider output"));
    run.record_repair(
        &repair_id,
        "requeue_once",
        Utc::now(),
        &requeue_notes(&Value::Object(obj)),
    )
    .await
    .unwrap();

    let result = run.get_run(&op()).await.unwrap();
    let plural = result["p082_recovery_matrix_readbacks"].as_array().unwrap();
    assert_eq!(plural.len(), 1);
    let row_str = serde_json::to_string(&plural[0]).unwrap();
    for forbidden in ["access_token", "leaked-bearer-token", "raw_stderr"] {
        assert!(!row_str.contains(forbidden));
    }
    assert!(row_str.contains("\"scenario_id\":\"P082-R01\""));
}

#[tokio::test]
async fn p082_runs_get_and_reports_get_readbacks_parity() {
    let run = ReadbackRun::new().await;
    let now = Utc::now();
    run.seed_requeue_repair("parity", "requeue_once", "Startup requeue scheduled.", now)
        .await;

    let journal_id = format!("p082-parity-r07-{}", run.id);
    run.record_retry_journal(&journal_id, "release", None, now)
        .await;
    let r07 = recovery_matrix::set_readback_side_effect_hold(
        recovery_matrix::build_readback_v1(
            "P082-R07",
            "held",
            "reconcile_side_effects",
            recovery_matrix::REASON_REQUIRES_EFFECT_RECONCILIATION,
            "Reconcile unresolved side effects before retrying.",
            "side_effects, command_journal",
            "side_effects, command_journal",
            &journal_id,
            Some("command_journal.error.p082_recovery_matrix_readback"),
            "valid",
            &now.to_rfc3339(),
        ),
        "unresolved_side_effect_entries",
        "Retry blocked: unresolved side-effect ledger entries exist.",
    );
    let envelope = recovery_matrix::build_rejected_command_error_envelope(
        recovery_matrix::REASON_REQUIRES_EFFECT_RECONCILIATION,
        "RetryStage",
        "Retry blocked due to side effects.",
        r07,
    );
    command_journal::fail_entry(&run.pool, &journal_id, now, &envelope)
        .await
        .unwrap();

    let runs_result = run.get_run(&op()).await.unwrap();
    let runs_plural = runs_result["p082_recovery_matrix_readbacks"]
        .as_array()
        .unwrap();
    let reports_result = run.get_report(&op()).await.unwrap();
    let mcp_truth = find_report(&reports_result, "report_kind", "mcp_execution_truth");
    let reports_plural = mcp_truth["p082_recovery_matrix_readbacks"]
        .as_array()
        .unwrap();

    assert_eq!(runs_plural.len(), 2);
    assert_eq!(runs_plural.len(), reports_plural.len());
    let runs_ids = sorted_scenario_ids(runs_plural);
    assert_eq!(runs_ids, sorted_scenario_ids(reports_plural));
    assert!(runs_ids.contains(&"P082-R01"));
    assert!(runs_ids.contains(&"P082-R07"));
    assert!(mcp_truth.get("p082_recovery_matrix_readback").is_none());
    assert!(runs_result.get("p082_recovery_matrix_readback").is_some());
}

#[tokio::test]
async fn p082_runs_get_agent_principal_receives_null_and_empty_readbacks() {
    let run = ReadbackRun::new().await;
    run.seed_requeue_repair(
        "agent-authz",
        "requeue_once",
        "Startup requeue scheduled.",
        Utc::now(),
    )
    .await;

    for (name, class) in [
        ("test-agent", auth::PrincipalClass::Agent),
        ("test-observer", auth::PrincipalClass::Observer),
    ] {
        let res = run
            .get_run(&auth::Principal::new(name, class))
            .await
            .unwrap();
        assert!(res
            .get("p082_recovery_matrix_readback")
            .map_or(true, Value::is_null));
        assert!(res["p082_recovery_matrix_readbacks"]
            .as_array()
            .map_or(true, Vec::is_empty));
    }

    let op_res = run.get_run(&op()).await.unwrap();
    assert!(!op_res["p082_recovery_matrix_readback"].is_null());
    assert!(!op_res["p082_recovery_matrix_readbacks"]
        .as_array()
        .unwrap()
        .is_empty());
}

#[tokio::test]
async fn p082_reports_get_agent_principal_receives_empty_readbacks() {
    let run = ReadbackRun::new().await;
    run.seed_requeue_repair(
        "agent-reports",
        "requeue_once",
        "Startup requeue scheduled.",
        Utc::now(),
    )
    .await;
    assert_reports_require_operator(&run, &[auth::PrincipalClass::Agent]).await;
}

#[tokio::test]
async fn p082_reports_get_run_report_artifact_includes_plural_readbacks() {
    let run = ReadbackRun::new().await;
    let now = Utc::now();
    run.seed_requeue_repair(
        "run-report",
        "p082_requeue_once",
        "Startup requeue scheduled.",
        now,
    )
    .await;
    run.seed_run_report("/tmp/p082-run-report.json", now).await;

    let (reports_before, run_report_before) =
        (requeue_metric("reports.get"), requeue_metric("run_report"));
    let result = run.get_report(&op()).await.unwrap();
    let run_report = find_report(&result, "name", "run_report");
    let readbacks = run_report["p082_recovery_matrix_readbacks"]
        .as_array()
        .unwrap();
    assert_eq!(readbacks.len(), 1);
    assert_eq!(readbacks[0]["scenario_id"].as_str(), Some("P082-R01"));
    assert!(requeue_metric("reports.get") > reports_before);
    assert!(requeue_metric("run_report") > run_report_before);
}

#[tokio::test]
async fn p082_reports_get_run_report_artifact_empty_for_agent_and_observer() {
    let run = ReadbackRun::new().await;
    let now = Utc::now();
    run.seed_requeue_repair(
        "run-report-authz",
        "p082_requeue_once",
        "Startup requeue scheduled.",
        now,
    )
    .await;
    run.seed_run_report("/tmp/p082-run-report-agent.json", now)
        .await;

    assert_reports_require_operator(&run, &[auth::PrincipalClass::Agent, auth::PrincipalClass::Observer]).await;
}

#[tokio::test]
async fn p082_runs_get_redacts_embedded_absolute_paths_in_allowed_fields() {
    let run = ReadbackRun::new().await;
    let repair_id = format!("p082-requeue:cj-path-sec:{}:1", run.id);
    let mut obj = startup_requeue_readback(
        &repair_id,
        "wi-path-sec",
        "cj-path-sec",
        "Inspect /Users/alice/Documents/run-output.txt for details.",
        "2026-05-21T10:03:01Z",
    )
    .as_object()
    .cloned()
    .unwrap();
    obj.insert(
        "recovery_hold_conditions".into(),
        json!([
            "Resolve /home/user/project/lock before retrying.",
            "Check path=/var/run/chainworks/state for stale locks.",
        ]),
    );
    obj.insert(
        "recovery_operator_message".into(),
        json!("See file:///private/var/log/chainworks.log for context."),
    );
    run.record_repair(
        &repair_id,
        "p082_requeue_once",
        Utc::now(),
        &requeue_notes(&Value::Object(obj)),
    )
    .await
    .unwrap();

    let result = run.get_run(&op()).await.unwrap();
    let reports_result = run.get_report(&op()).await.unwrap();
    assert_eq!(
        result["p082_recovery_matrix_readbacks"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    for rendered in [
        serde_json::to_string(&result).unwrap(),
        serde_json::to_string(&reports_result).unwrap(),
    ] {
        for forbidden in FORBIDDEN_PATHS {
            assert!(!rendered.contains(forbidden), "leaked {forbidden}");
        }
    }
}

#[tokio::test]
async fn p082_release_receipt_lane_includes_readbacks_and_no_command_affordances() {
    let run = ReadbackRun::new().await;
    run.seed_requeue_repair(
        "release",
        "requeue_once",
        "Startup requeue for release_receipt lane test.",
        Utc::now(),
    )
    .await;
    artifacts::insert(
        &run.pool,
        &Artifact {
            stage_id: "state_release".into(),
            agent_id: "release-agent".into(),
            name: "delivery_receipt".into(),
            contract_id: "delivery_receipt".into(),
            file_path: "/tmp/p082-release-receipt-test.json".into(),
            provider: "claude".into(),
            ..crate::test_records::test_artifact(run.id)
        },
    )
    .await
    .unwrap();

    let (reports_before, receipt_before) = (
        requeue_metric("reports.get"),
        requeue_metric("release_receipt"),
    );
    let result = run.get_report(&op()).await.unwrap();
    let delivery = find_report(&result, "name", "delivery_receipt");
    assert!(!delivery["p082_recovery_matrix_readbacks"]
        .as_array()
        .unwrap()
        .is_empty());
    let delivery_str = serde_json::to_string(delivery).unwrap();
    for affordance in ["RetryStage", "CancelRun", "RetryRun"] {
        assert!(!delivery_str.contains(affordance));
    }
    assert!(requeue_metric("reports.get") > reports_before);
    assert!(requeue_metric("release_receipt") > receipt_before);
}

#[tokio::test]
async fn sec_high_002_runs_get_redacts_sensitive_fields_for_non_operator() {
    let pool = test_pool().await;
    let (idea_id, run_id) = (IdeaId::new(), RunId::new());
    let run = ReadbackRun {
        handler: command_handler(pool.clone()),
        pool,
        id: run_id,
    };
    ideas::insert(
        &run.pool,
        &Idea {
            id: idea_id,
            title: "SEC-HIGH-002 redaction test".into(),
            body: "sensitive run fields must be redacted".into(),
            ..crate::test_records::test_idea()
        },
    )
    .await
    .unwrap();
    runs::insert(
        &run.pool,
        &Run {
            id: run_id,
            workflow_id: "wf-sec-high-002".into(),
            workflow_title: "SEC-HIGH-002 test".into(),
            workspace_root: "/Users/user/Documents/SecretProject".into(),
            artifact_root: "/Users/user/.chainworks/artifacts/secret".into(),
            cancellation_settlement_log: Some("secret settlement log".into()),
            current_state: Some("implement".into()),
            workflow_yaml_path: Some("/Users/user/workflows/secret.yaml".into()),
            agent_catalog_yaml_path: Some("/Users/user/agents/secret.yaml".into()),
            worktree_root: Some("/Users/user/.chainworks/worktrees/secret".into()),
            base_branch: Some("main".into()),
            base_revision: Some("abc123".into()),
            target_branch: Some("cw/secret/abc123".into()),
            delivery_configuration_json: Some("{\"secret\":\"delivery\"}".into()),
            delivery_preflight_json: Some("{\"secret\":\"preflight\"}".into()),
            workflow_snapshot_hash: Some("sha256-secret-hash".into()),
            catalog_snapshot_hash: Some("sha256-catalog-hash".into()),
            workflow_snapshot_json: Some("{\"secret\":\"workflow\"}".into()),
            catalog_snapshot_json: Some("{\"secret\":\"catalog\"}".into()),
            drift_details_json: Some("{\"secret\":\"drift\"}".into()),
            chainworks_meta_root: Some("/Users/user/.chainworks/runs/secret".into()),
            review_routing_json: Some("{\"secret\":\"routing\"}".into()),
            ..crate::test_records::test_run(idea_id)
        },
    )
    .await
    .unwrap();

    let sensitive_fields = [
        "workspace_root",
        "artifact_root",
        "workflow_yaml_path",
        "agent_catalog_yaml_path",
        "worktree_root",
        "base_branch",
        "base_revision",
        "target_branch",
        "delivery_configuration_json",
        "delivery_preflight_json",
        "workflow_snapshot_json",
        "catalog_snapshot_json",
        "workflow_snapshot_hash",
        "catalog_snapshot_hash",
        "drift_details_json",
        "chainworks_meta_root",
        "review_routing_json",
        "cancellation_settlement_log",
        "operator_overrides",
        "legacy_discovery_overrides",
        "retry_authority",
        "retry_authority_history",
        "p091_orphan_repair_readback",
    ];
    for class in [auth::PrincipalClass::Agent, auth::PrincipalClass::Observer] {
        let result = run
            .get_run(&auth::Principal::new("test-non-op", class))
            .await
            .unwrap();
        for field in sensitive_fields {
            assert!(result.get(field).is_none(), "must not see {field}");
        }
        for safe in ["id", "status", "workflow_title"] {
            assert!(result.get(safe).is_some(), "must keep {safe}");
        }
        assert!(result
            .get("p082_recovery_matrix_readback")
            .map_or(true, Value::is_null));
    }
    let op_result = run.get_run(&op()).await.unwrap();
    for field in [
        "workspace_root",
        "delivery_configuration_json",
        "cancellation_settlement_log",
    ] {
        assert!(op_result.get(field).is_some());
    }
}

#[tokio::test]
async fn sec_high_001_reports_get_omits_canonical_artifact_contracts_for_non_operator() {
    let run = ReadbackRun::new().await;
    artifact_contracts::upsert_generation_and_rebuild(
        &run.pool,
        ActiveArtifactGenerationInput {
            run_id: run.id,
            artifact_id: ArtifactId::new(),
            contract_id: "prepush_review_v1".into(),
            canonical_path: "review/prepush.json".into(),
            raw_path: "/Users/user/private/review/prepush.json".into(),
            raw_status: "block".into(),
            generation_id: "sec-high-001-gen".into(),
            output_settlement: domain::agent::AgentOutputSettlement::None,
            ..crate::test_records::artifact_generation()
        },
    )
    .await
    .unwrap();
    artifact_contracts::create_override_and_rebuild(
        &run.pool,
        ArtifactContractOverrideInput {
            run_id: run.id,
            contract_id: "prepush_review_v1".into(),
            override_type: "status".into(),
            from_status: "block".into(),
            to_status: "pass".into(),
            reason: "operator verified sensitive override".into(),
            owner: "operator".into(),
            source_artifacts: vec![],
            expires_at_stage: "state_11_manual_release".into(),
            journal_id: "sec-high-001-journal".into(),
        },
    )
    .await
    .unwrap();

    assert_reports_require_operator(&run, &[auth::PrincipalClass::Agent, auth::PrincipalClass::Observer]).await;
    let op_result = run.get_report(&op()).await.unwrap();
    let canonical = find_report(&op_result, "report_kind", "canonical_artifact_contracts");
    assert_eq!(
        canonical["operator_overrides"][0]["reason"],
        "operator verified sensitive override"
    );
}

#[cfg(test)]
mod pg_fixture {
    include!(concat!(env!("CARGO_MANIFEST_DIR"), "/../db/src/test_postgres.rs"));
}
