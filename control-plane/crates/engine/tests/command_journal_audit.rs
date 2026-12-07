//! Proposal 029 §8 command-journal caller-metadata audit tests.
//!
//! `CommandHandler::handle` inserts one row into `command_journal` for every
//! command invocation **before** executing the command. The row must carry
//! caller provenance so audit can tell whether the command arrived via MCP
//! or GraphQL, and which principal + surface-specific tool/mutation invoked
//! it. Each test below drives one `Command` variant through one caller
//! surface and reads the row back via raw SQL to prove:
//!
//! - `caller_surface` is set ("mcp" or "graphql")
//! - `caller_principal_id` matches what was passed in `CallerContext`
//! - `caller_principal_class` matches the principal class
//! - `caller_tool` matches the surface-specific tool/mutation name
//!
//! The commands themselves may fail (e.g. cancelling a non-existent run) —
//! the journal INSERT happens before execution so it's unaffected.
//! P083 lifecycle replays preserve the original transactional journal entry.

use chrono::Utc;
use db::pool::create_pool;
use domain::commands::{
    ApproveStageCmd, CallerContext, CallerSurface, CancelRunCmd, Command,
    OverrideArtifactContractCmd, P083RollbackExecutionCmd, P083SetEnforcementModeCmd,
    PrincipalClass, RunStewardAnalysisCmd, StartRunCmd,
};
use domain::ids::{IdeaId, RunId};
use engine::command_handler::{CommandHandler, CommandResult};
use engine::event_bus;
use engine::work_queue::WorkQueue;
use sqlx::{Row, SqlitePool};

async fn test_pool() -> SqlitePool {
    let pool = create_pool("sqlite::memory:")
        .await
        .expect("in-memory pool failed");
    let writer = std::sync::Arc::new(db::writer::DbWriter::new(pool.clone()));
    db::writer::register_shared_writer(&pool, writer)
        .await
        .expect("test shared DbWriter registration failed");
    pool
}

fn make_handler(pool: SqlitePool) -> CommandHandler {
    let events = event_bus::new_bus(64);
    let work_queue = WorkQueue::new(pool.clone());
    CommandHandler::new(pool, events, work_queue)
}

/// Fetch the most recent command_journal row and return its caller-metadata
/// columns as a tuple for easy assertion.
async fn latest_row(
    pool: &SqlitePool,
) -> (
    String, // command_type
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
) {
    let row = sqlx::query(
        "SELECT command_type, caller_surface, caller_principal_id, caller_principal_class, caller_tool
         FROM command_journal ORDER BY created_at DESC LIMIT 1",
    )
    .fetch_one(pool)
    .await
    .expect("read back latest journal row");
    (
        row.get::<String, _>(0),
        row.get::<Option<String>, _>(1),
        row.get::<Option<String>, _>(2),
        row.get::<Option<String>, _>(3),
        row.get::<Option<String>, _>(4),
    )
}

fn start_run_cmd() -> Command {
    // Use workflow paths from examples/ — CommandHandler compiles the plan
    // at handle time, so we need real YAML files. On compile failure the
    // handler still records the journal row first, so the audit assertion
    // works either way — but we give valid paths so the test doesn't
    // accidentally depend on specific error messaging.
    let manifest = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let workflow = manifest.join("../../../examples/workflows/workflow.yaml");
    let catalog = manifest.join("../../../examples/agents/agents.yaml");
    Command::StartRun(StartRunCmd {
        idea_id: IdeaId::new(),
        workflow_id: "wf-audit".into(),
        workflow_title: "Audit Workflow".into(),
        workspace_root: "/tmp/ws".into(),
        artifact_root: "/tmp/art".into(),
        delivery_configuration_json: None,
        workflow_yaml_path: workflow.to_string_lossy().into_owned(),
        agent_catalog_yaml_path: catalog.to_string_lossy().into_owned(),
        review_routing_json: None,
        rollout_contract_preflight_policy_json: None,
        closeout_readiness_mode: None,
    })
}

// ── MCP-side audit rows ─────────────────────────────────────────────────

#[tokio::test]
async fn test_command_journal_row_has_caller_mcp_for_runs_start() {
    let pool = test_pool().await;
    let handler = make_handler(pool.clone());

    let caller = CallerContext::mcp("op-1", &PrincipalClass::Operator, "runs.start");
    // The command itself may fail (fixture idea row doesn't exist), but
    // the journal insert happens first — that's what we're asserting.
    let _ = handler.handle(start_run_cmd(), caller).await;

    let (cmd_type, surface, pid, class, tool) = latest_row(&pool).await;
    assert_eq!(cmd_type, "StartRun");
    assert_eq!(surface.as_deref(), Some("mcp"));
    assert_eq!(pid.as_deref(), Some("op-1"));
    assert_eq!(class.as_deref(), Some("operator"));
    assert_eq!(tool.as_deref(), Some("runs.start"));
}

