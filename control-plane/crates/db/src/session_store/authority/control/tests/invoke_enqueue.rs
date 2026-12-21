use super::*;
use crate::{
    repos::work_items,
    work_item::{WorkItem, WorkItemKind, WorkItemStatus},
};
use std::time::Duration;

fn invocation(id: &str) -> WorkItem {
    let at = "2026-03-06T16:54:51.972654321Z".parse().unwrap();
    WorkItem {
        id:id.into(),kind:WorkItemKind::InvokeAgent,
        payload_json:r#"{ "run_id":"51edc008-4770-4043-8852-3d30a9e33e21", "provider":"codex","stage_execution_id":"stage","session_reuse_scope":"run" }"#.into(),
        status:WorkItemStatus::Pending,run_id:Some("51edc008-4770-4043-8852-3d30a9e33e21".parse().unwrap()),
        stage_id:Some("review".into()),created_at:at,scheduled_at:at,attempt_count:0,last_error:None
    }
}

#[tokio::test]
#[ignore = "isolated PostgreSQL"]
async fn invoke_admission_uses_owner_without_local_checkout_and_recovers_exact_bytes() -> Result<()>
{
    let mut f = Fixture::new().await?;
    f.command().await?;
    let mut held = Vec::new();
    for _ in 0..f.pool.options().get_max_connections() {
        held.push(f.pool.acquire().await?);
    }
    let a = invocation("z-first");
    let b = invocation("a-second");
    tokio::time::timeout(Duration::from_secs(3), async {
        tokio::try_join!(
            work_items::enqueue(&f.pool, &a),
            work_items::enqueue(&f.pool, &a)
        )?;
        work_items::enqueue(&f.pool, &b).await?;
        let selected =
            work_items::select_pending_invoke_agents_for_start(&f.pool, a.scheduled_at, 2).await?;
        assert_eq!(selected.len(), 2);
        for (item, expected) in selected.iter().zip([&a, &b]) {
            assert_eq!(
                (&item.id, &item.payload_json),
                (&expected.id, &expected.payload_json)
            );
        }
        let mut wrong = a.clone();
        wrong.payload_json = "{}".into();
        assert!(work_items::enqueue(&f.pool, &wrong).await.is_err());
        let item = work_items::find_by_id(&f.pool, &a.id).await?.unwrap();
        assert_eq!(
            (item.payload_json, item.scheduled_at),
            (a.payload_json.clone(), a.scheduled_at)
        );
        assert_eq!(
            sqlx::query_scalar::<_, Vec<String>>(
                "SELECT ARRAY_AGG(id ORDER BY queue_rowid) FROM public.work_items
             WHERE store_id=$1 AND kind='invoke_agent' AND status='pending'"
            )
            .bind(&f.id)
            .fetch_one(&f.pg)
            .await?,
            vec![a.id.clone(), b.id.clone()]
        );
        // A stage reserves one contiguous range. A conflict with its second
        // member must leave none of the new siblings in the live queue.
        use crate::session_store::authority::native;
        let batch = [invocation("z-third"), invocation("a-fourth")];
        let mut tx = native::begin(&f.pool).await?.unwrap();
        assert!(native::enqueue::insert_stage(
            &mut tx, &[batch[0].clone(), a.clone()], true,
        ).await.is_err());
        tx.rollback().await?;
        assert!(work_items::find_by_id(&f.pool, &batch[0].id).await?.is_none());
        let mut tx = native::begin(&f.pool).await?.unwrap();
        native::enqueue::insert_stage(&mut tx, &batch, true).await?;
        tx.commit(None).await?;
        let rows: Vec<(String, String, i64, String)> = sqlx::query_as(
            "SELECT id, payload_json, queue_rowid, xmin::text FROM public.work_items
             WHERE store_id=$1 AND kind='invoke_agent' AND status='pending' ORDER BY queue_rowid"
        ).bind(&f.id).fetch_all(&f.pg).await?;
        assert_eq!(rows.len(), 4);
        for (row, expected) in rows[2..].iter().zip(&batch) {
            assert_eq!((&row.0, &row.1), (&expected.id, &expected.payload_json));
        }
        assert_eq!(rows[2].2, rows[1].2 + 1);
        assert_eq!(rows[3].2, rows[2].2 + 1);
        assert_eq!(rows[2].3, rows[3].3);
        anyhow::Ok(())
    })
    .await??;
    drop(held);
    f.close().await;
    f.pool = connect(&f.url, &f.pg).await?;
    for id in ["z-third", "a-fourth"] {
        let saved: String = sqlx::query_scalar("SELECT payload_json FROM work_items WHERE id=$1")
            .bind(id).fetch_one(&f.pool).await?;
        assert_eq!(saved, invocation(id).payload_json);
    }
    let mut tx = writer::begin_repository_transaction(&f.pool, "work_items.claim_next").await?;
    let updated = sqlx::query(
        "UPDATE work_items SET status='running',attempt_count=1 WHERE id=$1 AND payload_json=$2",
    )
    .bind(&a.id)
    .bind(&a.payload_json)
    .execute(&mut **tx)
    .await?;
    assert_eq!(updated.rows_affected(), 1);
    tx.commit().await?;
    assert!(work_items::enqueue(&f.pool, &a).await.is_err());
    let claimed = work_items::find_by_id(&f.pool, &a.id).await?.unwrap();
    assert_eq!(
        (claimed.status, claimed.attempt_count),
        (WorkItemStatus::Running, 1)
    );
    assert_eq!(
        work_items::find_by_id(&f.pool, &b.id)
            .await?
            .unwrap()
            .status,
        WorkItemStatus::Pending
    );
    f.finish().await
}

