//! Retained P117 rows created before the P115 candidate ledger existed.
use super::*;
use anyhow::Result;
use db::evidence_spool::sha256_hex;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};

async fn generation(
    pool: &sqlx::SqlitePool,
    run: RunId,
    stage: &str,
    agent: Option<&str>,
    n: i64,
    base: i64,
    key: &str,
    inputs: &[&str],
    values: &BTreeMap<&str, String>,
) -> Result<()> {
    let hashes: BTreeMap<_, _> = values
        .iter()
        .map(|(k, v)| (*k, sha256_hex(v.as_bytes())))
        .collect();
    let digest = sha256_hex(&serde_json::to_vec(&(
        run,
        stage,
        agent,
        base,
        inputs.iter().copied().collect::<BTreeSet<_>>(),
        &hashes,
    ))?);
    sqlx::query("INSERT INTO workflow_output_generations(run_id,generation,stage_execution_id,agent_execution_id,base_generation,inputs_json,idempotency_key,request_hash,created_at) VALUES (?,?,?,?,?,?,?,?, '2024-01-01T10:00:00Z')")
        .bind(run.to_string()).bind(n).bind(stage).bind(agent).bind(base).bind(serde_json::to_string(inputs)?).bind(key).bind(digest).execute(pool).await?;
    for (name, body) in values {
        sqlx::query("INSERT OR IGNORE INTO workflow_output_objects(sha256,size_bytes,inline_body) VALUES(?,?,?)").bind(&hashes[name]).bind(body.len() as i64).bind(body.as_bytes()).execute(pool).await?;
        sqlx::query(
            "INSERT INTO workflow_output_versions(run_id,generation,name,sha256) VALUES (?,?,?,?)",
        )
        .bind(run.to_string())
        .bind(n)
        .bind(name)
        .bind(&hashes[name])
        .execute(pool)
        .await?;
    }
    Ok(())
}

