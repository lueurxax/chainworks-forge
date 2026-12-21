//! A successful forward transition owns its cursor, current state, progress
//! and exactly one successor. A retried parent finds that successor by its
//! original identity, even after its first reply was lost.
use super::{REMOTE_DEADLINE, get, open, require_confirmed};
use crate::{
    evidence_spool::sha256_hex,
    repos::workflow_conflicts,
    session_store::{Store, authority::advance, progress},
    work_item::{WorkItem, WorkItemKind, WorkItemStatus},
    writer::owner,
};
use anyhow::{Context, Result, ensure};
use domain::{
    ids::RunId,
    run::{Run, RunStatus},
    workflow_conflict::WorkflowTransitionCursorRecord as Cursor,
};
use serde_json::{Value, json};
use sqlx::{PgConnection, PgPool};
use std::future::Future;

fn compiled(run: &Run) -> Result<workflow::plan::RunPlan> {
    compile_frozen(run, run.agent_catalog_yaml_path.as_deref().context("missing_snapshot_path")?)
}

fn compile_frozen(run: &Run, catalog_path: &str) -> Result<workflow::plan::RunPlan> {
    let workflow = run.workflow_snapshot_json.as_deref().context("missing_workflow_snapshot")?;
    let catalog = run.catalog_snapshot_json.as_deref().context("missing_catalog_snapshot")?;
    ensure!(
        run.workflow_snapshot_hash.as_deref() == Some(sha256_hex(workflow.as_bytes()).as_str())
            && run.catalog_snapshot_hash.as_deref() == Some(sha256_hex(catalog.as_bytes()).as_str()),
        "transition_snapshot_changed"
    );
    let plan = workflow::compiler::compile_from_snapshot_json(
        workflow,
        catalog,
        catalog_path,
    )?;
    ensure!(plan.versioned_outputs, "transition_requires_versioned_inputs");
    Ok(plan)
}

pub(crate) mod continuation;
pub(super) mod gate;
pub(crate) mod initial;
pub(crate) mod readback;
mod pin;
pub(crate) mod stage;
pub use stage::{pending_settlement, PublishedTasks};
pub(crate) mod tasks;
#[cfg(test)]
mod tests;

tokio::task_local! { static PARENT: WorkItem; }

