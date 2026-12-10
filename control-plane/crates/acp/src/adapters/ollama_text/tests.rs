use super::*;

#[test]
fn exact_frozen_catalog_rejects_retagging_or_duplicate_descriptors() {
    let (tag, digest) = PINNED_MODEL.split_once('@').unwrap();
    let installed = json!({"model":tag,"digest":digest.trim_start_matches("sha256:")});
    let catalog = |models| serde_json::to_vec(&json!({"models":models})).unwrap();
    assert!(verify_catalog(&catalog(vec![installed.clone()]), tag, digest).is_ok());
    assert!(verify_catalog(&catalog(vec![installed.clone(), installed]), tag, digest).is_err());
    assert!(verify_catalog(
        &catalog(vec![json!({"model":tag,"digest":"changed"})]),
        tag,
        digest
    )
    .is_err());
}

use std::sync::{
    atomic::{AtomicU8, Ordering},
    Arc,
};

use domain::ids::{AgentExecutionId, RunId, StageExecutionId};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};

#[derive(Default)]
struct Observer(AtomicU8);

#[async_trait::async_trait]
impl AcpLaunchObserver for Observer {
    async fn provider_process_launched(
        &self,
        _: crate::adapters::AcpLaunchedProcess,
    ) -> Result<()> {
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
    if body.is_empty() {
        serde_json::Value::Null
    } else {
        serde_json::from_slice(&body).unwrap()
    }
}

async fn respond(stream: &mut TcpStream, value: serde_json::Value, chunked: bool) {
    let payload = value.to_string();
    let output = if chunked {
        format!(
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n{:x}\r\n{payload}\r\n0\r\n\r\n",
            payload.len()
        )
    } else {
        format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{payload}",
            payload.len()
        )
    };
    stream.write_all(output.as_bytes()).await.unwrap();
}

async fn fake_model(
    listener: TcpListener,
    observer: Arc<Observer>,
    content: serde_json::Value,
    invalid: bool,
) {
    let (tag, digest) = PINNED_MODEL.split_once('@').unwrap();
    let (mut fetch, _) = listener.accept().await.unwrap();
    assert_eq!(observer.0.load(Ordering::SeqCst), 0);
    read_incoming(&mut fetch, "GET /api/tags ").await;
    respond(
        &mut fetch,
        json!({"models": [{"model":tag,"digest":digest}]}),
        false,
    )
    .await;
    drop(fetch);
    let (mut prompt, _) = listener.accept().await.unwrap();
    assert_eq!(
        observer.0.load(Ordering::SeqCst),
        1,
        "model POST preceded admission"
    );
    let sent = read_incoming(&mut prompt, "POST /api/chat ").await;
    assert_eq!(sent["model"], digest);
    assert!(sent.get("tools").is_none());
    assert!(sent["messages"][0]["content"]
        .as_str()
        .unwrap()
        .contains("pinned content"));
    let text = content
        .as_str()
        .map_or_else(|| content.to_string(), str::to_owned);
    let mut response = json!({"done":true,"done_reason":"stop","model":digest,
        "message":{"role":"assistant","content":text},"prompt_eval_count":11,"eval_count":3});
    if invalid {
        response["message"]["tool_calls"] = json!([{"function":{"name":"shell"}}]);
    }
    respond(&mut prompt, response, true).await;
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
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let adapter = OllamaTextAdapter { endpoint: listener.local_addr().unwrap() };
        let observer = Arc::new(Observer::default());
        let fixture = tokio::spawn(fake_model(listener, observer.clone(), json!(payload), false));
        let outcome = adapter.execute_observed(request(workspace.path()), observer.as_ref()).await;
        fixture.await.unwrap();
        assert_eq!(observer.0.load(Ordering::SeqCst), 2);
        assert!(outcome.is_err(), "accepted {name}");
        let error = outcome.unwrap_err();
        let receipt = crate::runtime_receipt_from_error(&error).unwrap();
        assert!(!format!("{error:#}{receipt:?}").contains("p114-secret-canary"));
        assert_eq!(receipt.failure_phase.as_deref(), Some("ollama_text_result_unusable"));
        assert!(receipt.handshake.prompt_sent_at_ms.is_some());
        assert!(receipt.handshake.terminal_response_at_ms.is_some());
    }
}

