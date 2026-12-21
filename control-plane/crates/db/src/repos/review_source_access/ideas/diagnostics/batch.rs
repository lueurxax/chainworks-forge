use super::{DiagnosticBasis, DiagnosticRead, BASIS_COLUMNS};
use crate::{write_class::WriteLane, writer};
use anyhow::{ensure, Result};
use domain::ids::{IdeaId, RunId};
use sqlx::{QueryBuilder, Postgres, PgPool};
use std::collections::{HashMap, HashSet};

pub const DIAGNOSTIC_BATCH_SIZE: usize = 16;
// Large, valid workflows keep the individual release path. Bound the writer's
// captured snapshot parameters to at most one MiB per list transaction.
const MAX_SNAPSHOT_BYTES: usize = 64 * 1024;
// Evaluate the canonical protected-run view once per distinct Idea each time
// the statement runs. Stop at the first protected origin of each Idea.
const PROTECTED_IDEAS: &str = "protected_ideas AS MATERIALIZED (
    SELECT i.idea_id FROM (SELECT DISTINCT idea_id FROM captured) i
    WHERE EXISTS(SELECT 1 FROM runs origin JOIN review_protected_runs pr ON pr.id=origin.id
                 WHERE origin.idea_id=i.idea_id)
)";

pub enum DiagnosticAdmission {
    Released,
    Check(DiagnosticRead),
    Denied,
}

pub struct DiagnosticBatch(Vec<Option<DiagnosticRead>>);

impl DiagnosticBatch {
    pub async fn capture(
        pool: &PgPool,
        targets: &[(RunId, IdeaId)],
        principal: &str,
        permits: &impl Fn(RunId) -> bool,
    ) -> Result<Self> {
        ensure!(
            targets.len() <= DIAGNOSTIC_BATCH_SIZE,
            "diagnostic batch too large"
        );
        let owner=crate::session_store::operator_owner(pool).await?;
        let rows: Vec<DiagnosticBasis> = if let Some(store)=&owner {
            super::postgres::capture(store,targets).await?
        }else{ QueryBuilder::<Postgres>::new(
            "WITH captured(run_id,idea_id) AS (SELECT value->>0,value->>1 FROM json_array_elements(")
            .push_bind(serde_json::to_string(targets)?)
            .push("::json)), ").push(PROTECTED_IDEAS).push(" SELECT ").push(BASIS_COLUMNS).push(",
                NOT EXISTS(SELECT 1 FROM protected_ideas i WHERE i.idea_id=r.idea_id) AS no_protected_origin
                FROM captured c JOIN runs r ON r.id=c.run_id AND r.idea_id=c.idea_id
                LEFT JOIN review_source_access_policies p ON p.run_id=r.id")
            .build_query_as().fetch_all(pool).await? };
        let mut captured: HashMap<_, _> = rows
            .into_iter()
            .filter_map(|basis| DiagnosticRead::from_basis(basis, principal, permits).ok())
            .map(|mut read| {
                read.store=owner.clone();
                (read.recipient.run_id(),read)
            })
            .collect();
        Ok(Self(
            targets
                .iter()
                .map(|(run, idea)| captured.remove(run).filter(|read| read.idea == *idea))
                .collect(),
        ))
    }

    /// Only unprotected legacy diagnostics historically release an empty
    /// source set. Keep the original capture for every row needing full checks.
    pub async fn admit_unprotected(self, pool: &PgPool) -> Vec<DiagnosticAdmission> {
        let eligible: Vec<_> = self
            .0
            .iter()
            .flatten()
            .filter(|read| batchable(read))
            .collect();
        let admitted = if eligible.is_empty() {
            Ok(HashSet::new())
        } else {
            record_legacy_receipts(pool, &eligible).await
        };
        self.0
            .into_iter()
            .map(|read| match read {
                Some(read) if batchable(&read) => match &admitted {
                    Ok(runs) if runs.contains(&read.recipient.run_id().to_string()) => {
                        DiagnosticAdmission::Released
                    }
                    // The original run, Idea, workflow or a protected origin
                    // changed. Reauthorize the originally captured disclosure.
                    Ok(_) => DiagnosticAdmission::Check(read),
                    Err(_) => DiagnosticAdmission::Denied,
                },
                Some(read) => DiagnosticAdmission::Check(read),
                None => DiagnosticAdmission::Denied,
            })
            .collect()
    }
}

fn batchable(read: &DiagnosticRead) -> bool {
    read.legacy()
        && read.local_receipt_eligible
        && read
            .captured_workflow
            .as_ref()
            .is_none_or(|snapshot| snapshot.len() <= MAX_SNAPSHOT_BYTES)
}

async fn record_legacy_receipts(
    pool: &PgPool,
    eligible: &[&DiagnosticRead],
) -> Result<HashSet<String>> {
    if let Some(store)=eligible.first().and_then(|r|r.store.as_ref()) {
        ensure!(crate::session_store::get(pool).is_some_and(|s|std::sync::Arc::ptr_eq(store,&s)),
            super::AccessError::StaleAuthorization);
        return super::postgres::record(store,eligible).await;
    }
    ensure!(crate::session_store::get(pool).is_none(),super::AccessError::StaleAuthorization);
    let origins: Vec<_> = eligible
        .iter()
        .map(|read| {
            (
                read.idea.to_string(),
                read.recipient.run_id().to_string(),
                0,
                None,
            )
        })
        .collect();
    super::super::owner::verify(pool, &origins).await?;
    let mut query = QueryBuilder::<Postgres>::new(
        "WITH captured(ordinal,run_id,idea_id,workflow,reader,admission_id) AS (",
    );
    let rows = eligible
        .iter()
        .enumerate()
        .map(|(ordinal, read)| {
            Ok((
                ordinal as i64,
                read.recipient.run_id().to_string(),
                read.idea.to_string(),
                read.captured_workflow.as_deref(),
                serde_json::to_string(&read.recipient)?,
                uuid::Uuid::new_v4().to_string(),
            ))
        })
        .collect::<Result<Vec<_>>>()?;
    query.push_values(
        rows,
        |mut sql, (ordinal, run, idea, workflow, reader, id)| {
            sql.push_bind(ordinal)
                .push_bind(run)
                .push_bind(idea)
                .push_bind(workflow)
                .push_bind(reader)
                .push_bind(id);
        },
    );
    query.push("), ").push(PROTECTED_IDEAS).push(
        "
        INSERT INTO review_source_release_admissions
            (admission_id,run_id,recipient_json,policy_version,sources_json,admitted_at)
        SELECT c.admission_id,r.id,c.reader,0,'[]',",
    );
    let op_id = super::super::OP;
    let mut op = writer::class_a_operation(
        op_id,
        WriteLane::CriticalBarrier,
        uuid::Uuid::new_v4().to_string(),
    );
    op.expected_rows = eligible.len() as u32;
    let mut tx = writer::begin_registered_immediate_transaction(pool, op, op_id).await?;
    query.push_bind(chrono::Utc::now().to_rfc3339()).push(
        " FROM captured c JOIN runs r ON r.id=c.run_id AND r.idea_id=c.idea_id
          JOIN ideas i ON i.id=r.idea_id
          WHERE r.workflow_snapshot_json IS NOT DISTINCT FROM c.workflow
            AND NOT EXISTS(SELECT 1 FROM protected_ideas p WHERE p.idea_id=r.idea_id)
          ORDER BY c.ordinal RETURNING run_id",
    );
    let ids = query.build_query_scalar().fetch_all(&mut **tx).await?;
    tx.commit().await?;
    Ok(ids.into_iter().collect())
}