#[derive(Debug, thiserror::Error)]
#[error("transition_publication_pending")]
pub struct PublicationPending(#[source] pub anyhow::Error);

fn transport(error: anyhow::Error) -> anyhow::Error {
    if progress::unavailable(&error) {
        PublicationPending(error).into()
    } else {
        error
    }
}

pub async fn with_parent<F: Future>(item: &WorkItem, operation: F) -> F::Output {
    PARENT.scope(item.clone(), operation).await
}

fn child_id(store: &Store, item: &WorkItem) -> Result<String> {
    successor_id(&store.id, &item.id)
}

fn successor_id(store_id: &str, parent: &str) -> Result<String> {
    let digest = sha256_hex(&serde_json::to_vec(&("state_transition", store_id, parent))?);
    Ok(uuid::Uuid::parse_str(&digest[..32])?.to_string())
}

fn check_owner(pool: &PgPool, item: &WorkItem, run: RunId) -> Result<owner::WriteOwner> {
    let active = owner::active_advance(pool)?.context("missing_transition_owner")?;
    validate_claim(&active, item, run)?;
    Ok(active)
}

fn validate_claim(active: &owner::WriteOwner, item: &WorkItem, run: RunId) -> Result<()> {
    ensure!(
        !active.cancelled()
            && !active.drained()
            && item.kind == WorkItemKind::AdvanceRun
            && item.status == WorkItemStatus::Running
            && item.run_id == Some(run)
            && item.attempt_count > 0
            && item.id == active.key().item_id
            && item.attempt_count == active.key().attempt
            && domain::retry_authority::AdvanceRunPayloadV1::parse_json(&item.payload_json)?.run_id
                == run,
        "transition_claim_mismatch"
    );
    Ok(())
}

/// A durable continuation is also the receipt for a lost parent response.
/// Reconcile before evaluating the new state, which belongs to the child.
pub async fn already_committed(pool: &PgPool, item: &WorkItem, run: RunId) -> Result<bool> {
    reconcile(pool, item, run).await.map_err(transport)
}

async fn reconcile(pool: &PgPool, item: &WorkItem, run: RunId) -> Result<bool> {
    if item.attempt_count <= 1 {
        return Ok(false);
    }
    let Some(store) = get(pool) else {
        return Ok(false);
    };
    let Some(_) = owner::active_advance(pool)? else {
        return Ok(false);
    };
    check_owner(pool, item, run)?;
    if super::require_known(&store).is_err() {
        // Wait for the disconnected transaction to finish before looking up
        // the successor. A control rollback must also be reconciled here.
        drop(
            tokio::time::timeout(REMOTE_DEADLINE, super::writer(pool))
                .await?
                .map_err(PublicationPending)?
                .context("transition_owner_lost")?,
        );
    }
    let _admission = store.authority.native.access.read().await;
    require_confirmed(&store).map_err(PublicationPending)?;
    let saved: Option<String> = tokio::time::timeout(REMOTE_DEADLINE,sqlx::query_scalar(
        "SELECT (SELECT CASE WHEN w.kind='advance_run' AND w.queue_rowid >= 4611686018427387904
                     AND w.run_id=$3 AND w.stage_id IS NULL THEN w.payload_json ELSE '{}' END
                   FROM public.work_items w WHERE w.store_id=s.store_id AND w.id IN ($5,'transition-export:'||$5))
         FROM public.session_stores s JOIN public.execution_frontiers f USING(store_id)
         JOIN public.work_items parent USING(store_id)
         WHERE s.store_id=$1 AND s.import_sha256=$2 AND parent.run_id=$3 AND parent.id=$4
           AND parent.kind='advance_run' AND parent.status='running' AND parent.attempt_count=$6
           AND parent.payload_json=$7 AND f.applied_seq=$8 AND parent.stage_id IS NOT DISTINCT FROM $9
           AND current_setting('synchronous_commit')='on'
           AND NOT EXISTS (SELECT 1 FROM public.publication_guards q
                    WHERE q.store_id=$1 AND q.relation='review_source_quarantine')"
    ).bind(&store.id).bind(&store.digest).bind(run.to_string()).bind(&item.id)
        .bind(child_id(&store,item)?).bind(item.attempt_count).bind(&item.payload_json)
        .bind(store.execution_confirmed()).bind(&item.stage_id).fetch_one(&store.pg)).await??;
    let Some(text) = saved else { return Ok(false) };
    let data: Value = serde_json::from_str(&text)?;
    ensure!(
        data["reason"] == "state_transition"
            && data["seal"] == seal(&store, &data)?
            && data["run_id"] == run.to_string()
            && data["parent"] == item.id
            && data["parent_sha256"] == sha256_hex(item.payload_json.as_bytes())
            && data["parent_attempt"]
                .as_i64()
                .is_some_and(|n| n > 0 && n < item.attempt_count)
            && data["from"].is_string()
            && data["to"].is_string()
            && data["from"] != data["to"],
        "transition_replay_conflict"
    );
    Ok(true)
}

fn seal(store: &Store, data: &Value) -> Result<String> {
    successor_seal(&store.id, data)
}

fn successor_seal(store_id: &str, data: &Value) -> Result<String> {
    let mut body = data.clone();
    body.as_object_mut()
        .context("invalid_transition_payload")?
        .remove("seal");
    Ok(sha256_hex(&serde_json::to_vec(&(store_id, body))?))
}

pub struct Basis {
    parent: WorkItem,
    store_id: String,
    policy: String,
    source: String,
    generation: i64,
    previous_cursor: Option<String>,
    approval: Option<Option<String>>,
    pin: Option<Value>,
    finishing: Option<PublishedTasks>,
}

/// Freeze policy bytes and the latest stage attempt *before* evaluating
/// transitions. The P113 pin may update the stage's evidence packet, but
/// cannot change the producer or generation under this selection.
pub async fn prepare(
    pool: &PgPool,
    run: &Run,
    state: &str,
    generation: Option<i64>,
) -> Result<Option<Basis>> {
    freeze(pool, run, state, generation)
        .await
        .map_err(transport)
}

async fn freeze(
    pool: &PgPool,
    run: &Run,
    state: &str,
    generation: Option<i64>,
) -> Result<Option<Basis>> {
    let Some(store) = get(pool) else {
        return Ok(None);
    };
    if owner::active_advance(pool)?.is_none() {
        return Ok(None);
    }
    let parent = PARENT
        .try_with(Clone::clone)
        .context("transition_parent_required")?;
    check_owner(pool, &parent, run.id)?;
    capture(&store, parent, run, state, generation).await.map(Some)
}

