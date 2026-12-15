use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock, RwLockReadGuard, RwLockWriteGuard};

use acp::xcode_shim::XcodeShimDispatchAuthority;
use acp::{
    handle_xcode_shim_unix_stream_with_grant_resolver, XcodeHostExecutorProcessConfig,
    XcodeRuntimeObservationSink, XcodeShimCommandPolicy, XcodeShimDispatchAuthorization,
    XcodeShimDispatchOutcome, XcodeShimDispatchRequest, XcodeShimGrantRecord,
    XcodeShimGrantResolver, XcodeShimGrantStore, XcodeShimProcessInspector,
    XcodeShimResolvedDispatch, XcodeShimRouteDecision,
};
use anyhow::Context;
use domain::ids::AgentExecutionId;
use uuid::Uuid;

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
#[cfg(unix)]
use tokio::net::{UnixListener, UnixStream};
#[cfg(unix)]
use tracing::warn;

#[derive(Default)]
pub struct XcodeShimGrantRegistry {
    state: RwLock<XcodeShimGrantState>,
    authority: Option<Arc<dyn XcodeShimDispatchAuthority>>,
}

#[derive(Default)]
struct XcodeShimGrantState {
    grants: HashMap<String, XcodeShimGrantRecord>,
    invocations: HashMap<String, AgentExecutionId>,
}

impl XcodeShimGrantRegistry {
    pub fn with_headless_authority(authority: Arc<dyn XcodeShimDispatchAuthority>) -> Self {
        Self {
            state: RwLock::default(),
            authority: Some(authority),
        }
    }

    fn read_state(&self) -> RwLockReadGuard<'_, XcodeShimGrantState> {
        self.state
            .read()
            .expect("xcode shim grant registry lock poisoned")
    }

    fn write_state(&self) -> RwLockWriteGuard<'_, XcodeShimGrantState> {
        self.state
            .write()
            .expect("xcode shim grant registry lock poisoned")
    }

    pub fn insert(&self, record: XcodeShimGrantRecord) {
        self.write_state()
            .grants
            .insert(record.grant.token_id.clone(), record);
    }

    pub fn remove(&self, token_id: &str) -> Option<XcodeShimGrantRecord> {
        let mut state = self.write_state();
        state.invocations.remove(token_id);
        state.grants.remove(token_id)
    }

    pub fn set_active_prompt(&self, token_id: &str, active_prompt: bool) -> bool {
        let mut state = self.write_state();
        let Some(record) = state.grants.get_mut(token_id) else {
            return false;
        };
        record.active_prompt = active_prompt;
        true
    }

    pub fn socket_path(app_support_dir: &Path) -> PathBuf {
        app_support_dir.join("xcode-shim.sock")
    }

    pub fn shim_dir(app_support_dir: &Path) -> PathBuf {
        app_support_dir.join("xcode-shims")
    }
}

impl XcodeShimGrantStore for XcodeShimGrantRegistry {
    fn bind_xcode_shim_invocation(&self, token_id: &str, invocation_id: AgentExecutionId) {
        self.write_state()
            .invocations
            .insert(token_id.to_owned(), invocation_id);
    }

    fn insert_xcode_shim_grant(&self, record: XcodeShimGrantRecord) {
        self.insert(record);
    }

    fn set_xcode_shim_grant_active_prompt(&self, token_id: &str, active_prompt: bool) -> bool {
        self.set_active_prompt(token_id, active_prompt)
    }

    fn remove_xcode_shim_grant(&self, token_id: &str) -> Option<XcodeShimGrantRecord> {
        self.remove(token_id)
    }
}

