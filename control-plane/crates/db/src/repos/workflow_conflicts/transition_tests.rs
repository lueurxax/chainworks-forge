use super::{
    blocking, get_current_blocking_conflict, get_transition_cursor, transition,
    transition_conflict_status, transition_facts, upsert_conflict_by_fingerprint,
    upsert_transition_cursor, upsert_transition_cursor_tx, RunId,
    WorkflowConflictRecord, WorkflowConflictStatus, WorkflowTransitionCursorRecord,
};
use crate::{
    evidence_spool::sha256_hex, repos::review_source_access, review_storage, session_store, writer,
};
use anyhow::{Context, Result};
use domain::ids::IdeaId;
use domain::workflow_conflict::{
    candidate_transition_hash, workflow_conflict_fingerprint, WorkflowConflictReason,
};
use serde_json::{json, Value};
use sqlx::PgPool;
use std::{sync::Arc, time::Duration};

fn selected(run: RunId) -> WorkflowTransitionCursorRecord {
    WorkflowTransitionCursorRecord {
        schema_version: WorkflowTransitionCursorRecord::SCHEMA_VERSION.into(),
        run_id: run.to_string(),
        current_state_id: "review".into(),
        cursor_status: "graph_transition_selected".into(),
        resume_policy: "continue_from_selected_transition".into(),
        selected_transition_id: Some("review__to__refine__0".into()),
        selected_next_state_id: Some("refine".into()),
        conflict_id: None,
        conflict_fingerprint: None,
        candidate_transition_hash: Some(sha256_hex(b"review__to__refine__0")),
        terminal_failure_reason: None,
        updated_at: chrono::Utc::now(),
    }
}

fn blocker(run: RunId, state: &str, status: WorkflowConflictStatus) -> WorkflowConflictRecord {
    let reason = WorkflowConflictReason::NoDeclarativeTransitionMatched;
    let hash = candidate_transition_hash(&[]);
    let refs = vec!["accepted-source".to_owned()];
    let now = chrono::Utc::now();
    WorkflowConflictRecord {
        conflict_id: format!("conflict-{state}"),
        conflict_fingerprint: workflow_conflict_fingerprint(
            &run.to_string(),
            state,
            &reason,
            &hash,
            &refs,
        ),
        run_id: run.to_string(),
        stage_execution_id: None,
        lineage_id: None,
        current_state_id: state.into(),
        reason,
        operator_label: "Waiting for a decision".into(),
        status,
        candidate_transitions: vec![],
        candidate_transition_hash: hash,
        advisory_evidence_refs: refs,
        lead_agent_id: Some("reviewer".into()),
        mediation_record_id: None,
        created_at: now,
        updated_at: now,
        resolved_at: None,
        superseded_by_conflict_id: None,
        resolution_record_json: None,
        terminal_failure_reason: None,
        diagnostic_redaction_tier: "operator_safe".into(),
    }
}

#[test]
fn transition_requires_exact_columns_and_schema_including_nullable_fields() -> Result<()> {
    let run = RunId::new();
    let cursor = selected(run);
    let facts = transition_facts(&cursor)?;
    for key in facts.as_object().context("cursor columns")?.keys() {
        let mut missing = facts.clone();
        missing
            .as_object_mut()
            .context("cursor columns")?
            .remove(key);
        assert!(
            transition::decode(run, &missing.to_string()).is_err(),
            "missing {key}"
        );
    }
    let mut changed = facts;
    changed["selected_next_state_id"] = json!("publish");
    assert!(
        transition::decode(run, &changed.to_string()).is_err(),
        "mismatched destination"
    );
    let wrong = WorkflowTransitionCursorRecord {
        schema_version: "unknown".into(),
        ..cursor.clone()
    };
    assert!(
        transition::decode(run, &transition_facts(&wrong)?.to_string()).is_err(),
        "unknown schema"
    );
    let inconsistent = WorkflowTransitionCursorRecord {
        resume_policy: "terminal_failure".into(),
        ..cursor
    };
    assert!(
        transition::decode(run, &transition_facts(&inconsistent)?.to_string()).is_err(),
        "mixed policy"
    );
    let conflict = blocker(run, "review", WorkflowConflictStatus::Unresolved);
    let row = blocking::facts(&conflict, 10)?;
    let decode = |row: &Value| blocking::decode(run, &conflict.conflict_id, &row.to_string());
    assert_eq!(decode(&row)?, conflict);
    for key in row.as_object().context("conflict columns")?.keys() {
        let mut missing = row.clone();
        missing
            .as_object_mut()
            .context("conflict columns")?
            .remove(key);
        assert!(decode(&missing).is_err(), "missing conflict column {key}");
    }
    let mut broken = row;
    broken["record_json"] = json!("{");
    assert_eq!(
        decode(&broken).unwrap_err().to_string(),
        "decode WorkflowConflictRecord"
    );
    Ok(())
}

