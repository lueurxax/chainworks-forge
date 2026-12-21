//! P039 uses the shared PostgreSQL backup and cold restore path.
//! Exercise the reservation constraints after a cold reopen, including
//! uniqueness for both the source and other blocked runs of the same idea.
use sqlx::PgPool;
mod pg_fixture {
    include!(concat!(env!("CARGO_MANIFEST_DIR"), "/../db/src/test_postgres.rs"));
}

async fn insert_history(pool: &PgPool, id: &str) {
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("INSERT INTO ideas(id,title,body,created_at) VALUES ($1, 'Historical idea', 'Preserve the original', '2026-09-19T00:00:00Z')")
        .bind(id).execute(&mut *tx).await.unwrap();
    sqlx::query("INSERT INTO runs(id,idea_id,status,workflow_id,workflow_title,workspace_root,artifact_root,started_at,current_state,workflow_snapshot_json,catalog_snapshot_json) VALUES ($1,$2,'blocked','old-workflow','Historical workflow','/fixture/checkout','/fixture/meta','2026-09-19T00:00:00Z','implementation','{\"revision\":\"old-workflow\"}','{\"revision\":\"old-catalog\"}')")
        .bind(id).bind(id).execute(&mut *tx).await.unwrap();
    sqlx::query("INSERT INTO stage_executions(id,run_id,stage_id,label,status,started_at) VALUES ($1,$2,'implementation','Historical stage','blocked','2026-09-19T00:00:00Z')")
        .bind(id).bind(id).execute(&mut *tx).await.unwrap();
    sqlx::query("INSERT INTO agent_executions(id,stage_execution_id,agent_id,provider,status,started_at) VALUES ($1,$2,'implementer','codex','failed','2026-09-19T00:00:00Z')")
        .bind(id).bind(id).execute(&mut *tx).await.unwrap();
    sqlx::query("INSERT INTO approvals(id,run_id,stage_id,decision,requested_at,decided_at,comment) VALUES ($1,$2,'old-gate','approved','2026-09-18T00:00:00Z','2026-09-19T00:00:00Z','Historical only')")
        .bind(id).bind(id).execute(&mut *tx).await.unwrap();
    sqlx::query("INSERT INTO artifacts(id,run_id,stage_id,agent_id,name,contract_id,format,file_path,provider,created_at,agent_execution_id) VALUES ($1,$2,'implementation','implementer','proposal','proposal-v1','md','/fixture/meta/proposal.md','codex','2026-09-19T00:00:00Z',$3)")
        .bind(id).bind(id).bind(id).execute(&mut *tx).await.unwrap();
    // This historical run predates native dispatch. A successful StartRun
    // requires an immutable plan, route and the exact first advance.
    let command = domain::commands::Command::CreateIdea(domain::commands::CreateIdeaCmd {
        title: "Historical idea".into(),
        body: "Preserve the original".into(),
        workspace_root_path: None,
        project_key: None,
    });
    let payload = serde_json::to_string(&command).unwrap();
    let at = chrono::Utc::now();
    db::repos::command_journal::record_tx(
        &mut tx, id, "CreateIdea", &payload, None, at, Some("mcp"),
        Some("historical-operator"), Some("operator"), Some("ideas.create"),
        Some(id), Some("operator"), None, None,
    ).await.unwrap();
    db::repos::command_journal::complete_entry_tx(&mut tx, id, at).await.unwrap();
    tx.commit().await.unwrap();
}

async fn history(pool: &PgPool) -> Vec<Vec<String>> {
    let mut result = Vec::new();
    for relation in ["ideas","runs","stage_executions","agent_executions","approvals","artifacts","command_journal"] {
        let statement=format!("SELECT to_jsonb(history)::text FROM forge.{relation} history ORDER BY id");
        result.push(sqlx::query_scalar(sqlx::AssertSqlSafe(statement)).fetch_all(pool).await.unwrap());
    }
    result
}

const INSERT_RESERVATION: &str = "INSERT INTO run_continuations(operation_id,source_run_id,idea_id,reserved_successor_run_id,caller_fingerprint,caller_request_id,intent_sha256,profile,plan_ref,plan_sha256,target_ref,source_witness_sha256,journal_id,created_at,updated_at,deadline_at) VALUES ($1,$2,$8,$3,'operator',$4,$5,'implementation_restart_v1','plan.json',$6,'target.json',$7,$8,'2026-09-20T00:00:00Z','2026-09-20T00:00:00Z','2026-09-21T00:00:00Z')";

