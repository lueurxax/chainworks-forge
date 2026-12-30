//! Server-owned preparation and decision bindings. No caller selects a contract.
use crate::repos::{
    command_journal,
    review_source_access::{self, Recipient, SourceProvenance},
    workflow_outputs,
};
use anyhow::{ensure, Result};
use domain::{
    commands::{ApprovalResolutionDecision, ResolveApprovalCmd},
    human_presentations::{
        self as wire, HumanManifest, PinnedInput, PresentationContract, PresentationError as Error,
    },
    ids::{RunId, StageExecutionId},
    review_context::SourceReference,
};
use serde::{Deserialize, Serialize};
use sqlx::{PgConnection, PgPool, Row};

pub use super::preparation::refresh_approval;

pub const REQUIRED_INPUTS: &[&str] = wire::IMMUTABLE_REQUIRED_INPUTS;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextReadback {
    pub request_version: i64,
    pub version_id: Option<String>,
    pub bundle_sha256: Option<String>,
    pub state: String,
}

/// An undecided request is ready only while its saved inputs are still the
/// accepted ones. A native publication can replace them before the refresh.
pub async fn readback(pool: &PgPool, approval: &str) -> Result<Option<ContextReadback>> {
    let mut tx = pool.begin().await?;
    let Some(row) = sqlx::query(
        "SELECT q.run_id,q.request_version,q.active_version_id,q.state,p.bundle_sha256,p.inputs_json,
                a.decision IN ('pending','requested') AS pending
         FROM approval_presentation_requests q JOIN approvals a ON a.id=q.approval_id
         LEFT JOIN human_presentations p ON p.version_id=q.active_version_id
         WHERE q.approval_id=$1",
    )
    .bind(approval)
    .fetch_optional(&mut *tx)
    .await?
    else {
        return Ok(None);
    };
    let mut state: String = row.try_get("state")?;
    if state == "ready" && row.try_get("pending")? {
        let run: RunId = row.try_get::<String, _>("run_id")?.parse()?;
        let inputs: String = row.try_get("inputs_json")?;
        match require_current_pins_conn(&mut tx, run, &serde_json::from_str::<Vec<_>>(&inputs)?).await {
            Ok(()) => {}
            Err(error) if error.is::<Error>() => state = "preparing".into(),
            Err(error) => return Err(error),
        }
    }
    tx.commit().await?;
    Ok(Some(ContextReadback {
        request_version: row.try_get("request_version")?,
        version_id: row.try_get("active_version_id")?,
        bundle_sha256: row.try_get("bundle_sha256")?,
        state,
    }))
}

/// Compatibility routing must recover an accepted request before it chooses a
/// new pending gate.
pub async fn resolve_compat(
    pool: &PgPool,
    run: RunId,
    stage: &str,
    principal: &str,
    key: &str,
) -> Result<Option<domain::approval::Approval>> {
    let decided: Option<String> = sqlx::query_scalar(
        "SELECT a.id FROM approval_presentation_decisions d JOIN approvals a ON a.id=d.approval_id
         WHERE d.principal_id=$1 AND d.caller_request_id=$2 AND a.run_id=$3 AND a.stage_id=$4",
    )
    .bind(principal)
    .bind(key)
    .bind(run.to_string())
    .bind(stage)
    .fetch_optional(pool)
    .await?;
    if let Some(id) = decided {
        return crate::repos::approvals::find_by_id(pool, id.parse()?).await;
    }
    if let Some(row) =
        command_journal::approval_for_request(pool, principal, key, run, stage).await?
    {
        return Ok(Some(row));
    }
    // A new command for a settled immutable gate still resolves provenance.
    // Settlement checks the caller's rights before its NotActionable answer.
    let settled: Option<String> = sqlx::query_scalar(
        "SELECT a.id FROM approvals a JOIN approval_presentation_requests q ON q.approval_id=a.id
         WHERE a.run_id=$1 AND a.stage_id=$2 AND a.decision NOT IN ('pending','requested')
         ORDER BY a.requested_at DESC,a.rowid DESC LIMIT 1",
    )
    .bind(run.to_string())
    .bind(stage)
    .fetch_optional(pool)
    .await?;
    match settled {
        Some(id) => crate::repos::approvals::find_by_id(pool, id.parse()?).await,
        None => Ok(None),
    }
}

