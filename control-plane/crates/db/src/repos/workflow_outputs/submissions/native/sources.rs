use super::{Scope, ScopeRecord, SourceReference, StorageError};
use crate::repos::review_context::reviewer_assignments::{
    assignment_sources, ReviewScopeAssignment, ReviewerAssignmentReference, INLINE, REFERENCE,
};
use crate::repos::review_source_access::{self as access, AccessError, PolicyRule, Recipient};
use crate::session_store::authority::native::Tx;
use anyhow::{ensure, Result};
use domain::ids::IdeaId;
use serde_json::Value;
use sqlx::{postgres::PgRow, Row};
use std::collections::{BTreeMap, BTreeSet};

/// The run, Idea, policy, claim and observed scope come from the same
/// PostgreSQL statement. Even a run without operator rules must supply a
/// policy guard. A missing row is never evidence of unrestricted access.
fn policy(record: &ScopeRecord, row: &PgRow) -> Result<(i64, Vec<PolicyRule>, String)> {
    let facts = record.active().facts();
    ensure!(
        !facts.agent_id.is_empty()
            && facts
                .idea_id
                .parse::<IdeaId>()
                .is_ok_and(|id| id.to_string() == facts.idea_id),
        AccessError::NotFound
    );
    let raw = row
        .try_get::<Option<&str>, _>("source_policy")?
        .ok_or(StorageError::Integrity)?;
    let policy: Value = serde_json::from_str(raw).map_err(|_| StorageError::Integrity)?;
    ensure!(
        policy["run_id"] == facts.run_id.to_string(),
        StorageError::Integrity
    );
    match (policy["version"].as_i64(), policy.get("rules_json")) {
        (Some(0), Some(Value::Null)) => Ok((0, Vec::new(), super::sha256_hex(b""))),
        (Some(v), Some(Value::String(body))) if v > 0 => Ok((
            v,
            serde_json::from_str(body).map_err(|_| StorageError::Integrity)?,
            super::sha256_hex(body.as_bytes()),
        )),
        _ => Err(StorageError::Integrity.into()),
    }
}

/// Policy versions may advance after a handoff. Re-evaluate the exact
/// admitted graph and the current attempt links for each submit and replay.
async fn authorize_names(
    tx: &mut Tx,
    current: &Recipient,
    rules: &[PolicyRule],
    names: &BTreeSet<String>,
) -> Result<()> {
    let Recipient::Agent {
        run_id,
        role_id,
        stage_execution_id,
        agent_execution_id,
    } = current
    else {
        return Err(AccessError::NotFound.into());
    };
    let mut previous = BTreeMap::new();
    for rule in rules {
        if rule.allowed || !names.contains(&rule.source_name) {
            continue;
        }
        ensure!(rule.recipient != *current, AccessError::NotFound);
        let Recipient::Agent {
            run_id: old_run,
            role_id: old_role,
            stage_execution_id: old_stage,
            agent_execution_id: old_agent,
        } = &rule.recipient
        else {
            continue;
        };
        if old_run == run_id
            && old_role == role_id
            && !rules.iter().any(|grant| {
                grant.allowed
                    && grant.recipient == *current
                    && grant.source_name == rule.source_name
            })
        {
            if let Some(stage) = previous.insert(old_agent, old_stage) {
                ensure!(stage == old_stage, AccessError::NotFound);
            }
        }
    }
    if previous.is_empty() {
        return Ok(());
    }
    let candidates: Vec<_> = previous
        .iter()
        .map(|(agent, stage)| {
            serde_json::json!({
                "stage_execution_id": stage, "agent_execution_id": agent
            })
        })
        .collect();
    let matches: Vec<(String, Option<bool>)> = sqlx::query_as(include_str!("sources.sql"))
        .bind(&tx.id)
        .bind(run_id.to_string())
        .bind(role_id)
        .bind(stage_execution_id)
        .bind(agent_execution_id)
        .bind(serde_json::to_string(&candidates)?)
        .fetch_all(&mut *tx.pg)
        .await?;
    ensure!(
        matches.len() == previous.len()
            && matches
                .into_iter()
                .all(|(_, inherited)| inherited == Some(false)),
        AccessError::NotFound
    );
    Ok(())
}

