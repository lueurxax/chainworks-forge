//! PostgreSQL owns a grant from its frozen-plan check through the
//! journal, P083 lease, P081 audit, readbacks and continuation.
use crate::repos::scheduler::RefreshQueueSummariesResult;
use anyhow::Result;
use chrono::{DateTime, Utc};
use domain::{
    commands::{CallerContext, ResolveApprovalCmd},
    ids::StageExecutionId,
    provider::InvokeAgentCapacityConfig,
};

/// The engine supplies the redacted journal payload and the exact frozen
/// inputs it compiled. Only a manual gate with no post-approval task uses
/// this transition. The authenticated principal comes from CallerContext.
pub struct ApprovalGrant<'a> {
    pub command: &'a ResolveApprovalCmd,
    pub caller: &'a CallerContext,
    pub journal_id: &'a str,
    pub payload_json: &'a str,
    pub created_at: DateTime<Utc>,
    pub at: DateTime<Utc>,
    pub intent_hash: &'a str,
    pub workflow: &'a str,
    pub catalog: &'a str,
    pub catalog_path: Option<&'a str>,
    pub policy_mode: &'a str,
    pub fixture_version: &'a str,
    pub capacity: &'a InvokeAgentCapacityConfig,
}

pub struct Granted {
    pub stage: StageExecutionId,
    pub work_id: String,
    pub requested_mono_us: u64,
    pub scheduler: RefreshQueueSummariesResult,
}
use super::{Store, Tx};
use crate::{
    evidence_spool::sha256_hex,
    repos::{audit_log, scheduler},
    session_store::{authority::advance, progress},
    work_item::{WorkItem, WorkItemKind, WorkItemStatus},
    writer,
};
use anyhow::{ensure, Context};
use domain::commands::{ApprovalResolutionDecision, CallerSurface, PrincipalClass};
use serde_json::{json, Value};
use std::sync::Arc;
use uuid::Uuid;

const OP: &str = "command.ResolveApproval";

impl ApprovalGrant<'_> {
    fn validate(&self) -> Result<&str> {
        let c = self.command;
        let request = c
            .request_id
            .as_deref()
            .context("missing_operator_request_id")?;
        let uuid = Uuid::parse_str(request)?;
        ensure!(
            uuid.get_version_num() == 4
                && uuid.to_string() == request
                && uuid.get_variant() == uuid::Variant::RFC4122,
            "invalid_operator_request_id"
        );
        ensure!(
            self.caller.principal_class == PrincipalClass::Operator
                && !self.caller.principal_id.is_empty(),
            "forbidden: ResolveApproval requires operator principal"
        );
        ensure!(
            matches!(c.decision, ApprovalResolutionDecision::Approved)
                && c.stage_id != "state_9_blocker_boundary_approval"
                && self.caller.mcp_idempotency_key.is_none()
                && self.caller.mcp_idempotency_request_hash.is_none(),
            "unsupported_operator_grant"
        );
        let body: Value = serde_json::from_str(self.payload_json)?;
        let command = &body["ResolveApproval"];
        let expected = std::collections::BTreeMap::from([
            ("command", "approvals.resolve".to_owned()),
            ("approval_id", c.approval_id.to_string()),
            ("decision", "approve".to_owned()),
        ]);
        ensure!(
            self.intent_hash == sha256_hex(&serde_json::to_vec(&expected)?)
                && command["approval_id"] == c.approval_id.to_string()
                && command["run_id"] == c.run_id.to_string()
                && command["stage_id"] == c.stage_id
                && command["request_id"] == request
                && command["decision"] == "approved"
                && (command["rationale"].is_null() || command["rationale"] == "[REDACTED]"),
            "REQUEST_INTENT_MISMATCH: approval journal changed"
        );
        Ok(request)
    }
}

pub(crate) async fn execute(
    store: &Arc<Store>,
    g: &ApprovalGrant<'_>,
    paired: bool,
) -> Result<Granted> {
    try_execute(store, g, paired)
        .await?
        .context("approval_enriched_projection_required")
}

