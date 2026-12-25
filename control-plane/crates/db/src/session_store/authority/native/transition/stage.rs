//! A claimed AdvanceRun commits each stage change with its exact P113 guard.
//! The queue attempt owns the change until the PostgreSQL commit completes.
use super::gate::Boundary;
use super::{check_owner, get, open, owner, require_confirmed, transport, PARENT, REMOTE_DEADLINE};
use anyhow::{ensure, Context, Result};
use chrono::{DateTime, Utc};
use domain::{
    ids::StageExecutionId,
    stage::{StageExecution, StageSettlementKind, StageStatus},
};
use serde_json::{json, Value};
use sqlx::{PgConnection, PgPool};

pub(crate) enum Edit<'a> {
    Insert(&'a StageExecution),
    Status(StageExecutionId, &'a StageStatus),
    Settle(StageExecutionId, &'a StageSettlementKind, DateTime<Utc>),
}

impl Edit<'_> {
    fn id(&self) -> StageExecutionId {
        match self {
            Self::Insert(stage) => stage.id,
            Self::Status(id, _) | Self::Settle(id, ..) => *id,
        }
    }

    pub(in crate::session_store::authority::native) fn apply(&self, before: &Value) -> Result<Value> {
        if let Self::Insert(stage) = self {
            let mut row = serde_json::to_value(stage)?;
            // The persisted timestamp spelling participates in equality and FIFO.
            row["started_at"] = stage.started_at.to_rfc3339().into();
            row["completed_at"] = json!(stage.completed_at.map(|t| t.to_rfc3339()));
            row["terminal_reason"] = Value::Null;
            ensure!(before.is_null() || before == &row, "stage_insert_conflict");
            return Ok(row);
        }
        ensure!(before.is_object(), "stage_missing");
        let mut next = before.clone();
        match self {
            Self::Status(_, status) => next["status"] = json!(status),
            Self::Settle(_, kind, at) => {
                next["status"] = json!(kind);
                next["settlement_kind"] = json!(kind);
                next["completed_at"] = at.to_rfc3339().into();
            }
            Self::Insert(_) => unreachable!(),
        }
        ensure!(
            next == *before
                || (before["settlement_kind"].is_null()
                    && before["completed_at"].is_null()
                    && !matches!(
                        before["status"].as_str(),
                        Some("completed" | "failed" | "skipped")
                    )),
            "stage_already_settled"
        );
        Ok(next)
    }
}

pub(in crate::session_store::authority::native) fn guard(row: &Value, ordinal: i64) -> Result<Value> {
    ensure!(ordinal > 0, "stage_order_invalid");
    let mut image = json!({"rowid":ordinal});
    for key in [
        "id",
        "run_id",
        "stage_id",
        "stage_type",
        "iteration",
        "attempt_number",
        "status",
        "completed_at",
    ] {
        image[key] = row.get(key).context("stage_image_incomplete")?.clone();
    }
    Ok(image)
}

// Acquire the store-wide allocators after the run-specific checks. Read
// the maximum in a fresh statement after the previous insertion commits.
// Retry uses the same order. No caller can take this lock after queue/health.
pub(in crate::session_store::authority::native) async fn next_ordinal(
    pg: &mut sqlx::PgConnection,
    store: &str,
) -> Result<i64> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 4))")
        .bind(store)
        .execute(&mut *pg)
        .await?;
    Ok(sqlx::query_scalar(
        "SELECT COALESCE(MAX((facts->>'rowid')::bigint),0)+1 FROM public.publication_guards
         WHERE store_id=$1 AND relation='stage_executions'",
    )
    .bind(store)
    .fetch_one(pg)
    .await?)
}

