//! Reconcile an ambiguous native upload by querying the original receiver.
//! Observation performs only GET. Admission, output publication, lease fencing,
//! operator disposition and continuation share the caller's writer transaction.
use super::{
    record_evidence::{self, Evidence},
    ConnectUploadReceipt, DeliveryReceipt, ReleaseBundleManifest,
};
use anyhow::{ensure, Context, Result};
use chrono::Utc;
use db::repos::{side_effects, work_items, workflow_outputs};
use domain::side_effect::{EffectKind, SideEffect, SideEffectId, SideEffectStatus};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sqlx::{Postgres, PgConnection, PgPool, Transaction};
use std::collections::BTreeMap;

#[derive(Debug, thiserror::Error)]
#[error("requires_effect_reconciliation: verify the Connect receiver and use effects.clear_after_manual_verification")]
pub struct ConnectReconciliationRequired;

#[derive(Serialize, Deserialize)]
pub(crate) struct UploadIntent {
    pub target: String,
    pub sha256: String,
    pub length: i64,
    pub commit: String,
    pub archive: SideEffectId,
    pub generation: i64,
    pub approval: Option<String>,
    pub delivery_sha256: String,
}

pub(crate) async fn delivery_template(
    conn: &mut PgConnection,
    id: &SideEffectId,
    intent: &UploadIntent,
) -> Result<DeliveryReceipt> {
    let raw: String = sqlx::query_scalar(
        "SELECT delivery_template_json FROM native_release_effect_basis WHERE effect_id=$1",
    )
    .bind(id.as_ref())
    .fetch_one(conn)
    .await?;
    ensure!(
        db::evidence_spool::sha256_hex(raw.as_bytes()) == intent.delivery_sha256,
        "frozen delivery template changed"
    );
    Ok(serde_json::from_str(&raw)?)
}

/// Pre-138 rows have no delivery template. Bind the original archive, upload,
/// and delivery to the same immutable ordinary or system publication.
pub(crate) async fn verify_historical_publication(
    pool: &PgPool,
    archive: &Evidence,
    upload: &Evidence,
    commit: &str,
    upload_receipt: &ConnectUploadReceipt,
) -> Result<()> {
    let run = upload.run_id;
    let generation = upload
        .accepted_generation
        .context("historical Connect outcome is unknown")?;
    let key = format!("release:{}", upload.effect_id);
    let deliveries: Vec<i64> = sqlx::query_scalar(
        "SELECT d.generation FROM workflow_output_generations g
         JOIN workflow_output_versions a ON a.run_id=g.run_id AND a.generation=g.generation
             AND a.name='release_bundle_manifest' AND a.sha256=$1
         JOIN workflow_output_generations d ON d.run_id=g.run_id AND d.stage_execution_id=g.stage_execution_id
             AND (d.generation=g.generation OR (d.base_generation=g.generation
                 AND d.agent_execution_id IS NULL AND d.idempotency_key=$2))
         JOIN workflow_output_versions v ON v.run_id=d.run_id AND v.generation=d.generation AND v.name='delivery_receipt'
         WHERE g.run_id=$3 AND g.generation=$4 AND g.idempotency_key=$5
             AND g.agent_execution_id=$6 AND g.stage_execution_id=$7",
    ).bind(&archive.sha256).bind(format!("{key}:system-delivery"))
        .bind(run.to_string()).bind(generation).bind(key)
        .bind(upload.agent_execution_id.to_string()).bind(upload.stage_execution_id.to_string())
        .fetch_all(pool).await?;
    let [delivery_generation] = deliveries.as_slice() else {
        anyhow::bail!("missing or ambiguous historical delivery publication");
    };
    let record = workflow_outputs::read_at(pool, run, "delivery_receipt", *delivery_generation)
        .await?
        .context("missing historical delivery receipt")?;
    let receipt: DeliveryReceipt = serde_json::from_str(&record.content)?;
    ensure!(
        record.generation == *delivery_generation
            && receipt.run_id == run.to_string()
            && receipt.delivery_config.release_target_id.as_deref()
                == Some(upload_receipt.release_target_id.as_str())
            && receipt.delivery_config.release_mode.as_deref()
                == Some(upload_receipt.release_mode.as_str())
            && receipt
                .release_result
                .as_ref()
                .is_some_and(|r| r.succeeded && r.commit_sha.as_deref() == Some(commit)),
        "historical delivery differs from the accepted release"
    );
    Ok(())
}

