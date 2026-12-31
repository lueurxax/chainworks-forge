use async_graphql::*;
use auth;
use db::repos::{
    human_presentations::approvals::{self as presentations, ContextReadback},
    projections::ApprovalInboxRow,
};
use domain::{approval::Approval, human_presentations::PresentationError};
use std::sync::Arc;

use crate::types::p031::{GqlDisabledReasonCode, GqlFreshnessState, GqlWritePathState};

/// The presentation this caller may see. `visible` is false when a source of
/// the saved version is denied to them.
#[derive(Clone, Debug)]
struct ApprovalPresentation {
    contract: &'static str,
    context: Option<ContextReadback>,
    visible: bool,
}

#[derive(SimpleObject, Clone, Debug)]
#[graphql(complex)]
pub struct GqlApproval {
    pub id: ID,
    pub run_id: ID,
    pub stage_id: String,
    pub decision: String,
    pub requested_at: String,
    pub decided_at: Option<String>,
    pub comment: Option<String>,
    pub expires_at: Option<String>,
    pub freshness_state: GqlFreshnessState,
    pub disabled_reason_code: Option<GqlDisabledReasonCode>,
    pub write_path_state: GqlWritePathState,
    pub diagnostic_id: Option<String>,
    pub server_debug_detail: Option<String>,
    /// P072: Server-authored list of actions available for this approval.
    /// Possible values: "approve", "reject". Empty when not actionable.
    pub available_actions: Vec<String>,
    /// P072: Reason why actions are disabled, if any.
    pub disabled_reason: Option<String>,
    /// P072: Monotonic version for read-your-writes settlement tracking.
    pub settlement_version: Option<i64>,
    /// One read and one source admission serve every presentation field.
    #[graphql(skip)]
    presentation: Arc<tokio::sync::OnceCell<ApprovalPresentation>>,
}

#[ComplexObject]
impl GqlApproval {
    async fn presentation_contract(&self, ctx: &Context<'_>) -> Result<&str> {
        Ok(self.presentation(ctx).await?.contract)
    }

    async fn request_version(&self, ctx: &Context<'_>) -> Result<Option<i64>> {
        Ok(self.presentation(ctx).await?.context.as_ref().map(|c| c.request_version))
    }

    async fn bundle_sha256(&self, ctx: &Context<'_>) -> Result<Option<String>> {
        let context = self.presentation(ctx).await?.context.as_ref();
        Ok(context.and_then(|c| c.bundle_sha256.clone()))
    }

    async fn human_file_version_id(&self, ctx: &Context<'_>) -> Result<Option<ID>> {
        let context = self.presentation(ctx).await?.context.as_ref();
        Ok(context.and_then(|c| c.version_id.clone()).map(ID))
    }

    async fn presentation_state(&self, ctx: &Context<'_>) -> Result<&str> {
        let presentation = self.presentation(ctx).await?;
        Ok(match (&presentation.context, presentation.contract) {
            (Some(context), _) => &context.state,
            (None, "legacy") => "legacy",
            (None, "immutable_v1") if presentation.visible => "preparing",
            _ => "unavailable",
        })
    }
}

impl GqlApproval {
    async fn presentation(&self, ctx: &Context<'_>) -> Result<&ApprovalPresentation> {
        self.presentation.get_or_try_init(|| self.read_presentation(ctx)).await
    }

    async fn read_presentation(&self, ctx: &Context<'_>) -> Result<ApprovalPresentation> {
        crate::schema::require_operator_read(ctx).await?;
        let principal = ctx.data::<auth::Principal>()?;
        let run = self.run_id.parse().map_err(|_| Error::new("not_found"))?;
        auth::review_context::require_run(principal, run).map_err(Error::new)?;
        let pool = ctx.data::<sqlx::PgPool>()?;
        let unavailable = |_| Error::new("material_unavailable");
        let contract = match presentations::contract(pool, &self.id).await {
            Ok(contract) => contract.as_str(),
            // The frozen plan names a contract this server cannot honour.
            Err(error) if error.is::<PresentationError>() => "unsupported",
            Err(error) => return Err(unavailable(error)),
        };
        let mut presentation = ApprovalPresentation { contract, context: None, visible: true };
        if contract == "unsupported" {
            return Ok(presentation);
        }
        let mut context = presentations::readback(pool, &self.id).await.map_err(unavailable)?;
        if let Some(version) = context.as_ref().and_then(|c| c.version_id.as_deref()) {
            match presentations::admit_metadata_release(pool, run, version, &principal.id).await {
                Ok(()) => {}
                Err(error) if error.is::<PresentationError>() => {
                    presentation.visible = false;
                    return Ok(presentation);
                }
                Err(error) => return Err(unavailable(error)),
            }
        }
        // A version that is being replaced must not be offered for a decision.
        if let Some(context) = context.as_mut().filter(|c| c.state != "ready") {
            context.version_id = None;
            context.bundle_sha256 = None;
        }
        presentation.context = context;
        Ok(presentation)
    }

    /// Drop a row that names a run or a source this caller may not see, and
    /// disable the actions of a gate whose material is not ready.
    pub(crate) async fn visible(mut self, ctx: &Context<'_>) -> Result<Option<Self>> {
        let principal = ctx.data::<auth::Principal>()?;
        let run = self.run_id.parse().map_err(|_| Error::new("not_found"))?;
        if auth::review_context::require_run(principal, run).is_err() {
            return Ok(None);
        }
        let presentation = self.presentation(ctx).await?;
        if !presentation.visible {
            return Ok(None);
        }
        let ready = presentation.contract == "legacy"
            || presentation.context.as_ref().is_some_and(|c| c.state == "ready");
        if !ready {
            self.available_actions.clear();
            self.write_path_state = GqlWritePathState::WritePathNotAvailable;
            self.disabled_reason =
                Some("Saved approval material is being prepared or is unavailable.".into());
        }
        Ok(Some(self))
    }
}

