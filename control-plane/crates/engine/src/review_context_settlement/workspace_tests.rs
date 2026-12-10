use super::*;
use db::repos::review_source_access::{self, PolicyRule, Recipient};
use domain::ids::{AgentExecutionId, IdeaId, StageExecutionId};
use serde_json::json;
use std::os::unix::fs::{symlink, OpenOptionsExt, PermissionsExt};
use std::path::Path;

async fn open(url: &str) -> Result<sqlx::SqlitePool> {
    let pool = db::pool::create_pool(url).await?;
    db::writer::register_shared_writer(
        &pool,
        std::sync::Arc::new(db::writer::DbWriter::new(pool.clone())),
    )
    .await?;
    Ok(pool)
}

async fn run(pool: &sqlx::SqlitePool, root: &Path) -> Result<acp::ExecutionRequest> {
    let (run, idea, stage, agent) = (
        RunId::new(),
        IdeaId::new(),
        StageExecutionId::new(),
        AgentExecutionId::new(),
    );
    let meta = root.join(".chainworks/runs").join(run.to_string());
    sqlx::query("INSERT INTO ideas(id,title,body,created_at) VALUES(?,'review','review','2026-12-10T00:00:00Z')")
        .bind(idea.to_string())
        .execute(pool)
        .await?;
    sqlx::query("INSERT INTO runs(id,idea_id,status,workflow_id,workflow_title,workspace_root,artifact_root,chainworks_meta_root,started_at) VALUES(?,?,'running','test','test',?,?,?,'2026-12-10T00:00:00Z')")
        .bind(run.to_string()).bind(idea.to_string()).bind(root.to_str()).bind(meta.to_str()).bind(meta.to_str()).execute(pool).await?;
    sqlx::query("INSERT INTO stage_executions(id,run_id,stage_id,label,status,started_at) VALUES(?,?,'refine','refine','running','2026-12-10T00:00:00Z')")
        .bind(stage.to_string()).bind(run.to_string()).execute(pool).await?;
    sqlx::query("INSERT INTO agent_executions(id,stage_execution_id,agent_id,provider,status,started_at) VALUES(?,?,'writer','fixture','running','2026-12-10T00:00:00Z')")
        .bind(agent.to_string()).bind(stage.to_string()).execute(pool).await?;
    Ok(serde_json::from_value(json!({
        "run_id":run,"stage_id":"refine","stage_execution_id":stage,"agent_id":"writer",
        "agent_execution_id":agent,"provider":"fixture","workspace_root":root,"prompt":"refine"
    }))?)
}

fn recipient(request: &acp::ExecutionRequest) -> Recipient {
    Recipient::Agent {
        run_id: request.run_id,
        stage_execution_id: request.stage_execution_id.clone().unwrap(),
        role_id: request.agent_id.clone(),
        agent_execution_id: request.agent_execution_id.unwrap().to_string(),
    }
}

#[tokio::test]
async fn review_context_shared_workspace_holds_foreign_v1_projections() -> Result<()> {
    check_workspace(true).await
}

#[tokio::test]
async fn review_context_shared_workspace_holds_foreign_policy_only_legacy_projections() -> Result<()>
{
    check_workspace(false).await
}