pub(crate) async fn publish_tx(
    tx: &mut Transaction<'_, Postgres>,
    req: &workflow_outputs::CommitOutputs<'_>,
    mut delivery: DeliveryReceipt,
) -> Result<i64> {
    let head: i64 = sqlx::query_scalar(
        "SELECT COALESCE(MAX(generation),0) FROM workflow_output_generations WHERE run_id=$1",
    )
    .bind(req.run_id.to_string())
    .fetch_one(&mut **tx)
    .await?;
    let generation = head.checked_add(1).context("generation overflow")?;
    let system = delivery.review_context.is_some();
    let (base, accepted) = if system {
        (
            generation,
            generation.checked_add(1).context("generation overflow")?,
        )
    } else {
        (req.expected_generation, generation)
    };
    let readback = delivery
        .rollout_contract_readback
        .get_or_insert_with(|| json!({}));
    let atomic: bool = sqlx::query_scalar(
        "SELECT COALESCE(forge.field(workflow_snapshot_json,'$.workflow.execution.proposal_file_control')='atomic_v1',false) FROM runs WHERE id=$1",
    )
    .bind(req.run_id.to_string())
    .fetch_one(&mut **tx)
    .await?;
    let transport = if atomic {
        "p114_atomic_file_control"
    } else {
        "versioned_api"
    };
    crate::p117_readback::set_fields(readback, "release_receipt", transport, base, accepted)?;
    let body = serde_json::to_string_pretty(&delivery)?;
    let mut values = req.outputs.clone();
    if !system {
        values.insert("delivery_receipt".into(), body.clone());
    }
    let first = workflow_outputs::CommitOutputs {
        outputs: &values,
        ..*req
    };
    ensure!(
        workflow_outputs::commit_tx(tx, &first).await? == generation,
        "native bundle generation changed"
    );
    record_evidence::index_release_outputs(tx, &first, generation).await?;
    if system {
        let sources =
            crate::executor::review_context_receipt::receipt_sources(tx, req.run_id, &delivery)
                .await?;
        let values = BTreeMap::from([("delivery_receipt".into(), body)]);
        let key = format!("{}:system-delivery", req.idempotency_key);
        let receipt = workflow_outputs::CommitOutputs {
            expected_generation: generation,
            idempotency_key: &key,
            agent_execution_id: None,
            inputs: &[],
            outputs: &values,
            ..*req
        };
        ensure!(
            workflow_outputs::commit_tx(tx, &receipt).await? == accepted,
            "system receipt generation changed"
        );
        db::repos::review_source_access::record_system_delivery_sources_tx(
            tx, req.run_id, accepted, &sources,
        )
        .await?;
        record_evidence::index_release_outputs(tx, &receipt, accepted).await?;
    }
    Ok(generation)
}

struct Basis {
    intent: UploadIntent,
    delivery: DeliveryReceipt,
    archive: Evidence,
    item: String,
    attempt: String,
    inputs: Vec<String>,
    last: bool,
}

