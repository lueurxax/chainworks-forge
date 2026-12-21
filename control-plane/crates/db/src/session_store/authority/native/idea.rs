//! Atomic intake of a new Idea. Keep the durable body, the existing
//! command journal and optional MCP request reservation in one commit.
use super::{standalone, Tx};
use crate::{
    repos::{
        command_journal, ideas,
        mcp_command_idempotency::{PENDING_SENTINEL, RETENTION_MS},
    },
    session_store::Store,
    write_class::WriteLane,
    writer,
};
use anyhow::{ensure, Context, Result};
use chrono::{DateTime, Utc};
use domain::{
    commands::{CallerContext, Command},
    idea::{Idea, IdeaStatus},
};
use serde_json::{json, Value};
use std::sync::Arc;

pub struct Creation<'a> {
    pub idea: &'a Idea,
    pub journal_id: &'a str,
    pub created_at: DateTime<Utc>,
    pub payload_json: &'a str,
    pub caller: &'a CallerContext,
}

pub(super) async fn insert(tx: &mut Tx, relation: &str, key: &str, image: &Value) -> Result<bool> {
    let n = sqlx::query(
        "INSERT INTO public.publication_guards(store_id,relation,identity,facts)
          VALUES ($1,$2,$3,$4::text::jsonb) ON CONFLICT(store_id,relation,identity) DO NOTHING",
    )
    .bind(&tx.id)
    .bind(relation)
    .bind(key)
    .bind(serde_json::to_string(image)?)
    .execute(&mut *tx.pg)
    .await?
    .rows_affected();
    Ok(n == 1)
}

pub(crate) async fn create(store: &Arc<Store>, cmd: &Creation<'_>) -> Result<()> {
    let op = writer::class_a_operation(
        "command.CreateIdea",
        WriteLane::OperatorCommand,
        cmd.journal_id,
    );
    op.validate()
        .map_err(|why| anyhow::anyhow!("invalid_create_idea: {}", why.as_str()))?;
    tokio::time::timeout(
        op.deadline.min(crate::review_storage::REMOTE_DEADLINE),
        write(store, cmd),
    )
    .await
    .context("create_idea_commit_unknown")?
}

async fn write(store: &Arc<Store>, cmd: &Creation<'_>) -> Result<()> {
    let caller = cmd.caller;
    let idea = cmd.idea;
    use domain::commands::PrincipalClass;
    ensure!(
        caller.principal_class == PrincipalClass::Operator
            || (caller.principal_class == PrincipalClass::Agent
                && idea.workspace_root_path.is_none()),
        "idea_creation_denied"
    );
    let Command::CreateIdea(c) = serde_json::from_str(cmd.payload_json)? else {
        anyhow::bail!("idea_command_mismatch");
    };
    ensure!(
        idea.title == c.title
            && idea.body == c.body
            && idea.project_key == c.project_key
            && idea.workspace_root_path == c.workspace_root_path
            && idea.status == IdeaStatus::Draft
            && idea.archived_at.is_none()
            && !caller.principal_id.is_empty()
            && uuid::Uuid::parse_str(cmd.journal_id)?.get_version_num() == 4,
        "idea_command_mismatch"
    );
    let mut tx = standalone(store).await?;
    // The creation order breaks ties between identical source timestamps.
    // Take it only after admission. The journal and MCP key also have unique
    // owner-scoped indices, including for two different clients racing.
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1 || ':ideas',0))")
        .bind(&tx.id)
        .execute(&mut *tx.pg)
        .await?;
    let sequence:i64=sqlx::query_scalar(
        "SELECT coalesce((SELECT max((facts->>'rowid')::bigint)
                 FROM public.publication_guards WHERE store_id=$1 AND relation='ideas'),0)+1
           FROM public.execution_frontiers f WHERE f.store_id=$1 AND f.applied_seq=$2
           AND NOT EXISTS(SELECT 1 FROM public.publication_guards WHERE store_id=$1 AND relation='review_source_quarantine')
           FOR SHARE OF f")
        .bind(&tx.id).bind(store.execution_confirmed()).fetch_one(&mut *tx.pg).await?;
    let mut row = serde_json::to_value(idea)?;
    row["rowid"] = json!(sequence);
    row["created_at"] = json!(idea.created_at.to_rfc3339());
    let (journal, mcp) = intake(
        &mut tx,
        "CreateIdea",
        None,
        caller,
        cmd.journal_id,
        cmd.payload_json,
        cmd.created_at,
    )
    .await?;
    ensure!(
        insert(&mut tx, "ideas", &idea.id.to_string(), &row).await?,
        "duplicate_idea"
    );
    tx.commit(None).await
}

