use std::collections::BTreeMap;
use std::future::Future;

use anyhow::{ensure, Context, Result};
use chrono::Utc;
use db::repos::{
    agent_executions, projections, side_effects, stages, work_items, workflow_outputs,
};
use domain::agent::AgentStatus;
use domain::events::DomainEvent;
use domain::ids::{AgentExecutionId, RunId, StageExecutionId};
use domain::review_context::SourceReference;
use domain::run::{DeliveryConfiguration, Run};
use domain::side_effect::{EffectKind, PrepareEffectIntent, SideEffectId, SideEffectStatus};
use serde::{de::DeserializeOwned, Serialize};
use serde_json::{json, Value};
use sqlx::{Postgres, Transaction};

use super::{attempt_settlement::Patience, sanitize_release_error, BackgroundExecutor};
use crate::release::record_evidence::{self, Evidence};
use crate::release::supervision::{self, ReleaseOptions};
use crate::release::{
    ConnectPublishService, GitPushReceipt, GitReleaseService, ReleaseManifest, ReleaseResult,
};
use crate::side_effects::{DurableEffectCoordinator, ExecutorLease};

#[derive(Debug, thiserror::Error)]
#[error("native release awaits verified operator settlement")]
pub(super) struct AwaitingNativeReceipt;

struct Release<'a> {
    executor: &'a BackgroundExecutor,
    coordinator: &'a DurableEffectCoordinator,
    run: &'a Run,
    stage: StageExecutionId,
    execution: AgentExecutionId,
    stage_id: &'a str,
    agent: &'a str,
    provider: &'a str,
    generation: i64,
    inputs: Vec<String>,
    original_inputs: Vec<SourceReference>,
    last_task: bool,
    offline_git: bool,
    options: ReleaseOptions,
}

struct EffectResult<T> {
    value: T,
    evidence: Evidence,
    lease: Option<ExecutorLease>,
}

impl BackgroundExecutor {
    /// Waits for the answer: without it the caller would settle the item as an
    /// ordinary failure and take the held release away from the operator.
    pub(super) async fn operator_holds_release(
        &self,
        run: RunId,
        execution: AgentExecutionId,
    ) -> Result<bool> {
        let execution = execution.to_string();
        self.answered(Patience::UntilAnswered, &execution, "release hold", || async {
            Ok(sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM workflow_native_release_holds WHERE run_id=$1 AND agent_execution_id=$2)")
                .bind(run.to_string()).bind(&execution).fetch_one(&self.pool).await?)
        })
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) async fn process_record_release(
        &self,
        run: &Run,
        stage_id: &str,
        stage: StageExecutionId,
        execution: AgentExecutionId,
        agent: &str,
        provider: &str,
        config: &DeliveryConfiguration,
        root: &str,
        title: &str,
        payload: &Value,
        generation: i64,
        coordinator: &DurableEffectCoordinator,
        options: ReleaseOptions,
    ) -> Result<()> {
        let inputs: Vec<String> = serde_json::from_value(payload["task_inputs"].clone())?;
        let result = async {
            let plan = crate::command_handler::compile_run_plan_from_snapshot(run)?;
            let offline_git = agent == "commit_and_push_to_github"
                && plan
                    .as_ref()
                    .is_some_and(crate::preflight::plan_uses_connect)
                && ConnectPublishService::validate_verified_target(config).is_err();
            let mut records = BTreeMap::new();
            let mut original_inputs = Vec::new();
            for name in &inputs {
                let record = workflow_outputs::read_at(&self.pool, run.id, name, generation)
                    .await?
                    .with_context(|| {
                        format!("missing release input {name} at generation {generation}")
                    })?;
                original_inputs.push(SourceReference {
                    run_id: run.id,
                    name: name.clone(),
                    producing_generation: record.generation,
                    source_sha256: record.sha256,
                });
                records.insert(name.clone(), record.content);
            }
            let release = Release {
                executor: self,
                coordinator,
                run,
                stage,
                execution,
                stage_id,
                agent,
                provider,
                generation,
                inputs,
                original_inputs,
                offline_git,
                options,
                last_task: payload["task_index"].as_u64().unwrap_or(0) + 1
                    >= payload["total_tasks"].as_u64().unwrap_or(1),
            };
            if agent == "commit_and_push_to_github" {
                Box::pin(release.git(config, root, title)).await
            } else {
                let manifest = serde_json::from_str(
                    records
                        .get("release_manifest")
                        .context("missing accepted release_manifest")?,
                )?;
                let push = serde_json::from_str(
                    records
                        .get("git_push_receipt")
                        .context("missing accepted git_push_receipt")?,
                )?;
                Box::pin(release.connect(config, root, title, manifest, push)).await
            }
        }
        .await;
        if result.is_err() {
            if self.operator_holds_release(run.id, execution).await? {
                // Preserve the work-item grant even if verification failed while
                // the worker was alive. The same operator path settles crashes.
                return Err(AwaitingNativeReceipt.into());
            }
        }
        if result.is_err()
            && agent_executions::find_by_id(&self.pool, execution)
                .await?
                .is_some_and(|agent| agent.status == AgentStatus::Running)
        {
            self.fail_release_agent_precondition(
                run.id,
                stage,
                execution,
                stage_id,
                agent,
                provider,
                Utc::now(),
            )
            .await?;
        }
        result
    }
}

