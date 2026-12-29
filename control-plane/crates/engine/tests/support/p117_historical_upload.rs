use super::*;
use db::repos::workflow_outputs;
use serde_json::{json, Value};

#[tokio::test]
async fn versioned_historical_accepted_upload_replays_offline() {
    Box::pin(replay_historical_upload(false, false)).await;
}

#[tokio::test]
async fn versioned_historical_unknown_upload_keeps_its_original_hold() {
    Box::pin(replay_historical_upload(true, false)).await;
}

#[tokio::test]
async fn versioned_historical_private_receiver_unknown_upload_keeps_its_hold() {
    Box::pin(replay_historical_upload(true, true)).await;
}

async fn replay_historical_upload(unknown: bool, opaque: bool) {
    enable_release_side_effects();
    let tmp = tempfile::tempdir().unwrap();
    let url = format!("{}", tmp.path().join("run.db").display());
    let pool = crate::pg_fixture::registered(&url).await.unwrap();
    let (repo, _) = init_release_repo(tmp.path());
    versioned_release_pairs::install_build_fixture(&repo);
    let idea = make_idea(IdeaId::new());
    let id = RunId::new();
    let stage = make_stage(StageExecutionId::new(), id, "state_11_manual_release");
    let mut run = make_run(id, idea.id, &repo, tmp.path().to_str().unwrap());
    configure_release_plan_paths(&mut run);
    let storage = tmp.path().join("receiver");
    let receiver = versioned_release_pairs::p117_receiver::Receiver::start(&storage, unknown);
    let mut config: DeliveryConfiguration =
        serde_json::from_str(run.delivery_configuration_json.as_ref().unwrap()).unwrap();
    config.release_target_id = Some(receiver.target.clone());
    run.delivery_configuration_json = Some(serde_json::to_string(&config).unwrap());
    let executor = versioned_release_pairs::start(&pool, run, &stage, &idea, false).await;
    tokio::time::timeout(std::time::Duration::from_secs(30),async {
        while !sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT 1 FROM side_effects WHERE run_id=$1 AND effect_kind='connect_upload' AND status IN ('settled','needs_reconciliation'))")
            .bind(id.to_string()).fetch_one(&pool).await.unwrap() {
            process_due_item(&executor).await.unwrap();
        }
    }).await.unwrap();
    let (effect,expected,roots,item):(String,String,String,String)=sqlx::query_as("SELECT e.id,e.expected_evidence_json,b.original_inputs_json,w.id FROM side_effects e JOIN native_release_effect_basis b ON b.effect_id=e.id JOIN work_items w ON w.payload_json::jsonb->>'workflow_output_execution'=e.agent_execution_id WHERE e.effect_kind='connect_upload' AND e.run_id=$1")
        .bind(id.to_string()).fetch_one(&pool).await.unwrap();
    let head = workflow_outputs::current_generation(&pool, id)
        .await
        .unwrap();
    let accepted = workflow_outputs::read_at(&pool, id, "delivery_receipt", head)
        .await
        .unwrap()
        .map(|r| r.content);
    assert_eq!(accepted.is_none(), unknown);
    let mut expected: Value = serde_json::from_str(&expected).unwrap();
    let request = &expected["request"];
    if opaque {
        config.release_target_id = Some("private-receiver".into());
    }
    expected["request"] = json!([
        request["commit"],
        request["sha256"],
        config.release_target_id,
        config.release_mode
    ]);
    let roots: Vec<domain::review_context::SourceReference> = serde_json::from_str(&roots).unwrap();
    let hashes: std::collections::BTreeMap<_, _> =
        roots.iter().map(|r| (&r.name, &r.source_sha256)).collect();
    let fingerprint = db::evidence_spool::sha256_hex(
        &serde_json::to_vec(&(&expected["request"], hashes)).unwrap(),
    );
    let mut tx = pool.begin().await.unwrap();
    if opaque {
        let target = format!(
            "connect://sandbox:private-receiver:{}",
            expected["request"][1].as_str().unwrap()
        );
        let key = format!(
            "forge-release-v1:{}",
            db::evidence_spool::sha256_hex(
                &serde_json::to_vec(&(
                    id,
                    &stage.stage_id,
                    domain::side_effect::EffectKind::ConnectUpload,
                    &target
                ))
                .unwrap()
            )
        );
        sqlx::query("UPDATE side_effects SET target_key=$1,idempotency_key=$2 WHERE id=$3")
            .bind(target)
            .bind(key)
            .bind(&effect)
            .execute(&mut *tx)
            .await
            .unwrap();
        sqlx::query("UPDATE runs SET delivery_configuration_json=$1 WHERE id=$2")
            .bind(serde_json::to_string(&config).unwrap())
            .bind(id.to_string())
            .execute(&mut *tx)
            .await
            .unwrap();
    }
    sqlx::query("UPDATE side_effects SET expected_evidence_json=$1, request_fingerprint=$2, observed_evidence_summary_json=(observed_evidence_summary_json::jsonb||jsonb_build_object('fingerprint',$3::text))::text WHERE id=$4")
        .bind(expected.to_string()).bind(&fingerprint).bind(&fingerprint).bind(&effect).execute(&mut *tx).await.unwrap();
    // A pre-138 dispatch has no template. Restore that historical fact only
    // in the test store, leaving the shared PostgreSQL schema intact.
    let restored = sqlx::query(
        "UPDATE public.publication_guards SET facts = facts - 'delivery_template_json'
         WHERE store_id = current_setting('chainworks.store_id')
           AND relation = 'control_native_release_effect_basis' AND facts->>'effect_id' = $1",
    )
    .bind(&effect)
    .execute(&mut *tx)
    .await
    .unwrap();
    assert_eq!(restored.rows_affected(), 1);
    tx.commit().await.unwrap();
    drop(receiver);
    drop(executor);
    pool.close().await;
    let pool = crate::pg_fixture::registered(&url).await.unwrap();
    let template: Option<String> = sqlx::query_scalar(
        "SELECT delivery_template_json FROM native_release_effect_basis WHERE effect_id=$1",
    )
    .bind(&effect)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(template.is_none());
    let executor = versioned_release_pairs::restart(&pool);
    let replay_item = if unknown {
        sqlx::query("UPDATE work_items SET status='pending',scheduled_at='2000-01-01T00:00:00Z' WHERE id=$1 AND status='running'")
            .bind(&item).execute(&pool).await.unwrap();
        item
    } else {
        // A new release attempt may consume the retained effect on the same logical stage.
        let mut again = make_stage(StageExecutionId::new(), id, &stage.stage_id);
        again.attempt_number = 2;
        stages::insert(&pool, &again).await.unwrap();
        WorkQueue::new(pool.clone()).enqueue(db::work_item::WorkItemKind::InvokeAgent,Some(id),Some(stage.stage_id.clone()),json!({
            "run_id":id,"stage_id":stage.stage_id,"stage_execution_id":again.id,"agent_id":"build_archive_and_push_connect",
            "task_name":"build_archive_and_push_connect","task_inputs":["release_manifest","git_push_receipt"],
            "task_outputs":["release_bundle_manifest","connect_upload_receipt"],"task_index":0,"total_tasks":1,"provider":"claude","model":"test","effort":"low","session_reuse_scope":null
        })).await.unwrap();
        sqlx::query_scalar(
            "SELECT id FROM work_items WHERE run_id=$1 AND payload_json::jsonb->>'stage_execution_id'=$2",
        )
        .bind(id.to_string())
        .bind(again.id.to_string())
        .fetch_one(&pool)
        .await
        .unwrap()
    };
    sqlx::query("UPDATE work_items SET scheduled_at='2000-01-01T00:00:00Z' WHERE id=$1")
        .bind(&replay_item)
        .execute(&pool)
        .await
        .unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        while sqlx::query_scalar::<_, String>("SELECT status FROM work_items WHERE id=$1")
            .bind(&replay_item)
            .fetch_one(&pool)
            .await
            .unwrap()
            == "pending"
        {
            process_due_item(&executor)
                .await
                .expect("historical accepted pair must replay offline");
        }
    })
    .await
    .unwrap();
    let status: String = sqlx::query_scalar("SELECT status FROM work_items WHERE id=$1")
        .bind(&replay_item)
        .fetch_one(&pool)
        .await
        .unwrap();
    let reason: Option<String> =
        sqlx::query_scalar("SELECT last_error FROM work_items WHERE id=$1")
            .bind(&replay_item)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(
        status,
        if unknown { "running" } else { "completed" },
        "work failure {reason:?}"
    );
    let holds: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM workflow_native_release_holds WHERE run_id=$1")
            .bind(id.to_string())
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(holds, i64::from(unknown));
    assert_eq!(
        workflow_outputs::current_generation(&pool, id)
            .await
            .unwrap(),
        head
    );
    assert_eq!(
        workflow_outputs::read_at(&pool, id, "delivery_receipt", head)
            .await
            .unwrap()
            .map(|r| r.content),
        accepted
    );
    let effects: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM side_effects WHERE run_id=$1")
        .bind(id.to_string())
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(effects, 4);
    let observed = versioned_release_pairs::p117_receiver::journal(&storage);
    let counts = (observed.requests, observed.uploads.len());
    assert_eq!(counts, (1, 1));
}

