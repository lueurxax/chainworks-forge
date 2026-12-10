use std::collections::BTreeMap;
use std::future::Future;

use anyhow::{ensure, Context, Result};
use chrono::Utc;
use db::repos::{
    agent_executions, projections, side_effects, stages, work_items, workflow_outputs,
};
use domain::agent::AgentStatus;
use domain::events::DomainEvent;
use domain::ids::{AgentExecutionId, StageExecutionId};
use domain::review_context::SourceReference;
use domain::run::{DeliveryConfiguration, Run};
use domain::side_effect::{EffectKind, PrepareEffectIntent, SideEffectId, SideEffectStatus};
use serde::{de::DeserializeOwned, Serialize};
use serde_json::{json, Value};
use sqlx::{Sqlite, Transaction};

use super::BackgroundExecutor;
use super::release_agent::sanitize_release_error;
use crate::release::record_evidence::{self, Evidence};
use crate::release::{
    ConnectPublishService, GitPushReceipt, GitReleaseService, ReleaseManifest, ReleaseResult,
};
use crate::side_effects::{DurableEffectCoordinator, ExecutorLease};

#[derive(Debug, thiserror::Error)]
#[error("native Git push awaits verified operator settlement")]
pub(super) struct AwaitingGitReceipt;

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
}

struct EffectResult<T> {
    value: T,
    evidence: Evidence,
    lease: Option<ExecutorLease>,
}