/// Select the general command transaction when the locked run owns rich
/// projection inputs. Only an explicit pre-settlement rollback can return
/// None. Source mismatches, failed writes and ambiguous commits stay errors.
pub(crate) async fn try_execute(
    store: &Arc<Store>,
    g: &ApprovalGrant<'_>,
    paired: bool,
) -> Result<Option<Granted>> {
    let request = g.validate()?;
    let (admission, mut tx) =
        super::operator::Admission::enter(store, OP, g.command.run_id, g.journal_id).await?;
    let c = g.command;
    let key = c.run_id.to_string();
    let approval = c.approval_id.to_string();
    let at = g.at.to_rfc3339();
    // A gate imported into a pre-existing store may predate the first
    // progress row. Publish its initial checkpoint in a separate commit,
    // then validate the entire source again. Never replace or acknowledge
    // an existing progress revision in the decision transaction.
    for pass in 0..2 {
        super::transition::readback::lock_artifacts(&mut tx, &key).await?;
        super::operator::reserve(
            &mut tx,
            &g.caller.principal_id,
            request,
            "approvals.resolve",
            g.intent_hash,
        )
        .await?;
        let enriched: bool = sqlx::query_scalar(include_str!("grant/lock.sql"))
            .bind(&tx.id)
            .bind(&key)
            .bind(&c.stage_id)
            .bind(g.workflow)
            .bind(g.catalog)
            .bind(g.catalog_path)
            .bind(sha256_hex(g.workflow.as_bytes()))
            .bind(sha256_hex(g.catalog.as_bytes()))
            .bind("waiting_approval")
            .fetch_optional(&mut *tx.pg)
            .await?
            .context("approval_source_changed")?;
        crate::repos::review_source_access::search_postgres::bound_policy(
            &mut tx.pg,
            store,
            store.execution_confirmed(),
            &key,
        )
        .await?;
        if enriched {
            tx.pg.rollback().await?;
            return Ok(None);
        }
        let durable: Option<bool> = sqlx::query_scalar(
            "SELECT run_status='waiting_approval' AND current_state=$3 AND completed_at IS NULL
              AND applied_revision=revision
          FROM public.run_progress WHERE store_id=$1 AND run_id=$2 FOR UPDATE",
        )
        .bind(&tx.id)
        .bind(&key)
        .bind(&c.stage_id)
        .fetch_optional(&mut *tx.pg)
        .await?;
        if let Some(delivered) = durable {
            ensure!(delivered, "approval_checkpoint_not_delivered");
            break;
        }
        ensure!(pass == 0, "approval_checkpoint_missing");
        let checkpoint = super::transition::readback::readback_locked(&mut tx, &key)
            .await?
            .context("approval_import_ineligible")?;
        let (version, status, state, end) =
            progress::record_revision(&mut tx.pg, store, &key, store.execution_confirmed(), None)
                .await?;
        ensure!(
            version == 1
                && status == "waiting_approval"
                && state.as_ref() == Some(&c.stage_id)
                && end.is_none(),
            "imported_approval_changed"
        );
        let applied=sqlx::query("UPDATE public.run_progress SET applied_revision=1
           WHERE store_id=$1 AND run_id=$2 AND run_status='waiting_approval' AND current_state=$3
           AND revision=1 AND applied_revision=0 AND completed_at IS NULL
           AND EXISTS(SELECT 1 FROM public.publication_guards i JOIN public.publication_guards b USING(store_id,identity)
             WHERE i.store_id=$1 AND i.relation='control_approval_inbox' AND i.identity=$4 AND i.facts->>'run_id'=$2
               AND i.facts->>'stage_id'=$3 AND b.relation='workflow_gate_approval_attempts'
               AND b.facts->>'approval_id'=$4 AND EXISTS(SELECT 1 FROM public.publication_guards s
                 WHERE s.store_id=i.store_id AND s.relation='control_stage_summaries'
                 AND s.identity=b.facts->>'stage_execution_id' AND s.facts->>'run_id'=$2
                 AND s.facts->>'status'='waiting_approval' AND s.facts->>'stage_id'=$3
                 AND s.facts->>'has_pending_approval'='1'))")
        .bind(&tx.id).bind(&key).bind(&c.stage_id).bind(&approval).execute(&mut *tx.pg).await?;
        ensure!(
            applied.rows_affected() == 1,
            "imported_approval_not_materialized"
        );
        super::transition::readback::finish(tx, vec![checkpoint], paired).await?;
        tx = super::standalone(store).await?;
    }
    let stage: String = sqlx::query_scalar(include_str!("grant/settle.sql"))
        .bind(&tx.id)
        .bind(&approval)
        .bind(&key)
        .bind(&c.stage_id)
        .bind(&at)
        .bind(&c.rationale)
        .fetch_optional(&mut *tx.pg)
        .await?
        .context("approval_attempt_changed")?;
    let stage = stage.parse::<StageExecutionId>()?;
    super::transition::readback::readback_locked(&mut tx, &key)
        .await?
        .context("approval_readback_unavailable")?;
    let admission = admission.order(&mut tx).await?;
    let work_id = Uuid::new_v4().to_string();
    let requested_mono_us = writer::owner::trace_mono_us();
    advance::insert(
        &mut tx.pg,
        &tx.id,
        &WorkItem {
            id: work_id.clone(),
            kind: WorkItemKind::AdvanceRun,
            payload_json: json!({"run_id":key}).to_string(),
            status: WorkItemStatus::Pending,
            run_id: Some(c.run_id),
            stage_id: None,
            created_at: g.at,
            scheduled_at: g.at,
            attempt_count: 0,
            last_error: None,
        },
    )
    .await?;
    super::transition::readback::health(&mut tx.pg, &tx.id).await?;
    let scheduler =
        scheduler::owner::refresh_in(&mut tx.pg, store, g.capacity, g.at, OP, 0, None, None)
            .await?;
    receipts(&mut tx, g, request, &work_id).await?;
    audit(&mut tx, g).await?;
    admission.commit(tx).await?;
    Ok(Some(Granted {
        work_id,
        stage,
        requested_mono_us,
        scheduler,
    }))
}

async fn receipts(
    tx: &mut Tx,
    g: &ApprovalGrant<'_>,
    request: &str,
    work: &str,
) -> Result<(Value, Value)> {
    let c = g.command;
    let caller = g.caller;
    let outcome = json!({
        "approval_id":c.approval_id,"run_id":c.run_id,"stage_id":c.stage_id,"decision":"approve",
        "advance_work_item_id":work,"journal_id":g.journal_id,"request_id":request
    });
    super::operator::Receipt {
        caller,
        journal_id: g.journal_id,
        payload_json: g.payload_json,
        created_at: g.created_at,
        at: g.at,
        intent_hash: g.intent_hash,
        request,
        run_id: c.run_id,
        command: "approvals.resolve",
        kind: "ResolveApproval",
        lifetime: 300,
    }
    .save(tx, outcome)
    .await
}

async fn audit(tx: &mut Tx, g: &ApprovalGrant<'_>) -> Result<Value> {
    let caller = g.caller;
    let c = g.command;
    let (transport, row) = match caller.surface {
        CallerSurface::Graphql => (
            "graphql_mutation",
            "p081.ui_operator.graphql_mutation.approval_action",
        ),
        CallerSurface::Mcp => (
            "mcp_tools_call",
            "p081.agent_operator.mcp_tools_call.command",
        ),
    };
    let id = Uuid::now_v7().to_string();
    let payload=json!({"approval_id":c.approval_id,"run_id":c.run_id,"stage_id":c.stage_id,"decision":"approve"}).to_string();
    let stamp = g.at.timestamp_millis();
    let entry = audit_log::AuditEntry {
        id: &id,
        request_id: caller
            .request_id
            .as_deref()
            .filter(|s| !s.is_empty())
            .unwrap_or(g.journal_id),
        timestamp_ms: stamp,
        event_type: "approval_resolved",
        principal_id: Some(&caller.principal_id),
        principal_class: Some("operator"),
        caller_class: caller.caller_class.as_deref(),
        token_id: caller.token_id.as_deref(),
        transport,
        action_attempted: "approveApproval",
        decision: "allow",
        denial_reason_code: None,
        row_id: Some(row),
        env_gate_state: None,
        source_ip_hash_or_local_process_id: None,
        boundary_policy_mode: g.policy_mode,
        fixture_version: g.fixture_version,
        payload: &payload,
        original_payload_bytes: None,
        diagnostic_truncated: false,
        checkpoint_id: None,
        created_at_ms: stamp,
    };
    audit_log::postgres::append_in(tx, &entry)
        .await
        .context("audit_log append failed: failing closed per P081")
}

// Only paired projections consume this receipt. They cannot acknowledge
// an operator command, allocate a new wake or call the scheduler.