async fn check_workspace(versioned_source: bool) -> Result<()> {
    use std::io::Write;
    let dir = tempfile::tempdir()?;
    let repo = dir.path().join("repo");
    let other = dir.path().join("other");
    let alias = dir.path().join("repo-alias");
    std::fs::create_dir(&repo)?;
    std::fs::create_dir(&other)?;
    symlink(&repo, &alias)?;
    let url = format!(
        "sqlite://{}?mode=rwc",
        dir.path().join("state.db").display()
    );
    let pool = open(&url).await?;
    let a = run(&pool, &repo).await?;
    let name = "proposal_review_summary";
    let content = "synthetic review";
    let stage = a.stage_execution_id.as_deref().unwrap();
    let gen = workflow_outputs::commit(
        &pool,
        &workflow_outputs::CommitOutputs {
            run_id: a.run_id,
            stage_execution_id: stage,
            agent_execution_id: None,
            expected_generation: 0,
            idempotency_key: "summary",
            inputs: &[],
            outputs: &BTreeMap::from([(name.into(), content.into())]),
        },
    )
    .await?;
    let source = review_source_access::workflow_reference_at(&pool, a.run_id, name, gen).await?;
    let path = if versioned_source {
        sqlx::query("UPDATE runs SET workflow_snapshot_json=?,catalog_snapshot_json=? WHERE id=?")
            .bind(r#"{"workflow":{"review_context_contract_version":"v1"}}"#)
            .bind(r#"{"artifacts":{"delivery_receipt":"${CHAINWORKS_META_ROOT:-.chainworks}/release/delivery-receipt.json"}}"#)
            .bind(a.run_id.to_string())
            .execute(&pool)
            .await?;
        repo.join(".chainworks/runs")
            .join(a.run_id.to_string())
            .join("release/delivery-receipt.json")
    } else {
        review_source_access::configure(
            &pool,
            a.run_id,
            0,
            &[PolicyRule {
                recipient: Recipient::Principal {
                    run_id: a.run_id,
                    principal_id: "restricted".into(),
                },
                source_name: name.into(),
                allowed: false,
            }],
        )
        .await?;
        // Historical policy-only runs can have custom outputs outside their per-run meta root.
        repo.join("custom/review-summary.json")
    };
    std::fs::create_dir_all(path.parent().unwrap())?;
    std::fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&path)?
        .write_all(content.as_bytes())?;
    assert_eq!(
        std::fs::metadata(&path)?.permissions().mode() & 0o777,
        0o600
    );
    sqlx::query("UPDATE runs SET status='completed' WHERE id=?")
        .bind(a.run_id.to_string())
        .execute(&pool)
        .await?;
    let mut b = run(&pool, &alias).await?;
    let name = "task_instructions";
    let content_b = "independent task";
    let generation = workflow_outputs::commit(
        &pool,
        &workflow_outputs::CommitOutputs {
            run_id: b.run_id,
            stage_execution_id: b.stage_execution_id.as_deref().unwrap(),
            agent_execution_id: None,
            expected_generation: 0,
            idempotency_key: "independent",
            inputs: &[],
            outputs: &BTreeMap::from([(name.into(), content_b.into())]),
        },
    )
    .await?;
    let allowed =
        review_source_access::workflow_reference_at(&pool, b.run_id, name, generation).await?;
    review_source_access::authorize(&pool, &recipient(&b), std::slice::from_ref(&allowed)).await?;
    b.input_manifest = Some(acp::input_context::InputManifest::from_workflow_records(
        b.run_id,
        vec![acp::input_context::WorkflowInput {
            name: name.into(),
            generation,
            sha256: allowed.source_sha256,
            content: content_b.into(),
        }],
    ));
    let clean = run(&pool, &other).await?;
    // The owner retains authorized access, while this is a foreign identity for B.
    review_source_access::authorize(&pool, &recipient(&a), std::slice::from_ref(&source)).await?;
    assert!(
        review_source_access::authorize(&pool, &recipient(&b), &[source])
            .await
            .is_err()
    );
    assert!(
        admit_dispatch_context(&pool, &clean, &Value::Null, false)
            .await
            .is_err(),
        "a separate cwd cannot confine an unconfined provider to that directory"
    );
    assert!(
        admit_dispatch_context(&pool, &b, &Value::Null, false)
            .await
            .is_err(),
        "foreign retained projections must hold an unrelated legacy package before launch"
    );
    // A symlink or hard link inside an otherwise separate checkout also exposes the bytes.
    if versioned_source {
        symlink(path.parent().unwrap(), other.join("linked-release"))?;
    } else {
        std::fs::hard_link(&path, other.join("retained-summary"))?;
    }
    assert!(admit_dispatch_context(&pool, &clean, &Value::Null, false)
        .await
        .unwrap_err()
        .to_string()
        .contains("input_context_review_source_access_denied"));
    pool.close().await;
    let reopened = open(&url).await?;
    assert!(
        admit_dispatch_context(&reopened, &b, &Value::Null, true)
            .await
            .unwrap_err()
            .to_string()
            .contains("input_context_review_source_access_denied"),
        "resumed v1 delivery must recompute foreign workspace exposure"
    );
    let status: String = sqlx::query_scalar("SELECT status FROM stage_executions WHERE id=?")
        .bind(b.stage_execution_id.as_deref())
        .fetch_one(&reopened)
        .await?;
    assert_eq!(status, "blocked");
    let mut unscoped = b.clone();
    unscoped.agent_execution_id = None;
    assert!(
        admit_dispatch_context(&reopened, &unscoped, &Value::Null, false)
            .await
            .is_err(),
        "legacy dispatch missing a recipient must also check workspace exposure"
    );
    let admitted: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM review_source_release_admissions WHERE run_id=?")
            .bind(b.run_id.to_string())
            .fetch_one(&reopened)
            .await?;
    assert_eq!(admitted, 0);
    assert_eq!(std::fs::read_to_string(path)?, content);
    Ok(())
}

#[tokio::test]
async fn review_context_shared_workspace_protects_frozen_idea_before_first_generation() -> Result<()>
{
    let dir = tempfile::tempdir()?;
    let repo = dir.path().join("repo");
    std::fs::create_dir(&repo)?;
    let pool = open(&format!(
        "sqlite://{}?mode=rwc",
        dir.path().join("state.db").display()
    ))
    .await?;
    let old = run(&pool, &repo).await?;
    let new = run(&pool, &repo).await?;
    sqlx::query("UPDATE runs SET status='completed' WHERE id=?")
        .bind(old.run_id.to_string())
        .execute(&pool)
        .await?;
    admit_dispatch_context(&pool, &old, &Value::Null, false).await?;
    let examples = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../examples");
    let file = dir.path().join("frozen.yaml");
    let yaml = std::fs::read_to_string(examples.join("workflows/full-mvp-live.yaml"))?;
    std::fs::write(
        &file,
        yaml.replacen(
            "workflow:\n",
            "workflow:\n  review_context_contract_version: v1\n",
            1,
        ),
    )?;
    let plan = workflow::compiler::compile(
        file.to_str().unwrap(),
        examples.join("agents/agents.yaml").to_str().unwrap(),
    )?;
    assert_eq!(plan.review_context_contract_version.as_deref(), Some("v1"));
    assert!(plan.states[&plan.initial_state]
        .tasks
        .iter()
        .any(|task| task.inputs.iter().any(|i| i == "input.idea")));
    sqlx::query("UPDATE runs SET workflow_snapshot_json=?,catalog_snapshot_json=? WHERE id=?")
        .bind(plan.workflow_snapshot_json)
        .bind(plan.catalog_snapshot_json)
        .bind(old.run_id.to_string())
        .execute(&pool)
        .await?;
    let idea: String =
        sqlx::query_scalar("SELECT i.body FROM ideas i JOIN runs r ON r.idea_id=i.id WHERE r.id=?")
            .bind(old.run_id.to_string())
            .fetch_one(&pool)
            .await?;
    assert_eq!(idea, "review");
    let generations: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM workflow_output_generations WHERE run_id=?")
            .bind(old.run_id.to_string())
            .fetch_one(&pool)
            .await?;
    assert_eq!(generations, 0);
    let error = admit_dispatch_context(&pool, &new, &Value::Null, false)
        .await
        .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("input_context_review_source_access_denied"),
        "{error:#}"
    );
    Ok(())
}

