use super::*;
use domain::ids::RunId;
use serde_json::json;

#[path = "../../../db/tests/support/review_context_gate.rs"]
mod gate_fixture;
use gate_fixture::lane;

#[test]
fn review_context_empty_historical_shadow_is_readable_without_new_enrollment() {
    let mut lane = lane("versioned_api");
    let shadow = &mut lane.shadow_result;
    for projection in [&mut shadow.expected_projection, &mut shadow.actual_projection] {
        projection.as_object_mut().unwrap().remove("review_obligation_schema_version");
    }
    shadow.shadow_sha256.clear();
    shadow.shadow_sha256 = db::evidence_spool::sha256_hex(&serde_json::to_vec(shadow).unwrap());
    lane.shadow_sha256 = shadow.shadow_sha256.clone();
    lane.shadow_results = vec![shadow.clone()];
    lane.validate().unwrap();
    assert!(!lane.supports_current_obligations());
}

fn fake_command(scratch: &Scratch, script: &str) -> Command {
    let mut command = Command::new("/bin/sh");
    command.arg("-c").arg(script).env(
        "CHAINWORKS_REVIEW_CONTEXT_RUNTIME_REPORT",
        scratch.path.join("runtime"),
    );
    command
}

fn prepare_reports(scratch: &Scratch) -> Result<()> {
    std::fs::write(
        scratch.path.join("runtime/daemon.json"),
        serde_json::to_vec(&admission::NativeBuild::capture(cfg!(debug_assertions))?)?,
    )?;
    for transport in ["files", "versioned_api"] {
        std::fs::write(
            scratch
                .path
                .join("runtime")
                .join(format!("{transport}.json")),
            serde_json::to_vec(&lane(transport))?,
        )?;
    }
    Ok(())
}

async fn receipt(command: Command, scratch: &Scratch, revision: i64) -> Result<GateAttestation> {
    execute_attestation_gate(
        command,
        Duration::from_secs(5),
        scratch,
        revision,
        "a".repeat(40),
        admission::compiled_source_fingerprint().into(),
        "c".repeat(64),
    )
    .await
}

#[tokio::test]
async fn review_context_activation_accepts_only_process_success_and_bound_native_receipt(
) -> Result<()> {
    let pool = db::pool::create_pool("sqlite::memory:").await?;
    let scratch = Scratch::new()?;
    prepare_reports(&scratch)?;
    let proof = receipt(
        fake_command(&scratch, "printf 'actual process output'; exit 0"),
        &scratch,
        0,
    )
    .await?;
    let mut stale_build = proof.clone();
    stale_build.source_tree_sha256 = "f".repeat(64);
    assert!(
        admission::attest_gate_and_enable(&pool, 0, &stale_build)
            .await
            .is_err(),
        "another source/build must not authorize this executing binary"
    );
    let mut another_binary = proof.clone();
    another_binary.build_identity = "e".repeat(64);
    assert!(admission::attest_gate_and_enable(&pool, 0, &another_binary)
        .await
        .is_err());
    let state = admission::attest_gate_and_enable(&pool, 0, &proof).await?;
    assert!(state.enabled);
    assert!(state.proof_reference.is_none());
    let reference = state.gate_attestation.clone().unwrap();
    assert_eq!(
        admission::read_gate_attestation(&pool, &reference).await?,
        proof
    );
    admission::check_admission(&pool, Some(1)).await?;
    let workflows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM workflow_output_generations")
        .fetch_one(&pool)
        .await?;
    assert_eq!(
        workflows, 0,
        "native activation must not manufacture a workflow or stage"
    );
    assert!(
        sqlx::query("UPDATE review_context_gate_attestations SET receipt_json='{}'")
            .execute(&pool)
            .await
            .is_err()
    );
    let run = RunId::new();
    let idea = uuid::Uuid::new_v4().to_string();
    sqlx::query("INSERT INTO ideas(id,title,body,created_at) VALUES(?,'enrolled','test','now')")
        .bind(&idea)
        .execute(&pool)
        .await?;
    sqlx::query("INSERT INTO runs(id,idea_id,workflow_id,workflow_title,workspace_root,artifact_root,started_at) VALUES(?,?,'wf','wf','unused','unused','now')").bind(run.to_string()).bind(idea).execute(&pool).await?;
    let actual = json!({"review_obligation_schema_version":1,"obligations":[],"sources":[],"avg_score":8.7,"min_score":8.0,"blocker_count":1,"transition":"refine_proposal"});
    let mut tx = pool.begin().await?;
    admission::record_shadow_result_tx(&mut tx, run, "first-runtime-pass", &actual, &actual, true)
        .await?;
    tx.commit().await?;
    admission::check_admission(&pool, Some(1)).await?;
    let mut mismatch = actual.clone();
    mismatch["blocker_count"] = json!(0);
    let mut tx = pool.begin().await?;
    admission::record_shadow_result_tx(&mut tx, run, "next-runtime-pass", &actual, &mismatch, true)
        .await?;
    tx.commit().await?;
    assert!(!admission::readback(&pool).await?.enabled);
    assert!(admission::readback(&pool).await?.gate_attestation.is_none());
    assert!(admission::check_admission(&pool, Some(1)).await.is_err());
    assert_eq!(
        admission::read_gate_attestation(&pool, &reference).await?,
        proof
    );
    admission::disable_admission(&pool, "operator rollback").await?;
    assert!(admission::readback(&pool).await?.gate_attestation.is_none());
    assert!(admission::check_admission(&pool, Some(1)).await.is_err());
    Ok(())
}

