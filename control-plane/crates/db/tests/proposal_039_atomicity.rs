#[path = "../../../test-support/carry-forward/storage.rs"]
#[allow(dead_code)]
mod continuation_fixture;
use db::repos::{
    run_continuation_commands::{self as commands, CommandIdentity},
    run_continuation_inputs::PreparedInput,
    run_continuation_witness as witness, run_continuations as c,
};
use domain::{
    ids::{ArtifactId, RunId},
    run::Run,
    run_carry_forward::{ContentDigest, EntryRole},
    run_carry_forward_api::RunContinuationCommandResultV1 as CommandResult,
};
use sqlx::PgPool;

const ACTIVATE: &str = "runs.continuation_activate";
const RECONCILE: &str = "runs.continuation_reconcile";
const REPLAY_HASH: &str = "not-revalidated-on-replay";
const ADVANCE_RUN: &str = "SELECT COUNT(*) FROM work_items WHERE kind='advance_run'";
const RUNS: &str = "SELECT COUNT(*) FROM runs";
const FENCE: &str = "SELECT disposition FROM run_execution_fences";

async fn open(url: &str) -> PgPool {
    pg_fixture::registered(url).await.unwrap()
}

async fn count(pool: &PgPool, sql: &'static str) -> i64 {
    pg_test_support::scalar!(i64; pool, sql)
}

async fn disposition(pool: &PgPool) -> String {
    pg_test_support::scalar!(String; pool, FENCE)
}

fn identity<'a>(request: &'a str, intent: &'a str, command: &'a str) -> CommandIdentity<'a> {
    CommandIdentity {
        caller_fingerprint: "operator",
        caller_request_id: request,
        command,
        intent_sha256: intent,
    }
}

fn reservation(source: RunId, caller: &str, observed: &str, reason: &str) -> c::Reservation {
    c::Reservation {
        source_run_id: source.to_string(),
        caller_fingerprint: caller.into(),
        caller_request_id: uuid::Uuid::new_v4().to_string(),
        intent_sha256: "a".repeat(64),
        plan_ref: "ignored".into(),
        plan_sha256: "b".repeat(64),
        target_ref: "ignored".into(),
        source_witness_sha256: observed.into(),
        reason: reason.into(),
    }
}

async fn activate(
    pool: &PgPool,
    op: &c::Continuation,
    run: &Run,
    manifest: &str,
    inputs: &[PreparedInput],
    identity: &CommandIdentity<'_>,
) -> anyhow::Result<CommandResult> {
    let (id, version) = (&op.operation_id, op.version);
    c::activate_checked_command(pool, id, version, manifest, run, inputs, identity).await
}

async fn reconcile(
    pool: &PgPool,
    op: &c::Continuation,
    version: i64,
    path: &str,
    hash: &str,
    identity: &CommandIdentity<'_>,
) -> anyhow::Result<CommandResult> {
    c::reconcile_prepared_command(pool, &op.operation_id, version, path, hash, identity).await
}

async fn prepared(pool: &PgPool) -> (c::Continuation, Run, PreparedInput) {
    let source = RunId::new();
    let idea = uuid::Uuid::new_v4();
    let artifact = ArtifactId::new();
    pg_test_support::execute!(pool, "INSERT INTO ideas(id,title,body,created_at) VALUES ($1,'Idea','Body','2026-09-20T00:00:00Z')", idea.to_string());
    pg_test_support::execute!(pool, "INSERT INTO runs(id,idea_id,status,workflow_id,workflow_title,workspace_root,artifact_root,started_at) VALUES ($1,$2,'blocked','w','W','/source','/source/meta','2026-09-20T00:00:00Z')", source.to_string(), idea.to_string());
    pg_test_support::execute!(pool, "INSERT INTO artifacts(id,run_id,stage_id,agent_id,name,contract_id,format,file_path,provider,created_at) VALUES ($1,$2,'s','writer','proposal_current','proposal_current','markdown','/source/meta/proposal.md','codex','2026-09-20T00:00:00Z')", artifact.to_string(), source.to_string());
    let hash = witness::observe(&mut pool.acquire().await.unwrap(), source, None)
        .await
        .unwrap();
    let request = reservation(source, "operator", &hash.as_str()[7..], "atomicity fixture");
    let op = c::reserve_checked(pool, &request, std::path::Path::new("/owned"))
        .await
        .unwrap();
    let claim = c::claim_preparation_for(pool, &op.operation_id)
        .await
        .unwrap()
        .unwrap();
    let op = continuation_fixture::finish_preparation(
        pool,
        &op.operation_id,
        claim.generation,
        "selected_inputs_and_target",
        "manifest.json",
    )
    .await;
    let mut successor = db::repos::runs::find_by_id(pool, source)
        .await
        .unwrap()
        .unwrap();
    successor.id = RunId(uuid::Uuid::parse_str(&op.reserved_successor_run_id).unwrap());
    successor.status = domain::run::RunStatus::Pending;
    successor.current_state = Some("fresh_review".into());
    successor.worktree_root = Some("/owned/checkout".into());
    successor.artifact_root = "/owned/meta".into();
    let input = PreparedInput {
        input_id: uuid::Uuid::new_v4(),
        ordinal: 0,
        role: EntryRole::ExecutionSeed,
        source_kind: "artifact".into(),
        source_id: artifact.0,
        source_run_id: source,
        original_artifact_id: artifact,
        source_schema: "proposal_current".into(),
        content_sha256: ContentDigest::of(b"proposal"),
        target_logical_name: "proposal_current".into(),
        target_relative_path: "proposals/current/proposal.md".into(),
        historical_relation: serde_json::json!({"status":"unproven"}),
    };
    (op, successor, input)
}