#[tokio::test]
async fn test_command_journal_row_has_caller_mcp_for_approvals_resolve() {
    let pool = test_pool().await;
    let handler = make_handler(pool.clone());

    let caller = CallerContext::mcp("op-2", &PrincipalClass::Operator, "approvals.resolve");
    let cmd = Command::ApproveStage(ApproveStageCmd {
        run_id: RunId::new(),
        stage_id: "state_6".into(),
        comment: None,
    });
    let _ = handler.handle(cmd, caller).await;

    let (cmd_type, surface, pid, class, tool) = latest_row(&pool).await;
    assert_eq!(cmd_type, "ApproveStage");
    assert_eq!(surface.as_deref(), Some("mcp"));
    assert_eq!(pid.as_deref(), Some("op-2"));
    assert_eq!(class.as_deref(), Some("operator"));
    assert_eq!(tool.as_deref(), Some("approvals.resolve"));
}

#[tokio::test]
async fn test_command_journal_row_has_caller_mcp_for_steward_run_analysis() {
    let pool = test_pool().await;
    let handler = make_handler(pool.clone());

    let caller = CallerContext::mcp("op-3", &PrincipalClass::Operator, "steward.run_analysis");
    let cmd = Command::RunStewardAnalysis(RunStewardAnalysisCmd {
        reason: "manual".into(),
        artifact_base: None,
    });
    // This command needs steward runtime infra that the minimal fixture
    // doesn't set up — it will fail during execute. That's fine: the
    // journal insert happens BEFORE execute and is what we're auditing.
    let _ = handler.handle(cmd, caller).await;

    let (cmd_type, surface, pid, class, tool) = latest_row(&pool).await;
    assert_eq!(cmd_type, "RunStewardAnalysis");
    assert_eq!(surface.as_deref(), Some("mcp"));
    assert_eq!(pid.as_deref(), Some("op-3"));
    assert_eq!(class.as_deref(), Some("operator"));
    assert_eq!(tool.as_deref(), Some("steward.run_analysis"));
}

#[tokio::test]
async fn override_artifact_contract_rejects_non_operator_at_command_boundary() {
    let pool = test_pool().await;
    let handler = make_handler(pool);
    let caller = CallerContext::mcp(
        "observer-1",
        &PrincipalClass::Observer,
        "artifacts.override_contract",
    );

    let result = handler
        .handle(
            Command::OverrideArtifactContract(OverrideArtifactContractCmd {
                run_id: RunId::new(),
                contract_id: "audit_report_v1".into(),
                override_type: "implementation_status".into(),
                from_status: "needs_code_fixes".into(),
                to_status: "implemented".into(),
                reason: "observer must not create canonical override truth".into(),
                source_artifacts: vec![],
                expires_at_stage: "state_11_manual_release".into(),
            }),
            caller,
        )
        .await;

    let error = match result {
        Ok(_) => panic!("shared CommandHandler path must reject non-operator overrides"),
        Err(error) => error,
    };
    assert!(
        error
            .to_string()
            .contains("OverrideArtifactContract requires operator principal"),
        "shared CommandHandler path must enforce override authorization, not only MCP edge code"
    );
}

// ── GraphQL-side audit rows ─────────────────────────────────────────────

#[tokio::test]
async fn test_command_journal_row_has_caller_graphql_for_start_run() {
    let pool = test_pool().await;
    let handler = make_handler(pool.clone());

    let caller = CallerContext::graphql("gql-op-1", &PrincipalClass::Operator, "startRun");
    let _ = handler.handle(start_run_cmd(), caller).await;

    let (cmd_type, surface, pid, class, tool) = latest_row(&pool).await;
    assert_eq!(cmd_type, "StartRun");
    assert_eq!(surface.as_deref(), Some("graphql"));
    assert_eq!(pid.as_deref(), Some("gql-op-1"));
    assert_eq!(class.as_deref(), Some("operator"));
    assert_eq!(tool.as_deref(), Some("startRun"));
}

