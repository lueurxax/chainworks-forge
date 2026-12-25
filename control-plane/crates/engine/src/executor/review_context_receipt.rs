//! Native receipts retain the same server-owned review snapshot as readback.
//! An immutable system publication carries its exact source edges; the copied
//! receipt body is never used by readers as an authority for source access.
use super::*;
use db::repos::{review_context, review_source_access, workflow_outputs};
use domain::review_context::SourceReference;
use serde_json::Value;

pub(super) async fn snapshot_for_run(
    pool: &PgPool,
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
pub(crate) async fn receipt_sources(
    conn: &mut sqlx::PgConnection,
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

/// Keep the server-built body outside the writer until the worker wins its
/// release CAS. An existing receipt is replayed only at its original identity.
pub(super) struct ReviewReceipt {
    run: RunId,
    stage_id: String,
    path: String,
    content: String,
    observed_generation: Option<i64>,
}

pub(super) enum ReleaseDelivery {
    File(Option<PreparedReleaseArtifact>),
    Review(ReviewReceipt),
}

impl ReleaseDelivery {
    /// The caller holds the winning settlement transaction and has not yet
    /// closed the producing stage. A rollback removes all three associations.
    pub(super) async fn insert_tx(
        &self,
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
        stage: domain::ids::StageExecutionId,
    ) -> Result<Option<Artifact>> {
        let artifact = match self {
            Self::File(file) => file.as_ref().map(|file| file.artifact.clone()),
            Self::Review(receipt) => Box::pin(receipt.accept_tx(tx, Some(stage))).await?,
        };
        if let Some(artifact) = &artifact {
            artifacts::insert_tx(tx, artifact).await?;
        }
        Ok(artifact)
    }

    pub(super) fn publish_file(&self) -> Result<()> {
        if let Self::File(Some(file)) = self {
            file.publish()?;
        }
        Ok(())
    }

    pub(super) fn project_after_commit(&self) {
        if let Self::Review(receipt) = self {
            if let Err(error) = write_projection(&receipt.path, &receipt.content) {
                // Publication is durable. Replaying a projection must never retry
                // the external operation or invalidate a completed work item.
                tracing::warn!(run_id = %receipt.run, %error, "Accepted delivery receipt awaits projection replay");
            }
        }
    }
}

impl ReviewReceipt {
    async fn accept_tx(
        &self,
        conn: &mut sqlx::PgConnection,
        stage: Option<domain::ids::StageExecutionId>,
    ) -> Result<Option<Artifact>> {
        let run = self.run;
        let hash = db::evidence_spool::sha256_hex(self.content.as_bytes());
        let frontier: i64 = sqlx::query_scalar(
            "SELECT COALESCE(MAX(generation),0) FROM workflow_output_generations WHERE run_id=$1",
        )
        .bind(run.to_string())
        .fetch_one(&mut *conn)
        .await?;
        let current =
            workflow_outputs::read_at_metadata_conn(conn, run, "delivery_receipt", frontier)
                .await?;
        anyhow::ensure!(
            current.as_ref().map(|record| record.generation) == self.observed_generation,
            "delivery receipt changed during preparation"
        );
        let generation = if let Some(existing) = current {
            anyhow::ensure!(
                existing.sha256 == hash,
                "delivery receipt changed on replay"
            );
            let system_owned: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM workflow_output_generations g
                    JOIN workflow_output_input_provenance p ON p.run_id=g.run_id AND p.generation=g.generation
                    WHERE g.run_id=$1 AND g.generation=$2 AND g.agent_execution_id IS NULL
                      AND g.idempotency_key=$3 AND p.name='@p113_system_delivery_receipt')"
            ).bind(run.to_string()).bind(existing.generation)
                .bind(format!("p113-native-delivery:{run}")).fetch_one(&mut *conn).await?;
            anyhow::ensure!(
                system_owned,
                "delivery receipt replay requires an accepted system snapshot"
            );
            let indexed: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM artifacts WHERE run_id=$1 AND name='delivery_receipt' AND file_path=$2)")
                .bind(run.to_string()).bind(receipt_uri(run, existing.generation)).fetch_one(&mut *conn).await?;
            if indexed {
                return Ok(None);
            }
            existing.generation
        } else {
            let stage = match stage {
                Some(id) => id.to_string(),
                None => sqlx::query_scalar::<_, String>("SELECT id FROM stage_executions WHERE run_id=$1 AND (id=$2 OR stage_id=$3) AND status NOT IN ('completed','failed','skipped') ORDER BY iteration DESC,attempt_number DESC,started_at DESC,id DESC LIMIT 1")
                    .bind(run.to_string()).bind(&self.stage_id).bind(&self.stage_id).fetch_optional(&mut *conn).await?
                    .context("native receipt producer stage unavailable")?,
            };
            let receipt = serde_json::from_str::<crate::release::DeliveryReceipt>(&self.content)?;
            let sources = receipt_sources(conn, run, &receipt).await?;
            let outputs = BTreeMap::from([("delivery_receipt".into(), self.content.clone())]);
            let key = format!("p113-native-delivery:{run}");
            let req = workflow_outputs::CommitOutputs {
                run_id: run,
                stage_execution_id: &stage,
                agent_execution_id: None,
                expected_generation: frontier,
                idempotency_key: &key,
                inputs: &[],
                outputs: &outputs,
            };
            let generation = Box::pin(workflow_outputs::commit_tx(conn, &req)).await?;
            Box::pin(review_source_access::record_system_delivery_sources_tx(
                conn, run, generation, &sources,
            ))
            .await?;
            generation
        };
        Ok(Some(Artifact {
            id: domain::ids::ArtifactId::new(),
            run_id: run,
            stage_id: self.stage_id.clone(),
            agent_id: "system_delivery".into(),
            name: "delivery_receipt".into(),
            contract_id: "delivery_receipt".into(),
            format: ArtifactFormat::Json,
            file_path: receipt_uri(run, generation),
            checksum_sha256: Some(hash),
            size_bytes: Some(self.content.len() as i64),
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

impl BackgroundExecutor {
    pub(super) async fn stage_release_delivery(
        &self,
        run: &domain::run::Run,
        config: &DeliveryConfiguration,
        result: &ReleaseResult,
        title: &str,
        stage_id: &str,
        provider: &str,
        model: Option<String>,
    ) -> Result<ReleaseDelivery> {
        if crate::command_handler::compile_run_plan_from_snapshot(run)?
            .is_some_and(|plan| crate::review_context_handoff::enabled(&plan))
        {
            return Ok(
                match Box::pin(
                    self.stage_review_receipt(run, config, result, title, None, stage_id),
                )
                .await?
                {
                    Some(receipt) => ReleaseDelivery::Review(receipt),
                    None => ReleaseDelivery::File(None),
                },
            );
        }
        Ok(ReleaseDelivery::File(
            Box::pin(self.prepare_file_delivery_receipt(
                run, config, result, title, None, stage_id, provider, model,
            ))
            .await?,
        ))
    }

    async fn stage_review_receipt(
        &self,
        run: &domain::run::Run,
        config: &DeliveryConfiguration,
        result: &ReleaseResult,
        title: &str,
        review_status: Option<&str>,
        stage_id: &str,
    ) -> Result<Option<ReviewReceipt>> {
        let path = frozen_projection_path(run)?;
        let existing =
            crate::workflow_records::latest(&self.pool, run.id, "delivery_receipt").await?;
        let (content, observed_generation) = if let Some(existing) = existing {
            serde_json::from_str::<crate::release::DeliveryReceipt>(&existing.content)?;
            (existing.content, Some(existing.generation))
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
            (serde_json::to_string_pretty(&receipt)?, None)
        };
        Ok(Some(ReviewReceipt {
            run: run.id,
            stage_id: stage_id.into(),
            path,
            content,
            observed_generation,
        }))
    }

    /// Standalone P113 publication still supports an interrupted artifact index.
    /// Even an indexed receipt may need its projection restored after a crash.
    pub(super) async fn prepare_review_context_delivery_artifact(
        &self,
        run: &domain::run::Run,
        config: &DeliveryConfiguration,
        result: &ReleaseResult,
        title: &str,
        review_status: Option<&str>,
        stage_id: &str,
    ) -> Result<Option<Artifact>> {
        let Some(receipt) = Box::pin(self.stage_review_receipt(
            run,
            config,
            result,
            title,
            review_status,
            stage_id,
        ))
        .await?
        else {
            return Ok(None);
        };
        let mut tx =
            db::writer::begin_repository_transaction(&self.pool, "workflow_outputs.commit").await?;
        let artifact = Box::pin(receipt.accept_tx(&mut tx, None)).await?;
        tx.commit().await?;
        write_projection(&receipt.path, &receipt.content)?;
        Ok(artifact)
    }
}

/// Terminal repair is limited to accepted, indexed system receipts. Never
/// synthesize a fresh snapshot or project an agent-provided JSON payload.
pub(super) async fn replay_file_projection(
    pool: &PgPool,
    run: &domain::run::Run,
    record: &workflow_outputs::OutputVersion,
) -> Result<()> {
    let owned: bool = sqlx::query_scalar(
        "SELECT EXISTS(
        SELECT 1 FROM workflow_output_generations g JOIN artifacts a ON a.run_id=g.run_id
        WHERE g.run_id=$1 AND g.generation=$2 AND g.agent_execution_id IS NULL
          AND g.idempotency_key=$3 AND a.name='delivery_receipt'
          AND a.file_path=$4 AND a.checksum_sha256=$5)",
    )
    .bind(run.id.to_string())
    .bind(record.generation)
    .bind(format!("p113-native-delivery:{}", run.id))
    .bind(receipt_uri(run.id, record.generation))
    .bind(&record.sha256)
    .fetch_one(pool)
    .await?;
    if owned {
        anyhow::ensure!(
            record.run_id == run.id
                && record.name == "delivery_receipt"
                && db::evidence_spool::sha256_hex(record.content.as_bytes()) == record.sha256,
            "delivery receipt replay integrity mismatch"
        );
        write_projection(&frozen_projection_path(run)?, &record.content)?;
    }
    Ok(())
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
