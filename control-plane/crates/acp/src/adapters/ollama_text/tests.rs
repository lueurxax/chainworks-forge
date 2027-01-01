use super::*;
use std::sync::{atomic::{AtomicU8, Ordering}, Arc};
use domain::ids::{AgentExecutionId, RunId, StageExecutionId};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};

#[test]
fn exact_frozen_catalog_rejects_retagging_or_duplicate_descriptors() {
    let (tag, digest) = PINNED_MODEL.split_once('@').unwrap();
    let installed = json!({"model":tag,"digest":digest.trim_start_matches("sha256:")});
    let catalog = |models| serde_json::to_vec(&json!({"models":models})).unwrap();
    assert!(verify_catalog(&catalog(vec![installed.clone()]), tag, digest).is_ok());
    assert!(verify_catalog(&catalog(vec![installed.clone(), installed]), tag, digest).is_err());
    assert!(verify_catalog(&catalog(vec![json!({"model":tag,"digest":"changed"})]), tag, digest).is_err());
}

#[derive(Default)]
struct Observer(AtomicU8);

#[async_trait::async_trait]
impl AcpLaunchObserver for Observer {
    async fn provider_process_launched(&self, _: crate::adapters::AcpLaunchedProcess) -> Result<()> {
        anyhow::bail!("unexpected process")
    }
    async fn bounded_model_api_admitted(&self) -> Result<()> {
        ensure!(self.0.swap(1, Ordering::SeqCst) == 0);
        Ok(())
    }
    async fn bounded_model_api_finished(&self) -> Result<()> {
        ensure!(self.0.swap(2, Ordering::SeqCst) == 1);
        Ok(())
    }
}

fn request(workspace: &std::path::Path) -> ExecutionRequest {
    let run = RunId::new();
    let mut request: ExecutionRequest = serde_json::from_value(json!({
        "run_id": run, "agent_execution_id": AgentExecutionId::new(),
        "stage_execution_id": StageExecutionId::new(), "stage_id":"state_5_proposal_refined",
        "agent_id": "proposal_writer", "provider": PROVIDER, "model": PINNED_MODEL,
        "workspace_root": workspace, "p079_repair_canonical_paths": [], "prompt": "worker instruction",
    })).unwrap();
    request.input_manifest = Some(crate::input_context::InputManifest::from_workflow_records(
        run,
        vec![crate::input_context::WorkflowInput {
            name: "pinned".into(),
            generation: 1,
            sha256: "a".repeat(64),
            content: "pinned content".into(),
        }],
    ));
    request
}

async fn read_incoming(stream: &mut TcpStream, method: &str) -> serde_json::Value {
    let mut reader = BufReader::new(stream);
    let mut header = String::new();
    reader.read_line(&mut header).await.unwrap();
    assert!(header.starts_with(method));
    let mut content_length = 0;
    loop {
        header.clear();
        assert_ne!(reader.read_line(&mut header).await.unwrap(), 0);
        if header == "\r\n" {
            break;
        }
        if let Some(length) = header.strip_prefix("Content-Length: ") {
            content_length = length.trim().parse::<usize>().unwrap();
        }
        assert!(!header.to_ascii_lowercase().starts_with("authorization:"));
    }
    let mut body = vec![0; content_length];
    reader.read_exact(&mut body).await.unwrap();
    if body.is_empty() { serde_json::Value::Null } else { serde_json::from_slice(&body).unwrap() }
}

async fn respond(stream: &mut TcpStream, value: serde_json::Value, chunked: bool) {
    let payload = value.to_string();
    let output = if chunked {
        format!("HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n{:x}\r\n{payload}\r\n0\r\n\r\n", payload.len())
    } else {
        format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{payload}", payload.len())
    };
    stream.write_all(output.as_bytes()).await.unwrap();
}

async fn fake_model(listener: TcpListener, observer: Arc<Observer>, content: serde_json::Value, invalid: bool) {
    let (tag, digest) = PINNED_MODEL.split_once('@').unwrap();
    let (mut fetch, _) = listener.accept().await.unwrap();
    assert_eq!(observer.0.load(Ordering::SeqCst), 0);
    read_incoming(&mut fetch, "GET /api/tags ").await;
    respond(&mut fetch, json!({"models": [{"model":tag,"digest":digest}]}), false).await;
    drop(fetch);
    let (mut prompt, _) = listener.accept().await.unwrap();
    assert_eq!(observer.0.load(Ordering::SeqCst), 1, "model POST preceded admission");
    let sent = read_incoming(&mut prompt, "POST /api/chat ").await;
    assert_eq!(sent["model"], digest);
    assert!(sent.get("tools").is_none());
    assert!(sent["messages"][0]["content"].as_str().unwrap().contains("pinned content"));
    let text = content.as_str().map_or_else(|| content.to_string(), str::to_owned);
    let mut response = json!({"done":true,"done_reason":"stop","model":digest,
        "message":{"role":"assistant","content":text},"prompt_eval_count":11,"eval_count":3});
    if invalid {
        response["message"]["tool_calls"] = json!([{"function":{"name":"shell"}}]);
    }
    respond(&mut prompt, response, true).await;
}

async fn run_fake_model(req: ExecutionRequest, content: serde_json::Value, invalid: bool) -> (Result<ExecutionResult>, u8) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let adapter = OllamaTextAdapter { endpoint: listener.local_addr().unwrap() };
    let observer = Arc::new(Observer::default());
    let fixture = tokio::spawn(fake_model(listener, observer.clone(), content, invalid));
    let outcome = adapter.execute_observed(req, observer.as_ref()).await;
    fixture.await.unwrap();
    (outcome, observer.0.load(Ordering::SeqCst))
}

