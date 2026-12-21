use std::fs;
use std::io::{BufRead, BufReader, Write};
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::Stdio;
use std::time::{Duration, Instant};

#[path = "support/historical.rs"]
mod historical;

#[test]
fn mcp_mode_keeps_stdout_protocol_clean_for_initialize() {
    let (home, principal_path) = write_principal_fixture();
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(pg_fixture::daemon(home.path(), None))
        .unwrap();

    let mut child = historical::command(home.path())
        .env("CHAINWORKS_TEST_TRANSPORT", "mcp")
        .env("CHAINWORKS_AUTH_PRINCIPALS_PATH", &principal_path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn control-plane in mcp mode");

    let stdin = child.stdin.as_mut().expect("stdin should be piped");
    writeln!(
        stdin,
        "{{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{{}}}}"
    )
    .expect("write initialize request");
    stdin.flush().expect("flush initialize request");

    let stdout = child.stdout.take().expect("stdout should be piped");
    let mut stdout_reader = BufReader::new(stdout);
    let mut first_line = String::new();
    stdout_reader
        .read_line(&mut first_line)
        .expect("read first stdout line");

    assert!(
        first_line.trim_start().starts_with("{\"jsonrpc\":"),
        "stdout must start with MCP JSON-RPC, got: {}",
        first_line
    );

    let _ = child.kill();
    let _ = child.wait();
    let _ = fs::remove_file(principal_path);
}

#[test]
fn test_mcp_stdio_rejects_first_frame_other_than_initialize() {
    let (home, principal_path) = write_principal_fixture();
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(pg_fixture::daemon(home.path(), None))
        .unwrap();

    let mut child = historical::command(home.path())
        .env("CHAINWORKS_TEST_TRANSPORT", "mcp")
        .env("CHAINWORKS_AUTH_PRINCIPALS_PATH", &principal_path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn control-plane in mcp mode");

    let stdin = child.stdin.as_mut().expect("stdin should be piped");
    writeln!(
        stdin,
        "{{\"jsonrpc\":\"2.0\",\"id\":7,\"method\":\"tools/list\",\"params\":{{}}}}"
    )
    .expect("write pre-initialize request");
    stdin.flush().expect("flush pre-initialize request");

    let stdout = child.stdout.take().expect("stdout should be piped");
    let mut stdout_reader = BufReader::new(stdout);
    let mut first_line = String::new();
    stdout_reader
        .read_line(&mut first_line)
        .expect("read first stdout line");

    let response: serde_json::Value =
        serde_json::from_str(first_line.trim()).expect("stdio response should be JSON");
    assert_eq!(response["error"]["code"], -32002);
    assert_eq!(response["error"]["message"], "server not initialized");

    assert_child_exits(&mut child, Duration::from_secs(2));
    let _ = fs::remove_file(principal_path);
}

#[test]
fn test_mcp_stdio_rejects_initialize_without_principal_token() {
    let (home, principal_path) = write_principal_fixture();
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(pg_fixture::daemon(home.path(), None))
        .unwrap();

    let mut child = historical::command(home.path())
        .env("CHAINWORKS_TEST_TRANSPORT", "mcp")
        .env("CHAINWORKS_AUTH_PRINCIPALS_PATH", &principal_path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn control-plane in mcp mode");

    let stdin = child.stdin.as_mut().expect("stdin should be piped");
    writeln!(
        stdin,
        "{{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{{\"clientInfo\":{{}}}}}}"
    )
    .expect("write initialize request");
    stdin.flush().expect("flush initialize request");

    let stdout = child.stdout.take().expect("stdout should be piped");
    let mut stdout_reader = BufReader::new(stdout);
    let mut first_line = String::new();
    stdout_reader
        .read_line(&mut first_line)
        .expect("read first stdout line");

    let response: serde_json::Value =
        serde_json::from_str(first_line.trim()).expect("stdio response should be JSON");
    assert_eq!(response["error"]["code"], -32000);
    // SEC-REQ-1: All auth failures collapse to a single opaque message.
    assert_eq!(response["error"]["message"], "unauthorized");

    assert_child_exits(&mut child, Duration::from_secs(2));
    let _ = fs::remove_file(principal_path);
}

#[test]
fn test_mcp_stdio_rejects_initialize_with_unknown_principal_token() {
    let (home, principal_path) = write_principal_fixture();
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(pg_fixture::daemon(home.path(), None))
        .unwrap();

    let mut child = historical::command(home.path())
        .env("CHAINWORKS_TEST_TRANSPORT", "mcp")
        .env("CHAINWORKS_AUTH_PRINCIPALS_PATH", &principal_path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn control-plane in mcp mode");

    let stdin = child.stdin.as_mut().expect("stdin should be piped");
    writeln!(
        stdin,
        "{{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{{\"clientInfo\":{{\"principal_token\":\"unknown-mcp-token-xxxxxxxxxxxxxx\"}}}}}}"
    )
    .expect("write initialize request");
    stdin.flush().expect("flush initialize request");

    let stdout = child.stdout.take().expect("stdout should be piped");
    let mut stdout_reader = BufReader::new(stdout);
    let mut first_line = String::new();
    stdout_reader
        .read_line(&mut first_line)
        .expect("read first stdout line");

    let response: serde_json::Value =
        serde_json::from_str(first_line.trim()).expect("stdio response should be JSON");
    assert_eq!(response["error"]["code"], -32000);
    // SEC-REQ-1: All auth failures collapse to a single opaque message.
    assert_eq!(response["error"]["message"], "unauthorized");

    assert_child_exits(&mut child, Duration::from_secs(2));
    let _ = fs::remove_file(principal_path);
}

#[test]
fn test_mcp_stdio_binds_principal_for_session_lifetime() {
    let (home, principal_path) = write_principal_fixture();
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(pg_fixture::daemon(home.path(), None))
        .unwrap();

    let mut child = historical::command(home.path())
        .env("CHAINWORKS_TEST_TRANSPORT", "mcp")
        .env("CHAINWORKS_AUTH_PRINCIPALS_PATH", &principal_path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn control-plane in mcp mode");

    let mut stdin = child.stdin.take().expect("stdin should be piped");
    let stdout = child.stdout.take().expect("stdout should be piped");
    let mut stdout_reader = BufReader::new(stdout);

    writeln!(
        stdin,
        "{{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{{\"clientInfo\":{{\"principal_token\":\"known-mcp-token-xxxxxxxxxxxxxxxx\"}}}}}}"
    )
    .expect("write initialize request");
    stdin.flush().expect("flush initialize request");
    let init_response = read_json_line(&mut stdout_reader);
    assert!(init_response["result"]["serverInfo"]["name"]
        .as_str()
        .is_some());

    writeln!(
        stdin,
        "{{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/list\",\"params\":{{}}}}"
    )
    .expect("write tools/list request");
    stdin.flush().expect("flush tools/list request");
    let tools_response = read_json_line(&mut stdout_reader);
    let tools = tools_response["result"]["tools"].as_array().unwrap();
    assert!(tools.iter().any(|tool| tool["name"] == "runs_start"));

    let _ = child.kill();
    let _ = child.wait();
    let _ = fs::remove_file(principal_path);
}

#[test]
fn sec_high_001_mcp_stdio_revalidates_session_after_principal_revocation() {
    let (home, principal_path) = write_principal_fixture();
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(pg_fixture::daemon(home.path(), None))
        .unwrap();

    let mut child = historical::command(home.path())
        .env("CHAINWORKS_TEST_TRANSPORT", "mcp")
        .env("CHAINWORKS_AUTH_PRINCIPALS_PATH", &principal_path)
        .env("CHAINWORKS_PRINCIPALS_RELOAD_SECS", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn control-plane in mcp mode");

    let mut stdin = child.stdin.take().expect("stdin should be piped");
    let stdout = child.stdout.take().expect("stdout should be piped");
    let mut stdout_reader = BufReader::new(stdout);

    writeln!(
        stdin,
        "{{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{{\"clientInfo\":{{\"principal_token\":\"known-mcp-token-xxxxxxxxxxxxxxxx\"}}}}}}"
    )
    .expect("write initialize request");
    stdin.flush().expect("flush initialize request");
    let init_response = read_json_line(&mut stdout_reader);
    assert!(init_response["result"]["serverInfo"]["name"]
        .as_str()
        .is_some());

    fs::write(&principal_path, revoked_principal_fixture_json()).expect("write revoked fixture");
    set_owner_only_permissions(&principal_path);
    std::thread::sleep(Duration::from_millis(1500));

    writeln!(
        stdin,
        "{{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/list\",\"params\":{{}}}}"
    )
    .expect("write tools/list request after revocation");
    stdin
        .flush()
        .expect("flush tools/list request after revocation");
    let response = read_json_line(&mut stdout_reader);
    assert_eq!(response["error"]["code"], -32000);
    assert_eq!(response["error"]["message"], "unauthorized");

    assert_child_exits(&mut child, Duration::from_secs(2));
    let _ = fs::remove_file(principal_path);
}

#[test]
fn sec_high_001_mcp_stdio_revalidates_session_after_principal_disabled() {
    let (home, principal_path) = write_principal_fixture();
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(pg_fixture::daemon(home.path(), None))
        .unwrap();

    let mut child = historical::command(home.path())
        .env("CHAINWORKS_TEST_TRANSPORT", "mcp")
        .env("CHAINWORKS_AUTH_PRINCIPALS_PATH", &principal_path)
        .env("CHAINWORKS_PRINCIPALS_RELOAD_SECS", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn control-plane in mcp mode");

    let mut stdin = child.stdin.take().expect("stdin should be piped");
    let stdout = child.stdout.take().expect("stdout should be piped");
    let mut stdout_reader = BufReader::new(stdout);

    writeln!(
        stdin,
        "{{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{{\"clientInfo\":{{\"principal_token\":\"known-mcp-token-xxxxxxxxxxxxxxxx\"}}}}}}"
    )
    .expect("write initialize request");
    stdin.flush().expect("flush initialize request");
    let init_response = read_json_line(&mut stdout_reader);
    assert!(init_response["result"]["serverInfo"]["name"]
        .as_str()
        .is_some());

    fs::write(&principal_path, disabled_principal_fixture_json()).expect("write disabled fixture");
    set_owner_only_permissions(&principal_path);
    std::thread::sleep(Duration::from_millis(1500));

    writeln!(
        stdin,
        "{{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/list\",\"params\":{{}}}}"
    )
    .expect("write tools/list request after disable");
    stdin
        .flush()
        .expect("flush tools/list request after disable");
    let response = read_json_line(&mut stdout_reader);
    assert_eq!(response["error"]["code"], -32000);
    assert_eq!(response["error"]["message"], "unauthorized");

    assert_child_exits(&mut child, Duration::from_secs(2));
    let _ = fs::remove_file(principal_path);
}

#[test]
fn sec_high_001_mcp_stdio_revalidates_session_after_principal_rescope() {
    let (home, principal_path) = write_principal_fixture();
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(pg_fixture::daemon(home.path(), None))
        .unwrap();

    let mut child = historical::command(home.path())
        .env("CHAINWORKS_TEST_TRANSPORT", "mcp")
        .env("CHAINWORKS_AUTH_PRINCIPALS_PATH", &principal_path)
        .env("CHAINWORKS_PRINCIPALS_RELOAD_SECS", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn control-plane in mcp mode");

    let mut stdin = child.stdin.take().expect("stdin should be piped");
    let stdout = child.stdout.take().expect("stdout should be piped");
    let mut stdout_reader = BufReader::new(stdout);

    writeln!(
        stdin,
        "{{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{{\"clientInfo\":{{\"principal_token\":\"known-mcp-token-xxxxxxxxxxxxxxxx\"}}}}}}"
    )
    .expect("write initialize request");
    stdin.flush().expect("flush initialize request");
    let init_response = read_json_line(&mut stdout_reader);
    assert!(init_response["result"]["serverInfo"]["name"]
        .as_str()
        .is_some());

    fs::write(&principal_path, observer_rescoped_principal_fixture_json())
        .expect("write re-scoped fixture");
    set_owner_only_permissions(&principal_path);
    std::thread::sleep(Duration::from_millis(1500));

    writeln!(
        stdin,
        "{{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/list\",\"params\":{{}}}}"
    )
    .expect("write tools/list request after rescope");
    stdin
        .flush()
        .expect("flush tools/list request after rescope");
    let response = read_json_line(&mut stdout_reader);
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

    let _ = child.kill();
    let _ = child.wait();
    let _ = fs::remove_file(principal_path);
}

#[test]
fn test_mcp_stdio_rejects_reinitialize_mid_session() {
    let (home, principal_path) = write_principal_fixture();
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(pg_fixture::daemon(home.path(), None))
        .unwrap();

    let mut child = historical::command(home.path())
        .env("CHAINWORKS_TEST_TRANSPORT", "mcp")
        .env("CHAINWORKS_AUTH_PRINCIPALS_PATH", &principal_path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn control-plane in mcp mode");

    let mut stdin = child.stdin.take().expect("stdin should be piped");
    let stdout = child.stdout.take().expect("stdout should be piped");
    let mut stdout_reader = BufReader::new(stdout);

    writeln!(
        stdin,
        "{{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{{\"clientInfo\":{{\"principal_token\":\"known-mcp-token-xxxxxxxxxxxxxxxx\"}}}}}}"
    )
    .expect("write initialize request");
    stdin.flush().expect("flush initialize request");
    let _ = read_json_line(&mut stdout_reader);

    writeln!(
        stdin,
        "{{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"initialize\",\"params\":{{\"clientInfo\":{{\"principal_token\":\"known-mcp-token-xxxxxxxxxxxxxxxx\"}}}}}}"
    )
    .expect("write second initialize request");
    stdin.flush().expect("flush second initialize request");
    let response = read_json_line(&mut stdout_reader);
    assert_eq!(response["error"]["code"], -32600);
    assert_eq!(response["error"]["message"], "Session already initialized");

    let _ = child.kill();
    let _ = child.wait();
    let _ = fs::remove_file(principal_path);
}

fn read_json_line<R: BufRead>(reader: &mut R) -> serde_json::Value {
    let mut line = String::new();
    reader.read_line(&mut line).expect("read stdout line");
    serde_json::from_str(line.trim()).expect("stdio response should be JSON")
}

fn write_principal_fixture() -> (tempfile::TempDir, PathBuf) {
    // The shim socket lives under HOME and must fit the Unix address limit.
    let home = tempfile::tempdir_in("/tmp").expect("create isolated MCP home");
    #[cfg(unix)]
    fs::set_permissions(home.path(), fs::Permissions::from_mode(0o700))
        .expect("set principal fixture directory permissions");
    let principal_path = home.path().join("principals.json");
    fs::write(&principal_path, principal_fixture_json()).expect("write principal fixture");
    set_owner_only_permissions(&principal_path);
    (home, principal_path)
}

fn principal_fixture_json() -> &'static str {
    r#"{
      "schema_version": 2,
      "principals": [
        {
          "token": "known-mcp-token-xxxxxxxxxxxxxxxx",
          "id": "default-operator",
          "class": "operator",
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
        }
      ]
    }"#
}

fn revoked_principal_fixture_json() -> &'static str {
    r#"{
      "schema_version": 2,
      "principals": []
    }"#
}

fn disabled_principal_fixture_json() -> &'static str {
    r#"{
      "schema_version": 2,
      "principals": [
        {
          "token": "known-mcp-token-xxxxxxxxxxxxxxxx",
          "id": "default-operator",
          "class": "operator",
          "disabled": true,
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
        }
      ]
    }"#
}

fn observer_rescoped_principal_fixture_json() -> &'static str {
    r#"{
      "schema_version": 2,
      "principals": [
        {
          "token": "known-mcp-token-xxxxxxxxxxxxxxxx",
          "id": "default-operator",
          "class": "observer",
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
        }
      ]
    }"#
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

fn assert_child_exits(child: &mut std::process::Child, timeout: Duration) {
    let deadline = Instant::now() + timeout;
    loop {
        if child.try_wait().expect("poll child exit").is_some() {
            return;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("child did not exit within {:?}", timeout);
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

mod pg_fixture {
    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../db/src/test_postgres.rs"
    ));
}
