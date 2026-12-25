//! Durable private proposal history. These APIs never publish workflow outputs.
//! Grant issuance is an engine operation; external callers may only apply an issued grant.
use super::{
    check_base, objects, read_at, read_at_metadata_conn, submissions, CommitOutputs, OutputError,
};
use crate::evidence_spool::sha256_hex;
use crate::write_class::WriteLane;
use crate::writer::{begin_registered_immediate_transaction, class_a_operation};
use anyhow::Result;
use chrono::Utc;
use domain::ids::RunId;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::{Connection, Row, PgConnection, PgPool};
use std::collections::BTreeMap;

mod budget;
mod dispatch;
#[cfg(test)]
mod residency_tests;
mod successors;
pub use super::patch::apply as apply_draft_operations;
pub use dispatch::{
    finish_provider_send, reconcile_provider_sends, rejected_amendment_responses,
    reserve_provider_send, summary,
};
pub use successors::{bind_retry_successor, bound_retry_revision};

pub const NATIVE_SEMANTIC_DEFECT_PREFIX: &str = "p114-semantic-";

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct DraftBasis {
    pub run_id: RunId,
    pub source_stage_execution_id: String,
    pub source_agent_execution_id: String,
    pub task_name: String,
    pub review_pass_id: String,
    pub input_generation: i64,
    /// All present declared task inputs, hashed at the pinned generation.
    pub input_hashes: BTreeMap<String, String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct DraftRevision {
    pub draft_revision_id: String,
    pub parent_revision_id: Option<String>,
    pub root_revision_id: String,
    pub basis: DraftBasis,
    /// Exact declared read set; generation zero records an absent input.
    pub input_versions: BTreeMap<String, i64>,
    pub output_hashes: BTreeMap<String, String>,
    pub outputs: BTreeMap<String, String>,
    pub settling_stage_execution_id: String,
    pub settling_agent_execution_id: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct LogicalItem {
    pub array_pointer: String,
    pub id_field: String,
    pub item_id: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "target", rename_all = "snake_case", deny_unknown_fields)]
pub enum ScopedJsonField {
    Pointer {
        path: String,
        operation: String,
    },
    ItemField {
        item: LogicalItem,
        field: String,
    },
    /// An archived string row has no embedded ID. A registered content digest
    /// gives it the same immutable association as a tagged row.
    PinnedText {
        item: LogicalItem,
        text_field: String,
        known_text_hashes: Vec<String>,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum AmendmentScope {
    Json {
        /// Exact field pointers; relative to logical_item when present, otherwise document root.
        allowed_paths: Vec<String>,
        allowed_operations: Vec<String>,
        logical_item: Option<LogicalItem>,
    },
    Markdown {
        old_text: String,
    },
    JsonFields {
        fields: Vec<ScopedJsonField>,
    },
    Bundle {
        outputs: BTreeMap<String, AmendmentScope>,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct IssueGrant {
    pub basis: DraftBasis,
    pub current_stage_execution_id: String,
    pub current_agent_execution_id: String,
    pub parent_revision_id: String,
    pub defect_id: String,
    pub output_name: String,
    pub scope: AmendmentScope,
    /// Overall repair limit from the frozen run binding. Each defect gets up to two attempts.
    pub max_amendments: u32,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct AmendmentGrant {
    pub grant_id: String,
    pub request: IssueGrant,
    pub parent_hashes: BTreeMap<String, String>,
    pub markdown_old_sha256: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum DraftOperation {
    Json {
        output_name: String,
        op: String,
        path: String,
        #[serde(
            default,
            skip_serializing_if = "Option::is_none",
            deserialize_with = "patch_value"
        )]
        value: Option<Value>,
    },
    Markdown {
        output_name: String,
        old_text: String,
        new_text: String,
    },
}

fn patch_value<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<Option<Value>, D::Error> {
    Value::deserialize(deserializer).map(Some)
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct AmendDraft {
    pub schema_version: u32,
    pub basis: DraftBasis,
    pub current_stage_execution_id: String,
    pub current_agent_execution_id: String,
    pub parent_revision_id: String,
    pub parent_hashes: BTreeMap<String, String>,
    pub grant_id: String,
    pub idempotency_key: String,
    pub operations: Vec<DraftOperation>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct AmendmentReceipt {
    pub schema_version: u32,
    pub status: String,
    pub parent_revision_id: String,
    pub draft_revision_id: String,
    pub root_revision_id: String,
    pub parent_hashes: BTreeMap<String, String>,
    pub output_hashes: BTreeMap<String, String>,
    pub basis: DraftBasis,
    pub settling_stage_execution_id: String,
    pub settling_agent_execution_id: String,
    pub grant_id: String,
    pub idempotency_key: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecordChecks {
    pub basis: DraftBasis,
    pub current_stage_execution_id: String,
    pub current_agent_execution_id: String,
    pub draft_revision_id: String,
    pub checks: Value,
}

#[derive(thiserror::Error, Debug)]
pub enum DraftError {
    #[error("proposal draft repair budget exhausted or changed")]
    Budget,
    #[error("proposal draft grant is invalid or already consumed")]
    Grant,
}
fn digest<T: Serialize>(value: &T) -> Result<String> {
    Ok(sha256_hex(&serde_json::to_vec(value)?))
}
fn validate_basis(basis: &DraftBasis) -> Result<()> {
    if basis.task_name != "refine_proposal"
        || basis.review_pass_id.trim().is_empty()
        || basis.input_generation < 0
        || basis
            .input_hashes
            .values()
            .any(|h| h.len() != 64 || !h.bytes().all(|c| c.is_ascii_hexdigit()))
    {
        return Err(OutputError::InvalidRequest.into());
    }
    Ok(())
}
async fn source_task(
    conn: &mut PgConnection,
    basis: &DraftBasis,
) -> Result<submissions::TaskPayload> {
    validate_basis(basis)?;
    let payload:String=sqlx::query_scalar(
        "SELECT o.task_payload_json FROM workflow_output_submissions d
         JOIN workflow_output_submission_origins o ON o.run_id=d.run_id AND o.agent_execution_id=d.agent_execution_id
             AND o.stage_execution_id=d.stage_execution_id
         JOIN agent_executions a ON a.id=d.agent_execution_id AND a.stage_execution_id=d.stage_execution_id
         JOIN stage_executions s ON s.id=d.stage_execution_id AND s.run_id=d.run_id
         JOIN artifact_source_generation_claims c ON c.run_id=d.run_id AND c.agent_execution_id=a.id
             AND c.stage_execution_id=s.id AND c.source_work_item_id=o.source_work_item_id
             AND c.owner_kind='stage_execution' AND c.owner_id=s.id
         WHERE d.run_id=$1 AND d.stage_execution_id=$2 AND d.agent_execution_id=$3
             AND d.task_name=$4 AND d.expected_generation=$5 LIMIT 1")
        .bind(basis.run_id.to_string()).bind(&basis.source_stage_execution_id).bind(&basis.source_agent_execution_id)
        .bind(&basis.task_name).bind(basis.input_generation).fetch_optional(&mut *conn).await?.ok_or(OutputError::Scope)?;
    let task: submissions::TaskPayload =
        match submissions::projected_task(conn, basis.run_id, &basis.source_agent_execution_id)
            .await?
        {
            Some(verified) => serde_json::from_value(verified).map_err(|_| OutputError::Scope)?,
            None => serde_json::from_str(&payload).map_err(|_| OutputError::Scope)?,
        };
    if task.task_name != basis.task_name {
        return Err(OutputError::Scope.into());
    }
    Ok(task)
}
async fn input_versions(
    conn: &mut PgConnection,
    basis: &DraftBasis,
    task: &submissions::TaskPayload,
) -> Result<BTreeMap<String, i64>> {
    let mut hashes = BTreeMap::new();
    let mut versions = BTreeMap::new();
    let mut backlog_found = false;
    for name in &task.task_inputs {
        if let Some(input) =
            read_at_metadata_conn(conn, basis.run_id, name, basis.input_generation).await?
        {
            backlog_found |= name == "score_lift_backlog";
            hashes.insert(name.clone(), input.sha256);
            versions.insert(name.clone(), input.generation);
        } else {
            versions.insert(name.clone(), 0);
        }
    }
    if !backlog_found || hashes != basis.input_hashes {
        return Err(OutputError::GenerationConflict.into());
    }
    Ok(versions)
}
async fn verify_review_pass(pool: &PgPool, basis: &DraftBasis) -> Result<()> {
    let input = read_at(
        pool,
        basis.run_id,
        "score_lift_backlog",
        basis.input_generation,
    )
    .await?
    .ok_or(OutputError::Scope)?;
    let backlog: Value = serde_json::from_str(&input.content).map_err(|_| OutputError::Scope)?;
    if backlog.get("review_pass_id").and_then(Value::as_str) != Some(basis.review_pass_id.as_str())
        || basis.input_hashes.get("score_lift_backlog") != Some(&input.sha256)
    {
        return Err(OutputError::Scope.into());
    }
    Ok(())
}
async fn lineage(
    conn: &mut PgConnection,
    basis: &DraftBasis,
    stage: &str,
    agent: &str,
) -> Result<()> {
    let valid:bool=sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM agent_executions old JOIN stage_executions src ON src.id=old.stage_execution_id
           JOIN stage_executions cur ON cur.id=$1 AND cur.run_id=src.run_id AND cur.stage_id=src.stage_id AND cur.iteration=src.iteration
           JOIN agent_executions a ON a.id=$2 AND a.stage_execution_id=cur.id AND a.agent_id=old.agent_id
           WHERE old.id=$3 AND src.id=$4 AND src.run_id=$5)")
        .bind(stage).bind(agent).bind(&basis.source_agent_execution_id).bind(&basis.source_stage_execution_id).bind(basis.run_id.to_string())
        .fetch_one(&mut *conn).await?;
    if !valid {
        return Err(OutputError::Scope.into());
    }
    Ok(())
}
async fn verify_current(
    conn: &mut PgConnection,
    basis: &DraftBasis,
    stage: &str,
    agent: &str,
    output_hashes: &BTreeMap<String, String>,
) -> Result<BTreeMap<String, i64>> {
    lineage(conn, basis, stage, agent).await?;
    successors::verify_successor(conn, basis, stage, agent).await?;
    let req = CommitOutputs {
        run_id: basis.run_id,
        stage_execution_id: stage,
        agent_execution_id: Some(agent),
        expected_generation: basis.input_generation,
        idempotency_key: "",
        inputs: &[],
        // check_base only uses destination keys.
        outputs: output_hashes,
    };
    let task = submissions::active_task(conn, &req).await?;
    if task.task_name != basis.task_name {
        return Err(OutputError::Scope.into());
    }
    let mut allowed: std::collections::BTreeSet<&str> =
        task.task_outputs.iter().map(String::as_str).collect();
    for d in &task.declared_outputs {
        if let Some(c) = &d.companion_output_name {
            allowed.insert(c);
        }
    }
    if output_hashes
        .keys()
        .any(|name| !allowed.contains(name.as_str()))
    {
        return Err(OutputError::Undeclared.into());
    }
    let read_set = task.task_inputs.iter().map(String::as_str).collect();
    check_base(conn, &req, &read_set).await?;
    let versions = input_versions(conn, basis, &task).await?;
    if let Some(root) = root_id(conn, basis).await? {
        let saved:String=sqlx::query_scalar("SELECT input_versions_json FROM workflow_proposal_draft_revisions WHERE run_id=$1 AND draft_revision_id=$2")
            .bind(basis.run_id.to_string()).bind(root).fetch_one(&mut *conn).await?;
        let saved: BTreeMap<String, i64> = serde_json::from_str(&saved)?;
        if saved != versions {
            return Err(OutputError::GenerationConflict.into());
        }
    }
    Ok(versions)
}
async fn root_id(conn: &mut PgConnection, basis: &DraftBasis) -> Result<Option<String>> {
    let row:Option<(String,String)>=sqlx::query_as("SELECT draft_revision_id,basis_hash FROM workflow_proposal_draft_revisions WHERE run_id=$1 AND source_agent_execution_id=$2 AND parent_revision_id IS NULL")
        .bind(basis.run_id.to_string()).bind(&basis.source_agent_execution_id).fetch_optional(conn).await?;
    match row {
        Some((id, hash)) => {
            if hash != digest(basis)? {
                return Err(OutputError::GenerationConflict.into());
            }
            Ok(Some(id))
        }
        None => Ok(None),
    }
}
#[derive(PartialEq, Eq)]
struct RevisionMetadata {
    draft_revision_id: String,
    parent_revision_id: Option<String>,
    root_revision_id: String,
    basis: DraftBasis,
    input_versions: BTreeMap<String, i64>,
    output_hashes: BTreeMap<String, String>,
    settling_stage_execution_id: String,
    settling_agent_execution_id: String,
}

impl RevisionMetadata {
    fn with_outputs(self, outputs: BTreeMap<String, String>) -> DraftRevision {
        DraftRevision {
            draft_revision_id: self.draft_revision_id,
            parent_revision_id: self.parent_revision_id,
            root_revision_id: self.root_revision_id,
            basis: self.basis,
            input_versions: self.input_versions,
            output_hashes: self.output_hashes,
            outputs,
            settling_stage_execution_id: self.settling_stage_execution_id,
            settling_agent_execution_id: self.settling_agent_execution_id,
        }
    }
}

async fn revision_metadata(
    conn: &mut PgConnection,
    run_id: RunId,
    id: &str,
) -> Result<Option<RevisionMetadata>> {
    let row = sqlx::query(
        "SELECT * FROM workflow_proposal_draft_revisions WHERE run_id=$1 AND draft_revision_id=$2",
    )
    .bind(run_id.to_string())
    .bind(id)
    .fetch_optional(&mut *conn)
    .await?;
    let Some(row) = row else { return Ok(None) };
    Ok(Some(RevisionMetadata {
        draft_revision_id: id.to_owned(),
        parent_revision_id: row.try_get("parent_revision_id")?,
        root_revision_id: row.try_get("root_revision_id")?,
        basis: serde_json::from_str(row.try_get("basis_json")?)?,
        input_versions: serde_json::from_str(row.try_get("input_versions_json")?)?,
        output_hashes: serde_json::from_str(row.try_get("output_hashes_json")?)?,
        settling_stage_execution_id: row.try_get("settling_stage_execution_id")?,
        settling_agent_execution_id: row.try_get("settling_agent_execution_id")?,
    }))
}
async fn load_outputs(
    conn: &mut PgConnection,
    hashes: &BTreeMap<String, String>,
) -> Result<BTreeMap<String, String>> {
    let mut values = BTreeMap::new();
    for (name, hash) in hashes {
        values.insert(name.clone(), objects::content(conn, hash).await?);
    }
    Ok(values)
}

async fn source_metadata(
    conn: &mut PgConnection,
    basis: &DraftBasis,
) -> Result<(BTreeMap<String, i64>, BTreeMap<String, String>)> {
    let task = source_task(conn, basis).await?;
    let input_versions = input_versions(conn, basis, &task).await?;
    let hashes: String = sqlx::query_scalar(
        "SELECT output_hashes_json FROM workflow_output_submissions
         WHERE run_id=$1 AND stage_execution_id=$2 AND agent_execution_id=$3",
    )
    .bind(basis.run_id.to_string())
    .bind(&basis.source_stage_execution_id)
    .bind(&basis.source_agent_execution_id)
    .fetch_one(conn)
    .await?;
    Ok((input_versions, serde_json::from_str(&hashes)?))
}
async fn insert_revision(conn: &mut PgConnection, revision: &DraftRevision) -> Result<()> {
    sqlx::query("INSERT INTO workflow_proposal_draft_revisions(draft_revision_id,run_id,root_revision_id,parent_revision_id,source_agent_execution_id,basis_hash,basis_json,input_versions_json,output_hashes_json,settling_stage_execution_id,settling_agent_execution_id,created_at) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12)")
        .bind(&revision.draft_revision_id).bind(revision.basis.run_id.to_string()).bind(&revision.root_revision_id).bind(&revision.parent_revision_id).bind(&revision.basis.source_agent_execution_id)
        .bind(digest(&revision.basis)?).bind(serde_json::to_string(&revision.basis)?).bind(serde_json::to_string(&revision.input_versions)?).bind(serde_json::to_string(&revision.output_hashes)?)
        .bind(&revision.settling_stage_execution_id).bind(&revision.settling_agent_execution_id).bind(Utc::now().to_rfc3339()).execute(conn).await?;
    Ok(())
}
/// Import one immutable source submission, including incomplete/schema-invalid
/// content. Source bytes were already made durable by P117 submission.
pub async fn import_submission(pool: &PgPool, basis: &DraftBasis) -> Result<DraftRevision> {
    import(pool, basis, None).await
}

/// Import on a P114 run with the overall limit from its frozen execution binding.
pub async fn import_submission_with_budget(
    pool: &PgPool,
    basis: &DraftBasis,
    frozen_overall_limit: u32,
) -> Result<DraftRevision> {
    if frozen_overall_limit == 0 {
        return Err(OutputError::InvalidRequest.into());
    }
    import(pool, basis, Some(i64::from(frozen_overall_limit))).await
}

async fn import(
    pool: &PgPool,
    basis: &DraftBasis,
    limit: Option<i64>,
) -> Result<DraftRevision> {
    let owner = crate::session_store::get(pool);
    if owner.is_some() {
        crate::session_store::authority::native::visible(pool).await?;
    }
    let mut conn = pool.acquire().await?;
    let snapshot = source_metadata(&mut conn, basis).await?;
    let outputs = if let Some(owner) = owner {
        // A P114 revision has its own lifecycle. Materialize its pinned root
        // only at explicit revision import, after resolving the exact producer.
        drop(conn);
        let source = submissions::read_submission(
            pool, basis.run_id, &basis.source_stage_execution_id,
            &basis.source_agent_execution_id
        ).await?.ok_or(OutputError::NotFound)?;
        if source.outputs.len() != snapshot.1.len() || !source.outputs.iter().all(|(name, body)|
            snapshot.1.get(name) == Some(&sha256_hex(body.as_bytes()))) {
            return Err(OutputError::Corrupt.into());
        }
        let external = source.outputs.keys().filter(|name|
            crate::review_storage::is_review_output(name)).cloned().collect();
        objects::Objects::new_external(owner.object_root.clone(), &source.outputs, external)?
            .make_durable().await?;
        source.outputs
    } else {
        let outputs = load_outputs(&mut conn, &snapshot.1).await?;
        drop(conn);
        outputs
    };
    verify_review_pass(pool, basis).await?;
    let op = class_a_operation(
        "workflow_outputs.draft_import",
        WriteLane::OperatorCommand,
        &basis.source_agent_execution_id,
    );
    let mut tx =
        begin_registered_immediate_transaction(pool, op, "workflow_outputs.draft_import").await?;
    let (input_versions, hashes) = source_metadata(&mut tx, basis).await?;
    if snapshot != (input_versions.clone(), hashes.clone()) {
        return Err(OutputError::GenerationConflict.into());
    }
    if let Some(id) = root_id(&mut tx, basis).await? {
        let root = revision_metadata(&mut tx, basis.run_id, &id)
            .await?
            .ok_or(OutputError::NotFound)?;
        if root.input_versions != input_versions || root.output_hashes != hashes {
            return Err(OutputError::GenerationConflict.into());
        }
        if let Some(limit) = limit {
            let changed = sqlx::query(
                "UPDATE workflow_proposal_draft_heads SET budget_limit=COALESCE(budget_limit,$1)
                 WHERE root_revision_id=$2 AND (budget_limit IS NULL OR budget_limit=$1)",
            )
            .bind(limit)
            .bind(&id)
            .execute(&mut **tx)
            .await?
            .rows_affected();
            if changed != 1 {
                return Err(DraftError::Budget.into());
            }
        }
        tx.commit().await?;
        return Ok(root.with_outputs(outputs));
    }
    let id = uuid::Uuid::new_v4().to_string();
    let root = DraftRevision {
        draft_revision_id: id.clone(),
        parent_revision_id: None,
        root_revision_id: id.clone(),
        basis: basis.clone(),
        input_versions,
        output_hashes: hashes,
        outputs,
        settling_stage_execution_id: basis.source_stage_execution_id.clone(),
        settling_agent_execution_id: basis.source_agent_execution_id.clone(),
    };
    insert_revision(&mut tx, &root).await?;
    sqlx::query("INSERT INTO workflow_proposal_draft_heads(root_revision_id,run_id,tip_revision_id,budget_limit) VALUES ($1,$2,$3,$4)")
        .bind(&id).bind(basis.run_id.to_string()).bind(&id).bind(limit).execute(&mut **tx).await?;
    tx.commit().await?;
    Ok(root)
}
/// Private history read for the engine or a boundary-authorized operator.
/// Agent-facing callers must use selected_revision for active-claim validation.
pub async fn read_revision(
    pool: &PgPool,
    run_id: RunId,
    revision_id: &str,
) -> Result<Option<DraftRevision>> {
    let mut conn = pool.acquire().await?;
    let Some(metadata) = revision_metadata(&mut conn, run_id, revision_id).await? else {
        return Ok(None);
    };
    let values = load_outputs(&mut conn, &metadata.output_hashes).await?;
    Ok(Some(metadata.with_outputs(values)))
}

/// The exact source execution and entire pinned input manifest must match.
/// This deliberately does not choose a draft merely by stage or agent name.
pub async fn selected_revision(
    pool: &PgPool,
    basis: &DraftBasis,
    current_stage: &str,
    current_agent: &str,
) -> Result<Option<DraftRevision>> {
    let mut tx = pool.begin().await?;
    validate_basis(basis)?;
    verify_current(
        &mut tx,
        basis,
        current_stage,
        current_agent,
        &BTreeMap::new(),
    )
    .await?;
    let Some(root) = root_id(&mut tx, basis).await? else {
        return Ok(None);
    };
    let id:String=sqlx::query_scalar("SELECT tip_revision_id FROM workflow_proposal_draft_heads WHERE run_id=$1 AND root_revision_id=$2").bind(basis.run_id.to_string()).bind(root).fetch_one(&mut *tx).await?;
    let revision = parent_tip(&mut tx, basis, &id).await?;
    verify_current(
        &mut tx,
        basis,
        current_stage,
        current_agent,
        &revision.output_hashes,
    )
    .await?;
    tx.commit().await?;
    let mut conn = pool.acquire().await?;
    let outputs = load_outputs(&mut conn, &revision.output_hashes).await?;
    drop(conn);
    let mut tx = pool.begin().await?;
    let current = parent_tip(&mut tx, basis, &id).await?;
    if current != revision {
        return Err(OutputError::GenerationConflict.into());
    }
    verify_current(
        &mut tx,
        basis,
        current_stage,
        current_agent,
        &revision.output_hashes,
    )
    .await?;
    tx.commit().await?;
    Ok(Some(revision.with_outputs(outputs)))
}
async fn parent_tip(
    conn: &mut PgConnection,
    basis: &DraftBasis,
    parent: &str,
) -> Result<RevisionMetadata> {
    let revision = revision_metadata(conn, basis.run_id, parent)
        .await?
        .ok_or(OutputError::NotFound)?;
    if &revision.basis != basis {
        return Err(OutputError::GenerationConflict.into());
    }
    let tip:String=sqlx::query_scalar("SELECT tip_revision_id FROM workflow_proposal_draft_heads WHERE run_id=$1 AND root_revision_id=$2").bind(basis.run_id.to_string()).bind(&revision.root_revision_id).fetch_one(&mut *conn).await?;
    if tip != parent {
        return Err(OutputError::GenerationConflict.into());
    }
    Ok(revision)
}
/// Trusted engine operation. A new durable grant charges one repair attempt
/// before model dispatch. Retrying identical issuance does not charge twice.
pub async fn issue_grant(pool: &PgPool, req: &IssueGrant) -> Result<AmendmentGrant> {
    issue(pool, req, false).await
}

/// Reuse an outstanding engine grant on delivery retries. Only a closed
/// attempt allows issuance of another grant for this exact defect and parent.
pub async fn issue_provider_grant(pool: &PgPool, req: &IssueGrant) -> Result<AmendmentGrant> {
    issue(pool, req, true).await
}

async fn issue(pool: &PgPool, req: &IssueGrant, advance: bool) -> Result<AmendmentGrant> {
    if req.defect_id.is_empty() || req.defect_id.len() > 1024 || req.max_amendments == 0 {
        return Err(OutputError::InvalidRequest.into());
    }
    let request_hash = digest(req)?;
    let mut conn = pool.acquire().await?;
    verify_current(
        &mut conn,
        &req.basis,
        &req.current_stage_execution_id,
        &req.current_agent_execution_id,
        &BTreeMap::new(),
    )
    .await?;
    if let Some(grant) = outstanding_grant(&mut conn, req, &request_hash, advance).await? {
        return Ok(grant);
    }
    let prefetched = parent_tip(&mut conn, &req.basis, &req.parent_revision_id).await?;
    let bodies = load_outputs(&mut conn, &prefetched.output_hashes).await?;
    drop(conn);
    let old_hash = super::patch::validate_grant_scope(&req.scope, &bodies, &req.output_name);
    let op = class_a_operation(
        "workflow_outputs.draft_grant",
        WriteLane::OperatorCommand,
        &req.parent_revision_id,
    );
    let mut tx =
        begin_registered_immediate_transaction(pool, op, "workflow_outputs.draft_grant").await?;
    verify_current(
        &mut tx,
        &req.basis,
        &req.current_stage_execution_id,
        &req.current_agent_execution_id,
        &BTreeMap::new(),
    )
    .await?;
    if let Some(grant) = outstanding_grant(&mut tx, req, &request_hash, advance).await? {
        tx.commit().await?;
        return Ok(grant);
    }
    let parent = parent_tip(&mut tx, &req.basis, &req.parent_revision_id).await?;
    if parent != prefetched {
        return Err(OutputError::GenerationConflict.into());
    }
    verify_current(
        &mut tx,
        &req.basis,
        &req.current_stage_execution_id,
        &req.current_agent_execution_id,
        &parent.output_hashes,
    )
    .await?;
    let grant = AmendmentGrant {
        grant_id: uuid::Uuid::new_v4().to_string(),
        request: req.clone(),
        parent_hashes: parent.output_hashes.clone(),
        markdown_old_sha256: old_hash?,
    };
    sqlx::query("INSERT INTO workflow_proposal_draft_grants(grant_id,run_id,root_revision_id,parent_revision_id,current_agent_execution_id,defect_id,output_name,request_hash,grant_json,created_at) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10)")
        .bind(&grant.grant_id).bind(req.basis.run_id.to_string()).bind(&parent.root_revision_id).bind(&req.parent_revision_id).bind(&req.current_agent_execution_id).bind(&req.defect_id).bind(&req.output_name).bind(request_hash).bind(serde_json::to_string(&grant)?).bind(Utc::now().to_rfc3339()).execute(&mut **tx).await?;
    budget::reserve_attempt(&mut tx, &parent, &grant, &req.defect_id).await?;
    tx.commit().await?;
    Ok(grant)
}

async fn outstanding_grant(
    conn: &mut PgConnection,
    req: &IssueGrant,
    request_hash: &str,
    advance: bool,
) -> Result<Option<AmendmentGrant>> {
    let row: Option<(String, String)> = sqlx::query_as(
        "SELECT g.request_hash,g.grant_json FROM workflow_proposal_draft_grants g
         LEFT JOIN workflow_proposal_draft_dispatches d ON d.grant_id=g.grant_id
         WHERE g.run_id=$1 AND g.parent_revision_id=$2 AND g.current_agent_execution_id=$3
           AND g.defect_id=$4 AND g.output_name=$5
           AND (NOT $6 OR (g.used_by_revision_id IS NULL AND d.reconciled_at IS NULL
             AND EXISTS (SELECT 1 FROM workflow_proposal_draft_attempts a
                         WHERE a.grant_id=g.grant_id AND a.outcome='reserved')))
         ORDER BY g.created_at,g.grant_id LIMIT 1",
    )
    .bind(req.basis.run_id.to_string())
    .bind(&req.parent_revision_id)
    .bind(&req.current_agent_execution_id)
    .bind(&req.defect_id)
    .bind(&req.output_name)
    .bind(advance)
    .fetch_optional(conn)
    .await?;
    match row {
        Some((hash, json)) if hash == request_hash => Ok(Some(serde_json::from_str(&json)?)),
        Some(_) => Err(OutputError::IdempotencyConflict.into()),
        None => Ok(None),
    }
}

/// Apply all operations to private bytes, then atomically compare the tip and
/// active claim, register the immutable child, consume grant, and save receipt.
pub async fn amend(pool: &PgPool, req: &AmendDraft) -> Result<AmendmentReceipt> {
    match apply_amendment(
        pool,
        req,
        &req.current_stage_execution_id,
        &req.current_agent_execution_id,
        false,
    )
    .await?
    {
        AmendmentOutcome::Applied(receipt) => Ok(receipt),
        AmendmentOutcome::Rejected(reason) => Err(reason.output_error().into()),
    }
}

enum AmendmentOutcome {
    Applied(AmendmentReceipt),
    Rejected(budget::Rejection),
}

/// Recovery keeps the original response/grant identity while the engine's
/// current claim owns validation and settlement. Never exposed at the boundary.
async fn apply_amendment(
    pool: &PgPool,
    req: &AmendDraft,
    current_stage: &str,
    current_agent: &str,
    provider_response: bool,
) -> Result<AmendmentOutcome> {
    if req.schema_version != 1 || req.idempotency_key.is_empty() || req.idempotency_key.len() > 1024
    {
        return Err(OutputError::InvalidRequest.into());
    }
    validate_basis(&req.basis)?;
    let hash = digest(req)?;
    // Optimistic preparation keeps durable object fsync outside the writer.
    let mut conn = pool.acquire().await?;
    if let Some(receipt) = replay(&mut conn, req, &hash).await? {
        return Ok(AmendmentOutcome::Applied(receipt));
    }
    if let Some(rejection) = budget::replay_rejection(&mut conn, req, &hash).await? {
        return Ok(AmendmentOutcome::Rejected(rejection));
    }
    crate::repos::review_source_access::require_source_production(&mut conn).await?;
    let parent = parent_tip(&mut conn, &req.basis, &req.parent_revision_id).await?;
    verify_current(
        &mut conn,
        &req.basis,
        current_stage,
        current_agent,
        &parent.output_hashes,
    )
    .await?;
    if parent.output_hashes != req.parent_hashes {
        return Err(OutputError::GenerationConflict.into());
    }
    let grant = load_grant(&mut conn, req).await?;
    let bodies = load_outputs(&mut conn, &parent.output_hashes).await?;
    let storage_root = objects::object_root(&mut conn).await?;
    drop(conn);
    let values = if req.operations.is_empty() || req.operations.len() > 128 {
        Err(budget::Rejection::Invalid)
    } else {
        match super::patch::apply(&bodies, &grant, &req.operations) {
            Ok(values) => Ok(values),
            Err(error) => Err(budget::Rejection::from_patch_error(error)?),
        }
    };
    let prepared = match &values {
        Ok(values) => match objects::Objects::new(storage_root, values) {
            Ok(objects) => {
                objects.make_durable().await?;
                Ok(objects)
            }
            Err(error) => Err(budget::Rejection::from_patch_error(error)?),
        },
        Err(rejection) => Err(*rejection),
    };
    let op = class_a_operation(
        "workflow_outputs.draft_amend",
        WriteLane::OperatorCommand,
        &req.idempotency_key,
    );
    let mut tx =
        begin_registered_immediate_transaction(pool, op, "workflow_outputs.draft_amend").await?;
    if let Some(receipt) = replay(&mut tx, req, &hash).await? {
        tx.commit().await?;
        return Ok(AmendmentOutcome::Applied(receipt));
    }
    if let Some(rejection) = budget::replay_rejection(&mut tx, req, &hash).await? {
        tx.commit().await?;
        return Ok(AmendmentOutcome::Rejected(rejection));
    }
    let current = parent_tip(&mut tx, &req.basis, &req.parent_revision_id).await?;
    verify_current(
        &mut tx,
        &req.basis,
        current_stage,
        current_agent,
        &current.output_hashes,
    )
    .await?;
    let current_grant = load_grant(&mut tx, req).await?;
    if current != parent || current_grant != grant {
        return Err(OutputError::GenerationConflict.into());
    }
    let attempt = budget::amendment_attempt(&mut tx, &current, &grant, provider_response).await?;
    let objects = match prepared {
        Ok(objects) => objects,
        Err(reason) => {
            budget::record_amendment_attempt(&mut tx, req, attempt, &hash, Some(reason)).await?;
            tx.commit().await?;
            return Ok(AmendmentOutcome::Rejected(reason));
        }
    };
    objects.register(&mut tx).await?;
    let id = uuid::Uuid::new_v4().to_string();
    let child = DraftRevision {
        draft_revision_id: id.clone(),
        parent_revision_id: Some(req.parent_revision_id.clone()),
        root_revision_id: parent.root_revision_id.clone(),
        basis: req.basis.clone(),
        input_versions: parent.input_versions.clone(),
        output_hashes: objects
            .hashes
            .iter()
            .map(|(k, v)| (k.to_string(), v.clone()))
            .collect(),
        // The child row references its registered immutable objects.
        outputs: BTreeMap::new(),
        settling_stage_execution_id: current_stage.to_owned(),
        settling_agent_execution_id: current_agent.to_owned(),
    };
    insert_revision(&mut tx, &child).await?;
    let changed=sqlx::query("UPDATE workflow_proposal_draft_heads SET tip_revision_id=$1 WHERE run_id=$2 AND root_revision_id=$3 AND tip_revision_id=$4").bind(&id).bind(req.basis.run_id.to_string()).bind(&parent.root_revision_id).bind(&req.parent_revision_id).execute(&mut **tx).await?.rows_affected();
    if changed != 1 {
        return Err(OutputError::GenerationConflict.into());
    }
    let used=sqlx::query("UPDATE workflow_proposal_draft_grants SET used_by_revision_id=$1 WHERE run_id=$2 AND grant_id=$3 AND used_by_revision_id IS NULL").bind(&id).bind(req.basis.run_id.to_string()).bind(&req.grant_id).execute(&mut **tx).await?.rows_affected();
    if used != 1 {
        return Err(DraftError::Grant.into());
    }
    budget::record_amendment_attempt(&mut tx, req, attempt, &hash, None).await?;
    let receipt = AmendmentReceipt {
        schema_version: 1,
        status: "staged".into(),
        parent_revision_id: req.parent_revision_id.clone(),
        draft_revision_id: id.clone(),
        root_revision_id: parent.root_revision_id,
        parent_hashes: req.parent_hashes.clone(),
        output_hashes: child.output_hashes,
        basis: req.basis.clone(),
        settling_stage_execution_id: current_stage.to_owned(),
        settling_agent_execution_id: current_agent.to_owned(),
        grant_id: req.grant_id.clone(),
        idempotency_key: req.idempotency_key.clone(),
    };
    sqlx::query("INSERT INTO workflow_proposal_draft_receipts(run_id,idempotency_key,request_hash,draft_revision_id,receipt_json,created_at) VALUES ($1,$2,$3,$4,$5,$6)")
        .bind(req.basis.run_id.to_string()).bind(&req.idempotency_key).bind(hash).bind(id).bind(serde_json::to_string(&receipt)?).bind(Utc::now().to_rfc3339()).execute(&mut **tx).await?;
    tx.commit().await?;
    Ok(AmendmentOutcome::Applied(receipt))
}
async fn replay(
    conn: &mut PgConnection,
    req: &AmendDraft,
    hash: &str,
) -> Result<Option<AmendmentReceipt>> {
    let row:Option<(String,String)>=sqlx::query_as("SELECT request_hash,receipt_json FROM workflow_proposal_draft_receipts WHERE run_id=$1 AND idempotency_key=$2").bind(req.basis.run_id.to_string()).bind(&req.idempotency_key).fetch_optional(&mut *conn).await?;
    let Some((prior, json)) = row else {
        return Ok(None);
    };
    if prior != hash {
        return Err(OutputError::IdempotencyConflict.into());
    }
    // Replay changes no state and remains available after completion/restart.
    // Boundary run access is still required; execution lineage must still match.
    lineage(
        conn,
        &req.basis,
        &req.current_stage_execution_id,
        &req.current_agent_execution_id,
    )
    .await?;
    Ok(Some(serde_json::from_str(&json)?))
}
async fn load_grant(conn: &mut PgConnection, req: &AmendDraft) -> Result<AmendmentGrant> {
    let row:Option<(String,Option<String>)>=sqlx::query_as("SELECT grant_json,used_by_revision_id FROM workflow_proposal_draft_grants WHERE run_id=$1 AND grant_id=$2").bind(req.basis.run_id.to_string()).bind(&req.grant_id).fetch_optional(conn).await?;
    let Some((json, used)) = row else {
        return Err(DraftError::Grant.into());
    };
    if used.is_some() {
        return Err(DraftError::Grant.into());
    }
    let grant: AmendmentGrant = serde_json::from_str(&json)?;
    if grant.request.basis != req.basis
        || grant.request.current_stage_execution_id != req.current_stage_execution_id
        || grant.request.current_agent_execution_id != req.current_agent_execution_id
        || grant.request.parent_revision_id != req.parent_revision_id
        || grant.parent_hashes != req.parent_hashes
    {
        return Err(DraftError::Grant.into());
    }
    Ok(grant)
}
pub async fn record_checks(pool: &PgPool, req: &RecordChecks) -> Result<()> {
    let hash = digest(&req.checks)?;
    let op = class_a_operation(
        "workflow_outputs.draft_checks",
        WriteLane::OperatorCommand,
        &req.draft_revision_id,
    );
    let mut tx =
        begin_registered_immediate_transaction(pool, op, "workflow_outputs.draft_checks").await?;
    let revision = revision_metadata(&mut tx, req.basis.run_id, &req.draft_revision_id)
        .await?
        .ok_or(OutputError::NotFound)?;
    if revision.basis != req.basis {
        return Err(OutputError::GenerationConflict.into());
    }
    verify_current(
        &mut tx,
        &req.basis,
        &req.current_stage_execution_id,
        &req.current_agent_execution_id,
        &revision.output_hashes,
    )
    .await?;
    sqlx::query("WITH proposed AS MATERIALIZED (
    SELECT ($1)::text AS draft_revision_id, ($2)::text AS run_id, ($3)::text AS settling_stage_execution_id, ($4)::text AS settling_agent_execution_id, ($5)::text AS checks_hash, ($6)::text AS checks_json, ($7)::text AS created_at
)
INSERT INTO workflow_proposal_draft_checks (draft_revision_id,run_id,settling_stage_execution_id,settling_agent_execution_id,checks_hash,checks_json,created_at)
    SELECT excluded.draft_revision_id,excluded.run_id,excluded.settling_stage_execution_id,excluded.settling_agent_execution_id,excluded.checks_hash,excluded.checks_json,excluded.created_at FROM proposed excluded
    WHERE NOT EXISTS (SELECT 1 FROM workflow_proposal_draft_checks WHERE (workflow_proposal_draft_checks.draft_revision_id=excluded.draft_revision_id AND workflow_proposal_draft_checks.settling_agent_execution_id=excluded.settling_agent_execution_id AND workflow_proposal_draft_checks.checks_hash=excluded.checks_hash))")
        .bind(&req.draft_revision_id).bind(req.basis.run_id.to_string()).bind(&req.current_stage_execution_id).bind(&req.current_agent_execution_id).bind(hash).bind(serde_json::to_string(&req.checks)?).bind(Utc::now().to_rfc3339()).execute(&mut **tx).await?;
    tx.commit().await?;
    Ok(())
}

/// Recheck the selected private tip inside the engine's existing settlement
/// transaction. This closes the validation-to-publication amendment race.
pub async fn verify_selected_revision_tx(
    conn: &mut PgConnection,
    basis: &DraftBasis,
    current_stage: &str,
    current_agent: &str,
    revision_id: &str,
) -> Result<()> {
    if !conn.is_in_transaction() {
        return Err(OutputError::Scope.into());
    }
    let revision = parent_tip(conn, basis, revision_id).await?;
    verify_current(
        conn,
        basis,
        current_stage,
        current_agent,
        &revision.output_hashes,
    )
    .await?;
    let records: Vec<String> = sqlx::query_scalar(
        "SELECT checks_json FROM workflow_proposal_draft_checks
         WHERE run_id=$1 AND draft_revision_id=$2 AND settling_stage_execution_id=$3
           AND settling_agent_execution_id=$4",
    )
    .bind(basis.run_id.to_string())
    .bind(revision_id)
    .bind(current_stage)
    .bind(current_agent)
    .fetch_all(&mut *conn)
    .await?;
    let expected = serde_json::to_value(&revision.output_hashes)?;
    let valid = records.iter().any(|json| {
        serde_json::from_str::<Value>(json).is_ok_and(|v| {
            v.get("passed").and_then(Value::as_bool) == Some(true)
                && v.get("output_hashes") == Some(&expected)
        })
    });
    if !valid {
        return Err(OutputError::GenerationConflict.into());
    }
    Ok(())
}