async fn basis(conn: &mut PgConnection, e: &SideEffect) -> Result<Basis> {
    ensure!(
        e.effect_kind == EffectKind::ConnectUpload
            && e.external_write_attempted
            && e.external_write_started_at.is_some(),
        "no dispatched native upload"
    );
    let expected: Value = serde_json::from_str(
        e.expected_evidence_json
            .as_deref()
            .context("missing intent")?,
    )?;
    ensure!(
        expected["schema_version"] == record_evidence::SCHEMA
            && expected["output_name"] == "connect_upload_receipt",
        "invalid upload intent"
    );
    let request = &expected["request"];
    let intent: UploadIntent = serde_json::from_value(request.clone())?;
    let agent = e.agent_execution_id.context("missing execution")?;
    let (item,payload,stage,config): (String,String,String,String) = sqlx::query_as(
        "SELECT w.id,w.payload_json,s.stage_id,r.delivery_configuration_json FROM artifact_source_generation_claims c
         JOIN work_items w ON w.id=c.source_work_item_id AND c.run_id=w.run_id
         JOIN stage_executions s ON s.id=c.stage_execution_id AND s.run_id=c.run_id
         JOIN runs r ON r.id=c.run_id AND r.current_state=s.stage_id
         WHERE c.run_id=$1 AND c.stage_execution_id=$2 AND c.agent_execution_id=$3
           AND c.claim_state='active' AND c.closed_at IS NULL AND c.superseding_work_item_id IS NULL
           AND c.owner_kind='stage_execution' AND c.owner_id=s.id AND w.kind='invoke_agent' AND w.status='running'
           AND forge.field(w.payload_json,'$.agent_id')='build_archive_and_push_connect'
           AND forge.field(w.payload_json,'$.workflow_output_execution')=c.agent_execution_id
           AND forge.field(r.workflow_snapshot_json,'$.workflow.execution.artifact_transport')='versioned_api'")
         .bind(e.run_id.to_string()).bind(e.stage_execution_id.to_string()).bind(agent.to_string()).fetch_one(&mut *conn).await?;
    let config: domain::run::DeliveryConfiguration = serde_json::from_str(&config)?;
    let delivery = delivery_template(conn, &e.id, &intent).await?;
    let cfg = &delivery.delivery_config;
    ensure!(
        config.release_target_id == cfg.release_target_id
            && config.release_mode == cfg.release_mode
            && cfg.release_target_id.as_deref() == Some(intent.target.as_str())
            && cfg.release_mode.as_deref() == Some("sandbox")
            && delivery.run_id == e.run_id.to_string()
            && e.target_key == format!("connect://sandbox:{}:{}", intent.target, intent.sha256)
            && e.idempotency_key
                == record_evidence::effect_key(e.run_id, &stage, &e.effect_kind, &e.target_key)?
            && intent.approval
                == super::git_recovery::approval(conn, e.run_id, e.stage_execution_id).await?,
        "upload target or approval changed"
    );
    let payload: Value = serde_json::from_str(&payload)?;
    let inputs: Vec<String> = serde_json::from_value(payload["task_inputs"].clone())?;
    let outputs: Vec<String> = serde_json::from_value(payload["task_outputs"].clone())?;
    ensure!(
        ["connect_upload_receipt", "release_bundle_manifest"]
            .iter()
            .all(|n| outputs.iter().any(|o| o == n)),
        "original upload outputs missing"
    );
    let index = payload["task_index"]
        .as_u64()
        .context("missing task index")?;
    let count = payload["total_tasks"]
        .as_u64()
        .context("missing task count")?;
    ensure!(index < count, "invalid task index");
    workflow_outputs::verify_dispatch_basis(
        conn,
        e.run_id,
        &e.stage_execution_id.to_string(),
        &agent.to_string(),
        intent.generation,
        &inputs,
    )
    .await?;
    let mut hashes = BTreeMap::new();
    for name in &inputs {
        let row = workflow_outputs::read_at_conn(conn, e.run_id, name, intent.generation)
            .await?
            .context("missing frozen upload input")?;
        hashes.insert(name, row.sha256);
    }
    ensure!(
        e.request_fingerprint
            == db::evidence_spool::sha256_hex(&serde_json::to_vec(&(request, hashes))?),
        "upload fingerprint changed"
    );
    let first = side_effects::find_by_id_conn(conn, &intent.archive)
        .await?
        .context("missing original archive")?;
    let bound:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM native_release_effect_basis WHERE effect_id=$1 AND first_effect_id=$2)")
        .bind(e.id.as_ref()).bind(first.id.as_ref()).fetch_one(&mut *conn).await?;
    ensure!(
        bound
            && first.run_id == e.run_id
            && first.effect_kind == EffectKind::BuildArchive
            && first.status == SideEffectStatus::Settled,
        "original build is not settled"
    );
    let archive = record_evidence::verified_conn(conn, &first).await?;
    let bundle: ReleaseBundleManifest = serde_json::from_str(&archive.content)?;
    ensure!(
        bundle.checksum_sha256 == intent.sha256
            && bundle.size_bytes == intent.length
            && intent.length > 0,
        "original archive identity changed"
    );
    let attempt:String=sqlx::query_scalar("SELECT MIN(id) FROM side_effect_attempts WHERE side_effect_id=$1 HAVING COUNT(*)=1 AND MIN(attempt_kind)='initial' AND MIN(owner_instance_id)=$2")
        .bind(e.id.as_ref()).bind(e.owner_instance_id.as_deref()).fetch_one(conn).await?;
    Ok(Basis {
        intent,
        delivery,
        archive,
        item,
        attempt,
        inputs,
        last: index + 1 == count,
    })
}

pub struct ReceiverCheck {
    pub report: Value,
    verified: Option<(String, ConnectUploadReceipt)>,
}

pub async fn observe(pool: &PgPool, e: &SideEffect) -> ReceiverCheck {
    let check: Result<ConnectUploadReceipt> = async {
        let basis = basis(&mut *pool.acquire().await?, e).await?;
        super::connect_receiver::lookup(
            &basis.delivery.delivery_config,
            &e.idempotency_key,
            &basis.intent.sha256,
            u64::try_from(basis.intent.length)?,
        )
        .await
    }
    .await;
    match check {
        Ok(receipt) => ReceiverCheck {
            report: json!({"status":"verified","upload_id":receipt.artifact_id}),
            verified: Some((e.request_fingerprint.clone(), receipt)),
        },
        Err(_) => ReceiverCheck {
            report: json!({"status":"unavailable"}),
            verified: None,
        },
    }
}

