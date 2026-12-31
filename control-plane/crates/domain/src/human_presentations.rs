//! P116: the digest covers saved manifest bytes, never a reconstructed JSON value.
use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub const MANIFEST_SCHEMA: &str = "human-presentation-manifest.v1";
pub const TEXT_RENDERER: &str = "p116_text.v1";
pub const DISCLOSURE_POLICY: &str = "operator_run_scope.v1";
pub const MAX_MANIFEST_BYTES: usize = 256 * 1024;
pub const MAX_COMPONENT_BYTES: u64 = 64 * 1024 * 1024;
pub const MAX_PARTS: usize = 128;
pub const MAX_IMMUTABLE_INPUTS: usize = 32;
pub const PRESENTATION_PART_ID: &str = "presentation";
/// The only gate that can freeze an immutable presentation contract.
pub const IMMUTABLE_GATE: &str = "state_6_implementation_approval";
pub const IMMUTABLE_REQUIRED_INPUTS: &[&str] = &[
    "proposal_current",
    "proposal_review_summary",
    "proposal_decomposition_plan",
    "score_lift_backlog",
];

fn valid_part_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 256 && !id.chars().any(char::is_control)
}

/// Each accepted input becomes a saved part alongside the generated presentation.
pub fn validate_immutable_inputs(inputs: &[String]) -> Result<(), PresentationError> {
    if inputs.len() > MAX_IMMUTABLE_INPUTS {
        return Err(PresentationError::UnsupportedContract);
    }
    let mut names = BTreeSet::new();
    for name in inputs {
        if !valid_part_id(name) || name == PRESENTATION_PART_ID || !names.insert(name.as_str()) {
            return Err(PresentationError::UnsupportedContract);
        }
    }
    if !IMMUTABLE_REQUIRED_INPUTS
        .iter()
        .all(|id| names.contains(id))
    {
        return Err(PresentationError::UnsupportedContract);
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PresentationContract {
    Legacy,
    ImmutableV1,
}

impl PresentationContract {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Legacy => "legacy",
            Self::ImmutableV1 => "immutable_v1",
        }
    }
}

