use super::*;

async fn seed(f: &Fixture, title: &str, when: &str) -> Result<String> {
    let id = uuid::Uuid::new_v4().to_string();
    sqlx::query("UPDATE ideas SET title=$1 WHERE id=(SELECT idea_id FROM runs WHERE id=$2)")
        .bind(title)
        .bind(f.run.to_string())
        .execute(&f.pool)
        .await?;
    sqlx::query("INSERT INTO side_effects(id,run_id,stage_execution_id,effect_kind,target_key,idempotency_key,request_fingerprint,status,expected_evidence_json,observed_evidence_summary_json,created_at,updated_at) VALUES($1,$2,$3,'git_commit',$4,$5,$6,'needs_reconciliation',$7,$8,$9,$10)")
        .bind(&id).bind(f.run.to_string()).bind(&f.stage).bind(format!("refs/heads/{title}")).bind(format!("key:{title}:{id}")).bind(format!("hash:{title}"))
        .bind(json!({"idea_title":title}).to_string()).bind(json!({"manifest_path":format!("derived/{title}")}).to_string()).bind(when).bind(when).execute(&f.pool).await?;
    Ok(id)
}

async fn check_side_effects(graphql: bool) -> Result<()> {
    use db::repos::review_source_access::{configure, PolicyRule, Recipient};
    let f = Fixture::new().await?;
    let legacy = Fixture::on(f.pool.clone()).await?;
    let secret = "sensitive-title-p113-5cc8";
    let public = "legacy-title-p113-40b1";
    let protected_effect = seed(&f, secret, "2026-12-09T01:00:00Z").await?;
    let legacy_effect = seed(&legacy, public, "2026-12-09T02:00:00Z").await?;
    sqlx::query("UPDATE runs SET workflow_snapshot_json=$1 WHERE id=$2")
        .bind(json!({"review_context_contract_version":"v1","states":{"commit":{"tasks":[{"inputs":["input.idea"]}]}}}).to_string()).bind(f.run.to_string()).execute(&f.pool).await?;
    // Put more than two full denied pages between the first protected intent
    // and the first visible intent. Every extra intent has the same timestamp.
    sqlx::query(
        "WITH RECURSIVE n(i) AS (VALUES(0) UNION ALL SELECT i+1 FROM n WHERE i<249)
         INSERT INTO side_effects(id,run_id,stage_execution_id,effect_kind,status,target_key,
                idempotency_key,request_fingerprint,expected_evidence_json,created_at,updated_at)
         SELECT id||i,run_id,stage_execution_id,effect_kind,status,target_key||i,
                idempotency_key||i,request_fingerprint,expected_evidence_json,$1,$1
         FROM n CROSS JOIN side_effects WHERE id=$2",
    )
    .bind("2026-12-09T01:30:00Z")
    .bind(&protected_effect)
    .execute(&f.pool)
    .await?;
    let related = Fixture::on(f.pool.clone()).await?;
    sqlx::query("UPDATE runs SET idea_id=(SELECT idea_id FROM runs WHERE id=$1) WHERE id=$2")
        .bind(f.run.to_string())
        .bind(related.run.to_string())
        .execute(&f.pool)
        .await?;
    seed(&related, secret, "2026-12-09T03:00:00Z").await?;
    let allowed = Principal::new("source-allowed", PrincipalClass::Operator);
    let denied = Principal::new("source-denied", PrincipalClass::Operator);
    let mut scoped = Principal::new("other-run", PrincipalClass::Operator);
    scoped.run_scope = Some(vec![legacy.run.to_string()]);
    configure(
        &f.pool,
        f.run,
        0,
        &[PolicyRule {
            recipient: Recipient::Principal {
                run_id: f.run,
                principal_id: denied.id.clone(),
            },
            source_name: "input.idea".into(),
            allowed: false,
        }],
    )
    .await?;
    let schema = async_graphql::Schema::build(
        graphql_server::schema::QueryRoot,
        async_graphql::EmptyMutation,
        async_graphql::EmptySubscription,
    )
    .data(f.pool.clone())
    .finish();
    for (who, visible) in [(&denied, false), (&scoped, false), (&allowed, true)] {
        if graphql {
            let response = schema.execute(async_graphql::Request::new("{ unresolvedSideEffects(first:1) { id targetKey expectedEvidenceJson observedEvidenceSummaryJson reportPath } }").data(who.clone())).await;
            assert!(response.errors.is_empty(), "{:?}", response.errors);
            let rows = response.data.into_json()?["unresolvedSideEffects"].clone();
            assert_eq!(
                rows.to_string().contains(secret),
                visible,
                "GraphQL seed visibility for {}",
                who.id
            );
            assert_eq!(
                rows[0]["id"],
                if visible {
                    protected_effect.as_str()
                } else {
                    legacy_effect.as_str()
                }
            );
            // A legacy run also copied the same Idea. Its own run-wide diagnostics
            // policy cannot see the denied origin attached to the other run.
            if who.id != scoped.id {
                let query = format!("{{run(id:\"{}\"){{sideEffectReadbackJson}}}}", related.run);
                let result = schema
                    .execute(async_graphql::Request::new(query).data(who.clone()))
                    .await;
                assert!(result.errors.is_empty(), "{:?}", result.errors);
                assert_eq!(
                    result.data.into_json()?["run"]["sideEffectReadbackJson"]
                        .to_string()
                        .contains(secret),
                    visible
                );
            }
            continue;
        }
        if who.id != scoped.id {
            let run = payload(f.call(who, "runs.get", json!({"run_id":related.run})).await);
            assert_eq!(
                run["side_effect_readback"].to_string().contains(secret),
                visible
            );
        }
        for args in [json!({"first":1}), json!({"run_id":f.run,"first":1})] {
            let response = payload(f.call(who, "effects.list", args.clone()).await);
            assert_eq!(
                response.to_string().contains(secret),
                visible,
                "MCP list visibility for {}",
                who.id
            );
            if args.get("run_id").is_none() {
                assert_eq!(
                    response["effects"][0]["id"],
                    if visible {
                        protected_effect.as_str()
                    } else {
                        legacy_effect.as_str()
                    }
                );
            } else if !visible {
                assert_eq!(response["unresolved_count"], 0);
            }
        }
        for tool in ["effects.inspect", "effects.reconcile"] {
            let response = f
                .call(who, tool, json!({"effect_id":protected_effect}))
                .await;
            if visible {
                assert!(payload(response).to_string().contains(secret));
            } else {
                let missing = f
                    .call(
                        who,
                        tool,
                        json!({"effect_id":uuid::Uuid::new_v4().to_string()}),
                    )
                    .await;
                let actual = response.error.expect("denied effect must be hidden");
                let absent = missing.error.expect("unknown effect must be hidden");
                assert_eq!((actual.code, actual.message), (absent.code, absent.message));
                assert_eq!(
                    actual.data.as_ref().and_then(|v| v.get("code")),
                    absent.data.as_ref().and_then(|v| v.get("code"))
                );
            }
        }
        assert!(payload(
            f.call(who, "effects.inspect", json!({"effect_id":legacy_effect}))
                .await
        )
        .to_string()
        .contains(public));
    }
    Ok(())
}

#[tokio::test]
async fn p113_side_effects_admit_idea_seed_graphql() -> Result<()> {
    check_side_effects(true).await
}

#[tokio::test]
async fn p113_side_effects_admit_idea_seed_mcp() -> Result<()> {
    check_side_effects(false).await
}