#[test]
fn strict_envelope_accepts_one_canonical_amendment() {
    let outputs = output::parse(
        r#"{"CHAINWORKS_OUTPUT":{"proposal_draft_amendment":{"operations":[]}}}"#,
        &[],
    )
    .unwrap();
    assert_eq!(outputs.len(), 1);
    assert_eq!(outputs[0].name, "proposal_draft_amendment");
    assert_eq!(outputs[0].content, br#"{"operations":[]}"#);
}

#[tokio::test]
async fn bounded_http_has_exact_admission_order_and_no_tool_authority() {
    let workspace = tempfile::tempdir().unwrap();
    for invalid in [false, true] {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let adapter = OllamaTextAdapter {
            endpoint: listener.local_addr().unwrap(),
        };
        let observer = Arc::new(Observer::default());
        let fixture = tokio::spawn(fake_model(
            listener,
            observer.clone(),
            json!({"CHAINWORKS_OUTPUT":{"proposal_current":"proposal", "proposal_revision_summary":"summary", "proposal_feedback_coverage":{"items":[]}}}),
            invalid,
        ));
        let result = adapter
            .execute_observed(request(workspace.path()), observer.as_ref())
            .await;
        fixture.await.unwrap();
        assert_eq!(observer.0.load(Ordering::SeqCst), 2);
        if invalid {
            let error = result.unwrap_err();
            let receipt = crate::runtime_receipt_from_error(&error).unwrap();
            assert_eq!(
                receipt.failure_phase.as_deref(),
                Some("ollama_text_result_unusable")
            );
            assert!(receipt.handshake.prompt_sent_at_ms.is_some());
        } else {
            let result = result.unwrap();
            let proposal = result
                .discovered_artifacts
                .iter()
                .find(|output| output.name == "proposal_current")
                .unwrap();
            assert_eq!(proposal.content, b"proposal");
            assert_eq!(result.usage.unwrap().input_tokens, Some(11));
        }
    }
}

#[tokio::test]
async fn bounded_http_does_not_dispatch_without_exact_model_catalog() {
    let workspace = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let adapter = OllamaTextAdapter {
        endpoint: listener.local_addr().unwrap(),
    };
    let fixture = tokio::spawn(async move {
        let (mut fetch, _) = listener.accept().await.unwrap();
        read_incoming(&mut fetch, "GET /api/tags ").await;
        respond(&mut fetch, json!({"models": [{"model":PINNED_MODEL.split_once('@').unwrap().0,"digest":"changed"}]}), false).await;
        assert!(
            tokio::time::timeout(Duration::from_millis(100), listener.accept())
                .await
                .is_err()
        );
    });
    let observer = Observer::default();
    let error = adapter
        .execute_observed(request(workspace.path()), &observer)
        .await
        .unwrap_err();
    fixture.await.unwrap();
    assert_eq!(observer.0.load(Ordering::SeqCst), 0);
    assert!(crate::runtime_receipt_from_error(&error)
        .unwrap()
        .handshake
        .prompt_sent_at_ms
        .is_none());
}

#[tokio::test]
async fn bounded_http_writes_only_precreated_private_bundle_and_returns_strict_refs() {
    use domain::discovery::{
        AuthorizedRoot, ExpectedOutputRole, ExpectedOutputSpec, OutputReusePolicy, OutputRootClass,
        SourceGenerationOwner,
    };
    use std::{
        fs::{DirBuilder, OpenOptions},
        os::unix::fs::{DirBuilderExt, OpenOptionsExt},
        path::PathBuf,
    };
    struct Cleanup(PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    let workspace = tempfile::tempdir().unwrap();
    let mut request = request(workspace.path());
    let base = std::env::temp_dir().canonicalize().unwrap().join(format!(
        "chainworks-file-{}-{}-{}",
        request.run_id,
        request.agent_execution_id.unwrap(),
        uuid::Uuid::new_v4()
    ));
    DirBuilder::new().mode(0o700).create(&base).unwrap();
    let private = Cleanup(base);
    let sibling = private.0.join("untouched");
    std::fs::write(&sibling, b"caller owned").unwrap();
    let outputs = [
        ("proposal_current", "proposal body"),
        ("proposal_revision_summary", "summary body"),
        ("proposal_feedback_coverage", "coverage body"),
    ];
    for (name, _) in outputs {
        let path = private.0.join(name);
        OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(&path)
            .unwrap();
        let target_path = path.to_string_lossy().into_owned();
        request.expected_output_paths.push(target_path.clone());
        request.expected_outputs.push(ExpectedOutputSpec {
            output_name: name.into(),
            output_role: ExpectedOutputRole::Machine,
            target_path,
            companion_of: None,
            display_label: name.into(),
            contract_id: None,
            required: true,
            reuse_policy: OutputReusePolicy::MustProduce,
            max_bytes: 128,
            aggregate_acceptance_cap_bytes: 512,
            authorized_roots: vec![AuthorizedRoot {
                root_class: OutputRootClass::ControlPlaneGenerated,
                root_path: private.0.to_string_lossy().into_owned(),
            }],
            source_generation_owner: SourceGenerationOwner::Agent,
        });
    }
    let records = request
        .input_manifest
        .as_ref()
        .unwrap()
        .workflow_records()
        .unwrap()
        .to_vec();
    request.input_manifest = Some(
        crate::input_context::InputManifest::from_workflow_records_for_file_outputs(
            request.run_id,
            records,
            &request.expected_output_paths,
            &request.expected_outputs,
        ),
    );
    request.p079_repair_canonical_paths = Some(request.expected_output_paths.clone());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let adapter = OllamaTextAdapter {
        endpoint: listener.local_addr().unwrap(),
    };
    let observer = Arc::new(Observer::default());
    let replaced = private.0.join("proposal_current");
    std::fs::remove_file(&replaced).unwrap();
    std::os::unix::fs::symlink(&sibling, &replaced).unwrap();
    assert!(adapter
        .execute_observed(request.clone(), observer.as_ref())
        .await
        .is_err());
    assert_eq!(observer.0.load(Ordering::SeqCst), 0);
    assert!(
        tokio::time::timeout(Duration::from_millis(100), listener.accept())
            .await
            .is_err()
    );
    std::fs::remove_file(&replaced).unwrap();
    OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(replaced)
        .unwrap();
    let content = outputs
        .into_iter()
        .map(|(name, body)| (name.to_owned(), json!(body)))
        .collect::<serde_json::Map<_, _>>();
    let fixture = tokio::spawn(fake_model(
        listener,
        observer.clone(),
        json!({"CHAINWORKS_OUTPUT":content}),
        false,
    ));
    let result = adapter
        .execute_observed(request, observer.as_ref())
        .await
        .unwrap();
    fixture.await.unwrap();
    assert_eq!(observer.0.load(Ordering::SeqCst), 2);
    assert_eq!(result.pre_prompt_expected_outputs.len(), 3);
    for artifact in result.discovered_artifacts {
        let (_, text) = outputs
            .iter()
            .find(|(name, _)| *name == artifact.name)
            .unwrap();
        let expected = private.0.join(&artifact.name);
        let manifest: serde_json::Value = serde_json::from_slice(&artifact.content).unwrap();
        assert_eq!(manifest["mode"], "direct_file_ref");
        assert_eq!(manifest["path"], json!(expected));
        assert_eq!(manifest["sha256"], format!("{:x}", Sha256::digest(text)));
        assert_eq!(manifest["size_bytes"], text.len());
        assert_eq!(std::fs::read_to_string(expected).unwrap(), *text);
    }
    assert_eq!(std::fs::read(sibling).unwrap(), b"caller owned");
}
