//! The live adapters share the daemon's filesystem identity. Neither a different
//! cwd nor the end of one prompt proves old processes cannot read future files.
use super::{AccessError, PolicyRule, Recipient, RunId};
use anyhow::Result;
use sqlx::PgConnection;

pub(super) async fn run_protected(conn: &mut PgConnection, run: RunId) -> Result<Option<bool>> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM review_protected_runs p WHERE p.id=r.id)
         FROM runs r WHERE r.id=$1",
    )
    .bind(run.to_string())
    .fetch_optional(conn)
    .await?)
}

/// Both sides use the same SQLite write lock. Once an unconfined provider is
/// admitted, a later foreign run cannot introduce protected sources. The
/// receipt is monotone: terminal run/prompt states are not read-confinement proof.
pub(super) async fn reserve_unconfined_provider(
    conn: &mut PgConnection,
    run: Option<RunId>,
    recipient: Option<&Recipient>,
) -> Result<()> {
    super::require_source_production(conn).await?;
    // The empty owner represents a synthetic invocation with no run rights;
    // durable run IDs are UUIDs.
    let owner = run.map(|id| id.to_string()).unwrap_or_default();
    let exposed: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM review_protected_runs WHERE id<>$1)
         OR (EXISTS(SELECT 1 FROM review_protected_runs WHERE id=$1)
             AND EXISTS(SELECT 1 FROM review_unconfined_provider_owners WHERE owner<>$1))",
    )
    .bind(&owner)
    .fetch_one(&mut *conn)
    .await?;
    if exposed {
        return Err(AccessError::NotFound.into());
    }
    sqlx::query(
        "WITH proposed AS MATERIALIZED (
    SELECT ($1)::text AS owner
)
INSERT INTO review_unconfined_provider_owners (owner)
    SELECT excluded.owner FROM proposed excluded
    WHERE NOT EXISTS (SELECT 1 FROM review_unconfined_provider_owners WHERE (review_unconfined_provider_owners.owner=excluded.owner))",
    )
    .bind(&owner)
    .execute(&mut *conn)
    .await?;
    let (role, stage, agent) = match recipient {
        Some(Recipient::Agent {
            role_id,
            stage_execution_id,
            agent_execution_id,
            ..
        }) => (
            role_id.as_str(),
            stage_execution_id.as_str(),
            agent_execution_id.as_str(),
        ),
        Some(Recipient::Principal { .. }) => return Err(AccessError::NotFound.into()),
        None => ("", "", ""),
    };
    sqlx::query("WITH proposed AS MATERIALIZED (
    SELECT ($1)::text AS owner, ($2)::text AS role_id, ($3)::text AS stage_execution_id, ($4)::text AS agent_execution_id
)
INSERT INTO review_unconfined_provider_recipients (owner,role_id,stage_execution_id,agent_execution_id)
    SELECT excluded.owner,excluded.role_id,excluded.stage_execution_id,excluded.agent_execution_id FROM proposed excluded
    WHERE NOT EXISTS (SELECT 1 FROM review_unconfined_provider_recipients WHERE (review_unconfined_provider_recipients.owner=excluded.owner AND review_unconfined_provider_recipients.role_id=excluded.role_id AND review_unconfined_provider_recipients.stage_execution_id=excluded.stage_execution_id AND review_unconfined_provider_recipients.agent_execution_id=excluded.agent_execution_id))")
        .bind(owner).bind(role).bind(stage).bind(agent).execute(conn).await?;
    Ok(())
}

pub async fn require_protected_run_admission_tx(
    conn: &mut PgConnection,
    run: RunId,
) -> Result<()> {
    let foreign: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM review_unconfined_provider_owners WHERE owner<>$1)",
    )
    .bind(run.to_string())
    .fetch_one(conn)
    .await?;
    if foreign {
        return Err(AccessError::UnconfinedProviderConflict.into());
    }
    Ok(())
}

/// A policy may be accepted only if every historical unconfined reader can
/// retain its rights to future bytes. The retry predecessor's status and the
/// target's retry-authority record can change after the current transaction.
/// Use durable stage/iteration/attempt identities here, keeping the mediated
/// recipient policy's status-sensitive rules for ordinary API reads.
pub(super) async fn policy_conflicts_with_exposure(
    conn: &mut PgConnection,
    run: RunId,
    rules: &[PolicyRule],
) -> Result<bool> {
    if !rules
        .iter()
        .any(|rule| !rule.allowed && matches!(rule.recipient, Recipient::Agent { .. }))
    {
        return Ok(false);
    }

    // Only consult the indexed owner/role pair for each agent denial. A
    // missing stage identity or a pre-upgrade unknown reader cannot prove
    // independence. An exact recipient grant overrides inherited denials.
    let conflict: bool = sqlx::query_scalar(
        "WITH rules AS MATERIALIZED (
             SELECT forge.field(value,'$.recipient.role_id') AS role_id,
                    forge.field(value,'$.recipient.stage_execution_id') AS stage,
                    forge.field(value,'$.recipient.agent_execution_id') AS agent,
                    forge.field(value,'$.source_name') AS source,
                    (value::jsonb->>'allowed')::boolean AS allowed
             FROM forge.entries($2) WHERE forge.field(value,'$.recipient.kind')='agent'
         )
         SELECT EXISTS(SELECT 1 FROM review_unconfined_provider_recipients WHERE owner=$1 AND role_id='')
         OR EXISTS(
             SELECT 1 FROM rules denial
             JOIN review_unconfined_provider_recipients reader ON reader.owner=$1 AND reader.role_id=denial.role_id
             LEFT JOIN stage_executions predecessor ON predecessor.id=denial.stage AND predecessor.run_id=$1
             LEFT JOIN stage_executions current ON current.id=reader.stage_execution_id AND current.run_id=$1
             WHERE NOT denial.allowed
               AND (predecessor.id IS NULL OR current.id IS NULL OR predecessor.id=current.id
                 OR (predecessor.stage_id=current.stage_id AND predecessor.iteration=current.iteration
                     AND current.attempt_number>predecessor.attempt_number))
               AND NOT EXISTS(SELECT 1 FROM rules grant_rule WHERE grant_rule.allowed
                 AND grant_rule.source=denial.source AND grant_rule.role_id=reader.role_id
                 AND grant_rule.stage=reader.stage_execution_id AND grant_rule.agent=reader.agent_execution_id)
         )"
    )
    .bind(run.to_string())
    .bind(serde_json::to_string(rules)?)
    .fetch_one(conn).await?;
    Ok(conflict)
}
