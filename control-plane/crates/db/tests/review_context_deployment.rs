//! Run this fixture under two final-target Rust configurations with
//! scripts/tests/review-context-deployment.sh.
#[path = "support/review_context_gate.rs"]
mod fixture;

use anyhow::Result;
use db::repos::review_context_admission as admission;

#[tokio::test]
#[ignore = "scripts/tests/review-context-deployment.sh builds and executes both configurations"]
async fn exercise_deployment() -> Result<()> {
    let path = std::env::var("CHAINWORKS_DEPLOYMENT_FIXTURE_DB")?;
    let pool = crate::pg_fixture::open(&format!("{path}")).await?;
    db::writer::register_shared_writer(
        &pool,
        std::sync::Arc::new(db::writer::DbWriter::new(pool.clone())),
    )
    .await?;
    let phase = std::env::var("CHAINWORKS_DEPLOYMENT_FIXTURE_PHASE")?;
    eprintln!(
        "phase={phase} final_debug_assertions={} source={} process_image={}",
        cfg!(debug_assertions),
        admission::compiled_source_fingerprint(),
        admission::executing_build_identity()?
    );
    if phase == "issue" {
        assert!(cfg!(debug_assertions));
        let now = chrono::Utc::now().to_rfc3339();
        let receipt = admission::GateAttestation {
            gate_daemon_build: Some(admission::NativeBuild::capture(cfg!(debug_assertions))?),
            schema_version: "review_context_gate_attestation_v1".into(),
            contract_version: admission::CONTRACT_VERSION,
            cutover_policy_revision: admission::CUTOVER_POLICY_REVISION.into(),
            gate: "review-context".into(),
            exit_code: 0,
            expected_revision: 0,
            source_revision: "a".repeat(40),
            source_tree_sha256: admission::compiled_source_fingerprint().into(),
            build_identity: admission::executing_build_identity()?.into(),
            gate_script_sha256: "b".repeat(64),
            stdout_sha256: "c".repeat(64),
            stderr_sha256: "d".repeat(64),
            started_at: now.clone(),
            completed_at: now,
            runtime_proof: vec![fixture::lane("files"), fixture::lane("versioned_api")],
        };
        admission::attest_gate_and_enable(&pool, 0, &receipt).await?;
        admission::check_admission(&pool, Some(1)).await?;
    } else {
        assert_eq!(cfg!(debug_assertions), phase == "packaged");
        let reference = admission::readback(&pool).await?.gate_attestation.unwrap();
        let receipt = admission::read_gate_attestation(&pool, &reference).await?;
        assert_eq!(
            receipt.source_tree_sha256,
            admission::compiled_source_fingerprint()
        );
        assert!(
            matches!(
                admission::check_admission(&pool, Some(1))
                    .await
                    .unwrap_err()
                    .downcast_ref(),
                Some(admission::AdmissionError::InvalidProof)
            ),
            "replacement process must require fresh enrollment proof"
        );
        admission::check_admission(&pool, None).await?;
        if phase == "packaged" {
            // The release packager re-signs the same linked program. Its old
            // enrollment is closed, but it can issue a new proof against the
            // gate's original, linker-signed build of the same program.
            let mut fresh = receipt;
            fresh.expected_revision = 1;
            fresh.build_identity = admission::executing_build_identity()?.into();
            admission::attest_gate_and_enable(&pool, 1, &fresh).await?;
            admission::check_admission(&pool, Some(1)).await?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod pg_fixture {
    include!(concat!(env!("CARGO_MANIFEST_DIR"), "/../db/src/test_postgres.rs"));
}