impl Release<'_> {
    async fn git(&self, config: &DeliveryConfiguration, root: &str, title: &str) -> Result<()> {
        let git = GitReleaseService;
        let message = format!("[{}] {} :: {}", self.run.id, title, self.stage_id);
        let branch = &config.target_branch;
        let commit = Box::pin(self.effect(
            EffectKind::GitCommit,
            "release_manifest",
            format!("git_commit://{}/{}", self.run.id, branch),
            json!([root, branch, message, self.run.base_revision]),
            None,
            None,
            git.commit_once(root, branch, &message, self.run.id, self.stage_id),
        ))
        .await?;
        self.finish_private(&commit).await?;
        let target = format!("refs/heads/{branch}");
        let key =
            record_evidence::effect_key(self.run.id, self.stage_id, &EffectKind::GitPush, &target)?;
        let existing = side_effects::find_by_idempotency_key(&self.executor.pool, &key).await?;
        // A settled effect may be replayed offline, including pre-upgrade rows.
        // On first dispatch, freeze the push endpoint and grant before invoking Git.
        let (request, receiver) = if let Some(effect) = existing {
            let expected: Value = serde_json::from_str(
                effect
                    .expected_evidence_json
                    .as_deref()
                    .context("missing Git push intent")?,
            )?;
            let request = expected["request"].clone();
            let legacy = json!([root, branch, commit.value.commit_sha]);
            if request != legacy {
                let intent: crate::release::git_recovery::PushIntent =
                    serde_json::from_value(request.clone())?;
                ensure!(
                    intent.root == root
                        && &intent.branch == branch
                        && intent.commit_sha == commit.value.commit_sha,
                    "requires_effect_reconciliation: settled Git push target changed"
                );
            }
            (request, String::new())
        } else {
            ensure!(
                !self.offline_git,
                "verified_receiver_unavailable: Git activity requires a supported Connect receiver"
            );
            let receiver = crate::release::git::PushReceiver::resolve(root)
                .await?
                .fingerprint();
            let intent = crate::release::git_recovery::PushIntent {
                root: root.into(),
                branch: branch.clone(),
                commit_sha: commit.value.commit_sha.clone(),
                receiver_sha256: receiver.clone(),
                manifest_effect_id: commit.evidence.effect_id.clone(),
                approval_id: crate::release::git_recovery::approval(
                    &mut *self.executor.pool.acquire().await?,
                    self.run.id,
                    self.stage,
                )
                .await?,
                generation: self.generation,
            };
            (serde_json::to_value(intent)?, receiver)
        };
        let pushed = Box::pin(self.effect(
            EffectKind::GitPush,
            "git_push_receipt",
            target,
            request,
            Some(&commit.evidence.effect_id),
            None,
            git.push_recorded_commit(root, branch, &commit.value.commit_sha, &receiver),
        ))
        .await?;
        self.finish_task(pushed, &commit.evidence, None).await
    }

    async fn connect(
        &self,
        config: &DeliveryConfiguration,
        root: &str,
        title: &str,
        manifest: ReleaseManifest,
        push: GitPushReceipt,
    ) -> Result<()> {
        ensure!(
            manifest.commit_sha == push.commit_sha
                && manifest.branch == push.branch
                && manifest.branch == config.target_branch
                && push.status == "success",
            "accepted release manifest and push receipt disagree"
        );
        let service = ConnectPublishService;
        let verified_target = ConnectPublishService::validate_verified_target(config);
        let archive_target = format!("archive://{}/{}", self.run.id, manifest.commit_sha);
        let archive_request = json!([root, manifest.commit_sha, config.release_mode]);
        let archive: EffectResult<crate::release::ReleaseBundleManifest> =
            if let Err(ref unavailable) = verified_target {
                // Opaque pre-upgrade targets permit only a read of an existing
                // archive and its already accepted four-field upload publication.
                let key = record_evidence::effect_key(
                    self.run.id,
                    self.stage_id,
                    &EffectKind::BuildArchive,
                    &archive_target,
                )?;
                let existing = side_effects::find_by_idempotency_key(&self.executor.pool, &key)
                    .await?
                    .with_context(|| unavailable.to_string())?;
                self.replay_effect(
                    &existing,
                    &EffectKind::BuildArchive,
                    &archive_target,
                    &archive_request,
                )
                .await?
            } else {
                let built = Box::pin(self.effect(
                    EffectKind::BuildArchive,
                    "release_bundle_manifest",
                    archive_target,
                    archive_request,
                    None,
                    None,
                    service.build_archive_verified(
                        root,
                        &push,
                        &manifest,
                        config,
                        std::path::Path::new(&self.run.artifact_root),
                        self.run.id,
                    ),
                ))
                .await?;
                self.finish_private(&built).await?;
                built
            };
        let target = config
            .release_target_id
            .as_deref()
            .context("missing release target")?;
        let mode = config
            .release_mode
            .as_deref()
            .context("missing release mode")?;
        let upload_target = format!(
            "connect://{mode}:{target}:{}",
            archive.value.checksum_sha256
        );
        let upload_key = record_evidence::effect_key(
            self.run.id,
            self.stage_id,
            &EffectKind::ConnectUpload,
            &upload_target,
        )?;
        let stored =
            side_effects::find_by_idempotency_key(&self.executor.pool, &upload_key).await?;
        let (intent, delivery) = if let Some(ref existing) = stored {
            let expected: Value = serde_json::from_str(
                existing
                    .expected_evidence_json
                    .as_deref()
                    .context("missing upload intent")?,
            )?;
            if expected["request"].is_array() {
                let historical =
                    json!([push.commit_sha, archive.value.checksum_sha256, target, mode]);
                ensure!(
                    expected["request"] == historical,
                    "historical Connect intent changed"
                );
                // Only an already published pair can satisfy an old intent. Old
                // unknown outcomes lack the frozen basis for receiver settlement.
                let uploaded: EffectResult<crate::release::ConnectUploadReceipt> = self
                    .replay_effect(
                        existing,
                        &EffectKind::ConnectUpload,
                        &upload_target,
                        &historical,
                    )
                    .await?;
                ensure!(
                    uploaded.value.status == "success"
                        && uploaded.value.release_target_id == target
                        && uploaded.value.release_mode == mode,
                    "incomplete or mismatched historical upload receipt"
                );
                crate::release::connect_recovery::verify_historical_publication(
                    &self.executor.pool,
                    &archive.evidence,
                    &uploaded.evidence,
                    &push.commit_sha,
                    &uploaded.value,
                )
                .await?;
                return self.finish_task(uploaded, &archive.evidence, None).await;
            }
            verified_target?;
            let saved: crate::release::connect_recovery::UploadIntent =
                serde_json::from_value(expected["request"].clone())?;
            ensure!(
                saved.target == target
                    && saved.sha256 == archive.value.checksum_sha256
                    && saved.length == archive.value.size_bytes
                    && saved.commit == push.commit_sha
                    && saved.archive == archive.evidence.effect_id,
                "frozen upload intent changed"
            );
            let delivery = crate::release::connect_recovery::delivery_template(
                &mut *self.executor.pool.acquire().await?,
                &existing.id,
                &saved,
            )
            .await?;
            (saved, serde_json::to_string(&delivery)?)
        } else {
            verified_target?;
            // The delivery summary carries Git evidence and the frozen review snapshot.
            // It is private until a verified upload atomically publishes all outputs.
            let result = ReleaseResult {
                git_manifest: Some(manifest),
                git_receipt: Some(push.clone()),
                bundle_manifest: Some(archive.value.clone()),
                upload_receipt: None,
                succeeded: true,
                failure_stage: None,
                failure_reason: None,
            };
            let delivery = Box::pin(
                self.executor
                    .build_release_delivery_receipt(self.run, config, &result, title, None),
            )
            .await?
            .context("missing delivery receipt basis")?;
            let body = serde_json::to_string(&delivery)?;
            (
                crate::release::connect_recovery::UploadIntent {
                    target: target.into(),
                    sha256: archive.value.checksum_sha256.clone(),
                    length: archive.value.size_bytes,
                    commit: push.commit_sha.clone(),
                    archive: archive.evidence.effect_id.clone(),
                    generation: self.generation,
                    approval: crate::release::git_recovery::approval(
                        &mut *self.executor.pool.acquire().await?,
                        self.run.id,
                        self.stage,
                    )
                    .await?,
                    delivery_sha256: db::evidence_spool::sha256_hex(body.as_bytes()),
                },
                body,
            )
        };
        // A failed file integrity check or connection refused occurs before any
        // HTTP request. Record an uncertain effect only once dispatch is possible.
        let prepared = if stored.is_none() {
            Some(
                crate::release::connect_receiver::prepare(&archive.value, config, &upload_key)
                    .await?,
            )
        } else {
            None
        };
        let uploaded = Box::pin(self.effect(
            EffectKind::ConnectUpload,
            "connect_upload_receipt",
            upload_target,
            serde_json::to_value(&intent)?,
            Some(&archive.evidence.effect_id),
            Some(&delivery),
            async move {
                prepared
                    .context("settled upload cannot dispatch")?
                    .send()
                    .await
            },
        ))
        .await?;
        self.finish_task(uploaded, &archive.evidence, Some(delivery))
            .await
    }

    async fn effect<T: DeserializeOwned + Serialize, F: Future<Output = Result<T>>>(
        &self,
        kind: EffectKind,
        output: &str,
        target: String,
        request: Value,
        first_effect: Option<&SideEffectId>,
        delivery_template: Option<&str>,
        operation: F,
    ) -> Result<EffectResult<T>> {
        // A new execution of the same logical release must not repeat a settled
        // external write. A changed input under its key requires reconciliation.
        let key = record_evidence::effect_key(self.run.id, self.stage_id, &kind, &target)?;
        if let Some(existing) =
            side_effects::find_by_idempotency_key(&self.executor.pool, &key).await?
        {
            return self
                .replay_effect(&existing, &kind, &target, &request)
                .await;
        }
        ensure!(
            !self.offline_git,
            "verified_receiver_unavailable: Git activity requires a supported Connect receiver"
        );
        let approval = crate::release::git_recovery::approval(
            &mut *self.executor.pool.acquire().await?,
            self.run.id,
            self.stage,
        )
        .await?;
        let fingerprint = self.request_fingerprint(&request)?;
        let deadline = self.options.deadline(&kind);
        let mut lease = self.coordinator.prepare_and_lease(PrepareEffectIntent {
            run_id:self.run.id, stage_execution_id:self.stage, agent_execution_id:Some(self.execution),
            effect_kind:kind.clone(), target_key:target, idempotency_key:key,
            idempotency_key_version:1, request_fingerprint:fingerprint.clone(), request_fingerprint_version:1,
            expected_evidence_json:Some(json!({"schema_version":record_evidence::SCHEMA, "output_name":output, "request":request, "approval":approval}).to_string()),
            evidence_root:None, deadline_at:Some(deadline),
        }).await?;
        {
            let mut tx = self
                .executor
                .begin_executor_transaction(
                    "executor.release_record_dispatch",
                    lease.effect_id.to_string(),
                )
                .await?;
            workflow_outputs::verify_dispatch_basis(
                &mut tx,
                self.run.id,
                &self.stage.to_string(),
                &self.execution.to_string(),
                self.generation,
                &self.inputs,
            )
            .await?;
            sqlx::query("INSERT INTO native_release_effect_basis(effect_id,original_inputs_json,first_effect_id,delivery_template_json) VALUES ($1,$2,$3,$4)")
                .bind(lease.effect_id.as_ref())
                .bind(serde_json::to_string(&self.original_inputs)?)
                .bind(first_effect.map(SideEffectId::as_ref)).bind(delivery_template)
                .execute(&mut **tx).await?;
            ensure!(
                approval
                    == crate::release::git_recovery::approval(&mut tx, self.run.id, self.stage)
                        .await?,
                "release approval changed before dispatch"
            );
            if kind == EffectKind::ConnectUpload {
                let intent: crate::release::connect_recovery::UploadIntent =
                    serde_json::from_value(request.clone())?;
                ensure!(
                    intent.approval
                        == crate::release::git_recovery::approval(&mut tx, self.run.id, self.stage)
                            .await?,
                    "upload approval changed before dispatch"
                );
            }
            if kind == EffectKind::GitPush {
                let intent: crate::release::git_recovery::PushIntent =
                    serde_json::from_value(request.clone())?;
                ensure!(
                    intent.approval_id
                        == crate::release::git_recovery::approval(&mut tx, self.run.id, self.stage)
                            .await?,
                    "Git push approval changed before dispatch"
                );
            }
            ensure!(
                side_effects::mark_external_write_started(
                    &mut **tx,
                    &lease.effect_id,
                    &lease.owner_instance_id,
                    Utc::now()
                )
                .await?,
                "lost native release lease before dispatch"
            );
            tx.commit().await?;
        }
        let value = match Box::pin(supervision::run(
            &self.executor.pool,
            self.coordinator,
            &mut lease,
            &kind,
            deadline,
            operation,
        ))
        .await
        {
            Ok(value) => value,
            Err(error) => {
                self.coordinator
                    .settle_failure(
                        &lease,
                        "native_release_failed",
                        &sanitize_release_error(&error.to_string()),
                    )
                    .await?;
                return Err(error.context(
                    "requires_effect_reconciliation: native release result is unconfirmed",
                ));
            }
        };
        let content = serde_json::to_string_pretty(&value)?;
        let evidence = Evidence {
            schema_version: record_evidence::SCHEMA.into(),
            run_id: self.run.id,
            stage_execution_id: self.stage,
            agent_execution_id: self.execution,
            effect_id: lease.effect_id.clone(),
            effect_kind: kind,
            fingerprint,
            output_name: output.into(),
            sha256: db::evidence_spool::sha256_hex(content.as_bytes()),
            content,
            accepted_generation: None,
        };
        Ok(EffectResult {
            value,
            evidence,
            lease: Some(lease),
        })
    }

    fn request_fingerprint(&self, request: &Value) -> Result<String> {
        let input_hashes: BTreeMap<_, _> = self
            .original_inputs
            .iter()
            .map(|s| (&s.name, &s.source_sha256))
            .collect();
        Ok(db::evidence_spool::sha256_hex(&serde_json::to_vec(&(
            request,
            input_hashes,
        ))?))
    }

    async fn replay_effect<T: DeserializeOwned>(
        &self,
        existing: &domain::side_effect::SideEffect,
        kind: &EffectKind,
        target: &str,
        request: &Value,
    ) -> Result<EffectResult<T>> {
        ensure!(
            existing.run_id == self.run.id
                && existing.target_key == target
                && &existing.effect_kind == kind
                && existing.request_fingerprint == self.request_fingerprint(request)?
                && (existing.status == SideEffectStatus::Settled
                    || (matches!(kind, EffectKind::GitPush | EffectKind::ConnectUpload)
                        && existing.status == SideEffectStatus::Reconciled)),
            "requires_effect_reconciliation: native release {} cannot be dispatched again",
            existing.id
        );
        let evidence = record_evidence::verified(&self.executor.pool, existing).await?;
        let stored: Option<String> = sqlx::query_scalar(
            "SELECT original_inputs_json FROM native_release_effect_basis WHERE effect_id=$1",
        )
        .bind(existing.id.as_ref())
        .fetch_optional(&self.executor.pool)
        .await?;
        let mut original: Vec<SourceReference> = if let Some(stored) = stored {
            serde_json::from_str(&stored)?
        } else {
            // Schema 109 retained the accepted pair's input names and base generation.
            let (base, names): (i64, String) = sqlx::query_as(
                "SELECT base_generation,inputs_json FROM workflow_output_generations
                 WHERE run_id=$1 AND agent_execution_id=$2 AND stage_execution_id=$3
                 AND idempotency_key LIKE 'release:%' ORDER BY generation LIMIT 1",
            )
            .bind(self.run.id.to_string())
            .bind(existing.agent_execution_id.map(|x| x.to_string()))
            .bind(existing.stage_execution_id.to_string())
            .fetch_one(&self.executor.pool)
            .await
            .context("requires_effect_reconciliation: historical input frontier is unavailable")?;
            let mut sources = Vec::new();
            for name in serde_json::from_str::<Vec<String>>(&names)? {
                let v = workflow_outputs::read_at_metadata(
                    &self.executor.pool,
                    self.run.id,
                    &name,
                    base,
                )
                .await?
                .context(
                    "requires_effect_reconciliation: historical source version is unavailable",
                )?;
                sources.push(SourceReference {
                    run_id: self.run.id,
                    name,
                    producing_generation: v.generation,
                    source_sha256: v.sha256,
                });
            }
            sources
        };
        original.sort_by(|a, b| a.name.cmp(&b.name));
        let mut current = self.original_inputs.clone();
        current.sort_by(|a, b| a.name.cmp(&b.name));
        ensure!(
            original == current,
            "requires_effect_reconciliation: accepted source version changed"
        );
        self.verify_replay_approval(&mut *self.executor.pool.acquire().await?, &evidence)
            .await?;
        Ok(EffectResult {
            value: serde_json::from_str(&evidence.content)?,
            evidence,
            lease: None,
        })
    }

    async fn verify_replay_approval(
        &self,
        conn: &mut sqlx::PgConnection,
        evidence: &Evidence,
    ) -> Result<()> {
        if evidence.agent_execution_id == self.execution {
            return Ok(());
        }
        let expected: String =
            sqlx::query_scalar("SELECT expected_evidence_json FROM side_effects WHERE id=$1")
                .bind(evidence.effect_id.as_ref())
                .fetch_one(&mut *conn)
                .await?;
        let expected: Value = serde_json::from_str(&expected)?;
        let saved = expected
            .get("approval")
            .or_else(|| expected["request"].get("approval_id"))
            .or_else(|| expected["request"].get("approval"));
        let original: Option<String> = if let Some(saved) = saved {
            serde_json::from_value(saved.clone())?
        } else {
            let grants: Vec<String> = sqlx::query_scalar(
                        "SELECT a.id FROM approvals a JOIN workflow_gate_approval_attempts g ON g.approval_id=a.id
                         WHERE g.stage_execution_id=$1 AND a.run_id=$2 AND a.decision='granted'"
                    ).bind(evidence.stage_execution_id.to_string()).bind(self.run.id.to_string()).fetch_all(&mut *conn).await?;
            ensure!(
                grants.len() <= 1,
                "requires_effect_reconciliation: historical approval is ambiguous"
            );
            let manual: bool = sqlx::query_scalar("SELECT COALESCE(stage_type='manual_gate',0) FROM stage_executions WHERE id=$1 AND run_id=$2")
                        .bind(evidence.stage_execution_id.to_string()).bind(self.run.id.to_string()).fetch_one(&mut *conn).await?;
            ensure!(
                !manual || !grants.is_empty(),
                "requires_effect_reconciliation: historical approval is missing"
            );
            grants.into_iter().next()
        };
        // A retried manual stage has its own grant: `approval` refuses one without.
        // It covers reusing a step that an earlier grant already released.
        let current = crate::release::git_recovery::approval(conn, self.run.id, self.stage).await?;
        ensure!(
            original.is_some() == current.is_some(),
            "requires_effect_reconciliation: release approval changed"
        );
        Ok(())
    }

    async fn finish_private<T>(&self, step: &EffectResult<T>) -> Result<()> {
        if let Some(lease) = &step.lease {
            let mut tx = self
                .executor
                .begin_executor_transaction(
                    "executor.release_private_effect",
                    lease.effect_id.to_string(),
                )
                .await?;
            settle(&mut tx, lease, &step.evidence).await?;
            tx.commit().await?;
        }
        Ok(())
    }

    async fn finish_task<T>(
        &self,
        mut step: EffectResult<T>,
        first: &Evidence,
        delivery: Option<String>,
    ) -> Result<()> {
        let key = format!("release:{}", step.evidence.effect_id);
        let values = BTreeMap::from([
            (first.output_name.clone(), first.content.clone()),
            (
                step.evidence.output_name.clone(),
                step.evidence.content.clone(),
            ),
        ]);
        let stage = self.stage.to_string();
        let execution = self.execution.to_string();
        let req = workflow_outputs::CommitOutputs {
            run_id: self.run.id,
            stage_execution_id: &stage,
            agent_execution_id: Some(&execution),
            expected_generation: self.generation,
            idempotency_key: &key,
            inputs: &self.inputs,
            outputs: &values,
        };
        let prepared = if step.lease.is_some() && delivery.is_none() {
            Some(workflow_outputs::prepare(&self.executor.pool, &req).await?)
        } else {
            None
        };
        let advance = self.executor.build_advance_run_work_item(self.run.id)?;
        let mut tx = self
            .executor
            .begin_executor_transaction("executor.release_record_bundle", key.clone())
            .await?;
        if let Some(lease) = &step.lease {
            let generation = if let Some(delivery) = delivery {
                crate::release::connect_recovery::publish_tx(
                    &mut tx,
                    &req,
                    serde_json::from_str(&delivery)?,
                )
                .await?
            } else {
                let generation = workflow_outputs::commit_prepared_tx(
                    &mut tx,
                    &prepared.context("missing prepared release bundle")?,
                )
                .await?;
                record_evidence::index_release_outputs(&mut tx, &req, generation).await?;
                generation
            };
            step.evidence.accepted_generation = Some(generation);
            settle(&mut tx, lease, &step.evidence).await?;
        } else {
            self.verify_replay_approval(&mut tx, &step.evidence).await?;
            let completed: bool = sqlx::query_scalar(
                "SELECT status = 'completed' FROM agent_executions WHERE id = $1",
            )
            .bind(&execution)
            .fetch_one(&mut **tx)
            .await?;
            if completed {
                tx.commit().await?;
                return Ok(());
            }
        }
        let now = Utc::now();
        agent_executions::update_completed_tx(&mut tx, self.execution, AgentStatus::Completed, now)
            .await?;
        BackgroundExecutor::mark_release_agent_outputs_valid_tx(&mut tx, self.execution, now)
            .await?;
        if self.last_task {
            stages::settle_tx(
                &mut tx,
                self.stage,
                domain::stage::StageSettlementKind::Completed,
                now,
            )
            .await?;
        }
        work_items::enqueue_coupled(&mut tx, &advance).await?;
        tx.commit().await?;
        self.executor.work_queue.notify_ready();
        let _ = self
            .executor
            .events
            .send(DomainEvent::RuntimeStatusChanged {
                run_id: self.run.id,
                stage_id: self.stage_id.into(),
                agent_id: self.agent.into(),
                provider: self.provider.into(),
                event_kind: "session_completed".into(),
            });
        if self.last_task {
            let _ = self.executor.events.send(DomainEvent::StageStatusChanged {
                run_id: self.run.id,
                stage_execution_id: self.stage,
                status: domain::stage::StageStatus::Completed,
            });
        }
        projections::rebuild_all_for_run(&self.executor.pool, self.run.id).await?;
        Ok(())
    }
}

