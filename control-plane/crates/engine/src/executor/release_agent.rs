use super::{sha256_hex, BackgroundExecutor};
use crate::release::{
    connect::ConnectPublishService,
    coordinator::ReleaseResult,
    git::{GitPushReceipt, GitReleaseService, ReleaseManifest},
};
use crate::side_effects::{DurableEffectCoordinator, ExecutorLease};
use anyhow::Result;
use db::repos::{
    agent_execution_runtime_facts, agent_executions, artifacts, ideas, projections, stages,
    work_items,
};
use domain::agent::{AgentOutputSettlement, AgentStatus};
use domain::artifact::Artifact;
use domain::error_sanitizer::sanitize_error_for_storage;
use domain::events::DomainEvent;
use domain::ids::{AgentExecutionId, RunId, StageExecutionId};
use domain::run::DeliveryConfiguration;
use domain::side_effect::{EffectKind, PrepareEffectIntent};
use domain::stage::{StageSettlementKind, StageStatus};
use tracing::info;

struct ReleaseStep {
    kind: EffectKind,
    success_operation: &'static str,
    failure_operation: &'static str,
}

const GIT_COMMIT: ReleaseStep = ReleaseStep {
    kind: EffectKind::GitCommit,
    success_operation: "executor.release_git_commit_success",
    failure_operation: "executor.release_git_commit_failure",
};
const GIT_PUSH: ReleaseStep = ReleaseStep {
    kind: EffectKind::GitPush,
    success_operation: "executor.release_git_push_success",
    failure_operation: "executor.release_git_push_failure",
};
const BUILD_ARCHIVE: ReleaseStep = ReleaseStep {
    kind: EffectKind::BuildArchive,
    success_operation: "executor.release_build_archive_success",
    failure_operation: "executor.release_build_archive_failure",
};
const CONNECT_UPLOAD: ReleaseStep = ReleaseStep {
    kind: EffectKind::ConnectUpload,
    success_operation: "executor.release_connect_upload_success",
    failure_operation: "executor.release_connect_upload_failure",
};

struct LeasedReleaseStep {
    step: ReleaseStep,
    lease: ExecutorLease,
    evidence_root: String,
}

struct ReleaseExecution<'a> {
    executor: &'a BackgroundExecutor,
    coordinator: &'a DurableEffectCoordinator,
    run: &'a domain::run::Run,
    run_id: RunId,
    stage_execution_id: StageExecutionId,
    agent_execution_id: AgentExecutionId,
    stage_id: &'a str,
    agent_id: &'a str,
    provider: &'a str,
    model: Option<&'a str>,
    config: &'a DeliveryConfiguration,
    idea_title: &'a str,
    started_at: chrono::DateTime<chrono::Utc>,
}

