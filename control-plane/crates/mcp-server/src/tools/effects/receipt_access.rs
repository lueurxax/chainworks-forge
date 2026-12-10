use anyhow::Result;
use auth::Principal;
use db::repos::{
    review_source_access::{self, AccessError},
    side_effects,
};
use domain::side_effect::{EffectKind, SideEffect, SideEffectId};
use serde_json::Value;
use sqlx::{Sqlite, SqlitePool, Transaction};

pub(super) fn contains_native_receipt(effect: &SideEffect) -> bool {
    #[derive(serde::Deserialize)]
    struct Header {
        schema_version: String,
    }
    matches!(
        effect.effect_kind,
        EffectKind::GitCommit
            | EffectKind::GitPush
            | EffectKind::BuildArchive
            | EffectKind::ConnectUpload
    ) && (effect.observed_evidence_summary_json.is_some()
        || matches!(
            effect.status,
            domain::side_effect::SideEffectStatus::Settled
                | domain::side_effect::SideEffectStatus::Reconciled
        ))
        && [
            effect.observed_evidence_summary_json.as_deref(),
            effect.expected_evidence_json.as_deref(),
        ]
        .into_iter()
        .flatten()
        .any(|json| {
            serde_json::from_str::<Header>(json)
                .ok()
                .is_some_and(|header| header.schema_version == "forge_release_effect_v1")
        })
}

pub(super) async fn admit(
    pool: &SqlitePool,
    effect: &SideEffect,
    expected: Option<&Value>,
    principal: &Principal,
) -> Result<()> {
    let op_id = "review_source_access.admit_release";
    let operation = db::writer::class_a_operation(
        op_id,
        db::write_class::WriteLane::CriticalBarrier,
        uuid::Uuid::new_v4().to_string(),
    );
    let mut tx = db::writer::begin_registered_immediate_transaction(pool, operation, op_id).await?;
    admit_captured_tx(&mut tx, effect, expected, principal).await?;
    tx.commit().await?;
    Ok(())
}

pub(super) async fn admit_tx(
    tx: &mut Transaction<'_, Sqlite>,
    effect_id: &SideEffectId,
    expected: Option<&Value>,
    principal: &Principal,
) -> Result<()> {
    let effect = side_effects::find_by_id_conn(tx, effect_id)
        .await?
        .ok_or(AccessError::NotFound)?;
    admit_captured_tx(tx, &effect, expected, principal).await
}

async fn admit_captured_tx(
    tx: &mut Transaction<'_, Sqlite>,
    effect: &SideEffect,
    expected: Option<&Value>,
    principal: &Principal,
) -> Result<()> {
    let canonical = engine::release::versioned_effect_receipt_conn(tx, effect)
        .await
        .map_err(|_| AccessError::NotFound)?
        .ok_or(AccessError::NotFound)?;
    if expected.is_some_and(|saved| saved != &canonical) {
        return Err(AccessError::NotFound.into());
    }
    let name = canonical["output_name"]
        .as_str()
        .ok_or(AccessError::NotFound)?;
    let hash = canonical["sha256"].as_str().ok_or(AccessError::NotFound)?;
    let roots = if let Some(generation) = canonical["generation"].as_i64() {
        vec![domain::review_context::SourceReference {
            run_id: effect.run_id,
            name: name.into(),
            producing_generation: generation,
            source_sha256: hash.into(),
        }]
    } else {
        engine::release::first_step_sources(tx, effect)
            .await
            .map_err(|_| AccessError::NotFound)?
    };
    review_source_access::ideas::admit_native_output_tx(
        tx,
        effect.run_id,
        name,
        &roots,
        &principal.id,
        |run| auth::review_context::require_run(principal, run).is_ok(),
    )
    .await
}

/// The transport can return a stored success without dispatching the handler.
pub(crate) async fn admit_cached_clear(
    pool: &SqlitePool,
    params: &Value,
    result: &Value,
    principal: &Principal,
) -> Result<()> {
    if params["effect_id"] != result["effect_id"]
        || params["disposition_id"] != result["disposition_id"]
    {
        return Err(AccessError::NotFound.into());
    }
    let id = SideEffectId::from_str(params["effect_id"].as_str().ok_or(AccessError::NotFound)?);
    let effect = side_effects::find_by_id(pool, &id)
        .await?
        .ok_or(AccessError::NotFound)?;
    if let Some(receipt) = result.get("receipt") {
        return admit(pool, &effect, Some(receipt), principal).await;
    }
    // Historical non-native settlements return only command status.
    if contains_native_receipt(&effect) {
        if matches!(
            effect.effect_kind,
            EffectKind::GitCommit | EffectKind::BuildArchive
        ) {
            return admit(pool, &effect, None, principal).await;
        }
        return Err(AccessError::NotFound.into());
    }
    graphql_server::review_context::can_project_idea_seed(pool, effect.run_id, principal).await
}