pub(crate) async fn write(pool: &PgPool, edit: Edit<'_>) -> Result<bool> {
    Ok(write_entry(pool, edit, None).await? != StageCommit::Unclaimed)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum StageCommit {
    Unclaimed,
    Committed,
    Projected,
}

pub(crate) async fn complete(
    pool: &PgPool,
    run: &super::Run,
    stage: &StageExecution,
    at: DateTime<Utc>,
) -> Result<StageCommit> {
    let mut end = stage.clone();
    end.status = StageStatus::Completed;
    end.settlement_kind = Some(StageSettlementKind::Completed);
    end.completed_at = Some(at);
    write_entry(pool, Edit::Insert(&end), Some(Boundary::End(run, at))).await
}

/// A durable invocation may be the last step of a workflow. Only the
/// original publication continuation can close that run and stage together.
pub(crate) async fn complete_tasks(
    pool: &PgPool, run: &super::Run, stage: &StageExecution,
    invokes: &[super::WorkItem], at: DateTime<Utc>,
) -> Result<StageCommit> {
    if get(pool).is_none() || owner::active_advance(pool)?.is_none() {
        return Ok(StageCommit::Unclaimed);
    }
    let item=PARENT.try_with(Clone::clone).context("stage_parent_required")?;
    let Some(source)=item.id.strip_prefix("advance-after-invoke:") else {
        return Ok(StageCommit::Unclaimed);
    };
    verify_membership(run, stage, invokes, &item, source, None)?;
    write_entry(pool, Edit::Settle(stage.id, &StageSettlementKind::Completed,at),
        Some(Boundary::Tasks(run,at,stage,invokes))).await
}

pub(crate) async fn manual(
    pool: &PgPool,
    run: &super::Run,
    stage: &StageExecution,
    approval: &domain::approval::Approval,
) -> Result<bool> {
    Ok(write_entry(
        pool,
        Edit::Status(stage.id, &StageStatus::WaitingApproval),
        Some(Boundary::Manual(run, approval)),
    )
    .await?
        != StageCommit::Unclaimed)
}

async fn write_entry(
    pool: &PgPool,
    edit: Edit<'_>,
    boundary: Option<Boundary<'_>>,
) -> Result<StageCommit> {
    let Some(store) = get(pool) else {
        return Ok(StageCommit::Unclaimed);
    };
    if owner::active_advance(pool)?.is_none() {
        return Ok(StageCommit::Unclaimed);
    }
    if let Some(Boundary::Manual(run, _)) = boundary {
        if super::gate::needs_proposal_pin(&store, run).await? {
            return Ok(StageCommit::Unclaimed);
        }
    }
    let item = PARENT
        .try_with(Clone::clone)
        .context("stage_parent_required")?;
    let run = item.run_id.context("missing_stage_run")?;
    let active = check_owner(pool, &item, run)?;
    write_claimed(store, &item, active, edit, boundary, Delivery::Export(pool)).await
}

pub(crate) enum Delivery<'a> {
    Export(&'a PgPool),
    CompleteRetry,
    CompleteInitial,
    CompleteTerminal,
    CompleteTasks,
}

/// Use the reservation created by PostgreSQL dispatch. The caller cannot
/// supply a separate stage, approval identity or replacement attempt.
pub(crate) async fn request_retry(
    store: &std::sync::Arc<super::Store>,
    prepared: &crate::repos::work_items::PreparedAdvanceClaim,
    run: &super::Run,
) -> Result<domain::approval::Approval> {
    use domain::{
        approval::{Approval, ApprovalDecision},
        ids::ApprovalId,
        retry_authority::{AdvanceRunEnqueueReason, AdvanceRunPayloadV1},
    };
    let item = prepared.item();
    let active = &prepared.claim().owner;
    super::validate_claim(active, item, run.id)?;
    let payload = AdvanceRunPayloadV1::parse_json(&item.payload_json)?;
    let target = payload.target_stage_execution_id.context("missing_retry_target")?;
    let stage_id = run.current_state.as_ref().context("missing_retry_state")?;
    ensure!(
        active.key().store == store.id
            && run.status == domain::run::RunStatus::Running
            && run.uses_versioned_outputs()
            && run.cancellation_requested_at.is_none()
            && item.id == target.to_string()
            && item.stage_id.as_ref() == Some(stage_id)
            && payload.stage_id.as_ref() == Some(stage_id)
            && payload.source_work_item_id.as_ref() == Some(&item.id)
            && payload.source_stage_execution_id.is_some_and(|id| id != target)
            && payload.source_agent_execution_id.is_none()
            && payload.source_invoke_work_item_id.is_none()
            && payload.enqueue_reason == Some(AdvanceRunEnqueueReason::RetryStage)
            && payload.reason.as_deref() == Some("operator_full_stage_retry")
            && payload.retry_authority_id == Some(format!("p091-retry-authority:{target}")),
        "manual_retry_claim_changed"
    );
    let approval = Approval {
        id: ApprovalId::new(),
        run_id: run.id,
        stage_id: stage_id.clone(),
        decision: ApprovalDecision::Requested,
        requested_at: Utc::now(),
        decided_at: None,
        comment: None,
        expires_at: None,
    };
    write_claimed(
        store.clone(), item, active.clone(),
        Edit::Status(target, &StageStatus::WaitingApproval),
        Some(Boundary::Manual(run, &approval)), Delivery::CompleteRetry,
    ).await?;
    Ok(approval)
}

pub(super) async fn write_claimed(
    store: std::sync::Arc<super::Store>,
    item: &super::WorkItem,
    active: owner::WriteOwner,
    edit: Edit<'_>,
    boundary: Option<Boundary<'_>>,
    delivery: Delivery<'_>,
) -> Result<StageCommit> {
    let run = item.run_id.context("missing_stage_run")?;
    let payload = domain::retry_authority::AdvanceRunPayloadV1::parse_json(&item.payload_json)?;
    let id = edit.id().to_string();
    let progress = if let Some(edge) = boundary {
        let expected = edge.expected();
        ensure!(
            expected.id == run && expected.completed_at.is_none(),
            "terminal_run_changed"
        );
        Some(std::sync::Arc::new(
            super::progress::command_permit(&store, run).await?,
        ))
    } else {
        None
    };
    let entered = crate::writer::owner::trace_mono_us();
    let (mut tx, prior, next, ordinal, checkpoint, projection, stamps) = tokio::time::timeout(REMOTE_DEADLINE, async {
        let admission = store.authority.native.access.clone().read_owned().await;
        require_confirmed(&store)?;
        let mut tx = open(store.clone(), admission).await?;
        if boundary.is_some() {
            super::readback::lock_artifacts(&mut tx, &run.to_string()).await?;
        }
        let state: Option<String> = sqlx::query_scalar(
            "SELECT r.facts->>'current_state' FROM public.work_items w
             JOIN public.execution_frontiers f USING(store_id)
             JOIN public.publication_guards r ON r.store_id=w.store_id AND r.relation='control_runs' AND r.identity=w.run_id
             JOIN public.publication_guards g ON g.store_id=w.store_id AND g.relation='runs' AND g.identity=w.run_id
             JOIN public.publication_guards p ON p.store_id=w.store_id AND p.relation='review_source_access_policies' AND p.identity=w.run_id
             WHERE w.store_id=$1 AND w.run_id=$2 AND w.id=$3 AND w.kind='advance_run'
              AND w.queue_rowid>=4611686018427387904 AND w.status='running' AND w.attempt_count=$4
              AND w.payload_json=$5 AND w.stage_id IS NOT DISTINCT FROM $6 AND f.applied_seq=$7
              AND NOT EXISTS (SELECT 1 FROM public.work_item_completions d WHERE d.store_id=$1 AND d.work_item_id=w.id)
              AND r.facts->>'id'=w.run_id AND (r.facts->>'status' IN ('running','pending','ready')
                OR (r.facts->>'status'='waiting_approval' AND (
                    SELECT a.facts->>'decision'='granted' AND a.facts->>'decided_at' IS NOT NULL
                       AND l.facts->>'stage_execution_id'=$8
                    FROM public.publication_guards a
                    LEFT JOIN public.publication_guards l ON l.store_id=a.store_id
                       AND l.relation='workflow_gate_approval_attempts' AND l.identity=a.identity
                    WHERE a.store_id=w.store_id AND a.relation='approvals'
                       AND a.facts->>'run_id'=w.run_id AND a.facts->>'stage_id'=r.facts->>'current_state'
                    ORDER BY a.facts->'rowid' DESC LIMIT 1)))
              AND r.facts->'cancellation_requested_at'='null'::jsonb AND r.facts->'completed_at'='null'::jsonb
              AND g.facts->'context_valid'='1'::jsonb AND g.facts->'context_version' IN ('null'::jsonb,'\"v1\"'::jsonb)
              AND r.facts @> (g.facts-'context_version'-'context_valid') AND g.facts->>'id'=w.run_id
              AND p.facts->>'run_id'=w.run_id AND p.facts ?& ARRAY['version','rules_json']
              AND COALESCE((SELECT a.facts @> p.facts FROM public.publication_guards a WHERE
                a.store_id=$1 AND a.relation='control_review_source_access_policies' AND a.identity=w.run_id),
                p.facts=jsonb_build_object('run_id',w.run_id,'version',0,'rules_json',NULL))
              AND NOT EXISTS(SELECT 1 FROM public.publication_guards q
                  WHERE q.store_id=$1 AND q.relation='review_source_quarantine')
             FOR UPDATE OF w FOR SHARE OF f,r,g,p")
            .bind(&store.id).bind(run.to_string()).bind(&item.id).bind(item.attempt_count)
            .bind(&item.payload_json).bind(&item.stage_id).bind(store.execution_confirmed())
            .bind(&id)
            .fetch_optional(&mut *tx.pg).await?.context("stage_claim_changed")?;
        let rows: Vec<(String, String)> = sqlx::query_as(
            "SELECT relation,facts::text FROM public.publication_guards
             WHERE store_id=$1 AND identity=$2 AND relation IN ('control_stage_executions','stage_executions')
             ORDER BY relation FOR UPDATE")
            .bind(&store.id).bind(&id).fetch_all(&mut *tx.pg).await?;
        let (prior, ordinal) = match rows.as_slice() {
            [] if matches!(edit, Edit::Insert(_)) => (Value::Null, None),
            [(_, control), (_, compact)] => {
                let prior: Value = serde_json::from_str(control)?;
                let proof: Value = serde_json::from_str(compact)?;
                let ordinal = proof["rowid"].as_i64().context("missing_stage_order")?;
                ensure!(guard(&prior, ordinal)? == proof, "stage_guard_mismatch");
                (prior, Some(ordinal))
            }
            _ => anyhow::bail!("stage_predecessor_missing"),
        };
        if let Some(Boundary::Tasks(source, _, expected, invokes)) = boundary {
            verify_publication(&mut tx.pg, &store, source, expected, invokes, item, &prior).await?;
        }
        if let Some(Boundary::Dispatch(expected, _, idea)) = boundary {
            let export=matches!(delivery,Delivery::Export(_));
            ensure!(idea.is_some()==export,"dispatch_idea_required");
            if let Some(idea) = idea {
                let saved:String=sqlx::query_scalar("SELECT facts::text FROM public.publication_guards
                    WHERE store_id=$1 AND relation='ideas' AND identity=$2 FOR SHARE")
                    .bind(&store.id).bind(expected.idea_id.to_string()).fetch_one(&mut *tx.pg).await?;
                let prior:domain::idea::Idea=serde_json::from_str(&saved)?;
                ensure!(serde_json::to_value(prior)?==serde_json::to_value(idea)?,"dispatch_idea_changed");
            }
            ensure!((export || matches!(delivery, Delivery::CompleteInitial)) && prior.is_null()
                && matches!(edit, Edit::Insert(_)), "unexpected_dispatch_owner");
            if item.id.starts_with("advance-after-start:") {
                super::initial::verify(&mut tx.pg, &store, item, expected).await?;
            } else {
                ensure!(export,"unexpected_dispatch_parent");
                super::continuation::verify_destination(&mut tx.pg, &store, item, expected).await?;
            }
        }
        if let Some(Boundary::Initial(expected, _)) = boundary {
            ensure!(prior.is_null() && matches!(edit, Edit::Insert(_)), "initial_gate_exists");
            super::initial::verify(&mut tx.pg, &store, item, expected).await?;
        }
        if matches!(delivery, Delivery::CompleteTasks) {
            ensure!(matches!(boundary, Some(Boundary::Tasks(..))), "missing_published_tasks");
            super::tasks::verify_terminal(&mut tx.pg, &store, &run.to_string(), &id).await?;
        }
        if matches!(delivery, Delivery::CompleteTerminal) {
            let Some(Boundary::End(expected, _)) = boundary else {
                anyhow::bail!("missing_end_boundary")
            };
            ensure!(prior.is_null() && matches!(edit, Edit::Insert(_)), "end_already_exists");
            super::continuation::verify_destination(&mut tx.pg, &store, item, expected).await?;
        }
        let next = edit.apply(&prior)?;
        let stage: StageExecution = serde_json::from_value(next.clone())?;
        ensure!(stage.id == edit.id() && stage.run_id == run
            && state.as_ref().is_none_or(|s| s == &stage.stage_id),
            "stage_scope_changed");
        if let Some(target) = payload.target_stage_execution_id {
            ensure!(target == stage.id && payload.stage_id.as_ref() == Some(&stage.stage_id),
                "stage_retry_target_mismatch");
            let authority = payload.retry_authority_id.as_deref().context("missing_retry_authority")?;
            sqlx::query(
                "SELECT 1 FROM public.publication_guards a JOIN public.publication_guards g
                   USING(store_id,identity)
                 WHERE a.store_id=$1 AND a.identity=$2
                   AND a.relation='control_retry_stage_execution_authorities'
                   AND g.relation='retry_stage_execution_authorities'
                   AND a.facts->>'id'=a.identity AND a.facts->>'stage_id'=$3
                   AND g.facts->>'run_id'=$4 AND g.facts->>'target_stage_execution_id'=$5
                   AND g.facts->>'authority_state'='active' AND a.facts @> g.facts
                   AND NOT EXISTS (SELECT 1 FROM public.publication_guards other
                      WHERE other.store_id=$1 AND other.relation=a.relation AND other.identity<>$2
                        AND other.facts->>'run_id'=$4 AND other.facts->>'stage_id'=$3
                        AND other.facts->>'authority_state'='active')
                 FOR SHARE OF a,g")
                .bind(&store.id).bind(authority).bind(&stage.stage_id).bind(run.to_string())
                .bind(&id).fetch_one(&mut *tx.pg).await.context("stage_retry_authority_changed")?;
        }
        if matches!(delivery, Delivery::CompleteRetry) {
            ensure!(next != prior && prior["status"] == "pending"
                && prior["attempt_number"] == 2 && prior["retry_reason"] == "operator_retry",
                "retry_predecessor_changed");
            crate::repos::review_source_access::search_postgres::bound_policy(
                &mut tx.pg, &store, store.execution_confirmed(), &run.to_string(),
            ).await?;
            // Revalidate the source and journal before replacing the
            // previously delivered blocked or running revision.
            sqlx::query(
                "SELECT 1 FROM public.publication_guards a
                 JOIN public.publication_guards s ON s.store_id=a.store_id
                   AND s.relation='control_stage_executions' AND s.identity=$5
                 JOIN public.publication_guards j ON j.store_id=a.store_id
                   AND j.relation='control_command_journal' AND j.identity=a.facts->>'source_command_journal_id'
                 JOIN public.run_progress p ON p.store_id=a.store_id AND p.run_id=$2
                 WHERE a.store_id=$1 AND a.relation='control_retry_stage_execution_authorities'
                   AND a.identity=$6 AND a.facts->>'entry_kind'='full_stage_retry'
                   AND a.facts->>'source_retry_work_item_id'=$3
                   AND s.facts->>'run_id'=$2 AND s.facts->>'stage_id'=$4
                   AND s.facts->>'status'='skipped' AND s.facts->>'attempt_number'='1'
                   AND s.facts->>'stage_type'='manual_gate'
                   AND j.facts->>'run_id'=$2 AND j.facts->>'command_type'='RetryStage'
                   AND j.facts->>'result_status'='completed'
                   AND p.run_status IN ('blocked','running') AND p.current_state=$4
                   AND p.completed_at IS NULL AND p.applied_revision=p.revision
                 FOR SHARE OF a,s,j FOR UPDATE OF p")
                .bind(&store.id).bind(run.to_string()).bind(&item.id).bind(&stage.stage_id)
                .bind(payload.source_stage_execution_id.map(|id|id.to_string()))
                .bind(&payload.retry_authority_id)
                .fetch_optional(&mut *tx.pg).await?.context("manual_retry_origin_changed")?;
        }
        // The run-local projection uses the full stage image. Dispatch can
        // prepare it before reserving any global order. A gate needs the
        // compact image earlier to verify the latest approval attempt.
        let ordinal = match (ordinal, boundary) {
            (None, Some(Boundary::Dispatch(..))) => {
                sqlx::query(
                    "INSERT INTO public.publication_guards(store_id,relation,identity,facts)
                     VALUES($1,'control_stage_executions',$2,$3::jsonb)",
                )
                .bind(&store.id).bind(&id).bind(next.to_string()).execute(&mut *tx.pg).await?;
                None
            }
            (None, _) => Some(next_ordinal(&mut tx.pg, &store.id).await?),
            (prior, _) => prior,
        };
        if let Some(position) = ordinal.filter(|_| next != prior) {
            let proof = guard(&next, position)?;
            let changed = sqlx::query(
                "INSERT INTO public.publication_guards(store_id,relation,identity,facts)
                 VALUES($1,'control_stage_executions',$2,$3::jsonb),($1,'stage_executions',$2,$4::jsonb)
                 ON CONFLICT(store_id,relation,identity) DO UPDATE SET facts=EXCLUDED.facts
                 WHERE $5")
                .bind(&store.id).bind(&id).bind(next.to_string()).bind(proof.to_string())
                .bind(!prior.is_null()).execute(&mut *tx.pg).await?;
            ensure!(changed.rows_affected()==2, "stage_concurrent_insert");
        }
        let checkpoint=match boundary {
            Some(edge)=>Some(edge.apply(&mut tx.pg,&store,&stage,&prior).await?),
            None=>None,
        };
        let mut projection=match (boundary,checkpoint.as_ref()) {
            (Some(edge),Some((revision,_)))=>Box::pin(super::readback::materialize(
                &mut tx.pg,&store,edge,&id,*revision)).await?,
            _=>None,
        };
        let prepared_at = crate::writer::owner::trace_mono_us();
        let ordinal = if let Some(Boundary::Dispatch(_, tasks, _)) = boundary {
            ensure!(ordinal.is_none() && prior.is_null(), "unexpected_dispatch_owner");
            let position = next_ordinal(&mut tx.pg, &store.id).await?;
            let proof = guard(&next, position)?;
            sqlx::query(
                "INSERT INTO public.publication_guards(store_id,relation,identity,facts)
                 VALUES($1,'stage_executions',$2,$3::jsonb)",
            )
            .bind(&store.id).bind(&id).bind(proof.to_string()).execute(&mut *tx.pg).await?;
            let export = matches!(delivery, Delivery::Export(_));
            super::super::enqueue::insert_stage(&mut tx, tasks, export).await?;
            position
        } else {
            ordinal.context("missing_stage_order")?
        };
        let ordered_at = crate::writer::owner::trace_mono_us();
        if let Some(change) = &mut projection {
            change[2]["runtime_health"] = super::readback::health(&mut tx.pg, &store.id).await?;
        }
        let sampled_at = crate::writer::owner::trace_mono_us();
        if !matches!(delivery, Delivery::Export(_)) {
            ensure!(projection.is_some(), "manual_gate_needs_projection");
            ensure!(crate::session_store::authority::advance_lifecycle::complete(
                &mut tx.pg, &store.id, &item.id, item.attempt_count,
                "running", &Utc::now().to_rfc3339(), None,
            ).await?, "manual_retry_lease_changed");
        }
        Ok::<_,anyhow::Error>((tx,prior,next,ordinal,checkpoint,projection,(prepared_at,ordered_at,sampled_at)))
    }).await.context("stage_write_timeout").and_then(|r| r).map_err(transport)?;
    if next == prior {
        tx.pg.rollback().await?;
        return Ok(StageCommit::Committed);
    }
    let revision = checkpoint.as_ref().map(|(revision, _)| *revision);
    let projected = projection.is_some();
    require_confirmed(&store)?;
    ensure!(!active.cancelled(), "advance_owner_cancelled");
    let physical = active.permit();
    let committing = progress.clone();
    tx.commit(Some(Box::new(move || {
        drop(physical);
        drop(committing);
    })))
    .await
    .map_err(super::PublicationPending)?;
    if let (Some(edge), Some(revision)) = (boundary, revision) {
        let status = match edge {
            Boundary::Dispatch(..) => "running",
            Boundary::Initial(_, _) | Boundary::Manual(_, _) => "waiting_approval",
            Boundary::End(_, _) | Boundary::Tasks(_, ..) => "completed",
        };
        tracing::debug!(target:"db::pool",
            checkpoint_event = "committed",
            checkpoint_status = status,
            checkpoint_projected = projected,
            checkpoint_revision = revision,
            work_item_id_hash = %crate::writer::owner::trace_item_id(&item.id),
            work_item_attempt = item.attempt_count,
            entered_mono_us = entered,
            prepared_mono_us = stamps.0,
            ordered_mono_us = stamps.1,
            sampled_mono_us = stamps.2,
            event_mono_us = crate::writer::owner::trace_mono_us(),
            "PostgreSQL stage checkpoint");
    }
    if projected {
        super::progress::observe_run(&store, run);
    } else if let (Delivery::Export(pool), Some(Boundary::Manual(expected, _) | Boundary::Initial(expected, _))) = (delivery, boundary) {
        let version = revision.context("gate_checkpoint_missing")?;
        Box::pin(super::progress::export_gate(
            pool, &store, expected, version,
        ))
        .await?;
    }
    drop(progress);
    Ok(if projected {
        StageCommit::Projected
    } else {
        StageCommit::Committed
    })
}

// Historical readback consumes the committed pair in log order. Check every
// predecessor column, including the ordinal used to break timestamp ties.



fn verify_membership(
    run: &super::Run, stage: &StageExecution, invokes: &[super::WorkItem],
    item: &super::WorkItem, source: &str, target: Option<&str>,
) -> Result<()> {
    ensure!(item.payload_json==crate::session_store::authority::finish::advance(&run.id.to_string(),source)
        && stage.run_id==run.id && run.current_state.as_ref()==Some(&stage.stage_id)
        && stage.status==StageStatus::Running && !invokes.is_empty()
        && invokes.iter().all(|w| w.run_id==Some(run.id)
            && w.status==crate::work_item::WorkItemStatus::Completed
            && w.kind==crate::work_item::WorkItemKind::InvokeAgent),
        "terminal_invocation_changed");
    // Match engine compilation of a snapshot-only run. No YAML file is opened.
    let plan=super::compile_frozen(run,run.agent_catalog_yaml_path.as_deref().unwrap_or("."))?;
    let state=plan.states.get(&stage.stage_id).context("terminal_state_missing")?;
    ensure!(!state.is_manual_gate && plan.review_context_contract_version.is_none(),
        "task_context_changed");
    if let Some(target) = target {
        ensure!(forward_target(&plan, state) == Some(target), "published_transition_changed");
    } else {
        ensure!(state.is_end || state.transitions.is_empty(), "nonterminal_task_stage");
    }
    super::tasks::check_membership(stage, state, invokes)
}

async fn verify_publication(
    pg: &mut sqlx::PgConnection, store: &super::Store, source: &super::Run,
    expected: &StageExecution, invokes: &[super::WorkItem], item: &super::WorkItem, prior: &Value,
) -> Result<()> {
            super::continuation::lock_snapshot(pg, store, source, &expected.stage_id).await?;
            let before:StageExecution=serde_json::from_value(prior.clone())?;
            ensure!(serde_json::to_value(before)?==serde_json::to_value(expected)?,
                "terminal_stage_changed");
            let valid:bool=sqlx::query_scalar(include_str!("terminal_tasks.sql"))
                .bind(&store.id).bind(source.id.to_string()).bind(expected.id.to_string()).bind(&item.id)
                .bind(serde_json::to_string(invokes)?).fetch_one(&mut *pg).await?;
            ensure!(valid, "terminal_task_set_changed");
    Ok(())
}

pub(super) fn forward_target<'a>(
    plan: &workflow::plan::RunPlan, state: &'a workflow::plan::CompiledState,
) -> Option<&'a str> {
    use workflow::condition::{parse, Expression};
    let [edge] = state.transitions.as_slice() else { return None };
    let next = plan.states.get(&edge.to)?;
    (plan.versioned_outputs && plan.review_context_contract_version.is_none()
        && !state.is_end && !state.is_manual_gate && state.dynamic_parallel.is_none()
        && state.system_task.is_none() && state.loop_config.is_none()
        && state.post_approval_tasks.is_empty() && !state.tasks.is_empty()
        && state.tasks.iter().all(|t| t.phase == 0 && !t.outputs.is_empty())
        && edge.to != state.id && next.loop_config.is_none()
        && matches!(parse(&edge.condition, true), Some(Expression::Boolean(true))))
        .then_some(edge.to.as_str())
}

/// Kept opaque so a caller cannot substitute an attempt or a transition.
pub struct PublishedTasks {
    pub(super) stage: StageExecution,
    pub(super) invokes: Vec<super::WorkItem>,
    pub(super) at: DateTime<Utc>,
    pub(super) target: String,
}

pub fn pending_settlement(
    pool: &PgPool, plan: &workflow::plan::RunPlan,
    stage: &StageExecution, invokes: &[super::WorkItem], at: DateTime<Utc>,
) -> Result<Option<PublishedTasks>> {
    let Some(target) = plan.states.get(&stage.stage_id).and_then(|s| forward_target(plan, s))
        else { return Ok(None) };
    if get(pool).is_none() || owner::active_advance(pool)?.is_none() {
        return Ok(None);
    }
    let item = PARENT.try_with(Clone::clone).context("stage_parent_required")?;
    if !item.id.starts_with("advance-after-invoke:") {
        return Ok(None);
    }
    check_owner(pool, &item, stage.run_id)?;
    // Verify the exact live receipt set under the selection locks too.
    super::tasks::check_membership(stage, &plan.states[&stage.stage_id], invokes)?;
    Ok(Some(PublishedTasks {
        stage:stage.clone(), invokes:invokes.to_vec(), at, target:target.to_owned(),
    }))
}

impl PublishedTasks {
    pub fn id(&self) -> StageExecutionId { self.stage.id }

    pub(super) async fn settle(
        &self, tx: &mut super::super::Tx, store: &super::Store, basis: &mut super::Basis,
        run: &super::Run, cursor: &super::Cursor,
    ) -> Result<()> {
        let stage = &self.stage;
        ensure!(super::destination(cursor)? == self.target && cursor.current_state_id == stage.stage_id
            && run.completed_at.is_none() && run.status == super::RunStatus::Running,
            "published_transition_changed");
        let parent = &basis.parent;
        let source = parent.id.strip_prefix("advance-after-invoke:")
            .context("missing_publication_source")?;
        verify_membership(run,stage,&self.invokes,parent,source,Some(&self.target))?;
        let proof:Value = serde_json::from_str(&basis.source)?;
        let ordinal = proof["rowid"].as_i64().context("missing_stage_order")?;
        let id = stage.id.to_string();
        let raw:String = sqlx::query_scalar(
            "SELECT facts::text FROM public.publication_guards
             WHERE store_id=$1 AND identity=$2 AND relation='control_stage_executions' FOR UPDATE")
            .bind(&store.id).bind(&id).fetch_one(&mut *tx.pg).await?;
        let prior:Value = serde_json::from_str(&raw)?;
        ensure!(guard(&prior,ordinal)?==proof,"stage_guard_mismatch");
        verify_publication(&mut tx.pg,store,run,stage,&self.invokes,parent,&prior).await?;
        let next = Edit::Settle(stage.id, &StageSettlementKind::Completed, self.at).apply(&prior)?;
        let compact = guard(&next,ordinal)?.to_string();
        let changed = sqlx::query(
            "UPDATE public.publication_guards
                SET facts=CASE relation WHEN 'control_stage_executions' THEN $5::jsonb ELSE $6::jsonb END
             WHERE store_id=$1 AND identity=$2
               AND ((relation='control_stage_executions' AND facts=$3::jsonb)
                 OR (relation='stage_executions' AND facts=$4::jsonb))")
            .bind(&store.id).bind(id).bind(raw).bind(&basis.source)
            .bind(next.to_string()).bind(&compact).execute(&mut *tx.pg).await?;
        ensure!(changed.rows_affected()==2, "stage_predecessor_changed");
        basis.source=compact;
        Ok(())
    }
}
