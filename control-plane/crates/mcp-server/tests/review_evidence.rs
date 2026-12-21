use anyhow::Result;
use auth::{Principal, PrincipalClass};
use base64::{engine::general_purpose::STANDARD, Engine};
use db::repos::workflow_outputs::{self, CommitOutputs};
use domain::ids::{IdeaId, RunId, StageExecutionId};
use mcp_server::{
    protocol::{JsonRpcRequest, JsonRpcResponse},
    server::McpServer,
};
use serde_json::{json, Value};
use sqlx::PgPool;
use std::{collections::BTreeMap, sync::Arc};

struct Fixture {
    pool: PgPool,
    server: McpServer,
    run: RunId,
    stage: String,
    root: tempfile::TempDir,
}
impl Fixture {
    async fn new() -> Result<Self> {
        Self::on(crate::pg_fixture::registered("").await?).await
    }
    async fn on(pool: PgPool) -> Result<Self> {
        let root = tempfile::tempdir()?;
        let run = RunId::new();
        let stage = StageExecutionId::new().to_string();
        let idea = IdeaId::new().to_string();
        sqlx::query("INSERT INTO ideas(id,title,body,created_at) VALUES($1,'p113','test','2026-12-09T00:00:00Z')")
            .bind(&idea)
            .execute(&pool)
            .await?;
        sqlx::query("INSERT INTO runs(id,idea_id,workflow_id,workflow_title,workspace_root,artifact_root,started_at,current_state) VALUES($1,$2,'p113','P113',$3,$4,'2026-12-09T00:00:00Z','review')")
            .bind(run.to_string()).bind(idea).bind(root.path().to_str().unwrap()).bind(root.path().to_str().unwrap()).execute(&pool).await?;
        sqlx::query("INSERT INTO stage_executions(id,run_id,stage_id,label,status,started_at) VALUES($1,$2,'review','review','running','2026-12-09T00:00:00Z')").bind(&stage).bind(run.to_string()).execute(&pool).await?;
        let server = Self::server(&pool)?;
        Ok(Self {
            pool,
            server,
            run,
            stage,
            root,
        })
    }
    fn server(pool: &PgPool) -> Result<McpServer> {
        let handler = engine::command_handler::CommandHandler::new(
            pool.clone(),
            engine::event_bus::new_bus(64),
            engine::work_queue::WorkQueue::new(pool.clone()),
        );
        Ok(McpServer::new(
            pool.clone(),
            Arc::new(handler),
            auth::PrincipalTable::test_fixture(),
        )
        .with_boundary_policy(Arc::new(
            auth::boundary::BoundaryPolicy::from_embedded_with_mode(
                auth::boundary::PolicyMode::Enforce,
            )
            .map_err(anyhow::Error::msg)?,
        )))
    }
    async fn publish(&self, generation: i64, name: &str, content: &str) -> Result<i64> {
        self.publish_with_inputs(generation, name, content, &[])
            .await
    }
    async fn publish_with_inputs(
        &self,
        generation: i64,
        name: &str,
        content: &str,
        inputs: &[String],
    ) -> Result<i64> {
        let outputs = BTreeMap::from([(name.to_owned(), content.to_owned())]);
        workflow_outputs::commit(
            &self.pool,
            &CommitOutputs {
                run_id: self.run,
                stage_execution_id: &self.stage,
                agent_execution_id: None,
                expected_generation: generation,
                idempotency_key: &format!("{generation}-{name}"),
                inputs,
                outputs: &outputs,
            },
        )
        .await
    }
    async fn call(&self, principal: &Principal, name: &str, args: Value) -> JsonRpcResponse {
        self.server
            .handle_request(
                JsonRpcRequest {
                    jsonrpc: "2.0".into(),
                    id: Some(json!(1)),
                    method: "tools/call".into(),
                    params: Some(json!({"name":name,"arguments":args})),
                },
                principal,
            )
            .await
    }
    fn args(&self, name: &str, generation: i64, content: &str, selector: Value) -> Value {
        json!({"run_id":self.run,"source":{"type":"workflow_output","name":name,"producing_generation":generation,"source_sha256":db::evidence_spool::sha256_hex(content.as_bytes())},"selector":selector})
    }
}
fn payload(response: JsonRpcResponse) -> Value {
    assert!(response.error.is_none(), "{:?}", response.error);
    serde_json::from_str(
        response.result.unwrap()["content"][0]["text"]
            .as_str()
            .unwrap(),
    )
    .unwrap()
}
fn code(response: JsonRpcResponse) -> String {
    response.error.unwrap().data.unwrap()["code"]
        .as_str()
        .unwrap()
        .into()
}

#[tokio::test]
async fn p113_exact_mcp_original_spans_generation_boundary_and_errors() -> Result<()> {
    let f = Fixture::new().await?;
    let op = Principal::new("operator", PrincipalClass::Operator);
    let original =
        " \r\n{ \"s\" : \"\\u0410\\n\", \"o\" : { \"x\" : [ 1, 2 ] }, \"a/b\" : [true] } \n";
    f.publish(0, "A", original).await?;
    f.publish(1, "B", "unrelated").await?;
    for (selector, expected) in [
        (
            json!({"type":"json_pointer","pointer":""}),
            original.trim().as_bytes(),
        ),
        (
            json!({"type":"json_pointer","pointer":"/s"}),
            b"\"\\u0410\\n\"".as_slice(),
        ),
        (
            json!({"type":"json_pointer","pointer":"/o"}),
            b"{ \"x\" : [ 1, 2 ] }".as_slice(),
        ),
        (
            json!({"type":"json_pointer","pointer":"/a~1b/0"}),
            b"true".as_slice(),
        ),
        (
            json!({"type":"bytes","start":0,"end":3}),
            &original.as_bytes()[..3],
        ),
    ] {
        let mut args = f.args("A", 1, original, selector);
        args["snapshot_generation"] = json!(2);
        let result = payload(f.call(&op, "review_evidence_read_v1", args).await);
        assert_eq!(result["source"]["producing_generation"], 1);
        assert_eq!(
            STANDARD.decode(result["fragment_base64"].as_str().unwrap())?,
            expected
        );
        assert_eq!(
            result["fragment_sha256"],
            db::evidence_spool::sha256_hex(expected)
        );
    }
    let mut wrong = f.args("A", 2, original, json!({"type":"bytes","start":0,"end":1}));
    assert_eq!(
        code(f.call(&op, "review_evidence.read.v1", wrong.clone()).await),
        "not_found"
    );
    wrong["source"]["producing_generation"] = json!(1);
    wrong["source"]["source_sha256"] = json!("0".repeat(64));
    assert_eq!(
        code(f.call(&op, "review_evidence.read.v1", wrong).await),
        "integrity_mismatch"
    );
    for body in [
        "{\"a\":1,\"a\":2}",
        "{\"a\":1,\"\\u0061\":2}",
        "{\"a\":1,\"nested\":{\"x\":1,\"x\":2}}",
    ] {
        let generation = workflow_outputs::current_generation(&f.pool, f.run).await?;
        f.publish(generation, "ambiguous", body).await?;
        assert_eq!(
            code(
                f.call(
                    &op,
                    "review_evidence.read.v1",
                    f.args(
                        "ambiguous",
                        generation + 1,
                        body,
                        json!({"type":"json_pointer","pointer":"/a"})
                    )
                )
                .await
            ),
            "invalid_selector"
        );
    }
    assert_eq!(
        code(
            f.call(
                &op,
                "review_evidence.read.v1",
                f.args("A", 1, original, json!({"type":"bytes","start":3,"end":2}))
            )
            .await
        ),
        "invalid_selector"
    );
    assert_eq!(
        code(
            f.call(
                &op,
                "review_evidence.read.v1",
                f.args("A", 1, original, json!({"type":"unsupported"}))
            )
            .await
        ),
        "invalid_selector"
    );
    let large = "x".repeat(65537);
    let g = workflow_outputs::current_generation(&f.pool, f.run).await?;
    f.publish(g, "large", &large).await?;
    assert_eq!(
        code(
            f.call(
                &op,
                "review_evidence.read.v1",
                f.args(
                    "large",
                    g + 1,
                    &large,
                    json!({"type":"bytes","start":0,"end":65537})
                )
            )
            .await
        ),
        "fragment_too_large"
    );
    assert_eq!(
        STANDARD
            .decode(
                payload(
                    f.call(
                        &op,
                        "review_evidence.read.v1",
                        f.args(
                            "large",
                            g + 1,
                            &large,
                            json!({"type":"bytes","start":0,"end":65536})
                        )
                    )
                    .await
                )["fragment_base64"]
                    .as_str()
                    .unwrap()
            )?
            .len(),
        65536
    );
    Ok(())
}

