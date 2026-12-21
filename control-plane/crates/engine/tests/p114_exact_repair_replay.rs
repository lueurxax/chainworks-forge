//! Replays a previously recorded provider outcome on a private clone taken at
//! the original native send fence. The harness must supply an isolated clone.
//! It does not construct a new grant, rewrite authority, or make model calls.
use std::{path::PathBuf, sync::Arc};

use anyhow::{ensure, Context, Result};
use db::{
    evidence_spool::sha256_hex,
    repos::workflow_outputs::{self, drafts},
    writer::{register_shared_writer, DbWriter},
};
use serde::Deserialize;
use serde_json::{json, Value};

#[derive(Deserialize)]
struct ReplayInput {
    database: PathBuf,
    database_sha256: String,
    grant_id: String,
    provider_result: Option<String>,
    provider_result_sha256: Option<String>,
    reconciliation_outcome: Option<String>,
    expected_output_hashes: Value,
}

#[tokio::test]
#[ignore = "requires a private archived P114 native send fence and provider outcome"]
async fn p114_replay_exact_recorded_provider_outcome() -> Result<()> {
    let request = std::env::var_os("CHAINWORKS_P114_EXACT_REPLAY_REQUEST")
        .context("missing private replay request")?;
    let result = std::env::var_os("CHAINWORKS_P114_EXACT_REPLAY_RESPONSE")
        .context("missing private replay receipt path")?;
    let input: ReplayInput = serde_json::from_slice(&std::fs::read(request)?)?;
    ensure!(
        sha256_hex(&std::fs::read(&input.database)?) == input.database_sha256,
        "send-fence database does not match the recorded clone"
    );
    let database = format!("{}", input.database.display());
    let pool = crate::pg_fixture::open(&database).await?;
    register_shared_writer(&pool, Arc::new(DbWriter::new(pool.clone()))).await?;
    let (grant_json, pending_result, reconciliation): (String, Option<String>, Option<String>) =
        sqlx::query_as(
            "SELECT g.grant_json,d.result_json,d.reconciliation_outcome
             FROM workflow_proposal_draft_dispatches d
             JOIN workflow_proposal_draft_grants g USING(grant_id) WHERE d.grant_id=$1",
        )
        .bind(&input.grant_id)
        .fetch_one(&pool)
        .await?;
    ensure!(
        pending_result.is_none() && reconciliation.is_none(),
        "archive lost the pre-response send fence"
    );
    let grant: drafts::AmendmentGrant = serde_json::from_str(&grant_json)?;
    let owner = grant.request;
    let generation = workflow_outputs::current_generation(&pool, owner.basis.run_id).await?;
    ensure!(
        generation == owner.basis.input_generation,
        "replay snapshot already moved the accepted frontier"
    );
    if let Some(raw) = &input.provider_result {
        ensure!(
            Some(sha256_hex(raw.as_bytes())) == input.provider_result_sha256,
            "original provider result hash changed"
        );
        let value: Value = serde_json::from_str(raw)?;
        drafts::finish_provider_send(&pool, &input.grant_id, &value).await?;
    }
    let complete = drafts::reconcile_provider_sends(
        &pool,
        &owner.basis,
        &owner.current_stage_execution_id,
        &owner.current_agent_execution_id,
    )
    .await?;
    let (provider_result, outcome): (Option<String>, Option<String>) = sqlx::query_as(
        "SELECT result_json,reconciliation_outcome FROM workflow_proposal_draft_dispatches
         WHERE grant_id=$1",
    )
    .bind(&input.grant_id)
    .fetch_one(&pool)
    .await?;
    ensure!(
        provider_result == input.provider_result && outcome == input.reconciliation_outcome,
        "current binary changed the exact recorded response or its settlement"
    );
    ensure!(
        complete == outcome.is_some(),
        "send fence has inconsistent final state"
    );
    let tip = drafts::selected_revision(
        &pool,
        &owner.basis,
        &owner.current_stage_execution_id,
        &owner.current_agent_execution_id,
    )
    .await?
    .context("exact claimed draft disappeared after replay")?;
    let current_hashes = serde_json::to_value(&tip.output_hashes)?;
    ensure!(
        current_hashes == input.expected_output_hashes,
        "current binary selected different private output bytes"
    );
    ensure!(
        workflow_outputs::current_generation(&pool, owner.basis.run_id).await? == generation,
        "replay unexpectedly published accepted output"
    );
    crate::parity_control::write_atomic_json(
        &PathBuf::from(result),
        &json!({
            "schema_version":1,
            "grant_id":input.grant_id,
            "grant_sha256":sha256_hex(grant_json.as_bytes()),
            "provider_result_sha256":input.provider_result_sha256,
            "reconciliation_outcome":outcome,
            "output_hashes":current_hashes,
            "generation":generation,
        }),
    )?;
    Ok(())
}

#[cfg(test)]
mod pg_fixture {
    include!(concat!(env!("CARGO_MANIFEST_DIR"), "/../db/src/test_postgres.rs"));
}

#[path = "support/parity_control_bridge.rs"]
mod parity_control;
