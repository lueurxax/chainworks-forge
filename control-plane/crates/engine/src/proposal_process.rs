//! Durable launch ownership for retained proposal restoration.
use acp::adapters::{AcpLaunchObserver, AcpLaunchedProcess};
use anyhow::{ensure, Context, Result};
use chrono::Utc;
use db::write_class::WriteLane;
use db::writer::{begin_registered_immediate_transaction, class_a_operation};
use domain::ids::{AgentExecutionId, RunId};
use sqlx::PgPool;
use std::{collections::HashSet, time::Duration};

const SANDBOX_LIFETIME: &str = "seatbelt_label_v1";
const BOUNDED_MODEL_API: &str = "bounded_model_api";

pub struct LaunchObserver {
    pool: PgPool,
    run: RunId,
    stage: String,
    agent: String,
    dispatch_key: String,
}

impl LaunchObserver {
    pub fn new(
        pool: PgPool,
        run: RunId,
        stage: String,
        agent: String,
        dispatch_key: impl Into<String>,
    ) -> Self {
        Self {
            pool,
            run,
            stage,
            agent,
            dispatch_key: dispatch_key.into(),
        }
    }

    async fn persist(&self, kind: &str, process: Option<ProcessIdentity>) -> Result<()> {
        let operation = class_a_operation(
            "workflow_outputs.draft_process",
            WriteLane::CriticalBarrier,
            format!("launch:{}:{}", self.agent, self.dispatch_key),
        );
        let mut tx = begin_registered_immediate_transaction(
            &self.pool,
            operation,
            "workflow_outputs.draft_process",
        )
        .await?;
        let source: Option<String> = sqlx::query_scalar(
            "SELECT w.id
             FROM artifact_source_generation_claims c
             JOIN work_items w ON w.id=c.source_work_item_id AND w.run_id=c.run_id
             JOIN agent_executions a ON a.id=c.agent_execution_id AND a.stage_execution_id=c.stage_execution_id
             JOIN stage_executions s ON s.id=c.stage_execution_id AND s.run_id=c.run_id
             JOIN runs r ON r.id=c.run_id
             WHERE c.run_id=$1 AND c.stage_execution_id=$2 AND c.agent_execution_id=$3
               AND c.owner_kind='stage_execution' AND c.owner_id=s.id
               AND c.claim_state='active' AND c.closed_at IS NULL
               AND c.superseded_at IS NULL AND c.superseding_work_item_id IS NULL
               AND c.superseded_by_agent_execution_id IS NULL
               AND w.status='running' AND w.kind='invoke_agent'
               AND r.status='running' AND r.cancellation_requested_at IS NULL
               AND a.status='running' AND s.status='running' AND s.stage_id=r.current_state
               AND a.agent_id='proposal_writer'
               AND ($4!='bounded_model_api' OR a.provider='ollama_text')
               AND forge.field(w.payload_json,'$.task_name')='refine_proposal'
               AND forge.field(w.payload_json,'$.workflow_output_execution')=a.id
               AND forge.field(w.payload_json,'$.p058_claimed.agent_execution_id')=a.id",
        )
        .bind(self.run.to_string()).bind(&self.stage).bind(&self.agent).bind(kind)
        .fetch_optional(&mut **tx).await?;
        let source = source.context("provider_process_launch_scope_changed")?;
        let observed_at = Utc::now().to_rfc3339();
        let process_id = process.as_ref().map(|p| p.pid);
        let group = process.as_ref().map(|p| p.group);
        let uid = process.as_ref().map(|p| p.uid);
        let start = process.as_ref().map(|p| p.start.as_str());
        let sandbox = process.as_ref().map(|_| SANDBOX_LIFETIME);
        let inserted = sqlx::query(
            "WITH proposed AS MATERIALIZED (
    SELECT ($1)::text AS run_id, ($2)::text AS stage_execution_id, ($3)::text AS agent_execution_id, ($4)::text AS source_work_item_id, ($5)::text AS dispatch_key, ($6)::text AS process_kind, ($7)::bigint AS process_id, ($8)::bigint AS process_group_id, ($9)::bigint AS process_uid, ($10)::text AS process_start_identity, ($11)::text AS bound_at, ($12)::text AS terminated_at, ($13)::text AS sandbox_lifetime
)
INSERT INTO workflow_proposal_provider_processes (run_id,stage_execution_id,agent_execution_id,source_work_item_id,dispatch_key,process_kind,process_id,process_group_id,process_uid,process_start_identity,bound_at,terminated_at,sandbox_lifetime)
    SELECT excluded.run_id,excluded.stage_execution_id,excluded.agent_execution_id,excluded.source_work_item_id,excluded.dispatch_key,excluded.process_kind,excluded.process_id,excluded.process_group_id,excluded.process_uid,excluded.process_start_identity,excluded.bound_at,excluded.terminated_at,excluded.sandbox_lifetime FROM proposed excluded
    WHERE NOT EXISTS (SELECT 1 FROM workflow_proposal_provider_processes WHERE (workflow_proposal_provider_processes.run_id=excluded.run_id AND workflow_proposal_provider_processes.agent_execution_id=excluded.agent_execution_id AND workflow_proposal_provider_processes.dispatch_key=excluded.dispatch_key))",
        )
        .bind(self.run.to_string()).bind(&self.stage).bind(&self.agent).bind(&source)
        .bind(&self.dispatch_key).bind(kind).bind(process_id).bind(group).bind(uid).bind(start)
        .bind(&observed_at).bind((kind == "in_process_fixture").then_some(&observed_at)).bind(sandbox)
        .execute(&mut **tx).await?.rows_affected();
        ensure!(kind != BOUNDED_MODEL_API || inserted == 1, "bounded_model_api_already_admitted");
        let identical: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM workflow_proposal_provider_processes
             WHERE run_id=$1 AND stage_execution_id=$2 AND agent_execution_id=$3 AND source_work_item_id=$4
               AND dispatch_key=$5 AND process_kind=$6 AND process_id IS NOT DISTINCT FROM $7 AND process_group_id IS NOT DISTINCT FROM $8
               AND process_uid IS NOT DISTINCT FROM $9 AND process_start_identity IS NOT DISTINCT FROM $10 AND sandbox_lifetime IS NOT DISTINCT FROM $11)",
        )
        .bind(self.run.to_string()).bind(&self.stage).bind(&self.agent).bind(&source)
        .bind(&self.dispatch_key).bind(kind).bind(process_id).bind(group).bind(uid).bind(start).bind(sandbox)
        .fetch_one(&mut **tx).await?;
        ensure!(identical, "provider_process_launch_identity_conflict");
        tx.commit().await
    }
}

