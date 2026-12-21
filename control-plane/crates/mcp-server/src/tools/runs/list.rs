use super::{attach_implementation_self_assessment_summary, redact_run_projection_paths};
use anyhow::Result;
use db::writer::owner::trace_mono_us;
use db::repos::{projections, review_source_access::ideas::diagnostics::DIAGNOSTIC_BATCH_SIZE};
use serde_json::Value;
use sqlx::PgPool;
use tokio::sync::OnceCell;

use db::repos::runs::operator_metadata as metadata;
pub(super) use db::repos::runs::Metadata;

pub(super) async fn read(pool: &PgPool, principal: &auth::Principal) -> Result<Vec<Value>> {
    let list_start_us = trace_mono_us();
    let mut wait_us = 0;
    let rows = projections::list_active_with_wait(pool, &mut wait_us).await?;
    let projection_us = trace_mono_us();
    let mut page_spans = Vec::new();
    let mut values = Vec::with_capacity(rows.len());
    let migrations = OnceCell::new();
    let mut rows = rows.into_iter();
    loop {
        let first = rows
            .by_ref()
            .take(DIAGNOSTIC_BATCH_SIZE)
            .collect::<Vec<_>>();
        if first.is_empty() {
            if let Some(ingress_us) = graphql_server::request_id::ingress_us() {
                tracing::debug!(target:"db::pool", ingress_us, list_start_us, projection_us,
                    wait_us, list_end_us=trace_mono_us(), list_count=values.len(),
                    page_spans=?page_spans, "run list projection intervals");
            }
            return Ok(values);
        }
        let last = rows.len() == 0;
        let left = read_page(pool, principal, &migrations, first, last);
        // Keep explicit scope failures in projection order. In the common
        // unrestricted case two independent pages can share a WAL flush.
        // Join both futures even on error so no release is detached.
        if principal.run_scope.is_some() || last {
            let (page, span) = left.await?;
            page_spans.push(span);
            values.extend(page);
            continue;
        }
        let second = rows.by_ref().take(DIAGNOSTIC_BATCH_SIZE).collect();
        let (left, right) = tokio::join!(left, read_page(pool, principal, &migrations, second, false));
        let (left_page, left_span) = left?;
        let (right_page, right_span) = right?;
        page_spans.extend([left_span, right_span]);
        values.extend(left_page);
        values.extend(right_page);
    }
}

async fn read_page(
    pool: &PgPool,
    principal: &auth::Principal,
    migrations: &OnceCell<Value>,
    page: Vec<projections::RunProjectionRow>,
    only_page_in_flight: bool,
) -> Result<(Vec<Value>, [u64; 4])> {
    let start = trace_mono_us();
    let operator = principal.class == auth::PrincipalClass::Operator;
    let ids: Vec<_> = page.iter().map(|row| row.id.as_str()).collect();
    let metadata = metadata(pool, &ids, operator).await?;
    let read = trace_mono_us();
    let mut prepared = Vec::with_capacity(page.len());
    for (row, presence) in page.into_iter().zip(metadata) {
        let run = row.id.parse()?;
        let idea = row.idea_id.parse()?;
        let mut value = serde_json::to_value(row)?;
        redact_run_projection_paths(&mut value, operator);
        let value = attach_implementation_self_assessment_summary(
            pool,
            value,
            operator,
            principal,
            Some((&presence, migrations)),
        )
        .await?;
        prepared.push((run, idea, value));
    }
    let prepared_at = trace_mono_us();
    graphql_server::review_context::protect_run_list_page(
        pool,
        principal,
        &mut prepared,
        only_page_in_flight,
    )
    .await?;
    Ok((prepared.into_iter().map(|(_, _, value)| value).collect(),
        [start, read, prepared_at, trace_mono_us()]))
}