async fn assert_uncommitted(pool: &PgPool, op: &c::Continuation) {
    let now = c::find(pool, &op.operation_id).await.unwrap().unwrap();
    assert_eq!(now.phase, "prepared");
    assert_eq!(now.version, op.version);
    assert!(now.successor_run_id.is_none());
    assert_eq!(disposition(pool).await, "reserved");
    assert_eq!(count(pool, RUNS).await, 1);
    assert_eq!(count(pool, "SELECT COUNT(*) FROM run_continuation_inputs").await, 0);
    assert_eq!(count(pool, ADVANCE_RUN).await, 0);
    assert_eq!(count(pool, "SELECT COUNT(*) FROM run_continuation_commands").await, 1);
    assert_eq!(count(pool, "SELECT COUNT(*) FROM command_journal").await, 1);
}

/// Two runs, one `advance_run` item and a historical fence after one activation.
async fn assert_activated_once(pool: &PgPool) {
    assert_eq!(count(pool, RUNS).await, 2);
    assert_eq!(count(pool, ADVANCE_RUN).await, 1);
    assert_eq!(disposition(pool).await, "historical");
}

#[tokio::test]
async fn activation_rolls_back_every_durable_boundary_before_commit() {
    let pool = open("").await;
    let (op, run, input) = prepared(&pool).await;
    let request = uuid::Uuid::new_v4().to_string();
    let intent = "e".repeat(64);
    let identity = identity(&request, &intent, ACTIVATE);
    let store_id: uuid::Uuid = sqlx::query_scalar::<_, String>("SELECT current_setting('chainworks.store_id')")
        .fetch_one(&pool)
        .await
        .unwrap()
        .parse()
        .unwrap();
    for (event, table) in [
        (
            format!("INSERT ON public.publication_guards FOR EACH ROW WHEN (NEW.relation='run_continuation_inputs' AND NEW.store_id='{store_id}')"),
            "public.publication_guards",
        ),
        (
            format!("INSERT ON public.publication_guards FOR EACH ROW WHEN (NEW.relation='runs' AND NEW.store_id='{store_id}')"),
            "public.publication_guards",
        ),
        (
            format!("UPDATE ON public.publication_guards FOR EACH ROW WHEN (NEW.relation='run_continuation_inputs' AND NEW.store_id='{store_id}' AND NEW.facts->>'installed' IS DISTINCT FROM OLD.facts->>'installed')"),
            "public.publication_guards",
        ),
        (
            format!("INSERT ON public.work_items FOR EACH ROW WHEN (NEW.kind='advance_run' AND NEW.store_id='{store_id}')"),
            "public.work_items",
        ),
        (
            format!("UPDATE ON public.publication_guards FOR EACH ROW WHEN (NEW.relation='run_continuations' AND NEW.store_id='{store_id}' AND NEW.facts->>'phase'='activated' AND NEW.facts->>'phase' IS DISTINCT FROM OLD.facts->>'phase')"),
            "public.publication_guards",
        ),
        (
            format!("INSERT ON public.publication_guards FOR EACH ROW WHEN (NEW.relation='run_continuation_commands' AND NEW.store_id='{store_id}')"),
            "public.publication_guards",
        ),
    ] {
        let trig = format!("p039_fault_{}", uuid::Uuid::new_v4().simple());
        let sql = format!(
            "CREATE FUNCTION {trig}_fn() RETURNS TRIGGER LANGUAGE plpgsql AS $$ BEGIN RAISE EXCEPTION 'p039_injected_failure'; END; $$; \
             CREATE TRIGGER {trig} BEFORE {event} EXECUTE FUNCTION {trig}_fn();"
        );
        sqlx::raw_sql(sqlx::AssertSqlSafe(sql.clone())).execute(&pool).await.unwrap();
        let inputs = std::slice::from_ref(&input);
        let error = activate(&pool, &op, &run, &"d".repeat(64), inputs, &identity).await.unwrap_err();
        assert!(format!("{error:#}").contains("p039_injected_failure"), "{sql}: {error:#}");
        assert_uncommitted(&pool, &op).await;
        sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
            "DROP TRIGGER {trig} ON {table}; DROP FUNCTION {trig}_fn();"
        )))
        .execute(&pool)
        .await
        .unwrap();
    }
    activate(&pool, &op, &run, &"d".repeat(64), &[input], &identity).await.unwrap();
    assert_eq!(count(&pool, RUNS).await, 2);
}

