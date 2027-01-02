//! One operator command holds the run permit and scheduler until its
//! PostgreSQL decision and continuation have a definite commit outcome.
use super::{Store, Tx};
use crate::{session_store::progress, write_class::WriteLane, writer};
use anyhow::{ensure, Result};
use chrono::{DateTime, Utc};
use domain::{commands::CallerContext, ids::RunId};
use serde_json::{json, Value};
use std::sync::Arc;

pub(super) struct Admission {
    operation: &'static str,
    fingerprint: String,
    locking: std::time::Instant,
    permit: progress::TransitionPermit,
    turn: tokio::sync::OwnedRwLockReadGuard<()>,
    deadline: tokio::time::Instant,
}

pub(super) struct Ordered {
    admission: Admission,
    order: tokio::sync::OwnedMutexGuard<()>,
}
impl Admission {
    pub(super) async fn enter(
        store: &Arc<Store>,
        operation: &'static str,
        run_id: RunId,
        journal_id: &str,
    ) -> Result<(Self, Tx)> {
        let op = writer::class_a_operation(operation, WriteLane::OperatorCommand, journal_id);
        op.validate()
            .map_err(|why| anyhow::anyhow!("invalid_operator_command: {}", why.as_str()))?;
        let fingerprint = writer::hash_idempotency_key(journal_id);
        let queued_mono_us = writer::owner::trace_mono_us();
        let queued = std::time::Instant::now();
        let deadline = tokio::time::Instant::now() + op.deadline;
        tracing::debug!(target:"db::pool", db_operation=operation, write_id_hash=%fingerprint,
        event_mono_us=queued_mono_us, "PostgreSQL command queued");
        let admission = tokio::time::timeout_at(deadline, async {
            let permit = progress::command_permit(store, run_id).await?;
            let progress_ready_us = writer::owner::trace_mono_us();
            // Acquire before publication, just like exclusive scheduler writers.
            // The queue ends when we can start the actual PostgreSQL transaction.
            let turn = store.scheduler.clone().read_owned().await;
            let locking = std::time::Instant::now();
            tracing::debug!(target:"db::pool", db_operation=operation, write_id_hash=%fingerprint,
            queued_mono_us, progress_ready_us, event_mono_us=writer::owner::trace_mono_us(),
            queue_wait_ms=locking.duration_since(queued).as_millis() as u64,
            "PostgreSQL command executing");
            let tx = super::standalone(store).await?;
            anyhow::Ok((permit, turn, tx, locking))
        })
        .await
        .map_err(|_| writer::QueuedTransactionDeadline::Admission { context: operation })??;
        let (permit, turn, tx, locking) = admission;

        Ok((
            Self {
                operation,
                fingerprint,
                locking,
                deadline,
                permit,
                turn,
            },
            tx,
        ))
    }

    // Run-specific locks and projections precede this point. Only this
    // holder may allocate the wake and read the last scheduler revision.
    // Wait inside the original admission budget. Count this wait and all
    // preparation since checkout in the physical lock measurement.
    pub(super) async fn order(self, tx: &mut Tx) -> Result<Ordered> {
        let start = writer::owner::trace_mono_us();
        let order =
            tokio::time::timeout_at(self.deadline, tx.store.operator_commit.clone().lock_owned())
                .await
                .map_err(|_| writer::QueuedTransactionDeadline::Admission {
                    context: self.operation,
                })?;
        if tokio::time::Instant::now() >= self.deadline {
            return Err(writer::QueuedTransactionDeadline::Admission {
                context: self.operation,
            }
            .into());
        }
        // A preceding COMMIT may have lost its reply after our source read.
        super::require_confirmed(&tx.store)?;
        tracing::debug!(target:"db::pool", db_operation=self.operation, write_id_hash=%self.fingerprint,
        ordering_started_us=start, event_mono_us=writer::owner::trace_mono_us(),
        write_lock_wait_ms=self.locking.elapsed().as_millis() as u64, busy_retries=0_u64,
        "PostgreSQL command locked");
        Ok(Ordered {
            admission: self,
            order,
        })
    }
}

impl Ordered {
    pub(super) async fn commit(self, tx: Tx) -> Result<()> {
        let Self { admission, order } = self;
        let Admission {
            permit,
            turn,
            operation,
            fingerprint,
            ..
        } = admission;
        // Retain every permit through COMMIT, including on waiter cancellation.
        tx.commit_traced(
            Some(Box::new(move || drop((permit, turn, order)))),
            None,
            Some(fingerprint.clone()),
        ).await?;
        tracing::debug!(target:"db::pool", db_operation=operation, write_id_hash=%fingerprint,
        event_mono_us=writer::owner::trace_mono_us(),
        "PostgreSQL command committed");

        Ok(())
    }
}