#[tokio::test]
async fn review_context_activation_existing_other_build_proof_blocks_only_new_enrollment(
) -> Result<()> {
    let pool = db::pool::create_pool("sqlite::memory:").await?;
    let scratch = Scratch::new()?;
    prepare_reports(&scratch)?;
    let mut previous_build = receipt(fake_command(&scratch, "exit 0"), &scratch, 0).await?;
    // Pre-metadata receipt bytes carried the old role-only shadow.
    let lane = &mut previous_build.runtime_proof[0];
    let shadow = &mut lane.shadow_result;
    shadow.expected_projection["obligations"] = json!([{"item_id":"legacy-item","item_revision":1,"source_review_pass_id":shadow.review_pass_id,"required":true}]);
    shadow.actual_projection = shadow.expected_projection.clone();
    shadow.shadow_sha256.clear();
    shadow.shadow_sha256 = db::evidence_spool::sha256_hex(&serde_json::to_vec(shadow)?);
    lane.shadow_sha256 = shadow.shadow_sha256.clone();
    lane.shadow_results = vec![shadow.clone()];
    lane.validate()?;
    assert!(!lane.supports_current_obligations());
    previous_build.validate()?;
    assert!(
        matches!(
            admission::attest_gate_and_enable(&pool, 0, &previous_build)
                .await
                .unwrap_err()
                .downcast_ref(),
            Some(admission::AdmissionError::InvalidProof)
        ),
        "matching build cannot enroll using a role-only shadow"
    );
    // Historical records predate deployment-bound lane and candidate evidence.
    previous_build.gate_daemon_build = None;
    for lane in &mut previous_build.runtime_proof {
        lane.tested_build = None;
    }
    previous_build.build_identity = "e".repeat(64);
    let body = serde_json::to_string(&previous_build)?;
    let hash = db::evidence_spool::sha256_hex(body.as_bytes());
    let reference = admission::GateAttestationReference {
        attestation_id: "previous-executing-build".into(),
        receipt_sha256: hash.clone(),
        accepted_revision: 1,
    };
    // Simulate the immutable DB receipt written by the previous deployed build.
    sqlx::query("INSERT INTO review_context_gate_attestations(attestation_id,receipt_sha256,receipt_json,expected_revision,accepted_revision) VALUES(?,?,?,0,1)")
        .bind(&reference.attestation_id).bind(hash).bind(body).execute(&pool).await?;
    sqlx::query("UPDATE review_context_admission SET revision=1,enabled=1,gate_attestation_json=? WHERE singleton=1")
        .bind(serde_json::to_string(&reference)?).execute(&pool).await?;
    assert!(admission::check_admission(&pool, Some(1)).await.is_err());
    // Legacy/new-run-free operations and immutable audit readback remain available.
    admission::check_admission(&pool, None).await?;
    assert_eq!(
        admission::read_gate_attestation(&pool, &reference).await?,
        previous_build
    );
    assert_eq!(admission::readback(&pool).await?.revision, 1);
    Ok(())
}

