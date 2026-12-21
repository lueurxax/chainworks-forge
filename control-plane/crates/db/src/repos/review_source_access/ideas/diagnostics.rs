//! Read authority for opaque native diagnostics that may quote source errors
//! and carry an Idea-derived workspace or transcript locator.
use super::{
    admit_bound_local, AccessError, PolicyRule, Recipient, SourceProvenance, WorkflowBinding,
};
use crate::repos::review_source_access as access;
use anyhow::Result;
use domain::ids::{IdeaId, RunId};
use sqlx::{PgConnection, PgPool};

mod batch;
mod postgres;
pub use batch::{DiagnosticAdmission, DiagnosticBatch, DIAGNOSTIC_BATCH_SIZE};

#[derive(sqlx::FromRow)]
struct DiagnosticBasis {
    id: String,
    idea_id: String,
    workflow_snapshot_json: Option<String>,
    version: Option<i64>,
    rules_json: Option<String>,
    no_protected_origin: bool,
}

const BASIS_COLUMNS: &str = "r.id,r.idea_id,r.workflow_snapshot_json,p.version,p.rules_json";

fn capture_query() -> sqlx::QueryBuilder<sqlx::Postgres> {
    let mut query = sqlx::QueryBuilder::new("SELECT ");
    query.push(BASIS_COLUMNS).push(
        ",
                CASE WHEN p.version IS NULL THEN NOT EXISTS(
                    SELECT 1 FROM runs origin JOIN review_protected_runs pr ON pr.id=origin.id
                    WHERE origin.idea_id=r.idea_id) ELSE false END AS no_protected_origin
         FROM runs r LEFT JOIN review_source_access_policies p ON p.run_id=r.id ",
    );
    query
}

pub struct DiagnosticRead {
    recipient: Recipient,
    idea: IdeaId,
    version: i64,
    unversioned: bool,
    local_receipt_eligible: bool,
    captured_workflow: Option<String>,
    store: Option<std::sync::Arc<crate::session_store::Store>>,
}

impl DiagnosticRead {
    pub async fn capture(
        conn: &mut PgConnection,
        run: RunId,
        principal_id: &str,
        permits_run: &impl Fn(RunId) -> bool,
    ) -> Result<Self> {
        let basis = capture_query()
            .push("WHERE r.id=")
            .push_bind(run.to_string())
            .build_query_as()
            .fetch_one(conn)
            .await?;
        Self::from_basis(basis, principal_id, permits_run)
    }

    fn from_basis(
        basis: DiagnosticBasis,
        principal_id: &str,
        permits_run: &impl Fn(RunId) -> bool,
    ) -> Result<Self> {
        let run = basis.id.parse()?;
        let read = Self {
            recipient: Recipient::Principal {
                run_id: run,
                principal_id: principal_id.into(),
            },
            idea: basis.idea_id.parse()?,
            version: basis.version.unwrap_or(0),
            unversioned: access::unversioned_workflow(basis.workflow_snapshot_json.as_deref()),
            local_receipt_eligible: basis.no_protected_origin && !principal_id.is_empty(),
            captured_workflow: basis.workflow_snapshot_json,
            store: None,
        };
        if !read.legacy() && !permits_run(run) {
            return Err(AccessError::NotFound.into());
        }
        // Native errors are free-form and can quote otherwise unrelated local
        // bytes. Keep the conservative local policy check for all such text.
        if let Some(rules) = basis.rules_json {
            let rules: Vec<PolicyRule> = serde_json::from_str(&rules)?;
            if rules
                .iter()
                .any(|rule| rule.recipient == read.recipient && !rule.allowed)
            {
                return Err(AccessError::NotFound.into());
            }
        }
        Ok(read)
    }

    pub fn legacy(&self) -> bool {
        self.unversioned && self.version == 0
    }