pub async fn contract(pool: &PgPool, approval: &str) -> Result<PresentationContract> {
    contract_conn(&mut *pool.acquire().await?, approval).await
}

pub async fn contract_conn(conn: &mut PgConnection, approval: &str) -> Result<PresentationContract> {
    let (stage, snapshot, strict): (String, Option<String>, bool) = sqlx::query_as(
        "SELECT a.stage_id,r.workflow_snapshot_json,
                EXISTS(SELECT 1 FROM approval_presentation_requests q WHERE q.approval_id=a.id)
         FROM approvals a JOIN runs r ON r.id=a.run_id WHERE a.id=$1",
    )
    .bind(approval)
    .fetch_optional(conn)
    .await?
    .ok_or(Error::NotFound)?;
    // A retained request owns its immutable contract, including exact replay
    // when the original frozen plan can no longer be loaded.
    if strict {
        return Ok(PresentationContract::ImmutableV1);
    }
    Ok(wire::contract_from_snapshot(snapshot.as_deref(), &stage)?)
}

/// How one decision command is settled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResolutionRoute {
    Immutable,
    /// `key_used` means this caller already spent the request key on an
    /// immutable decision.
    Legacy { key_used: bool },
}

/// A missing approval stays with the legacy settlement, which reports it.
pub async fn resolution_route(
    pool: &PgPool,
    approval: &str,
    principal: &str,
    key: Option<&str>,
) -> Result<ResolutionRoute> {
    let row: Option<(String, Option<String>, bool, bool)> = sqlx::query_as(
        "SELECT a.stage_id,r.workflow_snapshot_json,
                EXISTS(SELECT 1 FROM approval_presentation_requests q WHERE q.approval_id=a.id),
                EXISTS(SELECT 1 FROM approval_presentation_decisions d
                       WHERE d.principal_id=$2 AND d.caller_request_id=$3)
         FROM approvals a JOIN runs r ON r.id=a.run_id WHERE a.id=$1",
    )
    .bind(approval)
    .bind(principal)
    .bind(key)
    .fetch_optional(pool)
    .await?;
    let Some((stage, snapshot, strict, key_used)) = row else {
        return Ok(ResolutionRoute::Legacy { key_used: false });
    };
    let immutable = strict
        || wire::contract_from_snapshot(snapshot.as_deref(), &stage)?
            == PresentationContract::ImmutableV1;
    Ok(if immutable { ResolutionRoute::Immutable } else { ResolutionRoute::Legacy { key_used } })
}

/// A command that names only a stage cannot settle an immutable gate.
pub async fn stage_contract(pool: &PgPool, run: RunId, stage: &str) -> Result<PresentationContract> {
    let row: Option<(Option<String>, bool)> = sqlx::query_as(
        "SELECT r.workflow_snapshot_json,
                EXISTS(SELECT 1 FROM approval_presentation_requests q JOIN approvals a ON a.id=q.approval_id
                       WHERE q.run_id=r.id AND a.stage_id=$2)
         FROM runs r WHERE r.id=$1",
    )
    .bind(run.to_string())
    .bind(stage)
    .fetch_optional(pool)
    .await?;
    match row {
        None => Ok(PresentationContract::Legacy),
        Some((_, true)) => Ok(PresentationContract::ImmutableV1),
        Some((snapshot, false)) => Ok(wire::contract_from_snapshot(snapshot.as_deref(), stage)?),
    }
}

pub fn sources(run: RunId, pins: &[PinnedInput]) -> Vec<SourceProvenance> {
    pins.iter()
        .map(|p| SourceProvenance::WorkflowOutput {
            source: SourceReference {
                run_id: run,
                name: p.name.clone(),
                producing_generation: p.generation,
                source_sha256: p.sha256.clone(),
            },
        })
        .collect()
}

