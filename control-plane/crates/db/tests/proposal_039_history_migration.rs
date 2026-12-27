//! Expanded carry-forward history survives a PostgreSQL owner restart.
use sqlx::Row;

#[tokio::test]
async fn postgres_preserves_expanded_ordinal_bound_to_512() {
    let dir = tempfile::tempdir().unwrap();
    let name = dir.path().join("history").to_string_lossy().into_owned();
    let pool = pg_fixture::registered(&name).await.unwrap();

    let idea_prep = "01999999-0000-7000-8000-000000000001";
    let idea_act = "01999999-0000-7000-8000-000000000002";
    let source_prep = "01999999-0000-7000-8000-000000000011";
    let source_act = "01999999-0000-7000-8000-000000000012";
    let successor_act = "01999999-0000-7000-8000-000000000013";
    let art_seed_prep = "01999999-0000-7000-8000-000000000021";
    let art_ref1_prep = "01999999-0000-7000-8000-000000000022";
    let art_seed_act = "01999999-0000-7000-8000-000000000031";
    let art_ref1_act = "01999999-0000-7000-8000-000000000032";
    let art_ref128_act = "01999999-0000-7000-8000-000000000033";
    let op_prepared = "01999999-0000-7000-8000-000000000041";
    let op_activated = "01999999-0000-7000-8000-000000000042";

    // 1. Ideas
    for id in [idea_prep, idea_act] {
        sqlx::query("INSERT INTO ideas(id, title, body, created_at) VALUES ($1, 'Idea', 'Body', '2026-09-27T00:00:00Z')")
            .bind(id)
            .execute(&pool)
            .await
            .unwrap();
    }

    // 2. Runs
    for (run_id, idea_id, status) in [
        (source_prep, idea_prep, "blocked"),
        (source_act, idea_act, "blocked"),
        (successor_act, idea_act, "pending"),
    ] {
        sqlx::query("INSERT INTO runs(id, idea_id, status, workflow_id, workflow_title, workspace_root, artifact_root, started_at) VALUES ($1, $2, $3, 'wf', 'WF', '/repo', '/meta', '2026-09-27T00:00:00Z')")
            .bind(run_id)
            .bind(idea_id)
            .bind(status)
            .execute(&pool)
            .await
            .unwrap();
    }

    // 3. Artifacts
    for (art_id, run_id, name, contract) in [
        (
            art_seed_prep,
            source_prep,
            "proposal_current",
            "proposal_current",
        ),
        (art_ref1_prep, source_prep, "findings_1", "findings_v1"),
        (
            art_seed_act,
            source_act,
            "proposal_current",
            "proposal_current",
        ),
        (art_ref1_act, source_act, "findings_1", "findings_v1"),
        (art_ref128_act, source_act, "findings_128", "findings_v1"),
    ] {
        sqlx::query("INSERT INTO artifacts(id, run_id, stage_id, agent_id, name, contract_id, format, file_path, provider, created_at) VALUES ($1, $2, 'stage_0', 'agent_0', $3, $4, 'json', '/path', 'codex', '2026-09-27T00:00:00Z')")
            .bind(art_id)
            .bind(run_id)
            .bind(name)
            .bind(contract)
            .execute(&pool)
            .await
            .unwrap();
    }

    // 4. Command Journal
    for j_id in ["journal-1", "journal-2"] {
        sqlx::query("INSERT INTO command_journal(id, command_type, payload_json, created_at) VALUES ($1, 'test', '{}', '2026-09-27T00:00:00Z')")
            .bind(j_id)
            .execute(&pool)
            .await
            .unwrap();
    }

    // 5. Run Continuations
    let reserved_prep = "01999999-0000-7000-8000-000000000099";
    sqlx::query("INSERT INTO run_continuations(operation_id, source_run_id, idea_id, reserved_successor_run_id, caller_fingerprint, caller_request_id, intent_sha256, profile, phase, plan_ref, plan_sha256, target_ref, source_witness_sha256, journal_id, created_at, updated_at, deadline_at) VALUES ($1, $2, $3, $4, 'caller', 'req-1', $5, 'implementation_restart_v1', 'preparing', 'plan.json', $6, 'target.json', $7, 'journal-1', '2026-09-27T00:00:00Z', '2026-09-27T00:00:00Z', '2026-09-28T00:00:00Z')")
        .bind(op_prepared)
        .bind(source_prep)
        .bind(idea_prep)
        .bind(reserved_prep)
        .bind("a".repeat(64))
        .bind("b".repeat(64))
        .bind("c".repeat(64))
        .execute(&pool)
        .await
        .unwrap();

    sqlx::query("INSERT INTO run_continuations(operation_id, source_run_id, idea_id, reserved_successor_run_id, successor_run_id, caller_fingerprint, caller_request_id, intent_sha256, profile, phase, plan_ref, plan_sha256, target_ref, source_witness_sha256, manifest_ref, manifest_sha256, journal_id, created_at, updated_at, deadline_at) VALUES ($1, $2, $3, $4, $5, 'caller', 'req-2', $6, 'implementation_restart_v1', 'activated', 'plan.json', $7, 'target.json', $8, 'manifest.json', $9, 'journal-2', '2026-09-27T00:00:00Z', '2026-09-27T00:00:00Z', '2026-09-28T00:00:00Z')")
        .bind(op_activated)
        .bind(source_act)
        .bind(idea_act)
        .bind(successor_act)
        .bind(successor_act)
        .bind("a".repeat(64))
        .bind("b".repeat(64))
        .bind("c".repeat(64))
        .bind("d".repeat(64))
        .execute(&pool)
        .await
        .unwrap();

    // 6. Seed run_continuation_inputs in Schema 101: both prepared (installed=0) and activated (installed=1)
    let seeded_rows = [
        // Prepared execution seed (ordinal 0, installed 0, successor NULL)
        (
            "input-p0",
            op_prepared,
            0,
            None,
            "execution_seed",
            "artifact",
            art_seed_prep,
            source_prep,
            art_seed_prep,
            "proposal_current",
            "1".repeat(64),
            "proposal_current",
            "proposals/current/proposal.md",
            0,
            "{}",
        ),
        // Prepared reference input (ordinal 1, installed 0, successor NULL)
        (
            "input-p1",
            op_prepared,
            1,
            None,
            "reference_only",
            "artifact",
            art_ref1_prep,
            source_prep,
            art_ref1_prep,
            "findings_v1",
            "2".repeat(64),
            "findings_1",
            "carry-forward/references/input-p1/content",
            0,
            "{}",
        ),
        // Installed execution seed (ordinal 0, installed 1, successor set)
        (
            "input-a0",
            op_activated,
            0,
            Some(successor_act),
            "execution_seed",
            "artifact",
            art_seed_act,
            source_act,
            art_seed_act,
            "proposal_current",
            "3".repeat(64),
            "proposal_current",
            "proposals/current/proposal.md",
            1,
            "{}",
        ),
        // Installed reference input (ordinal 1, installed 1, successor set)
        (
            "input-a1",
            op_activated,
            1,
            Some(successor_act),
            "reference_only",
            "artifact",
            art_ref1_act,
            source_act,
            art_ref1_act,
            "findings_v1",
            "4".repeat(64),
            "findings_1",
            "carry-forward/references/input-a1/content",
            1,
            "{}",
        ),
        // Installed reference input at boundary ordinal 128
        (
            "input-a128",
            op_activated,
            128,
            Some(successor_act),
            "reference_only",
            "artifact",
            art_ref128_act,
            source_act,
            art_ref128_act,
            "findings_v1",
            "5".repeat(64),
            "findings_128",
            "carry-forward/references/input-a128/content",
            1,
            "{}",
        ),
    ];

    for row in &seeded_rows {
        insert_input(
            &pool, row.0, row.1, row.2, row.3, row.4, row.5, row.6, row.7, row.8, row.9, &row.10,
            row.11, row.12, row.13, row.14,
        )
        .await
        .unwrap();
    }

    pool.close().await;
    let pool = pg_fixture::registered(&name).await.unwrap();

    // Assert lossless preservation of all seeded rows
    let row_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM run_continuation_inputs")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(
        row_count, 5,
        "owner restart must preserve all 5 seeded rows"
    );

    for expected in &seeded_rows {
        let row = sqlx::query("SELECT * FROM run_continuation_inputs WHERE input_id = $1")
            .bind(expected.0)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(row.get::<String, _>("operation_id"), expected.1);
        assert_eq!(row.get::<i64, _>("ordinal"), expected.2);
        assert_eq!(
            row.get::<Option<String>, _>("successor_run_id").as_deref(),
            expected.3
        );
        assert_eq!(row.get::<String, _>("role"), expected.4);
        assert_eq!(row.get::<String, _>("source_kind"), expected.5);
        assert_eq!(row.get::<String, _>("source_id"), expected.6);
        assert_eq!(row.get::<String, _>("source_run_id"), expected.7);
        assert_eq!(row.get::<String, _>("original_artifact_id"), expected.8);
        assert_eq!(row.get::<String, _>("source_schema"), expected.9);
        assert_eq!(row.get::<String, _>("content_sha256"), expected.10);
        assert_eq!(row.get::<String, _>("target_logical_name"), expected.11);
        assert_eq!(row.get::<String, _>("target_relative_path"), expected.12);
        assert_eq!(row.get::<i64, _>("installed"), expected.13);
        assert_eq!(row.get::<String, _>("historical_relation_json"), expected.14);
    }

    // Verify PostgreSQL CHECK, partial unique, UNIQUE, installed, and FK constraints.
    for (id, op, ordinal, successor, role, art, schema, sha_ch, name, path, installed, ok, msg) in [
        (
            "input-512", op_prepared, 512, None, "reference_only", art_ref1_prep,
            "findings_v1", "6", "findings_512", "carry-forward/references/512/content",
            0, true, "PostgreSQL must accept ordinal 512",
        ),
        (
            "input-513", op_prepared, 513, None, "reference_only", art_ref1_prep,
            "findings_v1", "7", "findings_513", "carry-forward/references/513/content",
            0, false, "PostgreSQL must reject ordinal 513",
        ),
        (
            "input-neg", op_prepared, -1, None, "reference_only", art_ref1_prep,
            "findings_v1", "8", "findings_neg", "carry-forward/references/neg/content",
            0, false, "PostgreSQL must reject negative ordinal",
        ),
        (
            "input-dup-seed", op_prepared, 2, None, "execution_seed", art_seed_prep,
            "proposal_current", "a", "proposal_current", "proposals/current/another.md",
            0, false, "run_continuation_input_seed partial unique index must deny duplicate execution_seed per operation",
        ),
        (
            "input-dup-ord", op_prepared, 1, None, "reference_only", art_ref1_prep,
            "findings_v1", "b", "findings_unique", "carry-forward/references/unique/content",
            0, false, "UNIQUE(operation_id, ordinal) must deny duplicate ordinal",
        ),
        (
            "input-dup-path", op_prepared, 10, None, "reference_only", art_ref1_prep,
            "findings_v1", "c", "findings_1", "carry-forward/references/input-p1/content",
            0, false, "UNIQUE(operation_id, target_relative_path) must deny duplicate path",
        ),
        (
            "bad-inst-0", op_prepared, 20, Some(successor_act), "reference_only", art_ref1_prep,
            "findings_v1", "d", "findings_bad", "carry-forward/references/bad0/content",
            0, false, "installed=0 with successor_run_id must be denied",
        ),
        (
            "bad-inst-1", op_prepared, 21, None, "reference_only", art_ref1_prep,
            "findings_v1", "e", "findings_bad", "carry-forward/references/bad1/content",
            1, false, "installed=1 with NULL successor_run_id must be denied",
        ),
        (
            "bad-fk", "non-existent-op", 30, None, "reference_only", art_ref1_prep,
            "findings_v1", "f", "findings_bad_fk", "carry-forward/references/badfk/content",
            0, false, "Invalid foreign key operation_id must be denied",
        ),
    ] {
        let sha = sha_ch.repeat(64);
        let result = insert_input(
            &pool, id, op, ordinal, successor, role, "artifact", art, source_prep, art, schema,
            &sha, name, path, installed, "{}",
        )
        .await;
        assert_eq!(result.is_ok(), ok, "{msg}: {:?}", result.err());
    }
}

