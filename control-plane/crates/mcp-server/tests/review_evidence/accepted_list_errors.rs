use super::*;
use db::repos::review_source_access::{self as access, PolicyRule, Recipient};
use domain::review_context::{
    EvidenceReference, EvidenceSelector, ReviewCriterion, ReviewItemRevision, ReviewerScopePlan,
    SourceReference,
};

const REQUEST_ID: &str = "list-audit-006";

async fn seed() -> Result<Fixture> {
    let f = Fixture::new().await?;
    f.publish(0, "proposal_current", "proposal").await?;
    f.publish(1, "private_proof", "evidence").await?;
    let source = |name: &str, generation: i64, body: &str| SourceReference {
        run_id: f.run,
        name: name.into(),
        producing_generation: generation,
        source_sha256: db::evidence_spool::sha256_hex(body.as_bytes()),
    };
    for (pass, ids) in [
        ("a-healthy", vec!["left", "right"]),
        ("z-affected", vec!["damaged"]),
    ] {
        let mut plan = ReviewerScopePlan {
            run_id: f.run,
            source_review_pass_id: "origin".into(),
            review_pass_id: pass.into(),
            reviewed_proposal: source("proposal_current", 1, "proposal"),
            assignments: vec![],
            items: vec![],
        };
        for id in ids {
            let criteria = if pass == "z-affected" {
                vec![ReviewCriterion {
                    criterion_id: "criterion".into(),
                    required: true,
                    sources: vec![EvidenceReference {
                        source: source("private_proof", 2, "evidence"),
                        selector: EvidenceSelector::Bytes { start: 0, end: 1 },
                    }],
                    source_issue_ids: vec![],
                }]
            } else {
                vec![]
            };
            plan.items.push(ReviewItemRevision {
                run_id: f.run,
                source_review_pass_id: "origin".into(),
                item_id: id.into(),
                item_revision: 1,
                previous_item_revision: None,
                obligation: None,
                criteria,
            });
        }
        let mut tx = f.pool.begin().await?;
        db::repos::review_context::accept_scope_plan_tx(&mut tx, &plan).await?;
        tx.commit().await?;
    }
    Ok(f)
}

// Return either the actual page or the public error fields. Keep transport
// observations separate until both dispatch paths have completed.
async fn transport_pages(
    f: &Fixture,
    who: &Principal,
    pass: Option<&str>,
    limit: u32,
    after: Option<&str>,
) -> Result<[Value; 2]> {
    let args = json!({"run_id":f.run,"limit":limit,"review_pass_id":pass,"after":after});
    let mcp = mcp_server::request_context::scope_request_id(
        Some(REQUEST_ID.into()),
        f.call(who, "review_history_list_v1", args),
    )
    .await;
    let mcp = if let Some(error) = mcp.error {
        let data = error.data.unwrap();
        json!({"code":data["code"],"retryable":data["retryable"],"request_id":data["request_id"],"message":error.message})
    } else {
        payload(mcp)
    };
    let schema = async_graphql::Schema::build(
        graphql_server::schema::QueryRoot,
        async_graphql::EmptyMutation,
        async_graphql::EmptySubscription,
    )
    .data(f.pool.clone())
    .finish();
    let query = "query($run: ID!, $pass: String, $limit: Int!, $after: String) {
        reviewHistoryList(runId: $run, reviewPassId: $pass, limit: $limit, after: $after)
    }";
    let req = async_graphql::Request::new(query)
        .variables(async_graphql::Variables::from_json(json!({
            "run": f.run, "pass": pass, "limit": limit, "after": after,
        })))
        .data(who.clone())
        .data(graphql_server::request_id::RequestId(REQUEST_ID.into()));
    let response = schema.execute(req).await;
    let gql = if response.errors.is_empty() {
        response.data.into_json()?["reviewHistoryList"].clone()
    } else {
        assert_eq!(response.errors.len(), 1);
        let err = &response.errors[0];
        let ext = serde_json::to_value(&err.extensions)?;
        json!({"code":ext["code"],"retryable":ext["retryable"],"request_id":ext["requestId"],"message":err.message})
    };
    Ok([mcp, gql])
}