async fn settle(
    tx: &mut Transaction<'_, Postgres>,
    lease: &ExecutorLease,
    evidence: &Evidence,
) -> Result<()> {
    let summary = serde_json::to_string(evidence)?;
    let artifact_id: Option<String> = if let Some(generation) = evidence.accepted_generation {
        let uri = format!(
            "chainworks://runs/{}/workflow-outputs/{generation}/{}",
            evidence.run_id, evidence.output_name
        );
        Some(sqlx::query_scalar("SELECT id FROM artifacts WHERE run_id=$1 AND agent_execution_id=$2 AND name=$3 AND file_path=$4")
            .bind(evidence.run_id.to_string()).bind(evidence.agent_execution_id.to_string())
            .bind(&evidence.output_name).bind(uri).fetch_one(&mut **tx).await?)
    } else {
        None
    };
    let txn = uuid::Uuid::new_v4().to_string();
    let won = side_effects::executor_settle_cas_tx(
        tx,
        &side_effects::ExecutorSettleCasParams {
            effect_id: &lease.effect_id,
            owner_instance_id: &lease.owner_instance_id,
            settlement_attempt_id: &lease.attempt_id,
            observed_lease_renewed_at: lease.lease_renewed_at,
            new_status: SideEffectStatus::Settled,
            observed_evidence_summary_json: Some(&summary),
            settlement_txn_id: &txn,
            last_error_kind: None,
            last_error: None,
            now: Utc::now(),
            settlement_source: "executor",
            receipt_artifact_id: artifact_id.as_deref(),
            decision_json: None,
            decision_json_hash: None,
            disposition_id: None,
        },
    )
    .await?;
    ensure!(
        won,
        "requires_effect_reconciliation: native release settlement lost its lease"
    );
    Ok(())
}
