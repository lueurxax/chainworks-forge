//! A dedicated, non-retrying stdio bridge for one prepared headless workspace.

use std::{collections::BTreeSet, process::Stdio, time::Duration};

use anyhow::{bail, ensure, Context, Result};
use domain::xcode_contract as contract;
use serde_json::{json, Value};
use tokio::{
    io::{AsyncBufRead, AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::{Child, ChildStdin, ChildStdout, Command},
    time::{timeout, timeout_at, Instant},
};

use crate::{
    xcode_headless::{HeadlessPeer, HeadlessPeerFactory},
    xcode_headless_host::HostSnapshot,
};

pub struct ProcessHeadlessPeerFactory;

#[async_trait::async_trait]
impl HeadlessPeerFactory for ProcessHeadlessPeerFactory {
    async fn connect(
        &self,
        host: &HostSnapshot,
        deadline: Instant,
    ) -> Result<Box<dyn HeadlessPeer>> {
        ensure!(cfg!(target_os = "macos"), "headless_host_unsupported");
        Ok(Box::new(ProcessPeer::connect(host, deadline)?))
    }
}

const RESPONSE_BUDGET: usize = 8 * contract::MAX_JSON_BYTES;

struct ProcessPeer {
    child: Option<Child>,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    next_id: u64,
    stopped: bool,
    initialized: bool,
    deadline: Instant,
}

impl ProcessPeer {
    fn connect(host: &HostSnapshot, deadline: Instant) -> Result<Self> {
        let bridge = host
            .generation
            .developer_dir
            .join("usr/bin/mcpbridge")
            .canonicalize()
            .context("headless_bridge_missing")?;
        ensure!(
            bridge.starts_with(&host.generation.developer_dir),
            "headless_bridge_installation_mismatch"
        );
        let mut command = Command::new(bridge);
        command
            .env_clear()
            .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
            .env("HOME", &host.operator_home)
            .env("USER", &host.account_name)
            .env("LOGNAME", &host.account_name)
            .env("TMPDIR", &host.darwin_tmpdir)
            .env("DEVELOPER_DIR", &host.generation.developer_dir)
            .env("MCP_XCODE_PID", host.generation.pid.to_string())
            .current_dir("/");
        Self::spawn(command, deadline)
    }

    fn spawn(mut command: Command, deadline: Instant) -> Result<Self> {
        ensure!(Instant::now() < deadline, "headless_bridge_timeout");
        crate::transport::isolate_process_group(&mut command);
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .context("headless_bridge_spawn_failed")?;
        let stdin = child
            .stdin
            .take()
            .context("headless_bridge_stdin_missing")?;
        let stdout = BufReader::new(
            child
                .stdout
                .take()
                .context("headless_bridge_stdout_missing")?,
        );
        Ok(Self {
            child: Some(child),
            stdin,
            stdout,
            next_id: 1,
            stopped: false,
            initialized: false,
            deadline,
        })
    }

    async fn exchange(&mut self, method: &str, params: Value) -> Result<Value> {
        ensure!(!self.stopped, "headless_transport_stopped");
        ensure!(Instant::now() < self.deadline, "headless_bridge_timeout");
        ensure!(
            matches!(method, "initialize" | "tools/list" | "tools/call"),
            "headless_method_denied"
        );
        let id = self.next_id;
        ensure!(
            id < contract::MAX_SAFE_INTEGER,
            "headless_request_id_exhausted"
        );
        self.next_id += 1;
        let mut bytes =
            serde_json::to_vec(&json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}))?;
        ensure!(
            bytes.len() < contract::MAX_JSON_BYTES,
            "headless_request_size"
        );
        bytes.push(b'\n');
        // An interrupted write/read cannot later reuse this stream or its IDs.
        self.stopped = true;
        let result = timeout_at(self.deadline, async {
            let mut sent = false;
            let mut response = None;
            let mut received = 0;
            let mut frames = 0;
            loop {
                // Check bytes already queued on either side of the response. A
                // schema change there invalidates the response or the next call.
                let pending = self.pending_output()?;
                if !pending {
                    if let Some(value) = response.take() {
                        return Ok(value);
                    }
                }
                ensure!(frames < 65, "headless_notification_limit");
                ensure!(received < RESPONSE_BUDGET, "headless_response_budget");
                if !pending && !sent {
                    ensure!(Instant::now() < self.deadline, "headless_bridge_timeout");
                    self.stdin
                        .write_all(&bytes)
                        .await
                        .context("headless_bridge_write_failed")?;
                    sent = true;
                }
                let line = bounded_line(&mut self.stdout).await?;
                frames += 1;
                received += line.len();
                ensure!(received <= RESPONSE_BUDGET, "headless_response_budget");
                if let Some(value) = decode_response(&line, id)? {
                    ensure!(sent && response.is_none(), "headless_rpc_envelope");
                    response = Some(value);
                }
            }
        })
        .await
        .unwrap_or_else(|_| Err(anyhow::anyhow!("headless_bridge_timeout")));
        if result.is_ok() {
            self.stopped = false;
        } else {
            self.stop().await;
        }
        result
    }

    #[cfg(unix)]
    fn pending_output(&self) -> Result<bool> {
        use std::os::fd::AsRawFd;
        if !self.stdout.buffer().is_empty() {
            return Ok(true);
        }
        let mut available: libc::c_int = 0;
        // FIONREAD reports queued pipe bytes without waiting for another frame.
        let fd = self.stdout.get_ref().as_raw_fd();
        if unsafe { libc::ioctl(fd, libc::FIONREAD, &mut available) } < 0 {
            return Err(std::io::Error::last_os_error()).context("headless_bridge_read_failed");
        }
        Ok(available > 0)
    }

    #[cfg(not(unix))]
    fn pending_output(&self) -> Result<bool> {
        bail!("headless_host_unsupported")
    }

    async fn stop(&mut self) {
        self.stopped = true;
        if let Some(mut child) = self.child.take() {
            kill_bridge(&mut child);
            let _ = timeout(Duration::from_secs(5), child.wait()).await;
        }
    }
}

