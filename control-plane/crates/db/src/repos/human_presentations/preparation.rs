//! Render and save the material for one waiting gate.
use super::{
    approvals::{self, current_inputs, ContextReadback},
    PreparedPublication,
};
use anyhow::{ensure, Context, Result};
use domain::{
    human_presentations::{
        self as wire, HumanManifest, HumanPart, PinnedInput, PresentationContract,
        PresentationError as Error,
    },
    ids::RunId,
};
use sqlx::{PgConnection, PgPool, Row};
use std::collections::BTreeMap;

const TITLE: &str = "Implementation approval";
const QUESTION: &str =
    "Approve this proposal and its reviewed implementation scope for implementation?";

#[derive(PartialEq)]
struct Gate {
    run: RunId,
    stage_id: String,
    stage_execution: String,
    iteration: i64,
    inputs: Vec<String>,
}

struct Request {
    revision: i64,
    version: Option<String>,
    pins: Option<Vec<PinnedInput>>,
}

async fn pending_gate(conn: &mut PgConnection, approval: &str) -> Result<Option<(Gate, Request)>> {
    let row = sqlx::query(
        "SELECT a.run_id,a.stage_id,a.decision,r.workflow_snapshot_json,r.current_state,
                r.status AS run_status,s.id AS stage_execution,s.iteration,s.status AS stage_status,
                q.stage_execution_id AS owner,COALESCE(q.request_version,0) AS revision,
                q.active_version_id,p.inputs_json
         FROM approvals a JOIN runs r ON r.id=a.run_id
         JOIN stage_executions s ON s.run_id=a.run_id AND s.stage_id=a.stage_id
         LEFT JOIN approval_presentation_requests q ON q.approval_id=a.id
         LEFT JOIN human_presentations p ON p.version_id=q.active_version_id
         WHERE a.id=$1 ORDER BY s.started_at DESC,s.rowid DESC LIMIT 1",
    )
    .bind(approval)
    .fetch_optional(conn)
    .await?
    .ok_or(Error::NotFound)?;
    let text = |name: &str| row.try_get::<String, _>(name);
    if !matches!(text("decision")?.as_str(), "requested" | "pending") {
        return Ok(None);
    }
    let stage_id = text("stage_id")?;
    let stage_execution = text("stage_execution")?;
    ensure!(
        row.try_get::<Option<String>, _>("owner")?.is_none_or(|owner| owner == stage_execution)
            && row.try_get::<Option<String>, _>("current_state")?.as_deref() == Some(&stage_id)
            && matches!(text("run_status")?.as_str(), "running" | "waiting_approval")
            && text("stage_status")? == "waiting_approval",
        Error::VersionConflict
    );
    let snapshot: Option<String> = row.try_get("workflow_snapshot_json")?;
    ensure!(
        wire::contract_from_snapshot(snapshot.as_deref(), &stage_id)?
            == PresentationContract::ImmutableV1,
        Error::UnsupportedContract
    );
    let snapshot: serde_json::Value =
        serde_json::from_str(snapshot.as_deref().ok_or(Error::UnsupportedContract)?)?;
    let states = snapshot.get("states").unwrap_or(&snapshot["workflow"]["states"]);
    let inputs: Vec<String> = serde_json::from_value(states[&stage_id]["inputs"].clone())
        .map_err(|_| Error::UnsupportedContract)?;
    wire::validate_immutable_inputs(&inputs)?;
    Ok(Some((
        Gate {
            run: text("run_id")?.parse()?,
            stage_id,
            stage_execution,
            iteration: row.try_get("iteration")?,
            inputs,
        },
        Request {
            revision: row.try_get("revision")?,
            version: row.try_get("active_version_id")?,
            pins: row
                .try_get::<Option<String>, _>("inputs_json")?
                .map(|json| serde_json::from_str(&json))
                .transpose()?,
        },
    )))
}

struct Rendered {
    manifest: Vec<u8>,
    bodies: BTreeMap<String, Vec<u8>>,
    key: String,
}

fn budget_add(total: u64, added: u64) -> Result<u64> {
    total
        .checked_add(added)
        .filter(|v| *v <= wire::MAX_COMPONENT_BYTES)
        .ok_or_else(|| Error::InvalidManifest.into())
}

