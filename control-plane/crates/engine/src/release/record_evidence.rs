//! P078 recovery evidence for the frozen Forge-record transport.
pub(crate) use db::repos::native_release_evidence::{verified_conn, Evidence, SCHEMA};
use anyhow::Result;
use db::repos::workflow_outputs;
use domain::ids::RunId;
use domain::side_effect::{EffectKind, SideEffect, NATIVE_RELEASE_KEY_PREFIX};
use sqlx::PgPool;

pub(crate) fn effect_key(
    run: RunId,
    stage: &str,
    kind: &EffectKind,
    target: &str,
) -> Result<String> {
    Ok(format!(
        "{NATIVE_RELEASE_KEY_PREFIX}{}",
        db::evidence_spool::sha256_hex(&serde_json::to_vec(&(run, stage, kind, target))?)
    ))
}

/// Verify an operator readback against its effect and, when published, the exact
/// accepted record. An observed side effect can still be waiting for a receipt.
pub async fn versioned_effect_receipt(
    pool: &PgPool,
    effect: &SideEffect,
) -> Result<Option<serde_json::Value>> {
    versioned_effect_receipt_conn(&mut *pool.acquire().await?, effect).await
}

pub async fn versioned_effect_receipt_conn(
    conn: &mut sqlx::PgConnection,
    effect: &SideEffect,
) -> Result<Option<serde_json::Value>> {
    let Some(raw) = effect.observed_evidence_summary_json.as_deref() else {
        return Ok(None);
    };
    let summary: serde_json::Value = serde_json::from_str(raw)?;
    if summary.get("schema_version").and_then(|v| v.as_str()) != Some(SCHEMA) {
        return Ok(None);
    }
    let receipt = verified_conn(conn, effect).await?;
    Ok(Some(receipt.metadata()))
}

pub(crate) async fn verified(pool: &PgPool, effect: &SideEffect) -> Result<Evidence> {
    verified_conn(&mut *pool.acquire().await?, effect).await
}

pub(crate) async fn index_release_outputs(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    req: &workflow_outputs::CommitOutputs<'_>,
    generation: i64,
) -> Result<()> {
    let declared = req
        .outputs
        .keys()
        .map(|name| crate::contracts::DeclaredOutput {
            output_name: name.clone(),
            target_path: String::new(),
            schema: None,
            reuse_policy: None,
            companion_output_name: None,
            companion_path: None,
        })
        .collect::<Vec<_>>();
    crate::workflow_records::index_accepted(tx, req, generation, &declared).await
}