impl From<Approval> for GqlApproval {
    fn from(a: Approval) -> Self {
        use domain::approval::ApprovalDecision;

        let diagnostic_id = a.id.to_string();
        let is_actionable = matches!(
            a.decision,
            ApprovalDecision::Pending | ApprovalDecision::Requested
        );
        // P072: available_actions reflects server-side actionability.
        let available_actions = if is_actionable {
            vec!["approve".to_string(), "reject".to_string()]
        } else {
            vec![]
        };
        let (disabled_reason_code, write_path_state, disabled_reason) =
            approval_actionability_fields(is_actionable, &a.decision.to_string());
        GqlApproval {
            id: ID(diagnostic_id.clone()),
            run_id: ID(a.run_id.to_string()),
            stage_id: a.stage_id,
            decision: a.decision.to_string(),
            requested_at: a.requested_at.to_rfc3339(),
            decided_at: a.decided_at.map(|t| t.to_rfc3339()),
            comment: a.comment,
            expires_at: a.expires_at.map(|t| t.to_rfc3339()),
            freshness_state: GqlFreshnessState::Live,
            disabled_reason_code,
            write_path_state,
            diagnostic_id: Some(diagnostic_id),
            server_debug_detail: None,
            available_actions,
            disabled_reason,
            settlement_version: None,
            presentation: Arc::default(),
        }
    }
}

impl From<ApprovalInboxRow> for GqlApproval {
    fn from(r: ApprovalInboxRow) -> Self {
        let diagnostic_id = r.id.clone();
        let is_actionable = r.decision == "pending" || r.decision == "requested";
        // P072: available_actions reflects server-side actionability.
        let available_actions = if is_actionable {
            vec!["approve".to_string(), "reject".to_string()]
        } else {
            vec![]
        };
        let (disabled_reason_code, write_path_state, disabled_reason) =
            approval_actionability_fields(is_actionable, &r.decision);
        GqlApproval {
            id: ID(r.id),
            run_id: ID(r.run_id),
            stage_id: r.stage_id,
            decision: r.decision,
            requested_at: r.requested_at,
            decided_at: r.decided_at,
            comment: r.comment,
            expires_at: r.expires_at,
            freshness_state: GqlFreshnessState::Live,
            disabled_reason_code,
            write_path_state,
            diagnostic_id: Some(diagnostic_id),
            server_debug_detail: None,
            available_actions,
            disabled_reason,
            settlement_version: None,
            presentation: Arc::default(),
        }
    }
}

fn approval_actionability_fields(
    is_actionable: bool,
    decision: &str,
) -> (
    Option<GqlDisabledReasonCode>,
    GqlWritePathState,
    Option<String>,
) {
    if is_actionable {
        (None, GqlWritePathState::Available, None)
    } else {
        (
            Some(GqlDisabledReasonCode::UnsupportedAction),
            GqlWritePathState::WritePathNotAvailable,
            Some(format!("approval already {decision}")),
        )
    }
}

/// Map a P081 boundary denial reason_code string to the correct GqlDisabledReasonCode.
fn boundary_reason_to_disabled_code(reason_code: &str) -> GqlDisabledReasonCode {
    match reason_code {
        "APPROVAL_NOT_ACTIONABLE" => GqlDisabledReasonCode::ApprovalNotActionable,
        "OBSERVER_SCOPE" => GqlDisabledReasonCode::ObserverScope,
        "NON_APPROVAL_MUTATION" => GqlDisabledReasonCode::NonApprovalMutation,
        "CAPABILITY_OUT_OF_SCOPE" => GqlDisabledReasonCode::CapabilityOutOfScope,
        _ => GqlDisabledReasonCode::UnsupportedAction,
    }
}

impl GqlApproval {
    /// P081 Phase 4: Apply BoundaryPolicy actionability filtering.
    /// If the caller's graphql_mutation row enforces a deny, clear available_actions.
    /// Shadow mode logs but does not remove actionability (non-enforcing).
    pub fn with_boundary_actionability(
        mut self,
        caller_class: &str,
        decision: &auth::boundary::PolicyDecision,
    ) -> Self {
        let enforced_denial = match decision {
            auth::boundary::PolicyDecision::Deny { reason_code, .. } => Some(reason_code.clone()),
            auth::boundary::PolicyDecision::Shadow { matched_decision } => {
                // Shadow: log but do not enforce actionability restriction.
                if let auth::boundary::PolicyDecision::Deny {
                    reason_code,
                    row_id,
                    ..
                } = matched_decision.as_ref()
                {
                    tracing::debug!(
                        caller_class,
                        transport = "graphql_mutation",
                        reason_code = %reason_code,
                        row_id = ?row_id,
                        "BoundaryPolicy shadow: matrix would restrict approval actionability"
                    );
                }
                None
            }
            auth::boundary::PolicyDecision::Allow { .. }
            | auth::boundary::PolicyDecision::LegacyPassthrough => None,
        };

        if let Some(reason_code) = enforced_denial {
            // SEC-P081-003: Detail logged server-side; not exposed on the wire.
            tracing::debug!(
                caller_class,
                denial_reason = %reason_code,
                "BoundaryPolicy enforced: approval actionability denied"
            );
            db::metrics::record_p081_approval_actionability_false(caller_class, None, &reason_code);
            self.available_actions = vec![];
            self.write_path_state = GqlWritePathState::WritePathNotAvailable;
            self.disabled_reason = Some(format!("boundary policy: {reason_code}"));
            self.disabled_reason_code = Some(boundary_reason_to_disabled_code(&reason_code));
        }
        self
    }
}
