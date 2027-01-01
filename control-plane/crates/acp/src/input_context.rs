//! The prompt of one invocation and the accepted records it may read. Inputs
//! come from the database and travel inside the request, never as files.
use anyhow::{ensure, Context, Result};
use domain::ids::RunId;
use serde::{Deserialize, Serialize};

pub const MAX_PROMPT_BYTES: usize = 64 * 1024;
pub const MAX_SOURCE_BYTES: u64 = 16 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InputManifest {
    run_id: RunId,
    /// Populated from the verified store at dispatch. Never reconstructed from provider text.
    #[serde(skip)]
    records: Vec<WorkflowInput>,
    #[serde(skip)]
    review_external_waits: Option<serde_json::Value>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct WorkflowInput {
    pub name: String,
    pub generation: i64,
    pub sha256: String,
    pub content: String,
}

impl InputManifest {
    pub fn from_workflow_records(run_id: RunId, records: Vec<WorkflowInput>) -> Self {
        Self { run_id, records, review_external_waits: None }
    }
    /// Attach the writer's wait list to the immutable record binding. This is
    /// separate from the record list, so the exact seven/eight input identities
    /// and bytes are preserved on subsequent ACP turns.
    pub fn bind_review_writer(&mut self, pass: &str) -> Result<()> { use serde_json::{json, Value}; let backlog = self.records.iter().find(|r| r.name == "score_lift_backlog")
            .context("input_context_review_backlog_missing")?;
        let body: Value = serde_json::from_str(&backlog.content).context("input_context_review_backlog_invalid")?; ensure!(body["review_pass_id"] == pass,
            "input_context_review_backlog_pass_changed"); let mut waits = Vec::new(); for (index, item) in body["items"].as_array()
            .context("input_context_review_items_missing")?.iter().enumerate() { if !domain::review_context::ReviewObligation::is_external_wait(item) {
                continue; } let mut wait = json!({"id":item["id"], "item_revision":item["item_revision"].as_i64().unwrap_or(1),
                "source_review_pass_id":item["source_review_pass_id"].as_str().unwrap_or(pass),"pointer":format!("/items/{index}")});
            // Older accepted rows may omit these values. Only copy what the
            // pinned item actually states; its pointer exposes the exact record.
            for field in ["owner_class", "owner", "resume_when"] { if let Some(value) = item.get(field) { wait[field] = value.clone(); }} waits.push(wait); }
        self.review_external_waits = Some(json!({"source":{"run_id":self.run_id,"name":backlog.name,
            "producing_generation":backlog.generation,"source_sha256":backlog.sha256},"items":waits}),); Ok(()) }
    pub fn review_external_waits(&self) -> Option<&serde_json::Value> { self.review_external_waits.as_ref() }
    pub(crate) fn source_only_for_run(&self, run: RunId) -> bool { self.run_id == run }
    pub fn workflow_records(&self) -> &[WorkflowInput] { &self.records }
}

fn text_block(text: impl Into<serde_json::Value>) -> serde_json::Value { serde_json::json!({"type": "text", "text": text.into()}) }
pub(crate) fn prompt_blocks(req: &crate::ExecutionRequest) -> Vec<serde_json::Value> { let mut blocks = vec![text_block(req.prompt.as_str())];
    if let Some(manifest) = req.input_manifest.as_ref() { blocks.extend(manifest.records.iter().map(|record| {
                text_block(serde_json::json!({"forge_workflow_input": record}).to_string()) })); if let Some(waits) = manifest.review_external_waits() {
            blocks.push(text_block(serde_json::json!({"forge_review_external_waits": waits}).to_string(),)); }} blocks }
/// Validate the fully assembled request before adapter lookup, launch, or reuse.
/// Diagnostics deliberately contain no input contents or filesystem paths.
pub fn validate_request(req: &crate::ExecutionRequest) -> Result<()> { validate_request_inner(req).map_err(|error| { let diagnostic = error.to_string();
        let now = chrono::Utc::now().to_rfc3339(); let receipt = crate::AcpRuntimeReceipt { schema_version: 1, transport_family: "acp".into(),
            provider: req.provider.clone(), model: req.model.clone(), provider_session_id: None, session_generation_id: req.session_generation_id.clone(),
            status: "failed".into(), failure_phase: Some("input_context_preflight".into()), jsonrpc_error_code: None,
            provider_error_message_redacted: Some(diagnostic.clone()), started_at: now.clone(), completed_at: Some(now), xcode_shim_injected: false,
            requires_xcode_host_execution: req.requires_xcode_host_execution, handshake: Default::default(), counters: Default::default(),
            permission_roundtrips: Vec::new(), first_events: Vec::new(), last_events: Vec::new(), claude_diagnostics: None, p079_unsafe_continuation: false,
        }; crate::AcpExecutionError::new(diagnostic, Some(receipt)).into() }) } pub fn is_input_context_error(error: &anyhow::Error) -> bool {
    crate::runtime_receipt_from_error(error).is_some_and(|receipt| receipt.failure_phase.as_deref() == Some("input_context_preflight")) }

fn validate_request_inner(req: &crate::ExecutionRequest) -> Result<()> {
    ensure!(req.prompt.len() <= MAX_PROMPT_BYTES,
        "input_context_prompt_too_large: {} bytes exceeds {}", req.prompt.len(), MAX_PROMPT_BYTES);
    let Some(manifest) = req.input_manifest.as_ref() else { return Ok(()); };
    ensure!(
        manifest.run_id == req.run_id
            && req.expected_output_paths.is_empty()
            && req.expected_outputs.is_empty()
            && req.legacy_broad_discovery_policy == domain::discovery::LegacyBroadDiscoveryPolicy::Disabled,
        "workflow_record_transport_binding_changed"
    );
    let records = &manifest.records;
    ensure!(
        records.len() <= 128
            && records.iter().all(|r| r.content.len() as u64 <= MAX_SOURCE_BYTES)
            && records.iter().map(|r| r.content.len()).sum::<usize>() <= 64 * 1024 * 1024,
        "workflow_record_inputs_too_large"
    );
    Ok(())
}

pub fn uses_worktree_read_root(write_enabled: bool, strategy: Option<&str>) -> bool {
    write_enabled || matches!(strategy, Some("dedicated" | "shared_implementation_worktree"))
}

#[cfg(test)]
mod review_context_tests { use super::*; fn request() -> crate::ExecutionRequest { serde_json::from_value(
            serde_json::json!({"run_id":RunId::new(),"stage_id":"refine","agent_id":"writer",
            "provider":"claude","workspace_root":"/tmp","prompt":"Return the required outputs"}),).unwrap() } #[test]
    fn review_context_writer_waits_are_a_separate_pinned_block() { let mut req = request();
        let body = serde_json::json!({"review_pass_id":"pass","items":[
            {"id":"editable","required":true,"owner_class":"proposal_writer","status":"open","status_basis":"selected finding"},
            {"id":"upstream","item_revision":2,"source_review_pass_id":"origin","required":true,"owner_class":"upstream_team","status":"external_hold",
                "status_basis":"gate failed","resume_when":"The upstream gate publishes a passing receipt"},
            {"id":"owner-wait","required":false,"owner_class":"external_prerequisite_owner","status":"open",
                "status_basis":"Upstream proof pending","resume_when":"The release signer publishes proof"}]}); let record = WorkflowInput {
            name: "score_lift_backlog".into(), generation: 7, sha256: "0".repeat(64), content: body.to_string(), };
        { let mut manifest = InputManifest::from_workflow_records(req.run_id, vec![record.clone()]); req.input_manifest = Some(manifest.clone()); assert_eq!(prompt_blocks(&req).len(), 2,
                "other tasks retain the ordinary input"); manifest.bind_review_writer("pass").unwrap(); req.input_manifest = Some(manifest);
            let blocks = prompt_blocks(&req); assert_eq!(blocks.len(), 3, "writer needs an explicit external wait list alongside the original record");
            let list: serde_json::Value = serde_json::from_str(blocks[2]["text"].as_str().unwrap()).unwrap(); let list = &list["forge_review_external_waits"];
            assert_eq!(list["source"]["source_sha256"], record.sha256); assert_eq!(list["source"]["producing_generation"], 7); assert_eq!(list["items"],
                serde_json::json!([{"id":"upstream","item_revision":2,"source_review_pass_id":"origin","owner_class":"upstream_team","resume_when":"The upstream gate publishes a passing receipt","pointer":"/items/1"},
                    {"id":"owner-wait","item_revision":1,"source_review_pass_id":"pass","owner_class":"external_prerequisite_owner","resume_when":"The release signer publishes proof","pointer":"/items/2"}])
            ); }} #[test]
    fn a_request_with_records_cannot_ask_for_output_files() {
        let mut req = request();
        req.input_manifest = Some(InputManifest::from_workflow_records(req.run_id, vec![]));
        validate_request(&req).unwrap();
        req.expected_output_paths = vec!["/tmp/proposal.json".into()];
        assert!(validate_request(&req).is_err());
        req.expected_output_paths.clear();
        req.input_manifest = Some(InputManifest::from_workflow_records(RunId::new(), vec![]));
        assert!(validate_request(&req).is_err(), "another run's records");
    }
}
