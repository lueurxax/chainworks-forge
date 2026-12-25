//! Shared P113 readback authorization for GraphQL, MCP and reports.get.
mod diagnostics;
pub mod side_effects;
use anyhow::Result;
use db::repos::review_source_access::{self, AuthorizationReceipt, Recipient, SourceProvenance};
pub use diagnostics::{
    can_project_run_diagnostics, protect_gql_run, protect_gql_stage, protect_run_json,
    protect_run_list_page, protect_stage_json,
};
use domain::ids::RunId;
use serde_json::Value;
use sqlx::PgPool;

/// HTTP requests have already authenticated their credential for this request.
/// WebSocket requests retain the authenticated identity until the connection ends.
#[derive(Clone)]
pub(crate) struct TimelineReader {
    principal: auth::Principal,
    connection: Option<(auth::LivePrincipalSource, crate::types::session::P046LiveCredential)>,
}
impl TimelineReader {
    pub(crate) fn from_context(ctx: &async_graphql::Context<'_>) -> async_graphql::Result<Self> {
        let principal = ctx.data::<auth::Principal>()?.clone();
        let connection = match ctx.data_opt::<crate::types::session::P046LiveCredential>() {
            Some(credential) => Some((ctx.data::<auth::LivePrincipalSource>()?.clone(),credential.clone())),
            None => None,
        };
        Ok(Self { principal, connection })
    }

    pub(crate) fn can_emit(&self, run: RunId) -> bool {
        if diagnostics::require_public_run_scope(&self.principal, run).is_err() {
            return false;
        }
        if let Some((source, credential)) = &self.connection {
            let Ok(current) = source.resolve_principal_by_id_and_token_fingerprint(&credential.principal_id, &credential.token_fingerprint) else {
                return false;
            };
            // A changed scope, class or surface grant requires fresh subscription admission.
            if current != self.principal { return false; }
        }
        true
    }

    pub(crate) async fn admits(&self, pool: &PgPool, run: RunId) -> bool {
        self.can_emit(run)
            && can_project_run_diagnostics(pool, run, &self.principal).await.is_ok()
            && self.can_emit(run)
    }
}

/// Raw Idea fields share the authorization of each protected run they seed.
pub async fn visible_ideas(pool: &PgPool, id: Option<domain::ids::IdeaId>, include_archived: bool, principal: &auth::Principal) -> Result<Vec<domain::idea::Idea>> {
    review_source_access::ideas::read(pool, id, include_archived, &principal.id, |run| {
        auth::review_context::require_run(principal, run).is_ok()
    }).await
}

pub async fn visible_idea(pool: &PgPool, id: domain::ids::IdeaId, principal: &auth::Principal) -> Result<Option<domain::idea::Idea>> {
    Ok(visible_ideas(pool, Some(id), true, principal).await?.pop())
}

/// Admit a run-bound projection containing the canonical seed or its derived path.
pub async fn can_project_idea_seed(
    pool: &PgPool,
    run: RunId,
    principal: &auth::Principal,
) -> Result<()> {
    diagnostics::require_public_run_scope(principal, run)?;
    review_source_access::ideas::admit_run_seed(pool, run, &principal.id, |origin| {
        auth::review_context::require_run(principal, origin).is_ok()
    }).await
}

/// A continuation ID in the request identifies a run but does not confer its scope.
pub fn attach_receipt_run(
    actual: Option<&str>,
    requested: &str,
    principal: &auth::Principal,
) -> Option<RunId> {
    let run = requested.parse().ok()?;
    (actual == Some(requested) && diagnostics::require_public_run_scope(principal, run).is_ok())
        .then_some(run)
}

pub enum AttachReceiptView {
    StatusOnly,
    Detail(Option<String>),
}

/// Admit the actual reader after capturing the receipt. Recovery details can
/// copy diagnostics and a transcript locator derived from the worktree's Idea.
pub async fn attach_receipt_view(
    pool: &PgPool,
    run: RunId,
    continuation: &str,
    principal: &auth::Principal,
    channel: &str,
) -> Result<AttachReceiptView> {
    use db::repos::p086_resurrection_raw_receipts as receipts;
    let (class, reason) = match principal.class {
        auth::PrincipalClass::Agent => ("agent", "agent_principal_minimal_only"),
        _ => {
            if let Ok(raw) = review_source_access::ideas::diagnostics::read_attach(
                pool, run, continuation, &principal.id,
                |origin| auth::review_context::require_run(principal, origin).is_ok(),
            ).await {
                return Ok(AttachReceiptView::Detail(raw));
            }
            let class = if principal.class == auth::PrincipalClass::Operator {
                "operator"
            } else {
                "observer"
            };
            (class, "receipt_source_not_visible")
        }
    };
    receipts::record_access_audit(
        pool,
        &receipts::ReceiptAccessAuditRow {
            id: uuid::Uuid::new_v4().to_string(),
            principal_id: principal.id.clone(),
            principal_class: class.into(),
            continuation_id: continuation.into(),
            run_id: run.to_string(),
            requested_at: chrono::Utc::now().to_rfc3339(),
            source_channel: channel.into(),
            outcome: "denied".into(),
            denial_reason: Some(reason.into()),
        },
    )
    .await?;
    Ok(AttachReceiptView::StatusOnly)
}

