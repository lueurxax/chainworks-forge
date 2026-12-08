#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use acp::{
    AcpRuntimeManager, BrokeredXcodeLeaseAttachment, ExecutionRequest, XcodeBrokerLeaseAttacher,
};
use domain::agent::AgentStatus;
use serde_json::{json, Value};

const FIXTURE: &str = r#"#!/usr/bin/env python3
import json
import os
import sys

case = os.environ["CHAINWORKS_P111_TEST_CASE"]
capture = os.environ["CHAINWORKS_P111_TEST_CAPTURE"]
credentials = ("GEMINI_API_KEY", "GOOGLE_API_KEY", "AGY_ADC_AUTH")

def record(event):
    with open(capture, "a") as out:
        print(json.dumps(event), file=out)

record({"launch": True, "args": sys.argv[1:], "cwd": os.getcwd(),
        "executable": os.path.realpath(sys.argv[0]),
        "home": os.environ.get("HOME"),
        "removed": [key for key in credentials if key not in os.environ]})

pending_prompt = None
for line in sys.stdin:
    call = json.loads(line)
    method = call.get("method")
    params = call.get("params", {})
    record({"method": method, "params": params})
    if "id" not in call:
        continue
    error = None
    result = {}
    if method == "session/close" and pending_prompt is not None:
        record({"late_prompt_result": True})
        print(json.dumps({"jsonrpc": "2.0", "id": pending_prompt,
                          "result": {"stopReason": "end_turn"}}), flush=True)
    if method == "initialize":
        result = {
            "protocolVersion": 1,
            "agentInfo": {"name": "Antigravity ACP Server", "version": "1.5.25"},
            "agentCapabilities": {"mcpCapabilities": {"http": case != "no-http"},
                                  "sessionCapabilities": {"close": {}}},
            "authMethods": [{"id": name, "name": name} for name in
                            ("oauth-personal", "gemini-api-key", "agent-platform")]
        }
    elif method == "session/new":
        result = {"sessionId": "p111-fixture", "configOptions": [
            {"id": "model", "name": "Model", "type": "select",
             "currentValue": "gemini-4-neon", "options": [
                 {"value": "gemini-4-neon", "name": "Neon"},
                 {"value": "gemini-4-hydrogen", "name": "Hydrogen"}
             ]}
        ]}
        if case == "auth":
            error = {"code": -32000, "message": "Authentication required"}
    elif method == "session/set_config_option":
        if case == "rejected-option" and params["configId"] == "thought_level":
            error = {"code": -32602, "message": "Unknown thought level"}
        if params["configId"] == "model" and params["value"] != "gemini-4-hydrogen":
            error = {"code": -32602, "message": "Unknown model ID"}
        result = {"configOptions": []}
    elif method == "session/prompt":
        if case == "cancel":
            pending_prompt = call["id"]
            continue
        if case == "tool-denied":
            print(json.dumps({"jsonrpc": "2.0", "id": 0, "method": "session/request_permission",
                              "params": {"sessionId": "p111-fixture", "toolCall": {
                                  "toolCallId": "request-1", "title": "rg needle .", "kind": "execute",
                                  "status": "pending", "rawInput": {"command": "rg needle ."}
                              }, "options": [{"optionId": "allow", "name": "Allow once",
                                              "kind": "allow_once"}]}}), flush=True)
            record({"permission_reply": json.loads(sys.stdin.readline())})
        result = {"stopReason": "end_turn"}
        if case == "quota":
            error = {"code": -32000, "message": "Account quota exhausted"}
    elif method != "session/close":
        error = {"code": -32601, "message": "Unexpected method"}
    reply = {"jsonrpc": "2.0", "id": call["id"]}
    reply["error" if error else "result"] = error or result
    print(json.dumps(reply), flush=True)
    if method == "session/close":
        break
"#;