pub(super) async fn current_inputs(
    conn: &mut PgConnection,
    run: RunId,
    names: &[String],
) -> Result<Vec<PinnedInput>> {
    let frontier: i64 = sqlx::query_scalar(
        "SELECT COALESCE(MAX(generation),0) FROM workflow_output_generations WHERE run_id=$1",
    )
    .bind(run.to_string())
    .fetch_one(&mut *conn)
    .await?;
    let mut pins = Vec::new();
    for name in names {
        let value = workflow_outputs::read_at_metadata_conn(conn, run, name, frontier)
            .await?
            .ok_or(Error::Preparing)?;
        let completed: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM stage_executions WHERE id=$1 AND run_id=$2 AND status='completed')",
        )
        .bind(&value.stage_execution_id)
        .bind(run.to_string())
        .fetch_one(&mut *conn)
        .await?;
        ensure!(completed, Error::Preparing);
        pins.push(PinnedInput {
            name: name.clone(),
            generation: value.generation,
            sha256: value.sha256,
            source_stage_execution_id: value.stage_execution_id,
            iteration: value.iteration,
        });
    }
    // Revision writers consume their previous proposal, review and backlog.
    // Those historical edges remain valid ancestry. Evidence shown for the
    // approval must cover the displayed proposal, and the decomposition must
    // use the current review.
    let proposal = pins
        .iter()
        .find(|p| p.name == "proposal_current")
        .ok_or(Error::Preparing)?;
    for pin in &pins {
        if matches!(
            pin.name.as_str(),
            "proposal_review_summary" | "proposal_decomposition_plan" | "score_lift_backlog"
        ) {
            ensure!(pin.generation >= proposal.generation, Error::Preparing);
        }
        let dependencies: Vec<(String, Option<i64>, Option<String>)> = sqlx::query_as(
            "SELECT name,source_generation,source_sha256 FROM workflow_output_input_provenance
             WHERE run_id=$1 AND generation=$2 AND kind='workflow_output'",
        )
        .bind(run.to_string())
        .bind(pin.generation)
        .fetch_all(&mut *conn)
        .await?;
        for (name, generation, hash) in dependencies {
            let current_basis = pin.name != "proposal_current"
                && (name == "proposal_current"
                    || (pin.name == "proposal_decomposition_plan"
                        && name == "proposal_review_summary"));
            if let Some(other) = pins.iter().find(|p| p.name == name).filter(|_| current_basis) {
                ensure!(
                    generation == Some(other.generation)
                        && hash.as_deref() == Some(other.sha256.as_str()),
                    Error::Preparing
                );
            }
        }
    }
    Ok(pins)
}

/// A freeze or dispatch barrier checks the complete accepted basis under its
/// writer. A failed read stays an error and is never reported as a conflict.
pub async fn require_current_pins_conn(
    conn: &mut PgConnection,
    run: RunId,
    pins: &[PinnedInput],
) -> Result<()> {
    let names = pins.iter().map(|p| p.name.clone()).collect::<Vec<_>>();
    match current_inputs(conn, run, &names).await {
        Ok(current) if current == pins => Ok(()),
        Ok(_) => Err(Error::VersionConflict.into()),
        Err(error) if error.is::<Error>() => Err(Error::VersionConflict.into()),
        Err(error) => Err(error),
    }
}

fn reader(run: RunId, principal: &str) -> Recipient {
    Recipient::Principal { run_id: run, principal_id: principal.into() }
}

async fn publication_sources(
    conn: &mut PgConnection,
    run: RunId,
    version: &str,
) -> Result<Vec<SourceProvenance>> {
    let json: String = sqlx::query_scalar(
        "SELECT inputs_json FROM human_presentations WHERE run_id=$1 AND version_id=$2",
    )
    .bind(run.to_string())
    .bind(version)
    .fetch_optional(conn)
    .await?
    .ok_or(Error::NotFound)?;
    Ok(sources(run, &serde_json::from_str::<Vec<_>>(&json)?))
}