/// The task payload is matched byte-for-byte by active(). A reviewer may
/// refer to an earlier work item after a retry. Require the exact immutable
/// owner binding, then check every retained source against the admitted roots.
async fn require_assignment(
    tx: &mut Tx,
    record: &ScopeRecord,
    sources: &[SourceReference],
    row: &PgRow,
) -> Result<()> {
    let active = record.active();
    let facts = active.facts();
    if !facts.task_name.starts_with("dynamic_review_") {
        return Ok(());
    }
    let payload: Value = serde_json::from_str(active.task_payload_json())?;
    // Older workflows can use dynamic routing without the review contract.
    // A reference or inline assignment always requires verification.
    if payload.get(REFERENCE).is_none()
        && payload.get(INLINE).is_none()
        && row.try_get::<Option<&str>, _>("context_version")?.is_none()
    {
        return Ok(());
    }
    ensure!(
        payload["run_id"] == facts.run_id.to_string()
            && facts.task_name == format!("dynamic_review_{}", facts.agent_id),
        AccessError::NotFound
    );
    let assignment: ReviewScopeAssignment = match (payload.get(REFERENCE), payload.get(INLINE)) {
        (Some(input), None) => {
            let r: ReviewerAssignmentReference = serde_json::from_value(input.clone())?;
            ensure!(
                r.run_id == facts.run_id
                    && r.role_id == facts.agent_id
                    && (payload.get("targeted_retry").is_some()
                        || (r.source_work_item_id == facts.work_item_id
                            && r.review_pass_id == facts.stage_execution_id))
                    && payload["p060_input_generation"].as_i64() == Some(r.frontier),
                AccessError::NotFound
            );
            let key = serde_json::to_string(&(r.run_id, &r.review_pass_id, r.frontier, &r.sha256))?;
            let body: String = sqlx::query_scalar(
                "SELECT b.facts->>'body_json' FROM public.publication_guards a
                 JOIN public.publication_guards b ON b.store_id=a.store_id
                    AND b.relation='control_review_assignment_bodies' AND b.identity=$4
                    AND b.facts->>'run_id'=a.facts->>'run_id'
                    AND b.facts->>'review_pass_id'=a.facts->>'review_pass_id'
                    AND b.facts->>'frontier'=a.facts->>'frontier'
                    AND b.facts->>'sha256'=a.facts->>'sha256'
                 WHERE a.store_id=$1 AND a.relation='control_review_assignment_bindings'
                   AND a.identity=$2 AND a.facts=$3::JSONB",
            )
            .bind(&tx.id)
            .bind(&r.source_work_item_id)
            .bind(serde_json::to_string(&r)?)
            .bind(key)
            .fetch_optional(&mut *tx.pg)
            .await?
            .ok_or(AccessError::NotFound)?;
            ensure!(
                crate::evidence_spool::sha256_hex(body.as_bytes()) == r.sha256,
                AccessError::NotFound
            );
            let body: ReviewScopeAssignment = serde_json::from_str(&body)?;
            ensure!(
                body.review_pass_id == r.review_pass_id,
                AccessError::NotFound
            );
            body
        }
        // A pre-normalization comparison can carry the full assignment on
        // the exact owner-checked work item. Neither route consults SQLite.
        (None, Some(input)) => serde_json::from_value(input.clone())?,
        _ => return Err(AccessError::NotFound.into()),
    };
    let required = assignment_sources(
        &assignment,
        facts.run_id,
        &assignment.review_pass_id,
        &facts.agent_id,
    )
    .map_err(|_| AccessError::NotFound)?;
    ensure!(
        required.iter().all(|edge| sources.contains(edge)),
        AccessError::NotFound
    );
    Ok(())
}