impl BackgroundExecutor {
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
    ) -> Result<()> {
        let inputs: Vec<String> = serde_json::from_value(payload["task_inputs"].clone())?;
        let result = async {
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
                last_task: payload["task_index"].as_u64().unwrap_or(0) + 1
                    >= payload["total_tasks"].as_u64().unwrap_or(1),
            };
            if agent == "commit_and_push_to_github" {
                release.git(config, root, title).await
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
                release.connect(config, root, title, manifest, push).await
            }
        }
        .await;
        if result.is_err() && agent == "commit_and_push_to_github" {
            let held: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM workflow_git_push_holds WHERE run_id=? AND agent_execution_id=?)")
                .bind(run.id.to_string()).bind(execution.to_string()).fetch_one(&self.pool).await?;
            if held {
                // Preserve the work-item grant even if verification failed while
                // the worker was alive. The same operator path settles crashes.
                return Err(AwaitingGitReceipt.into());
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
        let commit = self
            .effect(
                EffectKind::GitCommit,
                "release_manifest",
                format!("git_commit://{}/{}", self.run.id, branch),
                json!([root, branch, message, self.run.base_revision]),
                None,
                git.commit_changes(root, branch, &message),
            )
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
        let pushed = self
            .effect(
                EffectKind::GitPush,
                "git_push_receipt",
                target,
                request,
                Some(&commit.evidence.effect_id),
                git.push_recorded_commit(root, branch, &commit.value.commit_sha, &receiver),
            )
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
        let archive = self
            .effect(
                EffectKind::BuildArchive,
                "release_bundle_manifest",
                format!("archive://{}/{}", self.run.id, manifest.commit_sha),
                json!([root, manifest.commit_sha, config.release_mode]),
                None,
                service.build_archive(root, &push, &manifest, config),
            )
            .await?;
        self.finish_private(&archive).await?;
        let target = config
            .release_target_id
            .as_deref()
            .context("missing release target")?;
        let mode = config
            .release_mode
            .as_deref()
            .context("missing release mode")?;
        let uploaded = self
            .effect(
                EffectKind::ConnectUpload,
                "connect_upload_receipt",
                format!(
                    "connect://{mode}:{target}:{}",
                    archive.value.checksum_sha256
                ),
                json!([push.commit_sha, archive.value.checksum_sha256, target, mode]),
                Some(&archive.evidence.effect_id),
                service.upload_archive(&push, &archive.value, config),
            )
            .await?;
        ensure!(
            uploaded.value.status == "success",
            "upload receipt reports an incomplete release"
        );
        let result = ReleaseResult {
            git_manifest: Some(manifest),
            git_receipt: Some(push),
            bundle_manifest: Some(archive.value),
            upload_receipt: Some(uploaded.value.clone()),
            succeeded: true,
            failure_stage: None,
            failure_reason: None,
        };
        let delivery = Box::pin(
            self.executor
                .build_release_delivery_receipt(self.run, config, &result, title, None),
        )
        .await?
        .context("cannot form delivery receipt without worktree and release result")?;
        self.finish_task(
            uploaded,
            &archive.evidence,
            Some(serde_json::to_string_pretty(&delivery)?),
        )
        .await
    }

    async fn effect<T: DeserializeOwned + Serialize, F: Future<Output = Result<T>>>(
        &self,
        kind: EffectKind,
        output: &str,
        target: String,
        request: Value,
        first_effect: Option<&SideEffectId>,
        operation: F,
    ) -> Result<EffectResult<T>> {
        // A new execution of the same logical release must not repeat a settled
        // external write. A changed input under its key requires reconciliation.
        let key = record_evidence::effect_key(self.run.id, self.stage_id, &kind, &target)?;
        let input_hashes: BTreeMap<_, _> = self.original_inputs.iter().map(|s| (&s.name, &s.source_sha256)).collect();
        let fingerprint =
            db::evidence_spool::sha256_hex(&serde_json::to_vec(&(&request, &input_hashes))?);
        if let Some(existing) =
            side_effects::find_by_idempotency_key(&self.executor.pool, &key).await?
        {
            ensure!(
                existing.run_id == self.run.id
                    && existing.target_key == target
                    && existing.effect_kind == kind
                    && existing.request_fingerprint == fingerprint
                    && (existing.status == SideEffectStatus::Settled
                        || (kind == EffectKind::GitPush
                            && existing.status == SideEffectStatus::Reconciled)),
                "requires_effect_reconciliation: native release {} cannot be dispatched again",
                existing.id
            );
            let evidence = record_evidence::verified(&self.executor.pool, &existing).await?;
            let value = serde_json::from_str(&evidence.content)?;
            return Ok(EffectResult {
                value,
                evidence,
                lease: None,
            });
        }
        let mut lease = self.coordinator.prepare_and_lease(PrepareEffectIntent {
            run_id:self.run.id, stage_execution_id:self.stage, agent_execution_id:Some(self.execution),
            effect_kind:kind.clone(), target_key:target, idempotency_key:key,
            idempotency_key_version:1, request_fingerprint:fingerprint.clone(), request_fingerprint_version:1,
            expected_evidence_json:Some(json!({"schema_version":record_evidence::SCHEMA, "output_name":output, "request":request}).to_string()),
            evidence_root:None, deadline_at:None,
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
            sqlx::query("INSERT INTO native_release_effect_basis(effect_id,original_inputs_json,first_effect_id) VALUES (?,?,?)")
                .bind(lease.effect_id.as_ref())
                .bind(serde_json::to_string(&self.original_inputs)?)
                .bind(first_effect.map(SideEffectId::as_ref))
                .execute(&mut **tx).await?;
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
        let value = match self
            .coordinator
            .run_with_lease_renewal(&mut lease, &kind, operation)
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
        let mut values = BTreeMap::from([
            (first.output_name.clone(), first.content.clone()),
            (
                step.evidence.output_name.clone(),
                step.evidence.content.clone(),
            ),
        ]);
        // P113 snapshots are system publications with their own immutable
        // source edges, atomically alongside the native effect settlement.
        let system_delivery = delivery
            .as_ref()
            .map(|body| serde_json::from_str::<crate::release::DeliveryReceipt>(body))
            .transpose()?
            .filter(|receipt| receipt.review_context.is_some());
        if system_delivery.is_none() {
            if let Some(delivery) = delivery.as_ref() {
                values.insert("delivery_receipt".into(), delivery.clone());
            }
        }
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
        let prepared = if step.lease.is_some() {
            Some(workflow_outputs::prepare(&self.executor.pool, &req).await?)
        } else {
            None
        };
        let advance = self.executor.build_advance_run_work_item(self.run.id)?;
        let mut tx = self
            .executor
            .begin_executor_transaction("executor.release_record_bundle", key.clone())
            .await?;
        if let (Some(lease), Some(prepared)) = (&step.lease, prepared) {
            let generation = workflow_outputs::commit_prepared_tx(&mut tx, &prepared).await?;
            record_evidence::index_release_outputs(&mut tx, &req, generation).await?;
            if let Some(receipt) = &system_delivery {
                let sources = super::review_context_receipt::receipt_sources(&mut tx, self.run.id, receipt).await?;
                let outputs = BTreeMap::from([(
                    "delivery_receipt".into(),
                    delivery.as_ref().unwrap().clone(),
                )]);
                let key = format!("{key}:system-delivery");
                let req = workflow_outputs::CommitOutputs {
                    run_id: self.run.id,
                    stage_execution_id: &stage,
                    agent_execution_id: None,
                    expected_generation: generation,
                    idempotency_key: &key,
                    inputs: &[],
                    outputs: &outputs,
                };
                let delivery_generation =
                    Box::pin(workflow_outputs::commit_tx(&mut tx, &req)).await?;
                Box::pin(
                    db::repos::review_source_access::record_system_delivery_sources_tx(
                        &mut tx,
                        self.run.id,
                        delivery_generation,
                        &sources,
                    ),
                )
                .await?;
                record_evidence::index_release_outputs(&mut tx, &req, delivery_generation).await?;
            }
            step.evidence.accepted_generation = Some(generation);
            settle(&mut tx, lease, &step.evidence).await?;
        } else {
            let completed: bool = sqlx::query_scalar(
                "SELECT status = 'completed' FROM agent_executions WHERE id = ?",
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
        work_items::enqueue_tx(&mut tx, &advance).await?;
        tx.commit().await?;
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
    tx: &mut Transaction<'_, Sqlite>,
    lease: &ExecutorLease,
    evidence: &Evidence,
) -> Result<()> {
    let summary = serde_json::to_string(evidence)?;
    let artifact_id: Option<String> = if let Some(generation) = evidence.accepted_generation {
        let uri = format!(
            "chainworks://runs/{}/workflow-outputs/{generation}/{}",
            evidence.run_id, evidence.output_name
        );
        Some(sqlx::query_scalar("SELECT id FROM artifacts WHERE run_id=? AND agent_execution_id=? AND name=? AND file_path=?")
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
