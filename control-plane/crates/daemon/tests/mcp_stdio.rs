use std::fs;
use std::io::{BufRead, BufReader, Write};
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::Stdio;
use std::time::{Duration, Instant};

#[path = "support/historical.rs"]
mod historical;


const KNOWN_TOKEN: &str = "known-mcp-token-xxxxxxxxxxxxxxxx";

struct McpClient {
    _home: tempfile::TempDir,
    principal_path: PathBuf,
    child: std::process::Child,
    stdin: std::process::ChildStdin,
    stdout_reader: BufReader<std::process::ChildStdout>,
}

impl McpClient {
    fn spawn(extra_env: &[(&str, &str)]) -> Self {
        let (_home, principal_path) = write_principal_fixture();
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(pg_fixture::daemon(_home.path(), None))
            .unwrap();
        let mut cmd = historical::command(_home.path());
        cmd.env("CHAINWORKS_TEST_TRANSPORT", "mcp")
            .env("CHAINWORKS_AUTH_PRINCIPALS_PATH", &principal_path);
        for (k, v) in extra_env {
            cmd.env(k, v);
        }
        let mut child = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            // Nobody reads a stderr pipe here, and startup logs can fill one:
            // macOS caps a pipe at 16 KiB when pipe memory is short.
            .stderr(Stdio::inherit())
            .spawn()
            .expect("spawn control-plane in mcp mode");
        let stdin = child.stdin.take().expect("stdin should be piped");
        let stdout_reader = BufReader::new(child.stdout.take().expect("stdout should be piped"));
        Self {
            _home,
            principal_path,
            child,
            stdin,
            stdout_reader,
        }
    }

    fn send_raw_line(&mut self, frame: &str) -> String {
        writeln!(self.stdin, "{frame}").expect("write stdio request");
        self.stdin.flush().expect("flush stdio request");
        let mut line = String::new();
        self.stdout_reader
            .read_line(&mut line)
            .expect("read stdout line");
        line
    }

    fn send_raw(&mut self, frame: &str) -> serde_json::Value {
        let line = self.send_raw_line(frame);
        serde_json::from_str(line.trim()).expect("stdio response should be JSON")
    }

    fn call(&mut self, id: u64, method: &str, params: serde_json::Value) -> serde_json::Value {
        let req = serde_json::json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        });
        self.send_raw(&req.to_string())
    }

    fn init_with_token(&mut self, id: u64, token: &str) -> serde_json::Value {
        self.call(
            id,
            "initialize",
            serde_json::json!({ "clientInfo": { "principal_token": token } }),
        )
    }

    fn init_known(&mut self) -> serde_json::Value {
        let resp = self.init_with_token(1, KNOWN_TOKEN);
        assert!(resp["result"]["serverInfo"]["name"].as_str().is_some());
        resp
    }

    fn reload_principals(&self, json: &str) {
        fs::write(&self.principal_path, json).expect("write updated principal fixture");
        set_owner_only_permissions(&self.principal_path);
        std::thread::sleep(Duration::from_millis(1500));
    }

    fn kill_and_cleanup(mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = fs::remove_file(&self.principal_path);
    }

    fn assert_exits(mut self, timeout: Duration) {
        let deadline = Instant::now() + timeout;
        loop {
            if self.child.try_wait().expect("poll child exit").is_some() {
                let _ = fs::remove_file(&self.principal_path);
                return;
            }
            if Instant::now() >= deadline {
                let _ = self.child.kill();
                let _ = self.child.wait();
                panic!("child did not exit within {:?}", timeout);
            }
            std::thread::sleep(Duration::from_millis(25));
        }
    }
}

fn assert_unauthorized(response: &serde_json::Value) {
    assert_eq!(response["error"]["code"], -32000);
    // SEC-REQ-1: All auth failures collapse to a single opaque message.
    assert_eq!(response["error"]["message"], "unauthorized");
}