#[cfg(unix)]
pub fn ensure_xcode_shim_dir(app_support_dir: &Path) -> anyhow::Result<PathBuf> {
    let shim_dir = XcodeShimGrantRegistry::shim_dir(app_support_dir);
    std::fs::create_dir_all(&shim_dir)
        .with_context(|| format!("create xcode shim dir {}", shim_dir.display()))?;
    for tool in [
        "xcodebuild",
        "simctl",
        "mcpbridge",
        "xcrun",
        "chainworks-test-gate",
    ] {
        let path = shim_dir.join(tool);
        std::fs::write(&path, shim_script(tool))
            .with_context(|| format!("write xcode shim executable {}", path.display()))?;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700))
            .with_context(|| format!("chmod xcode shim executable {}", path.display()))?;
    }
    Ok(shim_dir)
}

#[cfg(unix)]
fn shim_script(tool: &str) -> String {
    format!(
        r#"#!/usr/bin/env python3
import json, os, socket, sys, time, uuid
env = os.environ
sock, tid, sec = (env.get("CHAINWORKS_XCODE_SHIM_SOCKET"), env.get("CHAINWORKS_XCODE_SHIM_TOKEN_ID"), env.get("CHAINWORKS_XCODE_SHIM_TOKEN"))
if not (sock and tid and sec):
    sys.stderr.write("p051_xcode_shim_credentials_missing\n"); sys.exit(126)
req = {{
    "operation_key": str(uuid.uuid4()), "agent_execution_id": env.get("CHAINWORKS_XCODE_SHIM_AGENT_EXECUTION_ID"),
    "token_id": tid, "token_secret": sec, "now_epoch_ms": int(time.time() * 1000),
    "plan_input": {{"invoked_tool": {tool:?}, "args": sys.argv[1:], "cwd": os.getcwd(), "workspace_root": env.get("CHAINWORKS_XCODE_SHIM_WORKSPACE_ROOT") or os.getcwd(), "provider_env": dict(env), "simulator_candidates": []}},
}}
try:
    payload = (json.dumps(req, separators=(",", ":")) + "\n").encode("utf-8")
    if len(payload) > 1048576: raise ValueError("xcode_shim_socket_request_too_large")
    c = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM); c.settimeout(86410); c.connect(sock); c.sendall(payload)
    chunks, size = [], 0
    while True:
        chunk = c.recv(65536)
        if not chunk: break
        chunks.append(chunk); size += len(chunk)
        if size > 1048576: raise ValueError("xcode_shim_socket_response_too_large")
        if b"\n" in chunk: break
    def unique_object(pairs):
        r = {{}}
        for k, v in pairs:
            if k in r: raise ValueError("xcode_shim_duplicate_response_key")
            r[k] = v
        return r
    resp = json.loads(b"".join(chunks).decode("utf-8").splitlines()[0], object_pairs_hook=unique_object); c.close()
except Exception:
    sys.stderr.write("p051_xcode_shim_dispatch_failed\n"); sys.exit(126)
out = resp.get("process_output") or {{}}
if out.get("stdout"): sys.stdout.write(out["stdout"])
if out.get("stderr"): sys.stderr.write(out["stderr"])
if resp.get("reason_code"): sys.stderr.write(resp["reason_code"] + "\n")
sys.exit(int(resp.get("exit_status", 126)))
"#
    )
}

#[async_trait::async_trait]
impl XcodeShimGrantResolver for XcodeShimGrantRegistry {
    async fn resolve_grant(&self, token_id: &str) -> anyhow::Result<XcodeShimResolvedDispatch> {
        let record = self
            .read_state()
            .grants
            .get(token_id)
            .cloned()
            .with_context(|| format!("xcode_shim_unknown_token_id: {token_id}"))?;
        Ok(XcodeShimResolvedDispatch {
            grant: record.grant,
            active_prompt: record.active_prompt,
        })
    }

    fn requires_headless_authority(&self) -> bool {
        true
    }