impl ReleaseExecution<'_> {
    async fn prepare(
        &self,
        step: ReleaseStep,
        target_key: String,
        fingerprint_fields: &[(&str, &str)],
    ) -> Result<LeasedReleaseStep> {
        let kind = step.kind.to_string();
        let idempotency_key = derive_p078_idempotency_key(
            &kind,
            self.run_id,
            self.stage_execution_id,
            Some(self.agent_execution_id),
            &target_key,
            1,
        );
        let fingerprint = derive_p078_request_fingerprint(&kind, fingerprint_fields);
        let evidence_root = self.executor.p078_side_effect_evidence_root(
            self.run,
            self.stage_execution_id,
            self.agent_id,
            &step.kind,
            &idempotency_key,
        )?;
        let expected =
            self.executor
                .p078_expected_evidence_json(&step.kind, &target_key, &evidence_root)?;
        let intent = PrepareEffectIntent {
            run_id: self.run_id,
            stage_execution_id: self.stage_execution_id,
            agent_execution_id: Some(self.agent_execution_id),
            effect_kind: step.kind.clone(),
            target_key,
            idempotency_key,
            idempotency_key_version: 1,
            request_fingerprint: fingerprint,
            request_fingerprint_version: 1,
            expected_evidence_json: Some(expected),
            evidence_root: Some(evidence_root.clone()),
            deadline_at: Some(
                chrono::Utc::now() + chrono::Duration::seconds(step.kind.deadline_seconds()),
            ),
        };
        let lease = self.coordinator.prepare_and_lease(intent).await?;
        if !self.coordinator.mark_write_started(&lease).await? {
            anyhow::bail!("side_effect_cas_lost: mark_write_started CAS missed for effect {}; release adapter not invoked", lease.effect_id);
        }
        Ok(LeasedReleaseStep {
            step,
            lease,
            evidence_root,
        })
    }

    async fn begin_transaction(
        &self,
        operation: &'static str,
        lease: &ExecutorLease,
    ) -> Result<db::writer::QueuedTransaction> {
        self.executor
            .begin_executor_transaction(
                operation,
                format!(
                    "{operation}:{}:{}",
                    self.stage_execution_id, lease.effect_id
                ),
            )
            .await
    }

    fn artifact_created(&self, artifact: &Artifact) {
        let _ = self.executor.events.send(DomainEvent::ArtifactCreated {
            run_id: self.run_id,
            artifact_id: artifact.id,
        });
    }

    fn runtime_status(&self, event_kind: &str) {
        let _ = self
            .executor
            .events
            .send(DomainEvent::RuntimeStatusChanged {
                run_id: self.run_id,
                stage_id: self.stage_id.to_owned(),
                agent_id: self.agent_id.to_owned(),
                provider: self.provider.to_owned(),
                event_kind: event_kind.to_owned(),
            });
    }

    fn stage_status(&self, status: StageStatus) {
        let _ = self.executor.events.send(DomainEvent::StageStatusChanged {
            run_id: self.run_id,
            stage_execution_id: self.stage_execution_id,
            status,
        });
    }

    fn artifact(&self, name: &str, payload: &impl serde::Serialize) -> Result<Artifact> {
        self.executor.prepare_release_json_artifact(
            self.run,
            self.stage_id,
            self.agent_id,
            self.provider,
            self.model.map(str::to_owned),
            name,
            payload,
        )
    }

    async fn delivery_receipt(&self, result: &ReleaseResult) -> Result<Option<Artifact>> {
        self.executor
            .prepare_delivery_receipt_artifact_if_absent(
                self.run,
                self.config,
                result,
                self.idea_title,
                None,
                self.stage_id,
                self.provider,
                self.model.map(str::to_owned),
            )
            .await
    }

    async fn succeed(
        &self,
        effect: &LeasedReleaseStep,
        artifact: &Artifact,
        delivery: Option<&Artifact>,
    ) -> Result<()> {
        let lease = &effect.lease;
        let kind = &effect.step.kind;
        let evidence = self
            .executor
            .write_p078_side_effect_evidence_manifest(
                self.run,
                self.stage_execution_id,
                self.stage_id,
                self.agent_id,
                &effect.evidence_root,
                kind,
                &artifact.file_path,
                "settled",
            )
            .await?;
        // Git push completes the agent. The final upload also settles the stage.
        let finishes_agent = matches!(kind, EffectKind::GitPush | EffectKind::ConnectUpload);
        let finishes_stage = *kind == EffectKind::ConnectUpload;
        let advance = finishes_agent
            .then(|| self.executor.build_advance_run_work_item(self.run_id))
            .transpose()?;
        let mut tx = self
            .begin_transaction(effect.step.success_operation, lease)
            .await?;
        artifacts::insert_tx(&mut tx, artifact).await?;
        if let Some(delivery) = delivery {
            artifacts::insert_tx(&mut tx, delivery).await?;
        }
        let settlement = db::repos::side_effects::ExecutorSettleCasParams {
            effect_id: &lease.effect_id,
            owner_instance_id: &lease.owner_instance_id,
            settlement_attempt_id: &lease.attempt_id,
            observed_lease_renewed_at: lease.lease_renewed_at,
            new_status: domain::side_effect::SideEffectStatus::Settled,
            observed_evidence_summary_json: Some(&evidence),
            settlement_txn_id: &uuid::Uuid::new_v4().to_string(),
            last_error_kind: None,
            last_error: None,
            now: if finishes_agent {
                self.started_at
            } else {
                chrono::Utc::now()
            },
            settlement_source: "executor",
            receipt_artifact_id: Some(&artifact.id.to_string()),
            decision_json: None,
            decision_json_hash: None,
            disposition_id: None,
        };
        if let Some(advance) = advance {
            agent_executions::update_completed_tx(
                &mut tx,
                self.agent_execution_id,
                AgentStatus::Completed,
                self.started_at,
            )
            .await?;
            BackgroundExecutor::mark_release_agent_outputs_valid_tx(
                &mut tx,
                self.agent_execution_id,
                self.started_at,
            )
            .await?;
            if finishes_stage {
                stages::settle_tx(
                    &mut tx,
                    self.stage_execution_id,
                    StageSettlementKind::Completed,
                    self.started_at,
                )
                .await?;
            }
            work_items::enqueue_tx(&mut tx, &advance).await?;
        }
        db::repos::side_effects::executor_settle_cas_tx(&mut tx, &settlement).await?;
        tx.commit().await?;
        self.artifact_created(artifact);
        if let Some(delivery) = delivery {
            self.artifact_created(delivery);
        }
        if finishes_agent {
            self.runtime_status("session_completed");
        }
        if finishes_stage {
            self.stage_status(StageStatus::Completed);
        }
        projections::rebuild_all_for_run(&self.executor.pool, self.run_id).await
    }

    async fn fail(
        &self,
        effect: &LeasedReleaseStep,
        error: &str,
        result: &ReleaseResult,
    ) -> Result<()> {
        let delivery = self.delivery_receipt(result).await?;
        let lease = &effect.lease;
        let mut tx = self
            .begin_transaction(effect.step.failure_operation, lease)
            .await?;
        if let Some(artifact) = &delivery {
            artifacts::insert_tx(&mut tx, artifact).await?;
        }
        let failure = db::repos::side_effects::ExecutorFailCasParams {
            effect_id: &lease.effect_id,
            owner_instance_id: &lease.owner_instance_id,
            attempt_id: &lease.attempt_id,
            observed_lease_renewed_at: lease.lease_renewed_at,
            last_error_kind: &format!("{}_failed", effect.step.kind),
            last_error: error,
            now: if effect.step.kind == EffectKind::GitCommit {
                chrono::Utc::now()
            } else {
                self.started_at
            },
        };
        agent_executions::update_completed_tx(
            &mut tx,
            self.agent_execution_id,
            AgentStatus::Failed,
            self.started_at,
        )
        .await?;
        stages::settle_tx(
            &mut tx,
            self.stage_execution_id,
            StageSettlementKind::Failed,
            self.started_at,
        )
        .await?;
        db::repos::side_effects::executor_fail_cas_tx(&mut tx, &failure).await?;
        tx.commit().await?;
        if let Some(artifact) = &delivery {
            self.artifact_created(artifact);
            info!(run_id = %self.run_id, receipt_path = %artifact.file_path, "delivery receipt persisted");
        }
        self.runtime_status("session_failed");
        self.stage_status(StageStatus::Failed);
        projections::rebuild_all_for_run(&self.executor.pool, self.run_id).await
    }
}