#[tokio::test]
async fn test_command_journal_row_has_caller_graphql_for_approve_stage() {
    let pool = test_pool().await;
    let handler = make_handler(pool.clone());

    let caller = CallerContext::graphql("gql-op-2", &PrincipalClass::Operator, "approveStage");
    let cmd = Command::ApproveStage(ApproveStageCmd {
        run_id: RunId::new(),
        stage_id: "state_3".into(),
        comment: None,
    });
    let _ = handler.handle(cmd, caller).await;

    let (cmd_type, surface, pid, class, tool) = latest_row(&pool).await;
    assert_eq!(cmd_type, "ApproveStage");
    assert_eq!(surface.as_deref(), Some("graphql"));
    assert_eq!(pid.as_deref(), Some("gql-op-2"));
    assert_eq!(class.as_deref(), Some("operator"));
    assert_eq!(tool.as_deref(), Some("approveStage"));
}

// ── Schema-compatibility invariant ──────────────────────────────────────
//
// Pre-P029 rows (written before migration 011 added caller_* columns) show
// up as NULL in every caller_* column. The schema must allow NULL and
// downstream readers must handle the absent case without panicking.

#[tokio::test]
async fn test_command_journal_caller_columns_nullable_for_pre_p029_rows() {
    let pool = test_pool().await;

    // Write a row directly, leaving every P029 caller_* column NULL — this
    // mirrors the shape a row inserted by a pre-P029 daemon would have.
    let id = uuid::Uuid::new_v4().to_string();
    let now = Utc::now().to_rfc3339();
    sqlx::query(
        "INSERT INTO command_journal
         (id, command_type, payload_json, result_status, created_at,
          caller_surface, caller_principal_id, caller_principal_class, caller_tool)
         VALUES (?1, 'CancelRun', '{}', 'pending', ?2, NULL, NULL, NULL, NULL)",
    )
    .bind(&id)
    .bind(&now)
    .execute(&pool)
    .await
    .expect("INSERT with NULL caller_* columns must succeed (schema nullable)");

    // Also drive one real P029-shaped row so we can read both back.
    let handler = make_handler(pool.clone());
    let caller = CallerContext::mcp("op-post", &PrincipalClass::Operator, "runs.cancel");
    let _ = handler
        .handle(
            Command::CancelRun(CancelRunCmd {
                run_id: RunId::new(),
                request_id: Some(uuid::Uuid::new_v4().to_string()),
            }),
            caller,
        )
        .await;

    // Count pre-P029 rows (all caller_* NULL) — must be exactly one.
    let pre_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM command_journal
         WHERE caller_surface IS NULL
           AND caller_principal_id IS NULL
           AND caller_principal_class IS NULL
           AND caller_tool IS NULL",
    )
    .fetch_one(&pool)
    .await
    .expect("count pre-P029 rows");
    assert_eq!(
        pre_count, 1,
        "the synthetic pre-P029 row must still be present and queryable"
    );

    // Count P029-shaped rows (every caller_* populated) — must be exactly one.
    let post_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM command_journal
         WHERE caller_surface IS NOT NULL
           AND caller_principal_id IS NOT NULL
           AND caller_principal_class IS NOT NULL
           AND caller_tool IS NOT NULL",
    )
    .fetch_one(&pool)
    .await
    .expect("count post-P029 rows");
    assert_eq!(post_count, 1);

    // And CallerSurface::Mcp round-trips through the display impl as "mcp".
    assert_eq!(CallerSurface::Mcp.to_string(), "mcp");
    assert_eq!(CallerSurface::Graphql.to_string(), "graphql");
}