#[async_trait::async_trait]
impl AcpLaunchObserver for LaunchObserver {
    async fn provider_process_launched(&self, process: AcpLaunchedProcess) -> Result<()> {
        let pid = i64::from(process.child_pid);
        let identity = observed_process(pid).context("provider_process_launch_unobservable")?;
        ensure!(
            identity.uid == current_uid()
                && identity.group == pid
                && identity.group == i64::from(process.process_group_id),
            "provider_process_launch_unobservable"
        );
        let agent: AgentExecutionId = self.agent.parse()?;
        let marked = tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                // Spawn may return after execing sandbox-exec but before
                // sandbox-exec applies the profile. No ACP request is sent
                // until this marker and the exact launch identity are durable.
                if observed_process(pid).as_ref() != Some(&identity) {
                    return false;
                }
                if acp::p114_lifetime::contains_process(agent, pid as i32) == Some(true) {
                    return observed_process(pid).as_ref() == Some(&identity);
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap_or(false);
        ensure!(marked, "provider_process_lifetime_unobservable");
        self.persist("subprocess", Some(identity)).await
    }

    async fn in_process_fixture_admitted(&self) -> Result<()> {
        self.persist("in_process_fixture", None).await
    }

    async fn bounded_model_api_admitted(&self) -> Result<()> {
        self.persist(BOUNDED_MODEL_API, None).await
    }

    async fn bounded_model_api_finished(&self) -> Result<()> {
        let operation = class_a_operation(
            "workflow_outputs.draft_process",
            WriteLane::CriticalBarrier,
            format!("termination:{}:{}", self.agent, self.dispatch_key),
        );
        let mut tx = begin_registered_immediate_transaction(
            &self.pool,
            operation,
            "workflow_outputs.draft_process",
        )
        .await?;
        let changed = sqlx::query(
            "UPDATE workflow_proposal_provider_processes SET terminated_at=$1
             WHERE run_id=$2 AND stage_execution_id=$3 AND agent_execution_id=$4 AND dispatch_key=$5
               AND process_kind='bounded_model_api' AND terminated_at IS NULL",
        )
        .bind(Utc::now().to_rfc3339()).bind(self.run.to_string()).bind(&self.stage).bind(&self.agent)
        .bind(&self.dispatch_key).execute(&mut **tx).await?.rows_affected();
        ensure!(changed == 1, "bounded_model_api_admission_missing");
        tx.commit().await
    }
}

/// P058 may skip force detach only for a staged retained proposal whose
/// current work item and durable provider bindings can all be reconciled.
pub async fn allows_startup_staged_recovery(
    pool: &PgPool,
    run: RunId,
    stage: &str,
    agent: &str,
) -> Result<bool> {
    let candidate: Option<(String, String)> = sqlx::query_as(
        "SELECT o.source_work_item_id,
                COALESCE(r.source_agent_execution_id, root.source_agent_execution_id,d.agent_execution_id)
         FROM workflow_output_submissions d
         JOIN workflow_output_submission_origins o ON o.run_id=d.run_id AND o.agent_execution_id=d.agent_execution_id
         JOIN artifact_source_generation_claims c ON c.run_id=d.run_id AND c.stage_execution_id=d.stage_execution_id
           AND c.agent_execution_id=d.agent_execution_id AND c.source_work_item_id=o.source_work_item_id
           AND c.owner_kind='stage_execution' AND c.owner_id=d.stage_execution_id
           AND c.claim_state='active' AND c.closed_at IS NULL
         JOIN work_items w ON w.id=o.source_work_item_id AND w.run_id=d.run_id AND w.status='running'
         LEFT JOIN workflow_output_recovery_sources r ON r.run_id=d.run_id AND r.agent_execution_id=d.agent_execution_id
         LEFT JOIN workflow_proposal_draft_successors s ON s.run_id=d.run_id AND s.agent_execution_id=d.agent_execution_id
         LEFT JOIN workflow_proposal_draft_revisions root ON root.run_id=s.run_id AND root.draft_revision_id=s.root_revision_id
         WHERE d.run_id=$1 AND d.stage_execution_id=$2 AND d.agent_execution_id=$3 AND d.task_name='refine_proposal'
           AND NOT EXISTS(SELECT 1 FROM workflow_output_generations g WHERE g.run_id=d.run_id AND g.agent_execution_id=d.agent_execution_id)",
    )
    .bind(run.to_string()).bind(stage).bind(agent).fetch_optional(pool).await?;
    let Some((item, source)) = candidate else {
        return Ok(false);
    };
    prove_processes(pool, run, &source, Some((stage, &item)), None).await
}

/// A stage can use its ordinary dispatch path when there is no staged response
/// from the reclaimed item. An existing staged response needs termination proof.
pub async fn allows_interrupted_restore(
    pool: &PgPool,
    run: RunId,
    stage: &str,
    work_item: &str,
    current_agent: &str,
) -> Result<bool> {
    let source: Option<String> = sqlx::query_scalar(
        "SELECT COALESCE(r.source_agent_execution_id, root.source_agent_execution_id,d.agent_execution_id)
         FROM workflow_output_submissions d
         JOIN workflow_output_submission_origins o ON o.run_id=d.run_id AND o.agent_execution_id=d.agent_execution_id
           AND o.stage_execution_id=d.stage_execution_id AND o.source_work_item_id=$3
         JOIN artifact_source_generation_claims c ON c.run_id=d.run_id AND c.stage_execution_id=d.stage_execution_id
           AND c.agent_execution_id=d.agent_execution_id AND c.source_work_item_id=$3 AND c.claim_state='superseded'
         JOIN agent_executions a ON a.id=d.agent_execution_id AND a.status='cancelled'
         LEFT JOIN workflow_output_recovery_sources r ON r.run_id=d.run_id AND r.agent_execution_id=d.agent_execution_id
         LEFT JOIN workflow_proposal_draft_successors s ON s.run_id=d.run_id AND s.agent_execution_id=d.agent_execution_id
         LEFT JOIN workflow_proposal_draft_revisions root ON root.run_id=s.run_id AND root.draft_revision_id=s.root_revision_id
         WHERE d.run_id=$1 AND d.stage_execution_id=$2 AND d.agent_execution_id<>$4 AND d.task_name='refine_proposal'
           AND NOT EXISTS(SELECT 1 FROM workflow_output_generations g WHERE g.run_id=d.run_id AND g.agent_execution_id=d.agent_execution_id)
         ORDER BY d.created_at DESC,d.agent_execution_id DESC LIMIT 1",
    )
    .bind(run.to_string()).bind(stage).bind(work_item).bind(current_agent).fetch_optional(pool).await?;
    let Some(source) = source else {
        return Ok(true);
    };
    prove_processes(
        pool,
        run,
        &source,
        Some((stage, work_item)),
        Some(current_agent),
    )
    .await
}

/// A new stage retry may carry the original root and later amendments. Check
/// its original author and any prior repair dispatches on that root.
pub async fn allows_bound_retry_restore(
    pool: &PgPool,
    revision: &db::repos::workflow_outputs::drafts::DraftRevision,
    current_agent: &str,
) -> Result<bool> {
    prove_processes(
        pool,
        revision.basis.run_id,
        &revision.basis.source_agent_execution_id,
        None,
        Some(current_agent),
    )
    .await
}

/// Private file capture needs the exact current claim and the same process
/// termination evidence as staged recovery.
pub async fn allows_current_file_capture(
    pool: &PgPool,
    run: RunId,
    stage: &str,
    agent: &str,
) -> Result<bool> {
    let active: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1
            FROM workflow_proposal_provider_processes p
            JOIN artifact_source_generation_claims c ON c.run_id=p.run_id
              AND c.stage_execution_id=p.stage_execution_id AND c.agent_execution_id=p.agent_execution_id
              AND c.source_work_item_id=p.source_work_item_id
            JOIN work_items w ON w.id=c.source_work_item_id AND w.run_id=c.run_id
            JOIN runs r ON r.id=c.run_id
            WHERE p.run_id=$1 AND p.stage_execution_id=$2 AND p.agent_execution_id=$3
              AND p.dispatch_key='primary' AND c.owner_kind='stage_execution' AND c.owner_id=c.stage_execution_id
              AND c.claim_state='active' AND c.closed_at IS NULL
              AND c.superseded_at IS NULL AND c.superseding_work_item_id IS NULL
              AND c.superseded_by_agent_execution_id IS NULL
              AND r.status='running' AND r.cancellation_requested_at IS NULL AND w.status='running')",
    )
    .bind(run.to_string())
    .bind(stage)
    .bind(agent)
    .fetch_one(pool)
    .await?;
    if !active {
        return Ok(false);
    }
    prove_processes(pool, run, agent, None, None).await
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ProcessIdentity {
    pid: i64,
    group: i64,
    uid: i64,
    start: String,
}