#[allow(clippy::too_many_arguments)]
async fn insert_input(
    pool: &sqlx::PgPool,
    input_id: &str,
    operation_id: &str,
    ordinal: i64,
    successor_run_id: Option<&str>,
    role: &str,
    source_kind: &str,
    source_id: &str,
    source_run_id: &str,
    original_artifact_id: &str,
    source_schema: &str,
    content_sha256: &str,
    target_logical_name: &str,
    target_relative_path: &str,
    installed: i64,
    historical_relation_json: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query("INSERT INTO run_continuation_inputs(input_id, operation_id, ordinal, successor_run_id, role, source_kind, source_id, source_run_id, original_artifact_id, source_schema, content_sha256, target_logical_name, target_relative_path, installed, historical_relation_json) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15)")
        .bind(input_id)
        .bind(operation_id)
        .bind(ordinal)
        .bind(successor_run_id)
        .bind(role)
        .bind(source_kind)
        .bind(source_id)
        .bind(source_run_id)
        .bind(original_artifact_id)
        .bind(source_schema)
        .bind(content_sha256)
        .bind(target_logical_name)
        .bind(target_relative_path)
        .bind(installed)
        .bind(historical_relation_json)
        .execute(pool)
        .await
        .map(|_| ())
}

#[cfg(test)]
mod pg_fixture {
    include!(concat!(env!("CARGO_MANIFEST_DIR"), "/../db/src/test_postgres.rs"));
}
