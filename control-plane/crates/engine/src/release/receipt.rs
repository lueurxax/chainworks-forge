use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::release::coordinator::ReleaseResult;
use domain::run::{DeliveryConfiguration, Run};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DeliveryReceipt {
    #[serde(default, flatten)]
    pub carry_forward: crate::run_carry_forward::readback::ReportFields,
    pub run_id: String,
    pub workflow_id: String,
    pub idea_title: String,
    pub delivery_config: DeliveryConfiguration,
    pub worktree_root: String,
    pub base_revision: Option<String>,
    pub release_result: Option<ReleaseResultSummary>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rollout_contract_readback: Option<serde_json::Value>,
    /// P080: top-level reconciliation section per proposal §8.2.
    /// Placement: top-level in the receipt JSON (not nested inside rollout_contract_readback).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub p080_reconciliation: Option<serde_json::Value>,
    /// Frozen P113 snapshot shared with the authorized API/report readback.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_context: Option<serde_json::Value>,
    pub implementation_review_status: Option<String>,
    pub timestamp: DateTime<Utc>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ReleaseResultSummary {
    pub commit_sha: Option<String>,
    pub branch: Option<String>,
    pub remote: Option<String>,
    pub files_changed: Option<usize>,
    pub succeeded: bool,
    pub failure_stage: Option<String>,
    pub failure_reason: Option<String>,
}

pub struct DeliveryReceiptBuilder;

impl DeliveryReceiptBuilder {
    pub fn build_receipt_with_carry_forward(
        run: &Run,
        delivery_config: &DeliveryConfiguration,
        release_result: Option<&ReleaseResult>,
        rollout_contract_readback: Option<serde_json::Value>,
        p080_reconciliation: Option<serde_json::Value>,
        idea_title: &str,
        review_status: Option<&str>,
        carry_forward: crate::run_carry_forward::readback::ReportFields,
    ) -> Option<DeliveryReceipt> {
        Self::build_receipt(
            run,
            delivery_config,
            release_result,
            rollout_contract_readback,
            p080_reconciliation,
            idea_title,
            review_status,
        )
        .map(|mut receipt| {
            receipt.carry_forward = carry_forward;
            receipt
        })
    }

    pub fn build_receipt(
        run: &Run,
        delivery_config: &DeliveryConfiguration,
        release_result: Option<&ReleaseResult>,
        rollout_contract_readback: Option<serde_json::Value>,
        p080_reconciliation: Option<serde_json::Value>,
        idea_title: &str,
        review_status: Option<&str>,
    ) -> Option<DeliveryReceipt> {
        let worktree_root = run.worktree_root.as_ref()?.clone();
        let release_result = release_result?;

        let release_summary = Some(ReleaseResultSummary {
            commit_sha: release_result
                .git_manifest
                .as_ref()
                .map(|manifest| manifest.commit_sha.clone()),
            branch: release_result
                .git_manifest
                .as_ref()
                .map(|manifest| manifest.branch.clone()),
            remote: release_result
                .git_manifest
                .as_ref()
                .map(|manifest| manifest.remote.clone()),
            files_changed: release_result
                .git_manifest
                .as_ref()
                .map(|manifest| manifest.files_changed),
            succeeded: release_result.succeeded,
            failure_stage: release_result.failure_stage.clone(),
            failure_reason: release_result.failure_reason.clone(),
        });

        Some(DeliveryReceipt {
            carry_forward: Default::default(),
            run_id: run.id.to_string(),
            workflow_id: run.workflow_id.clone(),
            idea_title: idea_title.to_string(),
            delivery_config: delivery_config.clone(),
            worktree_root,
            base_revision: run.base_revision.clone(),
            release_result: release_summary,
            rollout_contract_readback,
            p080_reconciliation,
            review_context: None,
            implementation_review_status: review_status.map(String::from),
            timestamp: Utc::now(),
        })
    }
}
