//! On-demand operator summary. Only aggregate state from one statement crosses
//! this boundary. No artifact body or free-form diagnostic is selected.
use async_graphql::{Context, Error, Result, SimpleObject, ID};
use domain::{ids::RunId, run::RunStatus};
use sqlx::PgPool;

#[derive(SimpleObject)]
#[graphql(name = "RunDiagnosticSummary")]
pub(crate) struct Summary {
    formed_at: String,
    status: String,
    pending_approvals: i64,
    failed_stages: i64,
}

pub(crate) async fn read(ctx: &Context<'_>, run_id: ID) -> Result<Summary> {
    crate::schema::require_operator_read(ctx).await?;
    let run: RunId = run_id.parse().map_err(|_| Error::new("not_found"))?;
    let principal = ctx.data::<auth::Principal>()?;
    auth::review_context::require_run(principal, run).map_err(Error::new)?;
    if principal.class != auth::PrincipalClass::Operator {
        return Err(Error::new("not_found"));
    }
    // Only the latest attempt counts: a retried stage is no longer failed.
    let (status, pending_approvals, failed_stages): (String, i64, i64) = sqlx::query_as(
        "SELECT r.status,
            (SELECT COUNT(*) FROM approvals a WHERE a.run_id=r.id AND a.decision IN ('pending','requested')),
            (SELECT COUNT(*) FROM (
                SELECT status, ROW_NUMBER() OVER (
                    PARTITION BY stage_id ORDER BY iteration DESC, attempt_number DESC, started_at DESC, rowid DESC
                ) AS latest
                FROM stage_executions WHERE run_id=r.id
            ) s WHERE s.latest=1 AND s.status='failed')
         FROM runs r WHERE r.id=$1",
    )
    .bind(run.to_string())
    .fetch_optional(ctx.data::<PgPool>()?)
    .await
    .map_err(|_| Error::new("diagnostic_unavailable"))?
    .ok_or_else(|| Error::new("not_found"))?;
    let status: RunStatus = status.parse().map_err(|_| Error::new("diagnostic_unavailable"))?;
    Ok(Summary {
        formed_at: chrono::Utc::now().to_rfc3339(),
        status: status.to_string(),
        pending_approvals: if status.is_terminal() { 0 } else { pending_approvals },
        failed_stages,
    })
}
