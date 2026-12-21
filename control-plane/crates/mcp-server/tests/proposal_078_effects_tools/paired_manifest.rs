use super::*;
use db::repos::review_source_access::{configure, PolicyRule, Recipient};
use serde_json::{json, Value};

struct Fixture {
    _receiver: super::versioned_release_pairs::p117_receiver::Receiver,
    _dirs: [TempDir; 4],
    pool: sqlx::PgPool,
    run: RunId,
    executor: engine::executor::BackgroundExecutor,
    server: mcp_server::server::McpServer,
}

async fn fixture() -> anyhow::Result<Fixture> {
    std::env::set_var("CHAINWORKS_RELEASE_SIDE_EFFECTS_ENABLED", "true");
    let temp = TempDir::new()?;
    let root = temp.path().canonicalize()?;
    let git = |args: &[&str]| -> anyhow::Result<()> {
        let output = std::process::Command::new("git")
            .current_dir(&root)
            .args(args)
            .output()?;
        anyhow::ensure!(
            output.status.success(),
            "local fixture Git failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(())
    };
    git(&["init", "-b", "release/test"])?;
    git(&["config", "user.name", "Fixture"])?;
    git(&["config", "user.email", "fixture@example.invalid"])?;
    git(&["commit", "--allow-empty", "-m", "fixture"])?;
    let remote = TempDir::new()?;
    git(&["init", "--bare", remote.path().to_str().unwrap()])?;
    git(&["remote", "add", "origin", remote.path().to_str().unwrap()])?;
    std::fs::write(root.join("release.txt"), "release fixture")?;
    let artifacts = TempDir::new()?;
    let receiver_storage = TempDir::new()?;
    let receiver = super::versioned_release_pairs::p117_receiver::Receiver::start(
        receiver_storage.path(),
        false,
    );
    let pool = crate::pg_fixture::open("").await?;
    db::writer::register_shared_writer(&pool, Arc::new(db::writer::DbWriter::new(pool.clone())))
        .await?;
    let idea = Idea {
        id: IdeaId::new(),
        title: "Pair visibility".into(),
        body: "source".into(),
        workspace_root_path: None,
        project_key: None,
        status: domain::idea::IdeaStatus::Active,
        created_at: Utc::now(),
        archived_at: None,
    };
    let run_id = RunId::new();
    let mut run = make_run(run_id, idea.id, artifacts.path().to_str().unwrap());
    run.workspace_root = root.to_str().unwrap().into();
    super::versioned_release_pairs::install_build_fixture(&run.workspace_root);
    run.worktree_root = Some(run.workspace_root.clone());
    run.target_branch = Some("release/test".into());
    run.base_branch = Some("main".into());
    run.delivery_configuration_json = Some(
        json!({"repo_identifier":"repo/test","repo_root":root,
        "worktree_base_path":root,"base_branch":"main","target_branch":"release/test",
        "release_target_id":receiver.target,"release_mode":"sandbox"})
        .to_string(),
    );
    let repo = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
    run.workflow_yaml_path = Some(
        repo.join("examples/workflows/full-mvp-live.yaml")
            .to_string_lossy()
            .into(),
    );
    run.agent_catalog_yaml_path = Some(
        repo.join("examples/agents/agents.yaml")
            .to_string_lossy()
            .into(),
    );
    let mut stage = make_stage(StageExecutionId::new(), run_id);
    stage.stage_id = "state_11_manual_release".into();
    stage.stage_type = Some("release".into());
    let executor = super::versioned_release_pairs::start(&pool, run, &stage, &idea, true).await;
    let handler = engine::command_handler::CommandHandler::new(
        pool.clone(),
        engine::event_bus::new_bus(8),
        engine::work_queue::WorkQueue::new(pool.clone()),
    );
    let server = mcp_server::server::McpServer::new(
        pool.clone(),
        Arc::new(handler),
        auth::PrincipalTable::test_fixture(),
    );
    Ok(Fixture {
        _receiver: receiver,
        _dirs: [temp, remote, artifacts, receiver_storage],
        pool,
        run: run_id,
        executor,
        server,
    })
}

#[tokio::test]
async fn native_git_recovery_paired_manifests_follow_exact_output_policy() -> anyhow::Result<()> {
    let Fixture {
        _receiver,
        _dirs,
        pool,
        run: run_id,
        executor,
        server,
    } = fixture().await?;
    let last = 3;
    super::versioned_release_pairs::drive_to_generation(&pool, run_id, &executor, last).await;
    let allowed = Principal::new("allowed-manifests", PrincipalClass::Operator);
    let denied = Principal::new("denied-manifest", PrincipalClass::Operator);
    let mut rev = 0;
    for (kind, name, restricted) in [
        ("git_commit", "release_manifest", "release_manifest"),
        (
            "build_archive",
            "release_bundle_manifest",
            "release_bundle_manifest",
        ),
        // The build consumes the accepted Git manifest, even though its own
        // output name and the Idea remain allowed.
        (
            "build_archive",
            "release_bundle_manifest",
            "release_manifest",
        ),
    ] {
        let id: String = sqlx::query_scalar(
            "SELECT id FROM side_effects WHERE run_id=$1 AND effect_kind=$2 AND status='settled'",
        )
        .bind(run_id.to_string())
        .bind(kind)
        .fetch_one(&pool)
        .await?;
        let record = db::repos::workflow_outputs::read_at(&pool, run_id, name, last)
            .await?
            .unwrap();
        rev = configure(
            &pool,
            run_id,
            rev,
            &[PolicyRule {
                recipient: Recipient::Principal {
                    run_id,
                    principal_id: denied.id.clone(),
                },
                source_name: restricted.into(),
                allowed: false,
            }],
        )
        .await?;
        graphql_server::review_context::can_project_idea_seed(&pool, run_id, &denied).await?;
        for tool in ["effects.inspect", "effects.reconcile"] {
            for principal in [&allowed, &denied] {
                let request =
                    serde_json::from_value(json!({"jsonrpc":"2.0","id":1,"method":"tools/call",
                    "params":{"name":tool,"arguments":{"effect_id":id}}}))?;
                let response = server.handle_request(request, principal).await;
                if principal == &denied {
                    assert!(response.result.is_none(), "{name} must be hidden in {tool}");
                    assert_eq!(response.error.unwrap().data.unwrap()["code"], "not_found");
                } else {
                    assert!(response.error.is_none(), "{:?}", response.error);
                    let response: Value = serde_json::from_str(
                        response.result.unwrap()["content"][0]["text"]
                            .as_str()
                            .unwrap(),
                    )?;
                    let evidence: Value = serde_json::from_str(
                        response["observed_evidence_summary"].as_str().unwrap(),
                    )?;
                    assert!(evidence["accepted_generation"].is_null());
                    assert_eq!(evidence["content"], record.content);
                    assert_eq!(evidence["sha256"], record.sha256);
                }
            }
        }
        let admitted:i64=sqlx::query_scalar("SELECT count(*) FROM review_source_release_admissions a,forge.entries(a.sources_json) s
             WHERE a.run_id=$1 AND forge.field(a.recipient_json,'$.principal_id')=$2 AND forge.field(s.value,'$.source.name')=$3 AND
             forge.field(s.value,'$.source.producing_generation')::bigint=$4 AND s.value->>'$.source.source_sha256'=$5")
            .bind(run_id.to_string()).bind(&allowed.id).bind(name).bind(record.generation).bind(&record.sha256).fetch_one(&pool).await?;
        assert!(
            admitted >= 2,
            "each public read must bind the accepted generation of {name}"
        );
    }
    Ok(())
}

async fn read_effect(
    f: &Fixture,
    effect: &str,
    principal: &Principal,
    tool: &str,
) -> anyhow::Result<mcp_server::protocol::JsonRpcResponse> {
    Ok(f.server
        .handle_request(
            serde_json::from_value(json!({"jsonrpc":"2.0","id":1,"method":"tools/call",
        "params":{"name":tool,"arguments":{"effect_id":effect}}}))?,
            principal,
        )
        .await)
}

#[tokio::test]
async fn native_git_recovery_unpublished_archive_records_original_inputs() -> anyhow::Result<()> {
    for before_intent in [true, false] {
        let f = fixture().await?;
        let _fault=if before_intent {
            crate::pg_fixture::WriteProbe::install(&f.pool,"publication_guards","INSERT",
                "NEW.relation='control_side_effects' AND NEW.facts->>'effect_kind'='connect_upload'",
                "RAISE EXCEPTION 'test stop before upload'").await?
        } else {
            crate::pg_fixture::WriteProbe::install(&f.pool,"workflow_output_generations","INSERT",
                "EXISTS(SELECT 1 FROM forge.side_effects p WHERE NEW.idempotency_key='release:'||p.id AND p.effect_kind='connect_upload')",
                "RAISE EXCEPTION 'test stop before pair commit'").await?
        };
        let archive:String=tokio::time::timeout(std::time::Duration::from_secs(30),async {
            loop {
                let _=Box::pin(f.executor.process_next_item()).await;
                if let Some(id)=sqlx::query_scalar("SELECT id FROM side_effects WHERE effect_kind='build_archive' AND status='settled'").fetch_optional(&f.pool).await? {return anyhow::Ok(id);}
                tokio::time::sleep(std::time::Duration::from_millis(40)).await;
            }
        }).await??;
        let allowed = Principal::new("archive-private-reader", PrincipalClass::Operator);
        let denied = Principal::new("denied-private-input", PrincipalClass::Operator);
        configure(
            &f.pool,
            f.run,
            0,
            &[PolicyRule {
                recipient: Recipient::Principal {
                    run_id: f.run,
                    principal_id: denied.id.clone(),
                },
                source_name: "release_manifest".into(),
                allowed: false,
            }],
        )
        .await?;
        for tool in ["effects.inspect", "effects.reconcile"] {
            let response = read_effect(&f, &archive, &allowed, tool).await?;
            assert!(response.error.is_none(), "{:?}", response.error);
            let payload: Value = serde_json::from_str(
                response.result.unwrap()["content"][0]["text"]
                    .as_str()
                    .unwrap(),
            )?;
            let proof: Value =
                serde_json::from_str(payload["observed_evidence_summary"].as_str().unwrap())?;
            assert!(proof["accepted_generation"].is_null());
            for input in ["release_manifest", "git_push_receipt"] {
                let record = db::repos::workflow_outputs::read_at(&f.pool, f.run, input, 1)
                    .await?
                    .unwrap();
                let seen:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM review_source_release_admissions a,forge.entries(a.sources_json) s WHERE forge.field(a.recipient_json,'$.principal_id')=$1 AND forge.field(s.value,'$.source.name')=$2 AND forge.field(s.value,'$.source.producing_generation')::bigint=1 AND s.value->>'$.source.source_sha256'=$3)")
                    .bind(&allowed.id).bind(input).bind(record.sha256).fetch_one(&f.pool).await?;
                assert!(
                    seen,
                    "unpublished archive lacks original {input} provenance"
                );
            }
            let hidden = read_effect(&f, &archive, &denied, tool).await?;
            assert_eq!(hidden.error.unwrap().data.unwrap()["code"], "not_found");
        }
        assert_eq!(
            sqlx::query_scalar::<_, i64>(
                "SELECT count(*) FROM side_effects WHERE effect_kind='connect_upload'"
            )
            .fetch_one(&f.pool)
            .await?,
            i64::from(!before_intent)
        );
    }
    Ok(())
}

#[tokio::test]
async fn native_git_recovery_published_manifests_hold_on_index_loss() -> anyhow::Result<()> {
    let f = fixture().await?;
    super::versioned_release_pairs::drive_to_generation(&f.pool, f.run, &f.executor, 3).await;
    let principal = Principal::new("manifest-completeness", PrincipalClass::Operator);
    for (kind, names) in [
        ("git_commit", ["release_manifest", "git_push_receipt"]),
        (
            "build_archive",
            ["release_bundle_manifest", "connect_upload_receipt"],
        ),
    ] {
        let id: String = sqlx::query_scalar("SELECT id FROM side_effects WHERE effect_kind=$1")
            .bind(kind)
            .fetch_one(&f.pool)
            .await?;
        let original = read_effect(&f, &id, &principal, "effects.inspect")
            .await?
            .result
            .unwrap();
        for name in names {
            let (generation, hash): (i64, String) = sqlx::query_as(
                "SELECT generation,sha256 FROM workflow_output_versions WHERE run_id=$1 AND name=$2",
            )
            .bind(f.run.to_string())
            .bind(name)
            .fetch_one(&f.pool)
            .await?;
            // Retain the native ledger, generation transaction and artifact rows.
            sqlx::query(
                "DELETE FROM workflow_output_versions WHERE run_id=$1 AND name=$2 AND generation=$3",
            )
            .bind(f.run.to_string())
            .bind(name)
            .bind(generation)
            .execute(&f.pool)
            .await?;
            for tool in ["effects.inspect", "effects.reconcile"] {
                let read = read_effect(&f, &id, &principal, tool).await?;
                assert_eq!(
                    read.error.and_then(|e| e.data).unwrap()["code"],
                    "not_found",
                    "{name}: {tool}"
                );
            }
            sqlx::query("INSERT INTO workflow_output_versions(run_id,name,generation,sha256) VALUES ($1,$2,$3,$4)")
                .bind(f.run.to_string()).bind(name).bind(generation).bind(hash).execute(&f.pool).await?;
            assert_eq!(
                read_effect(&f, &id, &principal, "effects.inspect")
                    .await?
                    .result,
                Some(original.clone())
            );
        }
        let raw: String = sqlx::query_scalar(
            "SELECT observed_evidence_summary_json FROM side_effects WHERE id=$1",
        )
        .bind(&id)
        .fetch_one(&f.pool)
        .await?;
        sqlx::query("UPDATE side_effects SET observed_evidence_summary_json=json_remove(observed_evidence_summary_json,'$.schema_version') WHERE id=$1")
            .bind(&id).execute(&f.pool).await?;
        for tool in ["effects.inspect", "effects.reconcile"] {
            assert_eq!(
                read_effect(&f, &id, &principal, tool)
                    .await?
                    .error
                    .unwrap()
                    .data
                    .unwrap()["code"],
                "not_found"
            );
        }
        sqlx::query("UPDATE side_effects SET observed_evidence_summary_json=$1 WHERE id=$2")
            .bind(raw)
            .bind(id)
            .execute(&f.pool)
            .await?;
    }
    Ok(())
}

async fn queue_build_retry(f: &Fixture, attempt: i64) -> anyhow::Result<StageExecutionId> {
    let run = f.run;
    let mut retry = make_stage(StageExecutionId::new(), run);
    retry.stage_id = "state_11_manual_release".into();
    retry.stage_type = Some("release".into());
    retry.attempt_number = attempt;
    stages::insert(&f.pool, &retry).await?;
    sqlx::query(
        "UPDATE work_items SET status='completed' WHERE kind='advance_run' AND status='pending'",
    )
    .execute(&f.pool)
    .await?;
    engine::work_queue::WorkQueue::new(f.pool.clone()).enqueue(db::work_item::WorkItemKind::InvokeAgent,Some(run),Some(retry.stage_id.clone()),json!({
        "run_id":run,"stage_id":retry.stage_id,"stage_execution_id":retry.id,"agent_id":"build_archive_and_push_connect",
        "task_name":"build_archive_and_push_connect","task_inputs":["release_manifest","git_push_receipt"],
        "task_outputs":["release_bundle_manifest","connect_upload_receipt"],"task_index":1,"total_tasks":2,
        "provider":"claude","model":"test","effort":"low","session_reuse_scope":null
    })).await?;
    Ok(retry.id)
}

#[tokio::test]
async fn native_git_recovery_reused_archive_retains_original_ancestry() -> anyhow::Result<()> {
    use db::repos::workflow_outputs::{self, CommitOutputs};
    use std::collections::BTreeMap;
    let f = fixture().await?;
    let run = f.run;
    let stage: String = sqlx::query_scalar("SELECT id FROM stage_executions WHERE run_id=$1")
        .bind(run.to_string())
        .fetch_one(&f.pool)
        .await?;
    let original_source = "original_release_authority";
    workflow_outputs::commit(
        &f.pool,
        &CommitOutputs {
            run_id: run,
            stage_execution_id: &stage,
            agent_execution_id: None,
            expected_generation: 0,
            idempotency_key: "initial-native-input",
            inputs: &[],
            outputs: &BTreeMap::from([(original_source.into(), "original approval".into())]),
        },
    )
    .await?;
    sqlx::query("UPDATE work_items SET payload_json=(payload_json::jsonb||jsonb_build_object('task_inputs',json_build_array($1)::text))::text WHERE kind='invoke_agent' AND payload_json->>'$.agent_id'='commit_and_push_to_github'")
        .bind(original_source).execute(&f.pool).await?;
    let stop_first_attempt_upload=crate::pg_fixture::WriteProbe::install(&f.pool,"publication_guards","INSERT",
        "NEW.relation='control_side_effects' AND ((NEW.facts->>'effect_kind')='connect_upload')","RAISE EXCEPTION 'test stop before upload'").await?;
    let archive:String=tokio::time::timeout(std::time::Duration::from_secs(30),async {
        loop {
            let _=Box::pin(f.executor.process_next_item()).await;
            if let Some(id)=sqlx::query_scalar("SELECT id FROM side_effects WHERE effect_kind='build_archive' AND status='settled'").fetch_optional(&f.pool).await? {return anyhow::Ok(id);}
            tokio::time::sleep(std::time::Duration::from_millis(40)).await;
        }
    }).await??;
    stop_first_attempt_upload.remove()
        .await?;
    let after_first = workflow_outputs::current_generation(&f.pool, run).await?;
    let mut copies = BTreeMap::new();
    for name in ["git_push_receipt", "release_manifest"] {
        let version = workflow_outputs::read_at(&f.pool, run, name, after_first)
            .await?
            .unwrap();
        assert_eq!(version.generation, 2);
        copies.insert(name.into(), version.content);
    }
    // A restart may consume the retained archive with its exact original inputs.
    let retry = queue_build_retry(&f, 2).await?;
    super::versioned_release_pairs::drive_to_generation(&f.pool, run, &f.executor, after_first + 2)
        .await;
    let published = after_first + 1;
    let replayed:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM native_release_effect_basis b JOIN side_effects p ON p.id=b.effect_id JOIN side_effects f ON f.id=b.first_effect_id WHERE f.id=$1 AND f.agent_execution_id<>p.agent_execution_id AND p.stage_execution_id=$2)")
        .bind(&archive).bind(retry.to_string()).fetch_one(&f.pool).await?;
    assert!(replayed);
    // Identical bytes can have independent publication ancestry. They cannot
    // authorize a later execution to replay the first archive or its upload.
    let independent = queue_build_retry(&f, 3).await?;
    let alternate = workflow_outputs::commit(
        &f.pool,
        &CommitOutputs {
            run_id: run,
            stage_execution_id: &independent.to_string(),
            agent_execution_id: None,
            expected_generation: published + 1,
            idempotency_key: "independent-authority",
            inputs: &[],
            outputs: &copies,
        },
    )
    .await?;

    let attempts: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM side_effect_attempts")
        .fetch_one(&f.pool)
        .await?;
    let rejected = tokio::time::timeout(std::time::Duration::from_secs(30), async {
        loop {
            match Box::pin(f.executor.process_next_item()).await {
                Err(error) => return error,
                Ok(false) => tokio::time::sleep(std::time::Duration::from_millis(40)).await,
                Ok(true) => {}
            }
        }
    })
    .await?;
    assert!(
        format!("{rejected:#}").contains("accepted source version changed"),
        "{rejected:#}"
    );
    assert_eq!(
        workflow_outputs::current_generation(&f.pool, run).await?,
        alternate
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM side_effect_attempts")
            .fetch_one(&f.pool)
            .await?,
        attempts
    );
    let allowed = Principal::new("original-and-retry-reader", PrincipalClass::Operator);
    let denied = Principal::new("retry-only-reader", PrincipalClass::Operator);
    configure(
        &f.pool,
        run,
        0,
        &[PolicyRule {
            recipient: Recipient::Principal {
                run_id: run,
                principal_id: denied.id.clone(),
            },
            source_name: original_source.into(),
            allowed: false,
        }],
    )
    .await?;
    for (generation, name, permitted) in [
        (alternate, "release_manifest", true),
        (2, "release_manifest", false),
        (published, "release_bundle_manifest", false),
        (published + 1, "delivery_receipt", false),
    ] {
        for p in [&allowed, &denied] {
            let req = serde_json::from_value(
                json!({"jsonrpc":"2.0","id":1,"method":"resources/read","params":{"uri":format!("chainworks://runs/{run}/workflow-outputs/{generation}/{name}")}}),
            )?;
            let reply = f.server.handle_request(req, p).await;
            assert_eq!(
                reply.result.is_some(),
                p == &allowed || permitted,
                "{name} g{generation} {:?}",
                reply.error
            );
        }
    }
    for tool in ["effects.inspect", "effects.reconcile"] {
        assert!(read_effect(&f, &archive, &allowed, tool)
            .await?
            .result
            .is_some());
        assert_eq!(
            read_effect(&f, &archive, &denied, tool)
                .await?
                .error
                .unwrap()
                .data
                .unwrap()["code"],
            "not_found"
        );
    }
    Ok(())
}
