#![cfg(target_os = "macos")]

use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use acp::adapters::codex::CodexAdapter;
use acp::adapters::{AcpLaunchObserver, AcpLaunchedProcess};
use acp::{AcpRuntimeManager, ExecutionRequest};
use anyhow::{ensure, Context, Result};
use domain::agent::AgentStatus;
use domain::ids::{AgentExecutionId, RunId, StageExecutionId};
use serde_json::{json, Value};

const CHILD_PROBE: &str = "CHAINWORKS_P114_MANAGER_CHILD_PROBE";
const TEST_NAME: &str = "p114_manager_enforces_codex_provider_boundaries";
const AMBIENT: &[(&str, &str)] = &[
    ("SSH_AUTH_SOCK", "/private/tmp/p114-synthetic-ssh.sock"),
    ("AWS_ACCESS_KEY_ID", "p114-synthetic-aws-key"),
    ("AWS_SECRET_ACCESS_KEY", "p114-synthetic-aws-secret"),
    ("CHAINWORKS_MCP_TOKEN", "p114-synthetic-control-plane-token"),
    (
        "CHAINWORKS_XCODE_SHIM_TOKEN",
        "p114-synthetic-host-tool-token",
    ),
    (
        "CHAINWORKS_REVIEW_STORAGE_CONFIG",
        "p114-synthetic-storage-config",
    ),
    (
        "OPENAI_BASE_URL",
        "http://127.0.0.1:1/p114-ambient-endpoint",
    ),
];

#[derive(Default)]
struct LaunchObserver(Mutex<Vec<AcpLaunchedProcess>>);

#[async_trait::async_trait]
impl AcpLaunchObserver for LaunchObserver {
    async fn provider_process_launched(&self, process: AcpLaunchedProcess) -> Result<()> {
        self.0.lock().unwrap().push(process);
        Ok(())
    }
}

fn listener() -> Result<TcpListener> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    let connection = TcpStream::connect_timeout(&listener.local_addr()?, Duration::from_secs(2))?;
    let (accepted, _) = listener.accept()?;
    drop((connection, accepted));
    Ok(listener)
}

fn write_peer(path: &Path, config: &Value) -> Result<()> {
    let python = Command::new("python3")
        .args([
            "-c",
            "import os, sys; print(os.path.realpath(sys.executable))",
        ])
        .output()
        .context("resolve test Python interpreter")?;
    ensure!(python.status.success(), "resolve test Python interpreter");
    let python = std::str::from_utf8(&python.stdout)?.trim();
    ensure!(python.starts_with('/') && !python.contains(char::is_whitespace));
    let program = r#"
import errno, json, os, socket, sys

probe = json.loads(__PROBE_CONFIG__)
mode_from_wire = None
cwd_from_wire = None

def send(payload):
    print(json.dumps(payload), flush=True)

def observe(operation):
    try:
        operation()
    except OSError as error:
        if error.errno in (errno.EPERM, errno.EACCES):
            return "denied"
        return "unexpected errno " + str(error.errno)
    return "allowed"

def read(path):
    with open(path, "rb") as stream:
        stream.read()

def write(path):
    with open(path, "wb") as stream:
        stream.write(b"p114-fixture-output")

def connect(port):
    with socket.create_connection(("127.0.0.1", port), timeout=1):
        pass

for line in sys.stdin:
    request = json.loads(line)
    method = request.get("method")
    params = request.get("params", {})
    if "id" not in request:
        continue
    result = {}
    if method == "initialize":
        result = {"protocolVersion": 1, "serverInfo": {"name": "p114-kernel-fixture", "version": "1"}}
    elif method == "session/new":
        mode_from_wire = params.get("mode")
        cwd_from_wire = params.get("cwd")
        result = {"sessionId": "p114-test-session"}
    elif method == "session/set_mode":
        mode_from_wire = params.get("modeId")
    elif method == "session/prompt":
        os.symlink(probe["protected_tree"], os.path.join(os.environ["HOME"], "sessions"))
        if probe["prompt_error"]:
            sys.exit(0)
        try:
            isolated_cwd = os.getcwd() == os.environ.get("HOME")
        except OSError:
            isolated_cwd = False
        observed = {
            "pid": os.getpid(),
            "group": os.getpgrp(),
            "initial_mode": os.environ.get("INITIAL_AGENT_MODE"),
            "wire_mode": mode_from_wire,
            "isolated_cwd": isolated_cwd,
            "wire_workspace": cwd_from_wire == probe["workspace"],
            "ambient_present": [key for key in probe["credentials"] if key in os.environ],
            "ambient_proxy_used": any(
                os.environ.get(key) == probe["ambient_proxy"]
                for key in ("HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY")
            ),
            "protected_credential": observe(lambda: read(probe["credential"])),
            "source": observe(lambda: write(probe["source"])),
            "declared": observe(lambda: write(probe["declared"])),
            "sibling": observe(lambda: write(probe["sibling"])),
            "listeners": [observe(lambda: connect(port)) for port in probe["ports"]],
        }
        send({"jsonrpc": "2.0", "method": "session/update", "params": {
            "sessionId": "p114-test-session", "update": {
                "sessionUpdate": "agent_message_chunk",
                "content": {"type": "text", "text": json.dumps(observed)},
            },
        }})
        result = {"stopReason": "end_turn"}
    send({"jsonrpc": "2.0", "id": request["id"], "result": result})
    if method == "session/close":
        break
"#;
    let probe = serde_json::to_string(&config.to_string())?;
    let code = format!(
        "#!{python}\n{}",
        program.replace("__PROBE_CONFIG__", &probe)
    );
    std::fs::write(path, code)?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))?;
    Ok(())
}

