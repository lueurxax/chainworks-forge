//! Exercise the real tracked-database upgrade and public evidence surfaces.
use super::*;
use db::{evidence_spool::sha256_hex, repos::review_context, writer};
use domain::review_context::*;

const HOLD: &str = "unconfined_provider_source_conflict";

async fn register_writer(pool: &SqlitePool) -> Result<()> {
    writer::register_shared_writer(pool, Arc::new(writer::DbWriter::new(pool.clone()))).await
}

pub(super) async fn freeze_v1_workflow(f: &Fixture) -> Result<()> {
    // Persist the real compiler's frozen snapshot pair. Pre-obligation P113
    // snapshots contained the opt-in, but omitted the later revision marker.
    let repo = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let path = f.root.path().join("frozen-workflow.yaml");
    std::fs::write(
        &path,
        std::fs::read_to_string(repo.join("examples/workflows/full-mvp-live.yaml"))?.replacen(
            "workflow:\n",
            "workflow:\n  review_context_contract_version: v1\n",
            1,
        ),
    )?;
    let mut run = db::repos::runs::find_by_id(&f.pool, f.run).await?.unwrap();
    run.workflow_yaml_path = Some(path.to_string_lossy().into());
    run.agent_catalog_yaml_path = Some(
        repo.join("examples/agents/agents.yaml")
            .to_string_lossy()
            .into(),
    );
    let frozen = engine::command_handler::compile_run_plan_for_run(&run)?.unwrap();
    let mut workflow: Value = serde_json::from_str(&frozen.workflow_snapshot_json)?;
    workflow["workflow"]
        .as_object_mut()
        .unwrap()
        .remove("review_obligation_schema_version");
    let workflow = workflow.to_string();
    sqlx::query("UPDATE runs SET workflow_snapshot_json=?, workflow_snapshot_hash=?, catalog_snapshot_json=?, catalog_snapshot_hash=?, workflow_yaml_path=?, agent_catalog_yaml_path=? WHERE id=?")
        .bind(&workflow).bind(sha256_hex(workflow.as_bytes())).bind(&frozen.catalog_snapshot_json).bind(&frozen.catalog_snapshot_hash)
        .bind(run.workflow_yaml_path).bind(run.agent_catalog_yaml_path).bind(f.run.to_string()).execute(&f.pool).await?;

    Ok(())
}

async fn seed_history(f: &Fixture, body: &str) -> Result<Value> {
    let source = SourceReference {
        run_id: f.run,
        name: "proposal_current".into(),
        producing_generation: 1,
        source_sha256: sha256_hex(body.as_bytes()),
    };
    freeze_v1_workflow(f).await?;
    let agent = domain::ids::AgentExecutionId::new().to_string();
    let finding = json!({"issues":[{"issue_id":"F-1","text":format!("Check {body}")}]}).to_string();
    let review = SourceReference {
        run_id: f.run,
        name: "proposal_review_security".into(),
        producing_generation: 1,
        source_sha256: sha256_hex(finding.as_bytes()),
    };
    let hashes = BTreeMap::from([
        (source.name.as_str(), source.source_sha256.clone()),
        (review.name.as_str(), review.source_sha256.clone()),
    ]);
    let request_hash = sha256_hex(&serde_json::to_vec(&(
        f.run,
        &f.stage,
        Some(&agent),
        0,
        std::collections::BTreeSet::<String>::new(),
        hashes,
    ))?);
    let mut tx = f.pool.begin().await?;
    sqlx::query("INSERT INTO agent_executions(id,stage_execution_id,agent_id,provider,status,started_at) VALUES(?,?,'reviewer','fixture','completed','2026-12-09T00:00:00Z')")
        .bind(&agent).bind(&f.stage).execute(&mut *tx).await?;
    let recipient = json!({"kind":"agent","run_id":f.run,"stage_execution_id":f.stage,"agent_execution_id":agent,"role_id":"reviewer"});
    sqlx::query("INSERT INTO review_source_release_admissions(admission_id,run_id,recipient_json,policy_version,sources_json,admitted_at) VALUES(?,?,?,0,'[]','2026-12-09T00:00:00Z')")
        .bind(uuid::Uuid::new_v4().to_string()).bind(f.run.to_string()).bind(recipient.to_string()).execute(&mut *tx).await?;
    sqlx::query("INSERT INTO workflow_output_generations(run_id,generation,stage_execution_id,agent_execution_id,base_generation,inputs_json,idempotency_key,request_hash,created_at) VALUES(?,1,?,?,0,'[]','original',?,'2026-12-09T00:00:00Z')")
        .bind(f.run.to_string()).bind(&f.stage).bind(&agent).bind(request_hash).execute(&mut *tx).await?;
    for (record, content) in [(&source, body), (&review, finding.as_str())] {
        sqlx::query(
            "INSERT INTO workflow_output_objects(sha256,size_bytes,inline_body) VALUES(?,?,?)",
        )
        .bind(&record.source_sha256)
        .bind(content.len() as i64)
        .bind(content.as_bytes())
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "INSERT INTO workflow_output_versions(run_id,generation,name,sha256) VALUES(?,1,?,?)",
        )
        .bind(f.run.to_string())
        .bind(&record.name)
        .bind(&record.source_sha256)
        .execute(&mut *tx)
        .await?;
    }
    // Ordinary cumulative turn measurements alone make the historical GET paged.
    sqlx::query("WITH RECURSIVE turns(n) AS (SELECT 1 UNION ALL SELECT n+1 FROM turns WHERE n<2500)
        INSERT INTO review_provider_calls(agent_execution_id,call_key,run_id,started_at_us,send_state,send_evidence,sent_at_us,duration_us,provider_status,input_tokens)
        SELECT ?,'prompt-'||n,?,n*100,'sent','prompt_flushed',n*100+1,3,'completed',7 FROM turns")
        .bind(&agent).bind(f.run.to_string()).execute(&mut *tx).await?;
    let plan = ReviewerScopePlan {
        run_id: f.run,
        source_review_pass_id: "original".into(),
        review_pass_id: "review".into(),
        reviewed_proposal: source.clone(),
        assignments: vec![],
        items: vec![ReviewItemRevision {
            run_id: f.run,
            source_review_pass_id: "original".into(),
            item_id: "issue".into(),
            item_revision: 1,
            previous_item_revision: None,
            obligation: None,
            criteria: vec![ReviewCriterion {
                criterion_id: "criterion".into(),
                required: true,
                sources: vec![EvidenceReference {
                    source: review.clone(),
                    selector: EvidenceSelector::JsonPointer {
                        pointer: "/issues/0".into(),
                    },
                }],
                source_issue_ids: vec![SourceIssueReference {
                    source: review,
                    issue_id: "F-1".into(),
                }],
            }],
        }],
    };
    review_context::accept_scope_plan_tx(&mut tx, &plan).await?;
    review_context::record_author_answers_tx(&mut tx, f.run, "original", &["issue".into()]).await?;
    tx.commit().await?;
    let expected = review_context::readback_json(&f.pool, f.run).await?;
    assert_eq!(expected["passes"][0]["answered_item_count"], 1);
    assert_eq!(expected["provider_usage"]["input_tokens"], 17_500);
    assert_eq!(expected["provider_usage"]["call_count"], 2500);
    Ok(expected)
}