struct Fixture {
    _root: tempfile::TempDir,
    url: String,
    db: PgPool,
    pg: PgPool,
    store: String,
    run: RunId,
    seed: WorkflowTransitionCursorRecord,
    conflict: WorkflowConflictRecord,
}

async fn local(url: &str) -> Result<PgPool> {
    let db = crate::pg_fixture::registered(url).await?;
    Ok(db)
}

impl Fixture {
    async fn new() -> Result<Self> {
        const WORKFLOW: &str = r#"{"workflow":{"review_context_contract_version":"v1"}}"#;
        let pg = crate::pg_fixture::server().await?;
        review_storage::verify_backend(&pg).await?;
        let root = tempfile::tempdir()?;
        let url = format!(
            "{}",
            root.path().join("control.sqlite").display()
        );
        let db = local(&url).await?;
        let idea = IdeaId::new();
        let run = RunId::new();
        sqlx::query("INSERT INTO ideas(id,title,body,created_at) VALUES($1,'review','task','2026-12-15T00:00:00Z')")
            .bind(idea.to_string()).execute(&db).await?;
        sqlx::query("INSERT INTO runs(id,idea_id,status,workflow_id,workflow_title,
                     workspace_root,artifact_root,started_at,current_state,workflow_snapshot_json,workflow_snapshot_hash)
                     VALUES($1,$2,'running','wf','wf','root','objects','2026-12-15T00:00:00Z','refine',$3,$4)")
            .bind(run.to_string()).bind(idea.to_string()).bind(WORKFLOW)
            .bind(sha256_hex(WORKFLOW.as_bytes())).execute(&db).await?;
        let seed = selected(run);
        upsert_transition_cursor(&db, &seed).await?;
        let conflict = blocker(run, "review", WorkflowConflictStatus::Unresolved);
        upsert_conflict_by_fingerprint(&db, &conflict).await?;
        assert_eq!(
            get_current_blocking_conflict(&db, run).await?.as_ref(),
            Some(&conflict)
        );
        assert_eq!(
            get_transition_cursor(&db, run).await?.as_ref(),
            Some(&seed),
            "historical row"
        );
        crate::pg_fixture::require_owner(&db, pg.clone()).await?;
        let store = session_store::get(&db).context("bound owner")?.id.clone();
        Ok(Self {
            _root: root,
            url,
            db,
            pg,
            store,
            run,
            seed,
            conflict,
        })
    }

    async fn stop(&self) {
        if let Some(writer) = writer::shared_writer_for(&self.db).await {
            writer.shutdown().await;
        }
        self.db.close().await;
    }

    async fn finish(self) -> Result<()> {
        self.stop().await;
        sqlx::query("DELETE FROM public.run_progress WHERE store_id=$1")
            .bind(&self.store)
            .execute(&self.pg)
            .await?;
        sqlx::query("DELETE FROM public.session_stores WHERE store_id=$1")
            .bind(&self.store)
            .execute(&self.pg)
            .await?;
        self.pg.close().await;
        Ok(())
    }
}