#[tokio::test]
async fn cf21_postgres_preserves_history_and_enforces_continuation_uniqueness_and_foreign_keys() {
    let dir = tempfile::tempdir().unwrap();
    let name = dir.path().join("history").to_string_lossy().into_owned();
    let pool = pg_fixture::registered(&name).await.unwrap();
    let source_id = domain::ids::RunId::new().to_string();
    let other_id = domain::ids::RunId::new().to_string();
    insert_history(&pool, &source_id).await;
    sqlx::query("INSERT INTO runs(id,idea_id,status,workflow_id,workflow_title,workspace_root,artifact_root,started_at) VALUES ($1,$2,'blocked','old-workflow','Historical workflow','/fixture/other','/fixture/other-meta','2026-09-19T00:00:00Z')")
        .bind(&other_id).bind(&source_id).execute(&pool).await.unwrap();
    let before = history(&pool).await;
    pool.close().await;
    let pool = pg_fixture::registered(&name).await.unwrap();
    assert_eq!(history(&pool).await, before);
    for (id, source, expected) in [
        ("missing-source", "absent", Some("foreign-key")),
        ("first", source_id.as_str(), None),
        ("duplicate-source", source_id.as_str(), Some("unique")),
        ("duplicate-idea", other_id.as_str(), Some("unique")),
    ] {
        let result = sqlx::query(INSERT_RESERVATION)
            .bind(id)
            .bind(source)
            .bind(format!("successor-{id}"))
            .bind(id)
            .bind("a".repeat(64))
            .bind("b".repeat(64))
            .bind("c".repeat(64))
            .bind(source_id.as_str())
            .execute(&pool)
            .await;
        match expected {
            None => {
                result.unwrap();
            }
            Some(kind) => {
                let error = result.unwrap_err();
                let error = error.as_database_error().unwrap();
                assert!(
                    match kind {
                        "foreign-key" => error.is_foreign_key_violation(),
                        "unique" => error.is_unique_violation(),
                        _ => unreachable!(),
                    },
                    "{id}: {error}"
                );
            }
        }
    }
    let operations: Vec<String> = sqlx::query_scalar("SELECT operation_id FROM run_continuations")
        .fetch_all(&pool)
        .await
        .unwrap();
    assert_eq!(operations, ["first"]);
    assert_eq!(history(&pool).await, before);
    pool.close().await;
}

#[tokio::test]
async fn continuation_guards_survive_saturated_readers_and_keep_the_store_boundary() -> anyhow::Result<()> {
    use db::repos::{run_continuations, runs};
    let owner = pg_fixture::registered("").await?;
    let other = pg_fixture::registered("").await?;
    let idea = domain::ids::IdeaId::new();
    let source = idea.to_string();
    for pool in [&owner, &other] {
        insert_history(pool, &source).await;
    }
    sqlx::query(INSERT_RESERVATION)
        .bind("reserved").bind(&source).bind("successor").bind("request")
        .bind("a".repeat(64)).bind("b".repeat(64)).bind("c".repeat(64)).bind(&source)
        .execute(&owner).await?;
    sqlx::query("INSERT INTO run_execution_fences(source_run_id,operation_id,generation,disposition,created_at)
                 VALUES ($1,'reserved',1,'reserved','2026-09-20T00:00:00Z')")
        .bind(&source).execute(&owner).await?;
    let held = (pg_fixture::occupy(&owner).await?, pg_fixture::occupy(&other).await?);
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        let page = [source.clone(), "unrelated".to_owned(), source.clone()];
        let links = run_continuations::links_by_run(&owner, &page).await?;
        assert_eq!(links.len(), 2);
        assert!(links["unrelated"].outgoing.is_none());
        assert_eq!(links[&source].outgoing.as_ref().unwrap().operation_id, "reserved");
        assert!(run_continuations::links_by_run(&other, &page).await?[&source].outgoing.is_none());
        let op = run_continuations::links(&owner, &source).await?.outgoing.unwrap();
        assert_eq!(op.operation_id, "reserved");
        assert!(!op.worker_claimed);
        for error in [
            runs::check_continuation_start_guard(&owner, idea).await.unwrap_err(),
            run_continuations::check_source_guard(&owner, &source).await.unwrap_err(),
        ] {
            assert_eq!(error.to_string(), "continuation_in_progress");
        }
        assert!(run_continuations::links(&other, &source).await?.outgoing.is_none());
        runs::check_continuation_start_guard(&other, idea).await?;
        run_continuations::check_source_guard(&other, &source).await?;
        Ok::<(), anyhow::Error>(())
    }).await??;
    drop(held);
    owner.close().await;
    other.close().await;
    Ok(())
}

#[tokio::test]
async fn cold_reopen_refuses_a_fabricated_start_record() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let name = dir.path().join("bad-start").to_string_lossy().into_owned();
    let pool = pg_fixture::registered(&name).await?;
    let id = domain::ids::RunId::new().to_string();
    insert_history(&pool, &id).await;
    sqlx::query("UPDATE command_journal SET command_type='StartRun',run_id=$1 WHERE id=$1")
        .bind(id).execute(&pool).await?;
    pool.close().await;
    let rejection = pg_fixture::registered(&name).await.unwrap_err();
    assert!(rejection.chain().any(|cause| cause.to_string() == "wrong_start_request"),
        "unexpected reason for rejecting the forged start: {rejection:#}");
    Ok(())
}