#[tokio::test]
async fn native_git_recovery_pre116_original_inputs_survive_upgrade() -> Result<()> {
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum History {
        Private,
        Published,
        LostRewrite,
        Backfilled,
        BackfilledLostRewrite,
        ContradictoryAcceptance,
        LostOmission,
        Scale(usize),
    }
    use History::*;
    let mut measurements = vec![];
    for history in [
        Private,
        Published,
        LostRewrite,
        Backfilled,
        BackfilledLostRewrite,
        ContradictoryAcceptance,
        LostOmission,
        Scale(8),
        Scale(32),
    ] {
        let extra = if let Scale(n) = history { n } else { 0 };
        let frontier = 3 + extra as i64;
        let published = history != Private && extra == 0;
        let lost_rewrite = matches!(history, LostRewrite | BackfilledLostRewrite);
        let held = lost_rewrite || matches!(history, ContradictoryAcceptance | LostOmission);
        let directory = TempDir::new()?;
        let path = directory.path().join("pre116.sqlite");
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(2)
            .connect_with(
                sqlx::sqlite::SqliteConnectOptions::new()
                    .filename(&path)
                    .create_if_missing(true)
                    .foreign_keys(true),
            )
            .await?;
        sqlx::migrate::Migrator::with_migrations(
            db::migrate::MIGRATOR
                .iter()
                .filter(|m| m.version <= 109)
                .cloned()
                .collect(),
        )
        .run(&pool)
        .await?;
        let run = RunId::new();
        let idea = IdeaId::new();
        let stage = StageExecutionId::new().to_string();
        let agent = domain::ids::AgentExecutionId::new().to_string();
        let now = Utc::now().to_rfc3339();
        sqlx::query("INSERT INTO ideas(id,title,body,created_at) VALUES(?,'legacy','seed',?)")
            .bind(idea.to_string())
            .bind(&now)
            .execute(&pool)
            .await?;
        sqlx::query("INSERT INTO runs(id,idea_id,status,workflow_id,workflow_title,workspace_root,artifact_root,started_at,current_state) VALUES(?,?,'completed','old','legacy','unused','unused',?,'release')")
            .bind(run.to_string()).bind(idea.to_string()).bind(&now).execute(&pool).await?;
        sqlx::query("INSERT INTO stage_executions(id,run_id,stage_id,label,status,started_at) VALUES(?,?,'release','release','completed',?)").bind(&stage).bind(run.to_string()).bind(&now).execute(&pool).await?;
        sqlx::query("INSERT INTO agent_executions(id,stage_execution_id,owner_id,agent_id,provider,status,started_at) VALUES(?,?,?,'commit_and_push_to_github','native','completed',?)")
            .bind(&agent).bind(&stage).bind(&stage).bind(&now).execute(&pool).await?;
        let additional_names: Vec<_> = (0..extra).map(|i| format!("native_input_{i}")).collect();
        let mut inputs = vec!["approved_proposal", "implementation_review_summary"];
        inputs.extend(additional_names.iter().map(String::as_str));
        let grant = json!({"run_id":run,"stage_execution_id":stage,"agent_id":"commit_and_push_to_github","task_name":"commit_and_push_to_github","task_inputs":inputs,"task_outputs":["release_manifest","git_push_receipt"],"workflow_output_execution":agent,"workflow_output_generation":frontier});
        sqlx::query("INSERT INTO work_items(id,kind,status,run_id,stage_id,payload_json,scheduled_at,created_at) VALUES('original','invoke_agent','completed',?,'release',?,?,?)").bind(run.to_string()).bind(grant.to_string()).bind(&now).bind(&now).execute(&pool).await?;
        sqlx::query("INSERT INTO artifact_source_generation_claims(run_id,owner_id,stage_execution_id,agent_execution_id,source_work_item_id,created_at,updated_at) VALUES (?,?,?,?,'original',?,?)").bind(run.to_string()).bind(&stage).bind(&stage).bind(&agent).bind(&now).bind(&now).execute(&pool).await?;
        let proposal = "approved bytes";
        let review = "independent review";
        let mut initial = BTreeMap::from([(inputs[0], proposal.to_owned())]);
        for name in &additional_names {
            initial.insert(name, proposal.to_owned());
        }
        generation(&pool, run, &stage, None, 1, 0, "proposal", &[], &initial).await?;
        generation(
            &pool,
            run,
            &stage,
            None,
            2,
            0,
            "unrelated",
            &[],
            &BTreeMap::from([("stage_note", "later".into())]),
        )
        .await?;
        // This provider published against base 1 after the independent generation 2.
        // P117 hashed its empty request inputs before adding the task's declared input.
        let reviewer = domain::ids::AgentExecutionId::new().to_string();
        sqlx::query("INSERT INTO agent_executions(id,stage_execution_id,owner_id,agent_id,provider,status,started_at) VALUES(?,?,?,'implementation_reviewer','test','completed',?)")
            .bind(&reviewer).bind(&stage).bind(&stage).bind(&now).execute(&pool).await?;
        let declarations = if history == LostOmission {
            json!([{"output_name":inputs[1],"companion_output_name":inputs[0]}])
        } else {
            json!([])
        };
        let review_grant = json!({"run_id":run,"stage_execution_id":stage,"agent_id":"implementation_reviewer","task_inputs":[inputs[0]],"declared_outputs":declarations,"workflow_output_execution":reviewer,"workflow_output_generation":1});
        sqlx::query("INSERT INTO work_items(id,kind,status,run_id,stage_id,payload_json,scheduled_at,created_at) VALUES('reviewer','invoke_agent','completed',?,'release',?,?,?)").bind(run.to_string()).bind(review_grant.to_string()).bind(&now).bind(&now).execute(&pool).await?;
        sqlx::query("INSERT INTO artifact_source_generation_claims(run_id,owner_id,stage_execution_id,agent_execution_id,source_work_item_id,created_at,updated_at) VALUES (?,?,?,?,'reviewer',?,?)").bind(run.to_string()).bind(&stage).bind(&stage).bind(&reviewer).bind(&now).bind(&now).execute(&pool).await?;
        let mut second = BTreeMap::from([(inputs[1], review.into())]);
        if lost_rewrite {
            second.insert(inputs[0], proposal.into());
        }
        generation(
            &pool,
            run,
            &stage,
            Some(&reviewer),
            3,
            1,
            "review",
            &[],
            &second,
        )
        .await?;
        sqlx::query("UPDATE workflow_output_generations SET inputs_json=json_array('approved_proposal') WHERE run_id=? AND generation=3").bind(run.to_string()).execute(&pool).await?;
        if history == LostOmission {
            sqlx::query("INSERT INTO workflow_output_absences(run_id,generation,name) VALUES(?,3,'approved_proposal')").bind(run.to_string()).execute(&pool).await?;
        }
        for n in 4..=frontier {
            generation(
                &pool,
                run,
                &stage,
                None,
                n,
                n - 1,
                &format!("independent-{n}"),
                &[],
                &BTreeMap::from([("stage_note", format!("snapshot {n}"))]),
            )
            .await?;
        }
        let manifest = json!({"branch":"main","commit_sha":"012345","remote":"origin"}).to_string();
        let push = json!({"branch":"main","commit_sha":"012345","status":"success"}).to_string();
        let first = SideEffectId::new();
        let partner = SideEffectId::new();
        let mut input_hashes = BTreeMap::from([
            (inputs[0], sha256_hex(proposal.as_bytes())),
            (inputs[1], sha256_hex(review.as_bytes())),
        ]);
        for name in &additional_names {
            input_hashes.insert(name, sha256_hex(proposal.as_bytes()));
        }
        for (id, kind, name, target, request, body, accepted) in [
            (
                &first,
                "git_commit",
                "release_manifest",
                format!("git_commit://{run}/main"),
                json!(["root", "main", "message", null]),
                &manifest,
                None,
            ),
            (
                &partner,
                "git_push",
                "git_push_receipt",
                "refs/heads/main".into(),
                json!({"manifest_effect_id":first}),
                &push,
                Some(4),
            ),
        ]
        .into_iter()
        .take(if published { 2 } else { 1 })
        {
            let hash = sha256_hex(&serde_json::to_vec(&(&request, &input_hashes))?);
            let expected = json!({"schema_version":"forge_release_effect_v1","output_name":name,"request":request});
            let observed = json!({"schema_version":"forge_release_effect_v1","run_id":run,"stage_execution_id":stage,"agent_execution_id":agent,"effect_id":id,"effect_kind":kind,"fingerprint":hash,"output_name":name,"content":body,"sha256":sha256_hex(body.as_bytes()),"accepted_generation":accepted});
            sqlx::query("INSERT INTO side_effects(id,run_id,stage_execution_id,agent_execution_id,effect_kind,target_key,idempotency_key,request_fingerprint,status,expected_evidence_json,observed_evidence_summary_json,created_at,updated_at) VALUES(?,?,?,?,?,?,?,?,'settled',?,?,?,?)")
                .bind(id.as_ref()).bind(run.to_string()).bind(&stage).bind(&agent).bind(kind).bind(target).bind(format!("historical-{kind}")).bind(hash).bind(expected.to_string()).bind(observed.to_string()).bind(&now).bind(&now).execute(&pool).await?;
        }
        if published {
            generation(
                &pool,
                run,
                &stage,
                Some(&agent),
                4,
                3,
                &format!("release:{partner}"),
                &inputs,
                &BTreeMap::from([
                    ("release_manifest", manifest.clone()),
                    ("git_push_receipt", push.clone()),
                ]),
            )
            .await?;
        }
        pool.close().await;
        let pool = create_pool(&format!("sqlite://{}", path.display())).await?;
        db::writer::register_shared_writer(
            &pool,
            Arc::new(db::writer::DbWriter::new(pool.clone())),
        )
        .await?;
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT count(*) FROM review_storage_acceptances")
                .fetch_one(&pool)
                .await?,
            0
        );
        if lost_rewrite {
            sqlx::query("DELETE FROM workflow_output_versions WHERE run_id=? AND name='approved_proposal' AND generation=3").bind(run.to_string()).execute(&pool).await?;
        }
        if history == LostOmission {
            sqlx::query("DELETE FROM workflow_output_absences WHERE run_id=? AND generation=3 AND name='approved_proposal'").bind(run.to_string()).execute(&pool).await?;
        }
        if matches!(
            history,
            Backfilled | BackfilledLostRewrite | ContradictoryAcceptance
        ) {
            db::review_storage::legacy::backfill(&pool, run).await?;
        }
        if history == ContradictoryAcceptance {
            sqlx::query("UPDATE review_storage_acceptances SET request_hash=printf('%064x',0) WHERE run_id=? AND generation=3").bind(run.to_string()).execute(&pool).await?;
        }
        let plan:Vec<(i64,i64,i64,String)>=sqlx::query_as("EXPLAIN QUERY PLAN SELECT name,sha256 FROM workflow_output_versions WHERE run_id=? AND generation=?")
            .bind(run.to_string()).bind(3).fetch_all(&pool).await?;
        assert!(plan.iter().any(|r| r
            .3
            .contains("COVERING INDEX workflow_output_generation_hashes")
            && r.3.contains("generation=?")));
        if extra > 0 {
            let effect = side_effects::find_by_id(&pool, &first).await?.unwrap();
            let shallow = source_steps(&pool, &effect, inputs.len()).await?;
            add_unrelated_history(&pool, run, &stage, frontier + 1).await?;
            let deep = source_steps(&pool, &effect, inputs.len()).await?;
            assert!(
                deep < shallow + 500,
                "same-run unrelated history increased {shallow} to {deep}"
            );
            eprintln!("pre116 original inputs={} intervening={} VM baseline={shallow}, with 5000 unrelated claims and versions={deep}", inputs.len(),frontier-1);
            measurements.push(deep);
        }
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
        let principal = Principal::new("historical-reader", PrincipalClass::Operator);
        let mut checks = vec![(
            json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"effects.inspect","arguments":{"effect_id":first}}}),
            manifest.as_str(),
        )];
        if published {
            for (name, content) in [("release_manifest", &manifest), ("git_push_receipt", &push)] {
                checks.push((json!({"jsonrpc":"2.0","id":1,"method":"resources/read","params":{"uri":format!("chainworks://runs/{run}/workflow-outputs/4/{name}")}}),content.as_str()));
            }
        }
        for (request, body) in checks {
            let inspect = request["method"] == "tools/call";
            let response = server
                .handle_request(serde_json::from_value(request)?, &principal)
                .await;
            if held {
                assert!(response.result.is_none(), "must hold {history:?}");
                continue;
            }
            assert!(
                response.error.is_none(),
                "healthy pre116 native history must remain readable: {:?}",
                response.error
            );
            let payload = response.result.unwrap();
            if inspect {
                let v: Value =
                    serde_json::from_str(payload["content"][0]["text"].as_str().unwrap())?;
                let v: Value =
                    serde_json::from_str(v["observed_evidence_summary"].as_str().unwrap())?;
                assert!(v["accepted_generation"].is_null());
                assert_eq!(v["content"], body);
            } else {
                let v: Value =
                    serde_json::from_str(payload["contents"][0]["text"].as_str().unwrap())?;
                assert_eq!(v["content"], body);
            }
        }
        if !held {
            let pinned:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM review_source_release_admissions a,json_each(a.sources_json) s WHERE a.run_id=? AND s.value->>'$.source.name'='approved_proposal' AND s.value->>'$.source.producing_generation'=1 AND s.value->>'$.source.source_sha256'=?)")
                .bind(run.to_string()).bind(&input_hashes[inputs[0]]).fetch_one(&pool).await?;
            assert!(pinned);
        }
    }
    assert!(
        measurements[1] < measurements[0] * 4,
        "overlapping source intervals repeated the history walk: {measurements:?}"
    );
    Ok(())
}

