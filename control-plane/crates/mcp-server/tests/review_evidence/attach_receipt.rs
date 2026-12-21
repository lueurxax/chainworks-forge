use super::*;
use db::repos::review_source_access::{configure, PolicyRule, Recipient};

pub(super) async fn seed_receipt(f: &Fixture, cont: &str, transcript: &str) -> Result<()> {
    let now = "2026-12-10T00:00:00Z";
    sqlx::query("INSERT INTO agent_work_continuations(id,run_id,stage_execution_id,agent_execution_id,mode,trigger_kind,status,idempotency_scope,idempotency_key,request_fingerprint_sha256,created_at,updated_at,resurrection_phase,attach_receipt_artifact_id)
                 SELECT $1,$2,s.id,a.id,'provider_session_resurrection','operator_mcp','succeeded','test','test',$3,$4,$5,'completed','public-receipt'
                 FROM agent_executions a JOIN stage_executions s ON s.id=a.stage_execution_id WHERE s.id=$6")
        .bind(cont).bind(f.run.to_string()).bind("a".repeat(64)).bind(now).bind(now).bind(&f.stage).execute(&f.pool).await?;
    db::repos::p086_resurrection_raw_receipts::upsert(&f.pool,cont,&json!({
        "schema_version":2, "resurrection_phase":"completed","session_store_transcript_path":transcript
    }).to_string(),now).await?;
    Ok(())
}

async fn receipt_reads(graphql: bool) -> Result<()> {
    let origin = Fixture::new().await?;
    let target = Fixture::on(origin.pool.clone()).await?;
    sqlx::query("UPDATE runs SET idea_id=(SELECT idea_id FROM runs WHERE id=$1) WHERE id=$2")
        .bind(origin.run.to_string())
        .bind(target.run.to_string())
        .execute(&target.pool)
        .await?;
    let tree = super::report_handoff::record_handoff(&target, "Receipt Orchid").await?;
    let project: String = tree
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_') {
                c
            } else {
                '-'
            }
        })
        .collect();
    let transcript = format!("/fixture/.claude/projects/{project}/session.jsonl");
    assert!(transcript.contains("cw-receipt-orchid-"));
    let cont = "receipt-source-test";
    seed_receipt(&target, cont, &transcript).await?;
    let schema = async_graphql::Schema::build(
        graphql_server::schema::QueryRoot,
        async_graphql::EmptyMutation,
        async_graphql::EmptySubscription,
    )
    .data(target.pool.clone())
    .finish();
    let allowed = Principal::new("allowed", PrincipalClass::Operator);
    // This tool is not in the current capability registry. Exercise its
    // handler below while retaining the transport's existing admission.
    if !graphql {
        let wire = target
            .call(
                &allowed,
                "agents.attach_receipt.get",
                json!({"continuation_id":cont,"run_id":target.run}),
            )
            .await;
        assert_eq!(wire.error.unwrap().code, -32601);
    }
    let mut denied = Principal::new("denied", PrincipalClass::Operator);
    denied.run_scope = Some(vec![target.run.to_string(), origin.run.to_string()]);
    let mut local = Principal::new("local-denial", PrincipalClass::Operator);
    local.run_scope = Some(vec![target.run.to_string(), origin.run.to_string()]);
    let mut target_only = Principal::new("target-only", PrincipalClass::Operator);
    target_only.run_scope = Some(vec![target.run.to_string()]);
    let mut foreign = Principal::new("foreign", PrincipalClass::Operator);
    foreign.run_scope = Some(vec![origin.run.to_string()]);
    for phase in 0..3 {
        if phase == 1 {
            configure(
                &target.pool,
                target.run,
                0,
                &[PolicyRule {
                    recipient: Recipient::Principal {
                        run_id: target.run,
                        principal_id: local.id.clone(),
                    },
                    source_name: "input.idea".into(),
                    allowed: false,
                }],
            )
            .await?;
        }
        if phase == 2 {
            super::upgrade_quarantine::freeze_v1_workflow(&origin).await?;
            configure(
                &origin.pool,
                origin.run,
                0,
                &[PolicyRule {
                    recipient: Recipient::Principal {
                        run_id: origin.run,
                        principal_id: denied.id.clone(),
                    },
                    source_name: "input.idea".into(),
                    allowed: false,
                }],
            )
            .await?;
        }
        for reader in [&allowed, &local, &denied, &target_only, &foreign] {
            let mismatch = reader.id == foreign.id;
            if mismatch && phase < 2 {
                continue;
            }
            let local_hidden = phase >= 1 && reader.id == local.id;
            let shared_hidden =
                phase == 2 && (reader.id == denied.id || reader.id == target_only.id);
            let visible = !mismatch && !local_hidden && !shared_hidden;
            let result = if graphql {
                let query = format!(
                    r#"{{providerSessionAttachReceipt(continuationId:"{cont}",runId:"{}")}}"#,
                    target.run
                );
                let response = schema
                    .execute(async_graphql::Request::new(query).data(reader.clone()))
                    .await;
                if mismatch {
                    assert!(
                        !response.errors.is_empty(),
                        "foreign scoped GraphQL reader received receipt"
                    );
                    continue;
                }
                assert!(response.errors.is_empty(), "{:?}", response.errors);
                response.data.into_json()?["providerSessionAttachReceipt"].clone()
            } else {
                let result = mcp_server::tools::agents::execute(
                    "agents.attach_receipt.get",
                    json!({"continuation_id":cont,"run_id":target.run}),
                    &target.pool,
                    reader,
                    None,
                )
                .await?;
                if mismatch {
                    assert_eq!(
                        result["outcome"], "error",
                        "foreign scoped MCP reader received receipt"
                    );
                    continue;
                }
                result
            };
            assert_eq!(
                result.to_string().contains(&transcript),
                visible,
                "{} source visibility for phase={phase}",
                reader.id
            );
            let audit:(String,String) = sqlx::query_as(
                "SELECT principal_class,outcome FROM p086_receipt_access_audit WHERE principal_id=$1 AND continuation_id=$2 ORDER BY rowid DESC LIMIT 1"
            ).bind(&reader.id).bind(cont).fetch_one(&target.pool).await?;
            assert_eq!(audit.0, "operator");
            assert_eq!(audit.1, if visible { "raw_read" } else { "denied" });
            if !visible {
                assert!(result.get("receipt").is_none() && result.get("receipt_json").is_none());
                assert!(
                    result.to_string().to_lowercase().contains("completed"),
                    "status projection missing: {result}"
                );
            }
        }
    }
    Ok(())
}