#[tokio::test]
async fn bounded_http_rejects_noncanonical_output_envelopes_after_one_send() {
    let workspace = tempfile::tempdir().unwrap();
    let good = r#"{"CHAINWORKS_OUTPUT":{"proposal_current":"proposal","proposal_revision_summary":"summary","proposal_feedback_coverage":{"items":[]}}}"#;
    for (name, payload) in [
        ("repeated markers in surrounding text", format!("{}{good}", "\"CHAINWORKS_OUTPUT\"\n".repeat(12))),
        ("many objects", good.repeat(12)),
        ("malformed JSON", good.trim_end_matches('}').to_owned()),
        ("duplicate root", r#"{"CHAINWORKS_OUTPUT":{"proposal_draft_amendment":{}},"CHAINWORKS_OUTPUT":{"proposal_draft_amendment":{}}}"#.into()),
        ("duplicate output", r#"{"CHAINWORKS_OUTPUT":{"proposal_draft_amendment":"old","proposal_draft_amendment":{}}}"#.into()),
        ("duplicate nested object key", r#"{"CHAINWORKS_OUTPUT":{"proposal_draft_amendment":{"op":"add","op":"remove"}}}"#.into()),
        ("unknown root", r#"{"extra":true,"CHAINWORKS_OUTPUT":{"proposal_draft_amendment":{}}}"#.into()),
        ("unknown output", r#"{"CHAINWORKS_OUTPUT":{"proposal_draft_amendment":{},"/outside/p114-secret-canary":"text"}}"#.into()),
        ("oversized output", json!({"CHAINWORKS_OUTPUT":{"proposal_draft_amendment": "x".repeat(256 * 1024 + 1)}}).to_string()),
        ("over aggregate limit", json!({"CHAINWORKS_OUTPUT":{"proposal_current": "a".repeat(256 * 1024), "proposal_revision_summary":"b".repeat(256 * 1024), "proposal_feedback_coverage":"c"}}).to_string()),
    ] {
        let (outcome, state) = run_fake_model(request(workspace.path()), json!(payload), false).await;
        assert_eq!(state, 2);
        let error = outcome.expect_err(&format!("accepted {name}"));
        let receipt = crate::runtime_receipt_from_error(&error).unwrap();
        assert!(!format!("{error:#}{receipt:?}").contains("p114-secret-canary"));
        assert_eq!(receipt.failure_phase.as_deref(), Some("ollama_text_result_unusable"));
        assert!(receipt.handshake.prompt_sent_at_ms.is_some() && receipt.handshake.terminal_response_at_ms.is_some());
    }
}

#[test]
fn strict_envelope_accepts_one_canonical_amendment() {
    let outputs = output::parse(r#"{"CHAINWORKS_OUTPUT":{"proposal_draft_amendment":{"operations":[]}}}"#).unwrap();
    assert_eq!(outputs.len(), 1);
    assert_eq!(outputs[0].name, "proposal_draft_amendment");
    assert_eq!(outputs[0].content, br#"{"operations":[]}"#);
}

#[tokio::test]
async fn bounded_http_has_exact_admission_order_and_no_tool_authority() {
    let workspace = tempfile::tempdir().unwrap();
    let payload = json!({"CHAINWORKS_OUTPUT":{"proposal_current":"proposal", "proposal_revision_summary":"summary", "proposal_feedback_coverage":{"items":[]}}});
    for invalid in [false, true] {
        let (result, state) = run_fake_model(request(workspace.path()), payload.clone(), invalid).await;
        assert_eq!(state, 2);
        if invalid {
            let error = result.unwrap_err();
            let receipt = crate::runtime_receipt_from_error(&error).unwrap();
            assert_eq!(receipt.failure_phase.as_deref(), Some("ollama_text_result_unusable"));
            assert!(receipt.handshake.prompt_sent_at_ms.is_some());
        } else {
            let result = result.unwrap();
            let proposal = result.discovered_artifacts.iter().find(|o| o.name == "proposal_current").unwrap();
            assert_eq!(proposal.content, b"proposal");
            assert_eq!(result.usage.unwrap().input_tokens, Some(11));
        }
    }
}

#[tokio::test]
async fn bounded_http_does_not_dispatch_without_exact_model_catalog() {
    let workspace = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let adapter = OllamaTextAdapter { endpoint: listener.local_addr().unwrap() };
    let fixture = tokio::spawn(async move {
        let (mut fetch, _) = listener.accept().await.unwrap();
        read_incoming(&mut fetch, "GET /api/tags ").await;
        respond(&mut fetch, json!({"models": [{"model":PINNED_MODEL.split_once('@').unwrap().0,"digest":"changed"}]}), false).await;
        assert!(tokio::time::timeout(Duration::from_millis(100), listener.accept()).await.is_err());
    });
    let observer = Observer::default();
    let error = adapter.execute_observed(request(workspace.path()), &observer).await.unwrap_err();
    fixture.await.unwrap();
    assert_eq!(observer.0.load(Ordering::SeqCst), 0);
    assert!(crate::runtime_receipt_from_error(&error).unwrap().handshake.prompt_sent_at_ms.is_none());
}

#[tokio::test]
async fn bounded_http_refuses_a_request_that_asks_for_output_files() {
    let workspace = tempfile::tempdir().unwrap();
    let mut request = request(workspace.path());
    request.expected_output_paths = vec![workspace.path().join("proposal_current").to_string_lossy().into_owned()];
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let adapter = OllamaTextAdapter { endpoint: listener.local_addr().unwrap() };
    let observer = Observer::default();
    assert!(adapter.execute_observed(request, &observer).await.is_err());
    assert_eq!(observer.0.load(Ordering::SeqCst), 0);
    assert!(tokio::time::timeout(Duration::from_millis(100), listener.accept()).await.is_err());
}