#[derive(sqlx::FromRow)]
struct ProcessRecord {
    agent_execution_id: String,
    dispatch_key: String,
    process_kind: String,
    process_id: Option<i64>,
    process_group_id: Option<i64>,
    process_uid: Option<i64>,
    process_start_identity: Option<String>,
    terminated_at: Option<String>,
    sandbox_lifetime: Option<String>,
}

async fn prove_processes(
    pool: &PgPool,
    run: RunId,
    source: &str,
    work: Option<(&str, &str)>,
    current_agent: Option<&str>,
) -> Result<bool> {
    let rows = sqlx::query_as::<_, ProcessRecord>(
        "SELECT p.agent_execution_id,p.dispatch_key,p.process_kind,p.process_id,p.process_group_id,
                p.process_uid,p.process_start_identity,p.terminated_at,p.sandbox_lifetime
         FROM workflow_proposal_provider_processes p
         WHERE p.run_id=$1 AND ($5::text IS NULL OR p.agent_execution_id<>$5)
           AND (p.agent_execution_id=$2 OR (p.stage_execution_id=$3 AND p.source_work_item_id=$4)
             OR EXISTS(
               SELECT 1 FROM workflow_proposal_draft_revisions r
               JOIN workflow_proposal_draft_grants g ON g.root_revision_id=r.root_revision_id
               WHERE r.run_id=$1 AND r.source_agent_execution_id=$2 AND r.parent_revision_id IS NULL
                 AND g.current_agent_execution_id=p.agent_execution_id AND p.dispatch_key='draft_repair:'||g.grant_id
             ))",
    )
    .bind(run.to_string()).bind(source).bind(work.map(|(stage, _)| stage))
    .bind(work.map(|(_, item)| item)).bind(current_agent).fetch_all(pool).await?;
    if !rows
        .iter()
        .any(|row| row.agent_execution_id == source && row.dispatch_key == "primary")
    {
        return Ok(false);
    }
    let mut empty_agents = HashSet::new();
    for row in rows {
        if matches!(row.process_kind.as_str(), "in_process_fixture" | BOUNDED_MODEL_API)
            && row.terminated_at.is_some()
        {
            continue;
        }
        // Earlier receipts used process-group absence and cannot prove that
        // detached descendants lost their private-output authority.
        if row.sandbox_lifetime.as_deref() != Some(SANDBOX_LIFETIME) {
            return Ok(false);
        }
        if row.terminated_at.is_some() {
            continue;
        }
        let (Some(pid), Some(group), Some(uid), Some(start)) = (
            row.process_id,
            row.process_group_id,
            row.process_uid,
            row.process_start_identity.as_deref(),
        ) else {
            return Ok(false);
        };
        let (Ok(agent), Ok(real_uid)) = (
            row.agent_execution_id.parse::<AgentExecutionId>(),
            u32::try_from(uid),
        ) else {
            return Ok(false);
        };
        if !empty_agents.contains(&agent) {
            // The PID is historical metadata, not a handle to any current
            // process. Query the inherited containment identity instead.
            if !tokio::task::spawn_blocking(move || {
                acp::p114_lifetime::tree_is_empty(agent, real_uid)
            })
            .await?
            {
                return Ok(false);
            }
            empty_agents.insert(agent);
        }
        let operation = class_a_operation(
            "workflow_outputs.draft_process",
            WriteLane::CriticalBarrier,
            format!(
                "termination:{}:{}",
                row.agent_execution_id, row.dispatch_key
            ),
        );
        let mut tx = begin_registered_immediate_transaction(
            pool,
            operation,
            "workflow_outputs.draft_process",
        )
        .await?;
        let changed = sqlx::query(
            "UPDATE workflow_proposal_provider_processes SET terminated_at=COALESCE(terminated_at,$1)
             WHERE run_id=$2 AND agent_execution_id=$3 AND dispatch_key=$4 AND process_kind='subprocess'
               AND process_id=$5 AND process_group_id=$6 AND process_uid=$7 AND process_start_identity=$8
               AND sandbox_lifetime=$9",
        )
        .bind(Utc::now().to_rfc3339()).bind(run.to_string()).bind(&row.agent_execution_id)
        .bind(&row.dispatch_key).bind(pid).bind(group).bind(uid).bind(start).bind(SANDBOX_LIFETIME)
        .execute(&mut **tx).await?.rows_affected();
        ensure!(changed == 1, "provider_process_termination_binding_changed");
        tx.commit().await?;
    }
    Ok(true)
}

#[cfg(target_os = "macos")]
fn observed_process(pid: i64) -> Option<ProcessIdentity> {
    let pid = i32::try_from(pid).ok().filter(|pid| *pid > 0)?;
    let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of::<libc::proc_bsdinfo>() as i32;
    let read = unsafe {
        libc::proc_pidinfo(
            pid,
            libc::PROC_PIDTBSDINFO,
            0,
            (&mut info as *mut libc::proc_bsdinfo).cast(),
            size,
        )
    };
    (read == size && info.pbi_pid == pid as u32 && info.pbi_start_tvsec > 0).then(|| {
        ProcessIdentity {
            pid: i64::from(pid),
            group: i64::from(info.pbi_pgid),
            uid: i64::from(info.pbi_uid),
            start: format!("{}.{:06}", info.pbi_start_tvsec, info.pbi_start_tvusec),
        }
    })
}

#[cfg(not(target_os = "macos"))]
fn observed_process(_: i64) -> Option<ProcessIdentity> {
    None
}

#[cfg(unix)]
fn current_uid() -> i64 {
    i64::from(unsafe { libc::geteuid() })
}

#[cfg(not(unix))]
fn current_uid() -> i64 {
    -1
}

#[cfg(all(test, target_os = "macos"))]
mod tests;
