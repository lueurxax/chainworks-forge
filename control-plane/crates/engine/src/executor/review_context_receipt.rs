//! Native receipts retain the same server-owned review snapshot as readback.
//! An immutable system publication carries its exact source edges; the copied
//! receipt body is never used by readers as an authority for source access.
use super::*;
use db::repos::{review_context, review_source_access, workflow_outputs};
use domain::review_context::SourceReference;
use serde_json::Value;

pub(super) async fn snapshot_for_run(
    pool: &SqlitePool,
    run: &domain::run::Run,
) -> Result<Option<Value>> {
    if !crate::command_handler::compile_run_plan_from_snapshot(run)?
        .is_some_and(|plan| crate::review_context_handoff::enabled(&plan))
    {
        return Ok(None);
    }
    let capture = Box::pin(review_context::capture(pool, run.id)).await?;
    Ok(Some(Box::pin(capture.freeze(pool)).await?))
}

/// Only engine-built snapshots establish provenance. A paged receipt binds the
/// same complete source set as its original projection inside the publication transaction.
pub(super) async fn receipt_sources(
    conn: &mut sqlx::SqliteConnection,
    run: RunId,
    receipt: &crate::release::DeliveryReceipt,
) -> Result<Vec<SourceReference>> {
    let snapshot = receipt
        .review_context
        .as_ref()
        .context("missing review context receipt snapshot")?;
    if snapshot["representation"] == "paged_json_v1" {
        let digest = snapshot["snapshot_sha256"]
            .as_str()
            .context("missing frozen snapshot digest")?;
        review_context::snapshot::frozen_sources(conn, run, digest).await
    } else {
        review_context::snapshot::snapshot_sources(run, snapshot)
    }
}

impl BackgroundExecutor {
    pub(super) async fn prepare_review_context_delivery_artifact(
        &self,
        run: &domain::run::Run,
        config: &DeliveryConfiguration,
        result: &ReleaseResult,
        title: &str,
        review_status: Option<&str>,
        stage_id: &str,
    ) -> Result<Option<Artifact>> {
        let path = frozen_projection_path(run)?;
        let existing =
            crate::workflow_records::latest(&self.pool, run.id, "delivery_receipt").await?;
        let (generation, content, hash) = if let Some(existing) = existing {
            let uri = receipt_uri(run.id, existing.generation);
            let indexed: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM artifacts WHERE run_id=? AND name='delivery_receipt' AND file_path=?)")
                .bind(run.id.to_string()).bind(&uri).fetch_one(&self.pool).await?;
            if indexed {
                return Ok(None);
            }
            serde_json::from_str::<crate::release::DeliveryReceipt>(&existing.content)?;
            (existing.generation, existing.content, existing.sha256)
        } else {
            anyhow::ensure!(
                !Path::new(&path).exists(),
                "unaccepted native receipt projection already exists"
            );
            let Some(receipt) = self
                .build_release_delivery_receipt(run, config, result, title, review_status)
                .await?
            else {
                return Ok(None);
            };
            let content = serde_json::to_string_pretty(&receipt)?;
            let hash = db::evidence_spool::sha256_hex(content.as_bytes());
            let stage: String = sqlx::query_scalar("SELECT id FROM stage_executions WHERE run_id=? AND (id=? OR stage_id=?) AND status NOT IN ('completed','failed','skipped') ORDER BY iteration DESC,attempt_number DESC,started_at DESC,rowid DESC LIMIT 1")
                .bind(run.id.to_string()).bind(stage_id).bind(stage_id).fetch_optional(&self.pool).await?
                .context("native receipt producer stage unavailable")?;
            let outputs = BTreeMap::from([("delivery_receipt".into(), content.clone())]);
            let key = format!("p113-native-delivery:{}", run.id);
            let mut tx =
                db::writer::begin_repository_transaction(&self.pool, "workflow_outputs.commit")
                    .await?;
            let sources = receipt_sources(&mut tx, run.id, &receipt).await?;
            let frontier: i64 = sqlx::query_scalar("SELECT COALESCE(MAX(generation),0) FROM workflow_output_generations WHERE run_id=?")
                .bind(run.id.to_string()).fetch_one(&mut **tx).await?;
            let req = workflow_outputs::CommitOutputs {
                run_id: run.id,
                stage_execution_id: &stage,
                agent_execution_id: None,
                expected_generation: frontier,
                idempotency_key: &key,
                inputs: &[],
                outputs: &outputs,
            };
            let generation = Box::pin(workflow_outputs::commit_tx(&mut tx, &req)).await?;
            Box::pin(review_source_access::record_system_delivery_sources_tx(
                &mut tx, run.id, generation, &sources,
            ))
            .await?;
            tx.commit().await?;
            (generation, content, hash)
        };
        write_projection(&path, &content)?;
        Ok(Some(Artifact {
            id: domain::ids::ArtifactId::new(),
            run_id: run.id,
            stage_id: stage_id.into(),
            agent_id: "system_delivery".into(),
            name: "delivery_receipt".into(),
            contract_id: "delivery_receipt".into(),
            format: ArtifactFormat::Json,
            file_path: receipt_uri(run.id, generation),
            checksum_sha256: Some(hash),
            size_bytes: Some(content.len() as i64),
            provider: "control_plane".into(),
            model: None,
            created_at: chrono::Utc::now(),
            is_pinned: false,
            report_kind: None,
            report_version: None,
            agent_execution_id: None,
        }))
    }
}