pub async fn authorize(pool: &PgPool, run: RunId, version: &str, principal: &str) -> Result<()> {
    authorize_conn(&mut *pool.acquire().await?, run, version, principal).await
}

pub async fn authorize_conn(
    conn: &mut PgConnection,
    run: RunId,
    version: &str,
    principal: &str,
) -> Result<()> {
    let sources = publication_sources(conn, run, version).await?;
    review_source_access::authorize_sources_conn(conn, &reader(run, principal), &sources)
        .await
        .map_err(hide)?;
    Ok(())
}

/// A denied source and a missing version look the same to the reader.
fn hide(error: anyhow::Error) -> anyhow::Error {
    if error.is::<review_source_access::AccessError>() { Error::NotFound.into() } else { error }
}

/// Final source admission for one saved version. Saved rows cannot change, so
/// the inputs read from the manifest stay the inputs of that version.
pub struct PresentationRelease {
    recipient: Recipient,
    sources: Vec<SourceProvenance>,
}

impl PresentationRelease {
    pub fn from_manifest(run: RunId, principal: &str, manifest: &HumanManifest) -> Self {
        Self { recipient: reader(run, principal), sources: sources(run, &manifest.inputs) }
    }

    pub async fn admit(&self, pool: &PgPool) -> Result<()> {
        review_source_access::admit_source_release(pool, &self.recipient, &self.sources, None)
            .await
            .map_err(hide)?;
        Ok(())
    }
}

/// Admit the metadata that names a saved version, never its body.
pub async fn admit_metadata_release(
    pool: &PgPool,
    run: RunId,
    version: &str,
    principal: &str,
) -> Result<()> {
    let sources = publication_sources(&mut *pool.acquire().await?, run, version).await?;
    PresentationRelease { recipient: reader(run, principal), sources }.admit(pool).await
}

/// Metadata only. Callers verify the material itself before they use it.
pub async fn approved_proposal_binding(
    pool: &PgPool,
    run: RunId,
) -> Result<Option<(String, String)>> {
    approved_proposal_binding_conn(&mut *pool.acquire().await?, run).await
}

pub async fn approved_proposal_binding_conn(
    conn: &mut PgConnection,
    run: RunId,
) -> Result<Option<(String, String)>> {
    Ok(sqlx::query_as(
        "SELECT p.proposal_sha256,p.version_id FROM approval_presentation_decisions d
         JOIN human_presentations p ON p.version_id=d.version_id
         WHERE p.run_id=$1 AND d.decision='approve'
         ORDER BY d.decided_at DESC,d.approval_id DESC LIMIT 1",
    )
    .bind(run.to_string())
    .fetch_optional(conn)
    .await?)
}

pub fn intent(c: &ResolveApprovalCmd, principal: &str) -> Result<String> {
    Ok(wire::sha256(&serde_json::to_vec(&(principal, serde_json::to_value(c)?))?))
}

pub enum ResolutionBasis {
    Replay(String),
    Pending(PendingResolution),
}

pub struct PendingResolution {
    version: String,
    stage_execution: String,
    pins: Vec<PinnedInput>,
}

impl PendingResolution {
    pub async fn verify(&self, pool: &PgPool, run: RunId) -> Result<super::VerifiedMaterial> {
        super::verify_material(pool, run, &self.version).await
    }

    /// Bind the bytes verified outside the writer to the command it settles.
    pub fn admit(
        &self,
        c: &ResolveApprovalCmd,
        verified: &super::VerifiedMaterial,
    ) -> Result<StageExecutionId> {
        let (file, manifest) = (&verified.file, &verified.file.manifest);
        ensure!(
            manifest.version_id == self.version
                && manifest.run_id == c.run_id.to_string()
                && manifest.approval_id.as_deref() == Some(c.approval_id.to_string().as_str())
                && manifest.request_version == c.request_version
                && manifest.stage_id == c.stage_id
                && manifest.stage_execution_id == self.stage_execution
                && manifest.inputs == self.pins
                && Some(file.summary.bundle_sha256.as_str()) == c.bundle_sha256.as_deref(),
            Error::VersionConflict
        );
        Ok(self.stage_execution.parse()?)
    }
}

