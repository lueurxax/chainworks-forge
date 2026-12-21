//! An InvokeAgent claim and its session policy must agree before the ACP
//! handoff. The execution commit contains both guards and the runtime reason.
use super::{ArtifactSourceClaimState, ArtifactSourceGenerationClaimKey};
use crate::repos::{agent_execution_runtime_facts, workflow_outputs::OutputError};
use crate::session_store::authority::native;
use anyhow::{ensure, Result};
use chrono::{DateTime, Utc};
use domain::agent::AgentExecutionRuntimeFacts;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sqlx::{Postgres, PgPool, Transaction};

pub struct ClaimedSession<'a> {
    pub lineage: &'a str,
    pub generation: &'a str,
    pub checkpoint: Option<&'a str>,
    pub invocation_owner: &'a str,
    pub disposition: Option<&'a str>,
    pub reset_reason: Option<&'a str>,
    pub reuse_reason: &'a str,
    pub at: DateTime<Utc>,
}

impl ClaimedSession<'_> {
    /// Project the committed session choice onto the originally claimed bytes.
    /// Re-reading the current payload here would also adopt unrelated changes.
    pub fn apply_to_captured_attempt(
        &self,
        item: &mut crate::work_item::WorkItem,
        claim: &ArtifactSourceGenerationClaimKey,
        previous: Option<&str>,
    ) -> Result<()> {
        ensure!(
            item.id == claim.source_work_item_id && item.run_id == Some(claim.run_id),
            OutputError::Scope
        );
        let binding = Binding::new(claim, previous, Some(self));
        if let Some(change) = binding.payload_change(item.payload_json.clone(), item.attempt_count)? {
            item.payload_json = change.after;
        }
        Ok(())
    }
}

pub async fn bind_claimed_session(
    pool: &PgPool,
    claim: &ArtifactSourceGenerationClaimKey,
    previous_generation: Option<&str>,
    session: Option<&ClaimedSession<'_>>,
) -> Result<()> {
    let binding = Binding::new(claim, previous_generation, session);
    if let Some(tx) = native::begin(pool).await? {
        return binding.commit(tx, true).await;
    }
    let mut tx = crate::writer::begin_repository_transaction(
        pool,
        "artifact_contracts.bind_claimed_session",
    )
    .await?;
    let mut binding = binding;
    let (payload, attempt): (String, i64) = sqlx::query_as(
        "SELECT payload_json,attempt_count FROM work_items
         WHERE id=$1 AND run_id=$2 AND kind='invoke_agent' AND status='running'",
    )
    .bind(&claim.source_work_item_id)
    .bind(claim.run_id.to_string())
    .fetch_optional(&mut **tx)
    .await?
    .ok_or(OutputError::Scope)?;
    binding.payload = binding.payload_change(payload, attempt)?;
    apply(&mut tx, binding).await?;
    tx.commit().await
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Binding {
    claim: ArtifactSourceGenerationClaimKey,
    previous: Option<String>,
    lineage: Option<String>,
    generation: Option<String>,
    checkpoint: Option<String>,
    invocation_owner: Option<String>,
    disposition: Option<String>,
    reset_reason: Option<String>,
    reuse_reason: Option<String>,
    at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    payload: Option<PayloadChange>,
}

#[derive(Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct PayloadChange {
    attempt: i64,
    before: String,
    after: String,
}

impl Binding {
    pub(crate) fn new(
        claim: &ArtifactSourceGenerationClaimKey,
        previous: Option<&str>,
        session: Option<&ClaimedSession<'_>>,
    ) -> Self {
        Self {
            claim: claim.clone(),
            payload: None,
            previous: previous.map(str::to_owned),
            lineage: session.map(|s| s.lineage.to_owned()),
            generation: session.map(|s| s.generation.to_owned()),
            checkpoint: session.and_then(|s| s.checkpoint).map(str::to_owned),
            invocation_owner: session.map(|s| s.invocation_owner.to_owned()),
            disposition: session.and_then(|s| s.disposition).map(str::to_owned),
            reset_reason: session.and_then(|s| s.reset_reason).map(str::to_owned),
            reuse_reason: session.map(|s| s.reuse_reason.to_owned()),
            at: session.map_or_else(Utc::now, |s| s.at),
        }
    }