async fn capture(
    store: &Store, parent: WorkItem, run: &Run, state: &str, generation: Option<i64>,
) -> Result<Basis> {
    ensure!(
        run.status == RunStatus::Running
            && run.cancellation_requested_at.is_none()
            && run
                .current_state
                .as_deref()
                .is_none_or(|current| current == state),
        "transition_run_changed"
    );
    let _guard = store.authority.native.access.read().await;
    require_confirmed(&store).map_err(PublicationPending)?;
    let (policy,source,head,previous_cursor):(String,String,i64,Option<String>) =
        tokio::time::timeout(REMOTE_DEADLINE,sqlx::query_as(
        r#"SELECT p.facts::text,g.facts::text,
             COALESCE((SELECT MAX(generation) FROM public.workflow_output_generations
                      WHERE store_id=$1 AND run_id=$3),0),c.facts::text
           FROM public.session_stores s JOIN public.execution_frontiers f USING(store_id)
           JOIN public.publication_guards p ON p.store_id=s.store_id
             AND p.relation='review_source_access_policies' AND p.identity=$3
             AND p.facts->>'run_id'=$3 AND p.facts ?& ARRAY['version','rules_json']
           LEFT JOIN public.publication_guards c ON c.store_id=s.store_id
             AND c.relation='control_workflow_transition_cursors' AND c.identity=$3
           JOIN public.publication_guards a ON a.store_id=s.store_id
             AND a.relation='control_stage_executions' AND a.facts->>'run_id'=$3 AND a.facts->>'stage_id'=$4
           JOIN public.publication_guards g ON g.store_id=s.store_id
             AND g.relation='stage_executions' AND g.identity=a.identity
             AND g.facts->>'id'=a.identity AND a.facts @> (g.facts-'rowid')
           WHERE s.store_id=$1 AND s.import_sha256=$2 AND f.applied_seq=$5
             AND current_setting('synchronous_commit')='on'
             AND NOT EXISTS(SELECT 1 FROM public.publication_guards q WHERE q.store_id=$1
                      AND q.relation='review_source_quarantine')
           ORDER BY a.facts->'iteration' DESC,a.facts->'attempt_number' DESC,
             (a.facts->>'started_at') COLLATE "C" DESC,g.facts->'rowid' DESC LIMIT 1"#)
        .bind(&store.id).bind(&store.digest).bind(run.id.to_string()).bind(state)
        .bind(store.execution_confirmed()).fetch_one(&store.pg)).await?.context("transition_source_unavailable")?;
    ensure!(
        generation.is_none_or(|g| g == head),
        "transition_generation_changed"
    );
    Ok(Basis {
        parent,
        store_id: store.id.clone(),
        policy,
        source,
        generation: head,
        previous_cursor,
        approval: None,
        pin: None,
        finishing: None,
    })
}

fn destination(cursor: &Cursor) -> Result<&str> {
    let target = cursor
        .selected_next_state_id
        .as_deref()
        .context("missing_transition_target")?;
    ensure!(
        cursor.schema_version == Cursor::SCHEMA_VERSION
            && cursor.cursor_status == "graph_transition_selected"
            && cursor.resume_policy == "continue_from_selected_transition"
            && cursor.selected_transition_id.is_some()
            && cursor.candidate_transition_hash.is_some()
            && !target.is_empty()
            && target != cursor.current_state_id
            && cursor.conflict_id.is_none()
            && cursor.conflict_fingerprint.is_none()
            && cursor.terminal_failure_reason.is_none(),
        "invalid_transition"
    );
    Ok(target)
}

// The per-run publication lock orders concurrent changes to the generation.
// Lock the parent before updating either run image. A cancel or takeover which
// wins that row makes every subsequent mutation roll back.
async fn lock_source(conn: &mut PgConnection, store: &Store, run: RunId) -> Result<()> {
    let key = run.to_string();
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1 || ':' || $2,1))")
        .bind(&store.id)
        .bind(&key)
        .execute(&mut *conn)
        .await?;
    Ok(())
}