/// A fresh request cannot acquire an alias, failed intent or abandoned request.
/// Existing generations go through the recovery/replay policy before entry.
pub(super) async fn reserve(
    tx: &mut Tx,
    principal: &str,
    request: &str,
    command: &str,
    intent: &str,
) -> Result<()> {
    // Serialize both uniqueness predicates, including the same request
    // under a different tool and the same intent under a different request.
    // Order the two keys before locking. The next statement needs a fresh
    // READ COMMITTED snapshot if either reservation waited for a COMMIT.
    sqlx::query(
        "SELECT pg_advisory_xact_lock(k) FROM (
             VALUES
               (hashtextextended(jsonb_build_array('command-request'::text,$1::text,$2::text,$3::text)::text,0)),
               (hashtextextended(jsonb_build_array('command-intent'::text,$1::text,$2::text,$4::text,$5::text)::text,0))
         ) AS reservations(k) ORDER BY k",
    )
    .bind(&tx.id)
    .bind(principal)
    .bind(request)
    .bind(command)
    .bind(intent)
    .execute(&mut *tx.pg)
    .await?;
    let unique:bool=sqlx::query_scalar(
      "SELECT NOT EXISTS(SELECT 1 FROM public.publication_guards
          WHERE store_id=$1 AND relation IN ('control_command_request_aliases','control_command_idempotency')
           AND facts->>'principal_id'=$2 AND (facts->>'request_id'=$3
             OR (facts->>'command'=$5 AND facts->>'intent_hash'=$4
             AND facts->>'lease_state' IN ('pending','committed','failed'))))")
        .bind(&tx.id).bind(principal).bind(request).bind(intent).bind(command).fetch_one(&mut *tx.pg).await?;
    ensure!(
        unique,
        "IDEMPOTENCY_IN_FLIGHT: operator request or intent already reserved"
    );
    Ok(())
}

pub(in crate::session_store) fn validate_request_id<'a>(
    request_id: Option<&'a str>,
    missing: &str,
    invalid: &str,
) -> Result<&'a str> {
    use anyhow::Context;
    let request = request_id.with_context(|| missing.to_owned())?;
    let key = uuid::Uuid::parse_str(request)?;
    ensure!(
        key.get_version_num() == 4
            && key.get_variant() == uuid::Variant::RFC4122
            && key.to_string() == request,
        "{invalid}"
    );
    Ok(request)
}

pub(super) struct Receipt<'a> {
    pub caller: &'a CallerContext,
    pub journal_id: &'a str,
    pub payload_json: &'a str,
    pub created_at: DateTime<Utc>,
    pub at: DateTime<Utc>,
    pub intent_hash: &'a str,
    pub request: &'a str,
    pub run_id: RunId,
    pub command: &'a str,
    pub kind: &'a str,
    pub lifetime: i64,
}
impl Receipt<'_> {
    pub(super) async fn save(&self, tx: &mut Tx, outcome: Value) -> Result<(Value, Value)> {
        let caller = self.caller;
        let request = self.request;
        let at = Utc::now().to_rfc3339();
        let journal = json!({
            "id":self.journal_id,"command_type":self.kind,"payload_json":self.payload_json,
            "run_id":self.run_id,"created_at":self.created_at.to_rfc3339(),"completed_at":at,
            "result_status":"completed","error":null,"caller_surface":caller.surface.to_string(),
            "caller_principal_id":caller.principal_id,"caller_principal_class":caller.principal_class.to_string(),
            "caller_tool":caller.caller_tool,"request_id":caller.request_id,"caller_class":caller.caller_class,
            "mcp_idempotency_key":null,"boundary_row_id":caller.boundary_row_id
        });
        let lease = json!({
            "principal_id":caller.principal_id,"request_id":request,"command":self.command,
            "intent_hash":self.intent_hash,"lease_generation":1,"lease_state":"committed","acquired_at":self.at.to_rfc3339(),
            "expires_at":(self.at+chrono::Duration::seconds(self.lifetime)).to_rfc3339(),
            "committed_at":at,"outcome_json":outcome.to_string(),"failure_code":null
        });
        sqlx::query("INSERT INTO public.publication_guards(store_id,relation,identity,facts) VALUES
        ($1,'control_command_journal',$2,$3::jsonb),($1,'control_command_idempotency',$4,$5::jsonb)")
        .bind(&tx.id).bind(self.journal_id).bind(journal.to_string())
        .bind(json!([caller.principal_id,request,1]).to_string()).bind(lease.to_string())
        .execute(&mut *tx.pg).await?;
        Ok((journal, lease))
    }
}