#[tokio::test]
#[ignore = "isolated PostgreSQL"]
async fn seeded_and_updated_transitions_match_control_rows_without_local_connections() -> Result<()>
{
    let f = Fixture::new().await?;
    let raw: String = sqlx::query_scalar(
        "SELECT facts::text FROM public.publication_guards WHERE store_id=$1
           AND relation='control_workflow_transition_cursors' AND identity=$2",
    )
    .bind(&f.store)
    .bind(f.run.to_string())
    .fetch_one(&f.pg)
    .await?;
    assert_eq!(
        serde_json::from_str::<Value>(&raw)?,
        transition_facts(&f.seed)?,
        "exact seeded image"
    );
    let changed = WorkflowTransitionCursorRecord {
        current_state_id: "refine".into(),
        cursor_status: "awaiting_conflict_resolution".into(),
        resume_policy: "await_conflict_resolution".into(),
        selected_transition_id: None,
        selected_next_state_id: None,
        conflict_id: Some("conflict".into()),
        conflict_fingerprint: Some(sha256_hex(b"conflict")),
        updated_at: chrono::Utc::now(),
        ..f.seed.clone()
    };
    upsert_transition_cursor(&f.db, &changed).await?;
    assert_eq!(
        get_current_blocking_conflict(&f.db, f.run).await?.as_ref(),
        Some(&f.conflict)
    );
    let mut pending = blocker(
        f.run,
        "refine",
        WorkflowConflictStatus::LeadMediationPending,
    );
    pending.updated_at = f.conflict.updated_at + chrono::Duration::seconds(5);
    pending.created_at = pending.updated_at - chrono::Duration::seconds(1);
    upsert_conflict_by_fingerprint(&f.db, &pending).await?;
    assert_eq!(
        get_current_blocking_conflict(&f.db, f.run).await?,
        Some(pending.clone())
    );
    let mut operator = blocker(
        f.run,
        "operator",
        WorkflowConflictStatus::OperatorConfirmationRequired,
    );
    operator.created_at = pending.updated_at;
    operator.updated_at = pending.updated_at;
    upsert_conflict_by_fingerprint(&f.db, &operator).await?;
    let mut closed = blocker(f.run, "closed", WorkflowConflictStatus::Resolved);
    closed.updated_at = operator.updated_at + chrono::Duration::seconds(1);
    closed.resolved_at = Some(closed.updated_at);
    upsert_conflict_by_fingerprint(&f.db, &closed).await?;
    review_source_access::configure(&f.db, f.run, 0, &[]).await?;
    let mut held = Vec::new();
    for _ in 0..f.db.options().get_max_connections() {
        held.push(f.db.acquire().await?);
    }
    tokio::time::timeout(Duration::from_secs(3), async {
        assert_eq!(
            get_transition_cursor(&f.db, f.run).await?,
            Some(changed),
            "committed cursor"
        );
        assert_eq!(
            get_transition_cursor(&f.db, RunId::new()).await?,
            None,
            "unknown run"
        );
        assert_eq!(
            get_current_blocking_conflict(&f.db, f.run).await?,
            Some(operator.clone())
        );
        assert_eq!(
            get_current_blocking_conflict(&f.db, RunId::new()).await?,
            None
        );
        Ok::<_, anyhow::Error>(())
    })
    .await
    .context("transition accessed local pool")??;
    drop(held);
    for previous in [&operator, &pending, &f.conflict] {
        assert_eq!(
            get_current_blocking_conflict(&f.db, f.run).await?.as_ref(),
            Some(previous)
        );
        transition_conflict_status(
            &f.db,
            &previous.conflict_id,
            WorkflowConflictStatus::Resolved,
            chrono::Utc::now(),
            Some(json!({"resolution":"graph"})),
            None,
            None,
        )
        .await?;
    }
    assert_eq!(get_current_blocking_conflict(&f.db, f.run).await?, None);
    f.finish().await
}

