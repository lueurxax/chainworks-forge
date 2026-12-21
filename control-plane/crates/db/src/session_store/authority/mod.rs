//! One PostgreSQL authority for command, policy and execution records.
mod catalog;
pub(crate) mod advance;
pub(crate) mod advance_lifecycle;
pub(crate) mod control;
pub(crate) mod finish;
pub(crate) mod guards;
pub(crate) mod native;
pub(crate) mod publication;
pub(crate) mod queue;
pub(in crate::session_store) mod recovery;

use super::{get, Store};
use crate::repos::review_source_access::SourceProvenance;
use anyhow::{ensure, Context, Result};
use domain::ids::RunId;
use sqlx::PgPool;
use std::sync::{
    atomic::{AtomicI64, Ordering},
    Arc,
};

/// Validate the durable receipt shape at write time and during recovery.
/// Authorization and revocation still require a fresh graph for every release.
pub(crate) fn validate_principal_release(
    run_id: RunId,
    principal: &str,
    sources: &[SourceProvenance],
) -> Result<()> {
    ensure!(!principal.is_empty(), "principal_history_principal_missing");
    let valid_file = |run: RunId, name: &str, id: &str, sha: Option<&str>| {
        run == run_id
            && !name.trim().is_empty()
            && !id.trim().is_empty()
            && sha.is_none_or(|digest| {
                digest.len() == 64
                    && digest
                        .bytes()
                        .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
            })
    };
    for source in sources {
        let valid = match source {
            SourceProvenance::IdeaSeed { run_id: run, .. } => *run == run_id,
            SourceProvenance::WorkflowOutput { source } => {
                source.run_id == run_id && source.validate().is_ok()
            }
            SourceProvenance::FileGeneration {
                run_id,
                name,
                generation_id,
                source_sha256,
            } => valid_file(*run_id, name, generation_id, Some(source_sha256)),
            SourceProvenance::LegacyArtifact {
                run_id,
                name,
                artifact_id,
                source_sha256,
            } => valid_file(*run_id, name, artifact_id, source_sha256.as_deref()),
        };
        ensure!(valid, "principal_history_provenance");
    }
    Ok(())
}

#[derive(Default)]
pub(super) struct Runtime {
    native: native::Runtime,
    commits: AtomicI64,
    announced: AtomicI64,
    pub(super) confirmed: AtomicI64,
    // Exclusive admission covers both the durable commit and publication
    // of its frontier. Readers hold the matching read permit.
    token: std::sync::Mutex<String>,
}

impl Runtime {
    pub(crate) fn install_frontier(&self, seq: i64, token: String) {
        *self.token.lock().expect("execution frontier") = token;
        self.confirmed.store(seq, Ordering::Release);
    }

    pub(crate) fn token(&self) -> String {
        self.token.lock().expect("execution frontier").clone()
    }

    pub(super) async fn read(&self) -> tokio::sync::OwnedRwLockReadGuard<()> {
        self.native.access.clone().read_owned().await
    }

    pub(super) async fn write(&self) -> tokio::sync::OwnedRwLockWriteGuard<()> {
        self.native.access.clone().write_owned().await
    }

    pub(super) fn set_uncertain(&self, value: bool) {
        self.native.uncertain.store(value, Ordering::Release);
    }

    pub(super) fn observe(&self, seq: i64) {
        self.announced.fetch_max(seq, Ordering::Release);
        // Rolled-back savepoints may reuse a higher rowid on the next commit.
        self.commits.fetch_add(1, Ordering::Release);
    }
    fn pending(&self) -> bool {
        self.announced.load(Ordering::Acquire) > self.confirmed.load(Ordering::Acquire)
    }
}

pub(crate) fn announced(pool: &PgPool) -> i64 {
    get(pool).map_or(0, |s| s.authority.commits.load(Ordering::Acquire))
}

pub(crate) async fn confirm(pool: &PgPool) -> Result<()> {
    let store = get(pool).context("execution_owner_required")?;
    native::require_confirmed(&store)
}

/// Scheduler recovery verifies the full invocation just like daemon startup.
#[cfg(test)]
pub(crate) async fn bind_scheduler_run(
    conn: &mut sqlx::PgConnection, run: &str,
) -> anyhow::Result<()> {
    let idea = uuid::Uuid::new_v4().to_string();
    let now = chrono::Utc::now().to_rfc3339();
    if !sqlx::query_scalar::<_, bool>("SELECT EXISTS(SELECT 1 FROM runs WHERE id=$1)")
        .bind(run).fetch_one(&mut *conn).await?
    {
        sqlx::query("INSERT INTO ideas(id,title,body,created_at) VALUES($1,'scheduler','test',$2)")
            .bind(&idea).bind(&now).execute(&mut *conn).await?;
        sqlx::query("INSERT INTO runs(id,idea_id,status,current_state,workflow_id,workflow_title,workspace_root,artifact_root,started_at)
            VALUES($1,$2,'running','review','wf','wf','unused','unused',$3)")
            .bind(run).bind(&idea).bind(&now).execute(&mut *conn).await?;
    }
    Ok(())
}

/// Give the fixture an actual active stage, provider execution and source key.
#[cfg(test)]
pub(crate) async fn bind_scheduler_claim(
    conn: &mut sqlx::PgConnection, run: &str, item: &str,
) -> anyhow::Result<()> {
    bind_scheduler_run(conn, run).await?;
    let stage = uuid::Uuid::new_v4().to_string();
    let agent = uuid::Uuid::new_v4().to_string();
    let now = chrono::Utc::now().to_rfc3339();
    sqlx::query("INSERT INTO stage_executions(id,run_id,stage_id,label,status,started_at)
           VALUES($1,$2,'review','review','running',$3)")
        .bind(&stage).bind(run).bind(&now).execute(&mut *conn).await?;
    sqlx::query("INSERT INTO agent_executions(id,stage_execution_id,owner_id,agent_id,provider,status,started_at)
           VALUES($1,$2,$2,'producer','codex','running',$3)")
        .bind(&agent).bind(&stage).bind(&now).execute(&mut *conn).await?;
    sqlx::query("INSERT INTO artifact_source_generation_claims
           (run_id,owner_id,stage_execution_id,agent_execution_id,source_work_item_id,created_at,updated_at)
           VALUES($1,$2,$2,$3,$4,$5,$5)")
        .bind(run).bind(&stage).bind(&agent).bind(item).bind(&now).execute(&mut *conn).await?;
    let payload = serde_json::json!({"run_id":run,"provider":"codex","stage_id":"review",
        "stage_execution_id":stage,"agent_id":"producer","p058_claimed":{
            "agent_execution_id":agent,"artifact_claim_key":{"run_id":run,"stage_execution_id":stage,
            "owner_kind":"stage_execution","owner_id":stage,"agent_execution_id":agent,"source_work_item_id":item}}});
    let changed = sqlx::query("UPDATE work_items SET payload_json=$1, stage_id='review'
        WHERE run_id=$2 AND id=$3 AND status='running' AND attempt_count=1")
        .bind(payload.to_string()).bind(run).bind(item).execute(conn).await?;
    anyhow::ensure!(changed.rows_affected()==1,"scheduler_fixture_claim_missing");
    Ok(())
}
