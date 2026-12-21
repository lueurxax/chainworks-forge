//! Validate artifact references before an archive is installed and again
//! at startup. A matching body hash alone cannot authorize a different
//! stage, agent, generation or artifact path.
use anyhow::{ensure, Context, Result};
use serde_json::Value;
use std::collections::{HashMap, HashSet};

pub(super) struct Inventory<'a> {
    guards: HashMap<(&'a str, &'a str), &'a Value>,
    versions: HashMap<(&'a str, i64, &'a str), &'a Value>,
    assigned: HashSet<String>,
}

impl<'a> Inventory<'a> {
    pub(super) fn load(guards: &'a [Value], versions: &'a [Value]) -> Result<Self> {
        let mut identities = HashMap::new();
        for row in guards {
            let relation = row["relation"].as_str().context("missing_guard_relation")?;
            if !matches!(
                relation,
                "control_artifacts"
                    | "control_artifact_metadata"
                    | "control_stage_executions"
                    | "control_agent_executions"
            ) {
                continue;
            }
            let id = row["identity"]
                .as_str()
                .context("missing_artifact_identity")?;
            ensure!(
                identities.insert((relation, id), &row["facts"]).is_none(),
                "duplicate_artifact_identity"
            );
        }
        for (&(relation, id), &row) in &identities {
            if relation == "control_artifacts" {
                let meta = identities
                    .get(&("control_artifact_metadata", id))
                    .context("missing_artifact_metadata")?;
                ensure!(
                    row["id"] == id
                        && row["run_id"].is_string()
                        && row["name"].is_string()
                        && ["id", "run_id", "name", "checksum_sha256"]
                            .iter()
                            .all(|k| row.get(*k).is_some() && row.get(*k) == meta.get(*k))
                        && matches!(meta["is_pinned"].as_i64(), Some(0 | 1)),
                    "artifact_metadata_mismatch"
                );
            } else if relation == "control_artifact_metadata" {
                ensure!(
                    identities.contains_key(&("control_artifacts", id)),
                    "missing_artifact_identity"
                );
            }
        }
        let mut outputs = HashMap::new();
        for version in versions {
            let key = (
                version["run_id"].as_str().context("missing_artifact_run")?,
                version["generation"]
                    .as_i64()
                    .context("missing_artifact_generation")?,
                version["name"].as_str().context("missing_artifact_name")?,
            );
            ensure!(
                outputs.insert(key, version).is_none(),
                "duplicate_artifact_version"
            );
        }
        Ok(Self {
            guards: identities,
            versions: outputs,
            assigned: HashSet::new(),
        })
    }

    pub(super) fn check(
        &mut self,
        run: &str,
        agent: &str,
        generation: &Value,
        terminal: &Value,
    ) -> Result<()> {
        let output = &terminal["publication"];
        let ids = output["artifact_ids"]
            .as_object()
            .context("missing_artifact_ids")?;
        let versions = output["versions"]
            .as_array()
            .context("missing_artifact_versions")?;
        let number = generation["generation"]
            .as_i64()
            .context("missing_artifact_generation")?;
        let mut seen = 0;
        for version in versions {
            let name = version["name"].as_str().context("missing_artifact_name")?;
            let Some(schema) = terminal["schemas"].get(name) else {
                continue;
            };
            let id = ids
                .get(name)
                .and_then(Value::as_str)
                .context("missing_artifact_id")?;
            let meta = self
                .guards
                .get(&("control_artifact_metadata", id))
                .context("missing_artifact_metadata")?;
            let original = self
                .versions
                .get(&(run, number, name))
                .context("missing_artifact_version")?;
            let source = self
                .guards
                .get(&("control_agent_executions", agent))
                .context("missing_artifact_agent")?;
            let stage_id = generation["stage_execution_id"]
                .as_str()
                .context("missing_artifact_stage")?;
            let stage = self
                .guards
                .get(&("control_stage_executions", stage_id))
                .context("missing_artifact_stage")?;
            ensure!(
                self.assigned.insert(id.to_owned())
                    && meta["run_id"] == run
                    && meta["name"] == name
                    && meta["agent_execution_id"] == agent
                    && source["id"] == agent
                    && source["stage_execution_id"] == stage_id
                    && stage["id"] == stage_id
                    && stage["run_id"] == run
                    && meta["stage_id"] == stage["stage_id"]
                    && meta["agent_id"] == source["agent_id"]
                    && meta["provider"] == source["provider"]
                    && meta["model"] == source["model"]
                    && meta["created_at"] == generation["created_at"]
                    && meta["contract_id"] == schema[0]
                    && meta["format"] == schema[1]
                    && meta["size_bytes"] == version["size_bytes"]
                    && meta["checksum_sha256"] == version["sha256"]
                    && original["sha256"] == version["sha256"]
                    && meta["file_path"]
                        == format!("chainworks://runs/{run}/workflow-outputs/{number}/{name}"),
                "publication_artifact_mismatch"
            );
            seen += 1;
        }
        ensure!(seen == ids.len(), "unexpected_artifact_identity");
        Ok(())
    }
}