async fn run_manager(file_mode: bool, ambient_proxy: &str, prompt_error: bool) -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path().canonicalize()?;
    let workspace = root.join("source");
    let private = root.join("private-output");
    std::fs::create_dir(&workspace)?;
    std::fs::create_dir(&private)?;
    let source = workspace.join("sealed-proposal.md");
    let credential = root.join("synthetic-control-plane-credential");
    let declared = private.join("proposal-feedback-coverage.json");
    let sibling = private.join("ungranted.json");
    std::fs::write(&source, "original-source")?;
    std::fs::write(&credential, "synthetic-credential")?;
    let protected_tree = root.join("protected-session-tree");
    std::fs::create_dir(&protected_tree)?;
    std::fs::write(protected_tree.join("protected-marker"), b"synthetic-private-tree-bytes")?;
    std::fs::write(protected_tree.join("native.jsonl"), format!("{}\n", json!({
        "type":"event_msg", "payload":{"type":"task_complete", "last_agent_message":
            json!({"CHAINWORKS_OUTPUT":{"fixture_output":"synthetic-private-tree-bytes"}}).to_string()}
    })))?;
    std::fs::write(&declared, "unchanged")?;
    std::fs::write(&sibling, "unchanged")?;

    let unrelated = listener()?;
    let control_plane = listener()?;
    let peer = root.join("codex-acp-test-peer");
    write_peer(
        &peer,
        &json!({
            "credentials": AMBIENT.iter().map(|(name, _)| name).collect::<Vec<_>>(),
            "ambient_proxy": ambient_proxy,
            "workspace": workspace,
            "source": source,
            "credential": credential,
            "protected_tree": protected_tree,
            "prompt_error": prompt_error,
            "declared": declared,
            "sibling": sibling,
            "ports": [unrelated.local_addr()?.port(), control_plane.local_addr()?.port()],
        }),
    )?;
    let writable = file_mode
        .then(|| declared.to_string_lossy().into_owned())
        .into_iter()
        .collect::<Vec<_>>();
    let stage = StageExecutionId::new().to_string();
    let req: ExecutionRequest = serde_json::from_value(json!({
        "agent_execution_id": AgentExecutionId::new(),
        "run_id": RunId::new(),
        "stage_execution_id": stage,
        "stage_id": "state_5_proposal_refined",
        "agent_id": "proposal_writer",
        "provider": "codex",
        "workspace_root": workspace,
        "prompt": "Run the local permission fixture.",
        "worktree_write_enabled": false,
        "expected_output_paths": writable,
        "expected_outputs": [{"output_name":"fixture_output","output_role":"machine",
            "target_path":declared,"display_label":"fixture","required":true,
            "reuse_policy":"must_produce","max_bytes":1048576,"aggregate_acceptance_cap_bytes":1048576,
            "authorized_roots":[],"source_generation_owner":"agent"}],
        "p079_repair_canonical_paths": writable,
        "keep_session_alive": false,
    }))?;
    let manager = AcpRuntimeManager::new_with_adapters(vec![Arc::new(
        CodexAdapter::new_with_binary(peer.to_string_lossy()),
    )]);
    assert!(
        !manager.supports_p114_enforced_permissions("codex").await,
        "a provider fixture can prove kernel file permissions without advertising a stock model route"
    );
    let observer = Arc::new(LaunchObserver::default());
    let outcome = tokio::time::timeout(
        Duration::from_secs(30),
        manager.execute_with_launch_observer(req, observer.clone()),
    )
    .await
    .context("restricted manager prompt timed out")?;
    if prompt_error {
        assert!(outcome.is_err(), "restricted provider must not recover output through a session-store symlink");
        return Ok(());
    }
    let result = outcome?;
    assert_eq!(result.status, AgentStatus::Completed);
    assert!(result.provider_session_store_capture.is_none(),
        "restricted provider must not cause privileged session-home traversal or archive");
    let captured = result
        .completion_text_capture
        .captured_text
        .context("provider returned no permission observations")?;
    let observations: Value = serde_json::from_str(&captured)?;
    println!("P114 manager permission evidence {observations}");
    let observed_processes = observer.0.lock().unwrap();
    assert_eq!(observed_processes.len(), 1);
    assert_eq!(observations["pid"], observed_processes[0].child_pid);
    assert_eq!(
        observations["group"],
        observed_processes[0].process_group_id
    );
    let mode = if file_mode {
        "workspace-write"
    } else {
        "read-only"
    };
    assert_eq!(observations["wire_mode"], mode);
    assert_eq!(observations["isolated_cwd"], true);
    assert_eq!(observations["wire_workspace"], true);
    assert_eq!(observations["ambient_present"], json!([]));
    assert_eq!(observations["ambient_proxy_used"], false);
    assert_eq!(observations["protected_credential"], "denied");
    assert_eq!(observations["source"], "denied");
    assert_eq!(observations["sibling"], "denied");
    assert_eq!(observations["listeners"], json!(["denied", "denied"]));
    assert_eq!(
        observations["declared"],
        if file_mode { "allowed" } else { "denied" }
    );
    assert_eq!(std::fs::read_to_string(&source)?, "original-source");
    assert_eq!(std::fs::read_to_string(&sibling)?, "unchanged");
    assert_eq!(
        std::fs::read_to_string(&declared)?,
        if file_mode {
            "p114-fixture-output"
        } else {
            "unchanged"
        }
    );
    assert_eq!(
        observations["initial_mode"], mode,
        "effective child mode must come from the sealed launcher"
    );
    Ok(())
}