impl BackgroundExecutor {
    async fn mark_release_agent_outputs_valid_tx(
        tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
        agent_exec_id: domain::ids::AgentExecutionId,
        now: chrono::DateTime<chrono::Utc>,
    ) -> Result<()> {
        let updated = sqlx::query(
            r#"UPDATE agent_execution_runtime_facts
               SET output_settlement = ?1,
                   valid_required_outputs = 1,
                   updated_at = ?2
               WHERE agent_execution_id = ?3"#,
        )
        .bind(AgentOutputSettlement::ValidOutputsFromCompletedExecution.to_string())
        .bind(now.to_rfc3339())
        .bind(agent_exec_id.to_string())
        .execute(&mut **tx)
        .await?
        .rows_affected();
        if updated == 0 {
            let mut facts =
                domain::agent::AgentExecutionRuntimeFacts::defaults_for(agent_exec_id, now);
            facts.output_settlement = AgentOutputSettlement::ValidOutputsFromCompletedExecution;
            facts.valid_required_outputs = true;
            agent_execution_runtime_facts::upsert_tx(tx, &facts).await?;
        }
        Ok(())
    }

    pub(super) async fn process_release_agent(
        &self,
        run_id: RunId,
        run: domain::run::Run,
        stage_id: String,
        stage_execution_id: domain::ids::StageExecutionId,
        agent_exec_id: domain::ids::AgentExecutionId,
        agent_id: String,
        provider: String,
        model: Option<String>,
    ) -> Result<()> {
        let now = chrono::Utc::now();
        let mut delivery_config = match self.load_delivery_configuration(&run).await {
            Ok(config) => config,
            Err(error) => {
                self.fail_release_agent_precondition(
                    run_id,
                    stage_execution_id,
                    agent_exec_id,
                    &stage_id,
                    &agent_id,
                    &provider,
                    now,
                )
                .await?;
                return Err(error);
            }
        };
        if let Some(run_target_branch) = run
            .target_branch
            .as_deref()
            .map(str::trim)
            .filter(|branch| !branch.is_empty())
        {
            if delivery_config.target_branch != run_target_branch {
                info!(
                    run_id = %run_id,
                    run_target_branch = %run_target_branch,
                    delivery_target_branch = %delivery_config.target_branch,
                    "Release target branch resolved from provisioned run worktree"
                );
            }
            delivery_config.target_branch = run_target_branch.to_string();
        }
        let worktree_root = match run.worktree_root.clone() {
            Some(root) => root,
            None => {
                let error = anyhow::anyhow!(
                    "Release agent requires a provisioned worktree but none is available."
                );
                self.fail_release_agent_precondition(
                    run_id,
                    stage_execution_id,
                    agent_exec_id,
                    &stage_id,
                    &agent_id,
                    &provider,
                    now,
                )
                .await?;
                return Err(error);
            }
        };
        let idea_title = ideas::find_by_id(&self.pool, run.idea_id)
            .await?
            .map(|idea| idea.title)
            .unwrap_or_else(|| "Unknown".to_string());

        let coordinator =
            DurableEffectCoordinator::new(self.pool.clone(), uuid::Uuid::new_v4().to_string());

        let release = ReleaseExecution {
            executor: self,
            coordinator: &coordinator,
            run: &run,
            run_id,
            stage_execution_id,
            agent_execution_id: agent_exec_id,
            stage_id: &stage_id,
            agent_id: &agent_id,
            provider: &provider,
            model: model.as_deref(),
            config: &delivery_config,
            idea_title: &idea_title,
            started_at: now,
        };
        release.runtime_status("session_started");

        if agent_id == "commit_and_push_to_github" {
            let commit_message = format!("[{}] {} :: {}", run_id, idea_title, stage_id);
            let git_service = GitReleaseService;
            let commit_target_key = format!("git_commit://{}:{}", run_id, stage_execution_id);
            let mut commit = release
                .prepare(
                    GIT_COMMIT,
                    commit_target_key,
                    &[
                        ("target_branch", delivery_config.target_branch.as_str()),
                        ("commit_message", commit_message.as_str()),
                        ("worktree_root", worktree_root.as_str()),
                    ],
                )
                .await?;

            let commit_manifest = match coordinator
                .run_with_lease_renewal(
                    &mut commit.lease,
                    &commit.step.kind,
                    git_service.commit_changes(
                        &worktree_root,
                        &delivery_config.target_branch,
                        &commit_message,
                    ),
                )
                .await
            {
                Ok(manifest) => {
                    let manifest_artifact = release.artifact("release_manifest", &manifest)?;
                    let manifest_path = &manifest_artifact.file_path;
                    release.succeed(&commit, &manifest_artifact, None).await?;
                    info!(
                        run_id = %run_id,
                        stage_id = %stage_id,
                        artifact_path = %manifest_path,
                        "Release git_commit step completed"
                    );
                    manifest
                }
                Err(error) => {
                    let error_str = sanitize_release_error(&error.to_string());
                    let release_result = ReleaseResult {
                        git_manifest: None,
                        git_receipt: None,
                        bundle_manifest: None,
                        upload_receipt: None,
                        succeeded: false,
                        failure_stage: Some("git_commit".to_string()),
                        failure_reason: Some(error_str.clone()),
                    };
                    release.fail(&commit, &error_str, &release_result).await?;
                    info!(
                        run_id = %run_id,
                        stage_id = %stage_id,
                        error = %error,
                        "Release git_commit step failed"
                    );
                    return Err(error);
                }
            };

            let push_target_key = format!("refs/heads/{}", delivery_config.target_branch);
            let mut push = release
                .prepare(
                    GIT_PUSH,
                    push_target_key,
                    &[
                        ("target_branch", delivery_config.target_branch.as_str()),
                        ("commit_sha", commit_manifest.commit_sha.as_str()),
                        ("worktree_root", worktree_root.as_str()),
                    ],
                )
                .await?;

            match coordinator
                .run_with_lease_renewal(
                    &mut push.lease,
                    &push.step.kind,
                    git_service.push_commit(&worktree_root, &delivery_config.target_branch),
                )
                .await
            {
                Ok(receipt) => {
                    let receipt_artifact = release.artifact("git_push_receipt", &receipt)?;
                    let receipt_path = &receipt_artifact.file_path;
                    release.succeed(&push, &receipt_artifact, None).await?;
                    info!(
                        run_id = %run_id,
                        stage_id = %stage_id,
                        receipt_path = %receipt_path,
                        status = "completed",
                        "Release git_push step completed"
                    );
                    return Ok(());
                }
                Err(error) => {
                    let error_str = sanitize_release_error(&error.to_string());
                    let release_result = ReleaseResult {
                        git_manifest: Some(commit_manifest),
                        git_receipt: None,
                        bundle_manifest: None,
                        upload_receipt: None,
                        succeeded: false,
                        failure_stage: Some("git_push".to_string()),
                        failure_reason: Some(error_str.clone()),
                    };
                    release.fail(&push, &error_str, &release_result).await?;
                    info!(
                        run_id = %run_id,
                        stage_id = %stage_id,
                        error = %error,
                        "Release git step failed"
                    );
                    return Err(error);
                }
            }
        } else {
            let git_receipt: GitPushReceipt = self
                .load_release_artifact(run_id, "git_push_receipt")
                .await?;
            let release_manifest: ReleaseManifest = self
                .load_release_artifact(run_id, "release_manifest")
                .await?;
            let publish_service = ConnectPublishService;
            let build_target_key = format!("build_archive://{}:{}", run_id, stage_execution_id);
            let mut build = release
                .prepare(
                    BUILD_ARCHIVE,
                    build_target_key,
                    &[
                        ("commit_sha", git_receipt.commit_sha.as_str()),
                        ("worktree_root", worktree_root.as_str()),
                        ("target_branch", delivery_config.target_branch.as_str()),
                    ],
                )
                .await?;

            let bundle_manifest = match coordinator
                .run_with_lease_renewal(
                    &mut build.lease,
                    &build.step.kind,
                    publish_service.build_archive(
                        &worktree_root,
                        &git_receipt,
                        &release_manifest,
                        &delivery_config,
                    ),
                )
                .await
            {
                Ok(bundle_manifest) => {
                    let bundle_artifact =
                        release.artifact("release_bundle_manifest", &bundle_manifest)?;
                    let bundle_path = &bundle_artifact.file_path;
                    release.succeed(&build, &bundle_artifact, None).await?;
                    info!(
                        run_id = %run_id,
                        stage_id = %stage_id,
                        bundle_path = %bundle_path,
                        "Release build_archive step completed"
                    );
                    bundle_manifest
                }
                Err(error) => {
                    let error_str = sanitize_release_error(&error.to_string());
                    let release_result = ReleaseResult {
                        git_manifest: Some(release_manifest.clone()),
                        git_receipt: Some(git_receipt.clone()),
                        bundle_manifest: None,
                        upload_receipt: None,
                        succeeded: false,
                        failure_stage: Some("build_archive".to_string()),
                        failure_reason: Some(error_str.clone()),
                    };
                    release.fail(&build, &error_str, &release_result).await?;
                    info!(
                        run_id = %run_id,
                        stage_id = %stage_id,
                        error = %error,
                        "Release build_archive step failed"
                    );
                    return Err(error);
                }
            };

            let connect_target_key = format!(
                "connect://{}:{}:{}",
                delivery_config.release_mode.as_deref().unwrap_or(""),
                delivery_config.release_target_id.as_deref().unwrap_or(""),
                bundle_manifest.checksum_sha256
            );
            let mut connect = release
                .prepare(
                    CONNECT_UPLOAD,
                    connect_target_key,
                    &[
                        ("commit_sha", git_receipt.commit_sha.as_str()),
                        ("bundle_checksum", bundle_manifest.checksum_sha256.as_str()),
                        (
                            "release_mode",
                            delivery_config.release_mode.as_deref().unwrap_or(""),
                        ),
                        (
                            "release_target_id",
                            delivery_config.release_target_id.as_deref().unwrap_or(""),
                        ),
                    ],
                )
                .await?;

            match coordinator
                .run_with_lease_renewal(
                    &mut connect.lease,
                    &connect.step.kind,
                    publish_service.upload_archive(
                        &git_receipt,
                        &bundle_manifest,
                        &delivery_config,
                    ),
                )
                .await
            {
                Ok(upload_receipt) => {
                    let upload_artifact =
                        release.artifact("connect_upload_receipt", &upload_receipt)?;
                    let release_result = ReleaseResult {
                        git_manifest: Some(release_manifest),
                        git_receipt: Some(git_receipt),
                        bundle_manifest: Some(bundle_manifest),
                        upload_receipt: Some(upload_receipt),
                        succeeded: true,
                        failure_stage: None,
                        failure_reason: None,
                    };
                    let delivery_artifact = release.delivery_receipt(&release_result).await?;
                    let upload_path = &upload_artifact.file_path;
                    release
                        .succeed(&connect, &upload_artifact, delivery_artifact.as_ref())
                        .await?;
                    info!(
                        run_id = %run_id,
                        stage_id = %stage_id,
                        upload_path = %upload_path,
                        "Release connect_upload step completed"
                    );
                    return Ok(());
                }
                Err(error) => {
                    let error_str = sanitize_release_error(&error.to_string());
                    let release_result = ReleaseResult {
                        git_manifest: Some(release_manifest),
                        git_receipt: Some(git_receipt),
                        bundle_manifest: Some(bundle_manifest),
                        upload_receipt: None,
                        succeeded: false,
                        failure_stage: Some("connect_upload".to_string()),
                        failure_reason: Some(error_str.clone()),
                    };
                    release.fail(&connect, &error_str, &release_result).await?;
                    info!(
                        run_id = %run_id,
                        stage_id = %stage_id,
                        error = %error,
                        "Release connect_upload step failed"
                    );
                    return Err(error);
                }
            }
        }
    }