async fn select(
    conn: &mut PgConnection,
    store: &Store,
    basis: &Basis,
    run: &Run,
    cursor: &Cursor,
) -> Result<bool> {
    let target = destination(cursor)?;
    let parent = &basis.parent;
    let key = run.id.to_string();
    let coupled:bool=sqlx::query_scalar(
        r#"SELECT ((r.facts->>'chainworks_meta_root' IS NOT NULL AND b.facts->>'versioned_api'='0')
              OR EXISTS(SELECT 1 FROM public.publication_guards o WHERE o.store_id=$1
                   AND o.relation='control_artifact_contract_overrides' AND o.facts->>'active'='1'
                   AND o.facts->>'run_id'=$2 AND o.facts->>'expires_at_stage'=$3))
            FROM public.work_items w
            JOIN public.execution_frontiers f USING(store_id)
            JOIN public.publication_guards r ON r.store_id=w.store_id AND r.relation='control_runs' AND r.identity=$2
            JOIN public.publication_guards g ON g.store_id=w.store_id AND g.relation='runs' AND g.identity=$2
            JOIN public.publication_guards b ON b.store_id=w.store_id AND b.relation='control_run_snapshots' AND b.identity=$2
            JOIN public.publication_guards p ON p.store_id=w.store_id AND p.relation='review_source_access_policies' AND p.identity=$2
            LEFT JOIN public.publication_guards c ON c.store_id=w.store_id AND c.relation='control_workflow_transition_cursors' AND c.identity=$2
            WHERE w.store_id=$1 AND w.run_id=$2 AND w.id=$4 AND w.kind='advance_run'
              AND w.queue_rowid>=4611686018427387904 AND w.status='running' AND w.attempt_count=$5
              AND w.payload_json=$6 AND w.stage_id IS NOT DISTINCT FROM $7 AND f.applied_seq=$8
              AND NOT EXISTS (SELECT 1 FROM public.work_item_completions d WHERE d.store_id=$1 AND d.work_item_id=w.id)
              AND r.facts->>'id'=$2 AND r.facts->>'status'='running'
              AND r.facts->>'current_state' IS NOT DISTINCT FROM $9 AND r.facts ? 'current_state'
              AND r.facts->'cancellation_requested_at'='null'::jsonb AND r.facts->'completed_at'='null'::jsonb
              AND r.facts->>'idea_id'=$10 AND r.facts->>'workflow_snapshot_hash' IS NOT DISTINCT FROM $11
              AND r.facts->>'catalog_snapshot_hash' IS NOT DISTINCT FROM $12
              AND g.facts->'context_valid'='1'::jsonb AND g.facts->'context_version' IN ('null'::jsonb,'"v1"'::jsonb)
              AND r.facts @> (g.facts-'context_version'-'context_valid') AND g.facts->>'id'=$2
              AND b.facts->>'id'=$2 AND b.facts->>'versioned_api' IN ('0','1')
              AND b.facts->'workflow_snapshot_hash'=r.facts->'workflow_snapshot_hash'
              AND b.facts->'catalog_snapshot_hash'=r.facts->'catalog_snapshot_hash'
              AND p.facts=$13::jsonb AND c.facts IS NOT DISTINCT FROM $14::jsonb
              AND COALESCE((SELECT a.facts @> p.facts FROM public.publication_guards a WHERE
                a.store_id=$1 AND a.relation='control_review_source_access_policies' AND a.identity=$2),
                p.facts=jsonb_build_object('run_id',$2::text,'version',0,'rules_json',NULL))
              AND (SELECT COALESCE(MAX(generation),0) FROM public.workflow_output_generations
                    WHERE store_id=$1 AND run_id=$2)=$15
              AND (SELECT CASE WHEN a.facts @> (h.facts-'rowid') AND a.facts->>'id'=a.identity
                                 AND a.facts->>'status' IN ('completed','skipped') THEN h.facts END
                   FROM public.publication_guards a LEFT JOIN public.publication_guards h
                       ON h.store_id=a.store_id AND h.relation='stage_executions' AND h.identity=a.identity
                   WHERE a.store_id=$1 AND a.relation='control_stage_executions'
                     AND a.facts->>'run_id'=$2 AND a.facts->>'stage_id'=$16
                   ORDER BY a.facts->'iteration' DESC,a.facts->'attempt_number' DESC,
                     (a.facts->>'started_at') COLLATE "C" DESC,h.facts->'rowid' DESC LIMIT 1)=$17::jsonb
              AND NOT EXISTS(SELECT 1 FROM public.publication_guards q
                  WHERE q.store_id=$1 AND q.relation='review_source_quarantine')
            FOR UPDATE OF w,r,g FOR SHARE OF f,p,b"#)
        .bind(&store.id).bind(&key).bind(target).bind(&parent.id).bind(parent.attempt_count)
        .bind(&parent.payload_json).bind(&parent.stage_id).bind(store.execution_confirmed())
        .bind(&run.current_state).bind(run.idea_id.to_string()).bind(&run.workflow_snapshot_hash)
        .bind(&run.catalog_snapshot_hash).bind(&basis.policy).bind(&basis.previous_cursor)
        .bind(basis.generation).bind(&cursor.current_state_id).bind(&basis.source)
        .fetch_optional(&mut *conn).await?.context("transition_precondition_changed")?;
    if let Some(decision) = &basis.approval {
        crate::session_store::transition_inputs::check(
            conn,
            store,
            run.id,
            &cursor.current_state_id,
            basis.generation,
            Some(decision.as_deref()),
        )
        .await?;
    }
    let facts = workflow_conflicts::transition_facts(cursor)?;
    let (runs,cursors):(i64,i64)=sqlx::query_as(
        "WITH changed AS (
           UPDATE public.publication_guards SET facts=jsonb_set(facts,'{current_state}',to_jsonb($3::text))
            WHERE store_id=$1 AND identity=$2 AND relation IN ('control_runs','runs') RETURNING 1
         ), selected AS (
           INSERT INTO public.publication_guards AS current(store_id,relation,identity,facts)
           VALUES ($1,'control_workflow_transition_cursors',$2,$4::jsonb)
           ON CONFLICT(store_id,relation,identity) DO UPDATE SET facts=EXCLUDED.facts
             WHERE current.facts=$5::jsonb RETURNING 1)
         SELECT (SELECT COUNT(*) FROM changed),(SELECT COUNT(*) FROM selected)"
    ).bind(&store.id).bind(&key).bind(target).bind(facts.to_string()).bind(&basis.previous_cursor)
        .fetch_one(conn).await?;
    ensure!((runs, cursors) == (2, 1), "transition_cursor_conflict");
    Ok(coupled)
}

