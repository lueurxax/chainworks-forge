use std::collections::BTreeSet;

use anyhow::Result;
use domain::review_context::*;
use sqlx::PgConnection;

use crate::repos::workflow_outputs::{self, OutputVersion};

/// Validate the producing version and bytes, never a later visible snapshot.
pub async fn verify_source_tx(
    conn: &mut PgConnection,
    source: &SourceReference,
) -> Result<OutputVersion> {
    source.validate()?;
    let record = workflow_outputs::read_at_conn(
        conn,
        source.run_id,
        &source.name,
        source.producing_generation,
    )
    .await?
    .ok_or(ReviewContextError::NotFound)?;
    if record.generation != source.producing_generation {
        return Err(ReviewContextError::NotFound.into());
    }
    if record.sha256 != source.source_sha256 {
        return Err(ReviewContextError::IntegrityMismatch.into());
    }
    Ok(record)
}

/// Verify an accepted source identity when no selector or parser needs bytes.
/// In particular proposal authority must remain a metadata-only writer check.
pub async fn verify_source_metadata_tx(
    conn: &mut PgConnection,
    source: &SourceReference,
) -> Result<OutputVersion> {
    source.validate()?;
    let record = workflow_outputs::read_at_metadata_conn(
        conn,
        source.run_id,
        &source.name,
        source.producing_generation,
    )
    .await?
    .ok_or(ReviewContextError::NotFound)?;
    if record.generation != source.producing_generation {
        return Err(ReviewContextError::NotFound.into());
    }
    if record.sha256 != source.source_sha256 {
        return Err(ReviewContextError::IntegrityMismatch.into());
    }
    Ok(record)
}

pub async fn proposal_is_current(
    conn: &mut PgConnection,
    source: &SourceReference,
) -> Result<bool> {
    let head: i64 = sqlx::query_scalar(
        "SELECT COALESCE(MAX(generation),0) FROM workflow_output_generations WHERE run_id=$1",
    )
    .bind(source.run_id.to_string())
    .fetch_one(&mut *conn)
    .await?;
    let current =
        workflow_outputs::read_at_metadata_conn(conn, source.run_id, &source.name, head).await?;
    Ok(current.is_some_and(|record| {
        record.generation == source.producing_generation && record.sha256 == source.source_sha256
    }))
}

pub(super) async fn validate_plan(
    conn: &mut PgConnection,
    plan: &ReviewerScopePlan,
) -> Result<()> {
    if plan.source_review_pass_id.trim().is_empty()
        || plan.review_pass_id.trim().is_empty()
        || plan.reviewed_proposal.run_id != plan.run_id
    {
        return Err(ReviewContextError::Invalid("scope plan").into());
    }
    verify_source_metadata_tx(conn, &plan.reviewed_proposal).await?;
    if !proposal_is_current(conn, &plan.reviewed_proposal).await? {
        return Err(ReviewContextError::RevisionConflict.into());
    }
    let mut items = BTreeSet::new();
    let mut criteria = BTreeSet::new();
    for item in &plan.items {
        if item.run_id != plan.run_id
            || item.source_review_pass_id != plan.source_review_pass_id
            || item.item_revision < 1
            || item.item_id.trim().is_empty()
            || !items.insert(&item.item_id)
        {
            return Err(ReviewContextError::Invalid("item revision").into());
        }
        for criterion in &item.criteria {
            if criterion.criterion_id.trim().is_empty()
                || !criteria.insert((&item.item_id, item.item_revision, &criterion.criterion_id))
            {
                return Err(ReviewContextError::Invalid("criterion").into());
            }
            for evidence in &criterion.sources {
                validate_evidence(conn, plan.run_id, evidence).await?;
            }
            for issue in &criterion.source_issue_ids {
                if issue.issue_id.trim().is_empty() || issue.source.run_id != plan.run_id {
                    return Err(ReviewContextError::Invalid("source issue").into());
                }
                verify_source_tx(conn, &issue.source).await?;
            }
        }
    }
    let mut assignments = BTreeSet::new();
    for assignment in &plan.assignments {
        if !criteria.contains(&(
            &assignment.item_id,
            assignment.item_revision,
            &assignment.criterion_id,
        )) {
            return Err(ReviewContextError::Invalid("assignment criterion").into());
        }
        for owner in &assignment.owners {
            if !assignments.insert((
                &assignment.item_id,
                assignment.item_revision,
                &assignment.criterion_id,
                owner.owner_key(),
            )) {
                return Err(ReviewContextError::Invalid("duplicate criterion owner").into());
            }
            match owner {
                DecisionIssuer::Reviewer { agent_execution_id } => {
                    let valid: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM agent_executions a JOIN stage_executions s ON s.id=a.stage_execution_id WHERE a.id=$1 AND s.run_id=$2)")
                        .bind(agent_execution_id).bind(plan.run_id.to_string()).fetch_one(&mut *conn).await?;
                    if !valid {
                        return Err(ReviewContextError::UnauthorizedIssuer.into());
                    }
                }
                DecisionIssuer::Policy {
                    policy_id,
                    policy_version,
                    result_receipt,
                } => {
                    if policy_id.trim().is_empty()
                        || policy_version.trim().is_empty()
                        || result_receipt.run_id != plan.run_id
                    {
                        return Err(ReviewContextError::Invalid("policy assignment").into());
                    }
                    verify_source_tx(conn, result_receipt).await?;
                }
            }
        }
    }
    Ok(())
}

pub(super) async fn validate_evidence(
    conn: &mut PgConnection,
    run_id: domain::ids::RunId,
    evidence: &EvidenceReference,
) -> Result<()> {
    if evidence.source.run_id != run_id {
        return Err(ReviewContextError::Invalid("evidence run").into());
    }
    let record = verify_source_tx(conn, &evidence.source).await?;
    domain::review_evidence::select_fragment(record.content.as_bytes(), &evidence.selector)?;
    Ok(())
}
