//! Live frozen transport and accepted-version metadata. Proof is never inferred
//! from a valid declaration or a design fixture.
use anyhow::{Context, Result};
use domain::ids::RunId;
use serde_json::{json, Value};
use sqlx::PgPool;

pub(crate) async fn decorate(
    pool: &PgPool,
    run: RunId,
    lane: &str,
    p117_contract: bool,
    readback: &mut Value,
) -> Result<()> {
    let db::repos::runs::TransportSnapshot {
        workflow_snapshot_json: snapshot,
        generation: accepted,
        base_generation: base,
    } = db::repos::runs::transport_snapshot(pool, run).await?;
    let declaration = snapshot
        .as_deref()
        .map(serde_json::from_str::<Value>)
        .transpose()?;
    let transport = match declaration
        .as_ref()
        .and_then(|v| v.pointer("/workflow/execution"))
    {
        Some(execution) if execution["artifact_transport"] == "versioned_api" => {
            if execution["proposal_file_control"] == "atomic_v1" {
                "p114_atomic_file_control"
            } else {
                "versioned_api"
            }
        }
        _ if p117_contract => "files",
        _ => return Ok(()),
    };
    set_fields(
        readback,
        lane,
        transport,
        base.unwrap_or(0),
        accepted.unwrap_or(0),
    )
}

/// Operator-facing fields available from the frozen run before any rollout check.
pub async fn early(pool: &PgPool, run: RunId, lane: &str) -> Result<Option<Value>> {
    let mut fields = json!({});
    decorate(pool, run, lane, false, &mut fields).await?;
    Ok(fields
        .as_object()
        .is_some_and(|o| !o.is_empty())
        .then_some(fields))
}

pub(crate) fn set_fields(
    readback: &mut Value,
    lane: &str,
    transport: &str,
    base: i64,
    accepted: i64,
) -> Result<()> {
    let fields = [
        ("artifact_transport", "artifactTransport", json!(transport)),
        ("input_generation", "inputGeneration", json!(base)),
        ("accepted_generation", "acceptedGeneration", json!(accepted)),
        // Local gate reports are not authenticated runtime attestations. No
        // installed proof exists for this release, so full cutover stays held.
        (
            "p117_behavioral_gate_status",
            "p117BehavioralGateStatus",
            json!("not_run"),
        ),
        (
            "p117_full_cutover_status",
            "p117FullCutoverStatus",
            json!("hold"),
        ),
        (
            "p117_missing_proofs",
            "p117MissingProofs",
            json!([
                "runtime_gate_attestation",
                "E1",
                "E2",
                "E3",
                "E4",
                "DB1",
                "DB2",
                "DB3",
                "P115_storage_search",
                "P116_presentation",
                "supported_profile_matrix"
            ]),
        ),
    ];
    let object = readback
        .as_object_mut()
        .context("invalid rollout readback")?;
    for (snake, camel, value) in fields {
        object.insert(if lane == "graphql" { camel } else { snake }.into(), value);
    }
    Ok(())
}