#[tokio::test]
async fn p113_attach_receipt_checks_idea_and_run_mcp() -> Result<()> {
    receipt_reads(false).await
}

#[tokio::test]
async fn p113_attach_receipt_checks_idea_and_run_graphql() -> Result<()> {
    receipt_reads(true).await
}

#[tokio::test]
async fn p113_attach_diagnostics_require_overlapping_local_and_shared_seed_rights() -> Result<()> {
    for attach in [false, true] {
        let local = Fixture::new().await?;
        let sibling = Fixture::on(local.pool.clone()).await?;
        sqlx::query("UPDATE runs SET idea_id=(SELECT idea_id FROM runs WHERE id=$1) WHERE id=$2")
            .bind(sibling.run.to_string())
            .bind(local.run.to_string())
            .execute(&local.pool)
            .await?;
        let tree = super::report_handoff::record_handoff(&local, "Interleaved Orchid").await?;
        seed_receipt(&local, "race-receipt", &tree).await?;
        let reader = Principal::new("non-overlap", PrincipalClass::Operator);
        let deny = |run: RunId, name: &str| PolicyRule {
            recipient: Recipient::Principal {
                run_id: run,
                principal_id: reader.id.clone(),
            },
            source_name: name.into(),
            allowed: false,
        };
        configure(&local.pool, local.run, 0, &[]).await?;
        configure(
            &local.pool,
            sibling.run,
            0,
            &[deny(sibling.run, "input.idea")],
        )
        .await?;
        // At the old first (local-only) admission atomically revoke local access,
        // then grant the sibling seed. Both rights never coexist in any state.
        let rules=serde_json::to_string(&[deny(local.run,"private_review")])?;
        let swap=crate::pg_fixture::WriteProbe::keyed(&local.pool,"principal_release_admissions","INSERT",
            "NEW.run_id='@key@' AND NEW.policy_version=1 AND NEW.principal_id='non-overlap'",
            "UPDATE forge.review_source_access_policies SET version=2,
               rules_json=(SELECT entry::jsonb->>'rules' FROM @log@) WHERE run_id=NEW.run_id;
             UPDATE forge.review_source_access_policies SET version=2,rules_json='[]'
               WHERE run_id=(SELECT entry::jsonb->>'sibling' FROM @log@)",false,local.run.to_string().parse()?).await?;
        swap.input(serde_json::json!({"sibling":sibling.run.to_string(),"rules":rules})).await?;
        let schema = async_graphql::Schema::build(
            graphql_server::schema::QueryRoot,
            async_graphql::EmptyMutation,
            async_graphql::EmptySubscription,
        )
        .data(local.pool.clone())
        .finish();
        for after in [false, true] {
            if after {
                let mut tx = local.pool.begin().await?;
                sqlx::query("UPDATE review_source_access_policies SET version=2,rules_json=$2 WHERE run_id=$1")
                    .bind(local.run.to_string()).bind(&rules).execute(&mut *tx).await?;
                sqlx::query("UPDATE review_source_access_policies SET version=2,rules_json='[]' WHERE run_id=$1").bind(sibling.run.to_string()).execute(&mut *tx).await?;
                tx.commit().await?;
            }
            if attach {
                let response=schema.execute(async_graphql::Request::new(format!(r#"{{providerSessionAttachReceipt(continuationId:"race-receipt",runId:"{}")}}"#,local.run)).data(reader.clone())).await;
                assert!(response.errors.is_empty(), "{:?}", response.errors);
                assert!(
                    !response.data.into_json()?.to_string().contains(&tree),
                    "non-overlapping grants released the receipt"
                );
            } else {
                assert!(
                    graphql_server::review_context::can_project_run_diagnostics(
                        &local.pool,
                        local.run,
                        &reader
                    )
                    .await
                    .is_err(),
                    "non-overlapping grants authorized the diagnostic"
                );
            }
            let released:i64=sqlx::query_scalar("SELECT COUNT(*) FROM public.principal_release_admissions
                WHERE store_id=current_setting('chainworks.store_id') AND run_id=$1 AND principal_id=$2")
                .bind(local.run.to_string()).bind(&reader.id).fetch_one(&local.pool).await?;
            assert_eq!(released,0,"partial authorization emitted a release");
        }
        swap.remove().await?;
    }
    Ok(())
}

#[tokio::test]
async fn p113_attach_reads_only_its_execution_at_scale() -> Result<()> {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let f = Fixture::new().await?;
    let tree = super::report_handoff::record_handoff(&f, "Scale Orchid").await?;
    seed_receipt(&f, "scale-attach", &tree).await?;
    super::upgrade_quarantine::freeze_v1_workflow(&f).await?;
    let agent: String =
        sqlx::query_scalar("SELECT id FROM agent_executions WHERE stage_execution_id=$1")
            .bind(&f.stage)
            .fetch_one(&f.pool)
            .await?;
    let recipient = Recipient::Agent {
        run_id: f.run,
        stage_execution_id: f.stage.clone(),
        role_id: "code_writer".into(),
        agent_execution_id: agent,
    };
    let schema = async_graphql::Schema::build(
        graphql_server::schema::QueryRoot,
        async_graphql::EmptyMutation,
        async_graphql::EmptySubscription,
    )
    .data(f.pool.clone())
    .finish();
    let read = || {
        schema.execute(
            async_graphql::Request::new(format!(
                r#"{{providerSessionAttachReceipt(continuationId:"scale-attach",runId:"{}")}}"#,
                f.run
            ))
            .data(Principal::new("scale", PrincipalClass::Operator)),
        )
    };
    let missing = read().await;
    assert!(missing.errors.is_empty(), "{:?}", missing.errors);
    assert!(
        !missing.data.into_json()?.to_string().contains(&tree),
        "versioned execution without retained provenance released exact receipt"
    );
    db::repos::review_source_access::admit_release(&f.pool, &recipient, &[], None).await?;
    let mut baseline = 0;
    for large in [false, true] {
        if large {
            sqlx::query("WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<3000)
                INSERT INTO artifacts(id,run_id,stage_id,agent_id,name,contract_id,format,file_path,provider,created_at)
                SELECT '10000000-0000-4000-8000-'||lpad(i::text,12,'0'),$1,'elsewhere','other','unrelated','other','text','/unrelated','fixture','2026-12-10T00:00:00Z' FROM n")
                .bind(f.run.to_string()).execute(&f.pool).await?;
            sqlx::query("INSERT INTO artifact_contract_generations(generation_id,run_id,artifact_id,contract_id,canonical_path,raw_path,raw_status,canonical_status,valid,created_at)
                SELECT id, run_id,id,'other','/unrelated','/unrelated','accepted','accepted',1,created_at FROM artifacts WHERE run_id=$1")
                .bind(f.run.to_string()).execute(&f.pool).await?;
        }
        let before=crate::pg_fixture::work(&f.pool).await?;
        let result = read().await;
        assert!(result.errors.is_empty(), "{:?}", result.errors);
        assert!(
            result.data.into_json()?.to_string().contains(&tree),
            "unrelated artifacts changed the receipt's visibility"
        );
        let steps=crate::pg_fixture::work(&f.pool).await?-before;
        if large {
            eprintln!("attach PostgreSQL scans and tuples: baseline={baseline}, with 3,000 unrelated artifacts+generations={steps}");
            assert!(baseline > 0 && steps > 0);
            assert!(steps<baseline+100,"unrelated artifacts changed execution cost: {baseline} -> {steps} scans and tuples");
        } else {
            baseline = steps;
        }
    }
    // A real subsequent admission belonging to the same execution contributes
    // input provenance. Damage confined to that input must suppress exact bytes.
    let broken = json!([{"type":"workflow_output","source":{
        "run_id":f.run,"name":"original_input","producing_generation":1,"source_sha256":"a".repeat(64)
    }}]);
    sqlx::query("INSERT INTO review_source_release_admissions(admission_id,run_id,recipient_json,policy_version,sources_json,admitted_at) VALUES($1,$2,$3,0,$4,'2026-12-10T00:00:00Z')")
        .bind(uuid::Uuid::new_v4().to_string()).bind(f.run.to_string()).bind(serde_json::to_string(&recipient)?)
        .bind(broken.to_string()).execute(&f.pool).await?;
    let corrupt = read().await;
    assert!(corrupt.errors.is_empty(), "{:?}", corrupt.errors);
    assert!(
        !corrupt.data.into_json()?.to_string().contains(&tree),
        "unverifiable admitted input released exact receipt"
    );
    Ok(())
}