#[tokio::test]
async fn review_context_activation_rejects_nonzero_missing_malformed_and_changed_revision(
) -> Result<()> {
    let pool = db::pool::create_pool("sqlite::memory:").await?;
    let scratch = Scratch::new()?;
    assert!(receipt(fake_command(&scratch, "exit 17"), &scratch, 0)
        .await
        .unwrap_err()
        .is::<ActivationError>());
    assert!(receipt(fake_command(&scratch, "exit 0"), &scratch, 0)
        .await
        .unwrap_err()
        .is::<ActivationError>());
    prepare_reports(&scratch)?;
    std::fs::write(
        scratch.path.join("runtime/files.json"),
        b"{\"status\":\"pass\"}",
    )?;
    assert!(receipt(fake_command(&scratch, "exit 0"), &scratch, 0)
        .await
        .is_err());
    prepare_reports(&scratch)?;
    let proof = receipt(fake_command(&scratch, "exit 0"), &scratch, 0).await?;
    admission::disable_admission(&pool, "concurrent close").await?;
    assert!(matches!(
        admission::attest_gate_and_enable(&pool, 0, &proof)
            .await
            .unwrap_err()
            .downcast_ref(),
        Some(admission::AdmissionError::RevisionConflict)
    ));
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM review_context_gate_attestations")
        .fetch_one(&pool)
        .await?;
    assert_eq!(
        count, 0,
        "CAS failure must atomically roll back receipt and enable"
    );
    assert!(!admission::readback(&pool).await?.enabled);
    Ok(())
}

#[tokio::test]
async fn review_context_activation_timeout_is_bounded_and_runtime_hash_tampering_fails(
) -> Result<()> {
    let scratch = Scratch::new()?;
    let error = run_gate(fake_command(&scratch, "sleep 5"), Duration::from_millis(25))
        .await
        .unwrap_err();
    assert!(matches!(
        error.downcast_ref(),
        Some(ActivationError::Timeout)
    ));
    prepare_reports(&scratch)?;
    let path = scratch.path.join("runtime/versioned_api.json");
    let mut proof: RuntimeLaneProof = serde_json::from_slice(&std::fs::read(&path)?)?;
    proof.shadow_result.actual_projection["blocker_count"] = json!(0);
    std::fs::write(path, serde_json::to_vec(&proof)?)?;
    assert!(runtime_proof(&scratch.path.join("runtime")).is_err());
    Ok(())
}