#[tokio::test]
async fn p113_quarantined_upgrade_preserves_historical_public_readback() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let url = format!(
        "sqlite://{}?mode=rwc",
        dir.path().join("history.db").display()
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
    register_writer(&old).await?;
    let mut a = Fixture::on(old.clone()).await?;
    let mut b = Fixture::on(old.clone()).await?;
    let history_a = seed_history(&a, "first historical proposal").await?;
    let history_b = seed_history(&b, "second historical proposal").await?;
    super::attach_receipt::seed_receipt(&a, "upgrade-attach", "/fixture/.claude/projects/old/session.jsonl").await?;
    let old_handle = review_context::capture(&old, a.run)
        .await?
        .freeze(&old)
        .await?;
    // This same authorized principal received the handle before its source was revoked.
    let old_page = review_context::snapshot::admit_page(
        &old,
        a.run,
        "source-denied",
        old_handle["snapshot_sha256"].as_str().unwrap(),
        0,
    )
    .await?;
    assert_eq!(old_page["snapshot_sha256"], old_handle["snapshot_sha256"]);
    for f in [&a, &b] {
        let rules = json!([{"recipient":{"kind":"principal","run_id":f.run,"principal_id":"source-denied"},"source_name":"proposal_current","allowed":false}]);
        sqlx::query(
            "INSERT INTO review_source_access_policies VALUES(?,1,?,'2026-12-09T00:00:00Z')",
        )
        .bind(f.run.to_string())
        .bind(rules.to_string())
        .execute(&old)
        .await?;
    }
    assert_eq!(old_handle["representation"], "paged_json_v1");
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT MAX(version) FROM _sqlx_migrations")
            .fetch_one(&old)
            .await?,
        127
    );
    old.close().await;

    let upgraded = db::migrate::run_preflight(&url, Some(dir.path())).await?;
    assert!(upgraded.applied_migrations && upgraded.backup_path.unwrap().is_file());
    let current = db::pool::create_pool(&url).await?;
    register_writer(&current).await?;
    assert!(db::repos::review_source_access::store_quarantined(&current).await?);
    let schema = async_graphql::Schema::build(
        graphql_server::schema::QueryRoot,
        async_graphql::EmptyMutation,
        async_graphql::EmptySubscription,
    )
    .data(current.clone())
    .finish();
    // Reading retained P086 evidence authorizes the frozen source policy and
    // appends an access receipt to the quarantined store.
    let request = async_graphql::Request::new(format!(
        r#"{{providerSessionAttachReceipt(continuationId:"upgrade-attach",runId:"{}")}}"#,
        a.run
    )).data(Principal::new("attach-reader", PrincipalClass::Operator));
    let response = schema.execute(request).await;
    assert!(response.errors.is_empty(), "{:?}", response.errors);
    assert!(response.data.into_json()?.to_string().contains("/fixture/.claude/projects/old/session.jsonl"));
    let reads: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM p086_receipt_access_audit WHERE principal_id='attach-reader' AND outcome='raw_read'"
    ).fetch_one(&current).await?;
    assert_eq!(reads, 1);
    for (f, expected, body, prior) in [
        (
            &mut a,
            history_a,
            "first historical proposal",
            Some(old_handle),
        ),
        (&mut b, history_b, "second historical proposal", None),
    ] {
        f.pool = current.clone();
        f.server = Fixture::server(&current)?;
        let mut reader = Principal::new("historical-reader", PrincipalClass::Operator);
        reader.run_scope = Some([f.run.to_string()].into_iter().collect());
        let manifest = payload(
            f.call(&reader, "review_context.get.v1", json!({"run_id":f.run}))
                .await,
        );
        assert!(manifest["size_bytes"].as_u64().unwrap() > 1024 * 1024);
        assert_eq!(manifest["answered_item_count"], 1);
        if let Some(prior) = prior {
            assert_eq!(manifest, prior);
        }
        let report = payload(
            f.call(&reader, "reports.get", json!({"run_id":f.run}))
                .await,
        );
        assert_eq!(
            report["reports"]
                .as_array()
                .unwrap()
                .iter()
                .find(|r| r["name"] == "mcp_execution_truth")
                .unwrap()["review_context"],
            manifest
        );
        let digest = manifest["snapshot_sha256"].as_str().unwrap();
        let gql=schema.execute(async_graphql::Request::new(format!(r#"{{ summary:reviewContext(runId:"{}") page:reviewContext(runId:"{}",snapshotSha256:"{digest}",page:0) }}"#,f.run,f.run)).data(reader.clone())).await;
        assert!(gql.errors.is_empty(), "{:?}", gql.errors);
        let gql = gql.data.into_json()?;
        assert_eq!(gql["summary"], manifest);
        let mut actual = Vec::new();
        for index in 0..manifest["page_count"].as_u64().unwrap() {
            let page = payload(
                f.call(
                    &reader,
                    "review_context.get.v1",
                    json!({"run_id":f.run,"snapshot_sha256":digest,"page":index}),
                )
                .await,
            );
            if index == 0 {
                assert_eq!(gql["page"], page);
            }
            actual.extend(STANDARD.decode(page["data_base64"].as_str().unwrap())?);
        }
        assert_eq!(sha256_hex(&actual), digest);
        assert_eq!(serde_json::from_slice::<Value>(&actual)?, expected);
        let args = f.args(
            "proposal_current",
            1,
            body,
            json!({"type":"bytes","start":0,"end":body.len()}),
        );
        let exact = payload(
            f.call(&reader, "review_evidence.read.v1", args.clone())
                .await,
        );
        assert_eq!(
            STANDARD.decode(exact["fragment_base64"].as_str().unwrap())?,
            body.as_bytes()
        );
        let mut denied = Principal::new("source-denied", PrincipalClass::Operator);
        denied.run_scope = reader.run_scope.clone();
        for (tool, args) in [
            ("review_context.get.v1", json!({"run_id":f.run})),
            ("reports.get", json!({"run_id":f.run})),
            (
                "review_context.get.v1",
                json!({"run_id":f.run,"snapshot_sha256":digest,"page":0}),
            ),
            ("review_evidence.read.v1", args),
        ] {
            assert_eq!(code(f.call(&denied, tool, args).await), "not_found");
        }
        let denied_gql = schema
            .execute(
                async_graphql::Request::new(format!(
                    r#"{{ reviewContext(runId:"{}",snapshotSha256:"{digest}",page:0) }}"#,
                    f.run
                ))
                .data(denied),
            )
            .await;
        assert_eq!(denied_gql.errors[0].message, "not_found");
        let change = f
            .call(
                &reader,
                "review_source_access.configure.v1",
                json!({"run_id":f.run,"expected_version":1,"rules":[]}),
            )
            .await;
        let held = change
            .error
            .expect("quarantined store must reject an unsafe MCP command");
        assert_eq!(held.code, -32000);
        assert_eq!(held.message, HOLD);
        let info = held.data.unwrap();
        assert_eq!(info["code"], HOLD);
        assert_eq!(info["read_only"], true);
        let policy_version: i64 =
            sqlx::query_scalar("SELECT version FROM review_source_access_policies WHERE run_id=?")
                .bind(f.run.to_string())
                .fetch_one(&current)
                .await?;
        assert_eq!(policy_version, 1);
        let failure = f
            .publish(1, "unsafe_new_output", "must stay unpublished")
            .await
            .unwrap_err();
        assert!(format!("{failure:#}").contains(HOLD), "{failure:#}");
        assert_eq!(
            sqlx::query_scalar::<_, i64>(
                "SELECT MAX(generation) FROM workflow_output_generations WHERE run_id=?"
            )
            .bind(f.run.to_string())
            .fetch_one(&current)
            .await?,
            1
        );
    }
    Ok(())
}
