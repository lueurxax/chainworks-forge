//! A second escalation copies an already executed attempt. The ledger may
//! have advanced to a new tier. Only the execution's own durable attribution
//! identifies the profile that was valid for the source mission.
use anyhow::{ensure, Context, Result};
use domain::{
    agent::AgentExecution,
    escalation::{EscalationExecutionMetadata, EscalationLedger},
    provider::ProviderFamily,
    retry_authority::{RetryAuthorityEntryKind, RetryAuthorityState},
    run::Run,
};
use serde_json::{json, Value};
use std::borrow::Cow;
use workflow::plan::RunPlan;

pub(super) async fn source_mission<'a>(
    pool: &sqlx::PgPool,
    plan: &RunPlan,
    run: &Run,
    ledger: &EscalationLedger,
    metadata: &EscalationExecutionMetadata,
    execution: &AgentExecution,
    payload: &'a Value,
) -> Result<Cow<'a, Value>> {
    let retry = &payload["targeted_retry"];
    let fallback = &retry["provider_fallback"];
    if fallback["reason"] != "p058_backend_profile_tier" {
        return Ok(Cow::Borrowed(payload));
    }
    let invalid = "frozen_snapshot_contract_incompatible: mismatched P058 source authority";
    let stage = execution.stage_execution_id.context(invalid)?.to_string();
    let authority = db::repos::retry_stage_execution_authorities::find_by_id(
        pool,
        &format!("p091-retry-authority:{stage}"),
    )
    .await?
    .context(invalid)?;
    ensure!(
        authority.authority_state == RetryAuthorityState::Active
            && authority.entry_kind == RetryAuthorityEntryKind::TargetedAgentRetry
            && authority.run_id == run.id
            && authority.stage_id == ledger.stage_id
            && Some(authority.target_stage_execution_id) == execution.stage_execution_id
            && retry["source_agent_execution_id"]
                == authority
                    .source_agent_execution_id
                    .as_deref()
                    .context(invalid)?
            && payload["p058_claimed"]["artifact_claim_key"]["source_work_item_id"]
                == authority
                    .source_invoke_work_item_id
                    .as_deref()
                    .context(invalid)?,
        invalid
    );
    let assignment = &retry["escalation"];
    ensure!(
        ledger.run_id == run.id
            && ledger.agent_id == execution.agent_id
            && metadata.escalation_ledger_id == ledger.id
            && metadata.agent_execution_id == execution.id
            && metadata.tier_kind_raw == "backend_profile"
            && execution.escalation_ledger_id.as_ref() == Some(&ledger.id)
            && execution.escalation_policy_id.as_ref() == Some(&ledger.policy_id)
            && execution.escalation_policy_hash.as_ref() == Some(&ledger.policy_hash)
            && execution.escalation_tier_id.as_ref() == Some(&metadata.tier_id)
            && execution.escalation_tier_kind_raw.as_ref() == Some(&metadata.tier_kind_raw)
            && payload["run_id"] == run.id.to_string()
            && payload["stage_id"] == ledger.stage_id
            && payload["stage_execution_id"] == stage
            && payload["target_stage_execution_id"] == stage
            && payload["agent_id"] == execution.agent_id
            && payload["p058_claimed"]["agent_execution_id"] == execution.id.to_string()
            && payload["provider_health_fallback"].is_null()
            && retry["reason"] == "p058_escalation_retry"
            && retry["retry_authority_id"] == authority.id
            && payload["retry_authority_id"] == retry["retry_authority_id"]
            && assignment["policy_id"] == ledger.policy_id
            && assignment["ledger_id"] == ledger.id
            && assignment["tier_id"] == metadata.tier_id
            && assignment["tier_kind_raw"] == metadata.tier_kind_raw,
        invalid
    );
    let policy = plan
        .escalation_policies
        .iter()
        .find(|p| p.policy_id == ledger.policy_id && p.policy_hash == ledger.policy_hash)
        .context(invalid)?;
    let source = policy
        .tiers
        .iter()
        .find(|tier| tier.tier_id == metadata.tier_id && tier.kind == metadata.tier_kind_raw)
        .context(invalid)?;
    let expected = crate::executor::frozen_escalation_claim(run, source, json!({}))?;
    let provider = expected["provider"].as_str().context(invalid)?;
    let agent = crate::agent_mission_context::frozen_assignment_agent(
        plan,
        &execution.agent_id,
        payload["p060_binding_id"].as_str(),
    )?;
    ensure!(
        ProviderFamily::canonicalize_known_alias(
            fallback["to_provider"].as_str().context(invalid)?
        )
        .as_deref()
            == Some(provider)
            && fallback["to_backend_profile_id"] == expected["backend_profile_id"]
            && json!(execution.backend_profile_id) == expected["backend_profile_id"]
            && json!(execution.model) == expected["model"]
            && ProviderFamily::canonicalize_known_alias(&execution.provider).as_deref()
                == Some(provider),
        invalid
    );
    for key in [
        "provider",
        "backend_profile_id",
        "model",
        "effort",
        "max_turns",
        "temperature",
    ] {
        ensure!(payload.get(key) == expected.get(key), invalid);
    }
    // The six tier-specific fields have now been checked independently. The
    // normal validator must still bind the unchanged prompt, task, permissions,
    // contracts and mediation truth to the original frozen assignment.
    let mut mission = payload.clone();
    mission["backend_profile_id"] = json!(agent.backend_profile_id);
    mission["provider"] = json!(agent.provider);
    mission["model"] = json!(agent.model);
    mission["effort"] = json!(agent.effort);
    mission["max_turns"] = json!(agent.max_turns);
    mission["temperature"] = json!(agent.temperature);
    Ok(Cow::Owned(mission))
}
