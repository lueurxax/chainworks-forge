mod pg_fixture {
    include!(concat!(env!("CARGO_MANIFEST_DIR"), "/../db/src/test_postgres.rs"));
}
use sqlx::Row;

async fn test_pool() -> sqlx::PgPool {
    let pool = pg_fixture::open("")
        .await
        .expect("disposable PostgreSQL required");
    let writer = std::sync::Arc::new(db::writer::DbWriter::new(pool.clone()));
    db::writer::register_shared_writer(&pool, writer)
        .await
        .expect("test shared DbWriter registration failed");
    pool
}

async fn exec_ok(pool: &sqlx::PgPool, sql: &'static str) {
    sqlx::query(sql).execute(pool).await.unwrap();
}

async fn assert_exec(pool: &sqlx::PgPool, sql: &'static str, expect_ok: bool, what: &str) {
    let result = sqlx::query(sql).execute(pool).await;
    if expect_ok {
        assert!(result.is_ok(), "{what}: {result:?}");
    } else {
        assert!(result.is_err(), "{what}");
    }
}

async fn count_of(pool: &sqlx::PgPool, sql: &'static str) -> i64 {
    sqlx::query_scalar(sql).fetch_one(pool).await.unwrap()
}

async fn seed_run(pool: &sqlx::PgPool, idea: &str, run: &str) {
    sqlx::query("INSERT INTO ideas (id,title,body,status,created_at) VALUES ($1,'t','b','active','2026-06-01T00:00:00Z')")
        .bind(idea)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO runs (id,idea_id,status,workflow_id,workflow_title,workspace_root,artifact_root,started_at) VALUES ($1,$2,'running','wf','WF','/ws','/art','2026-06-01T00:00:00Z')")
        .bind(run)
        .bind(idea)
        .execute(pool)
        .await
        .unwrap();
}

async fn seed_baseline_sample(pool: &sqlx::PgPool, sample_id: &str, boot_id: &str) {
    sqlx::query("INSERT INTO durable_monotonic_clock_samples (sample_id,boot_id,baseline_generation,sample_state,monotonic_ms,observed_at_wall_clock,wall_clock_iso8601,clock_skew_ms,created_at) VALUES ($1,$2,1,'baseline',0,'2026-06-01T00:00:00Z','2026-06-01T00:00:00Z',0,'2026-06-01T00:00:00Z')")
        .bind(sample_id)
        .bind(boot_id)
        .execute(pool)
        .await
        .unwrap();
}

// ── required forge views & V-queries ────────────────────────────────────────

#[tokio::test]
async fn p083_required_forge_views_and_v_queries_matrix() {
    let pool = test_pool().await;
    for view in [
        "artifact_lineage",
        "command_idempotency",
        "command_request_aliases",
        "shutdown_interrupted_receipts",
        "shutdown_signal_side_effects",
        "cancel_late_output_overflow",
        "p083_enforcement_mode_state",
        "durable_monotonic_clock_samples",
        "provider_sessions",
        "provider_cancellation_intents",
    ] {
        let count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM pg_catalog.pg_views WHERE schemaname='forge' AND viewname=$1",
        )
        .bind(view)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(count, 1, "missing forge view: {view}");
    }

    for (label, sql) in [
        (
            "V1",
            "SELECT COUNT(*) FROM artifact_lineage WHERE artifact_role = 'report' AND active = 1 AND (report_kind IS NULL OR report_kind NOT IN ('proposal_current','proposal_revision_summary','proposal_feedback_coverage','review_summary','run_report','release_receipt','evidence_pack'))",
        ),
        (
            "V2",
            "SELECT COUNT(*) FROM (SELECT principal_id, request_id, lease_generation, COUNT(*) as cnt FROM command_idempotency GROUP BY principal_id, request_id, lease_generation HAVING COUNT(*) > 1)",
        ),
        (
            "V3",
            "SELECT COUNT(*) FROM shutdown_interrupted_receipts WHERE (interrupted_state = 'queued_no_signal' AND queue_rank IS NULL) OR (interrupted_state <> 'queued_no_signal' AND queue_rank IS NOT NULL)",
        ),
        (
            "V4",
            "SELECT COUNT(*) FROM (SELECT scope, normalized_run_id, normalized_provider_session_id, cancellation_epoch, overflow_kind, COUNT(*) as cnt FROM cancel_late_output_overflow GROUP BY scope, normalized_run_id, normalized_provider_session_id, cancellation_epoch, overflow_kind HAVING COUNT(*) > 1)",
        ),
        (
            "V5",
            "SELECT COUNT(*) FROM p083_enforcement_mode_transition_journal WHERE transition_state = 'transitioning' AND commit_marker IS NOT NULL",
        ),
        (
            "V7",
            "SELECT COUNT(*) FROM provider_cancellation_intents WHERE intent_state IN ('shutdown_started','settled') AND shutdown_epoch IS NULL",
        ),
    ] {
        assert_eq!(count_of(&pool, sql).await, 0, "{label} must return zero rows on fresh DB");
    }
}

