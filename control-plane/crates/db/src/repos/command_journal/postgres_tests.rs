//! The operator-receipts group of the review-storage gate supplies an
//! isolated PostgreSQL database through REVIEW_STORAGE_TEST_DATABASE_URL.
//! Every case creates its own store and releases only that namespace.

use super::*;
use crate::{
    repos::{approvals, command_idempotency as leases, mcp_command_idempotency as mcp, work_items},
    session_store,
    work_item::{WorkItem, WorkItemKind, WorkItemStatus},
    writer,
};
use domain::{approval::ApprovalDecision, ids::IdeaId};
use sqlx::PgPool;
use std::{sync::Arc, time::Duration};

// Enclose the entire replay in one deadline. This allows for the serial
// owner reads while detecting a blocked acquisition from the saturated pool.
const REPLAY_DEADLINE: Duration = Duration::from_secs(5);

struct Fixture {
    _dir: tempfile::TempDir,
    file: String,
    pool: PgPool,
    pg: PgPool,
    store: String,
    run: RunId,
    stage: StageExecutionId,
    approval: ApprovalId,
    journal: String,
    request: String,
    work: String,
}

async fn open(file: &str) -> Result<PgPool> {
    let pool = crate::pg_fixture::registered(file).await?;
    Ok(pool)
}

async fn close(pool: &PgPool) {
    if let Some(writer) = writer::shared_writer_for(pool).await {
        writer.shutdown().await;
    }
    pool.close().await;
}