/// Authorization is repeated under the settlement writer before any replay. A
/// replay deliberately precedes the pending and current-version checks.
pub async fn resolution_basis_conn(
    conn: &mut PgConnection,
    c: &ResolveApprovalCmd,
    principal: &str,
    permits_replay_run: impl FnOnce(RunId) -> bool,
) -> Result<ResolutionBasis> {
    let revision = c.request_version.ok_or(Error::ContextRequired)?;
    let hash = c
        .bundle_sha256
        .as_deref()
        .filter(|h| wire::is_sha256(h))
        .ok_or(Error::ContextRequired)?;
    let key = c.request_id.as_deref().ok_or(Error::ContextRequired)?;
    if let Some((stored, journal, version, run)) =
        sqlx::query_as::<_, (String, String, String, String)>(
            "SELECT d.intent_sha256,d.journal_id,d.version_id,p.run_id
             FROM approval_presentation_decisions d JOIN human_presentations p ON p.version_id=d.version_id
             WHERE d.principal_id=$1 AND d.caller_request_id=$2",
        )
        .bind(principal)
        .bind(key)
        .fetch_optional(&mut *conn)
        .await?
    {
        let original = run.parse()?;
        ensure!(permits_replay_run(original), Error::NotFound);
        authorize_conn(conn, original, &version, principal).await?;
        ensure!(stored == intent(c, principal)?, Error::IdempotencyConflict);
        return Ok(ResolutionBasis::Replay(journal));
    }
    let (version, stage_execution, inputs): (String, String, String) = sqlx::query_as(
        "SELECT version_id,stage_execution_id,inputs_json FROM human_presentations
         WHERE approval_id=$1 AND run_id=$2 AND request_version=$3 AND bundle_sha256=$4",
    )
    .bind(c.approval_id.to_string())
    .bind(c.run_id.to_string())
    .bind(revision)
    .bind(hash)
    .fetch_optional(&mut *conn)
    .await?
    .ok_or(Error::VersionConflict)?;
    authorize_conn(conn, c.run_id, &version, principal).await?;
    let used: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM command_idempotency WHERE principal_id=$1 AND request_id=$2)",
    )
    .bind(principal)
    .bind(key)
    .fetch_one(&mut *conn)
    .await?;
    ensure!(!used, Error::IdempotencyConflict);
    let row = sqlx::query(
        "SELECT a.decision,a.stage_id,q.request_version,q.active_version_id,q.state,q.stage_execution_id,
                s.status AS stage_status,run.current_state,run.status AS run_status,
                (SELECT latest.id FROM stage_executions latest
                  WHERE latest.run_id=a.run_id AND latest.stage_id=a.stage_id
                  ORDER BY latest.started_at DESC,latest.rowid DESC LIMIT 1) AS active_stage
         FROM approvals a JOIN approval_presentation_requests q ON q.approval_id=a.id
         JOIN stage_executions s ON s.id=q.stage_execution_id JOIN runs run ON run.id=a.run_id
         WHERE a.id=$1 AND a.run_id=$2",
    )
    .bind(c.approval_id.to_string())
    .bind(c.run_id.to_string())
    .fetch_optional(&mut *conn)
    .await?
    .ok_or(Error::VersionConflict)?;
    let text = |name: &str| row.try_get::<String, _>(name);
    ensure!(text("stage_id")? == c.stage_id, Error::NotFound);
    ensure!(
        matches!(text("decision")?.as_str(), "requested" | "pending"),
        Error::NotActionable
    );
    ensure!(
        text("state")? == "ready"
            && row.try_get::<i64, _>("request_version")? == revision
            && row.try_get::<Option<String>, _>("active_version_id")?.as_deref() == Some(&version)
            && text("stage_execution_id")? == stage_execution
            && row.try_get::<Option<String>, _>("active_stage")?.as_deref() == Some(&stage_execution)
            && text("stage_status")? == "waiting_approval"
            && row.try_get::<Option<String>, _>("current_state")?.as_deref() == Some(&c.stage_id)
            && matches!(text("run_status")?.as_str(), "running" | "waiting_approval"),
        Error::VersionConflict
    );
    let pins: Vec<PinnedInput> = serde_json::from_str(&inputs)?;
    require_current_pins_conn(conn, c.run_id, &pins).await?;
    Ok(ResolutionBasis::Pending(PendingResolution { version, stage_execution, pins }))
}