    async fn dispatch_authorized(
        &self,
        operation_key: Option<Uuid>,
        mut request: XcodeShimDispatchRequest,
        config: &XcodeHostExecutorProcessConfig,
        observation_sink: &dyn XcodeRuntimeObservationSink,
    ) -> anyhow::Result<XcodeShimDispatchOutcome> {
        let deny = |req: &XcodeShimDispatchRequest, reason: &str| {
            let reason = Some(reason.to_owned());
            Ok(XcodeShimDispatchOutcome {
                authorization: XcodeShimDispatchAuthorization {
                    allowed: false,
                    reason_code: reason.clone(),
                },
                policy: XcodeShimCommandPolicy {
                    invoked_tool: req.plan_input.invoked_tool.clone(),
                    args: req.plan_input.args.clone(),
                    decision: XcodeShimRouteDecision::Reject,
                    reason_code: reason.clone(),
                },
                plan: None,
                process_output: None,
                exit_status: 126,
                reason_code: reason,
            })
        };
        let Some(authority) = &self.authority else {
            return deny(&request, "xcode_shim_headless_authority_unavailable");
        };
        let Some(operation_key) = operation_key.filter(|k| !k.is_nil()) else {
            return deny(&request, "xcode_shim_operation_key_required");
        };
        let (record, invocation) = {
            let state = self.read_state();
            (
                state.grants.get(&request.attempt.token_id).cloned(),
                state.invocations.get(&request.attempt.token_id).copied(),
            )
        };
        let Some(invocation) = invocation else {
            return deny(&request, "xcode_shim_invocation_binding_required");
        };
        let Some(record) = record else {
            return deny(&request, "xcode_shim_grant_revoked");
        };
        request.grant = record.grant;
        request.attempt.active_prompt = record.active_prompt;
        request.attempt.now_epoch_ms = chrono::Utc::now().timestamp_millis();
        let auth = request.grant.authorize(&request.attempt);
        if !auth.allowed || !record.active_prompt {
            let reason = auth
                .reason_code
                .as_deref()
                .unwrap_or("p051_shim_no_active_prompt");
            return deny(&request, reason);
        }
        if request.plan_input.invoked_tool != "chainworks-test-gate" {
            return deny(&request, "xcode_shim_use_canonical_gate");
        }
        request.agent_execution_id = Some(invocation);
        authority
            .dispatch(invocation, operation_key, request, config, observation_sink)
            .await
    }
}

#[cfg(unix)]
fn remove_socket_file(socket_path: &Path, label: &str) -> anyhow::Result<()> {
    match std::fs::remove_file(socket_path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error).with_context(|| format!("{label} {}", socket_path.display())),
    }
}

#[cfg(unix)]
pub fn bind_xcode_shim_listener(socket_path: &Path) -> anyhow::Result<UnixListener> {
    if let Some(parent) = socket_path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("create xcode shim socket parent {}", parent.display()))?;
    }
    remove_socket_file(socket_path, "remove stale xcode shim socket")?;
    let listener = UnixListener::bind(socket_path)
        .with_context(|| format!("bind xcode shim socket {}", socket_path.display()))?;
    std::fs::set_permissions(socket_path, std::fs::Permissions::from_mode(0o600))
        .with_context(|| format!("chmod xcode shim socket {}", socket_path.display()))?;
    Ok(listener)
}

#[cfg(unix)]
pub fn cleanup_xcode_shim_socket(socket_path: &Path) -> anyhow::Result<()> {
    remove_socket_file(socket_path, "remove xcode shim socket")
}

#[cfg(unix)]
pub async fn handle_xcode_shim_connection(
    stream: UnixStream,
    grant_resolver: &dyn XcodeShimGrantResolver,
    process_config: &XcodeHostExecutorProcessConfig,
    observation_sink: &dyn XcodeRuntimeObservationSink,
    process_inspector: &dyn XcodeShimProcessInspector,
) -> anyhow::Result<XcodeShimDispatchOutcome> {
    handle_xcode_shim_unix_stream_with_grant_resolver(
        stream,
        process_config,
        observation_sink,
        process_inspector,
        grant_resolver,
    )
    .await
}