#[tokio::test]
#[ignore = "isolated PostgreSQL"]
async fn p117_pg_gate_blocker_waits_only_for_a_landing_publication() -> Result<()> {
    let f = Fixture::new().await?;
    let store = session_store::get(&f.db).context("bound owner")?;
    let landing = || session_store::authority::native::require_confirmed(&store).is_err();
    let slow = crate::pg_fixture::WriteProbe::at_commit(
        &f.db, "publication_guards", "INSERT OR UPDATE",
        "NEW.relation='control_workflow_conflicts'", "PERFORM pg_sleep(1)", true,
    ).await?;
    let mut tx = writer::begin_repository_transaction(
        &f.db, "workflow_conflicts.upsert_transition_cursor",
    ).await?;
    super::transition_conflict_status_tx(
        &mut tx, &f.conflict.conflict_id, WorkflowConflictStatus::Resolved,
        chrono::Utc::now(), None, None, None,
    ).await?;
    let open = tokio::time::timeout(
        Duration::from_secs(1), get_current_blocking_conflict(&f.db, f.run),
    ).await.context("an open writer delayed the committed blocker")??;
    assert_eq!(open.as_ref(), Some(&f.conflict));

    let commit = tokio::spawn(tx.commit());
    tokio::time::timeout(Duration::from_secs(2), async {
        while !landing() {
            tokio::task::yield_now().await;
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    }).await.context("commit was never in flight")?;
    let decided = get_current_blocking_conflict(&f.db, f.run).await?;
    assert!(!landing(), "a blocker was decided across a control publication");
    assert_eq!(decided, None);
    commit.await??;
    slow.remove().await?;
    f.finish().await
}

#[tokio::test]
#[ignore = "isolated PostgreSQL"]
async fn transition_rechecks_control_rollback_and_cannot_fall_back_after_owner_loss() -> Result<()>
{
    let mut f = Fixture::new().await?;
    let mut tx =
        writer::begin_repository_transaction(&f.db, "workflow_conflicts.upsert_transition_cursor")
            .await?;
    let changed = WorkflowTransitionCursorRecord {
        selected_next_state_id: Some("publish".into()),
        selected_transition_id: Some("review__to__publish__0".into()),
        ..f.seed.clone()
    };
    upsert_transition_cursor_tx(&mut tx, &changed).await?;
    super::transition_conflict_status_tx(
        &mut tx,
        &f.conflict.conflict_id,
        WorkflowConflictStatus::Resolved,
        chrono::Utc::now(),
        None,
        None,
        None,
    )
    .await?;
    assert!(super::get_current_blocking_conflict_tx(&mut tx, f.run)
        .await?
        .is_none());
    {
        let read = get_transition_cursor(&f.db, f.run);
        tokio::pin!(read);
        assert!(
            tokio::time::timeout(Duration::from_millis(80), &mut read)
                .await
                .is_err(),
            "unconfirmed transition was readable"
        );
        tx.rollback().await?;
        assert_eq!(read.await?.as_ref(), Some(&f.seed), "rolled back cursor");
        assert_eq!(
            get_current_blocking_conflict(&f.db, f.run).await?.as_ref(),
            Some(&f.conflict)
        );
    }
    crate::session_store::get(&f.db).unwrap().pg.close().await;
    assert!(get_current_blocking_conflict(&f.db, f.run).await.is_err());
    assert!(
        get_transition_cursor(&f.db, f.run).await.is_err(),
        "offline owner"
    );
    f.stop().await;
    assert!(get_current_blocking_conflict(&f.db, f.run).await.is_err());
    assert!(
        get_transition_cursor(&f.db, f.run).await.is_err(),
        "missing owner on restart"
    );
    f.db = local(&f.url).await?;
    f.pg = crate::pg_fixture::server().await?;
    crate::pg_fixture::require_owner(&f.db, f.pg.clone()).await?;
    assert_eq!(
        get_current_blocking_conflict(&f.db, f.run).await?.as_ref(),
        Some(&f.conflict)
    );
    assert_eq!(
        get_transition_cursor(&f.db, f.run).await?.as_ref(),
        Some(&f.seed),
        "restart"
    );
    f.finish().await
}

#[tokio::test]
#[ignore = "isolated PostgreSQL"]
async fn transition_rejects_moved_or_incomplete_rows_quarantine_and_frontier_drift() -> Result<()> {
    let f = Fixture::new().await?;
    let id = f.run.to_string();
    for (relation, identity, field) in [
        (
            "control_workflow_conflicts",
            &f.conflict.conflict_id,
            "lineage_id",
        ),
        (
            "control_workflow_conflicts",
            &f.conflict.conflict_id,
            "run_id",
        ),
        (
            "control_workflow_conflicts",
            &f.conflict.conflict_id,
            "status",
        ),
        ("review_source_access_policies", &id, "rules_json"),
        ("control_workflow_transition_cursors", &id, "conflict_id"),
        ("runs", &id, "context_version"),
        ("control_runs", &id, "current_state"),
    ] {
        let prior:String=sqlx::query_scalar("SELECT facts::text FROM public.publication_guards WHERE store_id=$1 AND relation=$2 AND identity=$3")
            .bind(&f.store).bind(relation).bind(identity).fetch_one(&f.pg).await?;
        sqlx::query("UPDATE public.publication_guards SET facts=facts-$4::text WHERE store_id=$1 AND relation=$2 AND identity=$3")
            .bind(&f.store).bind(relation).bind(identity).bind(field).execute(&f.pg).await?;
        if relation != "control_workflow_transition_cursors" {
            assert!(
                get_current_blocking_conflict(&f.db, f.run).await.is_err(),
                "missing {relation}.{field}"
            );
        }
        if matches!(
            relation,
            "control_workflow_transition_cursors" | "runs" | "control_runs"
        ) {
            assert!(
                get_transition_cursor(&f.db, f.run).await.is_err(),
                "missing {relation}.{field}"
            );
        }
        sqlx::query("UPDATE public.publication_guards SET facts=$4::jsonb WHERE store_id=$1 AND relation=$2 AND identity=$3")
            .bind(&f.store).bind(relation).bind(identity).bind(&prior).execute(&f.pg).await?;
    }
    let other = RunId::new().to_string();
    for (before, after) in [(&id, &other), (&other, &id)] {
        sqlx::query("UPDATE public.publication_guards SET identity=$3 WHERE store_id=$1 AND relation='control_workflow_transition_cursors' AND identity=$2")
            .bind(&f.store).bind(before).bind(after).execute(&f.pg).await?;
        if after == &other {
            assert!(
                get_transition_cursor(&f.db, f.run).await.is_err(),
                "moved cursor"
            );
        }
    }
    sqlx::query(
        "INSERT INTO public.publication_guards(store_id,relation,identity,facts)
                 VALUES($1,'review_source_quarantine',$2,jsonb_build_object('run_id',$2::text))",
    )
    .bind(&f.store)
    .bind(&id)
    .execute(&f.pg)
    .await?;
    assert!(
        get_transition_cursor(&f.db, f.run).await.is_err(),
        "quarantined store"
    );
    assert!(get_current_blocking_conflict(&f.db, f.run).await.is_err());
    assert!(get_current_blocking_conflict(&f.db, RunId::new())
        .await
        .is_err());
    assert!(
        get_transition_cursor(&f.db, RunId::new()).await.is_err(),
        "quarantine on empty result"
    );
    sqlx::query("DELETE FROM public.publication_guards WHERE store_id=$1 AND relation='review_source_quarantine'")
        .bind(&f.store).execute(&f.pg).await?;
    assert_eq!(
        get_transition_cursor(&f.db, f.run).await?.as_ref(),
        Some(&f.seed),
        "restored cursor"
    );
    sqlx::query(
        "UPDATE public.execution_frontiers SET applied_seq=0 WHERE store_id=$1 AND applied_seq>0",
    )
    .bind(&f.store)
    .execute(&f.pg)
    .await?;
    assert!(
        get_transition_cursor(&f.db, f.run).await.is_err(),
        "stale execution frontier"
    );
    assert!(get_current_blocking_conflict(&f.db, f.run).await.is_err());
    f.finish().await
}
