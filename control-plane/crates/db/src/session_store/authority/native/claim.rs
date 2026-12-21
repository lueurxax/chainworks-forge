//! Claim the selected InvokeAgent attempt, its agent, preflight and source
//! ownership together. No new identity is allocated when a pending claim
//! returns from a pre-settlement retry.
use super::{begin, Tx};
use crate::{
    repos::{
        agent_execution_runtime_facts, agent_executions, artifact_contracts, work_items,
        workflow_outputs::OutputError,
    },
    work_item::{WorkItem, WorkItemKind, WorkItemStatus},
};
use anyhow::{ensure, Result};
use chrono::{DateTime, Utc};
use domain::{
    agent::{AgentExecution, AgentExecutionRuntimeFacts, AgentStatus, ArtifactSourceClaimState},
    artifact_contracts::{ArtifactSourceGenerationClaim, ArtifactSourceGenerationClaimKey},
    mediation::OwnerKind,
    provider::ProviderFamily,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sqlx::{Postgres, PgPool, Transaction};

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InvokeStart {
    pub execution: AgentExecution,
    pub facts: AgentExecutionRuntimeFacts,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Claim {
    item: WorkItem,
    payload: String,
    at: DateTime<Utc>,
    start: Option<InvokeStart>,
}

pub async fn claim_invoke(
    pool: &PgPool,
    item: &WorkItem,
    payload: &str,
    at: DateTime<Utc>,
    start: Option<&InvokeStart>,
) -> Result<Option<bool>> {
    let Some(tx) = begin(pool).await? else {
        return Ok(None);
    };
    Ok(Some(invoke(tx, item, payload, at, start, true).await?))
}

impl Claim {
    fn validate(&self) -> Result<ArtifactSourceGenerationClaimKey> {
        let w = &self.item;
        ensure!(
            w.kind == WorkItemKind::InvokeAgent
                && w.status == WorkItemStatus::Pending
                && w.attempt_count >= 0,
            OutputError::Scope
        );
        let mut original: Value = serde_json::from_str(&w.payload_json)?;
        let mut changed: Value = serde_json::from_str(&self.payload)?;
        let shared = changed.get("p058_claimed").ok_or(OutputError::Scope)?;
        let key: ArtifactSourceGenerationClaimKey =
            serde_json::from_value(shared["artifact_claim_key"].clone())?;
        let stage = key.stage_execution_id.ok_or(OutputError::Scope)?;
        ensure!(
            key.owner_kind == OwnerKind::StageExecution
                && key.owner_id == stage.to_string()
                && key.source_work_item_id == w.id
                // A legacy preclaim can lack the denormalized run column.
                // Require its unchanged payload and live claim under lock.
                && (Some(key.run_id) == w.run_id
                    || (w.run_id.is_none() && self.start.is_none() && w.attempt_count > 0
                        && original["run_id"] == key.run_id.to_string()
                        && self.payload == w.payload_json))
                && changed["stage_execution_id"] == stage.to_string()
                && changed["stage_id"].as_str() == w.stage_id.as_deref()
                && w.stage_id.is_some()
                && changed["run_id"] == key.run_id.to_string()
                && shared["agent_execution_id"] == key.agent_execution_id.to_string()
                && original.is_object()
                && original.get("p113_reviewer_assignment").is_none(),
            OutputError::Scope
        );
        if let Some(run) = original.get("run_id").filter(|r| !r.is_null()) {
            ensure!(*run == changed["run_id"], OutputError::Scope);
        }
        original["run_id"] = changed["run_id"].clone();
        if let Some(start) = &self.start {
            let a = &start.execution;
            let gen = a.session_generation_id.as_deref();
            ensure!(
                a.id == key.agent_execution_id
                    && start.facts.agent_execution_id == a.id
                    && a.status == AgentStatus::Running
                    && a.completed_at.is_none()
                    && a.started_at == self.at
                    && a.stage_execution_id == Some(stage)
                    && a.owner_kind.as_deref() == Some("stage_execution")
                    && a.owner_id.as_deref() == Some(&key.owner_id)
                    && Some(a.agent_id.as_str())
                        == changed["agent_id"].as_str().or(w.stage_id.as_deref())
                    && changed["provider"] == a.provider
                    && changed["model"] == json!(a.model)
                    && a.backend_profile_id.as_deref() == changed["backend_profile_id"].as_str()
                    && a.escalation_ledger_id.is_none()
                    && a.escalation_policy_id.is_none()
                    && original.get("p058_claimed").is_none()
                    && shared["session_generation_id"] == json!(gen)
                    && shared["session_policy_decision"]["generation"]["id"] == json!(gen),
                OutputError::Scope
            );
            changed.as_object_mut().unwrap().remove("p058_claimed");
        }
        // In particular, preserve the assignment, all frozen inputs and the
        // earlier policy pin. Only a fresh start may add a preclaim.
        ensure!(original == changed, OutputError::Scope);
        Ok(key)
    }

    fn source(
        &self,
        key: ArtifactSourceGenerationClaimKey,
        start: &InvokeStart,
    ) -> ArtifactSourceGenerationClaim {
        ArtifactSourceGenerationClaim {
            key,
            current_session_generation_id: start.execution.session_generation_id.clone(),
            claim_state: ArtifactSourceClaimState::Active,
            superseding_work_item_id: None,
            superseded_by_agent_execution_id: None,
            supersession_journal_id: None,
            superseded_at: None,
            closed_at: None,
            created_at: self.at,
            updated_at: self.at,
        }
    }
}

pub(crate) async fn invoke(
    mut tx: Tx,
    item: &WorkItem,
    payload: &str,
    at: DateTime<Utc>,
    start: Option<&InvokeStart>,
    project: bool,
) -> Result<bool> {
    use super::super::queue::{completion_runs, Lane};
    let claim = Claim {
        item: item.clone(),
        payload: payload.to_owned(),
        at,
        start: start.cloned(),
    };
    let key = claim.validate()?;
    if item.scheduled_at > at {
        return Ok(false);
    }
    // Selection may have preceded an export, completion hold or repair.
    // Re-evaluate the exact key after the dispatch lock, including all
    // duplicate run_id values in historical pending payloads.
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1,3))")
        .bind(&tx.id)
        .execute(&mut *tx.pg)
        .await?;
    use super::super::queue::EXPORT_OWED;
    let held = completion_runs("h", Lane::Invoke);
    let runs = completion_runs("w", Lane::Invoke);
    let query = format!(
        r#"
       SELECT w.created_at,w.scheduled_at FROM public.work_items w
        JOIN public.publication_guards r ON r.store_id=w.store_id AND r.relation='runs'
            AND r.identity=$3 AND r.facts->>'status'='running'
            AND r.facts->>'current_state'=w.stage_id AND r.facts->>'cancellation_requested_at' IS NULL
        JOIN public.publication_guards s ON s.store_id=w.store_id AND s.relation='stage_executions'
            AND s.identity=$8 AND s.facts->>'stage_id'=w.stage_id AND s.facts->>'run_id'=$3
            AND s.facts->>'status'='running' AND s.facts->>'completed_at' IS NULL
        WHERE w.store_id=$1 AND w.id=$2 AND w.run_id IS NOT DISTINCT FROM $10 AND w.stage_id=$4
           AND w.payload_json=$5 AND w.attempt_count=$6 AND w.last_error IS NOT DISTINCT FROM $7
           AND w.status='pending' AND w.kind='invoke_agent'
           AND NOT EXISTS(SELECT 1 FROM public.publication_guards q WHERE q.store_id=w.store_id
              AND (q.relation='review_source_quarantine' OR
                (q.relation='host_interruption_affected_executions' AND q.facts->>'agent_execution_id'=$9)))
           AND NOT EXISTS(SELECT 1 FROM public.work_items h WHERE h.store_id=w.store_id
             AND h.status='completion_pending'
             AND (h.kind='startup_repair' OR w.id='advance-after-invoke:'||h.id OR ({held}) && ({runs})))
           AND NOT EXISTS(SELECT 1 FROM public.work_items owed WHERE owed.store_id=w.store_id
             AND owed.kind='advance_run' AND starts_with(owed.id,'transition-export:')
             AND {EXPORT_OWED} AND ARRAY[owed.run_id] && ({runs}))
         FOR UPDATE OF w FOR SHARE OF r,s"#
    );
    let stamps: Option<(String, String)> = sqlx::query_as(sqlx::AssertSqlSafe(query.as_str()))
        .bind(&tx.id)
        .bind(&item.id)
        .bind(key.run_id.to_string())
        .bind(&item.stage_id)
        .bind(&item.payload_json)
        .bind(item.attempt_count)
        .bind(&item.last_error)
        .bind(&key.owner_id)
        .bind(key.agent_execution_id.to_string())
        .bind(item.run_id.map(|id| id.to_string()))
        .fetch_optional(&mut *tx.pg)
        .await?;
    let Some((created, scheduled)) = stamps else {
        return Ok(false);
    };
    if created.parse::<DateTime<Utc>>()? != item.created_at
        || scheduled.parse::<DateTime<Utc>>()? != item.scheduled_at
    {
        return Ok(false);
    }
    if let Some(start) = start {
        persist(&mut tx, &key, start).await?;
    } else if !owns(&mut tx, &key, payload).await? {
        return Ok(false);
    }
    let affected = sqlx::query(
        "UPDATE public.work_items SET status='running',started_at=$6,failed_at=NULL,
        last_error=NULL,attempt_count=attempt_count+1,payload_json=$7
        WHERE store_id=$1 AND id=$2 AND run_id IS NOT DISTINCT FROM $3 AND kind='invoke_agent' AND status='pending'
           AND payload_json=$4 AND attempt_count=$5",
    )
    .bind(&tx.id)
    .bind(&item.id)
    .bind(item.run_id.map(|id| id.to_string()))
    .bind(&item.payload_json)
    .bind(item.attempt_count)
    .bind(at.to_rfc3339())
    .bind(payload)
    .execute(&mut *tx.pg)
    .await?;
    ensure!(affected.rows_affected() == 1, OutputError::Scope);
    tx.commit(None).await?;
    Ok(true)
}