/// Bodies are read without a transaction. The writer later requires that the
/// pinned generations and digests are still the accepted ones.
async fn render(
    pool: &PgPool,
    gate: &Gate,
    approval: &str,
    revision: i64,
    pins: &[PinnedInput],
) -> Result<Rendered> {
    let mut text = format!("{QUESTION}\n\nApproval: {approval}\nRequest version: {revision}\n\nReview the accepted proposal, review verdict and blockers, decomposition and score-lift backlog below. Approval authorizes this exact proposal and scope. Rejection returns the workflow for revision.\n");
    let mut rendered_size = text.len() as u64;
    let mut source_size = 0;
    let mut layout = Vec::with_capacity(pins.len());
    // Check the whole budget from metadata before any body is loaded.
    for pin in pins {
        let size: i64 =
            sqlx::query_scalar("SELECT size_bytes FROM workflow_output_objects WHERE sha256=$1")
                .bind(&pin.sha256)
                .fetch_optional(pool)
                .await?
                .ok_or(Error::Unavailable)?;
        let size = u64::try_from(size).map_err(|_| Error::Unavailable)?;
        let header = format!(
            "\n--- {} (accepted generation {}, SHA-256 {}) ---\n",
            pin.name, pin.generation, pin.sha256
        );
        source_size = budget_add(source_size, size)?;
        for added in [header.len() as u64, size, 1] {
            rendered_size = budget_add(rendered_size, added)?;
        }
        budget_add(source_size, rendered_size)?;
        layout.push((header, size));
    }
    text.reserve_exact(rendered_size as usize - text.len());
    let mut bodies = BTreeMap::new();
    for (pin, (header, expected_size)) in pins.iter().zip(layout) {
        let output =
            crate::repos::workflow_outputs::read_at(pool, gate.run, &pin.name, pin.generation)
                .await?
                .ok_or(Error::Preparing)?;
        ensure!(
            output.generation == pin.generation
                && output.sha256 == pin.sha256
                && output.content.len() as u64 == expected_size
                && wire::sha256(output.content.as_bytes()) == pin.sha256,
            Error::Unavailable
        );
        text.push_str(&header);
        text.push_str(&output.content);
        text.push('\n');
        bodies.insert(pin.name.clone(), output.content.into_bytes());
    }
    ensure!(text.len() as u64 == rendered_size, Error::InvalidManifest);
    bodies.insert(wire::PRESENTATION_PART_ID.into(), text.into_bytes());
    let parts = bodies
        .iter()
        .map(|(id, bytes)| HumanPart {
            id: id.clone(),
            name: if id == wire::PRESENTATION_PART_ID { TITLE.into() } else { id.clone() },
            mime_type: "text/plain;charset=utf-8".into(),
            length: bytes.len() as u64,
            sha256: wire::sha256(bytes),
            required: true,
        })
        .collect();
    let manifest = HumanManifest {
        schema_version: wire::MANIFEST_SCHEMA.into(),
        version_id: uuid::Uuid::new_v4().to_string(),
        run_id: gate.run.to_string(),
        approval_id: Some(approval.into()),
        request_version: Some(revision),
        stage_execution_id: gate.stage_execution.clone(),
        stage_id: gate.stage_id.clone(),
        iteration: gate.iteration,
        proposal_sha256: pins
            .iter()
            .find(|p| p.name == "proposal_current")
            .map(|p| p.sha256.clone()),
        question: QUESTION.into(),
        parts,
        playback_order: vec![wire::PRESENTATION_PART_ID.into()],
        dependencies: gate.inputs.clone(),
        inputs: pins.to_vec(),
        renderer_version: wire::TEXT_RENDERER.into(),
        disclosure_policy_version: wire::DISCLOSURE_POLICY.into(),
    };
    Ok(Rendered {
        manifest: serde_json::to_vec(&manifest)?,
        bodies,
        key: format!("approval:{approval}:{revision}"),
    })
}