#[test]
fn mcp_mode_keeps_stdout_protocol_clean_for_initialize() {
    let mut client = McpClient::spawn(&[]);
    let first_line =
        client.send_raw_line(r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#);
    assert!(
        first_line.trim_start().starts_with("{\"jsonrpc\":"),
        "stdout must start with MCP JSON-RPC, got: {}",
        first_line
    );
    client.kill_and_cleanup();
}

#[test]
fn test_mcp_stdio_rejects_first_frame_other_than_initialize() {
    let mut client = McpClient::spawn(&[]);
    let response = client.call(7, "tools/list", serde_json::json!({}));
    assert_eq!(response["error"]["code"], -32002);
    assert_eq!(response["error"]["message"], "server not initialized");
    client.assert_exits(Duration::from_secs(2));
}

#[test]
fn test_mcp_stdio_rejects_initialize_without_principal_token() {
    let mut client = McpClient::spawn(&[]);
    let response = client.call(1, "initialize", serde_json::json!({ "clientInfo": {} }));
    assert_unauthorized(&response);
    client.assert_exits(Duration::from_secs(2));
}

#[test]
fn test_mcp_stdio_rejects_initialize_with_unknown_principal_token() {
    let mut client = McpClient::spawn(&[]);
    let response = client.init_with_token(1, "unknown-mcp-token-xxxxxxxxxxxxxx");
    assert_unauthorized(&response);
    client.assert_exits(Duration::from_secs(2));
}

#[test]
fn test_mcp_stdio_binds_principal_for_session_lifetime() {
    let mut client = McpClient::spawn(&[]);
    client.init_known();
    let tools_response = client.call(2, "tools/list", serde_json::json!({}));
    let tools = tools_response["result"]["tools"].as_array().unwrap();
    assert!(tools.iter().any(|tool| tool["name"] == "runs_start"));
    client.kill_and_cleanup();
}

#[test]
fn sec_high_001_mcp_stdio_revalidates_session_after_principal_revocation() {
    let mut client = McpClient::spawn(&[("CHAINWORKS_PRINCIPALS_RELOAD_SECS", "1")]);
    client.init_known();
    client.reload_principals(r#"{"schema_version":2,"principals":[]}"#);
    let response = client.call(2, "tools/list", serde_json::json!({}));
    assert_unauthorized(&response);
    client.assert_exits(Duration::from_secs(2));
}

#[test]
fn sec_high_001_mcp_stdio_revalidates_session_after_principal_disabled() {
    let mut client = McpClient::spawn(&[("CHAINWORKS_PRINCIPALS_RELOAD_SECS", "1")]);
    client.init_known();
    client.reload_principals(&principal_fixture_json("operator", true));
    let response = client.call(2, "tools/list", serde_json::json!({}));
    assert_unauthorized(&response);
    client.assert_exits(Duration::from_secs(2));
}

#[test]
fn sec_high_001_mcp_stdio_revalidates_session_after_principal_rescope() {
    let mut client = McpClient::spawn(&[("CHAINWORKS_PRINCIPALS_RELOAD_SECS", "1")]);
    client.init_known();
    client.reload_principals(&principal_fixture_json("observer", false));
    let response = client.call(2, "tools/list", serde_json::json!({}));
    assert!(
        response.get("error").is_none(),
        "re-scoped stdio principal should remain authorized with current scope: {response}"
    );
    let tools = response["result"]["tools"]
        .as_array()
        .expect("tools/list result");
    assert!(
        !tools.iter().any(|tool| tool["name"] == "runs_start"),
        "re-scoped Observer principal must not retain stale Operator runs.start capability"
    );
    client.kill_and_cleanup();
}

#[test]
fn test_mcp_stdio_rejects_reinitialize_mid_session() {
    let mut client = McpClient::spawn(&[]);
    let _ = client.init_with_token(1, KNOWN_TOKEN);
    let response = client.init_with_token(2, KNOWN_TOKEN);
    assert_eq!(response["error"]["code"], -32600);
    assert_eq!(response["error"]["message"], "Session already initialized");
    client.kill_and_cleanup();
}

fn write_principal_fixture() -> (tempfile::TempDir, PathBuf) {
    // The shim socket lives under HOME and must fit the Unix address limit.
    let home = tempfile::tempdir_in("/tmp").expect("create isolated MCP home");
    #[cfg(unix)]
    fs::set_permissions(home.path(), fs::Permissions::from_mode(0o700))
        .expect("set principal fixture directory permissions");
    let principal_path = home.path().join("principals.json");
    fs::write(&principal_path, principal_fixture_json("operator", false))
        .expect("write principal fixture");
    set_owner_only_permissions(&principal_path);
    (home, principal_path)
}

fn principal_fixture_json(class: &str, disabled: bool) -> String {
    let mut entry = serde_json::json!({
        "token": KNOWN_TOKEN,
        "id": "default-operator",
        "class": class,
        "surface_policies": {
            "graphql": {
                "allow_queries": true,
                "allow_subscriptions": true,
                "allowed_mutations": ["approveApproval", "rejectApproval"]
            },
            "mcp": {
                "allowed_tools": ["runs.start"]
            }
        }
    });
    if disabled {
        entry["disabled"] = serde_json::json!(true);
    }
    serde_json::json!({ "schema_version": 2, "principals": [entry] }).to_string()
}

fn set_owner_only_permissions(path: &PathBuf) {
    #[cfg(unix)]
    {
        let mut permissions = fs::metadata(path)
            .expect("principal fixture metadata")
            .permissions();
        permissions.set_mode(0o600);
        fs::set_permissions(path, permissions).expect("set principal fixture permissions");
    }
}

mod pg_fixture {
    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../db/src/test_postgres.rs"
    ));
}