#[tokio::test]
async fn lost_activation_response_replays_after_database_reopen_without_ttl_or_new_work() {
    let directory = tempfile::tempdir().unwrap();
    let url = directory.path().join("activation.db").display().to_string();
    let pool = open(&url).await;
    let (op, run, input) = prepared(&pool).await;
    let request = uuid::Uuid::new_v4().to_string();
    let intent = "e".repeat(64);
    let identity = identity(&request, &intent, ACTIVATE);
    let inputs = std::slice::from_ref(&input);
    let committed = activate(&pool, &op, &run, &"d".repeat(64), inputs, &identity).await.unwrap();
    pool.close().await;
    let pool = open(&url).await;
    // Replay is permanent and precedes source/file validation; there is no TTL lookup.
    let replay = activate(&pool, &op, &run, REPLAY_HASH, &[], &identity).await.unwrap();
    assert_eq!(committed.operation, replay.operation);
    assert_eq!(committed.journal_id, replay.journal_id);
    assert_eq!(
        replay.replay_of,
        Some(domain::run_carry_forward_api::ReplayOf::Accepted)
    );
    let original = commands::find(&pool, "operator", &request, identity.command, &intent)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(original, committed);
    assert_activated_once(&pool).await;
    assert_eq!(
        count(&pool, "SELECT COUNT(*) FROM run_continuation_inputs WHERE installed=1").await,
        1
    );
    pool.close().await;
}

#[tokio::test]
async fn projection_failure_after_activation_keeps_canonical_links_and_rebuild_is_not_dispatch() {
    let pool = open("").await;
    let (op, run, input) = prepared(&pool).await;
    let request = uuid::Uuid::new_v4().to_string();
    let intent = "e".repeat(64);
    let identity = identity(&request, &intent, ACTIVATE);
    let store_id: uuid::Uuid = sqlx::query_scalar::<_, String>("SELECT current_setting('chainworks.store_id')")
        .fetch_one(&pool)
        .await
        .unwrap()
        .parse()
        .unwrap();
    let trig = format!("p039_projection_failure_{}", uuid::Uuid::new_v4().simple());
    sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
        "CREATE FUNCTION {trig}_fn() RETURNS TRIGGER LANGUAGE plpgsql AS $$ BEGIN RAISE EXCEPTION 'p039_projection_unavailable'; END; $$; \
         CREATE TRIGGER {trig} BEFORE INSERT ON public.publication_guards FOR EACH ROW WHEN (NEW.relation='control_run_summaries' AND NEW.store_id='{store_id}') EXECUTE FUNCTION {trig}_fn();",
    )))
    .execute(&pool)
    .await
    .unwrap();
    let accepted = activate(&pool, &op, &run, &"d".repeat(64), &[input], &identity).await.unwrap();
    let error = db::repos::projections::rebuild_run_summary(&pool, run.id)
        .await
        .unwrap_err();
    assert!(
        format!("{error:#}")
            .contains("projections.rebuild_run_summary did not commit: write_failed"),
        "{error:#}"
    );
    let run_id = run.id.to_string();
    let stale = db::repos::projections::find_run_projection(&pool, &run_id)
        .await
        .unwrap()
        .unwrap();
    assert!(!stale.projection_present);
    let incoming = c::links(&pool, &run_id).await.unwrap().incoming.unwrap();
    let outgoing = c::links(&pool, &op.source_run_id)
        .await
        .unwrap()
        .outgoing
        .unwrap();
    assert_eq!(incoming.operation_id, op.operation_id);
    assert_eq!(incoming.phase, "activated");
    assert_eq!(outgoing.successor_run_id, Some(run_id.clone()));
    sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
        "DROP TRIGGER {trig} ON public.publication_guards; DROP FUNCTION {trig}_fn();"
    )))
    .execute(&pool)
    .await
    .unwrap();
    db::repos::projections::rebuild_run_summary(&pool, run.id)
        .await
        .unwrap();
    let fresh = db::repos::projections::find_run_projection(&pool, &run_id)
        .await
        .unwrap()
        .unwrap();
    assert!(fresh.projection_present);
    assert!(!fresh.projection_lag);
    let replay = activate(&pool, &op, &run, REPLAY_HASH, &[], &identity).await.unwrap();
    assert_eq!(accepted.operation, replay.operation);
    assert_eq!(accepted.journal_id, replay.journal_id);
    assert_activated_once(&pool).await;
    pool.close().await;
}