fn receipt_uri(run: RunId, generation: i64) -> String {
    format!("chainworks://runs/{run}/workflow-outputs/{generation}/delivery_receipt")
}

fn frozen_projection_path(run: &domain::run::Run) -> Result<String> {
    let plan = crate::command_handler::compile_run_plan_from_snapshot(run)?
        .context("native review context receipt requires its frozen workflow snapshot")?;
    anyhow::ensure!(
        crate::review_context_handoff::enabled(&plan),
        "native review context receipt requires the frozen v1 contract"
    );
    Ok(match plan.artifact_paths.get("delivery_receipt") {
        Some(template) => crate::orchestrator::resolve_path_template(
            template,
            &run.workspace_root,
            run.chainworks_meta_root.as_deref(),
        ),
        None => release_artifact_path(&run.artifact_root, "delivery_receipt"),
    })
}

fn write_projection(path: &str, content: &str) -> Result<()> {
    use std::io::Write;
    write_projection_with(path, content, |file, bytes| file.write_all(bytes))
}

pub(super) fn write_projection_with(
    path: &str,
    content: &str,
    write: impl FnOnce(&mut std::fs::File, &[u8]) -> std::io::Result<()>,
) -> Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    let target = Path::new(path);
    let parent = target
        .parent()
        .context("native receipt projection parent missing")?;
    if target.exists() {
        anyhow::ensure!(
            std::fs::read(path)? == content.as_bytes(),
            "native receipt projection integrity mismatch"
        );
        std::fs::File::open(parent)?.sync_all()?;
        return Ok(());
    }
    std::fs::create_dir_all(parent)?;
    let temporary = parent.join(format!(".delivery-receipt-{}.tmp", uuid::Uuid::new_v4()));
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&temporary)?;
    let result = (|| -> Result<()> {
        write(&mut file, content.as_bytes())?;
        file.sync_all()?;
        drop(file);
        // Match the evidence-spool no-replace protocol: only complete,
        // synced bytes gain the final name, with no overwrite race.
        match std::fs::hard_link(&temporary, target) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                anyhow::ensure!(
                    std::fs::read(target)? == content.as_bytes(),
                    "native receipt projection integrity mismatch"
                );
            }
            Err(error) => return Err(error.into()),
        }
        std::fs::File::open(parent)?.sync_all()?;
        Ok(())
    })();
    let _ = std::fs::remove_file(&temporary);
    result
}