/// Close the exact retry authority before the child can run. Both the full
/// record and the active-only index must still refer to the selected attempt.
async fn retire_retry(
    conn: &mut PgConnection,
    store: &Store,
    basis: &Basis,
    cursor: &Cursor,
) -> Result<Option<String>> {
    let payload =
        domain::retry_authority::AdvanceRunPayloadV1::parse_json(&basis.parent.payload_json)?;
    let Some(target) = payload.target_stage_execution_id else {
        return Ok(None);
    };
    let authority = payload
        .retry_authority_id
        .context("missing_transition_authority")?;
    let source: Value = serde_json::from_str(&basis.source)?;
    ensure!(
        payload.stage_id.as_deref() == Some(&cursor.current_state_id)
            && source["id"] == target.to_string(),
        "transition_retry_target_changed"
    );
    let changed:(i64,i64)=sqlx::query_as(
        "WITH closed AS (
            UPDATE public.publication_guards r
            SET facts=r.facts || jsonb_build_object('authority_state','terminalized',
                'terminal_reason','target_stage_terminal','updated_at',$6::text)
            WHERE r.store_id=$1 AND r.identity=$2 AND r.relation='control_retry_stage_execution_authorities'
              AND r.facts->>'id'=$2 AND r.facts->>'run_id'=$3 AND r.facts->>'stage_id'=$4
              AND r.facts->>'target_stage_execution_id'=$5 AND r.facts->>'authority_state'='active'
              AND NOT EXISTS (SELECT 1 FROM public.publication_guards other WHERE other.store_id=$1
                AND other.relation=r.relation AND other.identity<>$2 AND other.facts->>'run_id'=$3
                AND other.facts->>'stage_id'=$4 AND other.facts->>'authority_state'='active')
            RETURNING 1
        ), retired AS (
            DELETE FROM public.publication_guards WHERE store_id=$1 AND identity=$2
              AND relation='retry_stage_execution_authorities'
              AND facts->>'run_id'=$3 AND facts->>'target_stage_execution_id'=$5 AND facts->>'authority_state'='active'
            RETURNING 1
        ) SELECT (SELECT COUNT(*) FROM closed),(SELECT COUNT(*) FROM retired)")
        .bind(&store.id).bind(&authority).bind(&cursor.run_id).bind(&cursor.current_state_id)
        .bind(target.to_string()).bind(cursor.updated_at.to_rfc3339()).fetch_one(conn).await?;
    ensure!(changed == (1, 1), "transition_authority_changed");
    Ok(Some(authority))
}