#[tokio::test]
async fn p113_mcp_operator_policy_configuration_same_run_recipient_denial_and_retry() -> Result<()>
{
    let f = Fixture::new().await?;
    let op = Principal::new("operator", PrincipalClass::Operator);
    let mut a = Principal::new("reader-a", PrincipalClass::Agent);
    a.run_scope = Some(vec![f.run.to_string()]);
    let mut b = Principal::new("reader-b", PrincipalClass::Agent);
    b.run_scope = Some(vec![f.run.to_string()]);
    f.publish(0, "private", "secret").await?;
    let args = f.args(
        "private",
        1,
        "secret",
        json!({"type":"bytes","start":0,"end":6}),
    );
    let configure = json!({"run_id":f.run,"expected_version":0,"rules":[{"recipient":{"kind":"principal","run_id":f.run,"principal_id":"reader-b"},"source_name":"private","allowed":false}]});
    assert!(f
        .call(&a, "review_source_access.configure.v1", configure.clone())
        .await
        .error
        .is_some());
    assert_eq!(
        payload(
            f.call(&op, "review_source_access.configure.v1", configure.clone())
                .await
        )["policy_version"],
        1
    );
    assert_eq!(
        payload(
            f.call(&op, "review_source_access.configure.v1", configure)
                .await
        )["policy_version"],
        1
    );
    assert_eq!(
        STANDARD.decode(
            payload(f.call(&a, "review_evidence.read.v1", args.clone()).await)["fragment_base64"]
                .as_str()
                .unwrap()
        )?,
        b"secret"
    );
    let denied = f.call(&b, "review_evidence.read.v1", args.clone()).await;
    let absent = f
        .call(
            &b,
            "review_evidence.read.v1",
            f.args(
                "missing",
                1,
                "secret",
                json!({"type":"bytes","start":0,"end":6}),
            ),
        )
        .await;
    assert_eq!(
        serde_json::to_value(denied.error)?,
        serde_json::to_value(absent.error)?
    );
    for _ in 0..2 {
        assert_eq!(
            code(f.call(&b, "review_evidence.read.v1", args.clone()).await),
            "not_found"
        );
    }
    // An authenticated caller cannot choose another principal or agent recipient.
    let mut spoofed = args;
    spoofed["recipient"] = json!({"principal_id":"reader-a"});
    assert_eq!(
        code(f.call(&b, "review_evidence.read.v1", spoofed).await),
        "invalid_request"
    );
    Ok(())
}

