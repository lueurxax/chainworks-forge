//! Evidence-driven admission and canonical readback for P114.

use anyhow::{ensure, Context, Result};
use chrono::{DateTime, Duration, Utc};
use db::repos::p114_rollout::{self as store, AuthenticatedReceipts, CheckerCost};
use db::write_class::WriteLane;
use db::writer::{begin_registered_immediate_transaction, class_a_operation};
use domain::{ids::RunId, run::Run, CapabilityToolId};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use sqlx::{PgConnection, PgPool};

mod proof;
use proof::{check_pair, Scope};
pub use proof::{compiled_source_sha256, Receipt};
pub use store::Admission;

// boundary-no-op: wavead-ad1 relocate rollout contracts to control-plane/contracts/rollout
const DECLARATION: &str =
    include_str!("../../../contracts/rollout/p114-rollout-contract.json");
const MISSING_EVIDENCE: &str = "p114_behavioral_gate_or_trial_evidence_missing";

fn digest(input: &str) -> String {
    format!("{:x}", Sha256::digest(input.as_bytes()))
}

fn valid_digest(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn require_operator(principal: &auth::Principal) -> Result<()> {
    ensure!(
        principal.class == auth::PrincipalClass::Operator
            && principal.run_scope.is_none()
            && principal
                .tool_capabilities
                .contains(&CapabilityToolId::P114RolloutManage),
        "p114_global_operator_required"
    );
    Ok(())
}

pub async fn status(pool: &PgPool, principal: &auth::Principal) -> Result<Value> {
    require_operator(principal)?;
    let policy = store::policy(&mut *pool.acquire().await?).await?;
    let evaluated = evaluate(&policy, Utc::now());
    Ok(json!({
        "revision": policy.revision,
        "enrollment_enabled": policy.enabled && evaluated.is_ok(),
        "decision_reason": evaluated.err().map(|(_, reason)| reason),
        "compiled_source_sha256": compiled_source_sha256(),
        "gate_receipt_sha256": policy.gate_sha256,
        "trial_receipt_sha256": policy.trial_sha256,
        "metrics": store::metrics(pool, None).await?,
    }))
}

/// Install the immutable bytes and their independently supplied hashes under
/// global operator authority. New-run evaluation rechecks the saved pair.
pub async fn install(
    pool: &PgPool,
    principal: &auth::Principal,
    expected: i64,
    gate: &Receipt,
    trial: &Receipt,
    now: DateTime<Utc>,
) -> Result<i64> {
    require_operator(principal)?;
    check_pair(&gate.body, &gate.sha256, &trial.body, &trial.sha256, now)?;
    let mut tx = begin_registered_immediate_transaction(
        pool,
        class_a_operation(
            "p114.rollout_install",
            WriteLane::OperatorCommand,
            expected.to_string(),
        ),
        "p114.rollout_install",
    )
    .await?;
    let revision = store::append_policy_tx(
        &mut tx,
        expected,
        &principal.id,
        now,
        Some(AuthenticatedReceipts {
            gate: (&gate.body, &gate.sha256),
            trial: (&trial.body, &trial.sha256),
        }),
    )
    .await?;
    tx.commit().await?;
    Ok(revision)
}

pub async fn disable(
    pool: &PgPool,
    principal: &auth::Principal,
    expected: i64,
    now: DateTime<Utc>,
) -> Result<i64> {
    require_operator(principal)?;
    let mut tx = begin_registered_immediate_transaction(
        pool,
        class_a_operation(
            "p114.rollout_disable",
            WriteLane::OperatorCommand,
            expected.to_string(),
        ),
        "p114.rollout_disable",
    )
    .await?;
    let revision = store::append_policy_tx(&mut tx, expected, &principal.id, now, None).await?;
    tx.commit().await?;
    Ok(revision)
}

fn opt_in(run: &Run) -> Result<bool> {
    let Some(snapshot) = run.workflow_snapshot_json.as_deref() else {
        return Ok(false);
    };
    let snapshot: Value = serde_json::from_str(snapshot)?;
    Ok(snapshot["workflow"]["execution"]["proposal_repair"] == "targeted_v1")
}

fn frozen_scope(run: &Run) -> Result<(&str, &str)> {
    match workflow::snapshot_integrity::verify_complete_pair_v1(
        run.workflow_snapshot_json.as_deref(),
        run.catalog_snapshot_json.as_deref(),
        run.workflow_snapshot_hash.as_deref(),
        run.catalog_snapshot_hash.as_deref(),
    ) {
        workflow::snapshot_integrity::SnapshotIntegrityV1::Verified(_) => Ok((
            run.workflow_snapshot_hash
                .as_deref()
                .context("missing workflow hash")?,
            run.catalog_snapshot_hash
                .as_deref()
                .context("missing catalog hash")?,
        )),
        _ => anyhow::bail!("p114_frozen_snapshot_integrity_failed"),
    }
}

fn evaluate(
    policy: &store::Policy,
    now: DateTime<Utc>,
) -> std::result::Result<Scope, (&'static str, &'static str)> {
    if !policy.enabled {
        return Err((
            "fail",
            if policy.revision == 0 {
                MISSING_EVIDENCE
            } else {
                "p114_operator_disabled"
            },
        ));
    }
    let missing = ("fail", MISSING_EVIDENCE);
    check_pair(
        policy.gate_receipt.as_deref().ok_or(missing)?,
        policy.gate_sha256.as_deref().ok_or(missing)?,
        policy.trial_receipt.as_deref().ok_or(missing)?,
        policy.trial_sha256.as_deref().ok_or(missing)?,
        now,
    )
    .map_err(|error| error.readback())
}

/// Call in the transaction inserting the run, before queuing any work. The
/// policy revision, decision, and binding are frozen by the same commit.
pub async fn freeze_admission_tx(
    conn: &mut PgConnection,
    run: &Run,
    now: DateTime<Utc>,
) -> Result<Option<Admission>> {
    if !opt_in(run)? {
        return Ok(None);
    }
    let (workflow, catalog) = frozen_scope(run)?;
    let policy = store::policy(conn).await?;
    let verdict = evaluate(&policy, now).and_then(|scope| {
        if scope.workflow_sha256 == workflow && scope.catalog_sha256 == catalog {
            Ok(())
        } else {
            Err(("stale", "p114_draft_base_or_input_generation_stale"))
        }
    });
    let (mode, status, reasons) = match verdict {
        Ok(()) => ("targeted_v1", "pass", vec![]),
        Err((status, reason)) => ("hold", status, vec![reason]),
    };
    let record = Admission {
        enable_revision: policy.revision,
        mode: mode.into(),
        status: status.into(),
        reasons_json: serde_json::to_string(&reasons)?,
        workflow_sha256: workflow.into(),
        catalog_sha256: catalog.into(),
    };
    store::insert_admission_tx(conn, run.id, &record).await?;
    Ok(Some(record))
}

/// Protect the provider entry point from old or fabricated opt-in runs. An
/// admitted run uses its stored decision even after policy disable or expiry.
pub async fn require_frozen_repair(pool: &PgPool, run: &Run, now: DateTime<Utc>) -> Result<()> {
    let Some(record) = store::admission(pool, run.id).await? else {
        runtime_hold(pool, run.id, "admission", MISSING_EVIDENCE, now).await?;
        anyhow::bail!("p114_targeted_repair_admission_hold");
    };
    ensure!(record.released(), "p114_targeted_repair_admission_hold");
    let (workflow, catalog) = frozen_scope(run)?;
    ensure!(
        record.workflow_sha256 == workflow && record.catalog_sha256 == catalog,
        "p114_frozen_admission_binding_failed"
    );
    Ok(())
}

pub async fn record_author_call(
    pool: &PgPool,
    run_id: RunId,
    agent_execution_id: &str,
    now: DateTime<Utc>,
) -> Result<()> {
    let mut tx = begin_registered_immediate_transaction(
        pool,
        class_a_operation(
            "p114.author_call",
            WriteLane::CriticalBarrier,
            agent_execution_id,
        ),
        "p114.author_call",
    )
    .await?;
    store::record_author_call_tx(&mut tx, run_id, agent_execution_id, now).await?;
    tx.commit().await?;
    Ok(())
}

pub async fn runtime_hold(
    pool: &PgPool,
    run_id: RunId,
    operation_id: &str,
    reason: &'static str,
    now: DateTime<Utc>,
) -> Result<()> {
    ensure!(
        matches!(
            reason,
            MISSING_EVIDENCE
                | "p114_provider_repair_mode_unsafe"
                | "p114_repair_send_requires_reconciliation"
                | "p114_draft_base_or_input_generation_stale"
                | "p114_file_export_pending"
        ),
        "p114_unknown_hold_reason"
    );
    let mut tx = begin_registered_immediate_transaction(
        pool,
        class_a_operation(
            "p114.runtime_hold",
            WriteLane::CriticalBarrier,
            operation_id,
        ),
        "p114.runtime_hold",
    )
    .await?;
    store::record_hold_tx(&mut tx, run_id, operation_id, reason, now).await?;
    tx.commit().await?;
    Ok(())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CheckerCostReceipt {
    pub receipt_id: uuid::Uuid,
    pub source_sha256: String,
    pub category: String,
    pub duration_ms: i64,
}

pub async fn ingest_checker_cost(
    pool: &PgPool,
    principal: &auth::Principal,
    receipt: CheckerCostReceipt,
    now: DateTime<Utc>,
) -> Result<()> {
    require_operator(principal)?;
    ensure!(
        !receipt.receipt_id.is_nil()
            && valid_digest(&receipt.source_sha256)
            && matches!(receipt.category.as_str(), "development" | "maintenance")
            && (1..=Duration::days(366).num_milliseconds()).contains(&receipt.duration_ms),
        "p114_invalid_checker_cost_receipt"
    );
    let id = receipt.receipt_id.to_string();
    let mut tx = begin_registered_immediate_transaction(
        pool,
        class_a_operation("p114.checker_cost_ingest", WriteLane::OperatorCommand, &id),
        "p114.checker_cost_ingest",
    )
    .await?;
    store::record_checker_cost_tx(
        &mut tx,
        &id,
        &CheckerCost {
            source_sha256: receipt.source_sha256,
            category: receipt.category,
            duration_ms: receipt.duration_ms,
        },
        now,
        &principal.id,
    )
    .await?;
    tx.commit().await?;
    Ok(())
}

/// The only projector for the frozen decision. Readback encodes one
/// authoritative row using each existing surface's key spelling.
pub async fn readback(pool: &PgPool, run: RunId, lane: &str) -> Result<Option<Value>> {
    let Some(record) = store::admission(pool, run).await? else {
        return Ok(None);
    };
    let declaration: Value = serde_json::from_str(DECLARATION)?;
    let reasons: Vec<String> = serde_json::from_str(&record.reasons_json)?;
    let released = record.released();
    let disabled = reasons
        .iter()
        .any(|reason| reason == "p114_operator_disabled");
    let fields = json!({
        "status": record.status,
        "decision": if released { "release" } else { "hold" },
        "failure_reasons": reasons,
        "waiver_state": "none",
        "waiver_expires_at": null,
        "enforcement_mode": "enforce",
        "enforcement_mode_reason": "p114_frozen_admission",
        "hold_conditions": declaration["hold_conditions"],
        "rollback_disposition": declaration["rollback_disposition"],
        "source_lane": lane,
        "enabled_state": if released { "enabled" } else { "disabled" },
        "disabled_reason_code": reasons.first(),
        "action_id": format!("p114-{run}-{}", record.enable_revision),
        "operator_message": if released {"P114 targeted repair admitted."} else {"New P114 targeted repair held."},
        "projection_integrity": if record.status=="tamper_detected" {"tamper_detected"} else if record.status=="stale" {"stale"} else {"valid"},
        "cutover_policy_revision": record.enable_revision,
        "diagnostic_redaction": "full",
        "next_steps": if released { vec![] } else if disabled { vec!["check_operator_admission_policy"] } else { vec!["verify_p114_behavioral_gate_and_matched_trial"] },
    });
    let mut projection = serde_json::Map::from_iter([
        ("schema_version".into(), json!("operator_readback_v1")),
        ("backend_decision".into(), fields["decision"].clone()),
        ("p114_frozen_mode".into(), json!(record.mode)),
        (
            "p114_metrics".into(),
            serde_json::to_value(store::metrics(pool, Some(run)).await?)?,
        ),
    ]);
    for (key, value) in fields.as_object().unwrap() {
        if key != "decision" {
            projection.insert(key.clone(), value.clone());
        }
        projection.insert(format!("rollout_contract_{key}"), value.clone());
    }
    let projection = if lane == "graphql" {
        // Metric names are telemetry identifiers and keep their declared names.
        let metrics = projection
            .remove("p114_metrics")
            .expect("metrics projection");
        let mut projection = camel_keys(Value::Object(projection));
        projection["p114Metrics"] = metrics;
        projection
    } else {
        Value::Object(projection)
    };
    let mut projection = projection;
    crate::p117_readback::decorate(pool, run, lane, false, &mut projection).await?;
    Ok(Some(projection))
}

fn camel_keys(value: Value) -> Value {
    match value {
        Value::Object(object) => Value::Object(
            object
                .into_iter()
                .map(|(key, value)| {
                    let mut pieces = key.split('_');
                    let mut camel = pieces.next().unwrap_or_default().to_owned();
                    for piece in pieces {
                        let mut chars = piece.chars();
                        if let Some(first) = chars.next() {
                            camel.extend(first.to_uppercase());
                            camel.extend(chars);
                        }
                    }
                    (camel, camel_keys(value))
                })
                .collect(),
        ),
        value => value,
    }
}

#[cfg(test)]
mod tests;