    pub async fn admit(
        self,
        pool: &PgPool,
        sources: &[SourceProvenance],
        permits_run: impl Fn(RunId) -> bool,
    ) -> Result<()> {
        if let Some(captured)=&self.store {
            anyhow::ensure!(crate::session_store::get(pool).is_some_and(|s|std::sync::Arc::ptr_eq(&s,captured)),
                AccessError::StaleAuthorization);
        }
        if crate::session_store::get(pool).is_none() && sources.is_empty()
            && self.legacy()
            && self.local_receipt_eligible
            && self.admit_unprotected_legacy(pool).await?
        {
            return Ok(());
        }
        let receipt = access::authorize_sources(pool, &self.recipient, sources).await?;
        if receipt.policy_version != self.version {
            return Err(AccessError::StaleAuthorization.into());
        }
        admit_bound_local(
            pool,
            &receipt,
            self.idea,
            WorkflowBinding::Snapshot(self.captured_workflow.as_deref()),
            permits_run,
        )
        .await
    }

    /// A legacy diagnostic with no named sources or protected Idea origins
    /// needs just its local audit receipt. Revalidate the exact captured run
    /// and all current origins in the INSERT, serialized with policy writers.
    async fn admit_unprotected_legacy(&self, pool: &PgPool) -> Result<bool> {
        super::owner::verify(
            pool,
            &[(
                self.idea.to_string(),
                self.recipient.run_id().to_string(),
                0,
                None,
            )],
        )
        .await?;
        let admission = uuid::Uuid::new_v4().to_string();
        let op = crate::writer::class_a_operation(
            super::OP,
            crate::write_class::WriteLane::CriticalBarrier,
            &admission,
        );
        let mut tx =
            crate::writer::begin_registered_immediate_transaction(pool, op, super::OP).await?;
        let admitted = sqlx::query(
            "INSERT INTO review_source_release_admissions
                (admission_id,run_id,recipient_json,policy_version,sources_json,admitted_at)
             SELECT $1,r.id,$2,0,'[]',$3 FROM runs r JOIN ideas i ON i.id=r.idea_id
             WHERE r.id=$4 AND r.idea_id=$5 AND r.workflow_snapshot_json IS NOT DISTINCT FROM $6
               AND NOT EXISTS(SELECT 1 FROM runs origin JOIN review_protected_runs pr ON pr.id=origin.id
                              WHERE origin.idea_id=r.idea_id)",
        )
        .bind(&admission)
        .bind(serde_json::to_string(&self.recipient)?)
        .bind(chrono::Utc::now().to_rfc3339())
        .bind(self.recipient.run_id().to_string())
        .bind(self.idea.to_string())
        .bind(self.captured_workflow.as_deref())
        .execute(&mut **tx).await?.rows_affected();
        if admitted == 0 {
            tx.rollback().await?;
            return Ok(false);
        }
        tx.commit().await?;
        Ok(true)
    }
}

/// Capture the receipt and its execution's admitted inputs in one snapshot.
/// Continuation prompts append admissions to that original execution. Unversioned
/// histories may predate admissions. Versioned histories require their evidence.
pub async fn read_attach(
    pool: &PgPool,
    run: RunId,
    continuation: &str,
    principal_id: &str,
    permits_run: impl Fn(RunId) -> bool,
) -> Result<Option<String>> {
    let mut tx = pool.begin().await?;
    let (stage, execution, raw): (String, String, Option<String>) = sqlx::query_as(
        "SELECT c.stage_execution_id,c.agent_execution_id,r.raw_receipt_json
         FROM agent_work_continuations c LEFT JOIN p086_resurrection_raw_receipts r
         ON r.continuation_id=c.id WHERE c.id=$1 AND c.run_id=$2",
    )
    .bind(continuation)
    .bind(run.to_string())
    .fetch_one(&mut *tx)
    .await?;
    let read = DiagnosticRead::capture(&mut tx, run, principal_id, &permits_run).await?;
    let sources = access::producing_execution_sources(
        &mut tx,
        run,
        &stage,
        &execution,
        i64::MAX,
        !read.unversioned && raw.is_some(),
    )
    .await?;
    tx.commit().await?;
    read.admit(pool, &sources, permits_run).await?;
    Ok(raw)
}