pub(super) async fn intake(
    tx: &mut Tx,
    command: &str,
    run: Option<domain::ids::RunId>,
    caller: &CallerContext,
    journal_id: &str,
    payload_json: &str,
    created_at: DateTime<Utc>,
) -> Result<(Value, Value)> {
    ensure!(
        !caller.principal_id.is_empty()
            && uuid::Uuid::parse_str(journal_id)?.get_version_num() == 4,
        "invalid_command_identity"
    );
    let at = Utc::now();
    let mut mcp = Value::Null;
    if let Some(key) = caller.mcp_idempotency_key.as_deref() {
        let hash = caller
            .mcp_idempotency_request_hash
            .as_deref()
            .context("missing_mcp_request_hash")?;
        mcp = json!({"idempotency_key":key,"tool_name":caller.caller_tool,"caller_fingerprint":caller.principal_id,
            "canonical_request_hash":hash,"row_id":caller.boundary_row_id,"command_journal_id":null,
            "result_json":PENDING_SENTINEL,"result_hash":null,"committed_at_ms":at.timestamp_millis(),
            "expires_at_ms":at.timestamp_millis()+RETENTION_MS,"created_at":at.to_rfc3339()});
        ensure!(
            insert(tx, "control_mcp_command_idempotency", key, &mcp).await?,
            "IDEMPOTENCY_IN_FLIGHT: idempotency key already claimed or committed"
        );
    }
    let journal = json!({
        "id":journal_id,"command_type":command,"payload_json":payload_json,
        "run_id":run,"created_at":created_at.to_rfc3339(),"completed_at":at.to_rfc3339(),
        "result_status":"completed","error":null,"caller_surface":caller.surface.to_string(),
        "caller_principal_id":caller.principal_id,"caller_principal_class":caller.principal_class.to_string(),
        "caller_tool":caller.caller_tool,"request_id":caller.request_id,"caller_class":caller.caller_class,
        "mcp_idempotency_key":caller.mcp_idempotency_key,"boundary_row_id":caller.boundary_row_id
    });
    ensure!(
        insert(tx, "control_command_journal", journal_id, &journal).await?,
        "duplicate_journal"
    );
    Ok((journal, mcp))
}

pub(crate) async fn result(
    store: &Arc<Store>,
    key: &str,
    reply: &str,
    hash: Option<&str>,
    journal: Option<&str>,
) -> Result<bool> {
    let op = writer::repository_transaction_operation("command.McpResult");
    op.validate()
        .map_err(|why| anyhow::anyhow!("invalid_mcp_result: {}", why.as_str()))?;
    tokio::time::timeout(op.deadline.min(crate::review_storage::REMOTE_DEADLINE),async{
        let mut tx=standalone(store).await?;
        let fields=json!({"result_json":reply,"result_hash":hash,"command_journal_id":journal,"committed_at_ms":Utc::now().timestamp_millis()});
        let n=sqlx::query("UPDATE public.publication_guards SET facts=facts || $4::text::jsonb
            WHERE store_id=$1 AND relation='control_mcp_command_idempotency' AND identity=$2
              AND facts->>'idempotency_key'=$2 AND facts->>'result_json'=$3")
            .bind(&tx.id).bind(key).bind(PENDING_SENTINEL).bind(fields.to_string()).execute(&mut *tx.pg).await?.rows_affected();
        if n==0{tx.rollback().await?;return Ok(false);}
        tx.commit(None).await?;
        Ok(true)
    }).await.context("mcp_result_commit_unknown")?
}
