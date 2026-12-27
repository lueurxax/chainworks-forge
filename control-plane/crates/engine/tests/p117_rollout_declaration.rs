//! Real declaration-owner proof. This does not claim workflow execution or E1.
use anyhow::Result;
use chrono::Utc;
use db::repos::{ideas, rollout_contract_checks::RolloutContractStatus, runs};
use domain::{
    artifact::Artifact,
    ids::{ArtifactId, IdeaId, RunId},
    run::Run,
};
use engine::rollout_contract_preflight::{
    implementation_run_start_rollout_contract_preflight as preflight,
    rollout_contract_readback_for_lane, RolloutContractPreflightAction,
};
use serde_json::json;
use std::sync::Arc;

#[tokio::test]
async fn p117_real_sidecar_enforce_preflight_passes_without_attesting_cutover() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let pool = crate::pg_fixture::open(&format!(
        "{}",
        directory.path().join("preflight.db").display()
    ))
    .await?;
    db::writer::register_shared_writer(&pool, Arc::new(db::writer::DbWriter::new(pool.clone())))
        .await?;
    let run_id = RunId::new();
    let idea_id = IdeaId::new();
    let now = Utc::now();
    let run: Run = serde_json::from_value(json!({
        "id":run_id,"idea_id":idea_id,"status":"running","workflow_id":"p117",
        "workflow_title":"P117 declaration owner","workspace_root":directory.path(),
        "artifact_root":directory.path().join("artifacts"),"started_at":now,
        "workflow_snapshot_json":json!({"workflow":{"execution":{"artifact_transport":"versioned_api"}}}).to_string(),
        "delivery_preflight_json":json!({"rollout_contract_preflight":{"enforcement_mode":{
            "authorized":true,"principal_id":"operator:test","audit_event_id":uuid::Uuid::new_v4().to_string(),
            "reason_code":"p117_fixture","expires_at":(now+chrono::Duration::hours(1)).to_rfc3339(),"mode":"enforce"
        }}}).to_string()
    }))?;
    ideas::insert(&pool, &serde_json::from_value(json!({
        "id":idea_id,"title":"P117","body":"declaration fixture","status":"active","created_at":now
    }))?).await?;
    runs::insert(&pool, &run).await?;
    let missing = preflight(&pool, &run, None).await?;
    assert_eq!(missing.action, RolloutContractPreflightAction::Hold);
    assert_eq!(missing.check.status, RolloutContractStatus::MissingContract);
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
    for name in [
        "rollout-contract.json",
        "operator-readback.fixture.json",
        "failure-cases.fixture.json",
    ] {
        let relative = format!("control-plane/contracts/rollout/versioned-workflow-api/{name}");
        let destination = directory.path().join(&relative);
        std::fs::create_dir_all(destination.parent().unwrap())?;
        std::fs::copy(root.join(&relative), destination)?;
    }
    let approved = json!({"proposal_id":"p117","proposal_revision_id":"p117-native-fixture",
        "rollout_contract_sidecar":"control-plane/contracts/rollout/versioned-workflow-api/rollout-contract.json"});
    let stage = uuid::Uuid::new_v4().to_string();
    sqlx::query("INSERT INTO stage_executions(id,run_id,stage_id,label,status,started_at) VALUES ($1,$2,'approved','Approved','running',$3)")
        .bind(&stage).bind(run_id.to_string()).bind(now.to_rfc3339()).execute(&pool).await?;
    let generation = db::repos::workflow_outputs::commit(&pool, &db::repos::workflow_outputs::CommitOutputs {
        run_id, stage_execution_id:&stage, agent_execution_id:None, expected_generation:0,
        idempotency_key:"approve-proposal", inputs:&[],
        outputs:&std::collections::BTreeMap::from([("approved_proposal".into(),approved.to_string())]),
    }).await?;
    let uri = format!("chainworks://runs/{run_id}/workflow-outputs/{generation}/approved_proposal");
    let accepted = engine::workflow_bundle::read_artifact_uri(&pool,run_id,&uri).await?;
    assert_eq!(accepted.generation,1);
    assert_eq!(accepted.content,approved.to_string());
    let artifact: Artifact = serde_json::from_value(json!({
        "id":ArtifactId::new(),"run_id":run_id,"stage_id":"approved","agent_id":"proposal",
        "name":"approved_proposal","contract_id":"approved_proposal","format":"json",
        "file_path":uri,"checksum_sha256":accepted.sha256,"provider":"fixture","created_at":now,"is_pinned":true
    }))?;
    let valid = preflight(&pool, &run, Some(&artifact)).await?;
    assert_eq!(
        valid.action,
        RolloutContractPreflightAction::Allow,
        "{:?}",
        valid.check.failure_reasons
    );
    assert_eq!(valid.check.status, RolloutContractStatus::Pass);
    assert_eq!(valid.check.proposal_content_hash, format!("sha256:{}",accepted.sha256));
    assert_eq!(valid.check.proposal_id,"p117");
    assert_eq!(valid.check.proposal_revision_id,"p117-native-fixture");
    for lane in ["run_report", "mcp", "graphql", "release_receipt"] {
        let readback =
            rollout_contract_readback_for_lane(&pool, run_id, &valid.check, lane).await?;
        let (transport, cutover, base, head, behavior, missing) = if lane == "graphql" {
            ("artifactTransport", "p117FullCutoverStatus","inputGeneration","acceptedGeneration","p117BehavioralGateStatus","p117MissingProofs")
        } else {
            ("artifact_transport", "p117_full_cutover_status","input_generation","accepted_generation","p117_behavioral_gate_status","p117_missing_proofs")
        };
        assert_eq!(readback[base],0,"{lane}");
        assert_eq!(readback[head],1,"{lane}");
        assert_eq!(readback[behavior],"not_run","{lane}");
        assert!(readback[missing].as_array().unwrap().iter().any(|id| id=="E1"));
        assert_eq!(readback[transport], "versioned_api");
        assert_eq!(
            readback[cutover], "hold",
            "declaration pass must not imply complete cutover"
        );
    }
    pool.close().await;
    Ok(())
}

#[cfg(test)]
mod pg_fixture {
    include!(concat!(env!("CARGO_MANIFEST_DIR"), "/../db/src/test_postgres.rs"));
}