#[tokio::test]
async fn concurrent_operators_with_new_keys_create_one_live_reservation() {
    let pool = open("").await;
    let (old, _, _) = prepared(&pool).await;
    let abort = c::begin_abort(&pool, &old.operation_id, old.version)
        .await
        .unwrap();
    c::finish_abort(&pool, &old.operation_id, abort.version)
        .await
        .unwrap();
    let source = RunId(uuid::Uuid::parse_str(&old.source_run_id).unwrap());
    let hash = witness::observe(&mut pool.acquire().await.unwrap(), source, None)
        .await
        .unwrap();
    let barrier = std::sync::Arc::new(tokio::sync::Barrier::new(3));
    let mut tasks = vec![];
    for caller in ["operator-a", "operator-b"] {
        let pool = pool.clone();
        let barrier = barrier.clone();
        let hash = hash.clone();
        tasks.push(tokio::spawn(async move {
            let request = reservation(source, caller, &hash.as_str()[7..], "competing reservation");
            barrier.wait().await;
            c::reserve_checked(&pool, &request, std::path::Path::new("/owned")).await
        }));
    }
    barrier.wait().await;
    let mut accepted = 0;
    for task in tasks {
        match task.await.unwrap() {
            Ok(_) => accepted += 1,
            Err(error) => assert!(
                ["continuation_in_progress", "source_changed"]
                    .iter()
                    .any(|reason| error.to_string().contains(reason)),
                "{error:#}"
            ),
        }
    }
    assert_eq!(accepted, 1);
    assert_eq!(
        count(&pool, "SELECT COUNT(*) FROM run_continuations WHERE phase<>'aborted'").await,
        1
    );
    assert_eq!(count(&pool, "SELECT COUNT(*) FROM run_execution_fences").await, 1);
    assert_eq!(count(&pool, "SELECT COUNT(*) FROM work_items WHERE status='pending'").await, 1);
    assert_eq!(count(&pool, RUNS).await, 1);
}

#[tokio::test]
async fn explicit_reconciliation_restores_only_settled_hash_bound_complete_material() {
    let pool = open("").await;
    let (op, _, _) = prepared(&pool).await;
    let held_request = uuid::Uuid::new_v4().to_string();
    let held_intent = "f".repeat(64);
    let held = c::reconcile_command(
        &pool,
        &op.operation_id,
        op.version,
        Some(domain::run_carry_forward_api::ContinuationReasonCode::EffectOutcomeUnknown),
        &identity(&held_request, &held_intent, RECONCILE),
    )
    .await
    .unwrap();
    let version = held.operation.unwrap().version.get() as i64;
    let request = uuid::Uuid::new_v4().to_string();
    let intent = "e".repeat(64);
    let identity = identity(&request, &intent, RECONCILE);
    let path = format!("/owned/{}/manifest.json", op.operation_id);
    let (hash_a, hash_d) = ("a".repeat(64), "d".repeat(64));
    assert!(
        reconcile(&pool, &op, version, &path, &hash_a, &identity)
            .await
            .is_err(),
        "file existence without the verified effect receipt is not authority"
    );
    assert!(
        reconcile(&pool, &op, version, "/unowned/manifest.json", &hash_d, &identity)
            .await
            .is_err()
    );
    let restored = reconcile(&pool, &op, version, &path, &hash_d, &identity)
        .await
        .unwrap();
    assert_eq!(
        restored.operation.as_ref().unwrap().phase,
        domain::run_carry_forward_api::ContinuationPhase::Prepared
    );
    let replay = reconcile(&pool, &op, version, &path, &hash_d, &identity)
        .await
        .unwrap();
    assert_eq!(restored.operation, replay.operation);
    assert_eq!(restored.journal_id, replay.journal_id);
    let current = c::find(&pool, &op.operation_id).await.unwrap().unwrap();
    assert_eq!(current.manifest_ref.as_deref(), Some(path.as_str()));
    assert_eq!(current.generation, op.generation);
    assert!(!current.worker_claimed);
    assert_eq!(count(&pool, RUNS).await, 1);
    assert_eq!(
        count(&pool, "SELECT COUNT(*) FROM work_items WHERE status IN ('pending','running')").await,
        0
    );
    assert_eq!(disposition(&pool).await, "reserved");
}

#[cfg(test)]
use db::test_postgres as pg_fixture;
