//! Admission of actual private provider files into the retained revision path.
use std::{collections::BTreeMap, path::PathBuf};

use anyhow::{ensure, Context, Result};
use domain::{discovery::{ExpectedOutputSpec, PrePromptExpectedOutputMetadata, StdDiscoveryFilesystem}, ids::RunId};
use sqlx::PgPool;

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct FileReceipt {
    mode: String,
    output_name: String,
    path: String,
    sha256: String,
    size_bytes: u64,
}

#[cfg(feature = "p114-crash-proof")]
pub(crate) async fn crash_checkpoint(point: &str, run: RunId) -> Result<()> {
    if std::env::var("CHAINWORKS_P114_CRASH_PROOF_POINT").ok().as_deref() != Some(point) {
        return Ok(());
    }
    let root = PathBuf::from(std::env::var_os("CHAINWORKS_P114_CRASH_PROOF_DIRECTORY")
        .context("missing P114 owned crash-proof directory")?).canonicalize()?;
    crate::parity_control::write_atomic_json(&root.join("checkpoint.json"),
        &serde_json::json!({"point":point,"run_id":run}))?;
    std::fs::File::open(root)?.sync_all()?;
    std::future::pending::<()>().await;
    Ok(())
}

pub(crate) fn output_directive(paths: &BTreeMap<String, PathBuf>, provider: &str) -> Result<String> {
    if provider == "ollama_text" {
        return Ok(format!("This attempt uses a bounded text-only model transport. Return all three complete UTF-8 output contents in a JSON object under CHAINWORKS_OUTPUT with exactly these logical output names: {}. Return the complete contents, not file paths, direct_file_ref receipts or placeholders. The confined transport writes only the engine-granted private output descriptors; no shell or file tool exists.", serde_json::to_string(&paths.keys().collect::<Vec<_>>())?));
    }
    let outputs = paths.iter().map(|(name, path)| (name.clone(), serde_json::json!({
        "mode":"direct_file_ref", "output_name":name, "path":path,
        "sha256":"<SHA-256 of the complete file bytes>", "size_bytes":"<integer byte count>",
    }))).collect::<serde_json::Map<_,_>>();
    Ok(format!("This attempt uses private file output transport. Write the three complete UTF-8 outputs to these exact pre-created files: {}. This file binding overrides any inline-output transport instruction. In the final assistant message return this JSON object with the actual SHA-256 and integer byte counts for all three files: {}. Return references only; accepted publication is owned by Forge.",
        serde_json::to_string(paths)?, serde_json::to_string(&serde_json::json!({"CHAINWORKS_OUTPUT":outputs}))?))
}

pub(crate) async fn defer_advance(pool: &PgPool, item: &str) -> Result<()> {
    let mut tx = db::writer::begin_registered_immediate_transaction(
        pool, db::writer::class_a_operation("p114.file_export_defer",
            db::write_class::WriteLane::CriticalBarrier, item), "p114.file_export_defer",
    ).await?;
    sqlx::query("UPDATE work_items SET status='pending',started_at=NULL,
        scheduled_at=$1,last_error='p114_file_export_pending'
        WHERE id=$2 AND kind='advance_run' AND status='running'")
        .bind((chrono::Utc::now()+chrono::Duration::seconds(1)).to_rfc3339())
        .bind(item).execute(&mut **tx).await?;
    tx.commit().await
}

pub(crate) async fn capture_candidate(
    pool: &PgPool,
    run: RunId,
    stage: &str,
    execution: &str,
    generation: i64,
    inputs: &[String],
    paths: &BTreeMap<String, PathBuf>,
    expected: &[ExpectedOutputSpec],
    returned: &[acp::DiscoveredArtifact],
    baselines: &[PrePromptExpectedOutputMetadata],
) -> Result<crate::workflow_records::Candidate> {
    ensure!(crate::proposal_process::allows_current_file_capture(pool, run, stage, execution).await?,
        "p114_private_files_require_provider_reconciliation");
    ensure!(expected.len() == paths.len() && returned.len() == paths.len(),
        "p114_private_output_incomplete");
    let mut verified = BTreeMap::new();
    for spec in expected {
        let mut parts = returned.iter().filter(|part| part.name == spec.output_name);
        let part = parts.next().context("p114_private_output_incomplete")?;
        ensure!(parts.next().is_none(), "p114_private_output_duplicate");
        let receipt: FileReceipt = serde_json::from_slice(&part.content)
            .context("p114_private_output_reference_rejected")?;
        ensure!(receipt.mode == "direct_file_ref" && receipt.output_name == spec.output_name
            && receipt.path == spec.target_path && receipt.sha256.len() == 64
            && receipt.sha256.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
            && receipt.size_bytes > 0 && receipt.size_bytes <= spec.max_bytes,
            "p114_private_output_reference_rejected");
        let (_, _, _, _, bytes, _, _) = crate::executor::read_direct_file_ref_output(
            spec, part, baselines, &StdDiscoveryFilesystem,
        ).map_err(|reason| anyhow::anyhow!("p114_private_output_reference_rejected: {reason}"))?;
        ensure!(receipt.size_bytes == bytes.len() as u64
            && receipt.sha256 == db::evidence_spool::sha256_hex(&bytes),
            "p114_private_output_reference_rejected");
        ensure!(verified.insert(spec.output_name.clone(), String::from_utf8(bytes)?).is_none(),
            "p114_private_output_duplicate");
    }
    let captured = crate::workflow_bundle::capture_private_attempt(paths)?;
    ensure!(captured == verified, "p114_private_output_changed_after_reference_check");
    let key = format!("p114-file:{execution}");
    db::repos::workflow_outputs::submit(pool, &db::repos::workflow_outputs::CommitOutputs {
        run_id: run, stage_execution_id: stage, agent_execution_id: Some(execution),
        expected_generation: generation, idempotency_key: &key, inputs, outputs: &captured,
    }).await?;
    Ok(crate::workflow_records::Candidate { key, outputs: captured })
}