async fn owns(tx: &mut Tx, key: &ArtifactSourceGenerationClaimKey, payload: &str) -> Result<bool> {
    let value: Value = serde_json::from_str(payload)?;
    let claim = &value["p058_claimed"];
    let generation = claim["session_generation_id"].as_str().or_else(|| {
        claim
            .pointer("/session_policy_decision/generation/id")
            .and_then(Value::as_str)
    });
    if let Some(nested) = claim.pointer("/session_policy_decision/generation/id") {
        ensure!(nested.as_str() == generation, OutputError::Scope);
    }
    let owned=sqlx::query("SELECT 1 FROM public.publication_guards a
           JOIN public.publication_guards c ON c.store_id=a.store_id AND c.relation='artifact_source_generation_claims'
             AND c.facts->>'source_work_item_id'=$2 AND c.facts->>'agent_execution_id'=a.identity
             AND c.facts->>'owner_kind'='stage_execution' AND c.facts->>'owner_id'=$5
             AND c.facts->>'stage_execution_id'=$5 AND c.facts->>'run_id'=$3
             AND c.facts->>'claim_state'='active' AND c.facts->>'closed_at' IS NULL
             AND c.facts->>'superseding_work_item_id' IS NULL AND c.facts->>'superseded_at' IS NULL
             AND c.facts->>'superseded_by_agent_execution_id' IS NULL
             AND c.facts->>'current_session_generation_id' IS NOT DISTINCT FROM $6
           JOIN public.publication_guards p ON p.store_id=a.store_id AND p.relation='control_agent_executions'
             AND p.identity=a.identity AND p.facts->>'status' IS NULL
             AND p.facts->>'session_generation_id' IS NOT DISTINCT FROM $6
           WHERE a.store_id=$1 AND a.relation='agent_executions' AND a.identity=$4 AND a.facts->>'status'='running'
              AND a.facts->>'completed_at' IS NULL AND a.facts->>'stage_execution_id'=$5
              AND a.facts->>'owner_id'=$5 AND a.facts->>'owner_kind'='stage_execution'
              AND a.facts->>'agent_id'=$7 AND a.facts->>'provider'=$8
              AND NOT EXISTS(SELECT 1 FROM public.publication_settlements z
               WHERE z.store_id=$1 AND z.run_id=$3 AND z.agent_execution_id=$4)
           FOR SHARE OF a,c,p")
        .bind(&tx.id).bind(&key.source_work_item_id).bind(key.run_id.to_string())
        .bind(key.agent_execution_id.to_string()).bind(&key.owner_id).bind(generation)
        .bind(value["agent_id"].as_str().or_else(||value["stage_id"].as_str())).bind(value["provider"].as_str())
        .fetch_optional(&mut *tx.pg).await?;
    Ok(owned.is_some())
}

async fn persist(
    tx: &mut Tx,
    key: &ArtifactSourceGenerationClaimKey,
    start: &InvokeStart,
) -> Result<()> {
    let a = &start.execution;
    let agent = a.id.to_string();
    let mut runtime = agent_execution_runtime_facts::publication_image(&start.facts)?;
    for name in [
        "would_select_tier_id",
        "would_select_trigger_raw",
        "would_select_decision_json",
    ] {
        runtime[name] = Value::Null;
    }
    let guard = json!({
        "id":a.id,"agent_id":a.agent_id,"owner_id":a.owner_id,"owner_kind":a.owner_kind,
        "provider":a.provider,"stage_execution_id":a.stage_execution_id,"status":"running","completed_at":null
    });
    let family = ProviderFamily::canonicalize_known_alias(&a.provider);
    let schedule = json!({"id":a.id,"stage_execution_id":a.stage_execution_id,
        "provider_family":family,"provider":a.provider,"model":a.model});
    // Match insert_tx exactly. Attribution and transcript fields are set
    // only by the later accounting operation, never by a fresh claim.
    let mut control = serde_json::to_value(a)?;
    control["started_at"] = json!(a.started_at.to_rfc3339());
    control["lifecycle_status"] = json!("running");
    control["status"] = Value::Null;
    for name in [
        "total_cost_cents", "input_tokens", "output_tokens", "cached_input_tokens",
        "transcript_artifact_id", "actual_toolchain_mapping_diagnostics_json",
    ] {
        control[name] = Value::Null;
    }
    let mut live = serde_json::to_value(key)?;
    live["current_session_generation_id"] = json!(a.session_generation_id);
    let mut prior = live.clone();
    prior["superseded"] = json!(0);
    prior["pending_retry"] = Value::Null;
    live["claim_state"] = json!("active");
    live["created_at"] = json!(a.started_at.to_rfc3339());
    for name in [
        "closed_at",
        "superseded_at",
        "superseding_work_item_id",
        "superseded_by_agent_execution_id",
    ] {
        live[name] = Value::Null;
    }
    let compact_key = json!([agent, key.source_work_item_id]).to_string();
    let full_key = json!([
        key.run_id,
        key.owner_kind,
        key.owner_id,
        agent,
        key.source_work_item_id
    ])
    .to_string();
    // The full key owns the claim lifecycle. The two-column lookup only
    // exists during an active claim. Both views must see the same start.
    let detail = json!({
        "claim_state":"active", "created_at":live["created_at"], "updated_at":live["created_at"],
        "closed_at":null, "superseded_at":null, "superseding_work_item_id":null,
        "superseded_by_agent_execution_id":null, "supersession_journal_id":null
    });
    let records = json!([
        ["agent_executions", agent, guard],
        ["control_agent_executions", agent, control],
        ["control_scheduler_agents", agent, schedule],
        ["control_agent_execution_runtime_facts", agent, runtime],
        ["artifact_source_generation_claims", compact_key, live],
        ["control_artifact_source_generation_claims", full_key, prior],
        ["detail_artifact_source_generation_claims", full_key, detail]
    ]);
    // Supersession belongs to the same transition. A pending predecessor
    // becomes eligible for interrupted-output recovery only after this commit.
    // Order private draft predecessors by actual claim, even when timestamps
    // tie. Share the transactional counter with forge.save_agent_executions.
    let inserted=sqlx::query("WITH attempt_order AS (
         INSERT INTO public.publication_guards AS previous(store_id,relation,identity,facts)
          VALUES ($1,'ordinal','agent_executions',jsonb_build_object('value',1))
         ON CONFLICT(store_id,relation,identity) DO UPDATE SET
          facts=jsonb_build_object('value',(previous.facts->>'value')::bigint + 1)
         RETURNING facts->'value' AS n
       ), prior AS (
         UPDATE public.publication_guards SET facts=facts||'{\"pending_retry\":null,\"superseded\":1}'::jsonb
         WHERE store_id=$1 AND relation='control_artifact_source_generation_claims'
            AND facts->>'pending_retry'=$2 AND facts->>'superseded'='0' RETURNING identity
       ), retired AS (
         UPDATE public.publication_guards d SET facts=d.facts||jsonb_build_object(
            'claim_state','superseded','superseded_by_agent_execution_id',$4::text,'updated_at',$5::text)
         FROM prior p WHERE d.store_id=$1 AND d.identity=p.identity
            AND d.relation='detail_artifact_source_generation_claims'
            AND d.facts->>'claim_state'='superseded_pending_retry'
            AND d.facts->>'superseding_work_item_id'=$2 RETURNING d.identity)
         INSERT INTO public.publication_guards(store_id,relation,identity,facts)
          SELECT $1,d->>0,d->>1,
              CASE WHEN d->>0='control_agent_executions'
                   THEN (d->2)||jsonb_build_object('rowid',attempt_order.n)
                   ELSE d->2 END
           FROM jsonb_array_elements($3::jsonb) d CROSS JOIN attempt_order
           WHERE (SELECT count(*) FROM prior)=(SELECT count(*) FROM retired)
             AND NOT EXISTS(SELECT 1 FROM public.publication_guards live WHERE live.store_id=$1
            AND live.relation='artifact_source_generation_claims' AND live.facts->>'source_work_item_id'=$2)")
        .bind(&tx.id).bind(&key.source_work_item_id).bind(records.to_string())
        .bind(&agent).bind(a.started_at.to_rfc3339()).execute(&mut *tx.pg).await?;
    ensure!(inserted.rows_affected() == 7, OutputError::Scope);
    Ok(())
}
