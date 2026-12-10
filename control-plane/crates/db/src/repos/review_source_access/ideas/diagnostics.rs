//! Read authority for opaque native diagnostics that may quote source errors
//! and carry an Idea-derived workspace or transcript locator.
use super::{admit_bound_local, AccessError, PolicyRule, Recipient, SourceProvenance};
use crate::repos::review_source_access as access;
use anyhow::Result;
use domain::ids::{IdeaId, RunId};
use sqlx::{SqliteConnection, SqlitePool};

pub struct DiagnosticRead {
    recipient: Recipient,
    idea: IdeaId,
    version: i64,
    unversioned: bool,
}

impl DiagnosticRead {
    pub async fn capture(
        conn: &mut SqliteConnection,
        run: RunId,
        principal_id: &str,
        permits_run: &impl Fn(RunId) -> bool,
    ) -> Result<Self> {
        let (idea, snapshot, version, rules): (String, Option<String>, Option<i64>, Option<String>) =
            sqlx::query_as("SELECT r.idea_id,r.workflow_snapshot_json,p.version,p.rules_json
                FROM runs r LEFT JOIN review_source_access_policies p ON p.run_id=r.id WHERE r.id=?")
                .bind(run.to_string()).fetch_one(conn).await?;
        let read = Self {
            recipient: Recipient::Principal {
                run_id: run,
                principal_id: principal_id.into(),
            },
            idea: idea.parse()?,
            version: version.unwrap_or(0),
            unversioned: access::unversioned_workflow(snapshot.as_deref()),
        };
        if !read.legacy() && !permits_run(run) {
            return Err(AccessError::NotFound.into());
        }
        // Native errors are free-form and can quote otherwise unrelated local
        // bytes. Keep the conservative local policy check for all such text.
        if let Some(rules) = rules {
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
        pool: &SqlitePool,
        sources: &[SourceProvenance],
        permits_run: impl Fn(RunId) -> bool,
    ) -> Result<()> {
        let receipt = access::authorize_sources(pool, &self.recipient, sources).await?;
        if receipt.policy_version != self.version {
            return Err(AccessError::StaleAuthorization.into());
        }
        admit_bound_local(pool, &receipt, self.idea, self.unversioned, permits_run).await
    }
}

/// Capture the receipt and its execution's admitted inputs in one snapshot.
/// Continuation prompts append admissions to that original execution. Unversioned
/// histories may predate admissions. Versioned histories require their evidence.
pub async fn read_attach(
    pool: &SqlitePool,
    run: RunId,
    continuation: &str,
    principal_id: &str,
    permits_run: impl Fn(RunId) -> bool,
) -> Result<Option<String>> {
    let mut tx = pool.begin().await?;
    let (stage, execution, raw): (String, String, Option<String>) = sqlx::query_as(
        "SELECT c.stage_execution_id,c.agent_execution_id,r.raw_receipt_json
         FROM agent_work_continuations c LEFT JOIN p086_resurrection_raw_receipts r
         ON r.continuation_id=c.id WHERE c.id=? AND c.run_id=?",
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
