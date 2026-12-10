//! The bounded text transport accepts the retained proposal JSON contract as a
//! single document. It never searches untrusted response text for markers.
use anyhow::{ensure, Context, Result};
use domain::{discovery::ExpectedOutputSpec, xcode_contract::parse_unique_json};
use serde_json::Value;

use crate::{DiscoveredArtifact, DiscoveredArtifactSourceKind};

const REFINEMENT_OUTPUTS: [&str; 3] = [
    "proposal_current",
    "proposal_revision_summary",
    "proposal_feedback_coverage",
];
const AMENDMENT_OUTPUT: &str = "proposal_draft_amendment";
const MAX_OUTPUT: u64 = 256 * 1024;
const MAX_TOTAL: u64 = 512 * 1024;

pub(super) fn parse(text: &str, specs: &[ExpectedOutputSpec]) -> Result<Vec<DiscoveredArtifact>> {
    // parse_unique_json bounds the document to 1 MiB and rejects duplicate
    // keys at any depth before converting them to a map.
    let Value::Object(mut envelope) = parse_unique_json(text.as_bytes())? else {
        anyhow::bail!("ollama_text_output_envelope");
    };
    ensure!(envelope.len() == 1, "ollama_text_output_envelope");
    let Some(Value::Object(outputs)) = envelope.remove("CHAINWORKS_OUTPUT") else {
        anyhow::bail!("ollama_text_output_envelope");
    };
    let refinement = outputs.len() == REFINEMENT_OUTPUTS.len()
        && REFINEMENT_OUTPUTS
            .iter()
            .all(|name| outputs.contains_key(*name));
    let amendment =
        specs.is_empty() && outputs.len() == 1 && outputs.contains_key(AMENDMENT_OUTPUT);
    ensure!(refinement || amendment, "ollama_text_output_names");

    let mut remaining = specs.iter().fold(MAX_TOTAL, |limit, spec| {
        limit.min(spec.aggregate_acceptance_cap_bytes)
    });
    outputs
        .into_iter()
        .map(|(name, value)| {
            let mut cap = MAX_OUTPUT;
            if !specs.is_empty() {
                let spec = specs
                    .iter()
                    .find(|spec| spec.output_name == name)
                    .context("ollama_text_output_scope")?;
                cap = cap.min(spec.max_bytes);
            }
            let content = match value {
                Value::String(text) => text.into_bytes(),
                value @ Value::Object(_) => serde_json::to_vec(&value)?,
                _ => anyhow::bail!("ollama_text_output_value"),
            };
            let size = content.len() as u64;
            ensure!(
                size > 0 && size <= cap && size <= remaining,
                "ollama_text_output_size"
            );
            remaining -= size;
            Ok(DiscoveredArtifact {
                name,
                content,
                source_path: None,
                source_kind: DiscoveredArtifactSourceKind::ChainworksOutput,
            })
        })
        .collect()
}