#[tokio::test]
async fn versioned_historical_private_receiver_replays_the_december_9_release_bytes() {
    replay_december(None).await;
}

#[tokio::test]
async fn versioned_replay_rejects_republished_identical_git_or_connect_inputs() {
    for changed in ["git_source", "connect_source"] {
        replay_december(Some(changed)).await;
    }
}

/// A retried stage reuses its settled steps under its own approval, never without one.
#[tokio::test]
async fn versioned_replay_requires_an_approval_for_the_retried_attempt() {
    for attempt in ["approved_retry", "unapproved_retry"] {
        replay_december(Some(attempt)).await;
    }
}

async fn replay_december(change: Option<&str>) {
    // Restore only the release records from the retained schema-109 trial.
    // The operator's checkout and the receiver are not required for replay.
    enable_release_side_effects();
    let tmp = tempfile::tempdir().unwrap();
    let url = format!("{}", tmp.path().join("archive.db").display());
    let pool = crate::pg_fixture::registered(&url).await.unwrap();
    crate::pg_fixture::require_postgres(&pool).await.unwrap();
    let id: RunId = "5402ddf2-3464-4d6e-a53e-2128d5107fc1".parse().unwrap();
    let stage_id = "state_11_manual_release";
    let mut original_stage = make_stage(
        "14a937ef-6e87-41df-9d6a-9a719cf81cb4".parse().unwrap(),
        id,
        stage_id,
    );
    original_stage.stage_type = Some("manual_gate".into());
    let mut idea = make_idea(IdeaId::new());
    idea.title = "controlled-release".into();
    let scratch = tmp.path().to_str().unwrap();
    let mut run = make_run(id, idea.id, scratch, scratch);
    run.base_revision = Some("f3b0e67b500963c13cc6a743d3b2c9b1dafbfcfc".into());
    configure_release_plan_paths(&mut run);
    let plan = workflow::compiler::compile(
        run.workflow_yaml_path.as_deref().unwrap(),
        run.agent_catalog_yaml_path.as_deref().unwrap(),
    )
    .unwrap();
    assert!(plan.versioned_outputs);
    run.workflow_snapshot_json = Some(plan.workflow_snapshot_json);
    run.workflow_snapshot_hash = Some(plan.workflow_snapshot_hash);
    run.catalog_snapshot_json = Some(plan.catalog_snapshot_json);
    run.catalog_snapshot_hash = Some(plan.catalog_snapshot_hash);
    run.current_state = Some(stage_id.into());
    ideas::insert(&pool, &idea).await.unwrap();
    runs::insert(&pool, &run).await.unwrap();
    stages::insert(&pool, &original_stage).await.unwrap();
    import_retained_release(&pool, id).await.unwrap();
    let delivery:String=sqlx::query_scalar("SELECT convert_from(o.inline_body,'UTF8') FROM workflow_output_versions v JOIN workflow_output_objects o USING(sha256) WHERE v.name='delivery_receipt' AND v.generation=5")
        .fetch_one(&pool).await.unwrap();
    let body: Value = serde_json::from_str(&delivery).unwrap();
    assert_eq!(
        body["delivery_config"]["release_target_id"],
        "private-receiver"
    );
    assert_eq!(
        body["rollout_contract_readback"]["adoption_metric"]["status"],
        "not_green"
    );
    sqlx::query(
        "UPDATE runs SET target_branch=$1,worktree_root=$2,delivery_configuration_json=$3 WHERE id=$4",
    )
    .bind(body["delivery_config"]["target_branch"].as_str())
    .bind(body["worktree_root"].as_str())
    .bind(body["delivery_config"].to_string())
    .bind(id.to_string())
    .execute(&pool)
    .await
    .unwrap();
    pool.close().await;
    let pool = crate::pg_fixture::registered(&url).await.unwrap();
    let attempt = original_stage;
    let attempts = || {
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM side_effect_attempts").fetch_one(&pool)
    };
    let before = attempts().await.unwrap();
    assert_eq!(before, 4);
    let canonical_receipt: String = sqlx::query_scalar(
        "SELECT a.checksum_sha256 FROM side_effects e
        JOIN side_effect_settlements s ON s.side_effect_id=e.id
        JOIN artifacts a ON a.id=s.receipt_artifact_id AND a.run_id=e.run_id
        WHERE e.run_id=$1 AND e.effect_kind='connect_upload' AND e.status='settled'",
    )
    .bind(id.to_string())
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        canonical_receipt,
        "18993d0623c4f807ac1ee8b86bf582371343c26b351e159a9bfef6dd58ded173"
    );
    let executor = versioned_release_pairs::restart(&pool);
    for (index, task) in plan.states[stage_id].post_approval_tasks.iter().enumerate() {
        let mut current = attempt.id;
        let refusal = matches!(
            (index, change),
            (0, Some("git_source")) | (1, Some("connect_source" | "unapproved_retry"))
        );
        let retried = index == 1 && matches!(change, Some("approved_retry" | "unapproved_retry"));
        if refusal || retried {
            if retried {
                let mut next = make_stage(StageExecutionId::new(), id, stage_id);
                next.stage_type = Some("manual_gate".into());
                next.status = domain::stage::StageStatus::WaitingApproval;
                stages::insert(&pool, &next).await.unwrap();
                if change == Some("approved_retry") {
                    sqlx::query("INSERT INTO approvals(id,run_id,stage_id,decision,requested_at,decided_at) VALUES ($1,$2,$3,'granted',$4,$5)")
                        .bind(uuid::Uuid::new_v4().to_string()).bind(id.to_string()).bind(stage_id)
                        .bind(Utc::now()).bind(Utc::now()).execute(&pool).await.unwrap();
                }
                stages::update_status(&pool, next.id, domain::stage::StageStatus::Running)
                    .await
                    .unwrap();
                current = next.id;
            } else {
                let name = if index == 0 {
                    "approved_proposal"
                } else {
                    "git_push_receipt"
                };
                let original = workflow_outputs::read_at(&pool, id, name, 5)
                    .await
                    .unwrap()
                    .unwrap();
                workflow_outputs::commit(
                    &pool,
                    &workflow_outputs::CommitOutputs {
                        run_id: id,
                        stage_execution_id: &attempt.id.to_string(),
                        agent_execution_id: None,
                        expected_generation: 5,
                        idempotency_key: "identical-but-new",
                        inputs: &[],
                        outputs: &std::collections::BTreeMap::from([(
                            name.into(),
                            original.content,
                        )]),
                    },
                )
                .await
                .unwrap();
            }
        }
        let item = format!("historical-native-{index}");
        WorkQueue::new(pool.clone()).enqueue_with_id(item.clone(), db::work_item::WorkItemKind::InvokeAgent,Some(id),Some(stage_id.into()),json!({
            "run_id":id,"stage_id":stage_id,"stage_execution_id":current,"agent_id":task.agent.agent_id,
            "task_name":task.task_name,"task_inputs":task.inputs,"task_outputs":task.outputs,
            "task_index":index,"total_tasks":2,"provider":"claude","model":"test","effort":"low","session_reuse_scope":null
        })).await.unwrap();
        sqlx::query("UPDATE work_items SET scheduled_at='2000-01-01T00:00:00Z' WHERE id=$1")
            .bind(&item)
            .execute(&pool)
            .await
            .unwrap();
        let outcome = tokio::time::timeout(std::time::Duration::from_secs(10), async {
            loop {
                let processed = process_due_item(&executor).await?;
                let status: String =
                    sqlx::query_scalar("SELECT status FROM work_items WHERE id=$1")
                        .bind(&item)
                        .fetch_one(&pool)
                        .await?;
                if status != "pending" {
                    return anyhow::Ok(processed);
                }
            }
        })
        .await
        .expect("queued stock release task was never claimed");
        if refusal {
            let error =
                outcome.expect_err("changed source or grant cannot complete a new execution");
            assert!(
                format!("{error:#}").contains(if retried {
                    "release approval is unavailable"
                } else {
                    "requires_effect_reconciliation"
                }),
                "{error:#}"
            );
            break;
        }
        outcome.expect("opaque accepted release must replay offline");
        let status: String = sqlx::query_scalar("SELECT status FROM work_items WHERE id=$1")
            .bind(&item)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(status, "completed", "{}", task.task_name);
    }
    assert_eq!(
        attempts().await.unwrap(),
        before,
        "replay must issue no new external attempt"
    );
    assert_eq!(
        workflow_outputs::current_generation(&pool, id)
            .await
            .unwrap(),
        if matches!(change, Some("git_source" | "connect_source")) {
            6
        } else {
            5
        }
    );
    for (name, hash) in [
        (
            "connect_upload_receipt",
            "18993d0623c4f807ac1ee8b86bf582371343c26b351e159a9bfef6dd58ded173",
        ),
        (
            "delivery_receipt",
            "760eaed7a1fc4726a0d3de700bb1d1df4c3250cdbdbf93b715493f57c642b4e4",
        ),
    ] {
        let retained = workflow_outputs::read_at(&pool, id, name, 5)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(retained.generation, 5);
        assert_eq!(
            db::evidence_spool::sha256_hex(retained.content.as_bytes()),
            hash
        );
        if name == "delivery_receipt" {
            assert_eq!(retained.content, delivery);
        }
    }
}