#[tokio::test]
#[ignore = "isolated PostgreSQL"]
async fn invoke_admission_refuses_lost_owner_and_creates_no_local_permit() -> Result<()> {
    let f = Fixture::new().await?;
    f.command().await?;
    let item = invocation("lost-owner");
    sqlx::query("UPDATE public.execution_frontiers SET applied_seq=0 WHERE store_id=$1")
        .bind(&f.id)
        .execute(&f.pg)
        .await?;
    assert!(work_items::enqueue(&f.pool, &item).await.is_err());
    let local: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM work_items WHERE id=$1")
        .bind(&item.id)
        .fetch_one(&f.pool)
        .await?;
    let owner: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM public.work_items WHERE store_id=$1 AND id=$2")
            .bind(&f.id)
            .bind(&item.id)
            .fetch_one(&f.pg)
            .await?;
    assert_eq!((local, owner), (0, 0));
    f.finish().await
}

#[tokio::test]
#[ignore = "isolated PostgreSQL"]
async fn quarantined_owner_refuses_selection_enqueue_and_scheduler_updates() -> Result<()> {
    use crate::repos::scheduler;
    let f = Fixture::new().await?;
    f.command().await?;
    let item = invocation("before");
    work_items::enqueue(&f.pool, &item).await?;
    let counts = || async {
        sqlx::query_as::<_,(i64,i64,i64)>(
            "SELECT (SELECT COUNT(*) FROM public.work_items WHERE store_id=$1),
                    (SELECT COUNT(*) FROM public.scheduler_reports WHERE store_id=$1),
                    (SELECT applied_seq FROM public.execution_frontiers WHERE store_id=$1)")
            .bind(&f.id).fetch_one(&f.pg).await
    };
    sqlx::query(
        "INSERT INTO public.publication_guards(store_id,relation,identity,facts)
          VALUES($1,'review_source_quarantine','q','{}')",
    )
    .bind(&f.id)
    .execute(&f.pg)
    .await?;
    let before = counts().await?;
    let new = invocation("after");
    let mut advance = invocation("wake");
    advance.kind = WorkItemKind::AdvanceRun;
    let attempts = [
        work_items::enqueue(&f.pool, &new).await.is_err(),
        work_items::enqueue(&f.pool, &item).await.is_err(),
        work_items::select_pending_invoke_agents_for_start(&f.pool, item.scheduled_at, 1)
            .await
            .is_err(),
        scheduler::refresh_queue_summaries(&f.pool, &Default::default())
            .await
            .is_err(),
        work_items::enqueue(&f.pool, &advance).await.is_err(),
    ];
    assert_eq!(attempts, [true; 5]);
    let after = counts().await?;
    assert_eq!((after.0, after.1), (before.0, before.1));
    assert!(after.2 <= before.2);
    f.finish().await
}

#[tokio::test]
#[ignore = "isolated PostgreSQL"]
async fn quarantined_owner_rolls_back_coupled_gate_and_wake() -> Result<()> {
    let f = Fixture::new().await?;
    sqlx::query(
        "INSERT INTO public.publication_guards(store_id,relation,identity,facts)
          VALUES($1,'review_source_quarantine','q','{}')",
    )
    .bind(&f.id)
    .execute(&f.pg)
    .await?;
    assert!(f.command().await.is_err());
    assert_eq!(f.remote().await?, (0, 0));
    f.finish().await
}

#[tokio::test]
#[ignore = "isolated PostgreSQL"]
async fn invoke_claim_snapshots_start_and_retries_with_no_local_admission() -> Result<()> {
    use crate::repos::work_items::{
        claim_invoke, requeue_attempt_after_transient_persistence_contention as retry, InvokeStart,
    };
    use domain::agent::{AgentExecution, AgentExecutionRuntimeFacts};
    use domain::ids::{AgentExecutionId, StageExecutionId};
    use serde_json::json;
    let mut f = Fixture::new().await?;
    f.command().await?;
    let mut item = invocation("invoke-preclaim");
    let run = item.run_id.unwrap();
    let stage = StageExecutionId::new();
    let agent = AgentExecutionId::new();
    let now = chrono::Utc::now();
    let mut tx = writer::begin_repository_transaction(
        &f.pool,
        "executor.claim_invoke_agent_work_item_with_start",
    )
    .await?;
    sqlx::query(
        "INSERT INTO stage_executions(id,run_id,stage_id,label,status,started_at)
        VALUES($1,$2,'review','review','running',$3)",
    )
    .bind(stage.to_string())
    .bind(run.to_string())
    .bind(now.to_rfc3339())
    .execute(&mut **tx)
    .await?;
    tx.commit().await?;
    let mut base = json!({
        "run_id":run,"stage_id":"review","stage_execution_id":stage,"agent_id":"author",
        "session_reuse_scope":"run","provider":"codex","extra":{"preserve":"вход"}
    });
    item.payload_json = base.to_string();
    let exec: AgentExecution = serde_json::from_value(json!({
        "id":agent, "stage_execution_id":stage, "owner_kind":"stage_execution","owner_id":stage,
        "agent_id":"author","provider":"codex","status":"running","started_at":now,
        "session_reuse_scope":"run","session_generation_id":"preclaim",
        "session_lineage_id":"preclaim","session_reuse_disposition":"fresh"
    }))?;
    let start = InvokeStart {
        execution: exec,
        facts: AgentExecutionRuntimeFacts::defaults_for(agent, now),
    };
    base["p058_claimed"] = json!({
        "agent_execution_id":agent,"session_generation_id":"preclaim",
        "session_policy_decision":{"generation":{"id":"preclaim"}},
        "artifact_claim_key":{"run_id":run,"stage_execution_id":stage,"owner_kind":"stage_execution",
           "owner_id":stage,"agent_execution_id":agent,"source_work_item_id":item.id}
    });
    let after = base.to_string();
    let mut held = Vec::new();
    for _ in 0..f.pool.options().get_max_connections() {
        held.push(f.pool.acquire().await?);
    }
    tokio::time::timeout(Duration::from_secs(5),async {
        work_items::enqueue(&f.pool,&item).await?;
        let original: String=sqlx::query_scalar("SELECT payload_json FROM public.work_items WHERE store_id=$1 AND id=$2")
            .bind(&f.id).bind(&item.id).fetch_one(&f.pg).await?;
        assert_eq!(original,item.payload_json);
        sqlx::query("UPDATE public.publication_guards SET facts=facts||'{\"cancellation_requested_at\":\"cancelled\"}'::jsonb
            WHERE store_id=$1 AND relation='runs' AND identity=$2")
            .bind(&f.id).bind(run.to_string()).execute(&f.pg).await?;
        assert_eq!(claim_invoke(&f.pool,&item,&after,now,Some(&start)).await?,Some(false));
        sqlx::query("UPDATE public.publication_guards SET facts=facts||'{\"cancellation_requested_at\":null}'::jsonb
            WHERE store_id=$1 AND relation='runs' AND identity=$2")
            .bind(&f.id).bind(run.to_string()).execute(&f.pg).await?;
        let mut stale=item.clone();
        stale.attempt_count+=1;
        assert_eq!(claim_invoke(&f.pool,&stale,&after,now,Some(&start)).await?,Some(false));
        let mut forged=base.clone();
        forged["p058_claimed"]["artifact_claim_key"]["owner_id"]=json!("other");
        assert!(claim_invoke(&f.pool,&item,&forged.to_string(),now,Some(&start)).await.is_err());
        let mut forged=base.clone();
        forged["p113_input_generation"]=json!(7);
        assert!(claim_invoke(&f.pool,&item,&forged.to_string(),now,Some(&start)).await.is_err());
        let results=tokio::try_join!(
            claim_invoke(&f.pool,&item,&after,now,Some(&start)),
            claim_invoke(&f.pool,&item,&after,now,Some(&start))
        )?;
        assert!(matches!(results,(Some(true),Some(false))|(Some(false),Some(true))));
        let rows:(i64,i64)=sqlx::query_as(
            "SELECT count(*),count(*) FILTER(WHERE w.xmin=g.xmin) FROM public.work_items w
             JOIN public.publication_guards g ON g.store_id=w.store_id
             WHERE w.store_id=$1 AND w.id=$2 AND w.status='running' AND w.attempt_count=1
               AND w.payload_json=$3 AND g.relation IN ('agent_executions','control_agent_executions',
               'control_scheduler_agents','control_agent_execution_runtime_facts',
               'artifact_source_generation_claims','control_artifact_source_generation_claims')
               AND (g.identity=$4 OR g.facts->>'agent_execution_id'=$4)")
              .bind(&f.id).bind(&item.id).bind(&after).bind(agent.to_string()).fetch_one(&f.pg).await?;
        assert_eq!(rows,(6,6));
        assert!(retry(&f.pool,&item.id,now,"retry",Some(agent)).await?);
        let pending=work_items::find_by_id(&f.pool,&item.id).await?.unwrap();
        assert_eq!(pending.payload_json,after);
        let due=pending.scheduled_at;
        assert_eq!(claim_invoke(&f.pool,&pending,&after,now,None).await?,Some(false));
        sqlx::query("UPDATE public.publication_guards SET facts=facts||'{\"status\":\"cancelled\"}'::jsonb
            WHERE store_id=$1 AND relation='agent_executions' AND identity=$2")
            .bind(&f.id).bind(agent.to_string()).execute(&f.pg).await?;
        assert_eq!(claim_invoke(&f.pool,&pending,&after,due,None).await?,Some(false));
        sqlx::query("UPDATE public.publication_guards SET facts=facts||'{\"status\":\"running\"}'::jsonb
            WHERE store_id=$1 AND relation='agent_executions' AND identity=$2")
            .bind(&f.id).bind(agent.to_string()).execute(&f.pg).await?;
        assert_eq!(claim_invoke(&f.pool,&pending,&after,due,None).await?,Some(true));
        anyhow::Ok(())
    }).await??;
    drop(held);
    f.close().await;
    f.pool = connect(&f.url, &f.pg).await?;
    let result:(i64,String)=sqlx::query_as(
        "SELECT w.attempt_count,w.payload_json FROM work_items w
          JOIN artifact_source_generation_claims c ON c.source_work_item_id=w.id
          JOIN agent_executions a ON a.id=c.agent_execution_id AND a.session_generation_id=c.current_session_generation_id
          JOIN agent_execution_runtime_facts r ON r.agent_execution_id=a.id
          WHERE w.id=$1 AND w.status='running' AND a.status='running' AND a.id=$2")
        .bind(&item.id).bind(agent.to_string()).fetch_one(&f.pool).await?;
    assert_eq!(result, (2, after));
    f.finish().await
}