/// Record the decision before the approval row changes. The approval writer
/// refuses to settle an immutable gate that has no such record.
pub async fn record_resolution_tx(
    conn: &mut PgConnection,
    c: &ResolveApprovalCmd,
    principal: &str,
    journal: &str,
) -> Result<()> {
    let decision =
        if c.decision == ApprovalResolutionDecision::Approved { "approve" } else { "reject" };
    let saved = sqlx::query(
        "INSERT INTO approval_presentation_decisions(approval_id,version_id,request_version,bundle_sha256,
            principal_id,caller_request_id,intent_sha256,decision,payload_json,journal_id,decided_at)
         SELECT p.approval_id,p.version_id,p.request_version,p.bundle_sha256,$4,$5,$6,$7,$8,$9,$10
         FROM human_presentations p
         WHERE p.approval_id=$1 AND p.request_version=$2 AND p.bundle_sha256=$3",
    )
    .bind(c.approval_id.to_string())
    .bind(c.request_version)
    .bind(&c.bundle_sha256)
    .bind(principal)
    .bind(&c.request_id)
    .bind(intent(c, principal)?)
    .bind(decision)
    .bind(serde_json::to_string(c)?)
    .bind(journal)
    .bind(chrono::Utc::now().to_rfc3339())
    .execute(conn)
    .await?;
    ensure!(saved.rows_affected() == 1, Error::VersionConflict);
    Ok(())
}

/// A changed input takes its waiting request out of the ready state in the
/// transaction that accepts it. The coordinator then prepares a new version.
pub async fn schedule_refresh_tx<'a>(
    conn: &mut PgConnection,
    run: RunId,
    names: impl Iterator<Item = &'a str>,
) -> Result<()> {
    let names = names.map(str::to_owned).collect::<Vec<_>>();
    let affected: Vec<String> = sqlx::query_scalar(
        "SELECT q.approval_id FROM approval_presentation_requests q JOIN approvals a ON a.id=q.approval_id
         WHERE q.run_id=$1 AND a.decision IN ('pending','requested')
           AND (q.active_version_id IS NULL OR EXISTS(
                SELECT 1 FROM human_presentations p, json_array_elements(p.inputs_json::json) i
                 WHERE p.version_id=q.active_version_id AND i.value->>'name'=ANY($2)))",
    )
    .bind(run.to_string())
    .bind(&names)
    .fetch_all(&mut *conn)
    .await?;
    if affected.is_empty() {
        return Ok(());
    }
    sqlx::query(
        "UPDATE approval_presentation_requests SET state='preparing'
         WHERE approval_id=ANY($1) AND state<>'preparing'",
    )
    .bind(&affected)
    .execute(&mut *conn)
    .await?;
    use crate::session_store::authority::{advance, queue};
    use crate::work_item::{WorkItem, WorkItemKind, WorkItemStatus};
    let now = chrono::Utc::now();
    let owner = queue::dispatch(conn).await?;
    advance::insert(
        conn,
        &owner,
        &WorkItem {
            id: uuid::Uuid::new_v4().to_string(),
            kind: WorkItemKind::AdvanceRun,
            payload_json: serde_json::json!({"run_id": run.to_string()}).to_string(),
            status: WorkItemStatus::Pending,
            run_id: Some(run),
            stage_id: None,
            created_at: now,
            scheduled_at: now,
            attempt_count: 0,
            last_error: None,
        },
    )
    .await
}