impl Fixture {
    async fn new() -> Result<Self> {
        let pg = crate::pg_fixture::server().await?;
        crate::review_storage::verify_backend(&pg).await?;
        let dir = tempfile::tempdir()?;
        let file = format!(
            "{}",
            dir.path().join("operator.sqlite").display()
        );
        let pool = open(&file).await?;
        let run = RunId::new();
        let stage = StageExecutionId::new();
        let idea = IdeaId::new();
        let approval = ApprovalId::new();
        let now = Utc::now();
        sqlx::query("INSERT INTO ideas(id,title,body,created_at) VALUES($1,'review','review',$2)")
            .bind(idea.to_string())
            .bind(now.to_rfc3339())
            .execute(&pool)
            .await?;
        sqlx::query("INSERT INTO runs(id,idea_id,status,workflow_id,workflow_title,workspace_root,artifact_root,started_at,current_state)
            VALUES($1,$2,'running','wf','wf','unused','unused',$3,'review')")
            .bind(run.to_string()).bind(idea.to_string()).bind(now.to_rfc3339()).execute(&pool).await?;
        sqlx::query(
            "INSERT INTO stage_executions(id,run_id,stage_id,label,status,started_at)
            VALUES($1,$2,'review','review','waiting_approval',$3)",
        )
        .bind(stage.to_string())
        .bind(run.to_string())
        .bind(now.to_rfc3339())
        .execute(&pool)
        .await?;
        approvals::insert(
            &pool,
            &Approval {
                id: approval,
                run_id: run,
                stage_id: "review".into(),
                decision: ApprovalDecision::Requested,
                requested_at: now,
                decided_at: None,
                comment: None,
                expires_at: None,
            },
        )
        .await?;
        crate::pg_fixture::require_owner(&pool, pg.clone()).await?;
        let store = session_store::get(&pool)
            .context("unbound test store")?
            .id
            .clone();
        Ok(Self {
            _dir: dir,
            file,
            pool,
            pg,
            store,
            run,
            stage,
            approval,
            journal: uuid::Uuid::new_v4().to_string(),
            request: uuid::Uuid::new_v4().to_string(),
            work: uuid::Uuid::new_v4().to_string(),
        })
    }

    fn intent(&self) -> String {
        let terms = std::collections::BTreeMap::from([
            ("approval_id", self.approval.to_string()),
            ("command", "approvals.resolve".to_owned()),
            ("decision", "approve".to_owned()),
        ]);
        crate::evidence_spool::sha256_hex(&serde_json::to_vec(&terms).unwrap())
    }

    async fn decide(&self) -> Result<()> {
        let mut tx =
            writer::begin_repository_transaction(&self.pool, "command.ResolveApproval").await?;
        let now = Utc::now();
        let expires = (now + chrono::Duration::minutes(5)).to_rfc3339();
        ensure!(
            leases::acquire_tx(
                &mut tx,
                "operator",
                &self.request,
                "approvals.resolve",
                &self.intent(),
                1,
                &expires
            )
            .await?
        );
        record_tx(
            &mut tx,
            &self.journal,
            "ResolveApproval",
            &serde_json::json!({"ResolveApproval": {
                "run_id": self.run, "stage_id": "review", "approval_id": self.approval,
                "request_id": self.request, "decision": "approved"
            }}).to_string(),
            Some(&self.run.to_string()),
            now,
            Some("mcp"),
            Some("operator"),
            Some("operator"),
            Some("approvals.resolve"),
            Some("request-transport"),
            Some("agent_operator"),
            None,
            None,
        )
        .await?;
        approvals::resolve_tx(
            &mut tx,
            self.approval,
            ApprovalDecision::Granted,
            now,
            Some("approved".into()),
        )
        .await?;
        sqlx::query("UPDATE stage_executions SET status='completed',completed_at=$1 WHERE id=$2")
            .bind(now.to_rfc3339())
            .bind(self.stage.to_string())
            .execute(&mut **tx)
            .await?;
        work_items::enqueue_coupled(
            &mut tx,
            &WorkItem {
                id: self.work.clone(),
                kind: WorkItemKind::AdvanceRun,
                status: WorkItemStatus::Pending,
                payload_json: serde_json::json!({"run_id":self.run}).to_string(),
                run_id: Some(self.run),
                stage_id: None,
                created_at: now,
                scheduled_at: now,
                attempt_count: 0,
                last_error: None,
            },
        )
        .await?;
        let outcome = serde_json::json!({"journal_id":self.journal,"run_id":self.run,"stage_id":"review",
            "approval_id":self.approval,"request_id":self.request,"decision":"approve","advance_work_item_id":self.work});
        ensure!(
            leases::commit_tx(&mut tx, "operator", &self.request, 1, &outcome.to_string()).await?
        );
        complete_entry_tx(&mut tx, &self.journal, now).await?;
        tx.commit().await
    }

    async fn finish(&self) -> Result<()> {
        close(&self.pool).await;
        let cleanup = if self.pg.is_closed() {
            crate::pg_fixture::server().await?
        } else {
            self.pg.clone()
        };
        let mut tx = cleanup.begin().await?;
        sqlx::query("DELETE FROM public.run_progress WHERE store_id=$1")
            .bind(&self.store)
            .execute(&mut *tx)
            .await?;
        sqlx::query("DELETE FROM public.session_stores WHERE store_id=$1")
            .bind(&self.store)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        cleanup.close().await;
        Ok(())
    }
}

#[tokio::test]
#[ignore = "requires isolated PostgreSQL"]
async fn approval_lease_journal_and_continuation_replay_without_local_connections() -> Result<()> {
    let mut f = Fixture::new().await?;
    assert_eq!(
        pending_approval(&f.pool, f.run, "review")
            .await?
            .unwrap()
            .id,
        f.approval
    );
    f.decide().await?;
    // Equal row counts alone cannot distinguish a split commit. The
    // PostgreSQL insertion transaction must match across all five rows.
    let (rows,commits):(i64,i64)=sqlx::query_as(
        "SELECT COUNT(*),COUNT(DISTINCT tx) FROM (
           SELECT xmin::text AS tx FROM public.publication_guards WHERE store_id=$1 AND
             ((relation='control_approvals' AND identity=$2 AND facts->>'decision'='granted')
             OR (relation='control_stage_executions' AND identity=$3 AND facts->>'status'='completed')
             OR (relation='control_command_journal' AND identity=$4 AND facts->>'result_status'='completed')
             OR (relation='control_command_idempotency' AND facts->>'request_id'=$5 AND facts->>'lease_state'='committed'))
           UNION ALL SELECT xmin::text FROM public.work_items WHERE store_id=$1 AND id=$6 AND kind='advance_run'
         ) owned")
         .bind(&f.store).bind(f.approval.to_string()).bind(f.stage.to_string())
         .bind(&f.journal).bind(&f.request).bind(&f.work).fetch_one(&f.pg).await?;
    assert_eq!((rows, commits), (5, 1));
    let alias = uuid::Uuid::new_v4().to_string();
    leases::insert_alias(
        &f.pool,
        "operator",
        "approvals.resolve",
        &f.intent(),
        &alias,
        &f.request,
    )
    .await?;
    session_store::flush_execution(&f.pool).await?;
    close(&f.pool).await;
    assert!(
        approval(&f.pool, f.approval).await.is_err(),
        "retired store read a decision"
    );
    f.pool = open(&f.file).await?;
    crate::pg_fixture::require_owner(&f.pool, f.pg.clone()).await?;
    // Exhaust the local pool only after restart. A hidden dependency on
    // this file for any receipt lookup would now block the replay.
    let mut held = Vec::new();
    for _ in 0..f.pool.options().get_max_connections() {
        held.push(f.pool.acquire().await?);
    }
    tokio::time::timeout(REPLAY_DEADLINE, async {
        let read = approval(&f.pool, f.approval)
            .await?
            .context("missing approval")?;
        assert_eq!(read.decision, ApprovalDecision::Granted);
        assert_eq!(read.comment.as_deref(), Some("approved"));
        let original = approval_for_request(&f.pool, "operator", &f.request, f.run, "review")
            .await?
            .context("missing request decision")?;
        assert_eq!(original.id, f.approval);
        assert!(
            approval_for_request(&f.pool, "operator", &f.request, f.run, "other")
                .await
                .is_err()
        );
        let alias_row =
            leases::operator_leases(&f.pool, "operator", &alias, "approvals.resolve", &f.intent())
                .await?;
        assert!(alias_row.active.is_none());
        assert_eq!(
            alias_row
                .committed
                .context("missing canonical receipt")?
                .request_id,
            f.request
        );
        leases::insert_alias(
            &f.pool,
            "operator",
            "approvals.resolve",
            &f.intent(),
            &alias,
            &f.request,
        )
        .await?;
        assert!(
            leases::operator_leases(&f.pool, "operator", &alias, "stages.retry", "changed")
                .await
                .is_err()
        );
        let target = retry_target(&f.pool, f.stage)
            .await?
            .context("missing stage")?;
        assert_eq!((target.run_id, target.stage_id), (f.run, "review".into()));
        let rows = leases::operator_leases(
            &f.pool,
            "operator",
            &f.request,
            "approvals.resolve",
            &f.intent(),
        )
        .await?;
        let exact = rows.active.context("missing lease")?;
        assert_eq!(exact.request_id, f.request);
        assert_eq!(
            rows.committed.context("missing intent")?.request_id,
            f.request
        );
        let outcome: serde_json::Value =
            serde_json::from_str(exact.outcome_json.as_deref().context("missing reply")?)?;
        assert_eq!(outcome["advance_work_item_id"], f.work);
        assert_eq!(outcome["journal_id"], f.journal);
        assert_eq!(
            find_request_id(&f.pool, &f.journal).await?.as_deref(),
            Some("request-transport")
        );
        verify_operator_replay(
            &f.pool,
            &f.journal,
            "operator",
            f.run,
            "ResolveApproval",
            Some(&f.request),
        )
        .await?;
        assert!(verify_operator_replay(
            &f.pool,
            &f.journal,
            "operator",
            f.run,
            "ResolveApproval",
            Some("request-transport")
        )
        .await
        .is_err());
        assert!(verify_operator_replay(
            &f.pool,
            &f.journal,
            "other",
            f.run,
            "ResolveApproval",
            Some(&f.request)
        )
        .await
        .is_err());
        assert!(leases::find_active_by_request(&f.pool, "other", &f.request)
            .await?
            .is_none());
        Ok::<_, anyhow::Error>(())
    })
    .await??;
    drop(held);
    f.finish().await
}

#[tokio::test]
#[ignore = "requires isolated PostgreSQL"]
async fn owner_loss_leaves_no_local_approval_or_wake() -> Result<()> {
    let f = Fixture::new().await?;
    crate::session_store::get(&f.pool).unwrap().pg.close().await;
    assert!(f.decide().await.is_err());
    assert!(approval(&f.pool, f.approval).await.is_err());
    assert!(
        leases::find_active_by_request(&f.pool, "operator", &f.request)
            .await
            .is_err()
    );
    let local:(String,i64,i64,i64)=sqlx::query_as(
        "SELECT decision,(SELECT COUNT(*) FROM command_journal),(SELECT COUNT(*) FROM command_idempotency),
         (SELECT COUNT(*) FROM work_items) FROM approvals WHERE id=$1")
         .bind(f.approval.to_string()).fetch_one(&f.pool).await?;
    assert_eq!(local, ("requested".into(), 0, 0, 0));
    f.finish().await
}

#[tokio::test]
#[ignore = "requires isolated PostgreSQL"]
async fn concurrent_claim_has_one_winner_and_one_durable_mcp_reply() -> Result<()> {
    let f = Fixture::new().await?;
    let key = uuid::Uuid::now_v7().to_string();
    let claim = || mcp::insert_pending(&f.pool, &key, "ideas.create", "operator", "digest", None);
    let (first, second) = tokio::join!(claim(), claim());
    assert_ne!(first?, second?);
    record(
        &f.pool,
        &f.journal,
        "CreateIdea",
        "{}",
        None,
        Utc::now(),
        Some("mcp"),
        Some("operator"),
        Some("operator"),
        Some("ideas.create"),
        Some(&f.request),
        Some("agent_operator"),
        Some(&key),
        None,
    )
    .await?;
    complete_entry(&f.pool, &f.journal, Utc::now()).await?;
    assert_eq!(
        find_committed_by_idempotency_key(&f.pool, &key)
            .await?
            .as_deref(),
        Some(f.journal.as_str())
    );
    let response = serde_json::json!({"journal_id":f.journal}).to_string();
    assert!(mcp::update_result(&f.pool, &key, &response, None, Some(&f.journal)).await?);
    assert!(!mcp::update_result(&f.pool, &key, "{}", None, None).await?);
    let original = mcp::find_by_key(&f.pool, &key)
        .await?
        .context("missing receipt")?;
    assert_eq!(original.result_json, response);
    assert_eq!(
        original.command_journal_id.as_deref(),
        Some(f.journal.as_str())
    );
    f.finish().await
}

#[tokio::test]
#[ignore = "isolated PostgreSQL"]
async fn startup_wait_requires_a_current_unresolved_manual_gate() -> Result<()> {
    let f = Fixture::new().await?;
    assert!(!waiting_for_operator(&f.pool, f.run).await?);
    let mut tx = writer::begin_repository_transaction(&f.pool, "command.ResolveApproval").await?;
    sqlx::query("UPDATE runs SET status='waiting_approval' WHERE id=$1")
        .bind(f.run.to_string())
        .execute(&mut **tx)
        .await?;
    sqlx::query("UPDATE stage_executions SET stage_type='manual_gate' WHERE id=$1")
        .bind(f.stage.to_string())
        .execute(&mut **tx)
        .await?;
    tx.commit().await?;
    assert!(waiting_for_operator(&f.pool, f.run).await?);
    for value in [Some(Utc::now().to_rfc3339()), None] {
        let cancelled = value.is_some();
        let mut tx = writer::begin_repository_transaction(&f.pool, "command.CancelRun").await?;
        sqlx::query("UPDATE runs SET cancellation_requested_at=$1 WHERE id=$2")
            .bind(value)
            .bind(f.run.to_string())
            .execute(&mut **tx)
            .await?;
        tx.commit().await?;
        assert_eq!(waiting_for_operator(&f.pool, f.run).await?, !cancelled);
    }
    f.decide().await?;
    assert!(!waiting_for_operator(&f.pool, f.run).await?);
    crate::session_store::get(&f.pool).unwrap().pg.close().await;
    assert!(waiting_for_operator(&f.pool, f.run).await.is_err());
    f.finish().await
}
