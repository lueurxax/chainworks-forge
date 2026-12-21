//! Full retry of a failed, side-effect-free, versioned manual gate. The
//! attempt, P091 authority and targeted advance are one operator decision.
use super::{
    operator,
    transition::{readback, stage},
    Store, Tx,
};
use crate::{
    evidence_spool::sha256_hex,
    repos::scheduler,
    session_store::{authority::advance, progress},
    work_item::{WorkItem, WorkItemKind, WorkItemStatus},
    writer,
};
use anyhow::{ensure, Context, Result};
use chrono::{DateTime, Utc};
use domain::{
    commands::{CallerContext, PrincipalClass, RetryStageCmd},
    ids::StageExecutionId,
    provider::InvokeAgentCapacityConfig,
    retry_authority::{RetryAuthorityEntryKind, RetryAuthorityState, RetryStageExecutionAuthority},
    stage::{StageExecution, StageSettlementKind, StageStatus},
};
use serde_json::{json, Value};
use std::sync::Arc;

const OP: &str = "command.RetryStage";

pub struct ManualRetry<'a> {
    pub command: &'a RetryStageCmd,
    pub source: StageExecutionId,
    pub caller: &'a CallerContext,
    pub journal_id: &'a str,
    pub payload_json: &'a str,
    pub created_at: DateTime<Utc>,
    pub at: DateTime<Utc>,
    pub intent_hash: &'a str,
    pub workflow: &'a str,
    pub catalog: &'a str,
    pub catalog_path: Option<&'a str>,
    pub capacity: &'a InvokeAgentCapacityConfig,
}

pub struct Retried {
    pub work_id: String,
    pub requested_mono_us: u64,
    pub scheduler: scheduler::RefreshQueueSummariesResult,
}

pub(crate) fn intent(command: &RetryStageCmd) -> Result<String> {
    ensure!(
        command.agent_execution_id.is_none()
            && !command.consume_quota_budget_now
            && command.legacy_discovery_override_policy.is_none()
            && command.legacy_discovery_override_reason.is_none()
            && command.operator_instruction.is_none()
            && !command.stage_id.is_empty()
            && uuid::Uuid::parse_str(&command.stage_id).is_err(),
        "manual_retry_scope_changed"
    );
    let fields = std::collections::BTreeMap::from([
        ("command", json!("stages.retry")),
        ("run_id", json!(command.run_id)),
        ("stage_id", json!(command.stage_id)),
        ("consume_quota_budget_now", json!(false)),
        ("legacy_discovery_override_policy", Value::Null),
        ("legacy_discovery_override_reason", Value::Null),
        ("operator_instruction", Value::Null),
    ]);
    Ok(sha256_hex(&serde_json::to_vec(&fields)?))
}

impl ManualRetry<'_> {
    fn validate(&self) -> Result<&str> {
        let c = self.command;
        let request = c
            .request_id
            .as_deref()
            .context("missing_retry_request_id")?;
        let key = uuid::Uuid::parse_str(request)?;
        ensure!(
            key.to_string() == request
                && key.get_version_num() == 4
                && key.get_variant() == uuid::Variant::RFC4122,
            "invalid_retry_request_id"
        );
        ensure!(
            self.caller.principal_class == PrincipalClass::Operator
                && !self.caller.principal_id.is_empty()
                && self.caller.mcp_idempotency_key.is_none()
                && self.caller.mcp_idempotency_request_hash.is_none(),
            "forbidden: manual retry requires operator"
        );
        let body: Value = serde_json::from_str(self.payload_json)?;
        let recorded: RetryStageCmd = serde_json::from_value(body["RetryStage"].clone())?;
        ensure!(
            intent(c)? == self.intent_hash
                && intent(&recorded)? == self.intent_hash
                && recorded.request_id == c.request_id,
            "REQUEST_INTENT_MISMATCH: retry journal changed"
        );
        Ok(request)
    }
}

async fn predecessor(tx: &mut Tx, g: &ManualRetry<'_>) -> Result<(Value, i64)> {
    let key = g.command.run_id.to_string();
    let source = g.source.to_string();
    let (before, proof): (String, String) = sqlx::query_as(include_str!("manual_retry/source.sql"))
        .bind(&tx.id)
        .bind(&key)
        .bind(&g.command.stage_id)
        .bind(&source)
        .fetch_optional(&mut *tx.pg)
        .await?
        .context("manual_retry_precondition_changed")?;
    let before: Value = serde_json::from_str(&before)?;
    let proof: Value = serde_json::from_str(&proof)?;
    let ordinal = proof["rowid"].as_i64().context("missing_stage_order")?;
    ensure!(
        stage::guard(&before, ordinal)? == proof,
        "stage_guard_mismatch"
    );
    Ok((before, ordinal))
}

