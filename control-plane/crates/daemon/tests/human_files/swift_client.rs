//! One pending strict gate for the Swift client's restart test. The gate keeps
//! PostgreSQL alive while the app talks to this store through a real daemon.
#[path = "../../../engine/tests/support/p116.rs"]
mod fixture;
use anyhow::{Context, Result};
use domain::artifact::{Artifact, ArtifactFormat};
use fixture::{APPROVAL, RUN};
use std::{fs, path::Path};

const PREVIEW: &str = "00000000-0000-4000-8000-000000000116";
const PREVIEW_TEXT: &str = "Accepted score_lift_backlog\n";

#[tokio::test]
#[ignore = "exports a store for the proposal-116 Swift client test"]
async fn p116_export_swift_client_store() -> Result<()> {
    let root = std::env::var_os("CHAINWORKS_P116_SWIFT_FIXTURE")
        .context("the proposal-116 gate names the export directory")?;
    let root = Path::new(&root).canonicalize()?;
    let pool = fixture::stored_fixture(&root, true).await?;
    // The preview reads an accepted workflow output, not a separate file.
    db::repos::artifacts::insert(&pool, &Artifact {
        id: PREVIEW.parse()?,
        run_id: RUN.parse()?,
        stage_id: "review".into(),
        agent_id: "fixture-reviewer".into(),
        name: "score_lift_backlog".into(),
        contract_id: "fixture_contextual_evidence_v1".into(),
        format: ArtifactFormat::Markdown,
        file_path: format!("chainworks://runs/{RUN}/workflow-outputs/1/score_lift_backlog"),
        checksum_sha256: None,
        size_bytes: Some(PREVIEW_TEXT.len() as i64),
        provider: "fixture".into(),
        model: None,
        created_at: chrono::Utc::now(),
        is_pinned: false,
        report_kind: None,
        report_version: None,
        agent_execution_id: None,
    })
    .await?;
    let context = db::repos::human_presentations::approvals::refresh_approval(&pool, APPROVAL)
        .await?
        .context("the strict request must be ready")?;
    db::repos::projections::upsert_artifact_index_entry(&pool, RUN.parse()?).await?;
    db::repos::projections::rebuild_approval_inbox(&pool, RUN.parse()?).await?;
    // Writes isolated-postgres.json and the daemon's own support directory.
    let (observer, _) = crate::pg_fixture::daemon(&root, Some(&pool)).await?;
    observer.close().await;
    fs::write(
        root.join("context.json"),
        serde_json::json!({
            "approvalID": APPROVAL, "runID": RUN, "requestVersion": context.request_version,
            "bundleSHA256": context.bundle_sha256, "materialVersionID": context.version_id,
            "previewArtifactID": PREVIEW, "previewText": PREVIEW_TEXT,
        })
        .to_string(),
    )?;
    let examples = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../examples");
    let copied = std::process::Command::new("/bin/cp").arg("-R")
        .args([examples.join("agents"), examples.join("steward"), root.clone()]).status()?;
    anyhow::ensure!(copied.success(), "the example catalog was not copied");
    fs::copy(
        crate::historical::command(&root).get_program(),
        root.join("chainworks-forge-daemon"),
    )?;
    Ok(())
}