    // A retry reconstructs the claim from the durable work item. Neither alias
    // may outlive the generation it describes, even between claim and dispatch.
    fn payload_change(&self, before: String, attempt: i64) -> Result<Option<PayloadChange>> {
        let mut payload: Value = serde_json::from_str(&before)?;
        let claimed = payload.get_mut("p058_claimed").ok_or(OutputError::Scope)?;
        ensure!(
            claimed["agent_execution_id"] == self.claim.agent_execution_id.to_string(),
            OutputError::Scope
        );
        if let Some(key) = claimed.get("artifact_claim_key") {
            ensure!(
                *key == serde_json::to_value(&self.claim)?,
                OutputError::Scope
            );
        }
        let direct = claimed.get("session_generation_id");
        let nested = claimed.pointer("/session_policy_decision/generation/id");
        if let (Some(a), Some(b)) = (direct, nested) {
            ensure!(a == b, OutputError::Scope);
        }
        if let Some(prior) = nested.or(direct) {
            let id = prior.as_str().ok_or(OutputError::Scope)?;
            ensure!(
                Some(id) == self.previous.as_deref() || Some(id) == self.generation.as_deref(),
                OutputError::Scope
            );
        } else {
            ensure!(
                self.previous.is_none() || self.generation.is_none(),
                OutputError::Scope
            );
        }
        if let Some(id) = &self.generation {
            if direct == Some(&json!(id)) && nested == direct {
                return Ok(None);
            }
            ensure!(
                claimed
                    .get("session_policy_decision")
                    .is_none_or(Value::is_object)
                    && claimed
                        .pointer("/session_policy_decision/generation")
                        .is_none_or(Value::is_object),
                OutputError::Scope
            );
            claimed["session_generation_id"] = json!(id);
            claimed["session_policy_decision"]["generation"]["id"] = json!(id);
        } else {
            let object = claimed.as_object_mut().ok_or(OutputError::Scope)?;
            object.remove("session_generation_id");
            object.remove("session_policy_decision");
        }
        let after = serde_json::to_string(&payload)?;
        Ok((after != before).then_some(PayloadChange {
            attempt,
            before,
            after,
        }))
    }