#[tokio::test]
async fn p083_mode_commands_replay_original_journal_without_repeating_writes() {
    const PRIMARY: &str = "11111111-1111-4111-8111-111111111111";
    const ALIAS: &str = "22222222-2222-4222-8222-222222222222";

    for tool in ["p083.rollback_execution", "p083.set_enforcement_mode"] {
        let pool = test_pool().await;
        let handler = make_handler(pool.clone());
        let command = |request_id: &str, reason: &str| match tool {
            "p083.rollback_execution" => Command::P083RollbackExecution(P083RollbackExecutionCmd {
                request_id: request_id.into(),
                target_enforcement_mode: "permissive".into(),
                reason: reason.into(),
            }),
            _ => Command::P083SetEnforcementMode(P083SetEnforcementModeCmd {
                request_id: request_id.into(),
                target_mode: "permissive".into(),
                reason: reason.into(),
            }),
        };
        let caller = |class: PrincipalClass, request_id: &str| {
            CallerContext::mcp("mode-operator", &class, tool).with_request_id(request_id)
        };
        let mut original_journal = None;
        for (request_id, reason) in [
            (PRIMARY, "original reason"),
            (PRIMARY, "same request retried"),
            (ALIAS, "same intent with a new request"),
        ] {
            let recorded = handler
                .handle(
                    command(request_id, reason),
                    caller(PrincipalClass::Operator, request_id),
                )
                .await
                .unwrap();
            let (mode, journal, canonical_request_id) = match recorded.result {
                CommandResult::P083RollbackExecutionScheduled {
                    rollback_mode: mode,
                    journal_id,
                    idempotency_request_id,
                }
                | CommandResult::P083EnforcementModeSet {
                    enforcement_mode: mode,
                    journal_id,
                    idempotency_request_id,
                } => (mode, journal_id, idempotency_request_id),
                _ => panic!("unexpected result for {tool}"),
            };
            assert_eq!(mode, "permissive");
            assert_eq!(canonical_request_id, PRIMARY);
            assert_eq!(
                &journal,
                original_journal.get_or_insert(recorded.journal_id)
            );
        }
        let denial = handler
            .handle(
                command(ALIAS, "unauthorized replay"),
                caller(PrincipalClass::Agent, ALIAS),
            )
            .await
            .err()
            .expect("agent cannot replay a mode command");
        assert_eq!(
            denial.to_string(),
            "forbidden: P083 lifecycle commands require operator principal"
        );

        let journal_rows: Vec<(String, String)> =
            sqlx::query_as("SELECT id, result_status FROM command_journal")
                .fetch_all(&pool)
                .await
                .unwrap();
        assert_eq!(
            journal_rows,
            vec![(original_journal.unwrap(), "completed".into())]
        );
        let leases: Vec<(String, String)> =
            sqlx::query_as("SELECT request_id, lease_state FROM command_idempotency")
                .fetch_all(&pool)
                .await
                .unwrap();
        assert_eq!(leases, vec![(PRIMARY.into(), "committed".into())]);
        let aliases: Vec<(String, String)> =
            sqlx::query_as("SELECT request_id, canonical_request_id FROM command_request_aliases")
                .fetch_all(&pool)
                .await
                .unwrap();
        assert_eq!(aliases, vec![(ALIAS.into(), PRIMARY.into())]);
        let audit_counts: (i64, i64) = sqlx::query_as(
            "SELECT (SELECT COUNT(*) FROM p083_rollback_audit),
                    (SELECT COUNT(*) FROM p083_enforcement_mode_transition_journal)",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        if tool == "p083.rollback_execution" {
            assert_eq!(audit_counts, (1, 0));
        } else {
            assert_eq!(audit_counts, (0, 1));
        }
    }
}

#[tokio::test]
async fn lifecycle_failure_commits_its_journal_and_rolls_back_if_the_journal_write_fails() {
    let request_id = "11111111-1111-4111-8111-111111111111";
    let reject_lease = "CREATE TRIGGER reject_update BEFORE UPDATE ON command_idempotency
                        BEGIN SELECT RAISE(ABORT, 'fixture rejected update'); END";
    let reject_journal = "CREATE TRIGGER reject_update BEFORE UPDATE ON command_journal
                          BEGIN SELECT RAISE(ABORT, 'fixture rejected update'); END";
    for fault in [None, Some(reject_lease), Some(reject_journal)] {
        let pool = test_pool().await;
        if let Some(trigger) = fault {
            sqlx::query(trigger).execute(&pool).await.unwrap();
        }
        let run_id = RunId::new();
        let caller = CallerContext::mcp("operator", &PrincipalClass::Operator, "runs.retry")
            .with_request_id(request_id);
        let error = make_handler(pool.clone())
            .handle(
                Command::RetryRun(domain::commands::RetryRunCmd {
                    run_id,
                    request_id: request_id.into(),
                }),
                caller,
            )
            .await
            .err()
            .expect("retrying a missing run must fail");
        let journal: Vec<(String, String)> =
            sqlx::query_as("SELECT result_status, error FROM command_journal")
                .fetch_all(&pool)
                .await
                .unwrap();
        let leases: Vec<(String, Option<String>)> =
            sqlx::query_as("SELECT lease_state, failure_code FROM command_idempotency")
                .fetch_all(&pool)
                .await
                .unwrap();
        if fault == Some(reject_journal) {
            assert!(format!("{error:#}").contains("fixture rejected update"));
            assert!(journal.is_empty());
            assert!(leases.is_empty());
        } else {
            let message = format!("RUN_NOT_FOUND: run {run_id} does not exist");
            assert_eq!(error.to_string(), message);
            assert_eq!(journal, [("failed".into(), message)]);
            let expected = if fault.is_some() {
                ("pending".into(), None)
            } else {
                ("failed".into(), Some("run_not_found".into()))
            };
            assert_eq!(leases, [expected]);
        }
    }
}