    async fn fail_release_agent_precondition(
        &self,
        run_id: RunId,
        stage_execution_id: domain::ids::StageExecutionId,
        agent_exec_id: domain::ids::AgentExecutionId,
        stage_id: &str,
        agent_id: &str,
        provider: &str,
        at: chrono::DateTime<chrono::Utc>,
    ) -> Result<()> {
        agent_executions::update_completed(&self.pool, agent_exec_id, AgentStatus::Failed, at)
            .await?;
        stages::settle(
            &self.pool,
            stage_execution_id,
            domain::stage::StageSettlementKind::Failed,
            at,
        )
        .await?;
        let _ = self
            .events
            .send(domain::events::DomainEvent::RuntimeStatusChanged {
                run_id,
                stage_id: stage_id.to_string(),
                agent_id: agent_id.to_string(),
                provider: provider.to_string(),
                event_kind: "session_failed".to_string(),
            });
        let _ = self
            .events
            .send(domain::events::DomainEvent::StageStatusChanged {
                run_id,
                stage_execution_id,
                status: domain::stage::StageStatus::Failed,
            });
        projections::rebuild_all_for_run(&self.pool, run_id).await?;
        Ok(())
    }
}

fn sanitize_release_error(s: &str) -> String {
    const MAX_BYTES: usize = 512;
    sanitize_error_for_storage(s, MAX_BYTES)
}

fn derive_p078_idempotency_key(
    effect_kind: &str,
    run_id: RunId,
    stage_execution_id: domain::ids::StageExecutionId,
    agent_execution_id: Option<domain::ids::AgentExecutionId>,
    target_key: &str,
    intent_version: u32,
) -> String {
    let agent = agent_execution_id
        .map(|id| id.to_string())
        .unwrap_or_default();
    let input = format!(
        "p078:v1:{effect_kind}:{run_id}:{stage_execution_id}:{agent}:{target_key}:{intent_version}"
    );
    format!("p078:v1:{effect_kind}:{}", sha256_hex(input.as_bytes()))
}

fn derive_p078_request_fingerprint(effect_kind: &str, pairs: &[(&str, &str)]) -> String {
    let mut input = format!("p078:request:v1:{effect_kind}");
    for (key, value) in pairs {
        input.push('\n');
        input.push_str(key);
        input.push('=');
        input.push_str(value);
    }
    sha256_hex(input.as_bytes())
}