#[test]
fn p111_antigravity_runtime_uses_account_and_launch_contract() {
    // Use a separate test process so fixture HOME and inherited credential
    // values never race other tests or involve the operator's installation.
    for (case, settings) in [
        ("ok", Some(r#"{"useG1Credits":false}"#)),
        ("no-http", None),
        ("auth", None),
        ("cancel", None),
        ("tool-denied", None),
        ("quota", Some("{}")),
        ("rejected-option", None),
        ("rejected-model", None),
        ("credits", Some(r#"{"useG1Credits":true}"#)),
        ("credits-after-prepare", Some(r#"{"useG1Credits":false}"#)),
        ("direct-api", Some(r#"{"modelProvider":"gemini"}"#)),
        ("invalid-settings", Some(r#"{"private":"fixture-secret""#)),
    ] {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let binary = root.join("agy-fixture");
        let home = root.join("home");
        let settings_path = home.join(".gemini/antigravity-cli/settings.json");
        std::fs::create_dir_all(settings_path.parent().unwrap()).unwrap();
        if let Some(settings) = settings {
            std::fs::write(&settings_path, settings).unwrap();
        }
        std::fs::write(&binary, FIXTURE).unwrap();
        std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o700)).unwrap();

        let output = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "p111_fixture_child", "--ignored", "--nocapture"])
            .env("CHAINWORKS_P111_TEST_CASE", case)
            .env("CHAINWORKS_P111_TEST_CAPTURE", root.join("calls.jsonl"))
            .env("CHAINWORKS_ANTIGRAVITY_ACP_BINARY", binary)
            .env("HOME", home)
            .env("GEMINI_API_KEY", "fixture-not-a-credential")
            .env("GOOGLE_API_KEY", "fixture-not-a-credential")
            .env("AGY_ADC_AUTH", "true")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{case}: {}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        if let Some(settings) = settings {
            let expected = if case == "credits-after-prepare" {
                r#"{"useG1Credits":true}"#
            } else {
                settings
            };
            assert_eq!(std::fs::read_to_string(settings_path).unwrap(), expected);
        } else {
            assert!(!settings_path.exists());
        }
    }
}

#[test]
fn p111_antigravity_pins_relative_override_and_path_before_probe_and_launch() {
    for (use_override, shadow_on_path) in [(true, false), (false, false), (false, true)] {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let binary = root.join("relative-bin").join("agy");
        std::fs::create_dir(binary.parent().unwrap()).unwrap();
        std::fs::write(&binary, FIXTURE).unwrap();
        std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o700)).unwrap();
        let mut path = Vec::new();
        if shadow_on_path {
            let shadow = root.join("non-executable").join("agy");
            std::fs::create_dir(shadow.parent().unwrap()).unwrap();
            std::fs::write(&shadow, FIXTURE).unwrap();
            std::fs::set_permissions(&shadow, std::fs::Permissions::from_mode(0o600)).unwrap();
            path.push("non-executable".into());
        }
        path.push("relative-bin".into());
        path.extend(std::env::split_paths(
            &std::env::var_os("PATH").unwrap_or_default(),
        ));
        let mut process = Command::new(std::env::current_exe().unwrap());
        process
            .args(["--exact", "p111_fixture_child", "--ignored", "--nocapture"])
            .current_dir(&root)
            .env("CHAINWORKS_P111_TEST_CASE", "ok")
            .env("CHAINWORKS_P111_TEST_CAPTURE", root.join("calls.jsonl"))
            .env("CHAINWORKS_P111_EXPECTED_EXECUTABLE", &binary)
            .env("HOME", root.join("home"))
            .env("PATH", std::env::join_paths(path).unwrap());
        if use_override {
            process.env("CHAINWORKS_ANTIGRAVITY_ACP_BINARY", "relative-bin/agy");
        } else {
            process.env_remove("CHAINWORKS_ANTIGRAVITY_ACP_BINARY");
        }
        let output = process.output().unwrap();
        assert!(
            output.status.success(),
            "use_override={use_override}, shadow_on_path={shadow_on_path}: {}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        );
    }
}

#[derive(Default)]
struct FixtureLease {
    attached: AtomicUsize,
    released: AtomicUsize,
}

#[async_trait::async_trait]
impl XcodeBrokerLeaseAttacher for FixtureLease {
    async fn attach_brokered_xcode_leases(
        &self,
        req: &ExecutionRequest,
    ) -> anyhow::Result<BrokeredXcodeLeaseAttachment> {
        // The manager calls the attacher after launch preparation and before
        // the actual spawn. Model an account setting changed in that window.
        if std::env::var("CHAINWORKS_P111_TEST_CASE").as_deref() == Ok("credits-after-prepare") {
            let settings_path =
                Path::new(&std::env::var("HOME")?).join(".gemini/antigravity-cli/settings.json");
            std::fs::write(settings_path, r#"{"useG1Credits":true}"#)?;
        }
        let mut request = req.clone();
        let lease_ids = if let Some(server) = request.mcp_servers.first_mut() {
            self.attached.fetch_add(1, Ordering::SeqCst);
            server.transport = acp::ResolvedMcpServerTransport::Http {
                url: "http://127.0.0.1:8123/fixture-xcode-lease".to_string(),
                headers: Default::default(),
            };
            vec!["fixture-xcode-lease".to_string()]
        } else {
            Vec::new()
        };

        Ok(BrokeredXcodeLeaseAttachment { request, lease_ids })
    }

    async fn release_brokered_xcode_leases(&self, lease_ids: &[String]) -> anyhow::Result<()> {
        self.released.fetch_add(lease_ids.len(), Ordering::SeqCst);
        Ok(())
    }
}

#[ignore = "fixture entry point dispatched with an isolated environment"]
#[tokio::test]
async fn p111_fixture_child() {
    let capture = std::env::var("CHAINWORKS_P111_TEST_CAPTURE").unwrap();
    let root = Path::new(&capture).parent().unwrap();
    let workspace = root.join("repository");
    let worktree = root.join("assigned worktree");
    let meta = workspace.join(".chainworks");
    for path in [&workspace, &worktree, &meta] {
        std::fs::create_dir(path).unwrap();
    }

    let expected_executable = std::env::var_os("CHAINWORKS_P111_EXPECTED_EXECUTABLE");
    if let Some(expected) = &expected_executable {
        let installation = acp::adapters::antigravity::AntigravityAdapter::installation();
        assert_eq!(installation.path.as_deref(), expected.to_str());
        assert!(installation.available);
        let competing_binary = worktree.join("relative-bin").join("agy");
        std::fs::create_dir(competing_binary.parent().unwrap()).unwrap();
        std::fs::write(&competing_binary, FIXTURE).unwrap();
        std::fs::set_permissions(&competing_binary, std::fs::Permissions::from_mode(0o700))
            .unwrap();
    }

    let case = std::env::var("CHAINWORKS_P111_TEST_CASE").unwrap();
    let mut request: ExecutionRequest = serde_json::from_value(json!({
        "run_id": "00000000-0000-4000-8000-000000000111",
        "stage_id": "stage", "agent_id": "reviewer", "provider": "antigravity_acp",
        "model": if case == "rejected-model" { "gemini-4-hydrogen-unsupported" } else { "gemini-4-hydrogen" },
        "effort": "high", "workspace_root": workspace,
        "worktree_root": worktree, "worktree_write_enabled": true,
        "worktree_strategy": "shared_implementation_worktree",
        "prompt": "fixture prompt", "chainworks_meta_root": ".chainworks"
    }))
    .unwrap();

    if matches!(case.as_str(), "ok" | "no-http") {
        request.mcp_servers.push(acp::AcpMcpServerPayload {
            id: "xcode-broker".into(),
            extension_id: "xcode".into(),
            transport: acp::ResolvedMcpServerTransport::XcodeBrokerIntent {
                intent: acp::BrokeredXcodeMcpIntent {
                    extension_id: "xcode".into(),
                    runtime_id: "xcode-broker".into(),
                    server_id: "xcode".into(),
                    workspace_root: None,
                    xcode_pid_selector: None,
                    runtime_profile_id: Some("antigravity_cli_acp".into()),
                    permission_profile_id: None,
                    resolved_tool_allowlist_hash: None,
                    provider_http_required: true,
                },
            },
        });
    }

    let manager = AcpRuntimeManager::new();
    let lease = Arc::new(FixtureLease::default());
    manager.set_xcode_broker_lease_attacher(lease.clone());
    let result = if case == "cancel" {
        request.keep_session_alive = true;
        request.session_generation_id = Some("cancel-fixture".into());
        let manager = Arc::new(manager);
        let active = {
            let manager = manager.clone();
            tokio::spawn(async move { manager.execute(request).await })
        };
        let duration = std::time::Duration::from_secs(8);
        tokio::time::timeout(duration, async {
            while !std::fs::read_to_string(&capture)
                .unwrap_or_default()
                .contains("session/prompt")
            {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("fixture never reached the active prompt");
        manager
            .request_close_session("cancel-fixture")
            .await
            .unwrap();
        let result = tokio::time::timeout(duration, active)
            .await
            .unwrap()
            .unwrap();
        assert!(!manager.has_live_session("cancel-fixture", None).await);
        result
    } else {
        manager.execute(request).await
    };
    match case.as_str() {
        "cancel" => {
            let error = format!("{:#}", result.unwrap_err());
            assert!(error.contains("closed during active prompt"), "{error}");
        }
        "tool-denied" => {
            let result = result.unwrap();
            assert_eq!(result.status, AgentStatus::Completed);
            let receipt = result.runtime_receipt.unwrap();
            assert!(receipt
                .last_events
                .iter()
                .any(|event| event.kind == "tool_preflight_denied"));
        }
        "ok" => {
            let result = result.unwrap();
            assert_eq!(result.status, AgentStatus::Completed);
            assert_eq!(lease.attached.load(Ordering::SeqCst), 1);
            assert_eq!(lease.released.load(Ordering::SeqCst), 1);
        }
        "quota" => {
            let result = result.unwrap();
            assert_eq!(result.status, AgentStatus::Failed);
            let receipt = result.runtime_receipt.expect("quota failure receipt");
            assert_eq!(receipt.failure_phase.as_deref(), Some("provider_quota"));
            assert_eq!(receipt.provider, "antigravity");
        }
        _ => {
            let error = format!("{:#}", result.unwrap_err());
            let expected = match case.as_str() {
                "auth" => "Authentication required",
                "rejected-option" => {
                    "required session/set_config_option rejected for thought_level"
                }
                "rejected-model" => "required session/set_config_option rejected for model",
                "no-http" => "provider_http_mcp_unsupported",
                "credits" | "credits-after-prepare" => "useG1Credits",
                "direct-api" => "modelProvider",
                "invalid-settings" => "Antigravity settings",
                _ => panic!("unexpected case: {case}"),
            };
            assert!(error.contains(expected), "{error}");
            assert!(!error.contains("fixture-secret"));
            assert_eq!(lease.attached.load(Ordering::SeqCst), 0);
        }
    }

    if matches!(
        case.as_str(),
        "credits" | "credits-after-prepare" | "direct-api" | "invalid-settings"
    ) {
        assert!(!Path::new(&capture).exists());
        return;
    }

    let events: Vec<Value> = std::fs::read_to_string(&capture)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let launches: Vec<_> = events
        .iter()
        .filter(|event| event["launch"] == true)
        .collect();
    assert_eq!(launches.len(), if case == "ok" { 2 } else { 1 });
    for launch in launches {
        let expected_args = if matches!(case.as_str(), "ok" | "no-http") {
            json!(["acp", "--process-per-session", "--add-dir", meta])
        } else {
            json!(["acp", "--add-dir", meta])
        };
        assert_eq!(launch["args"], expected_args);
        assert_eq!(launch["cwd"], json!(worktree));
        if let Some(expected) = &expected_executable {
            assert_eq!(launch["executable"], json!(expected.to_str().unwrap()));
        }
        assert_eq!(launch["home"], json!(root.join("home")));
        assert_eq!(
            launch["removed"],
            json!(["GEMINI_API_KEY", "GOOGLE_API_KEY", "AGY_ADC_AUTH"])
        );
    }

    assert!(!events.iter().any(|event| event["method"] == "authenticate"));
    if case == "cancel" {
        assert!(events
            .iter()
            .any(|event| event["late_prompt_result"] == true));
    }
    if case == "tool-denied" {
        let reply = &events
            .iter()
            .find(|event| event.get("permission_reply").is_some())
            .expect("client must explicitly reply to denied permission request")
            ["permission_reply"];
        assert_eq!(reply["id"], 0);
        assert_eq!(
            reply["error"]["data"]["classification"],
            "tool_output_budget_preflight_denied"
        );
    }
    let session_new = events.iter().find(|event| event["method"] == "session/new");
    if case == "no-http" {
        assert!(session_new.is_none());
        return;
    }
    let params = &session_new.unwrap()["params"];
    assert_eq!(params["cwd"], json!(worktree));
    assert!(params.get("model").is_none());
    assert!(params.get("mode").is_none());
    if case == "ok" {
        assert_eq!(
            params["mcpServers"],
            json!([{
                "name": "xcode-broker", "type": "http",
                "url": "http://127.0.0.1:8123/fixture-xcode-lease", "headers": []
            }])
        );
    }
    let config: Vec<_> = events
        .iter()
        .filter(|event| event["method"] == "session/set_config_option")
        .map(|event| &event["params"])
        .collect();
    if case == "auth" {
        assert!(config.is_empty());
    } else if case == "rejected-model" {
        assert_eq!(
            config,
            [
                &json!({"configId": "model", "value": "gemini-4-hydrogen-unsupported", "sessionId": "p111-fixture"})
            ]
        );
    } else {
        assert_eq!(
            config,
            [
                &json!({"configId": "model", "value": "gemini-4-hydrogen", "sessionId": "p111-fixture"}),
                &json!({"configId": "thought_level", "value": "high", "sessionId": "p111-fixture"})
            ]
        );
    }

    let prompt_sent = events
        .iter()
        .any(|event| event["method"] == "session/prompt");
    assert_eq!(
        prompt_sent,
        matches!(case.as_str(), "ok" | "quota" | "cancel" | "tool-denied")
    );
}
