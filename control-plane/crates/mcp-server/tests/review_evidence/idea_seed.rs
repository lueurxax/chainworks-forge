use super::*;
use db::evidence_spool::sha256_hex;

pub(super) async fn resource(f: &Fixture, principal: &Principal, uri: &str) -> JsonRpcResponse {
    f.server
        .handle_request(
            JsonRpcRequest {
                jsonrpc: "2.0".into(),
                id: Some(json!(1)),
                method: "resources/read".into(),
                params: Some(json!({"uri":uri})),
            },
            principal,
        )
        .await
}

async fn check_idea_routes(
    f: &Fixture,
    principal: &Principal,
    protected: &str,
    legacy: &str,
    visible: bool,
) -> Result<()> {
    let list = payload(f.call(principal, "ideas.list", json!({})).await);
    assert!(list.as_array().unwrap().iter().any(|i| i["id"] == legacy));
    assert_eq!(
        list.as_array()
            .unwrap()
            .iter()
            .any(|i| i["id"] == protected),
        visible,
        "ideas.list for {}",
        principal.id
    );
    let list_resource = resource(f, principal, "chainworks://ideas").await;
    assert!(list_resource.error.is_none(), "{:?}", list_resource.error);
    let list_resource = list_resource.result.unwrap().to_string();
    assert!(list_resource.contains(legacy));
    assert_eq!(list_resource.contains(protected), visible);
    let one = resource(f, principal, &format!("idea://{protected}")).await;
    if visible {
        assert!(one.result.unwrap().to_string().contains("seed-marker"));
    } else {
        let missing = resource(f, principal, &format!("idea://{}", IdeaId::new())).await;
        assert_eq!(
            serde_json::to_value(one.error)?,
            serde_json::to_value(missing.error)?
        );
        assert!(one.result.is_none());
    }
    let run_resource = resource(f, principal, &format!("run://{}", f.run)).await;
    assert_eq!(
        serde_json::to_string(&run_resource.result)?.contains("cw/seed-marker-title/"),
        visible,
        "title-derived branch metadata for {}",
        principal.id
    );
    let schema = async_graphql::Schema::build(
        graphql_server::schema::QueryRoot,
        async_graphql::EmptyMutation,
        async_graphql::EmptySubscription,
    )
    .data(f.pool.clone())
    .finish();
    if auth::review_context::require_run(principal, f.run).is_ok() {
        let reply = schema
            .execute(
                async_graphql::Request::new(format!(
                    r#"{{ run(id:"{}") {{ projectKey }} }}"#,
                    f.run
                ))
                .data(principal.clone()),
            )
            .await;
        assert!(reply.errors.is_empty(), "{:?}", reply.errors);
        let run = reply.data.into_json()?;
        assert_eq!(
            run["run"]["projectKey"].as_str(),
            visible.then_some("seed-marker metadata")
        );
    }
    let gql=schema.execute(async_graphql::Request::new(format!(r#"{{ ideas {{ id title body projectKey }} one:idea(id:"{protected}"){{ id title body }} absent:idea(id:"{}"){{ id }} }}"#,IdeaId::new())).data(principal.clone())).await;
    assert!(gql.errors.is_empty(), "{:?}", gql.errors);
    let gql = gql.data.into_json()?;
    assert_eq!(gql["one"].is_object(), visible);
    assert!(gql["ideas"]
        .as_array()
        .unwrap()
        .iter()
        .any(|i| i["id"] == legacy));
    assert_eq!(gql.to_string().contains("seed-marker"), visible);
    if !visible {
        assert_eq!(gql["one"], gql["absent"]);
        assert!(!gql.to_string().contains(protected));
    }
    Ok(())
}

#[tokio::test]
async fn p113_idea_seed_reads_require_every_protected_origin_and_current_source_grant() -> Result<()>
{
    for profile in ["quarantine", "ordinary", "shared"] {
        let dir = tempfile::tempdir()?;
        let url = format!(
            "sqlite://{}?mode=rwc",
            dir.path().join("ideas.db").display()
        );
        let old = SqlitePool::connect(&url).await?;
        sqlx::migrate::Migrator::with_migrations(
            db::migrate::MIGRATOR
                .iter()
                .filter(|m| m.version < 128)
                .cloned()
                .collect(),
        )
        .run(&old)
        .await?;
        let mut a = Fixture::on(old.clone()).await?;
        let b = Fixture::on(old.clone()).await?;
        super::upgrade_quarantine::freeze_v1_workflow(&a).await?;
        let protected: String = sqlx::query_scalar("SELECT idea_id FROM runs WHERE id=?")
            .bind(a.run.to_string())
            .fetch_one(&old)
            .await?;
        let legacy: String = sqlx::query_scalar("SELECT idea_id FROM runs WHERE id=?")
            .bind(b.run.to_string())
            .fetch_one(&old)
            .await?;
        sqlx::query("UPDATE runs SET target_branch='cw/seed-marker-title/abcd1234',worktree_root='/tmp/cw-seed-marker-title-abcd1234',project_key='seed-marker metadata' WHERE id=?")
            .bind(a.run.to_string()).execute(&old).await?;
        let title = "seed-marker title";
        let body = "seed-marker original text";
        sqlx::query(
            "UPDATE ideas SET title=?,body=?,project_key='seed-marker metadata' WHERE id=?",
        )
        .bind(title)
        .bind(body)
        .bind(&protected)
        .execute(&old)
        .await?;
        let agent = domain::ids::AgentExecutionId::new().to_string();
        sqlx::query("INSERT INTO agent_executions(id,stage_execution_id,agent_id,provider,status,started_at) VALUES(?,?,'normalizer','fixture','completed','2026-12-09T00:00:00Z')")
            .bind(&agent).bind(&a.stage).execute(&old).await?;
        let digest = sha256_hex(&serde_json::to_vec(&(&protected, title, body))?);
        sqlx::query("INSERT INTO workflow_output_generations(run_id,generation,stage_execution_id,agent_execution_id,base_generation,inputs_json,idempotency_key,request_hash,created_at) VALUES(?,1,?,?,0,'[\"input.idea\"]','normalize',?,'2026-12-09T00:00:00Z')")
            .bind(a.run.to_string()).bind(&a.stage).bind(&agent).bind(&digest).execute(&old).await?;
        let basis = json!({"kind":"declared_initial_idea","idea_id":protected,"task_name":"normalize_idea_and_open_run"});
        sqlx::query("INSERT INTO workflow_output_input_provenance VALUES(?,1,'input.idea','inline_idea',NULL,?,?)").bind(a.run.to_string()).bind(&digest).bind(basis.to_string()).execute(&old).await?;
        let mut rules = vec![
            json!({"recipient":{"kind":"principal","run_id":a.run,"principal_id":"seed-denied"},"source_name":"input.idea","allowed":false}),
            json!({"recipient":{"kind":"principal","run_id":a.run,"principal_id":"alias-denied"},"source_name":"idea","allowed":false}),
        ];
        if profile == "quarantine" {
            rules.push(json!({"recipient":{"kind":"agent","run_id":a.run,"role_id":"normalizer","stage_execution_id":a.stage,"agent_execution_id":agent},"source_name":"input.idea","allowed":false}));
        }
        sqlx::query(
            "INSERT INTO review_source_access_policies VALUES(?,1,?,'2026-12-09T00:00:00Z')",
        )
        .bind(a.run.to_string())
        .bind(serde_json::to_string(&rules)?)
        .execute(&old)
        .await?;
        if profile == "shared" {
            sqlx::query("UPDATE runs SET idea_id=? WHERE id=?")
                .bind(&protected)
                .bind(b.run.to_string())
                .execute(&old)
                .await?;
            sqlx::query(
                "INSERT INTO review_source_access_policies VALUES(?,1,'[]','2026-12-09T00:00:00Z')",
            )
            .bind(b.run.to_string())
            .execute(&old)
            .await?;
        }
        old.close().await;
        db::migrate::run_preflight(&url, Some(dir.path())).await?;
        a.pool = db::pool::create_pool(&url).await?;
        db::writer::register_shared_writer(
            &a.pool,
            Arc::new(db::writer::DbWriter::new(a.pool.clone())),
        )
        .await?;
        a.server = Fixture::server(&a.pool)?;
        assert_eq!(
            db::repos::review_source_access::store_quarantined(&a.pool).await?,
            profile != "ordinary"
        );
        let mut allowed = Principal::new("allowed", PrincipalClass::Operator);
        allowed.run_scope = Some([a.run.to_string(), b.run.to_string()].into_iter().collect());
        check_idea_routes(&a, &allowed, &protected, &legacy, true).await?;
        for reader in ["seed-denied", "alias-denied"] {
            let mut denied = Principal::new(reader, PrincipalClass::Operator);
            denied.run_scope = allowed.run_scope.clone();
            check_idea_routes(&a, &denied, &protected, &legacy, false).await?;
        }
        let mut other = allowed.clone();
        other.run_scope = Some([b.run.to_string()].into_iter().collect());
        check_idea_routes(&a, &other, &protected, &legacy, false).await?;
        if profile == "shared" {
            let mut first = allowed.clone();
            first.run_scope = Some([a.run.to_string()].into_iter().collect());
            check_idea_routes(&a, &first, &protected, &legacy, false).await?;
        }
        if profile == "ordinary" {
            payload(a.call(&allowed,"review_source_access.configure.v1",json!({"run_id":a.run,"expected_version":1,
                "rules":[{"recipient":{"kind":"principal","run_id":a.run,"principal_id":allowed.id},"source_name":"input.idea","allowed":false}]})).await);
            check_idea_routes(&a, &allowed, &protected, &legacy, false).await?;
        }
    }
    Ok(())
}

#[tokio::test]
async fn p113_idea_seed_rechecks_created_idea_replay_and_original_native_receipt() -> Result<()> {
    let f = Fixture::new().await?;
    let creator = Principal::new("creator", PrincipalClass::Operator);
    let args = json!({"title":"seed-marker historical title","body":"seed-marker historical body","idempotency_key":uuid::Uuid::now_v7().to_string()});
    let created = payload(f.call(&creator, "ideas.create", args.clone()).await);
    let idea = created["idea"]["id"].as_str().unwrap();
    sqlx::query("UPDATE runs SET idea_id=? WHERE id=?")
        .bind(idea)
        .bind(f.run.to_string())
        .execute(&f.pool)
        .await?;
    let receipt = json!({"idea_title":args["title"]}).to_string();
    let outputs = BTreeMap::from([("delivery_receipt".into(), receipt.clone())]);
    let mut tx = f.pool.begin().await?;
    let generation = workflow_outputs::commit_tx(
        &mut tx,
        &CommitOutputs {
            run_id: f.run,
            stage_execution_id: &f.stage,
            agent_execution_id: None,
            expected_generation: 0,
            idempotency_key: "historical-delivery",
            inputs: &[],
            outputs: &outputs,
        },
    )
    .await?;
    db::repos::review_source_access::record_system_delivery_sources_tx(
        &mut tx,
        f.run,
        generation,
        &[],
    )
    .await?;
    tx.commit().await?;
    assert_eq!(
        payload(f.call(&creator, "ideas.create", args.clone()).await),
        created
    );
    let native_task = domain::ids::AgentExecutionId::new().to_string();
    sqlx::query("INSERT INTO agent_executions(id,stage_execution_id,agent_id,provider,status,started_at) VALUES(?,?,'commit_and_push_to_github','system','running','2026-12-09T00:00:00Z')")
        .bind(&native_task).bind(&f.stage).execute(&f.pool).await?;
    sqlx::query("UPDATE runs SET status='running' WHERE id=?")
        .bind(f.run.to_string())
        .execute(&f.pool)
        .await?;
    let task = json!({"task_name":"commit_and_push_to_github","agent_id":"commit_and_push_to_github","stage_execution_id":f.stage,
        "task_inputs":[],"task_outputs":["release_manifest"],"workflow_output_generation":generation,
        "workflow_output_execution":native_task,"workflow_data_plane":"forge_api_v1","p058_claimed":{"agent_execution_id":native_task}});
    sqlx::query("INSERT INTO work_items(id,kind,payload_json,status,run_id,stage_id,created_at,scheduled_at) VALUES(?,'invoke_agent',?,'running',?,'review','now','now')")
        .bind(&native_task).bind(task.to_string()).bind(f.run.to_string()).execute(&f.pool).await?;
    sqlx::query("INSERT INTO artifact_source_generation_claims(run_id,owner_id,stage_execution_id,agent_execution_id,source_work_item_id,created_at,updated_at) VALUES(?1,?2,?2,?3,?3,'now','now')")
        .bind(f.run.to_string()).bind(&f.stage).bind(&native_task).execute(&f.pool).await?;
    let manifest = json!({"commit_message":args["title"]}).to_string();
    let outputs = BTreeMap::from([("release_manifest".into(), manifest.clone())]);
    let git_generation = workflow_outputs::commit(
        &f.pool,
        &CommitOutputs {
            run_id: f.run,
            stage_execution_id: &f.stage,
            agent_execution_id: Some(&native_task),
            expected_generation: generation,
            idempotency_key: "historical-git",
            inputs: &[],
            outputs: &outputs,
        },
    )
    .await?;
    let admin = Principal::new("admin", PrincipalClass::Operator);
    payload(f.call(&admin,"review_source_access.configure.v1",json!({"run_id":f.run,"expected_version":0,
        "rules":[{"recipient":{"kind":"principal","run_id":f.run,"principal_id":creator.id},"source_name":"input.idea","allowed":false}]})).await);
    // Current title drift does not invalidate authorized, immutable historical bytes.
    sqlx::query("UPDATE ideas SET title='current title' WHERE id=?")
        .bind(idea)
        .execute(&f.pool)
        .await?;
    let git = f.args(
        "release_manifest",
        git_generation,
        &manifest,
        json!({"type":"json_pointer","pointer":"/commit_message"}),
    );
    let admitted_git = payload(f.call(&admin, "review_evidence.read.v1", git.clone()).await);
    assert_eq!(
        STANDARD.decode(admitted_git["fragment_base64"].as_str().unwrap())?,
        serde_json::to_vec(&args["title"])?
    );
    assert_eq!(
        code(f.call(&creator, "review_evidence.read.v1", git).await),
        "not_found"
    );
    let exact = f.args(
        "delivery_receipt",
        generation,
        &receipt,
        json!({"type":"json_pointer","pointer":"/idea_title"}),
    );
    let admitted = payload(
        f.call(&admin, "review_evidence.read.v1", exact.clone())
            .await,
    );
    assert_eq!(
        STANDARD.decode(admitted["fragment_base64"].as_str().unwrap())?,
        serde_json::to_vec(&args["title"])?
    );
    let replay = f.call(&creator, "ideas.create", args).await;
    assert!(
        replay.result.is_none(),
        "creation replay leaked the previously cached Idea"
    );
    assert_eq!(code(replay), "not_found");
    assert_eq!(
        code(f.call(&creator, "review_evidence.read.v1", exact).await),
        "not_found"
    );
    Ok(())
}

#[tokio::test]
async fn p113_idea_seed_run_start_replays_and_new_requests_require_source_authority() -> Result<()>
{
    let f = Fixture::new().await?;
    let creator = Principal::new("creator", PrincipalClass::Operator);
    let admin = Principal::new("admin", PrincipalClass::Operator);
    let created = payload(f.call(&creator,"ideas.create",json!({"title":"protected project","body":"body","project_key":"seed-project-marker","idempotency_key":uuid::Uuid::now_v7().to_string()})).await);
    let idea = &created["idea"]["id"];
    let repo = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let workflow = f.root.path().join("workflow.yaml");
    let catalog = f.root.path().join("agents/agents.yaml");
    std::fs::copy(repo.join("examples/workflows/workflow.yaml"), &workflow)?;
    let worktrees = tempfile::tempdir()?;
    for args in [
        vec!["init", "--initial-branch", "main"],
        vec![
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "commit",
            "--allow-empty",
            "-m",
            "initial",
        ],
    ] {
        let git = std::process::Command::new("git")
            .args(args)
            .current_dir(f.root.path())
            .output()?;
        anyhow::ensure!(git.status.success(), "prepare the local delivery fixture");
    }
    let delivery = json!({"repo_identifier":"fixture","repo_root":f.root.path(),"base_branch":"main",
        "worktree_base_path":worktrees.path(),"target_branch":"cw/release","release_target_id":"local",
        "release_mode":"sandbox"});
    // The production compiler freezes the catalog together with its pinned
    // model matrix, escalation policy, and declared skill bundles.
    let copied = std::process::Command::new("cp")
        .arg("-R")
        .arg(repo.join("examples/agents"))
        .arg(f.root.path().join("agents"))
        .status()?;
    anyhow::ensure!(
        copied.success(),
        "copy fixture agent catalog and its dependencies"
    );
    let mut args = json!({"idea_id":idea,"workflow_id":"wf","workflow_title":"Title",
        "workspace_root":f.root.path(),"artifact_root":f.root.path().join("artifacts"),
        "workflow_yaml_path":workflow,"agent_catalog_yaml_path":catalog,"delivery_configuration_json":delivery.to_string(),
        "idempotency_key":uuid::Uuid::now_v7().to_string()});
    let response = f.call(&creator, "runs.start", args.clone()).await;
    if let Some(error) = &response.error {
        let journal: Vec<Option<String>> =
            sqlx::query_scalar("SELECT error FROM command_journal WHERE command_type='StartRun'")
                .fetch_all(&f.pool)
                .await?;
        anyhow::bail!("initial run start failed: {error:?}; journal={journal:?}");
    }
    let started = payload(response);
    assert_eq!(started["project_key"], "seed-project-marker");
    assert_eq!(
        payload(f.call(&creator, "runs.start", args.clone()).await),
        started
    );
    let run = &started["id"];
    payload(f.call(&admin,"review_source_access.configure.v1",json!({"run_id":run,"expected_version":0,
        "rules":[{"recipient":{"kind":"principal","run_id":run,"principal_id":"creator"},"source_name":"input.idea","allowed":false}]})).await);
    assert_eq!(
        code(f.call(&creator, "runs.start", args.clone()).await),
        "not_found"
    );
    args["idempotency_key"] = json!(uuid::Uuid::now_v7().to_string());
    assert_eq!(
        code(f.call(&creator, "runs.start", args).await),
        "not_found"
    );
    let projection = payload(f.call(&creator, "runs.get", json!({"run_id":run})).await);
    assert!(!projection.to_string().contains("seed-project-marker"));
    Ok(())
}