#[tokio::test]
async fn p113_file_and_api_clients_receive_identical_original_tokens() -> Result<()> {
    let f = Fixture::new().await?;
    let op = Principal::new("operator", PrincipalClass::Operator);
    let content = format!(
        r#"{{ "padding":"{}", "message": "\u03b1\n", "object": {{ "a": 1 }} }}"#,
        "x".repeat(2 * 1024 * 1024)
    );
    let hash = db::evidence_spool::sha256_hex(content.as_bytes());
    f.publish(0, "proof", &content).await?;
    let raw = f.root.path().join("attempt-1.json");
    std::fs::write(&raw, &content)?;
    let artifact = domain::ids::ArtifactId::new().to_string();
    let generation = uuid::Uuid::new_v4().to_string();
    sqlx::query("INSERT INTO artifacts(id,run_id,stage_id,agent_id,name,contract_id,format,file_path,checksum_sha256,size_bytes,provider,created_at) VALUES($1,$2,'review','reviewer','proof','proof_v1','json',$3,$4,$5,'fixture','2026-12-09T00:00:00Z')")
        .bind(&artifact).bind(f.run.to_string()).bind(raw.to_str().unwrap()).bind(&hash).bind(content.len() as i64).execute(&f.pool).await?;
    sqlx::query("INSERT INTO artifact_contract_generations(generation_id,run_id,artifact_id,contract_id,canonical_path,raw_path,raw_status,canonical_status,source_stage_execution_id,source_generation_verified,valid,created_at) VALUES($1,$2,$3,'proof_v1',$4,$5,'valid','valid',$6,1,1,'2026-12-09T00:00:00Z')")
        .bind(&generation).bind(f.run.to_string()).bind(&artifact).bind(f.root.path().join("canonical.json").to_str().unwrap()).bind(raw.to_str().unwrap()).bind(&f.stage).execute(&f.pool).await?;
    assert!(
        db::repos::artifact_contracts::read_verified_generation_bytes(&f.pool, f.run, &generation)
            .await
            .is_err(),
        "generic diagnostic cap must still apply"
    );
    let file_args = |selector: Value| json!({"run_id":f.run,"source":{"type":"file_generation","name":"proof","generation_id":generation,"source_sha256":hash},"selector":selector});
    let start = content.find(r#""message":"#).unwrap();
    let range = json!({"type":"bytes","start":start,"end":start+10});
    for (selector, expected) in [
        (
            json!({"type":"json_pointer","pointer":"/message"}),
            r#""\u03b1\n""#.as_bytes(),
        ),
        (
            json!({"type":"json_pointer","pointer":"/object"}),
            br#"{ "a": 1 }"#.as_slice(),
        ),
        (range.clone(), &content.as_bytes()[start..start + 10]),
    ] {
        let api = payload(
            f.call(
                &op,
                "review_evidence.read.v1",
                f.args("proof", 1, &content, selector.clone()),
            )
            .await,
        );
        let file = payload(
            f.call(&op, "review_evidence.read.v1", file_args(selector))
                .await,
        );
        assert_eq!(api["fragment_sha256"], file["fragment_sha256"]);
        assert_eq!(api["fragment_base64"], file["fragment_base64"]);
        assert_eq!(
            file["fragment_sha256"],
            db::evidence_spool::sha256_hex(expected)
        );
        assert_eq!(
            STANDARD.decode(file["fragment_base64"].as_str().unwrap())?,
            expected
        );
    }
    for selector in [
        json!({"type":"json_pointer","pointer":"/padding"}),
        json!({"type":"bytes","start":2,"end":65539}),
    ] {
        assert_eq!(
            code(
                f.call(&op, "review_evidence.read.v1", file_args(selector))
                    .await
            ),
            "fragment_too_large"
        );
    }
    // A verified, pre-size-metadata generation also supports small fragments.
    sqlx::query("UPDATE artifacts SET size_bytes=NULL WHERE id=$1")
        .bind(&artifact)
        .execute(&f.pool)
        .await?;
    assert_eq!(
        payload(
            f.call(&op, "review_evidence.read.v1", file_args(range.clone()))
                .await
        )["fragment_base64"],
        STANDARD.encode(&content.as_bytes()[start..start + 10])
    );
    let denied = Principal::new("other-reader", PrincipalClass::Operator);
    payload(f.call(&op,"review_source_access.configure.v1",json!({"run_id":f.run,"expected_version":0,"rules":[{"recipient":{"kind":"principal","run_id":f.run,"principal_id":denied.id},"source_name":"proof","allowed":false}]})).await);
    assert_eq!(
        code(
            f.call(&denied, "review_evidence.read.v1", file_args(range.clone()))
                .await
        ),
        "not_found"
    );
    // Change bytes outside the selected range without changing the file size.
    let mut changed = content.into_bytes();
    changed[100] = b'y';
    std::fs::write(&raw, &changed)?;
    assert_eq!(
        code(
            f.call(&op, "review_evidence.read.v1", file_args(range.clone()))
                .await
        ),
        "integrity_mismatch"
    );
    std::fs::remove_file(&raw)?;
    assert_eq!(
        code(
            f.call(&op, "review_evidence.read.v1", file_args(range))
                .await
        ),
        "not_found"
    );
    Ok(())
}

#[tokio::test]
async fn p113_accepted_readback_mcp_graphql_report_parity_and_source_redaction() -> Result<()> {
    use domain::review_context::*;
    let f = Fixture::new().await?;
    let op = Principal::new("operator", PrincipalClass::Operator);
    f.publish(0, "proposal_current", "proposal").await?;
    f.publish(
        1,
        "private_review",
        "{\"finding\":\"restricted criterion\"}",
    )
    .await?;
    let source = |name: &str, generation: i64, body: &str| SourceReference {
        run_id: f.run,
        name: name.into(),
        producing_generation: generation,
        source_sha256: db::evidence_spool::sha256_hex(body.as_bytes()),
    };
    let evidence = source(
        "private_review",
        2,
        "{\"finding\":\"restricted criterion\"}",
    );
    let plan = ReviewerScopePlan {
        run_id: f.run,
        source_review_pass_id: "pass-1".into(),
        review_pass_id: "pass-2".into(),
        reviewed_proposal: source("proposal_current", 1, "proposal"),
        items: vec![ReviewItemRevision {
            run_id: f.run,
            source_review_pass_id: "pass-1".into(),
            item_id: "item-1".into(),
            item_revision: 1,
            previous_item_revision: None,
            obligation: None,
            criteria: vec![ReviewCriterion {
                criterion_id: "criterion-1".into(),
                required: true,
                sources: vec![EvidenceReference {
                    source: evidence.clone(),
                    selector: EvidenceSelector::JsonPointer {
                        pointer: "/finding".into(),
                    },
                }],
                source_issue_ids: vec![SourceIssueReference {
                    source: evidence,
                    issue_id: "issue-1".into(),
                }],
            }],
        }],
        assignments: vec![],
    };
    let mut tx = f.pool.begin().await?;
    db::repos::review_context::accept_scope_plan_tx(&mut tx, &plan).await?;
    db::repos::review_context::record_author_answers_tx(
        &mut tx,
        f.run,
        "pass-1",
        &["item-1".into()],
    )
    .await?;
    tx.commit().await?;
    let mcp = payload(
        f.call(&op, "review_context.get.v1", json!({"run_id":f.run}))
            .await,
    );
    assert_eq!(mcp["passes"][0]["answered_item_count"], 1);
    assert_eq!(mcp["passes"][0]["verified_item_count"], 0);
    assert_eq!(mcp["passes"][0]["items"][0]["status"], "unverified");
    let reports = payload(f.call(&op, "reports.get", json!({"run_id":f.run})).await);
    let report = reports["reports"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["name"] == "mcp_execution_truth")
        .unwrap();
    assert_eq!(report["review_context"], mcp);
    let report_resource = f
        .server
        .handle_request(
            JsonRpcRequest {
                jsonrpc: "2.0".into(),
                id: Some(json!(1)),
                method: "resources/read".into(),
                params: Some(json!({"uri":format!("report://{}",f.run)})),
            },
            &op,
        )
        .await;
    assert!(
        report_resource.error.is_none(),
        "{:?}",
        report_resource.error
    );
    let resource_value: Value = serde_json::from_str(
        report_resource.result.unwrap()["contents"][0]["text"]
            .as_str()
            .unwrap(),
    )?;
    assert_eq!(resource_value["review_context"], mcp);
    let schema = async_graphql::Schema::build(
        graphql_server::schema::QueryRoot,
        async_graphql::EmptyMutation,
        async_graphql::EmptySubscription,
    )
    .data(f.pool.clone())
    .finish();
    let response = schema
        .execute(
            async_graphql::Request::new(format!("{{ reviewContext(runId: \"{}\") }}", f.run))
                .data(op.clone()),
        )
        .await;
    assert!(response.errors.is_empty(), "{:?}", response.errors);
    assert_eq!(response.data.into_json()?["reviewContext"], mcp);
    // Same run permission, different source permission: even identifiers and
    // hashes in accepted plans/decisions must be withheld across every surface.
    let denied = Principal::new("denied-operator", PrincipalClass::Operator);
    payload(f.call(&op,"review_source_access.configure.v1",json!({"run_id":f.run,"expected_version":0,"rules":[{"recipient":{"kind":"principal","run_id":f.run,"principal_id":denied.id},"source_name":"private_review","allowed":false}]})).await);
    assert_eq!(
        code(
            f.call(&denied, "review_context.get.v1", json!({"run_id":f.run}))
                .await
        ),
        "not_found"
    );
    assert_eq!(
        code(
            f.call(&denied, "reports.get", json!({"run_id":f.run}))
                .await
        ),
        "not_found"
    );
    let response = schema
        .execute(
            async_graphql::Request::new(format!("{{ reviewContext(runId: \"{}\") }}", f.run))
                .data(denied),
        )
        .await;
    assert_eq!(response.errors[0].message, "not_found");
    assert!(!serde_json::to_string(&response)?.contains("private_review"));
    // A large accepted scope exercises the same representation as accumulated decisions.
    let mut large = plan.clone();
    large.review_pass_id = "large-pass".into();
    large.items[0].previous_item_revision = Some(1);
    large.items[0].item_revision = 2;
    large.items[0].criteria[0].source_issue_ids[0].issue_id = "✓".repeat(220_000);
    let workload: BTreeMap<_, _> = (0..128)
        .map(|i| (format!("source-{i}"), "criterion".to_string()))
        .collect();
    let producer = domain::ids::AgentExecutionId::new().to_string();
    sqlx::query("UPDATE runs SET status='running' WHERE id=$1")
        .bind(f.run.to_string())
        .execute(&f.pool)
        .await?;
    sqlx::query("INSERT INTO agent_executions(id,stage_execution_id,owner_id,agent_id,provider,status,started_at) VALUES($1,$2,$3,'reviewer','fixture','running','2026-12-09T00:00:00Z')")
        .bind(&producer).bind(&f.stage).bind(&f.stage).execute(&f.pool).await?;
    let task = json!({"task_name":"reviewer","agent_id":"reviewer","stage_execution_id":f.stage,
        "task_inputs":[],"task_outputs":workload.keys().collect::<Vec<_>>(),
        "workflow_output_generation":2,"workflow_output_execution":producer,"workflow_data_plane":"forge_api_v1",
        "p058_claimed":{"agent_execution_id":producer}});
    sqlx::query("INSERT INTO work_items(id,kind,payload_json,status,run_id,stage_id,created_at,scheduled_at) VALUES($1,'invoke_agent',$2,'running',$3,'review','now','now')")
        .bind(&producer).bind(task.to_string()).bind(f.run.to_string()).execute(&f.pool).await?;
    sqlx::query("INSERT INTO artifact_source_generation_claims(run_id,owner_id,stage_execution_id,agent_execution_id,source_work_item_id,created_at,updated_at) VALUES($1,$2,$2,$3,$3,'now','now')")
        .bind(f.run.to_string()).bind(&f.stage).bind(&producer).execute(&f.pool).await?;
    let source_generation = workflow_outputs::commit(
        &f.pool,
        &CommitOutputs {
            run_id: f.run,
            stage_execution_id: &f.stage,
            agent_execution_id: Some(&producer),
            expected_generation: 2,
            idempotency_key: "page-workload",
            inputs: &[],
            outputs: &workload,
        },
    )
    .await?;
    let released_source = source("proposal_current", 1, "proposal");
    let agent = db::repos::review_source_access::Recipient::Agent {
        run_id: f.run,
        stage_execution_id: f.stage.clone(),
        role_id: "reviewer".into(),
        agent_execution_id: producer.clone(),
    };
    db::repos::review_source_access::admit_release(&f.pool, &agent, &[released_source], None)
        .await?;
    for name in workload.keys() {
        large.items[0].criteria[0].sources.push(EvidenceReference {
            source: source(name, source_generation, "criterion"),
            selector: EvidenceSelector::Bytes { start: 0, end: 1 },
        });
    }
    let mut tx = f.pool.begin().await?;
    db::repos::review_context::accept_scope_plan_tx(&mut tx, &large).await?;
    tx.commit().await?;
    let expected = db::repos::review_context::readback_json(&f.pool, f.run).await?;
    let manifest = payload(
        f.call(&op, "review_context.get.v1", json!({"run_id":f.run}))
            .await,
    );
    assert_eq!(manifest["representation"], "paged_json_v1");
    assert!(serde_json::to_vec(&manifest)?.len() < 1024);
    let digest = manifest["snapshot_sha256"].as_str().unwrap();
    let mut bytes = Vec::new();
    for index in 0..manifest["page_count"].as_u64().unwrap() {
        let args = json!({"run_id":f.run,"snapshot_sha256":digest,"page":index});
        let page = payload(f.call(&op, "review_context.get.v1", args.clone()).await);
        assert!(page["data_base64"].as_str().unwrap().len() < 100_000);
        bytes.extend(STANDARD.decode(page["data_base64"].as_str().unwrap())?);
        if index == 0 {
            let denied = Principal::new("denied-operator", PrincipalClass::Operator);
            assert_eq!(
                code(f.call(&denied, "review_context.get.v1", args).await),
                "not_found"
            );
            let query = format!(
                r#"{{ reviewContext(runId:"{}",snapshotSha256:"{digest}",page:0) }}"#,
                f.run
            );
            let gql = schema
                .execute(async_graphql::Request::new(query).data(op.clone()))
                .await;
            assert!(gql.errors.is_empty(), "{:?}", gql.errors);
            assert_eq!(gql.data.into_json()?["reviewContext"], page);
            let reports = payload(f.call(&op, "reports.get", json!({"run_id":f.run})).await);
            assert_eq!(
                reports["reports"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|r| r["name"] == "mcp_execution_truth")
                    .unwrap()["review_context"],
                manifest
            );
            let rules = json!([{"recipient":{"kind":"principal","run_id":f.run,"principal_id":op.id},"source_name":"private_review","allowed":false}]);
            payload(
                f.call(
                    &op,
                    "review_source_access.configure.v1",
                    json!({"run_id":f.run,"expected_version":1,"rules":rules}),
                )
                .await,
            );
            assert_eq!(
                code(
                    f.call(
                        &op,
                        "review_context.get.v1",
                        json!({"run_id":f.run,"snapshot_sha256":digest,"page":0})
                    )
                    .await
                ),
                "not_found"
            );
            payload(
                f.call(
                    &op,
                    "review_source_access.configure.v1",
                    json!({"run_id":f.run,"expected_version":2,"rules":[]}),
                )
                .await,
            );
            let mut tx = f.pool.begin().await?;
            db::repos::review_context::record_author_answers_tx(
                &mut tx,
                f.run,
                "pass-1",
                &["later".into()],
            )
            .await?;
            tx.commit().await?;
        }
    }
    assert_eq!(db::evidence_spool::sha256_hex(&bytes), digest);
    assert_eq!(serde_json::from_slice::<Value>(&bytes)?, expected);
    let pages = manifest["page_count"].as_i64().unwrap();
    for malformed in ["{", "[]", r#"{"kind":"agent"}"#] {
        sqlx::query("INSERT INTO review_source_release_admissions(admission_id,run_id,recipient_json,sources_json,policy_version,admitted_at) VALUES('malformed-test',$1,$2,'[]',0,'2026-12-09T00:00:00Z')")
            .bind(f.run.to_string()).bind(malformed).execute(&f.pool).await?;
        assert_eq!(
            code(
                f.call(
                    &op,
                    "review_context.get.v1",
                    json!({"run_id":f.run,"snapshot_sha256":digest,"page":0})
                )
                .await
            ),
            "not_found"
        );
        sqlx::query(
            "DELETE FROM review_source_release_admissions WHERE admission_id='malformed-test'",
        )
        .execute(&f.pool)
        .await?;
    }
    let started = std::time::Instant::now();
    for index in 0..pages {
        let response = f
            .call(
                &op,
                "review_context.get.v1",
                json!({"run_id":f.run,"snapshot_sha256":digest,"page":index}),
            )
            .await;
        assert!(response.error.is_none());
    }
    let elapsed = started.elapsed();
    let (n,written):(i64,i64)=sqlx::query_as("SELECT COUNT(*),SUM(length(principal_id)+length(snapshot_sha256)+length(run_id)+length(admission_id)+length(admitted_at)+16) FROM review_context_page_admissions WHERE run_id=$1 AND snapshot_sha256=$2")
        .bind(f.run.to_string()).bind(digest).fetch_one(&f.pool).await?;
    assert_eq!(n, 2 * pages + 1); // initial traversal, an extra GraphQL read and fresh traversal
    assert!(written < 256 * n);
    for explain in [
        concat!(
            "EXPLAIN (ANALYZE,COSTS OFF) ",
            include_str!(
                "../../db/src/repos/review_source_access/producing_execution_frontier.sql"
            )
        ),
        concat!(
            "EXPLAIN (ANALYZE,COSTS OFF) ",
            include_str!(
                "../../db/src/repos/review_source_access/producing_execution_admissions.sql"
            )
        ),
    ] {
        use sqlx::Row;
        let mut query = sqlx::query(explain)
            .bind(f.run.to_string())
            .bind("execution")
            .bind(&f.stage);
        if explain.contains("$4") {
            query = query.bind(1025);
        }
        let details = query
            .fetch_all(&f.pool)
            .await?
            .iter()
            .map(|row| row.get::<String, _>(0))
            .collect::<Vec<_>>()
            .join("; ");
        assert!(
            details.contains("control_source_recipient"),
            "{details}"
        );
        if explain.contains("IS DISTINCT FROM") {
            assert!(
                details.contains("control_invalid_recipient"),
                "{details}"
            );
        }
        eprintln!("page workload query plan {details}");
    }
    eprintln!("page workload: 130 roots x {pages} pages; {} ms; {n} compact admission rows, {written} logical payload bytes",elapsed.as_millis());
    // A v121 capture has existing page metadata and original source roots; v122
    // verifies its ordered bytes and extracts those roots before creating seals.
    sqlx::query(
        "DELETE FROM review_context_snapshot_commitments WHERE run_id=$1 AND snapshot_sha256=$2",
    )
    .bind(f.run.to_string())
    .bind(digest)
    .execute(&f.pool)
    .await?;
    sqlx::query("INSERT INTO review_context_unsealed_snapshots VALUES($1,$2)")
        .bind(f.run.to_string())
        .bind(digest)
        .execute(&f.pool)
        .await?;
    let legacy = payload(
        f.call(
            &op,
            "review_context.get.v1",
            json!({"run_id":f.run,"snapshot_sha256":digest,"page":0}),
        )
        .await,
    );
    assert_eq!(
        STANDARD.decode(legacy["data_base64"].as_str().unwrap())?,
        bytes[..65536]
    );
    let sealed:i64=sqlx::query_scalar("SELECT COUNT(*) FROM review_context_snapshot_commitments WHERE run_id=$1 AND snapshot_sha256=$2")
        .bind(f.run.to_string()).bind(digest).fetch_one(&f.pool).await?;
    assert_eq!(sealed, pages + 1);
    // Capture the new state, then substitute an older valid page into its index.
    let newer = payload(
        f.call(&op, "review_context.get.v1", json!({"run_id":f.run}))
            .await,
    );
    let next = newer["snapshot_sha256"].as_str().unwrap();
    assert_ne!(next, digest);
    let args = json!({"run_id":f.run,"snapshot_sha256":next,"page":0});
    let next_hash =
        payload(f.call(&op, "review_context.get.v1", args.clone()).await)["page_sha256"].clone();
    let old_page: i64 = sqlx::query_scalar("SELECT page FROM review_context_snapshot_pages WHERE run_id=$1 AND snapshot_sha256=$2 AND page_sha256<>$3 AND page>0 ORDER BY page LIMIT 1")
        .bind(f.run.to_string()).bind(digest).bind(next_hash.as_str()).fetch_one(&f.pool).await?;
    let old_hash: String = sqlx::query_scalar("SELECT page_sha256 FROM review_context_snapshot_pages WHERE run_id=$1 AND snapshot_sha256=$2 AND page=$3")
        .bind(f.run.to_string()).bind(digest).bind(old_page).fetch_one(&f.pool).await?;
    sqlx::query("UPDATE review_context_snapshot_pages SET page_sha256=$1 WHERE run_id=$2 AND snapshot_sha256=$3 AND page=0")
        .bind(&old_hash).bind(f.run.to_string()).bind(next).execute(&f.pool).await?;
    let result = f.call(&op, "review_context.get.v1", args).await;
    assert!(result.error.is_some(), "misbound page must not be released");
    assert_eq!(code(result), "integrity_mismatch");
    assert_eq!(
        code(
            f.call(&op, "review_context.get.v1", json!({"run_id":f.run}))
                .await
        ),
        "integrity_mismatch"
    );
    sqlx::query("UPDATE review_context_snapshot_pages SET page_sha256=$1 WHERE run_id=$2 AND snapshot_sha256=$3 AND page=0")
        .bind(next_hash.as_str()).bind(f.run.to_string()).bind(next).execute(&f.pool).await?;
    sqlx::query(
        "UPDATE review_context_snapshots SET size_bytes=size_bytes+1 WHERE run_id=$1 AND sha256=$2",
    )
    .bind(f.run.to_string())
    .bind(next)
    .execute(&f.pool)
    .await?;
    assert_eq!(
        code(
            f.call(&op, "review_context.get.v1", json!({"run_id":f.run}))
                .await
        ),
        "integrity_mismatch"
    );
    let absent_page = manifest["page_count"].as_u64().unwrap();
    assert_eq!(
        code(
            f.call(
                &op,
                "review_context.get.v1",
                json!({"run_id":f.run,"snapshot_sha256":digest,"page":absent_page})
            )
            .await
        ),
        "not_found"
    );
    sqlx::query(
        "DELETE FROM review_context_snapshot_pages WHERE run_id=$1 AND snapshot_sha256=$2 AND page=0",
    )
    .bind(f.run.to_string())
    .bind(digest)
    .execute(&f.pool)
    .await?;
    assert_eq!(
        code(
            f.call(
                &op,
                "review_context.get.v1",
                json!({"run_id":f.run,"snapshot_sha256":digest,"page":0})
            )
            .await
        ),
        "integrity_mismatch"
    );

    Ok(())
}

#[tokio::test]
async fn p113_derived_review_wrappers_cannot_launder_denied_original_sources() -> Result<()> {
    let f = Fixture::new().await?;
    let op = Principal::new("operator", PrincipalClass::Operator);
    let denied = Principal::new("denied", PrincipalClass::Operator);
    f.publish(0, "selected_reviewer", "restricted original")
        .await?;
    let corpus = "{\"reviewers\":[{\"content\":\"restricted original\"}]}";
    let summary = "{\"summary\":\"restricted original\"}";
    f.publish_with_inputs(
        1,
        "review_corpus_bundle_v2",
        corpus,
        &["selected_reviewer".into()],
    )
    .await?;
    f.publish_with_inputs(
        2,
        "proposal_review_summary",
        summary,
        &["review_corpus_bundle_v2".into()],
    )
    .await?;
    f.publish_with_inputs(
        3,
        "score_lift_backlog",
        summary,
        &["proposal_review_summary".into()],
    )
    .await?;
    let raw = f.root.path().join("owned-summary-attempt.json");
    std::fs::write(&raw, summary)?;
    let artifact = domain::ids::ArtifactId::new().to_string();
    let generation = uuid::Uuid::new_v4().to_string();
    sqlx::query("INSERT INTO artifacts(id,run_id,stage_id,agent_id,name,contract_id,format,file_path,checksum_sha256,provider,created_at) VALUES($1,$2,'review','system','proposal_review_summary','proposal_review_summary_v1','json',$3,$4,'fixture','2026-12-09T00:00:00Z')")
        .bind(&artifact).bind(f.run.to_string()).bind(raw.to_str().unwrap()).bind(db::evidence_spool::sha256_hex(summary.as_bytes())).execute(&f.pool).await?;
    sqlx::query("INSERT INTO artifact_contract_generations(generation_id,run_id,artifact_id,contract_id,canonical_path,raw_path,raw_status,canonical_status,source_stage_execution_id,source_generation_verified,valid,created_at) VALUES($1,$2,$3,'proposal_review_summary_v1',$4,$5,'valid','valid',$6,1,1,'2026-12-09T00:00:00Z')")
        .bind(&generation).bind(f.run.to_string()).bind(&artifact).bind(f.root.path().join("canonical-summary.json").to_str().unwrap()).bind(raw.to_str().unwrap()).bind(&f.stage).execute(&f.pool).await?;
    // Both file and API wrappers are readable before source permission changes.
    let file_args = json!({"run_id":f.run,"source":{"type":"file_generation","name":"proposal_review_summary","generation_id":generation,"source_sha256":db::evidence_spool::sha256_hex(summary.as_bytes())},"selector":{"type":"json_pointer","pointer":"/summary"}});
    payload(
        f.call(&op, "review_evidence.read.v1", file_args.clone())
            .await,
    );
    let schema = async_graphql::Schema::build(
        graphql_server::schema::QueryRoot,
        async_graphql::EmptyMutation,
        async_graphql::EmptySubscription,
    )
    .data(f.pool.clone())
    .finish();
    let query = format!(
        "{{ artifact(id: \"{}\") {{ name checksumSha256 payloadText }} }}",
        artifact
    );
    let before = schema
        .execute(async_graphql::Request::new(query.clone()).data(denied.clone()))
        .await;
    assert!(before.errors.is_empty(), "{:?}", before.errors);
    assert_eq!(before.data.into_json()?["artifact"]["payloadText"], summary);
    payload(f.call(&op,"review_source_access.configure.v1",json!({"run_id":f.run,"expected_version":0,"rules":[{"recipient":{"kind":"principal","run_id":f.run,"principal_id":denied.id},"source_name":"selected_reviewer","allowed":false}]})).await);
    for (name, version, body) in [
        ("review_corpus_bundle_v2", 2, corpus),
        ("proposal_review_summary", 3, summary),
        ("score_lift_backlog", 4, summary),
    ] {
        assert_eq!(
            code(
                f.call(
                    &denied,
                    "review_evidence.read.v1",
                    f.args(
                        name,
                        version,
                        body,
                        json!({"type":"bytes","start":0,"end":1})
                    )
                )
                .await
            ),
            "not_found"
        );
        let response=f.server.handle_request(JsonRpcRequest{jsonrpc:"2.0".into(),id:Some(json!(1)),method:"resources/read".into(),params:Some(json!({"uri":format!("chainworks://runs/{}/workflow-outputs/{version}/{name}",f.run)}))},&denied).await;
        assert_eq!(code(response), "WORKFLOW_OUTPUT_NOT_FOUND");
    }
    assert_eq!(
        code(f.call(&denied, "review_evidence.read.v1", file_args).await),
        "not_found"
    );
    let after = schema
        .execute(async_graphql::Request::new(query).data(denied))
        .await;
    assert!(after.errors.is_empty(), "{:?}", after.errors);
    assert_eq!(after.data.into_json()?["artifact"], Value::Null);
    Ok(())
}

#[tokio::test]
async fn p113_global_operator_admission_control_requires_canonical_proof() -> Result<()> {
    use db::repos::review_context_admission::{
        self as enrollment, AdmissionReleaseProof, CONTRACT_VERSION, CUTOVER_POLICY_REVISION,
    };
    use domain::review_context::SourceReference;
    let f = Fixture::new().await?;
    let op = Principal::new("operator", PrincipalClass::Operator);
    assert_eq!(
        payload(
            f.call(&op, "review_context.admission.get.v1", json!({}))
                .await
        )["enabled"],
        false
    );
    let mut scoped = op.clone();
    scoped.run_scope = Some(vec![f.run.to_string()]);
    let mut delegated = op.clone();
    delegated.caller_class_override = Some(auth::CallerClass::Automation);
    let mut no_capability = op.clone();
    no_capability
        .tool_capabilities
        .remove(&domain::CapabilityToolId::ReviewContextAdmissionConfigure);
    for denied in [
        Principal::new("agent", PrincipalClass::Agent),
        scoped,
        delegated,
        no_capability,
    ] {
        assert!(f
            .call(&denied, "review_context.admission.get.v1", json!({}))
            .await
            .error
            .is_some());
        assert!(f
            .call(
                &denied,
                "review_context.admission.disable.v1",
                json!({"reason":"test"})
            )
            .await
            .error
            .is_some());
        assert!(f
            .call(
                &denied,
                "review_context.admission.attest.v1",
                json!({"expected_revision":0})
            )
            .await
            .error
            .is_some());
    }
    // The production attester accepts no client command, path or success flag;
    // malformed input is rejected before any real gate process is launched.
    assert_eq!(
        code(
            f.call(
                &op,
                "review_context.admission.attest.v1",
                json!({"expected_revision":0,"gate_passed":true,"command":"true"})
            )
            .await
        ),
        "invalid_request"
    );
    f.publish(0, "proposal_current", "proposal").await?;
    let proposal = SourceReference {
        run_id: f.run,
        name: "proposal_current".into(),
        producing_generation: 1,
        source_sha256: db::evidence_spool::sha256_hex(b"proposal"),
    };
    let projection = json!({"review_obligation_schema_version":1,"obligations":[{"run_id":f.run,"source_review_pass_id":"pass-1","item_id":"item-1","item_revision":1,"required":true,"owner_class":"proposal_writer","status":"open","status_basis":"selected finding"}],"sources":[proposal],"avg_score":8.7,"min_score":8.0,"blocker_count":1,"transition":"refine_proposal"});
    let mut tx = f.pool.begin().await?;
    let shadow = enrollment::record_shadow_result_tx(
        &mut tx,
        f.run,
        "pass-1",
        &projection,
        &projection,
        true,
    )
    .await?;
    tx.commit().await?;
    assert_eq!(shadow.status, "pass");
    let proof = AdmissionReleaseProof {
        schema_version: "p113_review_context_admission_v1".into(),
        build_identity: db::repos::review_context_admission::executing_build_identity()?.into(),
        contract_version: CONTRACT_VERSION,
        cutover_policy_revision: CUTOVER_POLICY_REVISION.into(),
        gate: "review-context".into(),
        gate_passed: true,
        shadow_id: shadow.shadow_id,
        shadow_sha256: shadow.shadow_sha256,
        admission_revision: shadow.admission_revision,
        status: "pass".into(),
        decision: "release".into(),
    };
    let proof_body = serde_json::to_string(&proof)?;
    f.publish(1, "review_context_release_proof", &proof_body)
        .await?;
    let reference = SourceReference {
        run_id: f.run,
        name: "review_context_release_proof".into(),
        producing_generation: 2,
        source_sha256: db::evidence_spool::sha256_hex(proof_body.as_bytes()),
    };
    assert_eq!(
        code(
            f.call(
                &op,
                "review_context.admission.enable.v1",
                json!({"expected_revision":0,"proof":reference})
            )
            .await
        ),
        "review_context_admission_revision_conflict"
    );
    let enabled = payload(
        f.call(
            &op,
            "review_context.admission.enable.v1",
            json!({"expected_revision":shadow.admission_revision,"proof":reference}),
        )
        .await,
    );
    assert_eq!(enabled["enabled"], true);
    assert_eq!(
        payload(
            f.call(
                &op,
                "review_context.admission.enable.v1",
                json!({"expected_revision":shadow.admission_revision,"proof":reference})
            )
            .await
        ),
        enabled
    );
    assert_eq!(
        payload(
            f.call(&op, "review_context.admission.get.v1", json!({}))
                .await
        ),
        enabled
    );
    assert_eq!(
        code(
            f.call(
                &op,
                "review_context.admission.disable.v1",
                json!({"reason":"x".repeat(1025)})
            )
            .await
        ),
        "invalid_request"
    );
    let disabled = payload(
        f.call(
            &op,
            "review_context.admission.disable.v1",
            json!({"reason":"operator rollback"}),
        )
        .await,
    );
    assert_eq!(disabled["enabled"], false);
    assert_eq!(disabled["reason"], "operator rollback");
    assert_eq!(
        payload(
            f.call(
                &op,
                "review_context.admission.disable.v1",
                json!({"reason":"operator rollback"})
            )
            .await
        ),
        disabled
    );
    // Admission changes never rewrite existing run data.
    assert_eq!(
        workflow_outputs::current_generation(&f.pool, f.run).await?,
        2
    );
    assert_eq!(
        workflow_outputs::read_at(&f.pool, f.run, "proposal_current", 2)
            .await?
            .unwrap()
            .content,
        "proposal"
    );
    Ok(())
}

#[tokio::test]
async fn p113_legacy_artifact_compatibility_closes_on_policy_or_frozen_v1() -> Result<()> {
    let f = Fixture::new().await?;
    let op = Principal::new("operator", PrincipalClass::Operator);
    let artifact = domain::ids::ArtifactId::new().to_string();
    let path = f.root.path().join("legacy-summary.json");
    let body = "{\"summary\":\"legacy review text\"}";
    std::fs::write(&path, body)?;
    let hash = db::evidence_spool::sha256_hex(body.as_bytes());
    sqlx::query("INSERT INTO artifacts(id,run_id,stage_id,agent_id,name,contract_id,format,file_path,checksum_sha256,provider,created_at) VALUES($1,$2,'review','legacy','proposal_review_summary','legacy','json',$3,$4,'fixture','2026-12-09T00:00:00Z')")
        .bind(&artifact).bind(f.run.to_string()).bind(path.to_str().unwrap()).bind(&hash).execute(&f.pool).await?;
    let schema = async_graphql::Schema::build(
        graphql_server::schema::QueryRoot,
        async_graphql::EmptyMutation,
        async_graphql::EmptySubscription,
    )
    .data(f.pool.clone())
    .finish();
    let query = format!(
        "{{ artifact(id: \"{}\") {{ name checksumSha256 payloadText }} }}",
        artifact
    );
    let response = schema
        .execute(async_graphql::Request::new(query.clone()).data(op.clone()))
        .await;
    assert!(response.errors.is_empty(), "{:?}", response.errors);
    assert_eq!(response.data.into_json()?["artifact"]["payloadText"], body);
    let legacy_receipt = graphql_server::review_context::authorize_artifact(
        &f.pool,
        f.run,
        &artifact,
        "proposal_review_summary",
        path.to_str().unwrap(),
        Some(&hash),
        &op,
    )
    .await?;
    let resource = f
        .server
        .handle_request(
            JsonRpcRequest {
                jsonrpc: "2.0".into(),
                id: Some(json!(1)),
                method: "resources/read".into(),
                params: Some(json!({"uri":format!("artifact://{artifact}")})),
            },
            &op,
        )
        .await;
    assert!(resource.error.is_none(), "{:?}", resource.error);
    // Frozen v1 must not inherit the legacy bypass even without any policy.
    sqlx::query("UPDATE runs SET workflow_snapshot_json=$1 WHERE id=$2")
        .bind(json!({"workflow":{"review_context_contract_version":"v1"}}).to_string())
        .bind(f.run.to_string())
        .execute(&f.pool)
        .await?;
    let response = schema
        .execute(async_graphql::Request::new(query.clone()).data(op.clone()))
        .await;
    assert!(response.errors.is_empty(), "{:?}", response.errors);
    assert_eq!(response.data.into_json()?["artifact"], Value::Null);
    sqlx::query("UPDATE runs SET workflow_snapshot_json=NULL WHERE id=$1")
        .bind(f.run.to_string())
        .execute(&f.pool)
        .await?;
    // A configured denial on the copied ORIGINAL closes legacy wrapper access,
    // including receipts obtained before the policy existed.
    payload(f.call(&op,"review_source_access.configure.v1",json!({"run_id":f.run,"expected_version":0,"rules":[{"recipient":{"kind":"principal","run_id":f.run,"principal_id":op.id},"source_name":"restricted_original","allowed":false}]})).await);
    assert!(
        graphql_server::review_context::admit_artifact(&f.pool, &legacy_receipt)
            .await
            .is_err()
    );
    let response = schema
        .execute(async_graphql::Request::new(query).data(op))
        .await;
    assert!(response.errors.is_empty(), "{:?}", response.errors);
    assert_eq!(response.data.into_json()?["artifact"], Value::Null);
    Ok(())
}

#[tokio::test]
async fn p113_legacy_unscoped_summary_preserves_scope_and_protected_diagnostics() -> Result<()> {
    let f = Fixture::new().await?;
    let agent = Principal::new("legacy-agent", PrincipalClass::Agent);
    let summary = payload(f.call(&agent, "runs.get", json!({"run_id":f.run})).await);
    assert_eq!(summary["id"], f.run.to_string());
    assert!(summary["p082_recovery_matrix_readback"].is_null());
    assert_eq!(summary["p082_recovery_matrix_readbacks"], json!([]));
    let body = "sensitive original text";
    let generation = f.publish(0, "restricted_original", body).await?;
    let hash = db::evidence_spool::sha256_hex(body.as_bytes());
    let raw = json!({"id":f.run,"status":"running","evidence_packet_json":json!({"source":"restricted_original","hash":hash,"copied_text":body}).to_string()});
    let mut legacy = raw.clone();
    graphql_server::review_context::protect_run_json(&f.pool, f.run, &agent, &mut legacy).await?;
    assert_eq!(
        legacy, raw,
        "legacy source-free diagnostic contract is unchanged"
    );
    let mut wrong_scope = agent.clone();
    wrong_scope.run_scope = Some(vec![domain::ids::RunId::new().to_string()]);
    assert!(graphql_server::review_context::protect_run_json(
        &f.pool,
        f.run,
        &wrong_scope,
        &mut raw.clone()
    )
    .await
    .is_err());
    sqlx::query("UPDATE runs SET workflow_snapshot_json=$1 WHERE id=$2")
        .bind(json!({"workflow":{"review_context_contract_version":"v1"}}).to_string())
        .bind(f.run.to_string())
        .execute(&f.pool)
        .await?;
    let mut protected = raw.clone();
    graphql_server::review_context::protect_run_json(&f.pool, f.run, &agent, &mut protected)
        .await?;
    assert_eq!(protected["status"], "running");
    let serialized = protected.to_string();
    for secret in ["restricted_original", hash.as_str(), body] {
        assert!(!serialized.contains(secret));
    }
    assert_eq!(
        code(
            f.call(
                &agent,
                "review_evidence.read.v1",
                f.args(
                    "restricted_original",
                    generation,
                    body,
                    json!({"type":"bytes","start":0,"end":1})
                )
            )
            .await
        ),
        "not_found"
    );
    sqlx::query("UPDATE runs SET workflow_snapshot_json=NULL WHERE id=$1")
        .bind(f.run.to_string())
        .execute(&f.pool)
        .await?;
    db::repos::review_source_access::configure(
        &f.pool,
        f.run,
        0,
        &[db::repos::review_source_access::PolicyRule {
            recipient: db::repos::review_source_access::Recipient::Principal {
                run_id: f.run,
                principal_id: agent.id.clone(),
            },
            source_name: "restricted_original".into(),
            allowed: false,
        }],
    )
    .await?;
    let mut revoked = raw;
    graphql_server::review_context::protect_run_json(&f.pool, f.run, &agent, &mut revoked).await?;
    assert_eq!(revoked["status"], "running");
    assert!(!revoked.to_string().contains(&hash));
    assert!(revoked["evidence_packet_json"].is_null());
    Ok(())
}

#[tokio::test]
async fn p113_run_and_stage_query_subscription_and_mcp_diagnostics_redact_denied_sources(
) -> Result<()> {
    use async_graphql::futures_util::StreamExt;
    let f = Fixture::new().await?;
    let op = Principal::new("operator", PrincipalClass::Operator);
    let denied = Principal::new("denied-diagnostics", PrincipalClass::Operator);
    let private = "private criterion";
    f.publish(0, "selected_reviewer", private).await?;
    f.publish_with_inputs(
        1,
        "review_corpus_bundle_v2",
        "{}",
        &["selected_reviewer".into()],
    )
    .await?;
    let hash = db::evidence_spool::sha256_hex(private.as_bytes());
    let source = json!({"run_id":f.run,"name":"selected_reviewer","producing_generation":1,"source_sha256":hash});
    let packet = json!({"schema_version":"review_context_package_v1","review_package_status":"complete","accepted_review_generation":2,
        "selection_manifest_generation":2,"selection_manifest_sha256":db::evidence_spool::sha256_hex(b"{}"),
        "writer_input_manifest":{"inputs":[{"name":"selected_reviewer","producing_generation":1,"source_sha256":hash}]},
        "attempt_number":1,"error":format!("raw private selected_reviewer {hash}")});
    let evidence = json!({"transition":{"input":source}});
    sqlx::query("UPDATE stage_executions SET validation_failure_json=$1,evidence_packet_json=$2,recovery_snapshot_json=$3 WHERE id=$4")
        .bind(packet.to_string()).bind(evidence.to_string()).bind(evidence.to_string()).bind(&f.stage).execute(&f.pool).await?;
    sqlx::query("INSERT INTO run_state_projections(run_id,active_index_json,run_state_json,updated_at) VALUES($1,$2,$3,'2026-12-09T00:00:00Z')")
        .bind(f.run.to_string()).bind(json!({"sources":[source]}).to_string()).bind(json!({"source":source}).to_string()).execute(&f.pool).await?;
    payload(f.call(&op,"review_source_access.configure.v1",json!({"run_id":f.run,"expected_version":0,"rules":[{"recipient":{"kind":"principal","run_id":f.run,"principal_id":denied.id},"source_name":"selected_reviewer","allowed":false}]})).await);
    let many: BTreeMap<String, String> = (0..1023)
        .map(|i| (format!("input-{i}"), "data".to_owned()))
        .collect();
    workflow_outputs::commit(
        &f.pool,
        &CommitOutputs {
            run_id: f.run,
            stage_execution_id: &f.stage,
            agent_execution_id: None,
            expected_generation: 2,
            idempotency_key: "full-diagnostics",
            inputs: &[],
            outputs: &many,
        },
    )
    .await?;
    let reports = f.call(&op, "reports.get", json!({"run_id":f.run})).await;
    assert!(
        reports.error.is_none(),
        "authorized report must remain available at 1025 source names"
    );
    assert_eq!(
        code(
            f.call(&denied, "reports.get", json!({"run_id":f.run}))
                .await
        ),
        "not_found"
    );
    let execution = domain::ids::AgentExecutionId::new().to_string();
    sqlx::query("INSERT INTO agent_executions(id,stage_execution_id,agent_id,provider,status,started_at,actual_mcp_observation_json) VALUES($1,$2,'reviewer','fixture','running','2026-12-09T00:00:00Z',$3)")
        .bind(execution).bind(&f.stage).bind(source.to_string()).execute(&f.pool).await?;
    let bus = engine::event_bus::new_bus(64);
    let schema = async_graphql::Schema::build(
        graphql_server::schema::QueryRoot,
        async_graphql::EmptyMutation,
        graphql_server::schema::SubscriptionRoot,
    )
    .data(f.pool.clone())
    .data(bus.clone())
    .finish();
    let query=format!("{{ stage(id: \"{}\") {{ id status validationFailureJson evidencePacketJson recoverySnapshotJson executions {{ id actualMcpObservationJson }} }} run(id: \"{}\") {{ id status activeArtifactIndexJson runStateProjectionJson operatorOverridesJson }} }}",f.stage,f.run);
    for (principal, restricted) in [(&op, false), (&denied, true)] {
        let response = schema
            .execute(async_graphql::Request::new(query.clone()).data(principal.clone()))
            .await;
        assert!(response.errors.is_empty(), "{:?}", response.errors);
        let value = response.data.into_json()?;
        let text = serde_json::to_string(&value)?;
        assert_eq!(text.contains("selected_reviewer"), !restricted);
        assert_eq!(text.contains(&hash), !restricted);
        assert_eq!(value["stage"]["id"], f.stage);
        assert_eq!(value["run"]["id"], f.run.to_string());
        if restricted {
            let safe: Value =
                serde_json::from_str(value["stage"]["validationFailureJson"].as_str().unwrap())?;
            assert_eq!(safe["reason_code"], "source_not_found");
            assert_eq!(safe["accepted_review_generation"], 2);
            assert_eq!(value["stage"]["evidencePacketJson"], Value::Null);
            assert_eq!(value["run"]["activeArtifactIndexJson"], Value::Null);
        }
        for field in ["stageStatusChanged", "runStatusChanged"] {
            let fields = if field == "stageStatusChanged" {
                "id status validationFailureJson evidencePacketJson recoverySnapshotJson executions { id actualMcpObservationJson }"
            } else {
                "id status activeArtifactIndexJson runStateProjectionJson operatorOverridesJson"
            };
            let mut stream = schema.execute_stream(
                async_graphql::Request::new(format!(
                    "subscription {{ {field}(runId: \"{}\") {{ {fields} }} }}",
                    f.run
                ))
                .data(principal.clone()),
            );
            let events = bus.clone();
            let run = f.run;
            let stage: StageExecutionId = f.stage.parse()?;
            tokio::spawn(async move {
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                let _ = events.send(domain::events::DomainEvent::StageStatusChanged {
                    run_id: run,
                    stage_execution_id: stage,
                    status: domain::stage::StageStatus::Running,
                });
            });
            let response = tokio::time::timeout(std::time::Duration::from_secs(5), stream.next())
                .await?
                .unwrap();
            assert!(response.errors.is_empty(), "{:?}", response.errors);
            let value = response.data.into_json()?;
            let text = serde_json::to_string(&value)?;
            assert_eq!(
                text.contains("selected_reviewer"),
                !restricted,
                "{field}: {text}"
            );
            assert_eq!(text.contains(&hash), !restricted, "{field}: {text}");
            assert!(value[field]["id"].is_string());
        }
    }
    let run = payload(f.call(&denied, "runs.get", json!({"run_id":f.run})).await);
    assert!(!serde_json::to_string(&run)?.contains("selected_reviewer"));
    assert_eq!(run["diagnostics_reason_code"], "source_not_found");
    let response = f
        .server
        .handle_request(
            JsonRpcRequest {
                jsonrpc: "2.0".into(),
                id: Some(json!(1)),
                method: "resources/read".into(),
                params: Some(json!({"uri":format!("chainworks://runs/{}/stages",f.run)})),
            },
            &denied,
        )
        .await;
    assert!(response.error.is_none(), "{:?}", response.error);
    assert!(!serde_json::to_string(&response)?.contains(&hash));
    Ok(())
}

#[tokio::test]
async fn p113_live_status_subscriptions_revalidate_run_scope_and_credential_on_stage_changes(
) -> Result<()> {
    use async_graphql::futures_util::StreamExt;
    use graphql_server::types::session::P046LiveCredential;
    use std::{os::unix::fs::PermissionsExt, time::Duration};
    let f = Fixture::new().await?;
    std::fs::set_permissions(f.root.path(), std::fs::Permissions::from_mode(0o700))?;
    let token = "diagnostic-credential-xxxxxxxxxx";
    let path = f.root.path().join("principals.json");
    let table = |run: RunId| -> Result<_> {
        std::fs::write(&path,json!({"schema_version":3,"principals":[{"id":"reader","token":token,"class":"operator",
          "run_scope":[run.to_string()],"surface_policies":{"graphql":{"allow_queries":true,"allow_subscriptions":true,"allowed_mutations":[]}}}]}).to_string())?;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
        Ok(auth::PrincipalTable::load_or_bootstrap(&path)?)
    };
    let evidence = json!({"finding":"retained diagnostic"});
    sqlx::query("UPDATE stage_executions SET evidence_packet_json=$1 WHERE id=$2")
        .bind(evidence.to_string())
        .bind(&f.stage)
        .execute(&f.pool)
        .await?;
    sqlx::query("INSERT INTO run_state_projections(run_id,active_index_json,run_state_json,updated_at) VALUES($1,$2,$3,'2026-12-09T00:00:00Z')")
        .bind(f.run.to_string()).bind(evidence.to_string()).bind(evidence.to_string()).execute(&f.pool).await?;
    let bus = engine::event_bus::new_bus(8);
    let schema = async_graphql::Schema::build(
        graphql_server::schema::QueryRoot,
        async_graphql::EmptyMutation,
        graphql_server::schema::SubscriptionRoot,
    )
    .data(f.pool.clone())
    .data(bus.clone())
    .finish();
    for (field, detail) in [
        ("runStatusChanged", "runStateProjectionJson"),
        ("stageStatusChanged", "evidencePacketJson"),
    ] {
        for narrow_scope in [true, false] {
            let source = auth::LivePrincipalSource::new(table(f.run)?);
            let principal = source.resolve_bearer(token)?;
            let credential = P046LiveCredential {
                principal_id: principal.id.clone(),
                token_fingerprint: auth::token_fingerprint(token),
            };
            let request = async_graphql::Request::new(format!(
                r#"subscription {{ {field}(runId:"{}"){{ {detail} }} }}"#,
                f.run
            ))
            .data(principal)
            .data(source.clone())
            .data(credential);
            let mut stream = schema.execute_stream(request);
            let event = domain::events::DomainEvent::StageStatusChanged {
                run_id: f.run,
                stage_execution_id: f.stage.parse()?,
                status: domain::stage::StageStatus::Running,
            };
            let initial = event.clone();
            let events = bus.clone();
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(20)).await;
                let _ = events.send(initial);
            });
            let response = tokio::time::timeout(Duration::from_secs(5), stream.next())
                .await?
                .unwrap();
            assert!(response.errors.is_empty(), "{:?}", response.errors);
            assert!(response.data.into_json()?[field][detail]
                .as_str()
                .unwrap()
                .contains("retained diagnostic"));
            if narrow_scope {
                source.update(table(RunId::new())?);
            } else {
                source.mark_unavailable();
            }
            bus.send(event)?;
            assert!(
                tokio::time::timeout(Duration::from_millis(200), stream.next())
                    .await
                    .is_err(),
                "{field} emitted a frame after revocation"
            );
        }
    }
    Ok(())
}