/// Bring one waiting request up to date with the accepted inputs. Repeating it
/// is safe: unchanged inputs keep the version that is already saved.
pub async fn refresh_approval(pool: &PgPool, approval: &str) -> Result<Option<ContextReadback>> {
    if approvals::contract(pool, approval).await? == PresentationContract::Legacy {
        return Ok(None);
    }
    let mut read = pool.begin().await?;
    let Some((gate, previous)) = pending_gate(&mut read, approval).await? else {
        drop(read);
        return approvals::readback(pool, approval).await;
    };
    let pins = match current_inputs(&mut read, gate.run, &gate.inputs).await {
        Ok(pins) => Some(pins),
        Err(error) if error.downcast_ref::<Error>() == Some(&Error::Preparing) => None,
        Err(error) => return Err(error),
    };
    read.commit().await?;
    let rendered = match &pins {
        Some(pins) if previous.pins.as_ref() != Some(pins) => {
            let revision = previous
                .revision
                .checked_add(1)
                .context("approval request version overflow")?;
            Some(render(pool, &gate, approval, revision, pins).await?)
        }
        _ => None,
    };
    let prepared = rendered
        .as_ref()
        .map(|r| PreparedPublication::new(&r.manifest, &r.bodies, &r.key, TITLE))
        .transpose()?;

    let queued = std::time::Instant::now();
    let mut tx =
        crate::writer::begin_repository_transaction(pool, "human_presentations.refresh").await?;
    let acquired = std::time::Instant::now();
    let Some((current, request)) = pending_gate(&mut tx, approval).await? else {
        tx.rollback().await?;
        return approvals::readback(pool, approval).await;
    };
    ensure!(current == gate, Error::VersionConflict);
    let now = chrono::Utc::now().to_rfc3339();
    // The approval writer creates this row. A gate restored from an older
    // record can lack it, and its frozen contract still applies.
    sqlx::query(
        "INSERT INTO approval_presentation_requests(approval_id,run_id,stage_execution_id,
            presentation_contract,request_version,state,updated_at)
         SELECT $1,$2,$3,'immutable_v1',0,'preparing',$4
         WHERE NOT EXISTS(SELECT 1 FROM approval_presentation_requests WHERE approval_id=$1)",
    )
    .bind(approval)
    .bind(gate.run.to_string())
    .bind(&gate.stage_execution)
    .bind(&now)
    .execute(&mut **tx)
    .await?;
    let accepted = current_inputs(&mut tx, gate.run, &gate.inputs).await;
    let pins = match (pins, accepted) {
        (None, Err(error)) if error.downcast_ref::<Error>() == Some(&Error::Preparing) => {
            sqlx::query(
                "UPDATE approval_presentation_requests SET state='preparing',diagnostic=$2
                 WHERE approval_id=$1 AND (state<>'preparing' OR diagnostic IS DISTINCT FROM $2)",
            )
            .bind(approval)
            .bind(error.to_string())
            .execute(&mut **tx)
            .await?;
            tx.commit().await?;
            return approvals::readback(pool, approval).await;
        }
        (Some(pins), Ok(accepted)) if pins == accepted => pins,
        (_, Err(error)) if error.downcast_ref::<Error>() != Some(&Error::Preparing) => {
            return Err(error)
        }
        _ => return Err(Error::VersionConflict.into()),
    };
    if request.pins.as_ref() == Some(&pins) {
        // Another refresh saved this version, or a changed input came back.
        sqlx::query(
            "UPDATE approval_presentation_requests SET state='ready',diagnostic=NULL
             WHERE approval_id=$1 AND active_version_id=$2 AND (state<>'ready' OR diagnostic IS NOT NULL)",
        )
        .bind(approval)
        .bind(request.version.ok_or(Error::Unavailable)?)
        .execute(&mut **tx)
        .await?;
    } else {
        ensure!(request.revision == previous.revision, Error::VersionConflict);
        let saved =
            prepared.as_ref().ok_or(Error::VersionConflict)?.publish_tx(&mut tx).await?;
        sqlx::query(
            "UPDATE approval_presentation_requests SET request_version=$2,active_version_id=$3,
                state='ready',diagnostic=NULL,updated_at=$4 WHERE approval_id=$1",
        )
        .bind(approval)
        .bind(saved.request_version)
        .bind(&saved.version_id)
        .bind(&now)
        .execute(&mut **tx)
        .await?;
    }
    tx.commit().await?;
    tracing::debug!(
        wait_us = acquired.duration_since(queued).as_micros(),
        hold_us = acquired.elapsed().as_micros(),
        "approval presentation publication"
    );
    approvals::readback(pool, approval).await
}