// ── pinned gate_check.py H003 / H008 tests ──────────────────────────────────

#[tokio::test]
async fn p083_h003_artifact_lineage_migration_is_create_table_posture() {
    use sha2::{Digest, Sha256};
    let pool = test_pool().await;
    let column: (String, bool) = sqlx::query_as(
        "SELECT a.atttypid::regtype::text, a.attnotnull
           FROM pg_catalog.pg_attribute a
          WHERE a.attrelid='forge.artifact_lineage'::regclass
            AND a.attname='report_kind' AND a.attnum > 0 AND NOT a.attisdropped",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(column, ("text".into(), false));

    let rows = db::repos::rollout_contract_checks::p083_migration_readback(&pool)
        .await
        .unwrap();
    assert_eq!(rows.len(), 8);
    let mut identities = Sha256::new();
    for row in rows {
        assert_eq!(row.state, "applied");
        assert_eq!(row.verification_query_result, "zero_rows");
        assert!(row.applied_at.is_some());
        identities.update(format!("{} {}\n", row.filename, row.sha256));
    }
    assert_eq!(
        format!("{:x}", identities.finalize()),
        "2e38e7f2459921ec1f3483f890afddd6c618fe448bf4ea3ce6a5dd50f431d2dd"
    );
}

#[tokio::test]
async fn p083_h003_supported_store_has_no_preexisting_artifact_lineage_rows() {
    let pool = test_pool().await;
    assert_eq!(
        count_of(&pool, "SELECT COUNT(*) FROM artifact_lineage").await,
        0,
        "P083-HARDEN-003 supported stores start with no artifact_lineage rows before P083 enforcement"
    );
}

#[tokio::test]
async fn cancel_late_output_overflow_concurrent_writers_accumulate_one_latch_key() {
    let pool = test_pool().await;
    let writers = 8;
    let mut tasks = tokio::task::JoinSet::new();
    for _ in 0..writers {
        let pool = pool.clone();
        tasks.spawn(async move {
            db::repos::cancel_late_output_overflow::record_overflow_latch(
                &pool, "session", Some("Run-H008 "), Some(" Sess-H008"), 7, "message_count", 1, 128,
            )
            .await
        });
    }
    while let Some(result) = tasks.join_next().await {
        result.expect("writer task panicked").expect("writer failed");
    }

    let row = sqlx::query(
        "SELECT COUNT(*) AS row_count,
                SUM(dropped_message_count)::bigint AS dropped_messages,
                SUM(dropped_byte_count)::bigint AS dropped_bytes,
                MIN(projection_mutation_blocked) AS min_projection_mutation_blocked
           FROM cancel_late_output_overflow
          WHERE scope='session'
            AND normalized_run_id='run-h008'
            AND normalized_provider_session_id='sess-h008'
            AND cancellation_epoch=7
            AND overflow_kind='message_count'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(row.try_get::<i64, _>("row_count").unwrap(), 1);
    assert_eq!(row.try_get::<i64, _>("dropped_messages").unwrap(), writers);
    assert_eq!(row.try_get::<i64, _>("dropped_bytes").unwrap(), writers * 128);
    assert_eq!(
        row.try_get::<i64, _>("min_projection_mutation_blocked").unwrap(),
        1,
        "H008 concurrent late-output writers must leave active projections blocked"
    );
}

// ── schema check/unique constraints ─────────────────────────────────────────

#[tokio::test]
async fn p083_schema_constraints_matrix() {
    let pool = test_pool().await;
    for i in 1..=6 {
        seed_run(&pool, &format!("idea-al{i}"), &format!("run-al{i}")).await;
    }
    for i in 1..=2 {
        seed_run(&pool, &format!("idea-ps{i}"), &format!("run-ps{i}")).await;
    }

    let cases: &[(&'static str, bool, &'static str)] = &[
        // artifact_lineage
        ("INSERT INTO artifact_lineage (artifact_id,run_id,artifact_role,active,created_at) VALUES ('art-1','run-al1','evidence',1,'2026-06-01T00:00:00Z')", true, "non-report null report_kind"),
        ("INSERT INTO artifact_lineage (artifact_id,run_id,artifact_role,active,report_kind,created_at) VALUES ('art-2','run-al2','report',1,'run_report','2026-06-01T00:00:00Z')", true, "active report valid kind"),
        ("INSERT INTO artifact_lineage (artifact_id,run_id,artifact_role,active,report_kind,created_at) VALUES ('art-3','run-al3','report',1,NULL,'2026-06-01T00:00:00Z')", false, "active report NULL kind"),
        ("INSERT INTO artifact_lineage (artifact_id,run_id,artifact_role,active,report_kind,created_at) VALUES ('art-4','run-al4','report',1,'some_unknown_kind','2026-06-01T00:00:00Z')", false, "active report unknown kind"),
        ("INSERT INTO artifact_lineage (artifact_id,run_id,artifact_role,active,report_kind,created_at) VALUES ('art-5','run-al5','report',0,NULL,'2026-06-01T00:00:00Z')", true, "inactive report NULL kind"),
        ("INSERT INTO artifact_lineage (artifact_id,run_id,artifact_role,active,report_kind,created_at) VALUES ('art-6a','run-al6','report',1,'run_report','2026-06-01T00:00:00Z')", true, "first active run_report"),
        ("INSERT INTO artifact_lineage (artifact_id,run_id,artifact_role,active,report_kind,created_at) VALUES ('art-6b','run-al6','report',1,'run_report','2026-06-01T00:00:00Z')", false, "duplicate active report_kind per run"),
        // command_idempotency
        ("INSERT INTO command_idempotency (principal_id,request_id,command,intent_hash,lease_generation,lease_state,acquired_at,expires_at) VALUES ('p1','r1','runs.cancel','h1',1,'invalid_state','2026-06-01T00:00:00Z','2026-06-01T00:02:00Z')", false, "invalid lease_state"),
        ("INSERT INTO command_idempotency (principal_id,request_id,command,intent_hash,lease_generation,lease_state,acquired_at,expires_at) VALUES ('p1','r1','runs.cancel','h1',1,'pending','2026-06-01T00:00:00Z','2026-06-01T00:02:00Z')", true, "first pending lease"),
        ("INSERT INTO command_idempotency (principal_id,request_id,command,intent_hash,lease_generation,lease_state,acquired_at,expires_at) VALUES ('p1','r1','runs.cancel','h1',2,'pending','2026-06-01T00:00:00Z','2026-06-01T00:02:00Z')", false, "duplicate active lease"),
        // shutdown_interrupted_receipts
        ("INSERT INTO shutdown_interrupted_receipts (receipt_id,provider_session_id,shutdown_epoch,receipt_generation,interrupted_state,queue_rank,created_at) VALUES ('rcpt-1','sess-1',1,1,'queued_no_signal',NULL,'2026-06-01T00:00:00Z')", false, "queued_no_signal NULL queue_rank"),
        ("INSERT INTO shutdown_interrupted_receipts (receipt_id,provider_session_id,shutdown_epoch,receipt_generation,interrupted_state,queue_rank,created_at) VALUES ('rcpt-2','sess-1',1,1,'grace_deadline_expired',5,'2026-06-01T00:00:00Z')", false, "non-queued non-null queue_rank"),
        ("INSERT INTO shutdown_interrupted_receipts (receipt_id,provider_session_id,shutdown_epoch,receipt_generation,interrupted_state,queue_rank,created_at) VALUES ('rcpt-3','sess-1',1,1,'queued_no_signal',1,'2026-06-01T00:00:00Z')", true, "queued_no_signal valid rank"),
        ("INSERT INTO shutdown_interrupted_receipts (receipt_id,provider_session_id,shutdown_epoch,receipt_generation,interrupted_state,queue_rank,created_at) VALUES ('rcpt-4','sess-1',1,1,'grace_deadline_expired',NULL,'2026-06-01T00:00:00Z')", true, "grace_deadline_expired NULL rank"),
        // shutdown_signal_side_effects
        ("INSERT INTO shutdown_signal_side_effects (signal_effect_id,provider_session_id,shutdown_epoch,process_id,process_start_identity,signal_kind,generation,intent_state) VALUES ('sse-1','sess-1',1,12345,'hash-abc','graceful',1,'planned')", true, "first signal effect"),
        ("INSERT INTO shutdown_signal_side_effects (signal_effect_id,provider_session_id,shutdown_epoch,process_id,process_start_identity,signal_kind,generation,intent_state) VALUES ('sse-2','sess-1',1,12345,'hash-abc','graceful',1,'issued')", false, "duplicate signal generation"),
        // cancel_late_output_overflow
        ("INSERT INTO cancel_late_output_overflow (overflow_id,scope,run_id,provider_session_id,cancellation_epoch,overflow_kind,latched_at,updated_at) VALUES ('ov-1','session','run-x','sess-x',1,'message_count','2026-06-01T00:00:00Z','2026-06-01T00:00:00Z')", true, "first latch key"),
        ("INSERT INTO cancel_late_output_overflow (overflow_id,scope,run_id,provider_session_id,cancellation_epoch,overflow_kind,latched_at,updated_at) VALUES ('ov-2','session','run-x','sess-x',1,'message_count','2026-06-01T00:00:00Z','2026-06-01T00:00:00Z')", false, "duplicate latch key"),
        // enforcement tables
        ("INSERT INTO p083_enforcement_mode_state (state_id,enforcement_mode,mode_reason,effective_at,updated_at) VALUES ('s1','unknown_mode','test','2026-06-01T00:00:00Z','2026-06-01T00:00:00Z')", false, "invalid enforcement_mode"),
        ("INSERT INTO p083_enforcement_mode_transition_journal (journal_id,from_mode,to_mode,transition_state,principal_id,request_id,initiated_at) VALUES ('j1','disabled','permissive','transitioning','op','req-1','2026-06-01T00:00:00Z')", true, "valid transitioning row"),
        ("INSERT INTO p083_rollback_audit (audit_id,action,status,target_enforcement_mode,reason,principal_id,request_id,audited_at) VALUES ('audit-valid','enforce_to_permissive','pass','permissive','operator rollback','operator','req-1','2026-06-01T00:00:00Z')", true, "valid rollback audit target"),
        ("INSERT INTO p083_rollback_audit (audit_id,action,status,target_enforcement_mode,reason,principal_id,request_id,audited_at) VALUES ('audit-invalid','enforce_to_permissive','pass','enforce','operator rollback','operator','req-2','2026-06-01T00:00:00Z')", false, "invalid rollback audit target"),
        // durable_monotonic_clock_samples
        ("INSERT INTO durable_monotonic_clock_samples (sample_id,boot_id,baseline_generation,sample_state,monotonic_ms,observed_at_wall_clock,wall_clock_iso8601,created_at) VALUES ('smp-1','boot-1',1,'invalid_state',12345,'2026-06-01T00:00:00Z','2026-06-01T00:00:00Z','2026-06-01T00:00:00Z')", false, "invalid sample_state"),
        ("INSERT INTO durable_monotonic_clock_samples (sample_id,boot_id,baseline_generation,sample_state,monotonic_ms,observed_at_wall_clock,wall_clock_iso8601,clock_skew_ms,created_at) VALUES ('smp-2','boot-1',1,'baseline',0,'2026-06-01T00:00:00Z','2026-06-01T00:00:00Z',0,'2026-06-01T00:00:00Z')", true, "baseline sample accepted"),
        ("INSERT INTO durable_monotonic_clock_samples (sample_id,boot_id,baseline_generation,sample_state,monotonic_ms,observed_at_wall_clock,wall_clock_iso8601,clock_skew_ms,created_at) VALUES ('smp-gen-1','boot-uniq',1,'baseline',0,'2026-06-01T00:00:00Z','2026-06-01T00:00:00Z',0,'2026-06-01T00:00:00Z')", true, "first boot baseline gen"),
        ("INSERT INTO durable_monotonic_clock_samples (sample_id,boot_id,baseline_generation,sample_state,monotonic_ms,observed_at_wall_clock,wall_clock_iso8601,clock_skew_ms,created_at) VALUES ('smp-gen-2','boot-uniq',1,'baseline',1,'2026-06-01T00:00:01Z','2026-06-01T00:00:01Z',0,'2026-06-01T00:00:01Z')", false, "duplicate boot baseline gen"),
        // provider_sessions and cancellation_intents
        ("INSERT INTO provider_sessions (provider_session_id,run_id,provider,process_fate,created_at,updated_at) VALUES ('psess-1','run-ps1','codex','invalid_fate','2026-06-01T00:00:00Z','2026-06-01T00:00:00Z')", false, "invalid process_fate"),
        ("INSERT INTO provider_sessions (provider_session_id,run_id,provider,created_at,updated_at) VALUES ('psess-2','run-ps2','codex','2026-06-01T00:00:00Z','2026-06-01T00:00:00Z')", true, "default process_fate"),
        ("INSERT INTO provider_cancellation_intents (provider_session_id,cancellation_epoch,intent_state,reason,requested_at_monotonic_ms,requested_at_wall_clock) VALUES ('sess-1',1,'requested','bad_reason',1000,'2026-06-01T00:00:00Z')", false, "invalid cancellation reason"),
        ("INSERT INTO provider_cancellation_intents (provider_session_id,cancellation_epoch,intent_state,reason,requested_at_monotonic_ms,requested_at_wall_clock) VALUES ('sess-1',1,'held','operator_cancel',1000,'2026-06-01T00:00:00Z')", true, "held valid reason"),
    ];
    for &(sql, expect_ok, what) in cases {
        assert_exec(&pool, sql, expect_ok, what).await;
    }

    let fate: String = sqlx::query_scalar(
        "SELECT process_fate FROM provider_sessions WHERE provider_session_id='psess-2'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(fate, "running");

    exec_ok(
        &pool,
        "INSERT INTO cancel_late_output_overflow (overflow_id,scope,run_id,provider_session_id,cancellation_epoch,overflow_kind,latched_at,updated_at) VALUES ('ov-3','run','Run-Upper ','Sess-UPPER ',2,'run_bytes','2026-06-01T00:00:00Z','2026-06-01T00:00:00Z')",
    )
    .await;
    let row = sqlx::query(
        "SELECT normalized_run_id, normalized_provider_session_id FROM cancel_late_output_overflow WHERE overflow_id='ov-3'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(row.try_get::<String, _>("normalized_run_id").unwrap(), "run-upper");
    assert_eq!(row.try_get::<String, _>("normalized_provider_session_id").unwrap(), "sess-upper");
}

// ── repos round-trips ───────────────────────────────────────────────────────

#[tokio::test]
async fn command_idempotency_lifecycle_and_alias_round_trip() {
    use db::repos::command_idempotency;
    let pool = test_pool().await;

    let acquire = || {
        command_idempotency::acquire(
            &pool, "principal-1", "req-1", "runs.cancel", "hash-abc", 1, "2026-12-31T00:00:00Z",
        )
    };
    assert!(acquire().await.unwrap());
    assert!(!acquire().await.unwrap());
    assert!(command_idempotency::commit(&pool, "principal-1", "req-1", 1, r#"{"result":"ok"}"#).await.unwrap());
    let lease = command_idempotency::find_active_by_request(&pool, "principal-1", "req-1").await.unwrap().unwrap();
    assert_eq!(lease.lease_state, "committed");
    assert_eq!(lease.outcome_json.as_deref(), Some(r#"{"result":"ok"}"#));

    command_idempotency::acquire(
        &pool, "principal-2", "req-2", "runs.retry", "hash-xyz", 1, "2026-12-31T00:00:00Z",
    )
    .await
    .unwrap();
    assert!(command_idempotency::fail_lease(&pool, "principal-2", "req-2", 1, "CONFLICT").await.unwrap());
    assert!(command_idempotency::abandon(&pool, "principal-2", "req-2", 1).await.unwrap());
    assert!(command_idempotency::find_active_by_request(&pool, "principal-2", "req-2").await.unwrap().is_none());

    let alias = || {
        command_idempotency::insert_alias(
            &pool, "principal-3", "approvals.resolve", "hash-111", "req-new", "req-canonical",
        )
    };
    assert!(alias().await.is_err());
    assert!(command_idempotency::acquire(
        &pool, "principal-3", "req-canonical", "approvals.resolve", "hash-111", 1, "2026-12-31T00:00:00Z",
    ).await.unwrap());
    assert!(command_idempotency::commit(&pool, "principal-3", "req-canonical", 1, r#"{"result":"ok"}"#).await.unwrap());
    alias().await.unwrap();
    assert_eq!(
        command_idempotency::find_canonical_by_alias(&pool, "principal-3", "approvals.resolve", "hash-111", "req-new")
            .await
            .unwrap()
            .as_deref(),
        Some("req-canonical")
    );
}

#[tokio::test]
async fn provider_sessions_and_cancellation_intents_repo_round_trip() {
    use db::repos::provider_sessions;
    let pool = test_pool().await;
    seed_run(&pool, "idea-repo1", "run-repo1").await;
    seed_run(&pool, "idea-repo2", "run-repo2").await;
    seed_baseline_sample(&pool, "baseline-cancel-1", "boot-cancel").await;

    provider_sessions::insert(&pool, "psess-repo1", "run-repo1", None, "codex").await.unwrap();
    let s1 = provider_sessions::find_by_id(&pool, "psess-repo1").await.unwrap().unwrap();
    assert_eq!((s1.provider.as_str(), s1.lifecycle_state.as_str(), s1.process_fate.as_str()), ("codex", "registered", "running"));

    provider_sessions::insert(&pool, "psess-repo2", "run-repo2", None, "claude").await.unwrap();
    provider_sessions::insert_cancellation_intent(&pool, "psess-repo2", 1, "operator_cancel", 1000, None).await.unwrap();
    assert!(provider_sessions::hold_identity_ambiguous(&pool, "psess-repo2", 1).await.unwrap());
    assert_eq!(provider_sessions::find_by_id(&pool, "psess-repo2").await.unwrap().unwrap().process_fate, "identity_ambiguous");
    assert!(provider_sessions::find_identity_ambiguous(&pool).await.unwrap().iter().any(|s| s.provider_session_id == "psess-repo2"));

    provider_sessions::insert_cancellation_intent(&pool, "sess-t1", 1, "backpressure_cutoff", 2000, None).await.unwrap();
    assert!(provider_sessions::update_cancellation_intent_state(&pool, "sess-t1", 1, "shutdown_started", Some(42)).await.unwrap());
    let active = provider_sessions::find_active_cancellation_intent(&pool, "sess-t1").await.unwrap().unwrap();
    assert_eq!((active.intent_state.as_str(), active.shutdown_epoch), ("shutdown_started", Some(42)));

    provider_sessions::insert_cancellation_intent(&pool, "sess-baseline", 1, "operator_cancel", 1000, Some("baseline-cancel-1")).await.unwrap();
    assert_eq!(
        provider_sessions::find_active_cancellation_intent(&pool, "sess-baseline").await.unwrap().unwrap().baseline_sample_id.as_deref(),
        Some("baseline-cancel-1")
    );
}

#[tokio::test]
async fn shutdown_receipts_and_signals_repo_lifecycle() {
    use db::repos::shutdown_receipts;
    let pool = test_pool().await;
    seed_baseline_sample(&pool, "baseline-signal-1", "boot-signal").await;

    shutdown_receipts::insert_interrupted_receipt(&pool, "rcpt-1", "sess-s1", 1, 1, "grace_deadline_expired", None).await.unwrap();
    let rs = shutdown_receipts::find_receipts_by_session(&pool, "sess-s1").await.unwrap();
    assert_eq!(rs.len(), 1);
    assert_eq!(rs[0].interrupted_state, "grace_deadline_expired");
    assert!(rs[0].queue_rank.is_none() && rs[0].recovered_at.is_none());

    shutdown_receipts::insert_interrupted_receipt(&pool, "rcpt-2", "sess-s2", 1, 1, "queued_no_signal", Some(3)).await.unwrap();
    assert_eq!(shutdown_receipts::find_receipt_by_key(&pool, "sess-s2", 1, 1).await.unwrap().unwrap().queue_rank, Some(3));

    shutdown_receipts::insert_interrupted_receipt(&pool, "rcpt-3", "sess-s3", 1, 1, "shutdown_interrupted", None).await.unwrap();
    assert!(shutdown_receipts::mark_receipt_recovered(&pool, "rcpt-3").await.unwrap());
    assert!(shutdown_receipts::find_receipt_by_key(&pool, "sess-s3", 1, 1).await.unwrap().unwrap().recovered_at.is_some());

    // baseline_sample_id preserved
    shutdown_receipts::insert_signal_planned(&pool, "sig-baseline", "sess-baseline", 1, 12345, "hash-baseline", "graceful", 1, Some("baseline-signal-1")).await.unwrap();
    assert_eq!(
        shutdown_receipts::find_active_signal(&pool, "sess-baseline", 1, "graceful", 1).await.unwrap().unwrap().baseline_sample_id.as_deref(),
        Some("baseline-signal-1")
    );

    // planned -> dispatching -> issued -> observed (with CAS duplicate suppression)
    shutdown_receipts::insert_signal_planned(&pool, "sig-1", "sess-sg1", 1, 12345, "boot-abc", "graceful", 1, None).await.unwrap();
    assert_eq!(shutdown_receipts::find_active_signal(&pool, "sess-sg1", 1, "graceful", 1).await.unwrap().unwrap().intent_state, "planned");
    assert!(shutdown_receipts::mark_signal_dispatching(&pool, "sess-sg1", 1, "graceful", 1).await.unwrap());
    assert!(!shutdown_receipts::mark_signal_dispatching(&pool, "sess-sg1", 1, "graceful", 1).await.unwrap());
    assert_eq!(shutdown_receipts::find_active_signal(&pool, "sess-sg1", 1, "graceful", 1).await.unwrap().unwrap().intent_state, "dispatching");
    assert!(shutdown_receipts::mark_signal_issued(&pool, "sess-sg1", 1, "graceful", 1, 99000).await.unwrap());
    assert!(shutdown_receipts::mark_signal_observed(&pool, "sess-sg1", 1, "graceful", 1, 102000).await.unwrap());
    assert!(shutdown_receipts::find_active_signal(&pool, "sess-sg1", 1, "graceful", 1).await.unwrap().is_none());

    // dispatching row remains active and cannot be re-claimed on recovery
    shutdown_receipts::insert_signal_planned(&pool, "sig-r1", "sess-rec1", 5, 88888, "boot-rec", "graceful", 1, None).await.unwrap();
    assert!(shutdown_receipts::mark_signal_dispatching(&pool, "sess-rec1", 5, "graceful", 1).await.unwrap());
    assert_eq!(shutdown_receipts::find_active_signal(&pool, "sess-rec1", 5, "graceful", 1).await.unwrap().unwrap().intent_state, "dispatching");
    assert!(!shutdown_receipts::mark_signal_dispatching(&pool, "sess-rec1", 5, "graceful", 1).await.unwrap());

    // identity_mismatch transition
    shutdown_receipts::insert_signal_planned(&pool, "sig-2", "sess-sg2", 1, 9999, "boot-xyz", "kill", 1, None).await.unwrap();
    assert!(shutdown_receipts::mark_signal_identity_mismatch(&pool, "sess-sg2", 1, "kill", 1, Some("PID_MISMATCH")).await.unwrap());
    let sigs = shutdown_receipts::find_signals_by_session(&pool, "sess-sg2").await.unwrap();
    assert_eq!((sigs[0].intent_state.as_str(), sigs[0].error_code.as_deref()), ("identity_mismatch", Some("PID_MISMATCH")));
}

// ── P083 metrics registration & domain conformance ──────────────────────────

#[test]
fn p083_required_metrics_and_domain_conformance() {
    use db::metrics::{
        self, get_counter, record_p083_artifact_lineage_projection_integrity,
        record_p083_cancel_late_output_dropped, record_p083_cancel_late_output_overflow,
        record_p083_command_idempotency_lease_acquire, record_p083_command_idempotency_replay,
        record_p083_enforcement_mode_transition, record_p083_provider_cancellation_intent,
        record_p083_provider_session_lifecycle, record_p083_rollback_execution,
        record_p083_rollout_contract_lint, record_p083_rollout_contract_run_start_block,
        record_p083_shutdown_duplicate_signal_suppressed, record_p083_shutdown_interrupted_receipt,
        P083_REQUIRED_METRICS,
    };

    for m in [
        "artifact_lineage_projection_integrity_total",
        "provider_session_lifecycle_total",
        "command_idempotency_lease_acquire_total",
        "command_idempotency_replay_total",
        "shutdown_interrupted_receipt_total",
        "shutdown_duplicate_signal_suppressed_total",
        "cancel_late_output_overflow_total",
        "cancel_late_output_dropped_total",
        "rollout_contract_lint_total",
        "rollout_contract_run_start_block_total",
        "p083_enforcement_mode_transition_total",
        "p083_rollback_execution_total",
        "provider_cancellation_intent_total",
    ] {
        assert!(P083_REQUIRED_METRICS.contains(&m), "P083_REQUIRED_METRICS missing: {m}");
    }

    let check = |key: &str, f: &dyn Fn()| {
        let before = get_counter(key);
        f();
        assert!(get_counter(key) > before, "metric did not record exact labels: {key}");
    };

    check("artifact_lineage_projection_integrity_total:surface=graphql,state=fresh", &|| record_p083_artifact_lineage_projection_integrity("graphql", "fresh"));
    check("provider_session_lifecycle_total:provider=codex,lifecycle_state=registered", &|| record_p083_provider_session_lifecycle("codex", "registered"));
    check("provider_session_lifecycle_total:provider=claude,lifecycle_state=live", &|| record_p083_provider_session_lifecycle("claude", "live"));
    check("command_idempotency_lease_acquire_total:command=runs.cancel,outcome=acquired", &|| record_p083_command_idempotency_lease_acquire("runs.cancel", "acquired"));
    check("command_idempotency_replay_total:command=approvals.resolve,outcome=replayed", &|| record_p083_command_idempotency_replay("approvals.resolve", "replayed"));
    check("shutdown_interrupted_receipt_total:provider=codex,interrupted_state=grace_deadline_expired", &|| record_p083_shutdown_interrupted_receipt("codex", "grace_deadline_expired"));
    check("shutdown_duplicate_signal_suppressed_total:provider=claude", &|| record_p083_shutdown_duplicate_signal_suppressed("claude"));
    check("cancel_late_output_overflow_total:provider=codex,scope=session,overflow_kind=message_count", &|| record_p083_cancel_late_output_overflow("codex", "session", "message_count"));
    check("cancel_late_output_dropped_total:provider=antigravity,scope=run,overflow_kind=session_bytes", &|| record_p083_cancel_late_output_dropped("antigravity", "run", "session_bytes"));
    check("rollout_contract_lint_total:proposal_id=P083,status=pass", &|| record_p083_rollout_contract_lint("P083", "pass", None));
    check("rollout_contract_run_start_block_total:proposal_id=P083,reason=hold_condition_present,enforcement_mode=permissive", &|| record_p083_rollout_contract_run_start_block("P083", "hold_condition_present", "permissive"));
    check("p083_enforcement_mode_transition_total:transition=disabled_to_permissive,enforcement_mode=permissive", &|| record_p083_enforcement_mode_transition("disabled_to_permissive", "permissive"));
    check("p083_enforcement_mode_transition_total:transition=disabled_to_enforce_denied,enforcement_mode=disabled", &|| record_p083_enforcement_mode_transition("disabled_to_enforce_denied", "disabled"));
    check("p083_rollback_execution_total:action=rollback_disable,status=pass,reason=gate_failed", &|| record_p083_rollback_execution("rollback_disable", "pass", "gate_failed"));
    check("provider_cancellation_intent_total:provider=codex,intent_state=requested,cancellation_reason=operator_cancel", &|| record_p083_provider_cancellation_intent("codex", "requested", "operator_cancel"));
    check("provider_cancellation_intent_total:provider=claude,intent_state=shutdown_started,cancellation_reason=shutdown_recovery", &|| record_p083_provider_cancellation_intent("claude", "shutdown_started", "shutdown_recovery"));
    check("provider_cancellation_intent_total:provider=codex,intent_state=held,cancellation_reason=backpressure_cutoff", &|| record_p083_provider_cancellation_intent("codex", "held", "backpressure_cutoff"));

    for name in [
        "artifact_lineage_projection_integrity_total",
        "command_idempotency_lease_acquire_total",
        "provider_cancellation_intent_total",
        "p083_enforcement_mode_transition_total",
    ] {
        assert!(metrics::get_counter(name) > 0, "{name} must be recorded");
    }
}