#[async_trait::async_trait]
impl HeadlessPeer for ProcessPeer {
    async fn initialize(&mut self) -> Result<()> {
        ensure!(
            !self.initialized && !self.stopped,
            "headless_initialize_state"
        );
        let result = self
            .exchange(
                "initialize",
                json!({
                    "protocolVersion":"2025-06-18", "capabilities":{},
                    "clientInfo":{"name":"chainworks-headless","version":"1"}
                }),
            )
            .await?;
        contract::validate_initialize(&result)?;
        self.stopped = true;
        timeout_at(
            self.deadline,
            self.stdin
                .write_all(b"{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n"),
        )
        .await
        .map_err(|_| anyhow::anyhow!("headless_bridge_timeout"))??;
        self.stopped = false;
        let mut tools = Vec::new();
        let mut cursor = None;
        let mut seen = BTreeSet::new();
        for _ in 0..16 {
            let params = cursor
                .as_ref()
                .map_or(json!({}), |cursor| json!({"cursor":cursor}));
            let page = self.exchange("tools/list", params).await?;
            let object = page.as_object().context("headless_tool_list_shape")?;
            ensure!(
                object
                    .keys()
                    .all(|key| matches!(key.as_str(), "tools" | "nextCursor")),
                "headless_tool_list_shape"
            );
            let items = page["tools"]
                .as_array()
                .context("headless_tool_list_shape")?;
            ensure!(tools.len() + items.len() <= 256, "headless_tool_list_size");
            tools.extend(items.iter().cloned());
            if let Some(next) = page.get("nextCursor") {
                let next = next
                    .as_str()
                    .filter(|value| {
                        !value.is_empty()
                            && value.len() <= 1024
                            && !value.chars().any(char::is_control)
                    })
                    .context("headless_cursor_shape")?;
                ensure!(seen.insert(next.to_owned()), "headless_cursor_cycle");
                cursor = Some(next.to_owned());
            } else {
                contract::validate_upstream_tools(&tools)?;
                self.initialized = true;
                return Ok(());
            }
        }
        bail!("headless_tool_list_pages")
    }