/// No denied source identifier, hash or copied text leaves the server. A reader
/// lacking any provenance in the complete readback gets the same missing result
/// as a missing run. A partial readback cannot be mistaken for complete state.
pub async fn authorized_readback(
    pool: &PgPool,
    run_id: RunId,
    principal: &auth::Principal,
) -> Result<Value> {
    auth::review_context::require_run(principal, run_id)
        .map_err(|_| review_source_access::AccessError::NotFound)?;
    let capture = db::repos::review_context::capture(pool, run_id).await?;
    let sources = capture.sources();
    let recipient = Recipient::Principal { run_id, principal_id: principal.id.clone() };
    let authorization = review_source_access::authorize(pool, &recipient, &sources).await?;
    let result = capture.freeze(pool).await?;
    review_source_access::admit_release(pool, &recipient, &sources, Some(&authorization)).await?;
    Ok(result)
}

pub async fn authorized_snapshot_page(
    pool: &PgPool, run: RunId, digest: &str, page:i64, principal: &auth::Principal,
) -> Result<Value> {
    use db::repos::review_context::snapshot;
    auth::review_context::require_run(principal, run)
        .map_err(|_| review_source_access::AccessError::NotFound)?;
    snapshot::admit_page(pool,run,&principal.id,digest,page).await
}

/// The raw-file route must retain the actual request principal until its
/// physical preview has been assembled and source release is revalidated.
pub struct ArtifactAuthorization {
    pub(crate) receipt: AuthorizationReceipt,
    legacy_seed: Option<(auth::Principal, domain::ids::IdeaId)>,
    diagnostic: Option<(auth::Principal, review_source_access::ideas::diagnostics::DiagnosticRead)>,
}

/// Generic artifact surfaces apply the same transitive source policy as the
/// exact evidence operation, including copied review wrappers.
pub async fn authorize_artifact(
    pool: &PgPool,
    run_id: RunId,
    artifact_id: &str,
    name: &str,
    file_path: &str,
    sha256: Option<&str>,
    principal: &auth::Principal,
) -> Result<ArtifactAuthorization> {
    auth::review_context::require_run(principal, run_id)
        .map_err(|_| review_source_access::AccessError::NotFound)?;
    if file_path == format!("chainworks://runs/{run_id}/diagnostics/{artifact_id}") {
        if principal.class != auth::PrincipalClass::Operator {
            return Err(review_source_access::AccessError::NotFound.into());
        }
        let (read, receipt) = review_source_access::ideas::diagnostics::DiagnosticRead::capture_artifact(
            pool, run_id, &principal.id,
            |origin| auth::review_context::require_run(principal, origin).is_ok(),
            artifact_id, name, sha256,
        ).await?;
        return Ok(ArtifactAuthorization {
            receipt,
            legacy_seed: None,
            diagnostic: Some((principal.clone(), read)),
        });
    }
    let provenance = if file_path.starts_with("chainworks://") {
        review_source_access::workflow_reference_for_uri(pool, run_id, file_path)
            .await?
            .into()
    } else {
        review_source_access::artifact_preview_source(pool, run_id, artifact_id, name, sha256).await?
    };
    let recipient = Recipient::Principal {
        run_id,
        principal_id: principal.id.clone(),
    };
    let legacy_seed = if matches!(provenance, SourceProvenance::LegacyArtifact { .. }) {
        // An unversioned file, including native release JSON, has no immutable
        // producer proof to establish independence from the run's shared Idea.
        let idea = review_source_access::ideas::legacy_artifact_idea(pool, run_id, &principal.id, |origin| {
            auth::review_context::require_run(principal, origin).is_ok()
        }).await?;
        Some((principal.clone(), idea))
    } else {
        None
    };
    let receipt = review_source_access::authorize_sources(pool, &recipient, &[provenance]).await?;
    Ok(ArtifactAuthorization { receipt, legacy_seed, diagnostic: None })
}