pub struct Commit {
    pub id: String,
    pub retired: Option<String>,
}

// The transition has already committed. Keep its barrier across a storage
// outage or a partial file replacement, then recheck the sealed cursor on
// the same child. A missing cursor or a policy failure still stops the run.
fn export_failure(error: anyhow::Error) -> anyhow::Error {
    if error.is::<std::io::Error>()
        || matches!(
            error.downcast_ref::<crate::review_storage::StorageError>(),
            Some(crate::review_storage::StorageError::Unavailable)
        )
    {
        PublicationPending(error).into()
    } else {
        transport(error)
    }
}

// All identifiers here are canonical UUIDs (with a fixed child prefix).
// Keep the original payload bytes last, without JSON normalization.
fn export_digest(store: &str, id: &str, run: &str, attempt: i64, payload: &str) -> String {
    sha256_hex(format!("{store}/{id}/{run}/{attempt}/{payload}").as_bytes())
}

/// The continuation carries any unfinished export or expiration work. Loss of
/// the parent's reply cannot skip those effects or create another successor.
pub async fn before_advance(pool: &PgPool, item: &WorkItem, run: RunId) -> Result<()> {
    let Some(store) = get(pool) else {
        return Ok(());
    };
    let data: Value = serde_json::from_str(&item.payload_json)?;
    let export = item.id.starts_with("transition-export:");
    if !export && (data["reason"] != "state_transition" || data.get("parent").is_none()) {
        return Ok(());
    }
    check_owner(pool, item, run)?;
    let mut parent = item.clone();
    parent.id = data["parent"]
        .as_str()
        .context("missing_transition_parent")?
        .into();
    ensure!(
        data["reason"] == "state_transition"
            && data["effects"] == export
            && child_id(&store, &parent)?
                == item
                    .id
                    .strip_prefix("transition-export:")
                    .unwrap_or(&item.id)
            && data["seal"] == seal(&store, &data)?
            && data["run_id"] == run.to_string(),
        "transition_successor_conflict"
    );
    if data["effects"] == true {
        let target = data["to"].as_str().context("missing_transition_target")?;
        let cursor = workflow_conflicts::get_transition_cursor(pool, run)
            .await
            .map_err(export_failure)?
            .context("transition_cursor_lost")?;
        ensure!(
            destination(&cursor)? == target
                && data["cursor_sha256"] == sha256_hex(&serde_json::to_vec(&cursor)?),
            "transition_effects_superseded"
        );
        crate::repos::artifact_contracts::expire_overrides_for_stage(pool, run, target)
            .await
            .map_err(export_failure)?;
        crate::repos::projections::publish_run_progress(pool, run)
            .await
            .map_err(export_failure)?;
        check_owner(pool, item, run)?.confirm_transition_export(export_digest(
            &store.id, &item.id, &run.to_string(), item.attempt_count, &item.payload_json,
        ))?;
    }
    Ok(())
}

pub(super) enum ParentReceipt {
    /// The orchestrator owns the lease through all post-commit effects.
    Worker,
    /// The detached operation has no external effects. Complete it atomically.
    Inline,
}

impl Basis {
    pub fn finishing(mut self, tasks: Option<PublishedTasks>) -> Self {
        self.finishing = tasks;
        self
    }

    pub fn with_writer_pin(mut self, pin: Option<Value>) -> Self {
        self.pin = pin;
        self
    }

    pub fn with_approval(mut self, approval: Option<Option<String>>) -> Self {
        self.approval = approval;
        self
    }

    pub async fn commit(self, pool: &PgPool, run: &Run, cursor: &Cursor) -> Result<Commit> {
        self.publish(pool, run, cursor).await.map_err(transport)
    }

    async fn publish(self, pool: &PgPool, run: &Run, cursor: &Cursor) -> Result<Commit> {
        let store = get(pool).context("transition_store_lost")?;
        let active = check_owner(pool, &self.parent, run.id)?;
        self.publish_claimed(store, active, run, cursor, ParentReceipt::Worker).await
    }

