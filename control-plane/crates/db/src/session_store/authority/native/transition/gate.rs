//! Manual gate creation on a claimed AdvanceRun. The stage guard, run,
//! approval, binding, inbox membership and progress revision share a commit.
use super::{progress, Run, Store};
use anyhow::{ensure, Context, Result};
use chrono::{DateTime, Utc};
use domain::{
    approval::{Approval, ApprovalDecision},
    stage::StageExecution,
};
use serde_json::{json, Value};
use sqlx::{PgConnection, Postgres, Transaction};

#[derive(Clone, Copy)]
pub(super) enum Boundary<'a> {
    End(&'a Run, DateTime<Utc>),
    Tasks(&'a Run, DateTime<Utc>, &'a StageExecution, &'a [crate::work_item::WorkItem]),
    Dispatch(&'a Run, &'a [crate::work_item::WorkItem], Option<&'a domain::idea::Idea>),
    Initial(&'a Run, &'a Approval),
    Manual(&'a Run, &'a Approval),
}

impl Boundary<'_> {
    pub(super) fn expected(&self) -> &Run {
        match self {
            Self::Dispatch(r, ..) | Self::End(r, _) | Self::Tasks(r, ..) | Self::Manual(r, _) | Self::Initial(r, _) => r,
        }
    }

    pub(super) async fn apply(
        self,
        pg: &mut PgConnection,
        store: &Store,
        stage: &StageExecution,
        prior: &Value,
    ) -> Result<(i64, Value)> {
        let expected = self.expected();
        let run = expected.id.to_string();
        let (target, stamp, event) = match self {
            Self::End(_, at) | Self::Tasks(_, at, ..) => {
                if matches!(self, Self::End(..)) {
                    ensure!(prior.is_null(), "terminal_stage_exists");
                } else {
                    ensure!(prior["status"]=="running" && prior["settlement_kind"].is_null()
                        && prior["completed_at"].is_null(), "terminal_task_changed");
                }
                // The terminal write creates a cursor if none exists. Preserve
                // the poison bit of any existing cursor across this replay.
                let cursor = json!(["run_summaries", "runs"]);
                sqlx::query("INSERT INTO public.publication_guards(store_id,relation,identity,facts)
                     VALUES($1,'control_projection_cursors',$2,
                       jsonb_build_object('projection_name','run_summaries','source_name','runs','is_poisoned',0)),
                           ($1,'detail_projection_cursors',$2,
                       jsonb_build_object('watermark_ms',$3::bigint,'last_error',NULL,'updated_at_ms',$3::bigint,
                         'throttled_until_ms',NULL,'first_healthy_at_ms',$3::bigint))
                     ON CONFLICT(store_id,relation,identity) DO NOTHING")
                    .bind(&store.id).bind(cursor.to_string()).bind(at.timestamp_millis())
                    .execute(&mut *pg).await?;
                (
                    "completed",
                    Some(at.to_rfc3339()),
                    json!(["terminal","complete",{
                        "run_id":run, "stage_id":stage.id, "state":expected.current_state,
                        "status":expected.status.to_string(), "at":at.to_rfc3339()
                    }]),
                )
            }
            Self::Dispatch(_, tasks, _) => {
                ensure!(prior.is_null() && !tasks.is_empty(), "unexpected_initial_tasks");
                ("running", None, json!(["dispatch","start",{
                    "run_id":run,"stage":stage.id,"state":stage.stage_id,"from":expected.status.to_string()
                }]))
            }
            Self::Initial(_, approval) => {
                ensure!(prior.is_null(), "initial_gate_already_exists");
                let event = request(pg, store, expected, stage, approval).await?;
                ("waiting_approval", None, event)
            }
            Self::Manual(_, approval) => {
                ensure!(
                    prior["status"] == "pending" || prior["status"] == "running",
                    "gate_stage_not_pending"
                );
                let event = request(pg, store, expected, stage, approval).await?;
                ("waiting_approval", None, event)
            }
        };
        // The parent claim and both run images remain locked. Never publish
        // a checkpoint for a different state, snapshot or cancelled run.
        let changed=sqlx::query(
            "UPDATE public.publication_guards SET facts=facts ||
                CASE WHEN relation='control_runs' THEN jsonb_build_object('status',$9::text,'completed_at',$3::text)
                     ELSE jsonb_build_object('status',$9::text) END
             WHERE store_id=$1 AND identity=$2 AND relation IN ('control_runs','runs')
               AND facts->>'status'=$4 AND facts->>'current_state' IS NOT DISTINCT FROM $5
               AND facts->>'workflow_snapshot_hash' IS NOT DISTINCT FROM $6
               AND facts->>'catalog_snapshot_hash' IS NOT DISTINCT FROM $7
               AND facts->>'idea_id'=$8 AND facts->>'cancellation_requested_at' IS NULL")
            .bind(&store.id).bind(&run).bind(&stamp).bind(expected.status.to_string())
            .bind(&expected.current_state).bind(&expected.workflow_snapshot_hash)
            .bind(&expected.catalog_snapshot_hash).bind(expected.idea_id.to_string())
            .bind(target).execute(&mut *pg).await?;
        ensure!(changed.rows_affected() == 2, "checkpoint_run_changed");
        let (revision, status, current, completed) =
            progress::record_revision(pg, store, &run, store.execution_confirmed(), None).await?;
        ensure!(
            status == target && current == expected.current_state && completed == stamp,
            "stage_checkpoint_mismatch"
        );
        Ok((revision, event))
    }
}

/// The compact writer only inserts the request, attempt and inbox guards.
/// A proposal also needs the approval version and human publication, both
/// created by the relational approvals insert in the same transaction.
pub(super) async fn needs_proposal_pin(store: &Store, run: &Run) -> Result<bool> {
    crate::review_storage::bounded(
        sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM public.workflow_output_versions
               WHERE store_id=$1 AND run_id=$2 AND name='proposal_current')",
        )
        .bind(&store.id)
        .bind(run.id.to_string())
        .fetch_one(&store.pg),
    )
    .await
}

async fn request(
    pg: &mut PgConnection,
    store: &Store,
    run: &Run,
    stage: &StageExecution,
    approval: &Approval,
) -> Result<Value> {
    ensure!(
        approval.run_id == run.id
            && approval.stage_id == stage.stage_id
            && stage.stage_type.as_deref() == Some("manual_gate")
            && stage.run_id == run.id
            && run.current_state.as_ref() == Some(&stage.stage_id)
            && approval.stage_id != "state_9_blocker_boundary_approval"
            && approval.decision == ApprovalDecision::Requested
            && approval.decided_at.is_none()
            && approval.comment.is_none()
            && approval.expires_at.is_none(),
        "invalid_manual_gate"
    );
    use domain::human_presentations::{contract_from_snapshot, PresentationContract};
    ensure!(
        !matches!(
            contract_from_snapshot(run.workflow_snapshot_json.as_deref(), &stage.stage_id),
            Ok(PresentationContract::ImmutableV1)
        ),
        "presentation_request_required"
    );
    // Match the exact current attempt and preserve the original FIFO tie
    // breaker. Neither an unlinked request nor a second pending decision
    // may replace an existing grant.
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1,5))")
        .bind(&store.id)
        .execute(&mut *pg)
        .await?;
    let ordinal:i64=sqlx::query_scalar(
        "SELECT COALESCE(MAX((facts->>'rowid')::bigint),0)+1 FROM public.publication_guards
         WHERE store_id=$1 AND relation='approvals'
         HAVING $2=(SELECT identity FROM public.publication_guards
            WHERE store_id=$1 AND relation='stage_executions'
              AND facts->>'run_id'=$3 AND facts->>'stage_id'=$4
            ORDER BY (facts->>'rowid')::bigint DESC LIMIT 1)
          AND NOT EXISTS (SELECT 1 FROM public.workflow_output_versions
             WHERE store_id=$1 AND run_id=$3 AND name='proposal_current')
          AND NOT EXISTS (SELECT 1 FROM public.publication_guards
             WHERE store_id=$1 AND relation IN ('control_approvals','approvals')
              AND facts->>'run_id'=$3 AND facts->>'stage_id'=$4
              AND facts->>'decision' IN ('requested','pending'))
          AND EXISTS (SELECT 1 FROM public.publication_guards WHERE store_id=$1 AND relation='control_runs'
             AND identity=$3 AND facts->>'workflow_title'=$5)")
        .bind(&store.id).bind(stage.id.to_string()).bind(run.id.to_string())
        .bind(&stage.stage_id).bind(&run.workflow_title).fetch_optional(&mut *pg).await?
        .context("manual_gate_predecessor_changed")?;
    let at = approval.requested_at.to_rfc3339();
    let mut row = serde_json::to_value(approval)?;
    row["requested_at"] = at.clone().into();
    row["repaired_at"] = Value::Null;
    let proof = json!({"id":approval.id,"run_id":run.id,"stage_id":stage.stage_id,"decision":"requested",
        "decided_at":null,"rowid":ordinal});
    let binding = json!({"approval_id":approval.id,"stage_execution_id":stage.id});
    let inbox = json!({"approval_id":approval.id,"run_id":run.id,"stage_id":stage.stage_id,
        "workflow_title":run.workflow_title,"requested_at":at,"expires_at":null,"updated_at":at});
    sqlx::query("INSERT INTO public.publication_guards(store_id,relation,identity,facts) VALUES
        ($1,'control_approvals',$2,$3::jsonb),($1,'approvals',$2,$4::jsonb),
        ($1,'workflow_gate_approval_attempts',$2,$5::jsonb),($1,'control_approval_inbox',$2,$6::jsonb)")
        .bind(&store.id).bind(approval.id.to_string()).bind(row.to_string()).bind(proof.to_string())
        .bind(binding.to_string()).bind(inbox.to_string()).execute(pg).await?;
    Ok(
        json!(["manual_gate","request",{"request":row,"stage":stage.id,"ordinal":ordinal,
        "from":run.status.to_string(),"inbox":inbox}]),
    )
}