#[tokio::test]
async fn review_context_shared_workspace_detects_unindexed_projection_without_a_database_file(
) -> Result<()> {
    let dir = tempfile::tempdir()?;
    let repo = dir.path().join("repo");
    std::fs::create_dir(&repo)?;
    std::fs::write(repo.join("README.md"), "ordinary repository content")?;
    let pool = db::pool::create_pool("sqlite::memory:").await?;
    let old = run(&pool, &repo).await?;
    sqlx::query("UPDATE runs SET status='completed',workflow_snapshot_json=?,catalog_snapshot_json=? WHERE id=?")
        .bind(r#"{"workflow":{"review_context_contract_version":"v1"}}"#)
        .bind(r#"{"artifacts":{"delivery_receipt":"${CHAINWORKS_META_ROOT:-.chainworks}/release/delivery-receipt.json"}}"#)
        .bind(old.run_id.to_string()).execute(&pool).await?;
    let new = run(&pool, &repo).await?;
    assert!(
        admit_dispatch_context(&pool, &new, &Value::Null, false)
            .await
            .is_err(),
        "a foreign protected run may materialize a projection after this instant"
    );
    let target = dir.path().join("retained-release");
    std::fs::create_dir(&target)?;
    let meta = repo.join(".chainworks/runs").join(old.run_id.to_string());
    std::fs::create_dir_all(&meta)?;
    symlink(&target, meta.join("release"))?;
    std::fs::write(
        target.join("delivery-receipt.json"),
        "synthetic native projection",
    )?;
    let error = admit_dispatch_context(&pool, &new, &Value::Null, false)
        .await
        .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("input_context_review_source_access_denied"),
        "{error:#}"
    );
    Ok(())
}

#[tokio::test]
async fn review_context_provider_and_foreign_policy_serialize_in_both_orders() -> Result<()> {
    for order in ["provider_first", "policy_first", "concurrent"] {
        let dir = tempfile::tempdir()?;
        let url = format!(
            "sqlite://{}?mode=rwc",
            dir.path().join("fence.db").display()
        );
        let pool = open(&url).await?;
        let a = run(&pool, dir.path()).await?;
        let b = run(&pool, dir.path()).await?;
        let b_recipient = recipient(&b);
        let release = review_source_access::admit_provider_release(&pool, &b_recipient, &[]);
        let rules = [PolicyRule {
            recipient: recipient(&a),
            source_name: "input.idea".into(),
            allowed: false,
        }];
        let configure = review_source_access::configure(&pool, a.run_id, 0, &rules);
        let (sent, protected) = match order {
            "provider_first" => (release.await, configure.await),
            "policy_first" => {
                let configured = configure.await;
                (release.await, configured)
            }
            _ => tokio::join!(release, configure),
        };
        assert_ne!(
            sent.is_ok(),
            protected.is_ok(),
            "{order}: {sent:?} {protected:?}"
        );
        if protected.is_err() {
            assert!(protected
                .unwrap_err()
                .to_string()
                .contains("unconfined_provider_source_conflict"));
            sqlx::query("UPDATE runs SET status='completed' WHERE id=?")
                .bind(b.run_id.to_string())
                .execute(&pool)
                .await?;
            pool.close().await;
            let reopened = open(&url).await?;
            assert!(
                review_source_access::configure(&reopened, a.run_id, 0, &rules)
                    .await
                    .is_err(),
                "finishing a run and reopening the database do not revoke previous OS access"
            );
        } else {
            assert!(
                review_source_access::admit_provider_release(&pool, &b_recipient, &[])
                    .await
                    .is_err()
            );
        }
    }
    Ok(())
}

async fn pre_128_pool(url: &str) -> Result<sqlx::SqlitePool> {
    use sqlx::{migrate::Migrator, sqlite::SqlitePoolOptions};
    let previous = SqlitePoolOptions::new()
        .max_connections(1)
        .connect(url)
        .await?;
    Migrator {
        migrations: std::borrow::Cow::Owned(
            db::migrate::MIGRATOR
                .iter()
                .filter(|migration| migration.version < 128)
                .cloned()
                .collect(),
        ),
        ..Migrator::DEFAULT
    }
    .run(&previous)
    .await?;
    Ok(previous)
}

#[tokio::test]
async fn review_context_upgrade_serves_existing_sources_and_holds_publication() -> Result<()> {
    for cross_run in [true, false] {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("old.db");
        let url = format!("sqlite://{}?mode=rwc", path.display());
        let pool = pre_128_pool(&url).await?;
        let mut old = vec![run(&pool, dir.path()).await?];
        if cross_run {
            old.push(run(&pool, dir.path()).await?);
        } else {
            let rule = PolicyRule {
                recipient: recipient(&old[0]),
                source_name: "future_review".into(),
                allowed: false,
            };
            sqlx::query(
                "INSERT INTO review_source_access_policies VALUES(?,1,?,'2026-12-10T00:00:00Z')",
            )
            .bind(old[0].run_id.to_string())
            .bind(serde_json::to_string(&[rule])?)
            .execute(&pool)
            .await?;
        }
        let frozen = r#"{"workflow":{"review_context_contract_version":"v1"}}"#;
        for r in &old {
            let owner = r.run_id.to_string();
            let hash = db::evidence_spool::sha256_hex(owner.as_bytes());
            sqlx::query("UPDATE runs SET workflow_snapshot_json=? WHERE id=?")
                .bind(frozen)
                .bind(&owner)
                .execute(&pool)
                .await?;
            sqlx::query("INSERT INTO workflow_output_generations VALUES(?,1,?,NULL,0,'[]','original',?,'2026-12-10T00:00:00Z')")
                .bind(&owner).bind(r.stage_execution_id.as_deref()).bind(&hash).execute(&pool).await?;
            sqlx::query("INSERT INTO workflow_output_objects VALUES(?,?,?)")
                .bind(&hash)
                .bind(owner.len() as i64)
                .bind(owner.as_bytes())
                .execute(&pool)
                .await?;
            sqlx::query("INSERT INTO workflow_output_versions(run_id,generation,name,sha256) VALUES(?,1,'summary',?)")
                .bind(&owner).bind(&hash).execute(&pool).await?;
        }
        pool.close().await;
        let upgrade = db::migrate::run_preflight(&url, Some(dir.path())).await?;
        assert!(upgrade.backup_path.unwrap().is_file());
        for _ in 0..2 {
            let db = open(&url).await?;
            assert!(review_source_access::store_quarantined(&db).await?);
            for r in &old {
                let owner = r.run_id.to_string();
                let snapshot: String =
                    sqlx::query_scalar("SELECT workflow_snapshot_json FROM runs WHERE id=?")
                        .bind(&owner)
                        .fetch_one(&db)
                        .await?;
                assert_eq!(snapshot, frozen);
                let read = workflow_outputs::read_at(&db, r.run_id, "summary", 1)
                    .await?
                    .unwrap();
                assert_eq!(read.content, owner);
                let source =
                    review_source_access::workflow_reference_at(&db, r.run_id, "summary", 1)
                        .await?;
                review_source_access::admit_release(
                    &db,
                    &Recipient::Principal {
                        run_id: r.run_id,
                        principal_id: "reader".into(),
                    },
                    &[source.into()],
                    None,
                )
                .await?;
                assert!(
                    review_source_access::admit_provider_release(&db, &recipient(r), &[])
                        .await
                        .is_err()
                );
                // Crosses the single-body inline limit, so an incorrectly placed
                // guard could introduce bytes on disk despite SQLite rollback.
                let outputs = BTreeMap::from([("future_review".to_owned(), "x".repeat(8192))]);
                let result = workflow_outputs::commit(
                    &db,
                    &workflow_outputs::CommitOutputs {
                        run_id: r.run_id,
                        stage_execution_id: r.stage_execution_id.as_deref().unwrap(),
                        agent_execution_id: None,
                        expected_generation: 1,
                        idempotency_key: "new",
                        inputs: &[],
                        outputs: &outputs,
                    },
                )
                .await
                .unwrap_err();
                assert!(
                    result
                        .to_string()
                        .contains(review_source_access::UNCONFINED_PROVIDER_SOURCE_CONFLICT),
                    "{result:#}"
                );
                assert_eq!(
                    workflow_outputs::current_generation(&db, r.run_id).await?,
                    1
                );
            }
            assert!(!dir.path().join("old.db.workflow-objects").exists());
            // Direct source writers that do not use workflow_outputs are also
            // held by all runtime pool connections, including fresh ones.
            let error = sqlx::query("UPDATE ideas SET body='new protected seed'")
                .execute(&db)
                .await
                .unwrap_err();
            assert!(
                error
                    .to_string()
                    .contains(review_source_access::UNCONFINED_PROVIDER_SOURCE_CONFLICT),
                "{error}"
            );
            db.close().await;
        }
    }
    Ok(())
}

#[tokio::test]
async fn review_context_upgrade_fences_preexisting_unconfined_execution_without_release_receipt(
) -> Result<()> {
    let dir = tempfile::tempdir()?;
    let url = format!(
        "sqlite://{}?mode=rwc",
        dir.path().join("previous.db").display()
    );
    let previous = pre_128_pool(&url).await?;
    let old = run(&previous, dir.path()).await?;
    previous.close().await;
    let pool = open(&url).await?;
    let new = run(&pool, dir.path()).await?;
    let denied = review_source_access::configure(&pool, new.run_id, 0, &[])
        .await
        .unwrap_err();
    assert!(
        denied
            .to_string()
            .contains("unconfined_provider_source_conflict"),
        "{denied:#}"
    );
    let policies: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM review_source_access_policies WHERE run_id=?")
            .bind(new.run_id.to_string())
            .fetch_one(&pool)
            .await?;
    assert_eq!(policies, 0);
    // A prior owner may still protect its own sources if it is the only owner.
    review_source_access::configure(&pool, old.run_id, 0, &[]).await?;
    let rule = PolicyRule {
        recipient: recipient(&old),
        source_name: "future_review".into(),
        allowed: false,
    };
    let result = review_source_access::configure(&pool, old.run_id, 1, &[rule])
        .await
        .unwrap_err();
    assert!(matches!(
        result.downcast_ref(),
        Some(review_source_access::AccessError::UnconfinedProviderConflict)
    ));
    Ok(())
}

#[tokio::test]
async fn review_context_policy_only_denies_unexposed_agents_after_provider_admission() -> Result<()>
{
    let dir = tempfile::tempdir()?;
    let pool = open(&format!(
        "sqlite://{}?mode=rwc",
        dir.path().join("roles.db").display()
    ))
    .await?;
    let r = run(&pool, dir.path()).await?;
    let exposed = recipient(&r);
    review_source_access::admit_provider_release(&pool, &exposed, &[]).await?;
    let later_stage = StageExecutionId::new();
    let later_agent = AgentExecutionId::new();
    sqlx::query("INSERT INTO stage_executions(id,run_id,stage_id,label,status,started_at) VALUES(?,?,'other_stage','other_stage','running','2026-12-10T00:00:00Z')")
        .bind(later_stage.to_string()).bind(r.run_id.to_string()).execute(&pool).await?;
    sqlx::query("INSERT INTO agent_executions(id,stage_execution_id,agent_id,provider,status,started_at) VALUES(?,?,'writer','fixture','running','2026-12-10T00:00:00Z')")
        .bind(later_agent.to_string()).bind(later_stage.to_string()).execute(&pool).await?;
    let independent = Recipient::Agent {
        run_id: r.run_id,
        stage_execution_id: later_stage.to_string(),
        role_id: "writer".into(),
        agent_execution_id: later_agent.to_string(),
    };
    let deny = |recipient| PolicyRule {
        recipient,
        source_name: "future_review".into(),
        allowed: false,
    };
    let allowed_rules = vec![
        deny(independent.clone()),
        deny(Recipient::Principal {
            run_id: r.run_id,
            principal_id: "reader".into(),
        }),
    ];
    assert_eq!(
        review_source_access::configure(&pool, r.run_id, 0, &allowed_rules).await?,
        1
    );
    assert!(
        review_source_access::admit_provider_release(&pool, &independent, &[])
            .await
            .is_err()
    );
    let mut unsafe_rules = allowed_rules.clone();
    unsafe_rules.push(deny(exposed.clone()));
    let error = review_source_access::configure(&pool, r.run_id, 1, &unsafe_rules)
        .await
        .unwrap_err();
    assert!(matches!(
        error.downcast_ref(),
        Some(review_source_access::AccessError::UnconfinedProviderConflict)
    ));
    let (version, stored): (i64, String) = sqlx::query_as(
        "SELECT version,rules_json FROM review_source_access_policies WHERE run_id=?",
    )
    .bind(r.run_id.to_string())
    .fetch_one(&pool)
    .await?;
    assert_eq!(version, 1);
    assert_eq!(
        serde_json::from_str::<Vec<PolicyRule>>(&stored)?,
        allowed_rules
    );
    review_source_access::admit_provider_release(&pool, &exposed, &[]).await?;
    Ok(())
}

#[tokio::test]
async fn review_context_policy_preserves_exposed_retry_and_honors_explicit_override() -> Result<()>
{
    let dir = tempfile::tempdir()?;
    let pool = open(&format!(
        "sqlite://{}?mode=rwc",
        dir.path().join("retry.db").display()
    ))
    .await?;
    let original = run(&pool, dir.path()).await?;
    let mut retry = original.clone();
    let id = AgentExecutionId::new();
    retry.agent_execution_id = Some(id);
    sqlx::query("INSERT INTO agent_executions(id,stage_execution_id,agent_id,provider,status,started_at) VALUES(?,?,'writer','fixture','running','2026-12-10T00:00:00Z')")
        .bind(id.to_string()).bind(retry.stage_execution_id.as_deref()).execute(&pool).await?;
    let deny = PolicyRule {
        recipient: recipient(&original),
        source_name: "future_review".into(),
        allowed: false,
    };
    let override_rule = PolicyRule {
        recipient: recipient(&retry),
        source_name: deny.source_name.clone(),
        allowed: true,
    };
    // The old execution is still running. A later failure could turn its
    // denial into an inherited one while the other provider is still alive.
    review_source_access::configure(&pool, original.run_id, 0, std::slice::from_ref(&deny)).await?;
    assert!(
        review_source_access::admit_provider_release(&pool, &recipient(&retry), &[])
            .await
            .is_err()
    );
    review_source_access::configure(&pool, original.run_id, 1, &[]).await?;
    review_source_access::admit_provider_release(&pool, &recipient(&retry), &[]).await?;
    assert!(review_source_access::configure(
        &pool,
        original.run_id,
        2,
        std::slice::from_ref(&deny)
    )
    .await
    .is_err());
    review_source_access::configure(&pool, original.run_id, 2, &[deny.clone(), override_rule])
        .await?;
    sqlx::query("UPDATE agent_executions SET status='failed' WHERE id=?")
        .bind(original.agent_execution_id.unwrap().to_string())
        .execute(&pool)
        .await?;
    review_source_access::admit_provider_release(&pool, &recipient(&retry), &[]).await?;
    assert!(
        review_source_access::configure(&pool, original.run_id, 3, &[deny])
            .await
            .is_err(),
        "removing an explicit grant must not revoke an already exposed retry"
    );
    Ok(())
}

#[tokio::test]
async fn review_context_legacy_worktree_actual_dispatch_and_continuation_record_seed() -> Result<()> {
    use review_source_access::{admit_provider_continuation_with_worktree, SourceProvenance};

    let dir = tempfile::tempdir()?;
    let pool = open("sqlite::memory:").await?;
    let mut request = run(&pool, dir.path()).await?;
    let worktree = dir.path().join(".chainworks/worktrees/cw-legacy-test");
    let worktree = worktree.to_str().unwrap();
    // A flat independent invocation initially has neither mission nor worktree.
    admit_dispatch_context(&pool, &request, &json!({}), false).await?;
    request.worktree_root = Some(worktree.into());
    for (writer, prompt) in [(true, "write"), (false, worktree)] {
        request.worktree_write_enabled = writer;
        request.prompt = prompt.into();
        admit_dispatch_context(&pool, &request, &json!({}), false).await?;
    }
    let stored: Vec<String> = sqlx::query_scalar("SELECT sources_json FROM review_source_release_admissions WHERE run_id=? ORDER BY rowid")
        .bind(request.run_id.to_string()).fetch_all(&pool).await?;
    assert_eq!(stored.len(),3);
    for (index, row) in stored.iter().enumerate() {
        let edges = serde_json::from_str::<Vec<SourceProvenance>>(row)?;
        assert_eq!(edges.iter().any(|s| matches!(s, SourceProvenance::IdeaSeed{..})), index != 0);
    }
    // A continuation can introduce a worktree even when its original session was independent.
    let other = run(&pool, dir.path()).await?;
    let other_recipient = recipient(&other);
    admit_dispatch_context(&pool,&other,&json!({}),false).await?;
    admit_provider_continuation_with_worktree(&pool,&other_recipient,Some(worktree)).await?;
    let row:String=sqlx::query_scalar("SELECT sources_json FROM review_source_release_admissions WHERE run_id=? ORDER BY rowid DESC LIMIT 1")
        .bind(other.run_id.to_string()).fetch_one(&pool).await?;
    assert!(matches!(serde_json::from_str::<Vec<SourceProvenance>>(&row)?.as_slice(), [SourceProvenance::IdeaSeed{run_id,..}] if *run_id==other.run_id));
    Ok(())
}