    async fn publish_claimed(
        mut self,
        store: std::sync::Arc<Store>,
        active: owner::WriteOwner,
        run: &Run,
        cursor: &Cursor,
        receipt: ParentReceipt,
    ) -> Result<Commit> {
        let target = destination(cursor)?;
        ensure!(
            store.id == self.store_id
                && cursor.run_id == run.id.to_string()
                && run
                    .current_state
                    .as_ref()
                    .is_none_or(|s| s == &cursor.current_state_id),
            "transition_binding_changed"
        );
        let permit = progress::transition_permit(&store, run.id).await?;
        let (mut tx, coupled, retired, _packet) = tokio::time::timeout(REMOTE_DEADLINE, async {
            let guard = store.authority.native.access.clone().read_owned().await;
            require_confirmed(&store).map_err(PublicationPending)?;
            let mut tx = open(store.clone(), guard).await?;
            // The exclusive run lock orders artifact registration, stage
            // settlement and selection alike. Never upgrade a shared lock.
            lock_source(&mut tx.pg, &store, run.id).await?;
            let finishing = self.finishing.take();
            if let Some(task) = &finishing {
                task.settle(&mut tx, &store, &mut self, run, cursor).await?;
            }
            let coupled = select(&mut tx.pg, &store, &self, run, cursor).await?;
            if matches!(receipt, ParentReceipt::Inline) {
                ensure!(!coupled && self.pin.is_none(), "transition_requires_export");
                if finishing.is_none() {
                    continuation::verify_grant(&mut tx.pg, &store, &self, run, cursor).await?;
                }
            }
            let retired = retire_retry(&mut tx.pg, &store, &self, cursor).await?;
            let packet = pin::write(&mut tx.pg, &store, &self, cursor).await?;
            Ok::<_, anyhow::Error>((tx, coupled, retired, packet))
        })
        .await
        .context("transition_preparation_timeout")??;
        let physical = active.permit();
        let run_id = run.id;
        let key = child_id(&store, &self.parent)?;
        let id = if coupled {
            format!("transition-export:{key}")
        } else {
            key
        };
        let mut payload = json!({"run_id":run_id,"reason":"state_transition",
            "from":cursor.current_state_id,"to":target,
            "parent":self.parent.id,"parent_attempt":self.parent.attempt_count,
            "parent_sha256":sha256_hex(self.parent.payload_json.as_bytes()),
            "cursor_sha256":sha256_hex(&serde_json::to_vec(cursor)?),"effects":coupled});
        // An export can itself commit the following edge and lose the
        // reply. Its original cursor must remain verifiable after replacement.
        if coupled {
            payload["export_cursor"] = serde_json::to_value(cursor)?;
        }
        payload["seal"] = seal(&store, &payload)?.into();
        let at = chrono::Utc::now();
        let item = WorkItem {
            id: id.clone(),
            run_id: Some(run_id),
            kind: WorkItemKind::AdvanceRun,
            stage_id: None,
            status: WorkItemStatus::Pending,
            attempt_count: 0,
            created_at: at,
            scheduled_at: at,
            last_error: None,
            payload_json: payload.to_string(),
        };
        let committed = tokio::time::timeout(REMOTE_DEADLINE, async {
            let revision = if coupled {
                None
            } else {
                Some(progress::record_transition(&mut tx.pg, &store, run_id, target).await?)
            };
            advance::insert(&mut tx.pg, &store.id, &item).await?;
            if matches!(receipt, ParentReceipt::Inline) {
                ensure!(crate::session_store::authority::advance_lifecycle::complete(
                    &mut tx.pg, &store.id, &self.parent.id, self.parent.attempt_count,
                    "running", &at.to_rfc3339(), None,
                ).await?, "grant_continuation_changed");
            }
            Ok::<_, anyhow::Error>(revision)
        })
        .await
        .context("transition_publish_timeout")??;
        require_confirmed(&store).map_err(PublicationPending)?;
        ensure!(!active.cancelled(), "advance_owner_cancelled");
        tx.commit(Some(Box::new(move || {
            let _retained = (permit, physical);
            if let Some(revision) = committed {
                progress::transition_committed(&store, run_id, revision);
            }
        })))
        .await
        .map_err(PublicationPending)?;
        Ok(Commit { id, retired })
    }
}