async fn locked_source(
    store: &Arc<Store>,
    mut tx: Tx,
    g: &ManualRetry<'_>,
    request: &str,
    paired: bool,
) -> Result<(Tx, Value, i64)> {
    let c = g.command;
    let key = c.run_id.to_string();
    for pass in 0..2 {
        readback::lock_artifacts(&mut tx, &key).await?;
        operator::reserve(
            &mut tx,
            &g.caller.principal_id,
            request,
            "stages.retry",
            g.intent_hash,
        )
        .await?;
        sqlx::query(include_str!("grant/lock.sql"))
            .bind(&tx.id)
            .bind(&key)
            .bind(&c.stage_id)
            .bind(g.workflow)
            .bind(g.catalog)
            .bind(g.catalog_path)
            .bind(sha256_hex(g.workflow.as_bytes()))
            .bind(sha256_hex(g.catalog.as_bytes()))
            .bind("blocked")
            .fetch_optional(&mut *tx.pg)
            .await?
            .context("retry_source_changed")?;
        crate::repos::review_source_access::search_postgres::bound_policy(
            &mut tx.pg,
            store,
            store.execution_confirmed(),
            &key,
        )
        .await?;
        let (before, ordinal) = predecessor(&mut tx, g).await?;
        let durable:Option<bool>=sqlx::query_scalar(
            "SELECT run_status='blocked' AND current_state=$3 AND completed_at IS NULL AND applied_revision=revision
             FROM public.run_progress WHERE store_id=$1 AND run_id=$2 FOR UPDATE")
            .bind(&tx.id).bind(&key).bind(&c.stage_id).fetch_optional(&mut *tx.pg).await?;
        if let Some(delivered) = durable {
            ensure!(delivered, "retry_checkpoint_not_delivered");
            return Ok((tx, before, ordinal));
        }
        ensure!(pass == 0, "retry_checkpoint_missing");
        let change = readback::readback_locked(&mut tx, &key)
            .await?
            .context("retry_import_ineligible")?;
        let (rev, status, state, end) =
            progress::record_revision(&mut tx.pg, store, &key, store.execution_confirmed(), None)
                .await?;
        ensure!(
            rev == 1 && status == "blocked" && state.as_ref() == Some(&c.stage_id) && end.is_none(),
            "imported_retry_changed"
        );
        let applied=sqlx::query("UPDATE public.run_progress SET applied_revision=1
            WHERE store_id=$1 AND run_id=$2 AND revision=1 AND applied_revision=0 AND run_status='blocked'
            AND current_state=$3 AND completed_at IS NULL")
            .bind(&tx.id).bind(&key).bind(&c.stage_id).execute(&mut *tx.pg).await?;
        ensure!(
            applied.rows_affected() == 1,
            "retry_checkpoint_source_changed"
        );
        readback::finish(tx, vec![change], paired).await?;
        tx = super::standalone(store).await?;
    }
    anyhow::bail!("retry_checkpoint_missing")
}

pub(crate) async fn execute(
    store: &Arc<Store>,
    g: &ManualRetry<'_>,
    paired: bool,
) -> Result<Retried> {
    let request = g.validate()?;
    let c = g.command;
    let key = c.run_id.to_string();
    let (admission, tx) = operator::Admission::enter(store, OP, c.run_id, g.journal_id).await?;
    let (mut tx, before, ordinal) = locked_source(store, tx, g, request, paired).await?;
    let old: StageExecution = serde_json::from_value(before.clone())?;
    ensure!(
        old.id == g.source
            && old.run_id == c.run_id
            && old.stage_id == c.stage_id
            && old.status == StageStatus::Failed
            && old.stage_type.as_deref() == Some("manual_gate")
            && old.completed_at.is_some(),
        "manual_retry_source_changed"
    );
    let target = StageExecutionId::new();
    let work_id = target.to_string();
    let authority_id = format!("p091-retry-authority:{target}");
    let next = StageExecution {
        id: target,
        attempt_number: old
            .attempt_number
            .checked_add(1)
            .context("attempt_overflow")?,
        status: StageStatus::Pending,
        settlement_kind: None,
        started_at: g.at,
        completed_at: None,
        retry_reason: Some("operator_retry".into()),
        evidence_packet_json: None,
        recovery_snapshot_json: None,
        validation_failure_json: None,
        ..old
    };
    let mut skipped = before.clone();
    skipped["status"] = json!("skipped");
    skipped["settlement_kind"] = json!(StageSettlementKind::Skipped);
    skipped["completed_at"] = g.at.to_rfc3339().into();
    let next_image = stage::Edit::Insert(&next).apply(&Value::Null)?;
    let next_ordinal = stage::next_ordinal(&mut tx.pg, &tx.id).await?;
    let changed=sqlx::query(
        "UPDATE public.publication_guards g SET facts=CASE
           WHEN relation='stage_executions' THEN $4::jsonb WHEN relation='control_stage_executions' THEN $5::jsonb
           ELSE facts||jsonb_build_object('status','running') END
         WHERE store_id=$1 AND ((relation IN ('control_runs','runs') AND identity=$2 AND facts->>'status'='blocked')
           OR (relation IN ('stage_executions','control_stage_executions') AND identity=$3 AND facts->>'status'='failed'))")
        .bind(&tx.id).bind(&key).bind(g.source.to_string()).bind(stage::guard(&skipped,ordinal)?.to_string())
        .bind(skipped.to_string()).execute(&mut *tx.pg).await?;
    ensure!(changed.rows_affected() == 4, "retry_settlement_changed");
    let authority = RetryStageExecutionAuthority {
        id: authority_id.clone(),
        run_id: c.run_id,
        stage_id: c.stage_id.clone(),
        target_stage_execution_id: target,
        entry_kind: RetryAuthorityEntryKind::FullStageRetry,
        source_command_journal_id: Some(g.journal_id.into()),
        source_retry_work_item_id: Some(work_id.clone()),
        source_invoke_work_item_id: None,
        source_agent_execution_id: None,
        authority_state: RetryAuthorityState::Active,
        created_at: g.at,
        updated_at: g.at,
        terminal_reason: None,
    };
    let mut authority_row = serde_json::to_value(&authority)?;
    authority_row["created_at"] = g.at.to_rfc3339().into();
    authority_row["updated_at"] = g.at.to_rfc3339().into();
    let compact =
        json!({"run_id":key,"target_stage_execution_id":target,"authority_state":"active"});
    sqlx::query(
        "INSERT INTO public.publication_guards(store_id,relation,identity,facts) VALUES
        ($1,'control_stage_executions',$2,$3::jsonb),($1,'stage_executions',$2,$4::jsonb),
        ($1,'control_retry_stage_execution_authorities',$5,$6::jsonb),
        ($1,'retry_stage_execution_authorities',$5,$7::jsonb)",
    )
    .bind(&tx.id)
    .bind(&work_id)
    .bind(next_image.to_string())
    .bind(stage::guard(&next_image, next_ordinal)?.to_string())
    .bind(&authority_id)
    .bind(authority_row.to_string())
    .bind(compact.to_string())
    .execute(&mut *tx.pg)
    .await?;
    readback::readback_locked(&mut tx, &key)
        .await?
        .context("retry_readback_unavailable")?;
    let admission = admission.order(&mut tx).await?;
    let requested_mono_us = writer::owner::trace_mono_us();
    advance::insert(
        &mut tx.pg,
        &tx.id,
        &WorkItem {
            id: work_id.clone(),
            kind: WorkItemKind::AdvanceRun,
            status: WorkItemStatus::Pending,
            run_id: Some(c.run_id),
            stage_id: Some(c.stage_id.clone()),
            created_at: g.at,
            scheduled_at: g.at,
            attempt_count: 0,
            last_error: None,
            payload_json:
                json!({"schema_version":"advance_run_payload.v1","run_id":key,"stage_id":c.stage_id,
           "target_stage_execution_id":work_id,"retry_authority_id":authority_id,
           "source_stage_execution_id":g.source,"source_work_item_id":work_id,
           "enqueue_reason":"retry_stage","reason":"operator_full_stage_retry"})
                .to_string(),
        },
    )
    .await?;
    readback::health(&mut tx.pg, &tx.id).await?;
    let scheduler =
        scheduler::owner::refresh_in(&mut tx.pg, store, g.capacity, g.at, OP, 0, None, None)
            .await?;
    let outcome = json!({"command":"stages.retry","run_id":key,"stage_id":c.stage_id,
         "request_id":request,"journal_id":g.journal_id,"advance_work_item_id":work_id,
         "legacy_discovery_override_id":null,"retry_instruction_binding_id":null});
    operator::Receipt {
        caller: g.caller,
        journal_id: g.journal_id,
        payload_json: g.payload_json,
        created_at: g.created_at,
        at: g.at,
        intent_hash: g.intent_hash,
        request,
        run_id: c.run_id,
        command: "stages.retry",
        kind: "RetryStage",
        lifetime: 120,
    }
    .save(&mut tx, outcome)
    .await?;
    admission.commit(tx).await?;
    Ok(Retried {
        work_id,
        requested_mono_us,
        scheduler,
    })
}
