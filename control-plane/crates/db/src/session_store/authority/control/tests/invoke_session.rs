use super::*;
use crate::repos::artifact_contracts::{bind_claimed_session, ClaimedSession};
use chrono::Utc;
use domain::artifact_contracts::ArtifactSourceGenerationClaimKey;

async fn active_invocation() -> Result<(Fixture, ArtifactSourceGenerationClaimKey)> {
    let f = Fixture::new().await?;
    f.command().await?;
    let stage = domain::ids::StageExecutionId::new();
    let agent = domain::ids::AgentExecutionId::new();
    let key = ArtifactSourceGenerationClaimKey {
        run_id: "51edc008-4770-4043-8852-3d30a9e33e21".parse()?,
        owner_kind: domain::mediation::OwnerKind::StageExecution,
        owner_id: stage.to_string(),
        stage_execution_id: Some(stage),
        agent_execution_id: agent,
        source_work_item_id: "claimed".into(),
    };
    let now = Utc::now();
    let mut tx = writer::begin_repository_transaction(
        &f.pool,
        "executor.claim_invoke_agent_work_item_with_start",
    )
    .await?;
    sqlx::query(
        "INSERT INTO stage_executions(id,run_id,stage_id,label,status,started_at)
                 VALUES($1,$2,'invoke','invoke','running',$3)",
    )
    .bind(stage.to_string())
    .bind(key.run_id.to_string())
    .bind(now.to_rfc3339())
    .execute(&mut **tx)
    .await?;
    sqlx::query("INSERT INTO agent_executions(id,stage_execution_id,owner_id,agent_id,provider,status,started_at)
                 VALUES($1,$2,$3,'producer','test','running',$4)")
        .bind(agent.to_string()).bind(stage.to_string()).bind(stage.to_string())
        .bind(now.to_rfc3339()).execute(&mut **tx).await?;
    sqlx::query("INSERT INTO artifact_source_generation_claims(run_id,stage_execution_id,owner_id,agent_execution_id,
        source_work_item_id,claim_state,created_at,updated_at)
        VALUES($1,$2,$2,$3,'claimed','active',$4,$4)")
        .bind(key.run_id.to_string()).bind(stage.to_string()).bind(agent.to_string())
        .bind(now.to_rfc3339()).execute(&mut **tx).await?;
    let payload = serde_json::json!({
        "run_id": key.run_id, "stage_execution_id": stage, "agent_id":"producer",
        "stage_id": "invoke", "p058_claimed": {"agent_execution_id": agent, "artifact_claim_key": &key}, "private": {"nested":[1,"стадия"]},
    });
    sqlx::query("INSERT INTO work_items(id,kind,status,run_id,stage_id,payload_json,created_at,scheduled_at,attempt_count)
        VALUES('claimed','invoke_agent','running',$1,'invoke',$2,$3,$3,2)")
        .bind(key.run_id.to_string()).bind(payload.to_string()).bind(now.to_rfc3339()).execute(&mut **tx).await?;
    let mut facts = domain::agent::AgentExecutionRuntimeFacts::defaults_for(agent, now);
    facts.runtime_preflight_attempt_count = Some(2);
    crate::repos::agent_execution_runtime_facts::upsert_tx(&mut tx, &facts).await?;
    tx.commit().await?;
    Ok((f, key))
}

#[tokio::test]
#[ignore = "isolated PostgreSQL"]
async fn invoke_session_binds_one_active_claim_and_keeps_runtime_observations() -> Result<()> {
    let (mut f, key) = active_invocation().await?;
    let agent = key.agent_execution_id;
    let now = Utc::now();
    let policy = ClaimedSession {
        lineage: "lineage",
        generation: "generation",
        checkpoint: None,
        invocation_owner: "owner",
        disposition: Some("fresh"),
        reset_reason: None,
        reuse_reason: "fresh",
        at: now,
    };
    let mut wrong = key.clone();
    wrong.source_work_item_id = "lost".into();
    assert!(bind_claimed_session(&f.pool, &wrong, None, Some(&policy))
        .await
        .is_err());
    let prior: Option<String> =
        sqlx::query_scalar("SELECT session_generation_id FROM agent_executions WHERE id=$1")
            .bind(agent.to_string())
            .fetch_one(&f.pool)
            .await?;
    assert_eq!(
        prior, None,
        "claim mismatch must roll back the agent binding"
    );
    let mut held = Vec::new();
    for _ in 0..f.pool.options().get_max_connections() {
        held.push(f.pool.acquire().await?);
    }
    tokio::time::timeout(
        std::time::Duration::from_secs(3),
        bind_claimed_session(&f.pool, &key, None, Some(&policy)),
    )
    .await??;
    let stamps:(i64,i64)=sqlx::query_as(
        "SELECT COUNT(*),COUNT(DISTINCT xmin::text) FROM public.publication_guards
         WHERE store_id=$1 AND (
           (relation='control_agent_executions' AND identity=$2 AND facts->>'session_generation_id'='generation'
            AND facts->>'session_lineage_id'='lineage' AND facts->>'session_reuse_disposition'='fresh')
           OR (relation IN ('control_artifact_source_generation_claims','artifact_source_generation_claims')
             AND facts->>'agent_execution_id'=$2 AND facts->>'current_session_generation_id'='generation')
           OR (relation='control_agent_execution_runtime_facts' AND identity=$2
             AND facts->>'runtime_preflight_attempt_count'='2' AND facts->>'session_reuse_reason'='fresh'))")
        .bind(&f.id).bind(agent.to_string()).fetch_one(&f.pg).await?;
    assert_eq!(stamps, (4, 1));
    bind_claimed_session(&f.pool, &key, None, Some(&policy)).await?;
    let replaced = ClaimedSession {
        generation: "other",
        ..policy
    };
    assert!(
        bind_claimed_session(&f.pool, &key, None, Some(&replaced))
            .await
            .is_err(),
        "a stale invocation must not replace the current generation"
    );
    bind_claimed_session(&f.pool, &key, Some("generation"), None).await?;
    let cleared:i64=sqlx::query_scalar("SELECT COUNT(*) FROM public.publication_guards
      WHERE store_id=$1 AND ((relation='control_agent_executions' AND identity=$2 AND facts->>'session_generation_id' IS NULL)
        OR (relation='artifact_source_generation_claims' AND facts->>'agent_execution_id'=$2
        AND facts->>'current_session_generation_id' IS NULL))")
        .bind(&f.id).bind(agent.to_string()).fetch_one(&f.pg).await?;
    assert_eq!(cleared, 2);
    drop(held);
    f.close().await;
    f.pool = connect(&f.url, &f.pg).await?;
    let replay: (Option<String>,String,i64) = sqlx::query_as(
        "SELECT a.session_generation_id,r.session_reuse_reason,r.runtime_preflight_attempt_count
         FROM agent_executions a JOIN agent_execution_runtime_facts r ON r.agent_execution_id=a.id WHERE a.id=$1")
        .bind(agent.to_string()).fetch_one(&f.pool).await?;
    assert_eq!(replay, (None, "fresh".to_string(), 2));
    f.finish().await
}

#[tokio::test]
#[ignore = "isolated PostgreSQL"]
async fn invoke_pin_binds_once_rejects_stale_ownership_and_replays_original_generation(
) -> Result<()> {
    use domain::ids::AgentExecutionId;
    use session_store::pin_workflow_inputs as pin;
    let (mut f, key) = active_invocation().await?;
    let run = key.run_id;
    let agent = key.agent_execution_id;
    let mut held = Vec::new();
    for _ in 0..f.pool.options().get_max_connections() {
        held.push(f.pool.acquire().await?);
    }
    tokio::time::timeout(std::time::Duration::from_secs(3),async {
        assert!(pin(&f.pool,run,"claimed",AgentExecutionId::new()).await.is_err());
        let pair=tokio::try_join!(
            pin(&f.pool,run,"claimed",agent),
            pin(&f.pool,run,"claimed",agent)
        )?;
        assert_eq!(pair,(Some(0),Some(0)));
        let witness = || sqlx::query_scalar::<_,String>("SELECT xmin::text FROM public.work_items
            WHERE store_id=$1 AND run_id=$2 AND id='claimed' AND attempt_count=2
             AND payload_json::jsonb->>'workflow_output_execution'=$3
             AND payload_json::jsonb->>'workflow_output_generation'='0'")
            .bind(&f.id).bind(run.to_string()).bind(agent.to_string()).fetch_one(&f.pg);
        let original=witness().await?;
        sqlx::query("INSERT INTO public.workflow_output_generations
          (store_id,run_id,generation,stage_execution_id,base_generation,inputs_json,idempotency_key,request_hash,created_at)
          VALUES ($1,$2,1,$3,0,'[]','step','hash','2026-03-06T16:54:51Z')")
          .bind(&f.id).bind(run.to_string()).bind(key.owner_id.as_str()).execute(&f.pg).await?;
        assert_eq!(pin(&f.pool,run,"claimed",agent).await?,Some(0));
        assert_eq!(witness().await?,original,"replay must not rewrite a pin");
        sqlx::query("DELETE FROM public.workflow_output_generations WHERE store_id=$1 AND run_id=$2 AND generation=1")
            .bind(&f.id).bind(run.to_string()).execute(&f.pg).await?;
        anyhow::Ok(())
    }).await??;
    drop(held);
    f.close().await;
    f.pool = connect(&f.url, &f.pg).await?;
    let local: String = sqlx::query_scalar(
        "SELECT payload_json FROM work_items WHERE id='claimed' AND attempt_count=2",
    )
    .fetch_one(&f.pool)
    .await?;
    let owner: String = sqlx::query_scalar(
        "SELECT payload_json FROM public.work_items WHERE store_id=$1 AND id='claimed'",
    )
    .bind(&f.id)
    .fetch_one(&f.pg)
    .await?;
    assert_eq!(local, owner);
    let value: serde_json::Value = serde_json::from_str(&owner)?;
    assert_eq!(value["workflow_output_execution"], agent.to_string());
    assert_eq!(value["workflow_output_generation"], 0);
    assert_eq!(value["workflow_data_plane"], "forge_api_v1");
    assert_eq!(value["private"]["nested"][1], "стадия");
    for invalid in [
        serde_json::json!({"p113_input_generation":1}),
        serde_json::json!({"p060_input_record":"unknown"}),
        serde_json::json!({"p117_branch_frontier":null}),
    ] {
        let mut bad = value.clone();
        bad.as_object_mut()
            .unwrap()
            .extend(invalid.as_object().unwrap().clone());
        sqlx::query(
            "UPDATE public.work_items SET payload_json=$2 WHERE store_id=$1 AND id='claimed'",
        )
        .bind(&f.id)
        .bind(bad.to_string())
        .execute(&f.pg)
        .await?;
        assert!(pin(&f.pool, run, "claimed", agent).await.is_err());
    }
    sqlx::query("UPDATE public.work_items SET payload_json=$2 WHERE store_id=$1 AND id='claimed'")
        .bind(&f.id)
        .bind(owner)
        .execute(&f.pg)
        .await?;
    f.finish().await
}

/// The shipped workflows route reviewers dynamically without a review contract,
/// so no assignment exists. Their retry still proves the original selection.
#[tokio::test]
#[ignore = "isolated PostgreSQL"]
async fn invoke_pin_follows_a_reviewer_retry_without_a_review_contract() -> Result<()> {
    check_retry_pin(
        "agent_selection_plan_v1",
        "dynamic_review_producer",
        &[
            ("p060_plan_hash", serde_json::json!("other")),
            // A present assignment always requires its complete verification.
            (
                "reviewer_assignment_ref",
                serde_json::json!({"sha256": "f".repeat(64)}),
            ),
        ],
    )
    .await
}

/// The corpus belongs to the attempt that collected the reviews. A retry of the
/// aggregator reads that corpus again and does not collect a new one.
#[tokio::test]
#[ignore = "isolated PostgreSQL"]
async fn invoke_pin_follows_an_aggregator_retry_to_its_corpus() -> Result<()> {
    check_retry_pin(
        "review_corpus_bundle_v2",
        "aggregate_proposal_reviews",
        &[
            ("task_index", serde_json::json!(1)),
            // The corpus grants nothing to the retry of a reviewer.
            ("p060_binding_id", serde_json::json!("binding")),
        ],
    )
    .await
}

async fn check_retry_pin(
    record: &str,
    task: &str,
    wrong: &[(&str, serde_json::Value)],
) -> Result<()> {
    use session_store::pin_workflow_inputs as pin;
    let (f, key) = active_invocation().await?;
    let (run, agent) = (key.run_id.to_string(), key.agent_execution_id);
    let (selected, failed) = (
        domain::ids::StageExecutionId::new().to_string(),
        domain::ids::AgentExecutionId::new().to_string(),
    );
    let now = Utc::now().to_rfc3339();
    let mut selection = serde_json::json!({
        "run_id": run, "agent_id": "producer", "stage_id": "invoke",
        "task_name": task, "task_index": 0, "p060_input_generation": 1,
        "p060_input_record": record, "prompt": "Review the pinned proposal.",
    });
    if record == "agent_selection_plan_v1" {
        selection["p060_plan_hash"] = "plan".into();
        selection["p060_binding_id"] = "binding".into();
    }
    let mut origin = selection.clone();
    origin["stage_execution_id"] = serde_json::json!(selected);
    let mut tx = writer::begin_repository_transaction(&f.pool, "command.RetryStage").await?;
    sqlx::query(
        "INSERT INTO stage_executions(id,run_id,stage_id,label,status,started_at)
                 VALUES($1,$2,'invoke','invoke','failed',$3)",
    )
    .bind(&selected)
    .bind(&run)
    .bind(&now)
    .execute(&mut **tx)
    .await?;
    sqlx::query("INSERT INTO agent_executions(id,stage_execution_id,owner_id,agent_id,provider,status,started_at)
                 VALUES($1,$2,$2,'producer','test','failed',$3)")
        .bind(&failed).bind(&selected).bind(&now).execute(&mut **tx).await?;
    sqlx::query("INSERT INTO artifact_source_generation_claims(run_id,stage_execution_id,owner_id,agent_execution_id,
        source_work_item_id,claim_state,created_at,updated_at) VALUES($1,$2,$2,$3,'origin','closed',$4,$4)")
        .bind(&run).bind(&selected).bind(&failed).bind(&now).execute(&mut **tx).await?;
    sqlx::query("INSERT INTO work_items(id,kind,status,run_id,stage_id,payload_json,created_at,scheduled_at,attempt_count)
        VALUES('origin','invoke_agent','failed',$1,'invoke',$2,$3,$3,1)")
        .bind(&run).bind(origin.to_string()).bind(&now).execute(&mut **tx).await?;
    sqlx::query("INSERT INTO retry_stage_execution_authorities(id,run_id,stage_id,target_stage_execution_id,entry_kind,
        source_invoke_work_item_id,source_agent_execution_id,authority_state,created_at,updated_at)
        VALUES('authority',$1,'invoke',$2,'targeted_agent_retry','claimed',$3,'active',$4,$4)")
        .bind(&run).bind(&key.owner_id).bind(&failed).bind(&now).execute(&mut **tx).await?;
    tx.commit().await?;
    sqlx::query("INSERT INTO public.workflow_output_generations
        (store_id,run_id,generation,stage_execution_id,base_generation,inputs_json,idempotency_key,request_hash,created_at)
        VALUES ($1,$2,1,$3,0,'[]','selection','hash',$4)")
        .bind(&f.id).bind(&run).bind(&selected).bind(&now).execute(&f.pg).await?;
    sqlx::query(
        "INSERT INTO public.workflow_output_versions(store_id,run_id,generation,name,sha256)
        VALUES ($1,$2,1,$4,$3)",
    )
    .bind(&f.id)
    .bind(&run)
    .bind(crate::evidence_spool::sha256_hex(b"{}"))
    .bind(record)
    .execute(&f.pg)
    .await?;
    let claimed: String = sqlx::query_scalar(
        "SELECT payload_json FROM public.work_items WHERE store_id=$1 AND id='claimed'",
    )
    .bind(&f.id)
    .fetch_one(&f.pg)
    .await?;
    let mut retry: serde_json::Value = serde_json::from_str(&claimed)?;
    retry
        .as_object_mut()
        .unwrap()
        .extend(selection.as_object().unwrap().clone());
    retry["targeted_retry"] = serde_json::json!({
        "source_work_item_id": "origin", "source_stage_execution_id": selected,
        "source_agent_execution_id": failed, "retry_authority_id": "authority",
    });
    let store = async |payload: &serde_json::Value| {
        sqlx::query(
            "UPDATE public.work_items SET payload_json=$2 WHERE store_id=$1 AND id='claimed'",
        )
        .bind(&f.id)
        .bind(payload.to_string())
        .execute(&f.pg)
        .await
        .map(|_| ())
    };
    let contract = async |version: serde_json::Value| {
        sqlx::query("UPDATE public.publication_guards SET facts=facts||jsonb_build_object('context_version',$3::jsonb)
            WHERE store_id=$1 AND relation='runs' AND identity=$2")
            .bind(&f.id).bind(&run).bind(version).execute(&f.pg).await.map(|_| ())
    };
    // Neither an unrelated task nor a missing lineage can borrow the record.
    let common = [
        ("task_name", serde_json::json!("dynamic_review_other")),
        (
            "targeted_retry",
            serde_json::json!({
                "source_work_item_id": "origin", "source_stage_execution_id": selected,
                "source_agent_execution_id": failed, "retry_authority_id": "unknown",
            }),
        ),
    ];
    for (field, value) in common.iter().chain(wrong).cloned() {
        let mut wrong = retry.clone();
        wrong[field] = value;
        store(&wrong).await?;
        assert!(
            pin(&f.pool, key.run_id, "claimed", agent).await.is_err(),
            "{field}"
        );
    }
    store(&retry).await?;
    contract(serde_json::json!("v1")).await?;
    assert!(
        pin(&f.pool, key.run_id, "claimed", agent).await.is_err(),
        "a run with the review contract never borrows without its assignment"
    );
    contract(serde_json::Value::Null).await?;
    assert_eq!(pin(&f.pool, key.run_id, "claimed", agent).await?, Some(1));
    f.finish().await
}

#[tokio::test]
#[ignore = "isolated PostgreSQL"]
async fn invoke_retry_preserves_attempt_fences_and_backoff_without_local_writer() -> Result<()> {
    use crate::repos::work_items::requeue_attempt_after_transient_persistence_contention as retry;
    use domain::ids::AgentExecutionId;
    let (mut f, key) = active_invocation().await?;
    let now = Utc::now();
    let mut held = Vec::new();
    for _ in 0..f.pool.options().get_max_connections() {
        held.push(f.pool.acquire().await?);
    }
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        let attempt = Some(key.agent_execution_id);
        assert!(!retry(&f.pool, "claimed", now, "old", Some(AgentExecutionId::new())).await?);
        sqlx::query("UPDATE public.publication_guards SET facts=facts || '{\"status\":\"cancelled\"}'::jsonb
            WHERE store_id=$1 AND relation='agent_executions' AND identity=$2")
            .bind(&f.id).bind(key.agent_execution_id.to_string()).execute(&f.pg).await?;
        assert!(!retry(&f.pool, "claimed", now, "cancelled", attempt).await?);
        sqlx::query("UPDATE public.publication_guards SET facts=facts || '{\"status\":\"running\"}'::jsonb
            WHERE store_id=$1 AND relation='agent_executions' AND identity=$2")
            .bind(&f.id).bind(key.agent_execution_id.to_string()).execute(&f.pg).await?;
        assert!(retry(&f.pool, "claimed", now, "before begin", attempt).await?);
        assert!(!retry(&f.pool, "claimed", now, "twice", attempt).await?);
        anyhow::Ok(())
    }).await??;
    drop(held);
    let at = (now + chrono::Duration::seconds(4)).to_rfc3339();
    let owner: (String, String) = sqlx::query_as(
        "SELECT scheduled_at,last_error FROM public.work_items WHERE store_id=$1 AND id='claimed'
         AND status='pending' AND started_at IS NULL AND failed_at IS NULL AND attempt_count=2",
    )
    .bind(&f.id)
    .fetch_one(&f.pg)
    .await?;
    assert_eq!(
        owner,
        (at, "transient_persistence_contention: before begin".into())
    );
    f.close().await;
    f.pool = connect(&f.url, &f.pg).await?;
    let local: (String, String) = sqlx::query_as(
        "SELECT scheduled_at,last_error FROM work_items WHERE id='claimed' AND status='pending'
         AND started_at IS NULL AND failed_at IS NULL AND attempt_count=2",
    )
    .fetch_one(&f.pool)
    .await?;
    assert_eq!(local, owner);
    f.finish().await
}

#[tokio::test]
#[ignore = "isolated PostgreSQL"]
async fn invoke_provenance_and_actual_observation_do_not_reserve_the_writer() -> Result<()> {
    use crate::repos::agent_executions as agents;
    let (mut f, key) = active_invocation().await?;
    let agent = key.agent_execution_id;
    let mut held = Vec::new();
    for _ in 0..f.pool.options().get_max_connections() {
        held.push(f.pool.acquire().await?);
    }
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        agents::update_mcp_provenance(
            &f.pool,
            agent,
            Some("profile"),
            Some("[\"scope\"]"),
            Some("[]"),
            Some("[]"),
            Some("[\"denied\"]"),
            None,
        )
        .await?;
        agents::update_mcp_actual(
            &f.pool,
            agent,
            Some("[]"),
            Some("[]"),
            Some("{\"status\":\"ok\"}"),
            Some(12),
        )
        .await?;
        let owner: (String, String, i64) = sqlx::query_as(
            "SELECT facts->>'backend_profile_id',facts->>'denied_mcp_extensions_json',
              (facts->>'mcp_session_startup_latency_ms')::bigint FROM public.publication_guards
             WHERE store_id=$1 AND relation='control_agent_executions' AND identity=$2",
        )
        .bind(&f.id)
        .bind(agent.to_string())
        .fetch_one(&f.pg)
        .await?;
        assert_eq!(owner, ("profile".into(), "[\"denied\"]".into(), 12));
        anyhow::Ok(())
    })
    .await??;
    drop(held);
    f.close().await;
    f.pool = connect(&f.url, &f.pg).await?;
    let local:(String,String,i64)=sqlx::query_as(
        "SELECT requested_mcp_extensions_json,actual_mcp_observation_json,mcp_session_startup_latency_ms
         FROM agent_executions WHERE id=$1")
        .bind(agent.to_string()).fetch_one(&f.pool).await?;
    assert_eq!(
        local,
        ("[\"scope\"]".into(), "{\"status\":\"ok\"}".into(), 12)
    );
    f.finish().await
}

#[tokio::test]
#[ignore = "isolated PostgreSQL"]
async fn invoke_discovery_override_is_consumed_once_for_exact_attempt_on_owner() -> Result<()> {
    use crate::repos::legacy_discovery_overrides::consume_pending_for_stage as consume;
    let (mut f, key) = active_invocation().await?;
    let stage = key.stage_execution_id.unwrap();
    let run = key.run_id;
    let mut tx = writer::begin_repository_transaction(&f.pool, "command.ResolveApproval").await?;
    sqlx::query("INSERT INTO legacy_discovery_overrides
        (override_id,run_id,stage_id,workflow_id,target_stage_execution_id,target_attempt_number,
        actor_id,reason,created_at,expires_at_attempt,requested_policy,from_policy,approval_source,idempotency_key,
        status,journal_id) VALUES('once',$1,'invoke','wf',$2,1,'operator','test',$3,1,'workflow_opt_in',
        'disabled','operator','one-use','pending','51edc008-4770-4043-8852-3d30a9e33e23')")
        .bind(run.to_string()).bind(stage.to_string()).bind(Utc::now().to_rfc3339()).execute(&mut **tx).await?;
    tx.commit().await?;
    let mut held = Vec::new();
    for _ in 0..f.pool.options().get_max_connections() {
        held.push(f.pool.acquire().await?);
    }
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        assert!(consume(&f.pool, run, "invoke", stage, 2).await?.is_none());
        assert!(consume(&f.pool, run, "foreign", stage, 1).await?.is_none());
        let (a, b) = tokio::join!(
            consume(&f.pool, run, "invoke", stage, 1),
            consume(&f.pool, run, "invoke", stage, 1)
        );
        let wins: Vec<_> = [a?, b?].into_iter().flatten().collect();
        assert_eq!(wins.len(), 1);
        assert!(wins[0].requested_policy.allows_broad_discovery());
        assert!(wins[0].consumed_at.is_some());
        assert!(consume(&f.pool, run, "invoke", stage, 1).await?.is_none());
        anyhow::Ok(())
    })
    .await??;
    drop(held);
    f.close().await;
    f.pool = connect(&f.url, &f.pg).await?;
    let status:String=sqlx::query_scalar(
        "SELECT status FROM legacy_discovery_overrides WHERE override_id='once' AND consumed_at IS NOT NULL")
        .fetch_one(&f.pool).await?;
    assert_eq!(status, "consumed");
    f.finish().await
}

#[tokio::test]
#[ignore = "isolated PostgreSQL"]
async fn invoke_session_retry_uses_the_durable_policy_generation() -> Result<()> {
    use crate::repos::work_items::requeue_attempt_after_transient_persistence_contention as retry;
    let (mut f, key) = active_invocation().await?;
    let old = ClaimedSession {
        lineage: "lineage",
        generation: "preclaim",
        checkpoint: None,
        invocation_owner: "owner",
        disposition: Some("fresh"),
        reset_reason: None,
        reuse_reason: "fresh",
        at: Utc::now(),
    };
    let current = ClaimedSession {
        generation: "provider",
        ..old
    };
    let mut held = Vec::new();
    for _ in 0..f.pool.options().get_max_connections() {
        held.push(f.pool.acquire().await?);
    }
    bind_claimed_session(&f.pool, &key, None, Some(&old)).await?;
    bind_claimed_session(&f.pool, &key, Some("preclaim"), Some(&current)).await?;
    let (payload, atomic): (String, bool) = sqlx::query_as(
        "SELECT w.payload_json,w.xmin=c.xmin AND c.xmin=a.xmin FROM public.work_items w
           JOIN public.publication_guards c ON c.store_id=w.store_id AND c.relation='artifact_source_generation_claims'
             AND c.facts->>'source_work_item_id'=w.id AND c.facts->>'current_session_generation_id'='provider'
           JOIN public.publication_guards a ON a.store_id=w.store_id AND a.relation='control_agent_executions'
             AND a.identity=c.facts->>'agent_execution_id' AND a.facts->>'session_generation_id'='provider'
          WHERE w.store_id=$1 AND w.id='claimed'")
        .bind(&f.id).fetch_one(&f.pg).await?;
    let json: serde_json::Value = serde_json::from_str(&payload)?;
    let claim = &json["p058_claimed"];
    assert_eq!(
        claim["session_policy_decision"]["generation"]["id"],
        "provider"
    );
    assert_eq!(claim["session_generation_id"], "provider");
    assert_eq!(json["private"]["nested"][1], "стадия");
    assert!(atomic);
    let next = ClaimedSession {
        generation: "retry",
        ..current
    };
    assert!(
        bind_claimed_session(&f.pool, &key, Some("preclaim"), Some(&next))
            .await
            .is_err()
    );
    let previous = claim
        .pointer("/session_policy_decision/generation/id")
        .unwrap()
        .as_str();
    bind_claimed_session(&f.pool, &key, previous, Some(&next)).await?;
    assert!(
        retry(
            &f.pool,
            "claimed",
            Utc::now(),
            "before begin",
            Some(key.agent_execution_id)
        )
        .await?
    );
    assert!(
        bind_claimed_session(&f.pool, &key, Some("retry"), Some(&old))
            .await
            .is_err()
    );
    drop(held);
    f.close().await;
    f.pool = connect(&f.url, &f.pg).await?;
    let replay: String = sqlx::query_scalar(
        "SELECT payload_json FROM work_items WHERE id='claimed' AND status='pending' AND attempt_count=2")
        .fetch_one(&f.pool).await?;
    let after: serde_json::Value = serde_json::from_str(&replay)?;
    assert_eq!(after["p058_claimed"]["session_generation_id"], "retry");
    assert_eq!(
        after["p058_claimed"]["session_policy_decision"]["generation"]["id"],
        "retry"
    );
    assert_eq!(after["private"], json["private"]);
    f.finish().await
}