#[cfg(unix)]
pub fn spawn_xcode_shim_socket_service(
    listener: UnixListener,
    grant_resolver: Arc<dyn XcodeShimGrantResolver>,
    process_config: Arc<XcodeHostExecutorProcessConfig>,
    observation_sink: Arc<dyn XcodeRuntimeObservationSink>,
    process_inspector: Arc<dyn XcodeShimProcessInspector>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            let (stream, _) = match listener.accept().await {
                Ok(parts) => parts,
                Err(error) => {
                    warn!(error = %error, "xcode shim socket accept failed");
                    continue;
                }
            };
            let (grant_resolver, process_config, observation_sink, process_inspector) = (
                grant_resolver.clone(),
                process_config.clone(),
                observation_sink.clone(),
                process_inspector.clone(),
            );
            tokio::spawn(async move {
                if let Err(error) = handle_xcode_shim_connection(
                    stream,
                    &*grant_resolver,
                    &process_config,
                    &*observation_sink,
                    &*process_inspector,
                )
                .await
                {
                    warn!(error = %error, "xcode shim socket request failed");
                }
            });
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    use acp::{
        current_process_uid, xcode_shim_peer_credentials, DefaultXcodeShimProcessInspector,
        XcodeShimDispatchGrant, XcodeShimPeerCredentials, XcodeShimProcessBinding,
        XcodeShimSocketDispatchRequest,
    };
    use async_trait::async_trait;
    use domain::ids::AgentExecutionId;
    use domain::xcode_runtime::XcodeRuntimeObservationUpdate;
    use std::collections::BTreeMap;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;
    use tokio::io::AsyncWriteExt;

    #[derive(Default)]
    struct CapturingObservationSink {
        updates: Mutex<Vec<XcodeRuntimeObservationUpdate>>,
    }

    #[async_trait]
    impl XcodeRuntimeObservationSink for CapturingObservationSink {
        async fn append_xcode_runtime_observation(
            &self,
            _agent_execution_id: AgentExecutionId,
            update: XcodeRuntimeObservationUpdate,
        ) -> anyhow::Result<()> {
            self.updates.lock().expect("updates poisoned").push(update);
            Ok(())
        }
    }

    struct StaticPeerInspector {
        expected_credentials: XcodeShimPeerCredentials,
        peer_process: XcodeShimProcessBinding,
    }

    impl XcodeShimProcessInspector for StaticPeerInspector {
        fn inspect_peer(
            &self,
            credentials: XcodeShimPeerCredentials,
        ) -> anyhow::Result<XcodeShimProcessBinding> {
            assert_eq!(credentials, self.expected_credentials);
            Ok(self.peer_process.clone())
        }
    }

    #[derive(Default)]
    struct RecordingAuthority {
        calls: Mutex<Vec<(AgentExecutionId, Uuid)>>,
    }

    #[async_trait]
    impl XcodeShimDispatchAuthority for RecordingAuthority {
        async fn dispatch(
            &self,
            invocation_id: AgentExecutionId,
            operation_key: Uuid,
            request: XcodeShimDispatchRequest,
            _config: &XcodeHostExecutorProcessConfig,
            _sink: &dyn XcodeRuntimeObservationSink,
        ) -> anyhow::Result<XcodeShimDispatchOutcome> {
            assert_eq!(request.agent_execution_id, Some(invocation_id));
            self.calls
                .lock()
                .unwrap()
                .push((invocation_id, operation_key));
            Ok(XcodeShimDispatchOutcome {
                authorization: XcodeShimDispatchAuthorization {
                    allowed: true,
                    reason_code: None,
                },
                policy: XcodeShimCommandPolicy {
                    invoked_tool: request.plan_input.invoked_tool,
                    args: request.plan_input.args,
                    decision: XcodeShimRouteDecision::HostExecutor,
                    reason_code: None,
                },
                plan: None,
                process_output: None,
                exit_status: 0,
                reason_code: None,
            })
        }
    }

    fn proc_binding(
        pid: u32,
        uid: u32,
        parent_pid: Option<u32>,
        start: Option<&str>,
        exe: Option<&str>,
    ) -> XcodeShimProcessBinding {
        XcodeShimProcessBinding {
            pid,
            uid,
            parent_pid,
            ancestor_pids: Vec::new(),
            start_time_fingerprint: start.map(str::to_owned),
            executable_fingerprint: exe.map(str::to_owned),
        }
    }

    fn provider_process(pid: u32, uid: u32) -> XcodeShimProcessBinding {
        proc_binding(
            pid,
            uid,
            Some(7),
            Some("started-at-123"),
            Some("provider-sha256"),
        )
    }

    fn self_process() -> XcodeShimProcessBinding {
        proc_binding(std::process::id(), current_process_uid(), None, None, None)
    }

    fn insert_grant(
        registry: &XcodeShimGrantRegistry,
        token_id: &str,
        secret: &str,
        lease: &str,
        process: XcodeShimProcessBinding,
        active_prompt: bool,
    ) {
        let now = chrono::Utc::now().timestamp_millis();
        registry.insert(XcodeShimGrantRecord {
            grant: XcodeShimDispatchGrant::new(
                token_id,
                secret,
                lease,
                process,
                now - 1_000,
                now + 60_000,
            ),
            active_prompt,
        });
    }

    fn host_input() -> acp::XcodeHostExecutorPlanInput {
        acp::XcodeHostExecutorPlanInput {
            invoked_tool: "xcodebuild".to_string(),
            args: vec!["-scheme".to_string(), "Chainworks Forge".to_string()],
            cwd: ".".to_string(),
            workspace_root: "/tmp".to_string(),
            provider_env: BTreeMap::new(),
            simulator_candidates: Vec::new(),
            toolchain_mapping_root: None,
        }
    }

    fn process_config(tool_path: &str) -> XcodeHostExecutorProcessConfig {
        XcodeHostExecutorProcessConfig {
            tool_paths: BTreeMap::from([("xcodebuild".to_string(), tool_path.to_string())]),
            timeout: Duration::from_secs(5),
        }
    }

    fn short_tempdir() -> tempfile::TempDir {
        tempfile::Builder::new()
            .prefix("cw-xc-")
            .tempdir_in("/tmp")
            .expect("short tempdir")
    }

    fn wire_request() -> serde_json::Value {
        serde_json::json!({
            "operation_key": Uuid::new_v4(), "agent_execution_id": AgentExecutionId::new(),
            "token_id":"token", "token_secret":"secret", "now_epoch_ms":0, "active_prompt":true,
            "plan_input": {"invoked_tool":"chainworks-test-gate", "args":["build"],
                "cwd":"/untrusted", "workspace_root":"/untrusted", "provider_env":{}}
        })
    }

    async fn exchange_unix_socket(
        registry: &XcodeShimGrantRegistry,
        config: &XcodeHostExecutorProcessConfig,
        payload: Vec<u8>,
        active_prompt: bool,
        token: &str,
        secret: &str,
        lease: &str,
    ) -> anyhow::Result<XcodeShimDispatchOutcome> {
        let (mut client, server) = UnixStream::pair()?;
        let credentials = xcode_shim_peer_credentials(&server)?;
        let process = provider_process(credentials.pid, credentials.uid);
        insert_grant(
            registry,
            token,
            secret,
            lease,
            process.clone(),
            active_prompt,
        );
        let inspector = StaticPeerInspector {
            expected_credentials: credentials,
            peer_process: process,
        };
        let exchange = async {
            let _ = client.write_all(&payload).await;
            let _ = client.write_all(b"\n").await;
            let _ = client.shutdown().await;
            let mut response = Vec::new();
            let _ = tokio::io::AsyncReadExt::read_to_end(&mut client, &mut response).await;
            response
        };
        let sink = CapturingObservationSink::default();
        let (response, result) = tokio::join!(
            exchange,
            handle_xcode_shim_connection(server, registry, config, &sink, &inspector)
        );
        if let Ok(outcome) = &result {
            assert_eq!(
                *outcome,
                serde_json::from_slice::<XcodeShimDispatchOutcome>(&response)?
            );
        }
        result
    }

    async fn socket_fixture(
        registry: &XcodeShimGrantRegistry,
        payload: Vec<u8>,
        active_prompt: bool,
    ) -> anyhow::Result<XcodeShimDispatchOutcome> {
        exchange_unix_socket(
            registry,
            &process_config("/bin/false"),
            payload,
            active_prompt,
            "token",
            "secret",
            "lease",
        )
        .await
    }

    async fn socket_ok(
        registry: &XcodeShimGrantRegistry,
        payload: Vec<u8>,
        active_prompt: bool,
    ) -> XcodeShimDispatchOutcome {
        socket_fixture(registry, payload, active_prompt)
            .await
            .unwrap()
    }

    fn spawn_shim_service(
        dir: &Path,
        authority: Arc<dyn XcodeShimDispatchAuthority>,
        token_id: &str,
        token_secret: &str,
        lease: &str,
        invocation: AgentExecutionId,
        config: XcodeHostExecutorProcessConfig,
    ) -> (PathBuf, PathBuf, tokio::task::JoinHandle<()>) {
        let shim_dir = ensure_xcode_shim_dir(dir).expect("shim dir");
        let socket_path = XcodeShimGrantRegistry::socket_path(dir);
        let listener = bind_xcode_shim_listener(&socket_path).expect("bind listener");
        let registry = Arc::new(XcodeShimGrantRegistry::with_headless_authority(authority));
        registry.bind_xcode_shim_invocation(token_id, invocation);
        insert_grant(
            &registry,
            token_id,
            token_secret,
            lease,
            self_process(),
            true,
        );
        let service = spawn_xcode_shim_socket_service(
            listener,
            registry,
            Arc::new(config),
            Arc::new(CapturingObservationSink::default()),
            Arc::new(DefaultXcodeShimProcessInspector),
        );
        (shim_dir, socket_path, service)
    }

    #[tokio::test]
    async fn daemon_handler_uses_registry_active_prompt_truth() {
        let registry = XcodeShimGrantRegistry::default();
        let request = XcodeShimSocketDispatchRequest {
            operation_key: None,
            agent_execution_id: Some(AgentExecutionId::new()),
            token_id: "token-live".to_string(),
            token_secret: "secret-live".to_string(),
            now_epoch_ms: 1_500,
            active_prompt: true,
            plan_input: host_input(),
        };
        let response = exchange_unix_socket(
            &registry,
            &process_config("/bin/sh"),
            serde_json::to_vec(&request).expect("payload"),
            false,
            "token-live",
            "secret-live",
            "lease-live",
        )
        .await
        .expect("handler result");

        assert!(!response.authorization.allowed);
        assert_eq!(
            response.authorization.reason_code.as_deref(),
            Some("p051_shim_no_active_prompt")
        );
        assert_eq!(
            registry.remove("token-live").unwrap().grant.token_id,
            "token-live"
        );
    }

    #[tokio::test]
    async fn bind_listener_replaces_stale_socket_path() {
        let tempdir = short_tempdir();
        let socket_path = XcodeShimGrantRegistry::socket_path(tempdir.path());
        std::fs::write(&socket_path, "stale").expect("write stale placeholder");
        let listener = bind_xcode_shim_listener(&socket_path).expect("bind listener");
        assert!(socket_path.exists());
        drop(listener);
    }

    #[tokio::test]
    async fn cleanup_removes_socket_path() {
        let tempdir = short_tempdir();
        let socket_path = XcodeShimGrantRegistry::socket_path(tempdir.path());
        let listener = bind_xcode_shim_listener(&socket_path).expect("bind listener");
        assert!(socket_path.exists());
        drop(listener);
        cleanup_xcode_shim_socket(&socket_path).expect("cleanup socket");
        assert!(!socket_path.exists());
    }

    fn shim_env<'a>(
        cmd: &'a mut tokio::process::Command,
        socket_path: &Path,
        token_id: &str,
        token: &str,
        workspace: impl AsRef<std::ffi::OsStr>,
    ) -> &'a mut tokio::process::Command {
        cmd.env("CHAINWORKS_XCODE_SHIM_SOCKET", socket_path)
            .env("CHAINWORKS_XCODE_SHIM_TOKEN_ID", token_id)
            .env("CHAINWORKS_XCODE_SHIM_TOKEN", token)
            .env("CHAINWORKS_XCODE_SHIM_WORKSPACE_ROOT", workspace)
    }

    #[tokio::test]
    async fn generated_shim_dispatches_through_socket_with_descendant_grant() {
        let tempdir = short_tempdir();
        let authority = Arc::new(RecordingAuthority::default());
        let cfg = XcodeHostExecutorProcessConfig {
            tool_paths: BTreeMap::new(),
            timeout: Duration::from_secs(5),
        };
        let (shim_dir, socket_path, service) = spawn_shim_service(
            tempdir.path(),
            authority.clone(),
            "token-script",
            "secret-script",
            "lease-script",
            AgentExecutionId::new(),
            cfg,
        );
        let mut cmd = tokio::process::Command::new(shim_dir.join("mcpbridge"));
        cmd.current_dir(tempdir.path());
        let output = shim_env(
            &mut cmd,
            &socket_path,
            "token-script",
            "secret-script",
            tempdir.path(),
        )
        .output()
        .await
        .expect("run generated shim");
        service.abort();

        assert_eq!(output.status.code(), Some(126));
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains("xcode_shim_use_canonical_gate"));
        assert!(
            !stderr.contains("p051_shim_peer_pid_mismatch")
                && !stderr.contains("p051_shim_no_active_prompt")
        );
        assert!(authority.calls.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn headless_socket_requires_server_mapping_key_active_prompt_and_authentication() {
        let authority = Arc::new(RecordingAuthority::default());
        let registry = XcodeShimGrantRegistry::with_headless_authority(authority.clone());
        let invocation = AgentExecutionId::new();
        registry.bind_xcode_shim_invocation("token", invocation);
        let request = wire_request();
        let key = Uuid::parse_str(request["operation_key"].as_str().unwrap()).unwrap();
        let req_bytes = serde_json::to_vec(&request).unwrap();

        assert_eq!(
            socket_ok(&registry, req_bytes.clone(), true)
                .await
                .exit_status,
            0
        );
        assert_eq!(*authority.calls.lock().unwrap(), vec![(invocation, key)]);
        authority.calls.lock().unwrap().clear();

        for (field, value, active) in [
            ("operation_key", serde_json::Value::Null, true),
            ("token_secret", serde_json::json!("wrong"), true),
            ("active_prompt", serde_json::json!(true), false),
        ] {
            let mut invalid = request.clone();
            invalid[field] = value;
            let bytes = serde_json::to_vec(&invalid).unwrap();
            assert_eq!(socket_ok(&registry, bytes, active).await.exit_status, 126);
        }
        registry.remove("token");
        let missing_inv = socket_ok(&registry, req_bytes.clone(), true).await;
        assert_eq!(
            missing_inv.reason_code.as_deref(),
            Some("xcode_shim_invocation_binding_required")
        );
        assert!(authority.calls.lock().unwrap().is_empty());
        let missing_auth = XcodeShimGrantRegistry::default();
        missing_auth.bind_xcode_shim_invocation("token", invocation);
        let res = socket_ok(&missing_auth, req_bytes, true).await;
        assert_eq!(
            res.reason_code.as_deref(),
            Some("xcode_shim_headless_authority_unavailable")
        );
    }

    #[tokio::test]
    async fn headless_socket_rejects_duplicate_keys_and_oversize_before_hook() {
        let authority = Arc::new(RecordingAuthority::default());
        let registry = XcodeShimGrantRegistry::with_headless_authority(authority.clone());
        registry.bind_xcode_shim_invocation("token", AgentExecutionId::new());
        let dup = serde_json::to_string(&wire_request()).unwrap().replacen(
            "\"token_id\":",
            "\"token_id\":\"duplicate\",\"token_id\":",
            1,
        );
        assert!(socket_fixture(&registry, dup.into_bytes(), true)
            .await
            .is_err());
        assert!(socket_fixture(&registry, vec![b'x'; 1024 * 1024 + 1], true)
            .await
            .is_err());
        assert!(authority.calls.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn canonical_script_and_installed_shim_execute_only_the_authority_pinned_root() {
        struct FixtureGateAuthority {
            root: PathBuf,
            invocation: AgentExecutionId,
            calls: Mutex<Vec<Uuid>>,
        }
        #[async_trait]
        impl XcodeShimDispatchAuthority for FixtureGateAuthority {
            async fn dispatch(
                &self,
                invocation: AgentExecutionId,
                operation: Uuid,
                mut req: XcodeShimDispatchRequest,
                config: &XcodeHostExecutorProcessConfig,
                sink: &dyn XcodeRuntimeObservationSink,
            ) -> anyhow::Result<XcodeShimDispatchOutcome> {
                assert_eq!(invocation, self.invocation);
                assert_eq!(req.plan_input.workspace_root, "/untrusted-client-root");
                req.plan_input.workspace_root = self.root.to_string_lossy().into_owned();
                req.plan_input.cwd = req.plan_input.workspace_root.clone();
                req.plan_input.provider_env =
                    BTreeMap::from([("PATH".into(), "/usr/bin:/bin".into())]);
                let id =
                    acp::xcode_shim::pin_headless_canonical_gate(&self.root, &req.plan_input.args)?;
                self.calls.lock().unwrap().push(operation);
                let out = acp::xcode_shim::dispatch_headless_canonical_gate(req, &id, config, sink)
                    .await?;
                assert!(out.process_output.as_ref().unwrap().process_group_settled);
                Ok(out)
            }
        }
        let tempdir = short_tempdir();
        let root = tempdir.path().join("approved");
        std::fs::create_dir_all(root.join("scripts")).unwrap();
        std::fs::write(
            root.join("scripts/test-gate.sh"),
            "#!/bin/bash\nset -e\ntest -z \"${CHAINWORKS_XCODE_SHIM_TOKEN:-}\"\nprintf 'gate-fixture %s\\n' \"$1\"\ntouch ran\nexit 4\n",
        )
        .unwrap();
        let invocation = AgentExecutionId::new();
        let authority = Arc::new(FixtureGateAuthority {
            root: root.clone(),
            invocation,
            calls: Mutex::new(vec![]),
        });
        let (shim_dir, socket_path, service) = spawn_shim_service(
            tempdir.path(),
            authority.clone(),
            "fixture-token",
            "fixture-secret",
            "lease",
            invocation,
            process_config("/bin/false"),
        );
        let canonical = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../scripts/test-gate.sh");
        let mut cmd = tokio::process::Command::new("/bin/bash");
        cmd.arg(canonical)
            .arg("build")
            .current_dir(tempdir.path())
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("CHAINWORKS_XCODE_SHIM_DIR", shim_dir)
            .env(
                "CHAINWORKS_XCODE_SHIM_AGENT_EXECUTION_ID",
                AgentExecutionId::new().to_string(),
            );
        let output = shim_env(
            &mut cmd,
            &socket_path,
            "fixture-token",
            "fixture-secret",
            "/untrusted-client-root",
        )
        .output()
        .await
        .unwrap();
        service.abort();
        let _ = service.await;
        assert_eq!(
            output.status.code(),
            Some(4),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(
            String::from_utf8_lossy(&output.stdout),
            "gate-fixture build\n"
        );
        assert!(root.join("ran").exists() && !tempdir.path().join("ran").exists());
        assert_eq!(authority.calls.lock().unwrap().len(), 1);
    }
}