// This archive predates the PostgreSQL acceptance ledger. Import the original
// generations and their receipts atomically, retaining every original request,
// producer, idempotency key and body. Never synthesize a replacement output.
async fn import_retained_release(pool: &sqlx::PgPool, id: RunId) -> anyhow::Result<()> {
    use db::review_storage::{bodies::BodyRef, candidates, routes};
    use std::collections::BTreeMap;

    let mut tx = db::writer::begin_repository_transaction(pool, "workflow_outputs.commit").await?;
    sqlx::raw_sql(include_str!("../fixtures/p117_opaque_release_109.sql"))
        .execute(&mut **tx)
        .await?;
    let route = routes::route_conn(&mut tx, id).await?;
    let generations: Vec<(i64, i64, String, String, String)> = sqlx::query_as(
        "SELECT generation, base_generation, inputs_json, idempotency_key, request_hash
         FROM workflow_output_generations WHERE run_id=$1 ORDER BY generation",
    )
    .bind(id.to_string())
    .fetch_all(&mut **tx)
    .await?;
    anyhow::ensure!(generations.len() == 5, "incomplete retained release");
    let mut latest = BTreeMap::new();
    for (generation, base, raw, key, hash) in generations {
        let inputs: Vec<String> = serde_json::from_str(&raw)?;
        let sources = inputs
            .iter()
            .filter_map(|name| {
                latest
                    .get(name)
                    .cloned()
                    .map(|source| (name.clone(), source))
            })
            .collect();
        let rows: Vec<(String, String, i64, Vec<u8>)> = sqlx::query_as(
            "SELECT v.name, v.sha256, o.size_bytes, o.inline_body FROM workflow_output_versions v
             LEFT JOIN workflow_output_objects o USING(sha256) WHERE v.run_id=$1 AND v.generation=$2")
            .bind(id.to_string()).bind(generation).fetch_all(&mut **tx).await?;
        anyhow::ensure!(!rows.is_empty(), "missing retained outputs");
        let mut outputs = BTreeMap::new();
        for (name, sha256, size_bytes, bytes) in rows {
            anyhow::ensure!(
                size_bytes == bytes.len() as i64
                    && db::evidence_spool::sha256_hex(&bytes) == sha256,
                "retained release body mismatch"
            );
            latest.insert(
                name.clone(),
                candidates::SourceBasis {
                    generation,
                    sha256: sha256.clone(),
                },
            );
            outputs.insert(
                name.clone(),
                BodyRef {
                    access_scope_id: format!("workflow-output:{id}/{name}"),
                    sha256,
                    size_bytes,
                    mime_type: "text/plain; charset=utf-8".into(),
                },
            );
        }
        let manifest = candidates::Manifest {
            schema_version: 1,
            run_id: id.to_string(),
            backend: route.backend.clone(),
            expected_generation: base,
            inputs,
            outputs,
            sources,
            absences: Vec::new(),
            remote_outputs: Default::default(),
            decisions: Default::default(),
        };
        let candidate =
            candidates::local_candidate_tx(&mut tx, &route, manifest, &key, &hash).await?;
        candidates::verify_for_acceptance_tx(&mut tx, &candidate).await?;
        candidates::accept_tx(&mut tx, &candidate, generation).await?;
    }
    tx.commit().await?;
    Ok(())
}
