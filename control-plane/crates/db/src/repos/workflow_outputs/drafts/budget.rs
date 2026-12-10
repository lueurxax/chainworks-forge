use super::*;

const PER_DEFECT_ATTEMPTS: i64 = 2;

pub(super) async fn reserve_attempt(
    conn: &mut SqliteConnection,
    parent: &RevisionMetadata,
    grant: &AmendmentGrant,
    defect_id: &str,
) -> Result<i64> {
    let limit = i64::from(grant.request.max_amendments);
    let changed = sqlx::query(
        "UPDATE workflow_proposal_draft_heads
         SET budget_limit=COALESCE(budget_limit,?1),grants_issued=grants_issued+1
         WHERE run_id=?2 AND root_revision_id=?3 AND tip_revision_id=?4
           AND (budget_limit IS NULL OR budget_limit=?1) AND grants_issued<?1",
    )
    .bind(limit)
    .bind(parent.basis.run_id.to_string())
    .bind(&parent.root_revision_id)
    .bind(&parent.draft_revision_id)
    .execute(&mut *conn)
    .await?
    .rows_affected();
    if changed != 1 {
        return Err(DraftError::Budget.into());
    }
    let attempt: Option<i64> = sqlx::query_scalar(
        "INSERT INTO workflow_proposal_draft_attempts
            (run_id,root_revision_id,defect_id,defect_attempt,grant_id,outcome)
         SELECT ?1,?2,?3,used+1,?4,'reserved'
         FROM (SELECT COALESCE(MAX(defect_attempt),0) AS used
               FROM workflow_proposal_draft_attempts WHERE root_revision_id=?2 AND defect_id=?3)
         WHERE used<?5 RETURNING defect_attempt",
    )
    .bind(parent.basis.run_id.to_string())
    .bind(&parent.root_revision_id)
    .bind(defect_id)
    .bind(&grant.grant_id)
    .bind(PER_DEFECT_ATTEMPTS)
    .fetch_optional(conn)
    .await?;
    attempt.ok_or_else(|| DraftError::Budget.into())
}

pub(super) async fn amendment_attempt(
    conn: &mut SqliteConnection,
    parent: &RevisionMetadata,
    grant: &AmendmentGrant,
    provider_response: bool,
) -> Result<i64> {
    let (defect, number, outcome): (String, i64, String) = sqlx::query_as(
        "SELECT defect_id,defect_attempt,outcome FROM workflow_proposal_draft_attempts
         WHERE grant_id=? ORDER BY defect_attempt DESC LIMIT 1",
    )
    .bind(&grant.grant_id)
    .fetch_one(&mut *conn)
    .await?;
    let dispatched: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM workflow_proposal_draft_dispatches WHERE grant_id=?)",
    )
    .bind(&grant.grant_id)
    .fetch_one(&mut *conn)
    .await?;
    if provider_response != dispatched {
        return Err(DraftError::Grant.into());
    }
    if outcome == "reserved" {
        return Ok(number);
    }
    if provider_response || outcome != "rejected" {
        return Err(DraftError::Grant.into());
    }
    reserve_attempt(conn, parent, grant, &defect).await
}

#[derive(Clone, Copy)]
pub(super) enum Rejection {
    Invalid,
    Scope,
}

impl Rejection {
    pub(super) fn from_patch_error(error: anyhow::Error) -> Result<Self> {
        match error.downcast_ref::<OutputError>() {
            Some(OutputError::InvalidRequest) => Ok(Self::Invalid),
            Some(OutputError::Scope) => Ok(Self::Scope),
            _ => Err(error),
        }
    }

    pub(super) fn output_error(self) -> OutputError {
        match self {
            Self::Invalid => OutputError::InvalidRequest,
            Self::Scope => OutputError::Scope,
        }
    }

    fn code(self) -> &'static str {
        match self {
            Self::Invalid => "invalid",
            Self::Scope => "scope",
        }
    }
}

pub(super) async fn record_amendment_attempt(
    conn: &mut SqliteConnection,
    req: &AmendDraft,
    attempt: i64,
    request_hash: &str,
    rejection: Option<Rejection>,
) -> Result<()> {
    let changed = sqlx::query(
        "UPDATE workflow_proposal_draft_attempts
         SET outcome=?,rejected_key=?,rejected_hash=?,rejection_code=?
         WHERE grant_id=? AND defect_attempt=? AND outcome='reserved'",
    )
    .bind(if rejection.is_some() {
        "rejected"
    } else {
        "applied"
    })
    .bind(rejection.map(|_| req.idempotency_key.as_str()))
    .bind(rejection.map(|_| request_hash))
    .bind(rejection.map(Rejection::code))
    .bind(&req.grant_id)
    .bind(attempt)
    .execute(conn)
    .await?
    .rows_affected();
    if changed != 1 {
        return Err(DraftError::Grant.into());
    }
    Ok(())
}

pub(super) async fn replay_rejection(
    conn: &mut SqliteConnection,
    req: &AmendDraft,
    hash: &str,
) -> Result<Option<Rejection>> {
    let row: Option<(String, String)> = sqlx::query_as(
        "SELECT rejected_hash,rejection_code FROM workflow_proposal_draft_attempts
         WHERE run_id=? AND rejected_key=?",
    )
    .bind(req.basis.run_id.to_string())
    .bind(&req.idempotency_key)
    .fetch_optional(&mut *conn)
    .await?;
    let Some((prior, code)) = row else {
        return Ok(None);
    };
    if prior != hash {
        return Err(OutputError::IdempotencyConflict.into());
    }
    lineage(
        conn,
        &req.basis,
        &req.current_stage_execution_id,
        &req.current_agent_execution_id,
    )
    .await?;
    Ok(Some(match code.as_str() {
        "scope" => Rejection::Scope,
        "invalid" => Rejection::Invalid,
        _ => return Err(OutputError::Corrupt.into()),
    }))
}