#[test]
fn review_context_activation_fingerprint_covers_sources_and_excludes_generated_caches() -> Result<()>
{
    let root = tempfile::tempdir()?;
    for path in [
        "control-plane/crates",
        "scripts",
        "examples",
        "docs/reference",
        "docs/evidence/rollout-contract/review-context",
    ] {
        std::fs::create_dir_all(root.path().join(path))?;
    }
    for path in [
        "control-plane/Cargo.toml",
        "control-plane/Cargo.lock",
        "control-plane/crates/source.rs",
    ] {
        std::fs::write(root.path().join(path), b"source")?;
    }
    let before = source_fingerprint(root.path())?;
    let retired_sidecar = root.path().join("docs/proposals/113/rollout-contract.json");
    std::fs::create_dir_all(retired_sidecar.parent().unwrap())?;
    std::fs::write(&retired_sidecar, b"retired declaration")?;
    let retired_proposal = root.path().join("docs/proposals/113-versioned-review-findings-and-agent-context.md");
    std::fs::write(&retired_proposal, b"retired proposal")?;
    assert_eq!(source_fingerprint(root.path())?, before);
    std::fs::remove_dir_all(root.path().join("docs/proposals"))?;
    assert_eq!(source_fingerprint(root.path())?, before);
    std::fs::create_dir(root.path().join("scripts/__pycache__"))?;
    std::fs::write(
        root.path().join("scripts/__pycache__/tool.pyc"),
        b"generated cache",
    )?;
    assert_eq!(source_fingerprint(root.path())?, before);
    let runtime = root.path().join("control-plane/crates/engine/.chainworks/runs/test");
    std::fs::create_dir_all(&runtime)?;
    for name in ["provider.rs", "agent.c", "local.h", "receipt.json"] {
        let path = runtime.join(name);
        for bytes in [b"generated".as_slice(), b"rewritten".as_slice()] {
            std::fs::write(&path, bytes)?;
            assert_eq!(source_fingerprint(root.path())?, before, "runtime file {name}");
        }
    }

    for name in [
        "control-plane/crates/source.rs",
        "control-plane/crates/native.c",
        "control-plane/crates/native.h",
        "control-plane/Cargo.toml",
        "docs/evidence/rollout-contract/review-context/rollout-contract.json",
        "docs/evidence/rollout-contract/review-context/operator-readback.fixture.json",
        "docs/evidence/rollout-contract/review-context/failure-cases.fixture.json",
        "scripts/future-helper",
        "control-plane/crates/.chainworks-fixtures/new.input",
        "control-plane/crates/real-file/.chainworks",
    ] {
        let path = root.path().join(name);
        std::fs::create_dir_all(path.parent().unwrap())?;
        std::fs::write(&path, b"original")?;
        let original = source_fingerprint(root.path())?;
        std::fs::write(&path, b"modified")?;
        assert_ne!(source_fingerprint(root.path())?, original, "source file {name}");
    }

    #[cfg(unix)]
    {
        let dir = root.path().join("scripts/link-fixture");
        std::fs::create_dir_all(&dir)?;
        std::os::unix::fs::symlink(&runtime, dir.join(".chainworks"))?;
        assert!(source_fingerprint(root.path()).is_err(), "a symlink cannot exempt source");
    }
    Ok(())
}

#[test]
fn validate_runtime_reports_from_environment() -> Result<()> {
    // The normal unit pass is provider-free. The canonical gate invokes this
    // exact test again after its REAL two-transport flow exported receipts.
    if std::env::var("CHAINWORKS_VALIDATE_RUNTIME_EXPORTS").as_deref() != Ok("1") {
        return Ok(());
    }
    let directory = std::env::var_os("CHAINWORKS_REVIEW_CONTEXT_RUNTIME_REPORT")
        .ok_or(ActivationError::RuntimeProof)?;
    let proof = runtime_proof(Path::new(&directory))?;
    assert_eq!(proof.1.len(), 2);
    Ok(())
}

#[tokio::test]
async fn review_context_activation_rejects_runtime_report_without_tested_build() -> Result<()> {
    let scratch = Scratch::new()?;
    prepare_reports(&scratch)?;
    let path = scratch.path.join("runtime/files.json");
    let mut exported: serde_json::Value = serde_json::from_slice(&std::fs::read(&path)?)?;
    exported.as_object_mut().unwrap().remove("tested_build");
    std::fs::write(path, serde_json::to_vec(&exported)?)?;
    assert!(
        receipt(fake_command(&scratch, "exit 0"), &scratch, 0)
            .await
            .is_err(),
        "native lane exported no identity for the code that performed this test"
    );
    Ok(())
}
