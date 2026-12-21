//! An offline quarantine cannot be cleared by restarting the same owner.
use super::*;
use db::{evidence_spool::sha256_hex, repos::review_context, writer};
use domain::review_context::*;

const HOLD: &str = "unconfined_provider_source_conflict";

async fn register_writer(pool: &PgPool) -> Result<()> {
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
    sqlx::query("UPDATE runs SET workflow_snapshot_json=$1, workflow_snapshot_hash=$2, catalog_snapshot_json=$3, catalog_snapshot_hash=$4, workflow_yaml_path=$5, agent_catalog_yaml_path=$6 WHERE id=$7")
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
    sqlx::query("INSERT INTO agent_executions(id,stage_execution_id,agent_id,provider,status,started_at) VALUES($1,$2,'reviewer','fixture','completed','2026-12-09T00:00:00Z')")
        .bind(&agent).bind(&f.stage).execute(&mut *tx).await?;
    let recipient = json!({"kind":"agent","run_id":f.run,"stage_execution_id":f.stage,"agent_execution_id":agent,"role_id":"reviewer"});
    sqlx::query("INSERT INTO review_source_release_admissions(admission_id,run_id,recipient_json,policy_version,sources_json,admitted_at) VALUES($1,$2,$3,0,'[]','2026-12-09T00:00:00Z')")
        .bind(uuid::Uuid::new_v4().to_string()).bind(f.run.to_string()).bind(recipient.to_string()).execute(&mut *tx).await?;
    sqlx::query("INSERT INTO workflow_output_generations(run_id,generation,stage_execution_id,agent_execution_id,base_generation,inputs_json,idempotency_key,request_hash,created_at) VALUES($1,1,$2,$3,0,'[]','original',$4,'2026-12-09T00:00:00Z')")
        .bind(f.run.to_string()).bind(&f.stage).bind(&agent).bind(request_hash).execute(&mut *tx).await?;
    for (record, content) in [(&source, body), (&review, finding.as_str())] {
        sqlx::query(
            "INSERT INTO workflow_output_objects(sha256,size_bytes,inline_body) VALUES($1,$2,$3)",
        )
        .bind(&record.source_sha256)
        .bind(content.len() as i64)
        .bind(content.as_bytes())
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "INSERT INTO workflow_output_versions(run_id,generation,name,sha256) VALUES($1,1,$2,$3)",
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
        SELECT $1,'prompt-'||n,$2,n*100,'sent','prompt_flushed',n*100+1,3,'completed',7 FROM turns")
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
    // Schema 127 stored the plan, revision and head before the accepted-item index existed.
    let item = &plan.items[0];
    sqlx::query("INSERT INTO review_item_revisions(run_id,source_review_pass_id,item_id,item_revision,payload_json) VALUES($1,$2,$3,$4,$5)")
        .bind(f.run.to_string()).bind(&plan.source_review_pass_id).bind(&item.item_id)
        .bind(item.item_revision).bind(serde_json::to_string(item)?).execute(&mut *tx).await?;
    sqlx::query("INSERT INTO review_scope_plans(run_id,source_review_pass_id,review_pass_id,proposal_generation,payload_json) VALUES($1,$2,$3,$4,$5)")
        .bind(f.run.to_string()).bind(&plan.source_review_pass_id).bind(&plan.review_pass_id)
        .bind(plan.reviewed_proposal.producing_generation).bind(serde_json::to_string(&plan)?).execute(&mut *tx).await?;
    sqlx::query("INSERT INTO review_context_heads(run_id,source_review_pass_id,review_pass_id) VALUES($1,$2,$3)")
        .bind(f.run.to_string()).bind(&plan.source_review_pass_id).bind(&plan.review_pass_id)
        .execute(&mut *tx).await?;
    review_context::record_author_answers_tx(&mut tx, f.run, "original", &["issue".into()]).await?;
    tx.commit().await?;
    let expected = review_context::readback_json(&f.pool, f.run).await?;
    assert_eq!(expected["passes"][0]["answered_item_count"], 1);
    assert_eq!(expected["provider_usage"]["input_tokens"], 17_500);
    assert_eq!(expected["provider_usage"]["call_count"], 2500);
    Ok(expected)
}

#[tokio::test]
async fn p113_revoked_snapshot_cannot_be_released_or_reopened_under_quarantine() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let url = format!("{}", dir.path().join("history.db").display());
    let old = crate::pg_fixture::open(&url).await?;
    register_writer(&old).await?;
    let mut a = Fixture::on(old.clone()).await?;
    let mut b = Fixture::on(old.clone()).await?;
    let history_a = seed_history(&a, "first historical proposal").await?;
    let history_b = seed_history(&b, "second historical proposal").await?;
    super::attach_receipt::seed_receipt(
        &a,
        "upgrade-attach",
        "/fixture/.claude/projects/old/session.jsonl",
    )
    .await?;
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
            "INSERT INTO review_source_access_policies VALUES($1,1,$2,'2026-12-09T00:00:00Z')",
        )
        .bind(f.run.to_string())
        .bind(rules.to_string())
        .execute(&old)
        .await?;
    }
    assert_eq!(old_handle["representation"], "paged_json_v1");
    assert!(review_context::snapshot::admit_page(
        &old,
        a.run,
        "source-denied",
        old_handle["snapshot_sha256"].as_str().unwrap(),
        0
    )
    .await
    .is_err());
    for (fixture, expected) in [(&a, history_a), (&b, history_b)] {
        assert_eq!(
            review_context::readback_json(&old, fixture.run).await?,
            expected
        );
    }
    let store = db::session_store::connection::identity(&mut *old.acquire().await?).await?;
    sqlx::query("INSERT INTO review_source_quarantine(run_id,reason) VALUES($1,$2)")
        .bind(a.run.to_string())
        .bind(HOLD)
        .execute(&old)
        .await?;
    assert!(db::repos::review_source_access::store_quarantined(&old).await?);
    assert!(
        writer::begin_repository_transaction(&old, "test.quarantined.command")
            .await
            .is_err()
    );
    old.close().await;
    for _ in 0..2 {
        let denied = crate::pg_fixture::open(&url).await.unwrap_err();
        assert!(
            denied
                .chain()
                .any(|cause| cause.to_string() == "source_access_denied"),
            "{denied:#}"
        );
        let pg = crate::pg_fixture::server().await?;
        let count:i64=sqlx::query_scalar("SELECT count(*) FROM public.publication_guards WHERE store_id=$1 AND relation='review_source_quarantine'")
            .bind(&store).fetch_one(&pg).await?;
        assert_eq!(count, 1);
    }
    Ok(())
}