pub async fn admit_artifact(pool: &PgPool, authorization: &ArtifactAuthorization) -> Result<()> {
    let receipt = &authorization.receipt;
    if let Some((principal, read)) = &authorization.diagnostic {
        return read.admit_artifact(pool, receipt, |origin| {
            auth::review_context::require_run(principal, origin).is_ok()
        }).await;
    }
    if let Some((principal, idea)) = &authorization.legacy_seed {
        return review_source_access::ideas::admit_legacy_artifact(pool, receipt, *idea, |origin| {
            auth::review_context::require_run(principal, origin).is_ok()
        }).await;
    }
    review_source_access::admit_source_release(
        pool,
        &receipt.recipient,
        &receipt.sources,
        Some(receipt),
    )
    .await?;
    Ok(())
}

/// Global progress is reserved for an unscoped operator; scoped readers see only
/// their authorized run's placement and addressed recovery gaps.
pub async fn storage_readback(pool:&sqlx::PgPool, run:domain::ids::RunId, principal:&auth::Principal) -> anyhow::Result<serde_json::Value> {
    can_project_run_diagnostics(pool,run,principal).await?;
    if principal.class == auth::PrincipalClass::Operator && principal.run_scope.is_none() {
        let mut result=db::review_storage::recovery::readback(pool,run).await?;
        result["admission"]=engine::review_storage_activation::readback(pool).await?;
        Ok(result)
    } else {
        db::review_storage::recovery::readback_run(pool,run).await
    }
}

/// Projects the terminal rollout contract readback for a requested lane, including
/// P115 `review-storage` placement/search/recovery fields when applicable.
pub async fn rollout_contract_readback_for_lane(
    pool: &PgPool,
    run_id: RunId,
    lane: &str,
) -> Result<Option<Value>> {
    let Some(check) = db::repos::rollout_contract_checks::find_terminal_rollout_contract_check_for_run(
        pool,
        run_id.inner(),
    )
    .await?
    else {
        return Ok(None);
    };
    let readback = engine::rollout_contract_preflight::rollout_contract_readback_for_lane(
        pool,
        run_id,
        &check,
        lane,
    )
    .await?;
    Ok(Some(readback))
}

/// Projects the camelCase `graphql` rollout contract readback lane for a run.
pub async fn rollout_contract_readback_graphql(
    pool: &PgPool,
    run_id: RunId,
) -> Result<Option<Value>> {
    rollout_contract_readback_for_lane(pool, run_id, "graphql").await
}