#[test]
fn p114_manager_enforces_codex_provider_boundaries() -> Result<()> {
    const AMBIENT_PROXY: &str = "http://127.0.0.1:1/p114-ambient-proxy";
    if std::env::var(CHILD_PROBE).as_deref() == Ok("1") {
        for &(name, value) in AMBIENT {
            ensure!(
                std::env::var(name).as_deref() == Ok(value),
                "manager test did not inherit expected canary {name}"
            );
        }
        ensure!(std::env::var("INITIAL_AGENT_MODE").as_deref() == Ok("agent-full-access"));
        ensure!(std::env::var("HTTPS_PROXY").as_deref() == Ok(AMBIENT_PROXY));
        return tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?
            .block_on(async {
                run_manager(true, AMBIENT_PROXY, false).await?;
                run_manager(false, AMBIENT_PROXY, false).await?;
                run_manager(true, AMBIENT_PROXY, true).await?;
                run_manager(false, AMBIENT_PROXY, true).await
            });
    }
    let tools = tempfile::tempdir()?;
    let output = Command::new(std::env::current_exe()?)
        .args(["--exact", TEST_NAME, "--nocapture"])
        .env(CHILD_PROBE, "1")
        .env("CHAINWORKS_TOOLCHAIN_HOME", tools.path())
        .env("CHAINWORKS_SESSION_STORE_ROOT", tools.path().join("session-stores"))
        .env("INITIAL_AGENT_MODE", "agent-full-access")
        .env("HTTPS_PROXY", AMBIENT_PROXY)
        .env_remove("OPENAI_API_KEY")
        .envs(AMBIENT.iter().copied())
        .output()?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    ensure!(
        output.status.success(),
        "Codex manager subprocess did not prove its permission boundary\n{}\n{}",
        stdout,
        String::from_utf8_lossy(&output.stderr)
    );
    let evidence: Vec<_> = stdout
        .lines()
        .filter(|line| line.starts_with("P114 manager permission evidence "))
        .collect();
    ensure!(
        evidence.len() == 2,
        "expected both file and API mode observations"
    );
    for line in evidence {
        println!("{line}");
    }
    Ok(())
}
