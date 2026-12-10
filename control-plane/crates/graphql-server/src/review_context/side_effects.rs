//! Side-effect targets, fingerprints and free-form evidence can derive from the
//! original Idea. Both public boundaries admit the owning run and that seed.
use anyhow::Result;
use auth::Principal;
use db::repos::{review_source_access::AccessError, side_effects};
use domain::{ids::RunId, side_effect::SideEffect};
use sqlx::SqlitePool;
use std::collections::HashSet;

pub async fn visible(pool: &SqlitePool, run: RunId, principal: &Principal) -> Result<bool> {
    match super::can_project_idea_seed(pool, run, principal).await {
        Ok(()) => Ok(true),
        Err(error)
            if matches!(
                error.downcast_ref::<AccessError>(),
                Some(AccessError::NotFound | AccessError::IntegrityMismatch)
            ) =>
        {
            Ok(false)
        }
        Err(error) => Err(error),
    }
}

pub async fn unresolved(
    pool: &SqlitePool,
    principal: &Principal,
    run: Option<&str>,
    first: u32,
) -> Result<Vec<SideEffect>> {
    let mut result = Vec::new();
    let mut after = None;
    let limit = first.min(100) as usize;
    while result.len() < limit {
        let size = if after.is_none() { limit as u32 } else { 100 };
        let page = side_effects::list_unresolved_page(pool, run, size, after.as_ref()).await?;
        let done = page.len() < size as usize;
        after = page.last().map(|row| row.id.clone());
        let candidates: HashSet<_> = page
            .iter()
            .map(|row| row.run_id)
            .filter(|id| super::diagnostics::require_public_run_scope(principal, *id).is_ok())
            .collect();
        let runs: Vec<_> = candidates.into_iter().collect();
        // Decisions apply only to records from this page.
        let admitted = db::repos::review_source_access::ideas::admit_run_seeds(
            pool,
            &runs,
            &principal.id,
            |origin| auth::review_context::require_run(principal, origin).is_ok(),
        )
        .await?;
        if run.is_some() && admitted.is_empty() {
            break;
        }
        result.extend(
            page.into_iter()
                .filter(|row| admitted.contains(&row.run_id))
                .take(limit - result.len()),
        );
        if done {
            break;
        }
    }
    Ok(result)
}