    pub(crate) async fn commit(mut self, mut tx: native::Tx, project: bool) -> Result<()> {
        let c = &self.claim;
        let agent = c.agent_execution_id.to_string();
        let owner = c.owner_kind.to_string();
        let stage = c.stage_execution_id.map(|s| s.to_string());
        let patch = json!({
            "session_lineage_id":self.lineage,
            "session_generation_id":self.generation,
            "rehydrated_from_checkpoint_artifact_id":self.checkpoint,
            "invocation_owner_key":self.invocation_owner,
            "session_reuse_disposition":self.disposition,
            "session_reset_reason":self.reset_reason,
        });
        // The preclaim and the agent are both necessary. A previous session
        // generation on its own is not authority to replace another worker.
        let owned = sqlx::query_as::<_,(String,i64)>(
            "SELECT w.payload_json,w.attempt_count FROM public.work_items w
             JOIN public.publication_guards a ON a.store_id=w.store_id AND a.relation='agent_executions'
               AND a.identity=$4 AND a.facts->>'status'='running' AND a.facts->>'completed_at' IS NULL
               AND a.facts->>'owner_kind'=$5 AND a.facts->>'owner_id'=$6
               AND a.facts->>'stage_execution_id' IS NOT DISTINCT FROM $7
             WHERE w.store_id=$1 AND w.run_id=$2 AND w.id=$3 AND w.kind='invoke_agent' AND w.status='running'
               AND w.payload_json::jsonb#>>'{p058_claimed,agent_execution_id}'=$4
               AND NOT EXISTS(SELECT 1 FROM public.publication_guards h WHERE h.store_id=$1
                   AND h.relation='host_interruption_affected_executions' AND h.facts->>'agent_execution_id'=$4)
             FOR UPDATE OF w FOR SHARE OF a")
            .bind(&tx.id).bind(c.run_id.to_string()).bind(&c.source_work_item_id)
            .bind(&agent).bind(&owner).bind(&c.owner_id).bind(&stage)
            .fetch_optional(&mut *tx.pg).await?;
        let (payload, attempt) = owned.ok_or(OutputError::Scope)?;
        self.payload = self.payload_change(payload, attempt)?;
        if let Some(change) = &self.payload {
            let updated = sqlx::query(
                "UPDATE public.work_items SET payload_json=$6 WHERE store_id=$1
                AND id=$2 AND run_id=$3 AND kind='invoke_agent' AND status='running'
                AND attempt_count=$4 AND payload_json=$5",
            )
            .bind(&tx.id)
            .bind(&c.source_work_item_id)
            .bind(c.run_id.to_string())
            .bind(change.attempt)
            .bind(&change.before)
            .bind(&change.after)
            .execute(&mut *tx.pg)
            .await?;
            ensure!(updated.rows_affected() == 1, OutputError::Scope);
        }
        let bound = sqlx::query(
            "UPDATE public.publication_guards SET facts=facts || $3::jsonb
             WHERE store_id=$1 AND relation='control_agent_executions' AND identity=$2
               AND facts->>'status' IS NULL AND facts->>'stage_execution_id' IS NOT DISTINCT FROM $4
               AND (facts->>'session_generation_id' IS NOT DISTINCT FROM $5 OR facts @> $3::jsonb)",
        )
        .bind(&tx.id)
        .bind(&agent)
        .bind(patch.to_string())
        .bind(&stage)
        .bind(&self.previous)
        .execute(&mut *tx.pg)
        .await?;
        ensure!(bound.rows_affected() == 1, OutputError::Scope);
        let mut relations: Vec<String> = sqlx::query_scalar(
            "UPDATE public.publication_guards
             SET facts=facts || jsonb_build_object('current_session_generation_id',$8::text)
             WHERE store_id=$1 AND relation IN ('artifact_source_generation_claims','control_artifact_source_generation_claims')
               AND facts->>'run_id'=$2 AND facts->>'source_work_item_id'=$3 AND facts->>'agent_execution_id'=$4
               AND facts->>'owner_kind'=$5 AND facts->>'owner_id'=$6
               AND facts->>'stage_execution_id' IS NOT DISTINCT FROM $7
               AND (relation='control_artifact_source_generation_claims' OR
                    (facts->>'claim_state'='active' AND facts->>'closed_at' IS NULL
                     AND facts->>'superseded_at' IS NULL AND facts->>'superseding_work_item_id' IS NULL
                     AND facts->>'superseded_by_agent_execution_id' IS NULL))
               AND (facts->>'current_session_generation_id' IS NOT DISTINCT FROM $9
                 OR facts->>'current_session_generation_id' IS NOT DISTINCT FROM $8)
             RETURNING relation")
            .bind(&tx.id).bind(c.run_id.to_string()).bind(&c.source_work_item_id)
            .bind(&agent).bind(&owner).bind(&c.owner_id).bind(&stage)
            .bind(&self.generation).bind(&self.previous).fetch_all(&mut *tx.pg).await?;
        relations.sort();
        ensure!(
            relations
                == [
                    "artifact_source_generation_claims",
                    "control_artifact_source_generation_claims"
                ],
            OutputError::Scope
        );
        if let Some(reason) = &self.reuse_reason {
            let mut initial =
                AgentExecutionRuntimeFacts::defaults_for(c.agent_execution_id, self.at);
            initial.session_reuse_reason = Some(reason.clone());
            let image = agent_execution_runtime_facts::publication_image(&initial)?;
            sqlx::query(
                "INSERT INTO public.publication_guards AS prior(store_id,relation,identity,facts)
                 VALUES($1,'control_agent_execution_runtime_facts',$2,$3::jsonb ||
                    jsonb_build_object('would_select_tier_id',NULL,'would_select_trigger_raw',NULL,
                                       'would_select_decision_json',NULL))
                 ON CONFLICT(store_id,relation,identity) DO UPDATE SET facts=prior.facts ||
                    jsonb_build_object('session_reuse_reason',EXCLUDED.facts->'session_reuse_reason',
                                       'updated_at',EXCLUDED.facts->'updated_at')")
                .bind(&tx.id).bind(&agent).bind(image.to_string()).execute(&mut *tx.pg).await?;
        }
        tx.commit(None).await
    }
}


async fn apply(tx: &mut Transaction<'_, Postgres>, binding: Binding) -> Result<()> {
    let claim = &binding.claim;
    if let Some(change) = &binding.payload {
        ensure!(
            binding
                .payload_change(change.before.clone(), change.attempt)?
                .as_ref()
                == Some(change),
            OutputError::Scope
        );
        let updated = sqlx::query(
            "UPDATE work_items SET payload_json=$1 WHERE id=$2 AND run_id=$3
            AND kind='invoke_agent' AND status='running' AND attempt_count=$4 AND payload_json=$5",
        )
        .bind(&change.after)
        .bind(&claim.source_work_item_id)
        .bind(claim.run_id.to_string())
        .bind(change.attempt)
        .bind(&change.before)
        .execute(&mut **tx)
        .await?;
        ensure!(updated.rows_affected() == 1, OutputError::Scope);
    }
    let previous_generation = binding.previous.as_deref();
    let generation = binding.generation.as_deref();
    let agent = claim.agent_execution_id.to_string();
    let owner = claim.owner_kind.to_string();
    let stage = claim.stage_execution_id.map(|s| s.to_string());
    let bound = sqlx::query(
        "UPDATE agent_executions SET session_lineage_id=$1, session_generation_id=$2,
            rehydrated_from_checkpoint_artifact_id=$3, invocation_owner_key=$4,
            session_reuse_disposition=$5, session_reset_reason=$6
         WHERE id=$7 AND status='running' AND owner_kind=$8 AND owner_id=$9
           AND stage_execution_id IS NOT DISTINCT FROM $10 AND completed_at IS NULL
           AND (session_generation_id IS NOT DISTINCT FROM $11 OR
             (session_generation_id IS NOT DISTINCT FROM $2 AND session_lineage_id IS NOT DISTINCT FROM $1
              AND rehydrated_from_checkpoint_artifact_id IS NOT DISTINCT FROM $3 AND invocation_owner_key IS NOT DISTINCT FROM $4
              AND session_reuse_disposition IS NOT DISTINCT FROM $5 AND session_reset_reason IS NOT DISTINCT FROM $6))",
    )
    .bind(binding.lineage.as_deref())
    .bind(generation)
    .bind(binding.checkpoint.as_deref())
    .bind(binding.invocation_owner.as_deref())
    .bind(binding.disposition.as_deref())
    .bind(binding.reset_reason.as_deref())
    .bind(&agent)
    .bind(&owner)
    .bind(&claim.owner_id)
    .bind(&stage)
    .bind(previous_generation)
    .execute(&mut **tx)
    .await?;
    ensure!(bound.rows_affected() == 1, OutputError::Scope);
    let bound = sqlx::query(
        "UPDATE artifact_source_generation_claims
         SET current_session_generation_id=$1,updated_at=$2
         WHERE run_id=$3 AND owner_kind=$4 AND owner_id=$5 AND stage_execution_id IS NOT DISTINCT FROM $6
           AND agent_execution_id=$7 AND source_work_item_id=$8 AND claim_state=$9
           AND closed_at IS NULL AND superseded_at IS NULL
           AND (current_session_generation_id IS NOT DISTINCT FROM $10 OR current_session_generation_id IS NOT DISTINCT FROM $1)",
    )
    .bind(generation)
    .bind(binding.at.to_rfc3339())
    .bind(claim.run_id.to_string())
    .bind(&owner)
    .bind(&claim.owner_id)
    .bind(stage)
    .bind(agent)
    .bind(&claim.source_work_item_id)
    .bind(ArtifactSourceClaimState::Active.to_string())
    .bind(previous_generation)
    .execute(&mut **tx)
    .await?;
    ensure!(bound.rows_affected() == 1, OutputError::Scope);
    if let Some(reason) = binding.reuse_reason.as_deref() {
        agent_execution_runtime_facts::update_session_reuse_reason_tx(
            tx,
            claim.agent_execution_id,
            reason,
            binding.at,
        )
        .await?;
    }
    Ok(())
}
