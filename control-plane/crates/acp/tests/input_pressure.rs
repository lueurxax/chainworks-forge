use acp::input_context::{validate_request, InputManifest, WorkflowInput, MAX_SOURCE_BYTES};
use acp::{AcpRuntimeManager, ExecutionRequest};

fn request(prompt: String) -> ExecutionRequest {
    serde_json::from_value(serde_json::json!({
        "run_id": "00000000-0000-4000-8000-000000000049",
        "stage_id": "review", "agent_id": "reviewer", "provider": "not_registered",
        "model": null, "effort": null, "workspace_root": "/unused", "prompt": prompt
    }))
    .unwrap()
}

fn assert_err_contains<T: std::fmt::Debug>(res: anyhow::Result<T>, needle: &str) {
    let error = res.unwrap_err();
    assert!(error.to_string().contains(needle), "{error:#}");
}

fn empty_manager() -> AcpRuntimeManager {
    AcpRuntimeManager::new_with_adapters(vec![])
}

#[tokio::test]
async fn p049_oversized_utf8_prompt_is_rejected_before_adapter_lookup() {
    let error = empty_manager().execute(request("\u{00e9}".repeat(32769))).await.unwrap_err();
    assert!(error.to_string().contains("input_context_prompt_too_large"), "{error:#}");
    let receipt = acp::runtime_receipt_from_error(&error).expect("durable no-launch receipt");
    assert_eq!(receipt.failure_phase.as_deref(), Some("input_context_preflight"));
    assert_eq!(receipt.handshake.initialize_sent_at_ms, None);
    assert_eq!(receipt.handshake.prompt_sent_at_ms, None);
    assert_eq!(receipt.counters.total_messages, 0);
}

#[tokio::test]
async fn p049_cap_applies_to_direct_start_and_reused_session() {
    let manager = empty_manager();
    let req = request("x".repeat(65537));
    assert_err_contains(manager.start_session(req.clone()).await, "input_context_prompt_too_large");
    assert_err_contains(manager.prompt_session("no_session", req).await, "input_context_prompt_too_large");
}

#[tokio::test]
async fn p049_resurrection_attach_rejects_oversized_request_before_adapter_lookup() {
    assert_err_contains(
        empty_manager().attach_provider_session_for_resurrection(request("x".repeat(65537))).await,
        "input_context_prompt_too_large",
    );
}

#[tokio::test]
async fn p049_exact_boundary_is_admitted_without_truncation() {
    let error = empty_manager().execute(request("x".repeat(65536))).await.unwrap_err();
    assert!(!error.to_string().contains("input_context_"), "{error:#}");
}

fn record(name: &str, content: &str) -> WorkflowInput {
    WorkflowInput { name: name.into(), generation: 1, sha256: "0".repeat(64), content: content.into() }
}

#[tokio::test]
async fn p049_records_of_another_run_are_rejected_before_adapter_lookup() {
    let mut req = request("Keep system instructions and output contracts".into());
    req.input_manifest = Some(InputManifest::from_workflow_records(domain::ids::RunId::new(), vec![record("proposal", "fact")]));
    assert_err_contains(validate_request(&req), "workflow_record_transport_binding_changed");
    assert_err_contains(empty_manager().execute(req).await, "workflow_record_transport_binding_changed");
}

#[test]
fn p049_record_limits_reject_the_whole_request() {
    let mut req = request("mandatory".into());
    let mut bind = |records| {
        req.input_manifest = Some(InputManifest::from_workflow_records(req.run_id, records));
        validate_request(&req)
    };
    bind(vec![record("proposal", "fact"); 128]).unwrap();
    assert_err_contains(bind(vec![record("proposal", "fact"); 129]), "workflow_record_inputs_too_large");
    let largest = "x".repeat(MAX_SOURCE_BYTES as usize);
    bind(vec![record("proposal", &largest)]).unwrap();
    assert_err_contains(bind(vec![record("proposal", &format!("{largest}x"))]), "workflow_record_inputs_too_large");
    let mut above_total = vec![record("proposal", &largest); 4];
    above_total.push(record("idea", "x"));
    assert_err_contains(bind(above_total), "workflow_record_inputs_too_large");
}

#[cfg(unix)]
#[tokio::test]
async fn p049_real_acp_fixture_receives_every_record_byte_in_the_prompt() {
    use std::os::unix::fs::PermissionsExt;
    use std::sync::Arc;
    let tmp = tempfile::tempdir().unwrap();
    let script = tmp.path().join("read_records.py");
    std::fs::write(
        &script,
        r#"#!/usr/bin/env python3
import json, os, sys
def receive(): return json.loads(sys.stdin.readline())
def reply(message, result): print(json.dumps({'jsonrpc':'2.0','id':message['id'],'result':result}), flush=True)
reply(receive(), {'protocolVersion':1})
message = receive(); cwd = os.path.realpath(message['params']['cwd'])
reply(message, {'sessionId':'input-record-fixture'})
message = receive(); blocks = [block['text'] for block in message['params']['prompt']]
with open(os.path.join(cwd, 'provider-readback.json'), 'w') as output:
    json.dump({'prompt': blocks[0], 'records': [json.loads(text)['forge_workflow_input'] for text in blocks[1:]]}, output)
reply(message, {'stopReason':'end_turn'}); sys.stdin.readline()
"#,
    )
    .unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700)).unwrap();
    let mut req = request("Keep system instructions and output contracts".into());
    req.workspace_root = tmp.path().display().to_string();
    req.provider = "claude".into();
    // Records have their own limits, so they may exceed the cap of the prompt text.
    let records = vec![record("proposal", "first fact\nlast required fact"), record("idea", &"\u{00e9}".repeat(40000))];
    req.input_manifest = Some(InputManifest::from_workflow_records(req.run_id, records.clone()));
    let manager = AcpRuntimeManager::new_with_adapters(vec![Arc::new(
        acp::adapters::claude::ClaudeAgentAdapter::new_with_binary(script.to_str().unwrap()),
    )]);
    let result = manager.execute(req).await.unwrap();
    assert_eq!(result.status, domain::agent::AgentStatus::Completed);
    let readback: serde_json::Value = serde_json::from_slice(&std::fs::read(tmp.path().join("provider-readback.json")).unwrap()).unwrap();
    assert!(readback["prompt"].as_str().unwrap().contains("Keep system instructions and output contracts"));
    assert_eq!(readback["records"], serde_json::to_value(records).unwrap());
}