/// Stable storage errors share the MCP code, retry semantics and safe request ID.
pub fn storage_error(ctx:&async_graphql::Context<'_>, error:&anyhow::Error) -> async_graphql::Error {
    use async_graphql::ErrorExtensions;
    let text=error.downcast_ref::<db::review_storage::StorageError>()
        .map(|error|error.code().to_owned()).unwrap_or_else(||error.to_string());
    let code=match text.as_str() {
        "storage_unavailable"|"accepted_data_missing"|"integrity_mismatch"|"not_found"|
        "search_snapshot_expired"|"review_storage_route_changed"|"review_storage_candidate_expired"|
        "search_overloaded"|"list_overloaded"|"search_quality_proof_required"=>text.as_str(),
        "stale_authorization"=>"search_snapshot_expired",
        "invalid_search_request"|"invalid_list_request"=>"invalid_request",
        _=>"storage_unavailable",
    };
    let request_id=ctx.data_opt::<crate::request_id::RequestId>().map(|value|value.0.clone())
        .unwrap_or_else(||uuid::Uuid::new_v4().to_string());
    async_graphql::Error::new(code).extend_with(|_,extensions| {
        extensions.set("code",code);
        extensions.set("retryable",matches!(code,"storage_unavailable"|"search_overloaded"|"list_overloaded"));
        extensions.set("requestId",request_id);
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;
    use db::repos::rollout_contract_checks::{
        self, ProjectionIntegrity, RolloutContractDecision, RolloutContractEnforcementMode,
        RolloutContractLifecycleState, RolloutContractStatus, UpsertRolloutContractCheck,
    };
    use domain::ids::{IdeaId, RunId};

    #[tokio::test]
    async fn graphql_rollout_readback_and_storage_readback_surface_p115_fields() {
        let pool = crate::pg_fixture::registered("").await.unwrap();
        let idea_id = IdeaId::new();
        let run_id = RunId::new();
        db::repos::ideas::insert(
            &pool,
            &domain::idea::Idea {
                id: idea_id,
                title: "P115 GraphQL readback".into(),
                body: "test".into(),
                workspace_root_path: None,
                project_key: None,
                status: domain::idea::IdeaStatus::Active,
                created_at: Utc::now(),
                archived_at: None,
            },
        )
        .await
        .unwrap();
        db::repos::runs::insert(
            &pool,
            &domain::run::Run {
                id: run_id,
                idea_id,
                status: domain::run::RunStatus::Ready,
                workflow_id: "wf-review".into(),
                workflow_title: "Review".into(),
                workspace_root: "/tmp/ws".into(),
                artifact_root: "/tmp/art".into(),
                started_at: Utc::now(),
                completed_at: None,
                cancellation_requested_at: None,
                cancellation_settled_at: None,
                cancellation_settlement_log: None,
                current_state: None,
                workflow_yaml_path: None,
                agent_catalog_yaml_path: None,
                worktree_root: None,
                base_branch: None,
                base_revision: None,
                target_branch: None,
                delivery_configuration_json: None,
                delivery_preflight_json: None,
                workflow_family: None,
                project_key: None,
                risk_class: None,
                stack: None,
                workflow_snapshot_hash: None,
                catalog_snapshot_hash: None,
                workflow_snapshot_json: None,
                catalog_snapshot_json: None,
                drift_detected_at: None,
                drift_details_json: None,
                chainworks_meta_root: None,
                review_routing_json: None,
                closeout_readiness_mode: None,
            },
        )
        .await
        .unwrap();

        rollout_contract_checks::upsert_rollout_contract_check(
            &pool,
            &UpsertRolloutContractCheck {
                id: uuid::Uuid::new_v4(),
                run_id: run_id.inner(),
                proposal_id: "review-storage".to_string(),
                proposal_revision_id: "p115-r1".to_string(),
                proposal_content_hash: "sha256:p115".to_string(),
                contract_object_hash: "sha256:contract-p115".to_string(),
                content_snapshot_id: "artifact-p115".to_string(),
                checker_version: "test-checker".to_string(),
                status: RolloutContractStatus::Pass,
                decision: RolloutContractDecision::Release,
                lifecycle_state: RolloutContractLifecycleState::Terminal,
                enforcement_mode: RolloutContractEnforcementMode::Enforce,
                failure_reasons: vec![],
                diagnostics: vec![],
                waiver: None,
                rollback_disposition: serde_json::json!({
                    "mode": "route_epoch_revert",
                    "data_loss_risk": "none",
                    "steps": ["Revert admission or route epoch."]
                }),
                projection_integrity: ProjectionIntegrity::Valid,
                cutover_policy_revision: Some("review-storage-placement-v1".to_string()),
                redaction_state: "partial".to_string(),
                retry_count: 0,
                preflight_timeout_seconds: 30,
            },
            Utc::now(),
        )
        .await
        .unwrap();

        let graphql = rollout_contract_readback_graphql(&pool, run_id)
            .await
            .unwrap()
            .expect("graphql rollout readback");
        assert_eq!(graphql["sourceLane"], serde_json::json!("graphql"));
        assert_eq!(graphql["status"], serde_json::json!("pass"));
        assert_eq!(graphql["backendDecision"], serde_json::json!("release"));
        for snake in engine::rollout_contract_preflight::REVIEW_STORAGE_READBACK_FIELDS {
            let camel = engine::rollout_contract_preflight::review_storage_readback_camel_key(snake);
            assert!(
                graphql.as_object().unwrap().contains_key(camel),
                "graphql lane missing camelCase key {camel} for {snake}"
            );
        }
        assert_eq!(
            graphql["newPostgresqlAdmissionEnabled"],
            serde_json::json!(false)
        );
        assert_eq!(
            graphql["historySearchAdmissionEnabled"],
            serde_json::json!(false)
        );

        let operator = auth::Principal::new("op-1", auth::PrincipalClass::Operator);
        let storage = storage_readback(&pool, run_id, &operator).await.unwrap();
        assert_eq!(
            storage["admission"]["new_postgresql_admission_enabled"],
            serde_json::json!(false)
        );
        assert_eq!(
            storage["admission"]["history_search_admission_enabled"],
            serde_json::json!(false)
        );
        assert!(storage["admission"]["native_behavioral_gate_status"].is_string());
        assert!(storage["admission"]["placement_trial_status"].is_string());
    }
}

#[cfg(test)]
mod policy_race_tests {
    #[derive(Default)] struct Query;
    #[async_graphql::Object]
    impl Query {
        async fn search_race(&self,ctx:&async_graphql::Context<'_>)->async_graphql::Result<bool>{
            Err(super::storage_error(ctx,&db::repos::review_source_access::AccessError::StaleAuthorization.into()))
        }
    }
    #[tokio::test]
    async fn policy_race_has_snapshot_expired_code_and_request_id(){
        let schema=async_graphql::Schema::build(Query,async_graphql::EmptyMutation,async_graphql::EmptySubscription).finish();
        let result=schema.execute("{ searchRace }").await;
        let error=&result.errors[0];
        assert_eq!(error.message,"search_snapshot_expired");
        let ext=error.extensions.as_ref().unwrap();
        assert_eq!(ext.get("retryable"),Some(&async_graphql::Value::Boolean(false)));
        assert!(ext.get("requestId").is_some());
    }
}