pub(super) async fn authorize(
    tx: &mut Tx,
    scope: Scope<'_>,
    row: &PgRow,
) -> Result<Vec<SourceReference>> {
    let Some((record, sources)) = scope else {
        return Ok(Vec::new());
    };
    let sources = sources.ok_or(AccessError::NotFound)?;
    check_graph(tx, record, sources, row, false).await
}

async fn check_graph(
    tx: &mut Tx,
    record: &ScopeRecord,
    sources: &[SourceReference],
    row: &PgRow,
    handoff: bool,
) -> Result<Vec<SourceReference>> {
    let facts = record.active().facts();
    ensure!(
        sources.len() <= 1024
            && facts
                .visible_inputs
                .values()
                .all(|item| sources.contains(item)),
        AccessError::NotFound
    );
    let (version, rules, rules_sha256) = policy(record, row)?;
    let current = Recipient::Agent {
        run_id: facts.run_id,
        stage_execution_id: facts.stage_execution_id.clone(),
        role_id: facts.agent_id.clone(),
        agent_execution_id: facts.agent_execution_id.clone(),
    };
    let mut versions = Vec::new();
    let (graph, mut names) = access::confirmed_graph(
        tx,
        record,
        sources,
        &current,
        version,
        &rules_sha256,
        handoff,
    )
    .await?;
    require_assignment(tx, record, sources, row).await?;
    for edge in graph {
        match edge {
            access::SourceProvenance::WorkflowOutput { source } => {
                ensure!(
                    source.run_id == facts.run_id && source.validate().is_ok(),
                    AccessError::NotFound
                );
                names.insert(source.name.clone());
                versions.push(source);
            }
            access::SourceProvenance::IdeaSeed { run_id, idea_id }
                if run_id == facts.run_id && idea_id.to_string() == facts.idea_id =>
            {
                names.extend(["idea".to_string(), "input.idea".to_string()]);
            }
            _ => return Err(AccessError::NotFound.into()),
        }
    }
    authorize_names(tx, &current, &rules, &names).await?;
    Ok(versions)
}

impl ScopeRecord {
    /// Keep the publication barrier, run lock and owner row through the
    /// nonblocking handoff. No asynchronous send or wait is admitted here.
    pub(in crate::repos) async fn authorize_handoff(
        &self,
        tx: &mut Tx,
        sources: &[SourceReference],
    ) -> Result<()> {
        let facts = self.active().facts();
        ensure!(
            std::sync::Arc::ptr_eq(&self.storage.0,&tx.owner_store()),
            AccessError::NotFound
        );
        let run = facts.run_id.to_string();
        crate::review_storage::bounded(
            sqlx::query(
                "SELECT pg_advisory_xact_lock_shared(hashtextextended($1 || ':' || $2, 1))",
            )
            .bind(&tx.id)
            .bind(&run)
            .execute(&mut *tx.pg),
        )
        .await?;
        let locked = crate::review_storage::bounded(
            sqlx::query(
                "SELECT id FROM public.work_items WHERE store_id=$1 AND run_id=$2 AND id=$3
                         AND status='running' FOR SHARE",
            )
            .bind(&tx.id)
            .bind(&run)
            .bind(&facts.work_item_id)
            .fetch_optional(&mut *tx.pg),
        )
        .await?;
        ensure!(locked.is_some(), AccessError::NotFound);
        let row = super::guards::active(
            tx,
            facts.run_id,
            &facts.stage_execution_id,
            &facts.agent_execution_id,
            Some(self),
        )
        .await?;
        let versions = check_graph(tx, self, sources, &row, true).await?;
        let verified: bool = crate::review_storage::bounded(
            sqlx::query_scalar(include_str!("handoff.sql"))
                .bind(&tx.id)
                .bind(&run)
                .bind(facts.generation)
                .bind(serde_json::to_string(&versions)?)
                .bind(&facts.task_inputs)
                .bind(serde_json::to_string(&facts.visible_inputs)?)
                .fetch_one(&mut *tx.pg),
        )
        .await?;
        ensure!(verified, AccessError::NotFound);
        Ok(())
    }
}