    async fn open(&mut self, project_path: &str) -> Result<Value> {
        ensure!(self.initialized, "headless_contract_unverified");
        let arguments = json!({"path":project_path});
        contract::validate_open_arguments(&arguments)?;
        self.exchange(
            "tools/call",
            json!({"name":"XcodeOpenWorkspace","arguments":arguments}),
        )
        .await
    }

    async fn read(&mut self, arguments: Value) -> Result<Value> {
        ensure!(self.initialized, "headless_contract_unverified");
        self.exchange(
            "tools/call",
            json!({"name":"XcodeRead","arguments":arguments}),
        )
        .await
    }
}

fn kill_bridge(child: &mut Child) {
    #[cfg(unix)]
    if let Some(pid) = child.id() {
        crate::transport::signal_process_group(pid, libc::SIGKILL);
    }
    let _ = child.start_kill();
}

impl Drop for ProcessPeer {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            kill_bridge(&mut child);
            if let Ok(runtime) = tokio::runtime::Handle::try_current() {
                runtime.spawn(async move {
                    let _ = timeout(Duration::from_secs(5), child.wait()).await;
                });
            }
        }
    }
}

async fn bounded_line<R: AsyncBufRead + Unpin>(reader: &mut R) -> Result<Vec<u8>> {
    let mut line = Vec::new();
    loop {
        let bytes = reader
            .fill_buf()
            .await
            .context("headless_bridge_read_failed")?;
        ensure!(!bytes.is_empty(), "headless_bridge_eof");
        let count = bytes
            .iter()
            .position(|byte| *byte == b'\n')
            .map_or(bytes.len(), |index| index + 1);
        ensure!(
            line.len() + count <= contract::MAX_JSON_BYTES,
            "headless_line_size"
        );
        let complete = bytes[count - 1] == b'\n';
        line.extend_from_slice(&bytes[..count]);
        reader.consume(count);
        if complete {
            return Ok(line);
        }
    }
}