pub async fn clear_tx(
    tx: &mut db::writer::QueuedTransaction,
    id: &SideEffectId,
    check: &ReceiverCheck,
    disposition: &str,
    decision_json: &str,
    hash: &str,
    principal: &str,
) -> Result<(bool, Value)> {
    let effect = side_effects::find_by_id_conn(tx, id)
        .await?
        .context("missing upload")?;
    if let Some((prior,prior_hash,prior_payload,status))=sqlx::query_as::<_,(String,Option<String>,Option<String>,String)>(
        "SELECT side_effect_id,decision_json_hash,decision_json,settlement_status FROM side_effect_settlements WHERE disposition_id=$1")
        .bind(disposition).fetch_optional(&mut ***tx).await? {
        ensure!(prior==id.as_ref() && prior_hash.as_deref()==Some(hash) && prior_payload.as_deref()==Some(decision_json) && status=="reconciled" && effect.status==SideEffectStatus::Reconciled,"disposition_payload_mismatch");
        return Ok((false,record_evidence::verified_conn(tx,&effect).await?.metadata()));
    }
    let (fingerprint, upload) = check
        .verified
        .as_ref()
        .context("receiver did not verify original upload")?;
    ensure!(
        fingerprint == &effect.request_fingerprint,
        "upload intent changed"
    );
    let basis = basis(tx, &effect).await?;
    let agent = effect
        .agent_execution_id
        .context("missing upload execution")?;
    ensure!(
        work_items::is_current_invoke_agent_attempt_tx(tx, &basis.item, agent).await?,
        "original upload authority is inactive"
    );
    let decision: Value = serde_json::from_str(decision_json)?;
    ensure!(
        matches!(
            decision["decision"].as_str(),
            Some("manual_verified" | "reconciled" | "cleared")
        ) && decision["effect_id"] == id.as_ref()
            && decision["verified_upload_id"] == upload.artifact_id,
        "decision must bind the verified receiver upload"
    );
    // An operator's conflict or unrecoverable is not final and is replaced below.
    let eligible=sqlx::query("UPDATE side_effects SET status='needs_reconciliation' WHERE id=$1 AND (status IN ('needs_reconciliation','conflict','unrecoverable') OR
        (status IN ('executing','externally_observed') AND (lease_expires_at::timestamptz)<=($2::timestamptz)))
        AND external_write_attempted=1 AND settlement_txn_id IS NULL AND NOT EXISTS(SELECT 1 FROM side_effect_settlements WHERE side_effect_id=$3 AND settlement_status NOT IN ('conflict','unrecoverable'))")
        .bind(id.as_ref()).bind(Utc::now().to_rfc3339()).bind(id.as_ref()).execute(&mut ***tx).await?.rows_affected();
    ensure!(eligible == 1, "upload is still owned or already disposed");
    let content = serde_json::to_string_pretty(upload)?;
    let mut evidence = Evidence {
        schema_version: record_evidence::SCHEMA.into(),
        run_id: effect.run_id,
        stage_execution_id: effect.stage_execution_id,
        agent_execution_id: agent,
        effect_id: id.clone(),
        effect_kind: EffectKind::ConnectUpload,
        fingerprint: fingerprint.clone(),
        output_name: "connect_upload_receipt".into(),
        sha256: db::evidence_spool::sha256_hex(content.as_bytes()),
        content,
        accepted_generation: None,
    };
    let values = BTreeMap::from([
        (basis.archive.output_name, basis.archive.content),
        (evidence.output_name.clone(), evidence.content.clone()),
    ]);
    let req = workflow_outputs::CommitOutputs {
        run_id: effect.run_id,
        stage_execution_id: &effect.stage_execution_id.to_string(),
        agent_execution_id: Some(&agent.to_string()),
        expected_generation: basis.intent.generation,
        idempotency_key: &format!("release:{id}"),
        inputs: &basis.inputs,
        outputs: &values,
    };
    let generation = publish_tx(tx, &req, basis.delivery).await?;
    evidence.accepted_generation = Some(generation);
    let meta = evidence.metadata();
    let artifact:String=sqlx::query_scalar("SELECT id FROM artifacts WHERE run_id=$1 AND agent_execution_id=$2 AND name='connect_upload_receipt' AND file_path=$3 AND checksum_sha256=$4")
        .bind(effect.run_id.to_string()).bind(agent.to_string()).bind(meta["resource"].as_str()).bind(&evidence.sha256).fetch_one(&mut ***tx).await?;
    super::git_recovery::finish_verified_tx(
        tx,
        &effect,
        agent,
        &basis.item,
        &basis.attempt,
        basis.last,
        artifact,
        evidence,
        disposition,
        decision_json,
        hash,
        principal,
    )
    .await
}
