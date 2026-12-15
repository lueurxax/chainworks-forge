use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct GraphqlBinding {
    pub mutation_name: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct McpBinding {
    pub tool_name: String,
    pub subject_kind: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct OperatorActionEntry {
    pub action_id: String,
    pub description: String,
    pub graphql: Option<GraphqlBinding>,
    pub mcp: Option<McpBinding>,
    pub ui_operator_graphql_allowed: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct OperatorActionRoutingRegistry {
    pub schema_version: u32,
    pub entries: Vec<OperatorActionEntry>,
    pub ui_operator_allowed_mutations: Vec<String>,
    pub ui_operator_forbidden_mutations: Vec<String>,
}

impl OperatorActionRoutingRegistry {
    pub fn build() -> Self {
        let entry = |id: &str, desc: &str, gql: Option<&str>, mcp: &str, subj: Option<&str>, ok| {
            OperatorActionEntry {
                action_id: id.into(),
                description: desc.into(),
                graphql: gql.map(|m| GraphqlBinding {
                    mutation_name: m.into(),
                }),
                mcp: Some(McpBinding {
                    tool_name: mcp.into(),
                    subject_kind: subj.map(Into::into),
                }),
                ui_operator_graphql_allowed: ok,
            }
        };
        let entries = vec![
            entry(
                "approve_stage_approval",
                "Approve a pending stage approval gate",
                Some("approveApproval"),
                "approvals.resolve",
                Some("stage_approval"),
                true,
            ),
            entry(
                "reject_stage_approval",
                "Reject a pending stage approval gate with reason",
                Some("rejectApproval"),
                "approvals.resolve",
                Some("stage_approval"),
                true,
            ),
            entry(
                "resolve_lead_mediation_confirmation",
                "Resolve a lead mediation confirmation",
                None,
                "approvals.resolve",
                Some("lead_mediation_confirmation"),
                false,
            ),
            entry(
                "start_run",
                "Start a new workflow run",
                Some("startRun"),
                "runs.start",
                None,
                false,
            ),
            entry(
                "cancel_run",
                "Cancel an active run",
                Some("cancelRun"),
                "runs.cancel",
                None,
                false,
            ),
            entry(
                "retry_stage",
                "Retry a failed or rejected stage",
                Some("retryStage"),
                "stages.retry",
                None,
                false,
            ),
            entry(
                "resolve_workflow_conflict",
                "Resolve a workflow conflict by selecting a transition",
                None,
                "workflow_conflicts.resolve",
                None,
                false,
            ),
            entry(
                "override_legacy_discovery_policy",
                "Override legacy discovery policy for a stage",
                Some("overrideLegacyDiscoveryPolicy"),
                "legacy_discovery_override_create",
                None,
                false,
            ),
        ];
        let collect = |allowed: bool| -> Vec<String> {
            entries
                .iter()
                .filter(|e| e.ui_operator_graphql_allowed == allowed)
                .filter_map(|e| e.graphql.as_ref().map(|g| g.mutation_name.clone()))
                .collect()
        };
        Self {
            schema_version: 1,
            ui_operator_allowed_mutations: collect(true),
            ui_operator_forbidden_mutations: collect(false),
            entries,
        }
    }

    pub fn is_ui_operator_mutation_allowed(&self, mutation_name: &str) -> bool {
        self.ui_operator_allowed_mutations
            .iter()
            .any(|m| m == mutation_name)
    }

    pub fn to_generated_export(&self) -> serde_json::Value {
        serde_json::to_value(self).expect("registry serializes")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registry_builds_with_expected_entries() {
        let r = OperatorActionRoutingRegistry::build();
        assert!(r.entries.len() >= 8 && r.schema_version == 1);
    }

    #[test]
    fn ui_operator_allowed_mutations_are_exactly_two() {
        assert_eq!(
            OperatorActionRoutingRegistry::build().ui_operator_allowed_mutations,
            vec!["approveApproval", "rejectApproval"]
        );
    }

    #[test]
    fn ui_operator_forbidden_mutations_exclude_approval() {
        let forbidden = OperatorActionRoutingRegistry::build().ui_operator_forbidden_mutations;
        assert!(forbidden.contains(&"startRun".to_string()));
        assert!(forbidden.contains(&"cancelRun".to_string()));
        assert!(!forbidden.contains(&"approveApproval".to_string()));
    }

    #[test]
    fn is_ui_operator_mutation_allowed_checks() {
        let r = OperatorActionRoutingRegistry::build();
        for m in ["approveApproval", "rejectApproval"] {
            assert!(r.is_ui_operator_mutation_allowed(m));
        }
        for m in ["startRun", "cancelRun", "retryStage"] {
            assert!(!r.is_ui_operator_mutation_allowed(m));
        }
    }

    #[test]
    fn registry_export_roundtrips() {
        let r = OperatorActionRoutingRegistry::build();
        let round: OperatorActionRoutingRegistry =
            serde_json::from_value(r.to_generated_export()).expect("deserializes");
        assert_eq!(
            (round.schema_version, round.ui_operator_allowed_mutations),
            (1, r.ui_operator_allowed_mutations)
        );
    }
}
