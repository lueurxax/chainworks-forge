//! Agent and settlement records from a single confirmed statement snapshot.
use super::{AgentExecution, AgentExecutionId, RunId, StageExecutionId, SELECT_COLS};
use crate::{
    repos::agent_execution_runtime_facts::decode,
    review_storage::{bounded, REMOTE_DEADLINE},
    session_store::{authority::native, reader::diagnostics::Record, Store},
};
use anyhow::{ensure, Context, Result};
use domain::agent::{AgentExecutionRuntimeFacts, AgentStatus};
use sqlx::Row;

pub(crate) enum Filter {
    Id(AgentExecutionId),
    Run(RunId),
    Running(RunId),
    Stage(StageExecutionId),
    Activity(RunId, StageExecutionId),
}

#[derive(Default)]
pub struct Attempts {
    pub executions: Vec<AgentExecution>,
    pub facts: Vec<AgentExecutionRuntimeFacts>,
    pub invokes: Vec<crate::work_item::WorkItem>,
}

pub(crate) async fn read(store: &Store, filter: Filter, facts: bool) -> Result<Attempts> {
    let (id, stage, run, running) = match filter {
        Filter::Activity(run, stage) => {
            (None, Some(stage.to_string()), Some(run.to_string()), false)
        }
        Filter::Id(id) => (Some(id.to_string()), None, None, false),
        Filter::Stage(stage) => (None, Some(stage.to_string()), None, false),
        Filter::Run(run) => (None, None, Some(run.to_string()), false),
        Filter::Running(run) => (None, None, Some(run.to_string()), true),
    };
    let _admission = tokio::time::timeout(REMOTE_DEADLINE, store.publication_read())
        .await
        .context("agent_owner_timeout")?;
    native::require_confirmed(store)?;
    let rows = bounded(
        sqlx::query(include_str!("postgres.sql"))
            .bind(&store.id)
            .bind(&store.digest)
            .bind(store.execution_confirmed())
            .bind(&id)
            .bind(&stage)
            .bind(&run)
            .bind(running)
            .fetch_all(&store.pg),
    )
    .await?;
    ensure!(!rows.is_empty(), "agent_owner_missing");
    let mut result = Attempts::default();
    for row in rows {
        let Some(key) = row.try_get::<Option<String>, _>("identity")? else {
            for item in row.try_get::<Vec<String>, _>("invocations")? {
                let w: crate::work_item::WorkItem = serde_json::from_str(&item)?;
                ensure!(
                    w.kind == crate::work_item::WorkItemKind::InvokeAgent
                        && w.run_id.map(|r| r.to_string()) == run,
                    "invocation_owner_changed"
                );
                result.invokes.push(w);
            }
            continue;
        };
        ensure!(
            row.try_get::<bool, _>("matches")?,
            "agent_execution_guard_mismatch"
        );
        let body: serde_json::Value = serde_json::from_str(row.try_get("execution")?)?;
        ensure!(
            SELECT_COLS.split(',').all(|c| body.get(c.trim()).is_some()),
            "agent_execution_incomplete"
        );
        let execution: AgentExecution = serde_json::from_value(body)?;
        ensure!(execution.id.to_string() == key, "agent_execution_changed");
        if running && execution.status != AgentStatus::Running {
            continue;
        }
        if facts {
            if let Some(record) = row.try_get::<Option<&str>, _>("runtime")? {
                let fact = decode(Record::Facts(&serde_json::from_str(record)?))?;
                ensure!(
                    fact.agent_execution_id == execution.id,
                    "runtime_attempt_changed"
                );
                result.facts.push(fact);
            }
        }
        result.executions.push(execution);
    }
    for w in &result.invokes {
        let data: serde_json::Value = serde_json::from_str(&w.payload_json)?;
        if let Some(raw) = data.pointer("/p058_claimed/agent_execution_id") {
            let agent: AgentExecutionId = serde_json::from_value(raw.clone())?;
            ensure!(
                result.executions.iter().any(|e| e.id == agent),
                "invocation_execution_missing"
            );
        }
    }
    Ok(result)
}