fn decode_response(bytes: &[u8], id: u64) -> Result<Option<Value>> {
    let value = contract::parse_unique_json(bytes)?;
    let object = value.as_object().context("headless_rpc_envelope")?;
    ensure!(value["jsonrpc"] == "2.0", "headless_rpc_envelope");
    if let Some(method) = value.get("method").and_then(Value::as_str) {
        ensure!(
            object
                .keys()
                .all(|key| matches!(key.as_str(), "jsonrpc" | "method" | "params"))
                && matches!(method, "notifications/message" | "notifications/progress")
                && object.get("params").is_none_or(Value::is_object),
            "headless_rpc_notification"
        );
        return Ok(None);
    }
    ensure!(
        object
            .keys()
            .all(|key| matches!(key.as_str(), "jsonrpc" | "id" | "result" | "error"))
            && value["id"].as_u64() == Some(id)
            && (object.contains_key("result") ^ object.contains_key("error")),
        "headless_rpc_envelope"
    );
    ensure!(!object.contains_key("error"), "headless_upstream_rpc_error");
    Ok(Some(value["result"].clone()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn response_requires_unique_keys_exact_id_and_exclusive_result() {
        let valid = br#"{"jsonrpc":"2.0","id":1,"result":{"ok":true}}"#;
        assert_eq!(decode_response(valid, 1).unwrap(), Some(json!({"ok":true})));
        for value in [
            r#"{"id":1,"result":{}}"#,
            r#"{"jsonrpc":"2.0","id":2,"result":{}}"#,
            r#"{"jsonrpc":"2.0","id":null,"result":{}}"#,
            r#"{"jsonrpc":"2.0","id":1,"result":{},"error":{}}"#,
            r#"{"jsonrpc":"2.0","id":1,"result":{"a":1,"a":2}}"#,
            r#"{"jsonrpc":"2.0","id":1,"result":{},"result":{}}"#,
            r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","result":{}}"#,
            r#"[{"jsonrpc":"2.0","id":1,"result":{}}]"#,
        ] {
            assert!(decode_response(value.as_bytes(), 1).is_err(), "{value}");
        }
    }

    #[test]
    fn only_known_bounded_notifications_are_accepted_without_result() {
        assert_eq!(
            decode_response(
                br#"{"jsonrpc":"2.0","method":"notifications/progress","params":{}}"#,
                1
            )
            .unwrap(),
            None
        );
        for method in [
            "tools/call",
            "notifications/tools/list_changed",
            "notifications/unknown",
        ] {
            let value = json!({"jsonrpc":"2.0","method":method,"params":{}});
            assert!(decode_response(&serde_json::to_vec(&value).unwrap(), 1).is_err());
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn process_response_is_correlated_and_an_error_permanently_stops_transport() {
        let mut command = Command::new("/bin/sh");
        command.arg("-c").arg("IFS= read -r line; printf '%s\\n' '{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"ready\":true}}'; IFS= read -r line; printf '%s\\n' '{\"jsonrpc\":\"2.0\",\"id\":999,\"result\":{}}'");
        let mut peer =
            ProcessPeer::spawn(command, Instant::now() + Duration::from_secs(120)).unwrap();
        assert_eq!(
            peer.exchange("initialize", json!({})).await.unwrap(),
            json!({"ready":true})
        );
        assert!(peer.exchange("tools/list", json!({})).await.is_err());
        assert!(peer.exchange("tools/list", json!({})).await.is_err());
    }

    #[test]
    fn backend_errors_are_static_and_never_include_raw_payloads() {
        let value = br#"{"jsonrpc":"2.0","id":1,"error":{"code":-32000,"message":"secret filesystem /private/example"}}"#;
        let error = decode_response(value, 1).unwrap_err().to_string();
        assert!(!error.contains("secret"));
        assert!(!error.contains("/private/example"));
    }

    #[tokio::test]
    async fn framing_bounds_unterminated_lines_and_rejects_eof() {
        let mut valid = std::io::Cursor::new(b"first\nsecond\n");
        assert_eq!(bounded_line(&mut valid).await.unwrap(), b"first\n");
        assert_eq!(bounded_line(&mut valid).await.unwrap(), b"second\n");
        assert!(bounded_line(&mut valid).await.is_err());
        let mut too_large = std::io::Cursor::new(vec![b'x'; contract::MAX_JSON_BYTES + 1]);
        assert!(bounded_line(&mut too_large).await.is_err());
        let mut partial = std::io::Cursor::new(b"partial");
        assert!(bounded_line(&mut partial).await.is_err());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn two_pinned_pipes_handshake_and_read_both_workspaces_without_reopening() {
        use crate::xcode_headless_host::ServiceGeneration;
        use std::{fs, os::unix::fs::PermissionsExt};

        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let bin = root.join("usr/bin");
        fs::create_dir_all(&bin).unwrap();
        let bridge = bin.join("mcpbridge");
        // A macOS /usr/bin/python3 shim would try to locate Xcode inside our
        // synthetic DEVELOPER_DIR. Pin the actual interpreter before the test.
        let python = std::process::Command::new("python3")
            .args(["-c", "import sys; print(sys.executable)"])
            .output()
            .unwrap();
        assert!(python.status.success());
        std::os::unix::fs::symlink(
            String::from_utf8(python.stdout).unwrap().trim(),
            bin.join("python"),
        )
        .unwrap();
        fs::write(
            &bridge,
            r#"#!/bin/sh
/usr/bin/env > "$DEVELOPER_DIR/usr/bin/environment.txt"
/bin/pwd > "$DEVELOPER_DIR/usr/bin/working-directory.txt"
exec "$DEVELOPER_DIR/usr/bin/python" "$DEVELOPER_DIR/usr/bin/headless_peer.py"
"#,
        )
        .unwrap();
        fs::write(
            bin.join("headless_peer.py"),
            include_str!("../tests/fixtures/headless_peer.py"),
        )
        .unwrap();
        fs::set_permissions(&bridge, fs::Permissions::from_mode(0o700)).unwrap();
        fs::write(
            bin.join("protocol.py"),
            include_str!("../tests/fixtures/protocol.py"),
        )
        .unwrap();
        fs::write(
            bin.join("tools.json"),
            include_bytes!("../../../contracts/xcode-headless/v1/upstream-capture.json"),
        )
        .unwrap();
        let host = HostSnapshot {
            generation: ServiceGeneration {
                uid: 1,
                pid: 17,
                start_sec: 1,
                start_usec: 0,
                boot_id: "boot".into(),
                developer_dir: root.clone(),
                executable: bridge,
                bundle_id: String::new(),
                build: String::new(),
                xcode_build: String::new(),
            },
            operator_home: root.clone(),
            account_name: "fixture".into(),
            darwin_tmpdir: root,
            open_projects: vec![],
        };
        let mut ids = Vec::new();
        let request = contract::ReadArguments::parse(
            &json!({"filePath":"Sentinel.txt","offset":1,"limit":8}),
            "alias",
        )
        .unwrap();
        for connection in 0..2 {
            let mut peer =
                ProcessPeer::connect(&host, Instant::now() + Duration::from_secs(10)).unwrap();
            assert!(peer.open("/fixture/A.xcodeproj").await.is_err());
            peer.initialize().await.unwrap();
            if connection == 0 {
                for project in ["A", "B"] {
                    let path = format!("/fixture/{project}.xcodeproj");
                    let result = contract::decode_open(&peer.open(&path).await.unwrap()).unwrap();
                    assert_eq!(result.workspace_path, path);
                    ids.push(result.workspace_identifier);
                }
            }
            for (index, content) in [(0, "1\tA"), (1, "1\tB"), (0, "1\tA")] {
                let read = peer
                    .read(request.upstream_arguments(&ids[index]))
                    .await
                    .unwrap();
                assert_eq!(
                    contract::decode_read(&read, &request).unwrap()["content"],
                    content
                );
            }
            peer.stop().await;
            assert!(peer.child.is_none());
        }
        let environment = fs::read_to_string(bin.join("environment.txt")).unwrap();
        let variables: std::collections::BTreeMap<String, String> = environment
            .lines()
            .map(|line| {
                let (key, value) = line.split_once('=').unwrap();
                (key.to_owned(), value.to_owned())
            })
            .collect();
        for (key, value) in [
            ("HOME", host.operator_home.to_str().unwrap()),
            ("TMPDIR", host.darwin_tmpdir.to_str().unwrap()),
            (
                "DEVELOPER_DIR",
                host.generation.developer_dir.to_str().unwrap(),
            ),
            ("USER", "fixture"),
            ("LOGNAME", "fixture"),
            ("PATH", "/usr/bin:/bin:/usr/sbin:/sbin"),
            ("MCP_XCODE_PID", "17"),
        ] {
            assert_eq!(variables[key], value, "{key}");
        }
        assert_eq!(
            fs::read_to_string(bin.join("working-directory.txt"))
                .unwrap()
                .trim(),
            "/"
        );
        assert!(variables.keys().all(|key| matches!(
            key.as_str(),
            "HOME"
                | "TMPDIR"
                | "DEVELOPER_DIR"
                | "USER"
                | "LOGNAME"
                | "PATH"
                | "MCP_XCODE_PID"
                | "PWD"
                | "SHLVL"
                | "_"
        )));
        assert!(!variables.keys().any(|key| key.starts_with("CHAINWORKS_")));
        let calls = fs::read_to_string(bin.join("calls")).unwrap();
        assert_eq!(
            calls.lines().filter(|n| *n == "XcodeOpenWorkspace").count(),
            2
        );
        assert_eq!(calls.lines().filter(|n| *n == "XcodeRead").count(), 6);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn stop_and_drop_reap_bridge_and_its_live_descendant_process_group() {
        for use_drop in [false, true] {
            let temp = tempfile::tempdir().unwrap();
            let path = temp.path().join("descendant.pid");
            let mut command = Command::new("/bin/sh");
            command
                .args([
                    "-c",
                    "sleep 60 & echo $! > \"$1\"; wait",
                    "headless-descendant-test",
                ])
                .arg(&path);
            let mut peer =
                ProcessPeer::spawn(command, Instant::now() + Duration::from_secs(30)).unwrap();
            let bridge = peer.child.as_ref().unwrap().id().unwrap();
            let descendant = timeout(Duration::from_secs(5), async {
                loop {
                    if let Ok(text) = tokio::fs::read_to_string(&path).await {
                        if let Ok(pid) = text.trim().parse::<u32>() {
                            break pid;
                        }
                    }
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .unwrap();
            assert_eq!(unsafe { libc::kill(descendant as i32, 0) }, 0);
            if use_drop {
                drop(peer);
            } else {
                peer.stop().await;
                drop(peer);
            }
            assert_reaped(bridge).await;
            assert_reaped(descendant).await;
        }
    }

    #[cfg(unix)]
    async fn assert_reaped(pid: u32) {
        timeout(Duration::from_secs(5), async {
            loop {
                if unsafe { libc::kill(pid as i32, 0) } < 0
                    && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
                {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("bridge process was not reaped");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn invalidation_already_queued_prevents_open_or_rejects_final_read_result() {
        let changed = r#"{"jsonrpc":"2.0","method":"notifications/tools/list_changed"}"#;
        let success = r#"{"jsonrpc":"2.0","id":1,"result":{}}"#;
        for queued_before_open in [true, false] {
            let mut command = Command::new("/bin/sh");
            if queued_before_open {
                // Both the notification and EOF are waiting. Attempting to write
                // would give EPIPE before the invalidation could be reported.
                command.args(["-c", r#"printf '%s\n' "$1""#, "fixture", changed]);
            } else {
                // One atomic pipe write makes result and invalidation visible together.
                command.args([
                    "-c",
                    r#"IFS= read -r line; printf '%s\n%s\n' "$1" "$2""#,
                    "fixture",
                    success,
                    changed,
                ]);
            }
            let mut peer =
                ProcessPeer::spawn(command, Instant::now() + Duration::from_secs(10)).unwrap();
            let pid = peer.child.as_ref().unwrap().id().unwrap();
            peer.initialized = true;
            let result = if queued_before_open {
                peer.child.as_mut().unwrap().wait().await.unwrap();
                peer.open("/fixture/A.xcodeproj").await
            } else {
                peer.read(json!({"workspaceIdentifier":"A","filePath":"Sentinel.txt"}))
                    .await
            };
            assert_eq!(result.unwrap_err().to_string(), "headless_rpc_notification");
            assert!(peer.stopped && peer.child.is_none());
            assert_reaped(pid).await;
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn exhausted_queued_notification_budget_sends_zero_request_bytes() {
        let temp = tempfile::tempdir().unwrap();
        let log = temp.path().join("wire");
        // Preserve the request bytes independently of the peer being killed on
        // failure. Its stdout still supplies a real pipe of queued notifications.
        let mut observer = Command::new("/bin/cat")
            .stdin(Stdio::piped())
            .stdout(std::fs::File::create(&log).unwrap())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let mut command = Command::new("/bin/sh");
        command.args(["-c", r#"i=0; while [ "$i" -lt 65 ]; do printf '%s\n' '{"jsonrpc":"2.0","method":"notifications/progress"}'; i=$((i+1)); done"#]);
        let mut peer =
            ProcessPeer::spawn(command, Instant::now() + Duration::from_secs(10)).unwrap();
        peer.child.as_mut().unwrap().wait().await.unwrap();
        peer.stdin = observer.stdin.take().unwrap();
        peer.initialized = true;
        let failure = peer.open("/fixture/A.xcodeproj").await.unwrap_err();
        drop(peer);
        assert!(observer.wait().await.unwrap().success());
        assert_eq!(std::fs::metadata(log).unwrap().len(), 0);
        assert_eq!(failure.to_string(), "headless_notification_limit");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn incomplete_notification_after_result_uses_original_deadline() {
        let mut command = Command::new("/bin/sh");
        command.args(["-c", r#"IFS= read -r line; printf '%s\n{' '{"jsonrpc":"2.0","id":1,"result":{}}'; exec sleep 30"#]);
        let mut peer =
            ProcessPeer::spawn(command, Instant::now() + Duration::from_secs(2)).unwrap();
        let pid = peer.child.as_ref().unwrap().id().unwrap();
        // The extra outer bound also catches a drain that ignores the RPC deadline.
        let response = timeout(
            Duration::from_secs(5),
            peer.exchange("tools/list", json!({})),
        )
        .await
        .unwrap();
        assert_eq!(response.unwrap_err().to_string(), "headless_bridge_timeout");
        assert!(peer.stopped && peer.child.is_none());
        assert_reaped(pid).await;
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn broken_pipe_after_request_prefix_is_never_retried_and_child_is_reaped() {
        let temp = tempfile::tempdir().unwrap();
        let prefix = temp.path().join("prefix");
        let mut command = Command::new("/bin/sh");
        command
            .args([
                "-c",
                r#"dd bs=13 count=1 of="$1" 2>/dev/null; exec 0<&-; exec sleep 30"#,
                "fixture",
            ])
            .arg(&prefix);
        let mut peer =
            ProcessPeer::spawn(command, Instant::now() + Duration::from_secs(10)).unwrap();
        let pid = peer.child.as_ref().unwrap().id().unwrap();
        // Exercise write_all with a valid transport frame larger than a pipe.
        let params = json!({"name":"XcodeOpenWorkspace","arguments":{"path":"x".repeat(900_000)}});
        let expected = serde_json::to_vec(
            &json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":params}),
        )
        .unwrap();
        assert_eq!(
            peer.exchange("tools/call", params)
                .await
                .unwrap_err()
                .to_string(),
            "headless_bridge_write_failed"
        );
        assert_eq!(std::fs::read(prefix).unwrap(), &expected[..13]);
        assert_eq!(
            peer.exchange("tools/call", json!({}))
                .await
                .unwrap_err()
                .to_string(),
            "headless_transport_stopped"
        );
        assert_reaped(pid).await;
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn owned_pipe_rejects_flood_oversize_malformed_or_eof_and_reaps() {
        for (script, error) in [
            (
                r#"import json; print((json.dumps({"jsonrpc":"2.0","method":"notifications/progress"})+"\n")*65, end="")"#,
                "headless_notification_limit",
            ),
            (
                r#"import json; print((json.dumps({"jsonrpc":"2.0","method":"notifications/progress"})+"\n")*64 + '{"jsonrpc":"2.0","id":1,"result":true}')"#,
                "",
            ),
            (r#"print(" " * 1048577)"#, "headless_line_size"),
            (r#"print("{broken")"#, "JSON input is invalid."),
            ("pass", "headless_bridge_eof"),
            ("import time; time.sleep(20)", "headless_bridge_timeout"),
            (
                r#"import sys; print('{"jsonrpc":"2.0","id":1,"result":true}'); sys.exit(1)"#,
                "",
            ),
        ] {
            let mut command = Command::new("/usr/bin/python3");
            command.args(["-c", &format!("input()\n{script}")]);
            let deadline = if error == "headless_bridge_timeout" {
                2
            } else {
                10
            };
            let mut peer =
                ProcessPeer::spawn(command, Instant::now() + Duration::from_secs(deadline))
                    .unwrap();
            let pid = peer.child.as_ref().unwrap().id().unwrap();
            let response = peer.exchange("initialize", json!({})).await;
            if error.is_empty() {
                assert_eq!(response.unwrap(), json!(true));
            } else {
                assert_eq!(response.unwrap_err().to_string(), error);
            }
            peer.stop().await;
            peer.stop().await;
            assert!(peer.stopped && peer.child.is_none());
            assert_reaped(pid).await;
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn cancellation_mid_response_poisoned_stream_never_sends_another_call() {
        let mut command = Command::new("/bin/sh");
        command.arg("-c").arg("IFS= read -r line; sleep 20");
        let mut peer =
            ProcessPeer::spawn(command, Instant::now() + Duration::from_secs(120)).unwrap();
        let pid = peer.child.as_ref().unwrap().id().unwrap();
        let result = timeout(
            Duration::from_millis(25),
            peer.exchange("initialize", json!({})),
        )
        .await;
        assert!(result.is_err());
        assert!(peer.stopped);
        assert!(peer.exchange("initialize", json!({})).await.is_err());
        drop(peer);
        assert_reaped(pid).await;
    }

    #[cfg(unix)]
    #[tokio::test(start_paused = true)]
    async fn open_can_wait_beyond_sixty_seconds_within_its_inherited_deadline() {
        let gate = tempfile::tempdir().unwrap();
        let release = gate.path().join("release");
        let mut command = Command::new("/bin/sh");
        command
            .arg("-c")
            .arg(
                r#"
IFS= read -r line
while [ ! -f "$1" ]; do sleep 0.01; done
printf '%s\n' '{"jsonrpc":"2.0","id":1,"result":{"ok":true}}'
"#,
            )
            .arg("fixture")
            .arg(&release);
        let mut peer =
            ProcessPeer::spawn(command, Instant::now() + Duration::from_secs(120)).unwrap();
        peer.initialized = true;
        let open = peer.open("/fixture/A.xcodeproj");
        tokio::pin!(open);
        tokio::select! {
            biased;
            result = &mut open => panic!("response before fixture release: {result:?}"),
            _ = tokio::task::yield_now() => {}
        }
        tokio::time::advance(Duration::from_secs(61)).await;
        tokio::select! {
            biased;
            result = &mut open => panic!("premature timeout: {result:?}"),
            _ = tokio::task::yield_now() => {}
        }
        tokio::time::resume();
        std::fs::write(release, b"ready").unwrap();
        let result = timeout(Duration::from_secs(5), &mut open).await.unwrap();
        assert_eq!(result.unwrap(), json!({"ok":true}));
    }

    #[cfg(unix)]
    #[tokio::test(start_paused = true)]
    async fn expired_deadline_rejects_spawn_and_sends_no_request() {
        let expired = Instant::now();
        assert!(ProcessPeer::spawn(Command::new("/bin/sh"), expired).is_err());
        let mut command = Command::new("/bin/sh");
        command.arg("-c").arg("IFS= read -r line; sleep 20");
        let mut peer = ProcessPeer::spawn(command, expired + Duration::from_secs(5)).unwrap();
        tokio::time::advance(Duration::from_secs(6)).await;
        assert_eq!(
            peer.exchange("initialize", json!({}))
                .await
                .unwrap_err()
                .to_string(),
            "headless_bridge_timeout"
        );
        assert_eq!(peer.next_id, 1);
        tokio::time::resume();
        peer.stop().await;
    }
}