#[derive(Debug, Clone, thiserror::Error, PartialEq, Eq)]
pub enum PresentationError {
    #[error(
        "PRESENTATION_CONTEXT_REQUIRED: open and verify this presentation with a supported client"
    )]
    ContextRequired,
    #[error("APPROVAL_VERSION_CONFLICT: approval presentation has changed")]
    VersionConflict,
    #[error("APPROVAL_CONTRACT_MISMATCH: presentation context does not match the frozen contract")]
    ContractMismatch,
    #[error("IDEMPOTENCY_CONFLICT: request identity was used for a different decision")]
    IdempotencyConflict,
    #[error("APPROVAL_NOT_ACTIONABLE: this approval already has a decision")]
    NotActionable,
    #[error(
        "PRESENTATION_UNAVAILABLE: saved material is missing or failed integrity verification"
    )]
    Unavailable,
    #[error("PRESENTATION_PREPARING: required accepted inputs are not ready")]
    Preparing,
    #[error("PRESENTATION_NOT_FOUND: material is unavailable in this scope")]
    NotFound,
    #[error("UNSUPPORTED_PRESENTATION_CONTRACT")]
    UnsupportedContract,
    #[error("INVALID_PRESENTATION_MANIFEST")]
    InvalidManifest,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct PinnedInput {
    pub name: String,
    pub generation: i64,
    pub sha256: String,
    pub source_stage_execution_id: String,
    pub iteration: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct HumanPart {
    pub id: String,
    pub name: String,
    pub mime_type: String,
    pub length: u64,
    pub sha256: String,
    pub required: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct HumanManifest {
    pub schema_version: String,
    pub version_id: String,
    pub run_id: String,
    pub approval_id: Option<String>,
    pub request_version: Option<i64>,
    pub stage_execution_id: String,
    pub stage_id: String,
    pub iteration: i64,
    pub proposal_sha256: Option<String>,
    pub question: String,
    pub parts: Vec<HumanPart>,
    pub playback_order: Vec<String>,
    pub dependencies: Vec<String>,
    pub inputs: Vec<PinnedInput>,
    pub renderer_version: String,
    pub disclosure_policy_version: String,
}

pub fn sha256(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

pub fn is_sha256(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

pub fn contract_from_snapshot(
    snapshot: Option<&str>,
    stage_id: &str,
) -> Result<PresentationContract, PresentationError> {
    let Some(raw) = snapshot else {
        return Ok(PresentationContract::Legacy);
    };
    let value: serde_json::Value =
        serde_json::from_str(raw).map_err(|_| PresentationError::UnsupportedContract)?;
    // Canonical workflow snapshots keep states beside workflow metadata.
    // Also accept the older enclosing-workflow form without preferring metadata.
    let states = value
        .get("states")
        .or_else(|| value.get("workflow").and_then(|w| w.get("states")));
    let state = states.and_then(|s| s.get(stage_id));
    match state.and_then(|s| s.get("presentation_contract")) {
        None => Ok(PresentationContract::Legacy),
        Some(serde_json::Value::String(s)) if s == "legacy" => Ok(PresentationContract::Legacy),
        Some(serde_json::Value::String(s)) if s == "immutable_v1" => {
            Ok(PresentationContract::ImmutableV1)
        }
        _ => Err(PresentationError::UnsupportedContract),
    }
}

pub fn verify_manifest(
    bytes: &[u8],
    expected_sha256: &str,
) -> Result<HumanManifest, PresentationError> {
    if bytes.len() > MAX_MANIFEST_BYTES
        || !is_sha256(expected_sha256)
        || sha256(bytes) != expected_sha256
    {
        return Err(PresentationError::Unavailable);
    }
    let manifest: HumanManifest =
        serde_json::from_slice(bytes).map_err(|_| PresentationError::InvalidManifest)?;
    if manifest.schema_version != MANIFEST_SCHEMA
        || manifest.version_id.is_empty()
        || manifest.run_id.is_empty()
        || manifest.parts.is_empty()
        || manifest.parts.len() > MAX_PARTS
        || manifest.playback_order.is_empty()
        || manifest.renderer_version.is_empty()
        || manifest.disclosure_policy_version != DISCLOSURE_POLICY
        || manifest.approval_id.is_some() != manifest.request_version.is_some()
        || manifest.request_version.is_some_and(|v| v < 1)
        || manifest
            .proposal_sha256
            .as_deref()
            .is_some_and(|h| !is_sha256(h))
    {
        return Err(PresentationError::InvalidManifest);
    }
    let mut ids = BTreeSet::new();
    let mut total = 0u64;
    for part in &manifest.parts {
        total = total.saturating_add(part.length);
        if !valid_part_id(&part.id)
            || part.name.is_empty()
            || part.mime_type.is_empty()
            || !is_sha256(&part.sha256)
            || total > MAX_COMPONENT_BYTES
            || !ids.insert(part.id.as_str())
        {
            return Err(PresentationError::InvalidManifest);
        }
    }
    let mut references = BTreeSet::new();
    for id in manifest.playback_order.iter().chain(&manifest.dependencies) {
        if !references.insert(id.as_str())
            || !manifest.parts.iter().any(|p| &p.id == id && p.required)
        {
            return Err(PresentationError::InvalidManifest);
        }
    }
    let mut inputs = BTreeSet::new();
    for input in &manifest.inputs {
        if input.name.is_empty()
            || input.generation < 1
            || !is_sha256(&input.sha256)
            || input.source_stage_execution_id.is_empty()
            || !inputs.insert(input.name.as_str())
        {
            return Err(PresentationError::InvalidManifest);
        }
    }
    Ok(manifest)
}

pub fn verify_components(
    manifest: &HumanManifest,
    bodies: &BTreeMap<String, Vec<u8>>,
) -> Result<(), PresentationError> {
    for part in &manifest.parts {
        match bodies.get(&part.id) {
            None if part.required => return Err(PresentationError::Unavailable),
            Some(body) if body.len() as u64 != part.length || sha256(body) != part.sha256 => {
                return Err(PresentationError::Unavailable)
            }
            _ => {}
        }
    }
    Ok(())
}