#[path = "review_evidence/upgrade_quarantine.rs"]
mod upgrade_quarantine;

#[path = "review_evidence/idea_seed.rs"]
mod idea_seed;

#[path = "review_evidence/side_effects.rs"]
mod side_effects;

#[path = "review_evidence/mission_seed.rs"]
mod mission_seed;

#[path = "review_evidence/report_handoff.rs"]
mod report_handoff;

#[path = "review_evidence/legacy_artifact_seed.rs"]
mod legacy_artifact_seed;

#[path = "review_evidence/attach_receipt.rs"]
mod attach_receipt;

#[tokio::test]
async fn numeric_output_uri_rejects_carried_forward_snapshot_alias() -> Result<()> {
    let f=Fixture::new().await?;
    f.publish(0,"proposal_review_exact","accepted at G1").await?;
    f.publish(1,"proposal_review_other","independent at G2").await?;
    let op=Principal::new("operator",PrincipalClass::Operator);
    let exact=mcp_server::tools::workflow_outputs::read(&f.pool,&f.run.to_string(),"1/proposal_review_exact",&op).await?;
    assert_eq!(exact["generation"],1);
    let snapshot=workflow_outputs::read_at(&f.pool,f.run,"proposal_review_exact",2).await?.unwrap();
    assert_eq!(snapshot.generation,1);
    let alias=mcp_server::tools::workflow_outputs::read(&f.pool,&f.run.to_string(),"2/proposal_review_exact",&op).await;
    assert!(alias.is_err(),"numeric URI must name its producing generation, not a later snapshot");
    Ok(())
}

#[path = "review_evidence/accepted_list_errors.rs"]
mod accepted_list_errors;

#[cfg(test)]
mod pg_fixture {
    include!(concat!(env!("CARGO_MANIFEST_DIR"), "/../db/src/test_postgres.rs"));
}