async fn check_fault(fault: &str, expected: &str) -> Result<()> {
    let f = seed().await?;
    let allowed = Principal::new("allowed", PrincipalClass::Operator);
    let revoked = Principal::new("revoked", PrincipalClass::Operator);
    let healthy = transport_pages(&f, &allowed, Some("a-healthy"), 1, None).await?;
    assert_eq!(healthy[0], healthy[1]);
    assert_eq!(healthy[0]["items"][0]["item"]["item_id"], "left");
    let cursor = healthy[0]["next_after"]
        .as_str()
        .expect("next healthy page");
    assert_eq!(
        transport_pages(&f, &allowed, Some("a-healthy"), 1, Some(cursor)).await?[0]["items"][0]
            ["item"]["item_id"],
        "right"
    );
    let visible = transport_pages(&f, &revoked, Some("z-affected"), 1, None).await?;
    assert_eq!(visible[0], visible[1]);
    assert_eq!(visible[0]["items"][0]["item"]["item_id"], "damaged");
    access::configure(
        &f.pool,
        f.run,
        0,
        &[PolicyRule {
            recipient: Recipient::Principal {
                run_id: f.run,
                principal_id: revoked.id.clone(),
            },
            source_name: "private_proof".into(),
            allowed: false,
        }],
    )
    .await?;
    let sql = match fault {
        "missing" => "DELETE FROM review_item_revisions WHERE item_id='damaged'",
        "hash" => "UPDATE review_item_revisions SET payload_json='{}' WHERE item_id='damaged'",
        "json" => {
            sqlx::query("UPDATE review_storage_accepted_items SET revision_sha256=$1 WHERE item_id='damaged'")
                .bind(db::evidence_spool::sha256_hex(b"{"))
                .execute(&f.pool)
                .await?;
            "UPDATE review_item_revisions SET payload_json='{' WHERE item_id='damaged'"
        }
        "source" => {
            "UPDATE workflow_output_versions SET sha256=(
            SELECT sha256 FROM workflow_output_versions WHERE name='proposal_current'
        ) WHERE name='private_proof'"
        }
        "database" => {
            // The authorized graph and both transport paths use the bound
            // owner's snapshot pool. Disconnect exactly that fixture pool.
            db::review_storage::backend_for(&f.pool).await?.unwrap().close().await;
            ""
        }
        _ => unreachable!(),
    };
    if fault != "database" {
        sqlx::query(sql).execute(&f.pool).await?;
        assert_eq!(
            transport_pages(&f, &allowed, Some("a-healthy"), 1, None).await?,
            healthy
        );
        let hidden = transport_pages(&f, &revoked, None, 2, None).await?;
        assert_eq!(hidden[0], hidden[1]);
        assert_eq!(hidden[0]["items"].as_array().unwrap().len(), 2);
        assert!(hidden[0]["next_after"].is_null());
        let absent = transport_pages(&f, &revoked, Some("absent"), 2, None).await?;
        assert_eq!(
            transport_pages(&f, &revoked, Some("z-affected"), 2, None).await?,
            absent
        );
    }
    // With two valid rows already assembled, an authorized fault in the
    // lookahead must fail the whole page, including its cursor.
    let actual = transport_pages(&f, &allowed, None, 2, None).await?;
    let error = json!({"code":expected,"message":expected,"retryable":fault=="database","request_id":REQUEST_ID});
    assert_eq!(actual, [error.clone(), error], "{fault}");
    Ok(())
}

#[tokio::test]
async fn api006_list_missing() -> Result<()> {
    check_fault("missing", "accepted_data_missing").await
}
#[tokio::test]
async fn api006_list_digest() -> Result<()> {
    check_fault("hash", "integrity_mismatch").await
}
#[tokio::test]
async fn api006_list_json() -> Result<()> {
    check_fault("json", "integrity_mismatch").await
}
#[tokio::test]
async fn api006_list_source_integrity() -> Result<()> {
    check_fault("source", "integrity_mismatch").await
}
#[tokio::test]
async fn api006_list_storage_unavailable() -> Result<()> {
    check_fault("database", "storage_unavailable").await
}

#[tokio::test]
async fn api006_list_enforces_mcp_capability_and_run_scope() -> Result<()> {
    let f = seed().await?;
    let mut restricted = Principal::new("other-run", PrincipalClass::Agent);
    restricted.run_scope = Some(vec![RunId::new().to_string()]);
    let mut no_capability = Principal::new("limited-operator", PrincipalClass::Operator);
    no_capability
        .tool_capabilities
        .remove(&domain::CapabilityToolId::ReviewContextGet);
    let args = json!({"run_id": f.run, "limit": 1});
    let denied = f
        .call(&no_capability, "review_history_list_v1", args.clone())
        .await;
    assert_eq!(
        denied.error.unwrap().data.unwrap()["reason_code"],
        "CAPABILITY_OUT_OF_SCOPE"
    );
    assert_eq!(
        code(f.call(&restricted, "review_history_list_v1", args).await),
        "not_found"
    );
    Ok(())
}
