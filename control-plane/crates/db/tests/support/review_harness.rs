//! Shared PostgreSQL review/storage integration test helpers.
//! Accepts an explicit `PgPool` so every test binary can include this module
//! independently without referencing fixture or record test modules.
#![allow(dead_code)]

use anyhow::Result;
use db::{
    repos::{
        review_source_access::{self as access, PolicyRule, Recipient},
        workflow_outputs::{self as outputs, CommitOutputs},
    },
    review_storage::search::{self, SearchRequest},
    write_class::WriteLane,
    writer::{begin_registered_immediate_transaction, class_a_operation, QueuedTransaction},
};
use domain::ids::{IdeaId, RunId, StageExecutionId};
use sqlx::{postgres::{PgConnectOptions, PgPoolOptions}, PgPool};
use std::{collections::BTreeMap, str::FromStr};

pub async fn seed_review_run(pool: &PgPool, title: &str, workflow_id: &str) -> Result<RunId> {
    let (run, idea) = (RunId::new(), IdeaId::new().to_string());
    sqlx::query("INSERT INTO ideas(id,title,body,created_at) VALUES($1,$2,'test','now')")
        .bind(&idea).bind(title).execute(pool).await?;
    sqlx::query(
        "INSERT INTO runs(id,idea_id,workflow_id,workflow_title,workspace_root,artifact_root,started_at) \
         VALUES($1,$2,$3,$3,'unused','unused','now')",
    )
    .bind(run.to_string()).bind(idea).bind(workflow_id).execute(pool).await?;
    Ok(run)
}

pub async fn seed_review_run_and_stage(pool: &PgPool, title: &str) -> Result<(RunId, String)> {
    let run = seed_review_run(pool, title, "wf").await?;
    sqlx::query("UPDATE runs SET status='running',current_state='review' WHERE id=$1")
        .bind(run.to_string()).execute(pool).await?;
    let stage = seed_stage(pool, run, "review", Some("running")).await?;
    Ok((run, stage))
}

pub async fn seed_stage(pool: &PgPool, run: RunId, stage_id: &str, status: Option<&str>) -> Result<String> {
    let stage = StageExecutionId::new().to_string();
    let sql = if status.is_some() {
        "INSERT INTO stage_executions(id,run_id,stage_id,label,status,started_at) VALUES($1,$2,$3,$3,$4,'now')"
    } else {
        "INSERT INTO stage_executions(id,run_id,stage_id,label,started_at) VALUES($1,$2,$3,$3,'now')"
    };
    let mut query = sqlx::query(sql).bind(&stage).bind(run.to_string()).bind(stage_id);
    if let Some(status) = status {
        query = query.bind(status);
    }
    query.execute(pool).await?;
    Ok(stage)
}

#[allow(clippy::too_many_arguments)]
pub async fn commit_output(
    pool: &PgPool,
    run_id: RunId,
    stage_execution_id: &str,
    agent_execution_id: Option<&str>,
    expected_generation: i64,
    idempotency_key: &str,
    inputs: &[String],
    name: &str,
    body: &str,
) -> Result<i64> {
    let values = BTreeMap::from([(name.to_owned(), body.to_owned())]);
    outputs::commit(pool, &CommitOutputs {
        run_id, stage_execution_id, agent_execution_id, expected_generation, idempotency_key, inputs, outputs: &values,
    }).await
}

#[allow(clippy::too_many_arguments)]
pub async fn publish_next_output(
    pool: &PgPool,
    run_id: RunId,
    stage_execution_id: &str,
    agent_execution_id: Option<&str>,
    idempotency_key: &str,
    inputs: &[String],
    name: &str,
    body: &str,
) -> Result<i64> {
    let generation = outputs::current_generation(pool, run_id).await?;
    commit_output(pool, run_id, stage_execution_id, agent_execution_id, generation, idempotency_key, inputs, name, body).await
}

pub fn principal(run_id: RunId, principal_id: &str) -> Recipient {
    Recipient::Principal { run_id, principal_id: principal_id.into() }
}

pub fn policy_rule(recipient: &Recipient, source_name: &str, allowed: bool) -> PolicyRule {
    PolicyRule { recipient: recipient.clone(), source_name: source_name.into(), allowed }
}

pub async fn deny_source(
    pool: &PgPool,
    run_id: RunId,
    expected_version: i64,
    recipient: &Recipient,
    source_name: &str,
) -> Result<i64> {
    access::configure(pool, run_id, expected_version, &[policy_rule(recipient, source_name, false)]).await
}

pub fn search_request(query: &str, language: &str, limit: u32, cursor: Option<String>) -> SearchRequest {
    SearchRequest { query: query.into(), language: language.into(), review_pass_id: None, limit, cursor }
}

pub async fn index_all_acceptances(pool: &PgPool, run_id: RunId) -> Result<()> {
    let ids: Vec<i64> = sqlx::query_scalar(
        "SELECT event_id FROM review_storage_acceptances WHERE run_id=$1 ORDER BY event_id",
    ).bind(run_id.to_string()).fetch_all(pool).await?;
    for id in ids {
        search::project_event(pool, id).await?;
    }
    Ok(())
}

pub async fn begin_commit_tx(pool: &PgPool, key: &str) -> Result<QueuedTransaction> {
    let op = class_a_operation("workflow_outputs.commit", WriteLane::CriticalBarrier, key);
    begin_registered_immediate_transaction(pool, op, "test").await
}

pub async fn role_pool(dsn: &str, username: &str) -> Result<PgPool> {
    Ok(PgPoolOptions::new()
        .max_connections(2)
        .connect_with(PgConnectOptions::from_str(dsn)?.username(username))
        .await?)
}