async fn source_steps(
    pool: &sqlx::SqlitePool,
    effect: &SideEffect,
    expected: usize,
) -> Result<usize> {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let mut conn = pool.acquire().await?;
    let count = Arc::new(AtomicUsize::new(0));
    let steps = count.clone();
    conn.lock_handle().await?.set_progress_handler(1, move || {
        steps.fetch_add(1, Ordering::Relaxed);
        true
    });
    let roots = db::repos::native_release_sources::first_step_sources(&mut conn, effect).await?;
    conn.lock_handle().await?.remove_progress_handler();
    assert_eq!(roots.len(), expected);
    Ok(count.load(Ordering::Relaxed))
}

async fn add_unrelated_history(
    pool: &sqlx::SqlitePool,
    run: RunId,
    stage: &str,
    generation: i64,
) -> Result<()> {
    let count = 5000;
    let agent = domain::ids::AgentExecutionId::new().to_string();
    let mut tx = pool.begin().await?;
    sqlx::query("INSERT INTO agent_executions(id,stage_execution_id,owner_id,agent_id,provider,status,started_at) VALUES(?,?,?,'other_agent','test','completed','2024-01-01T10:00:00Z')").bind(&agent).bind(stage).bind(stage).execute(&mut *tx).await?;
    sqlx::query("WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<?1)
        INSERT INTO artifact_source_generation_claims(run_id,stage_execution_id,owner_id,agent_execution_id,source_work_item_id,created_at,updated_at)
        SELECT ?2,?3,?3,?4,'unrelated-'||i,'now','now' FROM n").bind(count).bind(run.to_string()).bind(stage).bind(agent).execute(&mut *tx).await?;
    let hash = sha256_hex(b"unrelated");
    let outputs: BTreeMap<_, _> = (1..=count)
        .map(|i| (format!("unrelated_{i}"), hash.as_str()))
        .collect();
    let digest = sha256_hex(&serde_json::to_vec(&(
        run,
        stage,
        Option::<String>::None,
        generation - 1,
        BTreeSet::<String>::new(),
        outputs,
    ))?);
    sqlx::query("INSERT INTO workflow_output_generations(run_id,generation,stage_execution_id,base_generation,inputs_json,idempotency_key,request_hash,created_at)
        VALUES(?,?,?,?,'[]','unrelated-history',?,'2024-01-01T10:00:00Z')").bind(run.to_string()).bind(generation).bind(stage).bind(generation-1).bind(digest).execute(&mut *tx).await?;
    sqlx::query("INSERT OR IGNORE INTO workflow_output_objects(sha256,size_bytes,inline_body) VALUES(?,9,?)").bind(&hash).bind(b"unrelated".as_slice()).execute(&mut *tx).await?;
    sqlx::query("WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<?1)
        INSERT INTO workflow_output_versions(run_id,generation,name,sha256) SELECT ?2,?3,'unrelated_'||i,?4 FROM n")
        .bind(count).bind(run.to_string()).bind(generation).bind(hash).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(())
}
