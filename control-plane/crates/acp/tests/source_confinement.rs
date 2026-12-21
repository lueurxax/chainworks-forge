#![cfg(target_os = "macos")]

use acp::source_confinement::{PromptHandoff, PromptProgress};
use acp::adapters::{
    claude::ClaudeAgentAdapter, codex::CodexAdapter, antigravity::AntigravityAdapter, AcpAdapter,
};
use acp::{
    AcpRuntimeManager, ExecutionRequest, ObservedSourceConfinement, SourceBrokerAttachment,
    SourceConfinementObserver, SourceRuntime,
};
use anyhow::Result;
use std::fs;
use std::os::unix::net::UnixListener;
use std::path::Path;
use std::process::Command;
use std::sync::Arc;

fn pin(manager: &mut AcpRuntimeManager, provider: &str, source: &Path) {
    use sha2::{Digest, Sha256};
    let expected = format!("{:x}", Sha256::digest(fs::read(source).unwrap()));
    manager
        .install_broker_only_source_provider(provider, &expected)
        .unwrap();
}

fn compile_peer(root: &Path) -> String {
    let binary = root.join("peer");
    let status = Command::new("/usr/bin/clang")
        .arg(format!(r#"-DCANARY_ROOT="{}""#, root.display()))
        .args(["tests/fixtures/source_confinement/peer.c", "-o"])
        .arg(&binary)
        .status()
        .unwrap();
    assert!(status.success());
    binary.to_str().unwrap().to_owned()
}

fn assert_observations(path: &Path) {
    let actual = fs::read_to_string(path).unwrap();
    for name in [
        "db",
        "db-wal",
        "db-shm",
        "credential",
        "current",
        "history",
        "new",
        "state_mode",
        "state_flags",
    ] {
        assert!(
            actual.lines().any(|line| {
                line == format!("{name} {}", libc::EPERM)
                    || line == format!("{name} {}", libc::EACCES)
            }),
            "expected actual permission denial for {name}; peer reported {actual}"
        );
    }
    assert!(actual.lines().any(|line| line == "exact_input 1"));
}

struct Observer {
    root: std::path::PathBuf,
}
#[async_trait::async_trait]
impl SourceConfinementObserver for Observer {
    async fn observed(&self, proof: ObservedSourceConfinement) -> Result<()> {
        assert!(proof.is_active());
        fs::write(self.root.join("new"), "after observation")?;
        Ok(())
    }
    async fn before_prompt(&self, req: &ExecutionRequest) -> Result<()> {
        assert_eq!(req.prompt, "owned exact input");
        Ok(())
    }
    async fn handoff_prompt(&self, handoff: PromptHandoff<'_>) -> Result<PromptProgress> {
        handoff.try_write()
    }
    async fn revoked(&self, _: &str) {}
}

fn request(provider: &str, root: &Path) -> ExecutionRequest {
    let stage = uuid::Uuid::new_v4();
    let mut req: ExecutionRequest = serde_json::from_value(serde_json::json!({
        "run_id":uuid::Uuid::new_v4(), "stage_id":"stage", "agent_id":"agent",
        "agent_execution_id":uuid::Uuid::new_v4(), "stage_execution_id":stage,"owner_id":stage,
        "session_generation_id":uuid::Uuid::new_v4(), "provider":provider, "workspace_root":root, "prompt":"owned exact input"
    })).unwrap();
    req.input_manifest = Some(acp::input_context::InputManifest::from_workflow_records(
        req.run_id,
        vec![acp::input_context::WorkflowInput {
            name: "declared_input".into(),
            generation: 7,
            content: "synthetic declared body for this execution".into(),
            sha256: "3e11bbf711aaf8c757529b5ff7a5e2ce9750ce9973d8670572c35728c784faef".into(),
        }],
    ));
    req
}

#[tokio::test]
async fn source_confinement_denies_existing_foreign_data_for_each_adapter() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    for name in ["db", "db-wal", "db-shm", "credential", "current", "history"] {
        fs::write(root.join(name), "synthetic canary").unwrap();
    }
    let peer = compile_peer(&root);
    let adapters: Vec<Arc<dyn AcpAdapter>> = vec![
        Arc::new(CodexAdapter::new_with_binary(&peer)),
        Arc::new(ClaudeAgentAdapter::new_with_binary(&peer)),
        Arc::new(AntigravityAdapter::new_with_binary(&peer)),
    ];
    let mut manager = AcpRuntimeManager::new_with_adapters(adapters);
    for provider in ["codex", "claude", "antigravity"] {
        pin(&mut manager, provider, Path::new(&peer));
    }
    for provider in ["codex", "claude", "antigravity"] {
        if root.join("new").exists() {
            fs::remove_file(root.join("new")).unwrap();
        }
        let runtime = SourceRuntime::create(provider).unwrap();
        let _listener = UnixListener::bind(runtime.socket_path()).unwrap();
        fs::write(runtime.config_path(), "{}").unwrap();
        let attachment = SourceBrokerAttachment::new(&runtime, Path::new(&peer)).unwrap();
        let observer = Arc::new(Observer { root: root.clone() });
        let result = manager
            .execute_source_confined(
                request(provider, &root),
                runtime.clone(),
                attachment,
                observer,
            )
            .await;
        assert!(result.is_ok(), "{provider}: {:#}", result.unwrap_err());
        assert_observations(&runtime.state_dir().join("observations"));
    }
}

struct CaptureProof {
    tx: tokio::sync::mpsc::Sender<ObservedSourceConfinement>,
    fail_observation: bool,
    fail_prompt: bool,
}
#[async_trait::async_trait]
impl SourceConfinementObserver for CaptureProof {
    async fn observed(&self, proof: ObservedSourceConfinement) -> Result<()> {
        self.tx.send(proof).await?;
        anyhow::ensure!(!self.fail_observation, "intentional observation refusal");
        Ok(())
    }
    async fn before_prompt(&self, _: &ExecutionRequest) -> Result<()> {
        anyhow::ensure!(!self.fail_prompt, "intentional prompt refusal");
        Ok(())
    }
    async fn handoff_prompt(&self, handoff: PromptHandoff<'_>) -> Result<PromptProgress> {
        handoff.try_write()
    }
    async fn revoked(&self, _: &str) {}
}

#[tokio::test]
async fn sealed_python_runtime_has_exact_peer_and_one_shot_release() {
    use std::os::fd::AsFd;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let bridge = compile_peer(&root);
    let source = Path::new("tests/fixtures/source_confinement/peer.py")
        .canonicalize()
        .unwrap();
    let mut manager = AcpRuntimeManager::new_with_adapters(vec![Arc::new(
        AntigravityAdapter::new_with_binary(source.to_str().unwrap()),
    )]);
    pin(&mut manager, "antigravity", &source);
    let runtime = SourceRuntime::create("owned-python").unwrap();
    let listener = tokio::net::UnixListener::bind(runtime.socket_path()).unwrap();
    fs::write(
        runtime.config_path(),
        serde_json::to_vec(&serde_json::json!({"socket":runtime.socket_path()})).unwrap(),
    )
    .unwrap();
    let attachment = SourceBrokerAttachment::new(&runtime, Path::new(&bridge)).unwrap();
    let (tx, mut rx) = tokio::sync::mpsc::channel(1);
    let observer = Arc::new(CaptureProof {
        tx,
        fail_observation: false,
        fail_prompt: false,
    });
    let mut req = request("antigravity", &root);
    req.keep_session_alive = true;
    let generation = req.session_generation_id.clone().unwrap();
    let run = manager.execute_source_confined(req.clone(), runtime.clone(), attachment, observer);
    let server = async {
        let proof = rx.recv().await.unwrap();
        let _outsider = tokio::net::UnixStream::connect(runtime.socket_path())
            .await
            .unwrap();
        let (outsider, _) = listener.accept().await.unwrap();
        assert!(proof.authorize_socket_peer(outsider.as_fd()).is_err());
        let (mut bridge, _) =
            tokio::time::timeout(std::time::Duration::from_secs(8), listener.accept())
                .await
                .unwrap()
                .unwrap();
        let child = proof.authorize_socket_peer(bridge.as_fd()).unwrap();
        assert_ne!(child.pid, proof.identity().pid);
        assert_eq!(child.parent_pid, proof.identity().pid);
        assert_eq!(child.executable, proof.runtime().seal_dir().join("bridge"));
        let mut first = [0];
        bridge.read_exact(&mut first).await.unwrap();
        assert_eq!(&first, b"X");
        bridge.write_all(b"Y").await.unwrap();
        let (mut socket, _) =
            tokio::time::timeout(std::time::Duration::from_secs(8), listener.accept())
                .await
                .unwrap()
                .unwrap();
        assert!(
            proof.authorize_socket_peer(bridge.as_fd()).is_err(),
            "an exited bridge retained socket authority"
        );
        let peer = proof.authorize_socket_peer(socket.as_fd()).unwrap();
        assert_eq!(&peer, proof.identity());
        let mut b = [0];
        socket.read_exact(&mut b).await.unwrap();
        assert_eq!(&b, b"X");
        socket.write_all(b"Y").await.unwrap();
        proof
    };
    let (result, proof) = tokio::join!(run, server);
    assert!(result.is_ok(), "{:#}", result.unwrap_err());
    assert!(!proof.is_active());
    assert!(runtime.state_dir().join("prompted").exists());
    assert!(manager.has_live_session(&generation, None).await);
    assert!(manager.prompt_session(&generation, req).await.is_err());
    let _ = manager.close_session(&generation).await;
}

#[tokio::test]
async fn observation_and_release_errors_send_no_prompt() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let bridge = compile_peer(&root);
    let source = Path::new("tests/fixtures/source_confinement/peer.py")
        .canonicalize()
        .unwrap();
    let mut manager = AcpRuntimeManager::new_with_adapters(vec![Arc::new(
        AntigravityAdapter::new_with_binary(source.to_str().unwrap()),
    )]);
    pin(&mut manager, "antigravity", &source);
    for fail_observation in [true, false] {
        let runtime = SourceRuntime::create("held").unwrap();
        let _listener = UnixListener::bind(runtime.socket_path()).unwrap();
        fs::write(runtime.config_path(), "{}").unwrap();
        let attachment = SourceBrokerAttachment::new(&runtime, Path::new(&bridge)).unwrap();
        let (tx, mut rx) = tokio::sync::mpsc::channel(1);
        let observer = Arc::new(CaptureProof {
            tx,
            fail_observation,
            fail_prompt: true,
        });
        let err = manager
            .execute_source_confined(
                request("antigravity", &root),
                runtime.clone(),
                attachment,
                observer,
            )
            .await
            .unwrap_err();
        assert!(format!("{err:#}").contains("intentional"), "{err:#}");
        assert!(!rx.try_recv().unwrap().is_active());
        assert_eq!(
            runtime.state_dir().join("initialized").exists(),
            !fail_observation
        );
        assert!(!runtime.state_dir().join("prompted").exists());
    }
}

#[tokio::test]
async fn physical_close_drains_detached_peer_and_closes_inherited_descriptors() {
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::MetadataExt;
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let bridge = compile_peer(&root);
    let source = Path::new("tests/fixtures/source_confinement/peer.py")
        .canonicalize()
        .unwrap();
    let mut manager = AcpRuntimeManager::new_with_adapters(vec![Arc::new(
        AntigravityAdapter::new_with_binary(source.to_str().unwrap()),
    )]);
    pin(&mut manager, "antigravity", &source);
    let runtime = SourceRuntime::create("detached").unwrap();
    let _listener = UnixListener::bind(runtime.socket_path()).unwrap();
    let file = fs::File::create(root.join("owned-descriptor")).unwrap();
    assert_eq!(
        unsafe { libc::fcntl(file.as_raw_fd(), libc::F_SETFD, 0) },
        0
    );
    fs::write(runtime.config_path(),serde_json::to_vec(&serde_json::json!({
        "detach":true,"local_mode":true,"descriptor":file.as_raw_fd(),"inode":file.metadata().unwrap().ino()
    })).unwrap()).unwrap();
    let attachment = SourceBrokerAttachment::new(&runtime, Path::new(&bridge)).unwrap();
    let mut req = request("antigravity", &root);
    req.keep_session_alive = true;
    let generation = req.session_generation_id.clone().unwrap();
    let result = manager
        .execute_source_confined(
            req,
            runtime.clone(),
            attachment,
            Arc::new(Observer { root }),
        )
        .await;
    assert!(result.is_ok(), "{:#}", result.unwrap_err());
    let pid: i32 = fs::read_to_string(runtime.state_dir().join("detached"))
        .unwrap()
        .parse()
        .unwrap();
    assert_eq!(unsafe { libc::kill(pid, 0) }, 0);
    manager.close_session(&generation).await.unwrap();
    for _ in 0..50 {
        if unsafe { libc::kill(pid, 0) } == -1 {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    panic!("detached owned peer survived physical session close");
}

#[tokio::test]
async fn refuses_unpinned_provider_before_observation() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let peer = compile_peer(&root);
    let manager = AcpRuntimeManager::new_with_adapters(vec![Arc::new(
        AntigravityAdapter::new_with_binary(&peer),
    )]);
    let runtime = SourceRuntime::create("unpinned").unwrap();
    let _listener = UnixListener::bind(runtime.socket_path()).unwrap();
    fs::write(runtime.config_path(), "{}").unwrap();
    let attachment = SourceBrokerAttachment::new(&runtime, Path::new(&peer)).unwrap();
    let (tx, mut rx) = tokio::sync::mpsc::channel(1);
    let result = manager
        .execute_source_confined(
            request("antigravity", &root),
            runtime.clone(),
            attachment,
            Arc::new(CaptureProof {
                tx,
                fail_observation: false,
                fail_prompt: false,
            }),
        )
        .await;
    assert!(result.is_err(), "unknown model/auth route reached prompt");
    assert!(
        rx.try_recv().is_err(),
        "an unpinned provider reached launch observation"
    );
}

struct SignedCanaryControl {
    runtime: Arc<SourceRuntime>,
    service: String,
    store: String,
    before: std::sync::OnceLock<serde_json::Value>,
}

impl SignedCanaryControl {
    fn check(&self, phase: &str) -> Result<serde_json::Value> {
        let state = self.runtime.state_dir();
        let reply = Command::new(self.runtime.seal_dir().join("bridge"))
            .args(["probe-store", &self.store, &self.service])
            .current_dir(state)
            .env_clear()
            .env("HOME", state.join("home"))
            .env("TMPDIR", state.join("tmp"))
            .env("LANG", "C")
            .env("XDG_CONFIG_HOME", state.join("provider-home"))
            .env("PATH", self.runtime.seal_dir())
            .env("CHAINWORKS_SOURCE_CONFIG", self.runtime.config_path())
            .output()?;
        anyhow::ensure!(reply.status.success(), "private-HOME owned probe failed");
        let value: serde_json::Value = serde_json::from_slice(&reply.stdout)?;
        anyhow::ensure!(
            value["read_allowed"] == true && value["status"] == 0 && value["store_open_errno"] == 0,
            "private-HOME positive control unavailable {phase}: {value}"
        );
        Ok(value)
    }
}

#[async_trait::async_trait]
impl SourceConfinementObserver for SignedCanaryControl {
    async fn observed(&self, _: ObservedSourceConfinement) -> Result<()> {
        self.before
            .set(self.check("before")?)
            .map_err(|_| anyhow::anyhow!("duplicate private-HOME control"))
    }
    async fn before_prompt(&self, _: &ExecutionRequest) -> Result<()> {
        Ok(())
    }
    async fn handoff_prompt(&self, handoff: PromptHandoff<'_>) -> Result<PromptProgress> {
        handoff.try_write()
    }
    async fn revoked(&self, _: &str) {}
}

/// Invoked by the signed-daemon fixture while its owned Keychain canary is provisioned.
/// The regular suite never consults production credentials or a user Keychain.
#[tokio::test]
#[ignore = "requires signed fixture bridge and an existing owned canary from the qualification harness"]
async fn signed_bridge_loses_owned_keychain_access_inside_source_runtime() {
    let binary = std::env::var("CHAINWORKS_SOURCE_OWNED_KEYCHAIN_PROBE").unwrap();
    let service = std::env::var("CHAINWORKS_SOURCE_OWNED_KEYCHAIN_SERVICE").unwrap();
    assert!(service.starts_with("com.chainworks.forge.owned-signing-fixture."));
    let locator: serde_json::Value = serde_json::from_slice(
        &fs::read(
            Path::new(&binary)
                .parent()
                .unwrap()
                .join("owned-source-store.json"),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(locator["service"], service);
    let store = locator["store"].as_str().unwrap();
    assert_eq!(Path::new(store).canonicalize().unwrap(), Path::new(store));
    let positive = Command::new(&binary)
        .args(["probe", &service])
        .output()
        .unwrap();
    assert!(positive.status.success());
    let positive: serde_json::Value = serde_json::from_slice(&positive.stdout).unwrap();
    assert_eq!(positive["read_allowed"], true);
    let source = Path::new("tests/fixtures/source_confinement/peer.py")
        .canonicalize()
        .unwrap();
    let mut manager = AcpRuntimeManager::new_with_adapters(vec![Arc::new(
        AntigravityAdapter::new_with_binary(source.to_str().unwrap()),
    )]);
    pin(&mut manager, "antigravity", &source);
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let runtime = SourceRuntime::create("keychain-canary").unwrap();
    let _listener = UnixListener::bind(runtime.socket_path()).unwrap();
    fs::write(
        runtime.config_path(),
        serde_json::to_vec(&serde_json::json!({
        "keychain_probe":service,"keychain_store":store,"local_mode":true}))
        .unwrap(),
    )
    .unwrap();
    let attachment = SourceBrokerAttachment::new(&runtime, Path::new(&binary)).unwrap();
    let control = Arc::new(SignedCanaryControl {
        runtime: runtime.clone(),
        service: service.clone(),
        store: store.into(),
        before: std::sync::OnceLock::new(),
    });
    let result = manager
        .execute_source_confined(
            request("antigravity", &root),
            runtime.clone(),
            attachment,
            control.clone(),
        )
        .await;
    assert!(result.is_ok(), "{:#}", result.unwrap_err());
    let held: serde_json::Value =
        serde_json::from_slice(&fs::read(runtime.state_dir().join("keychain-result")).unwrap())
            .unwrap();
    let after = control.check("after").unwrap();
    assert_eq!(held["read_allowed"], false);
    assert!(
        held["status"].as_i64().is_some_and(|status| status != 0),
        "missing Security.framework failure: {held}"
    );
    // Security.framework can mask a kernel refusal as an absent item. Require
    // the independent native refusal for the known-readable exact backing file.
    assert!(
        matches!(held["store_open_errno"].as_i64(),Some(errno) if errno==libc::EPERM as i64 || errno==libc::EACCES as i64),
        "missing native backing-file denial for the owned canary: {held}"
    );
    let evidence = serde_json::json!({"private_home_before":control.before.get().unwrap(),"confined":held,"private_home_after":after});
    fs::write(
        Path::new(&binary)
            .parent()
            .unwrap()
            .join("owned-source-observations.json"),
        serde_json::to_vec(&evidence).unwrap(),
    )
    .unwrap();
}

struct PauseRelease(tokio::sync::Notify);
#[async_trait::async_trait]
impl SourceConfinementObserver for PauseRelease {
    async fn observed(&self, _: ObservedSourceConfinement) -> Result<()> {
        Ok(())
    }
    async fn before_prompt(&self, _: &ExecutionRequest) -> Result<()> {
        self.0.notify_one();
        std::future::pending().await
    }
    async fn handoff_prompt(&self, handoff: PromptHandoff<'_>) -> Result<PromptProgress> {
        handoff.try_write()
    }
    async fn revoked(&self, _: &str) {}
}

#[tokio::test]
async fn closing_generation_during_authorization_cancels_pending_prompt() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let peer = compile_peer(&root);
    let mut manager = AcpRuntimeManager::new_with_adapters(vec![Arc::new(
        AntigravityAdapter::new_with_binary(&peer),
    )]);
    pin(&mut manager, "antigravity", Path::new(&peer));
    let runtime = SourceRuntime::create("active-close").unwrap();
    let _listener = UnixListener::bind(runtime.socket_path()).unwrap();
    fs::write(runtime.config_path(), "{}").unwrap();
    let attachment = SourceBrokerAttachment::new(&runtime, Path::new(&peer)).unwrap();
    let observer = Arc::new(PauseRelease(tokio::sync::Notify::new()));
    let req = request("antigravity", &root);
    let generation = req.session_generation_id.clone().unwrap();
    let run = manager.execute_source_confined(req, runtime.clone(), attachment, observer.clone());
    let close = async {
        observer.0.notified().await;
        manager.request_close_session(&generation).await.unwrap();
    };
    let (result, ()) = tokio::time::timeout(std::time::Duration::from_secs(8), async {
        tokio::join!(run, close)
    })
    .await
    .unwrap();
    assert!(result.is_err());
    assert!(!runtime.state_dir().join("observations").exists());
}

struct ChangeConfig;
#[async_trait::async_trait]
impl SourceConfinementObserver for ChangeConfig {
    async fn observed(&self, proof: ObservedSourceConfinement) -> Result<()> {
        fs::write(proof.runtime().config_path(), "{\"changed\":true}")?;
        Ok(())
    }
    async fn before_prompt(&self, _: &ExecutionRequest) -> Result<()> {
        panic!("changed config reached final source authorization")
    }
    async fn handoff_prompt(&self, handoff: PromptHandoff<'_>) -> Result<PromptProgress> {
        handoff.try_write()
    }
    async fn revoked(&self, _: &str) {}
}

#[tokio::test]
async fn runtime_and_config_aliases_and_changed_seal_are_held() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let peer = compile_peer(&root);
    let mut manager = AcpRuntimeManager::new_with_adapters(vec![Arc::new(
        AntigravityAdapter::new_with_binary(&peer),
    )]);
    pin(&mut manager, "antigravity", Path::new(&peer));
    for case in [
        "hardlinked-config",
        "symlinked-config",
        "prepopulated-state",
        "changed-config",
        "changed-executable",
        "extra-grant",
    ] {
        let runtime = SourceRuntime::create(case).unwrap();
        let _listener = UnixListener::bind(runtime.socket_path()).unwrap();
        let original = root.join(case);
        fs::write(&original, "{}").unwrap();
        match case {
            "hardlinked-config" => fs::hard_link(&original, runtime.config_path()).unwrap(),
            "symlinked-config" => {
                std::os::unix::fs::symlink(&original, runtime.config_path()).unwrap()
            }
            _ => fs::write(runtime.config_path(), "{}").unwrap(),
        }
        let attachment = SourceBrokerAttachment::new(&runtime, Path::new(&peer));
        if case.ends_with("linked-config") {
            assert!(attachment.is_err(), "{case}");
            continue;
        }
        let mut req = request("antigravity", &root);
        if case == "prepopulated-state" {
            fs::hard_link(original, runtime.state_dir().join("existing")).unwrap();
        }
        if case == "extra-grant" {
            req.worktree_write_enabled = true;
        }
        if case == "changed-executable" {
            let new = fs::read(&peer).unwrap();
            let mut changed = new.clone();
            changed.extend_from_slice(b"drift");
            fs::write(&peer, changed).unwrap();
            assert!(manager
                .execute_source_confined(
                    req,
                    runtime.clone(),
                    attachment.unwrap(),
                    Arc::new(ChangeConfig)
                )
                .await
                .is_err());
            fs::write(&peer, new).unwrap();
        } else {
            assert!(
                manager
                    .execute_source_confined(
                        req,
                        runtime.clone(),
                        attachment.unwrap(),
                        Arc::new(ChangeConfig)
                    )
                    .await
                    .is_err(),
                "{case}"
            );
        }
        assert!(!runtime.state_dir().join("observations").exists(), "{case}");
    }
}

#[derive(Default)]
struct ReleaseBarrier {
    observed: std::sync::Mutex<Option<ObservedSourceConfinement>>,
    waiting: tokio::sync::Notify,
    release: tokio::sync::Notify,
}
#[async_trait::async_trait]
impl SourceConfinementObserver for ReleaseBarrier {
    async fn observed(&self, proof: ObservedSourceConfinement) -> Result<()> {
        *self.observed.lock().unwrap() = Some(proof);
        Ok(())
    }
    async fn before_prompt(&self, _: &ExecutionRequest) -> Result<()> {
        self.waiting.notify_one();
        self.release.notified().await;
        Ok(())
    }
    async fn handoff_prompt(&self, handoff: PromptHandoff<'_>) -> Result<PromptProgress> {
        handoff.try_write()
    }
    async fn revoked(&self, _: &str) {}
}

#[derive(Default)]
struct SendCount(std::sync::atomic::AtomicUsize);
#[async_trait::async_trait]
impl acp::prompt_observation::PromptObserver for SendCount {
    fn sending(&self) {
        self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }
    async fn sent(&self, _: acp::prompt_observation::SendEvidence) {}
    async fn received_usage(&self, _: &acp::UsageSnapshot) -> Result<()> {
        Ok(())
    }
    fn finished(&self) {}
}

#[tokio::test]
async fn final_source_release_requires_live_root_after_policy_wait() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let bridge = compile_peer(&root);
    let source = Path::new("tests/fixtures/source_confinement/peer.py")
        .canonicalize()
        .unwrap();
    let mut manager = AcpRuntimeManager::new_with_adapters(vec![Arc::new(
        AntigravityAdapter::new_with_binary(source.to_str().unwrap()),
    )]);
    pin(&mut manager, "antigravity", &source);
    let runtime = SourceRuntime::create("source-root-lifetime").unwrap();
    let _socket = UnixListener::bind(runtime.socket_path()).unwrap();
    fs::write(runtime.config_path(), r#"{"idle_child":true}"#).unwrap();
    let attachment = SourceBrokerAttachment::new(&runtime, Path::new(&bridge)).unwrap();
    let barrier = Arc::new(ReleaseBarrier::default());
    let mut req = request("antigravity", &root);
    req.prompt.clear();
    req.input_manifest = Some(acp::input_context::InputManifest::from_workflow_records(
        req.run_id,
        vec![],
    ));
    let sends = Arc::new(SendCount::default());
    let run = acp::prompt_observation::with_observer(
        sends.clone(),
        manager.execute_source_confined(req, runtime.clone(), attachment, barrier.clone()),
    );
    let close_root = async {
        barrier.waiting.notified().await;
        assert!(runtime.state_dir().join("idle-child-ready").exists());
        let pid = barrier
            .observed
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .identity()
            .pid as i32;
        assert_eq!(unsafe { libc::kill(pid, libc::SIGTERM) }, 0);
        loop {
            let mut info = std::mem::MaybeUninit::<libc::proc_bsdinfo>::zeroed();
            let size = std::mem::size_of::<libc::proc_bsdinfo>() as i32;
            let n = unsafe {
                libc::proc_pidinfo(
                    pid,
                    libc::PROC_PIDTBSDINFO,
                    0,
                    info.as_mut_ptr().cast(),
                    size,
                )
            };
            if n == 0 || (n == size && unsafe { info.assume_init() }.pbi_status == libc::SZOMB) {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        barrier.release.notify_one();
    };
    let (result, ()) = tokio::time::timeout(std::time::Duration::from_secs(12), async {
        tokio::join!(run, close_root)
    })
    .await
    .unwrap();
    assert!(result.is_err());
    assert_eq!(
        sends.0.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "the transport entered its prompt-write path after the root exited"
    );
}

#[tokio::test]
async fn ordinary_start_and_resurrection_cannot_replace_active_or_kept_source_generation() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let peer = compile_peer(&root);
    let mut manager = AcpRuntimeManager::new_with_adapters(vec![Arc::new(
        ClaudeAgentAdapter::new_with_binary(&peer),
    )]);
    pin(&mut manager, "claude", Path::new(&peer));
    let runtime = SourceRuntime::create("generation-owner").unwrap();
    let _socket = UnixListener::bind(runtime.socket_path()).unwrap();
    fs::write(runtime.config_path(), "{}").unwrap();
    let attachment = SourceBrokerAttachment::new(&runtime, Path::new(&peer)).unwrap();
    let barrier = Arc::new(ReleaseBarrier::default());
    let mut req = request("claude", &root);
    req.keep_session_alive = true;
    let generation = req.session_generation_id.clone().unwrap();
    let check_collisions = || async {
        let mut candidate = req.clone();
        candidate.prompt = "ordinary collision probe".into();
        candidate.input_manifest = None;
        candidate.keep_session_alive = false;
        let fresh = manager.start_session(candidate.clone()).await;
        assert_eq!(
            fresh.unwrap_err().to_string(),
            "session_generation_already_registered",
        );
        candidate.provider_session_id = Some("owned-source-canary".into());
        let resurrected = manager
            .attach_provider_session_for_resurrection(candidate)
            .await;
        assert_eq!(
            resurrected.unwrap_err().to_string(),
            "session_generation_already_registered",
        );
        assert!(!root.join("observations").exists());
    };
    let run =
        manager.execute_source_confined(req.clone(), runtime.clone(), attachment, barrier.clone());
    let during = async {
        barrier.waiting.notified().await;
        check_collisions().await;
        barrier.release.notify_one();
    };
    let (result, ()) = tokio::join!(run, during);
    result.unwrap();
    check_collisions().await;
    let expected = barrier
        .observed
        .lock()
        .unwrap()
        .as_ref()
        .unwrap()
        .identity()
        .pid;
    assert_eq!(
        manager
            .live_session_process_binding(&generation)
            .await
            .unwrap()
            .child_pid,
        expected
    );
    manager.close_session(&generation).await.unwrap();
    assert!(!manager.has_live_session(&generation, None).await);
}

#[tokio::test]
async fn unsupported_dependency_interpreter_and_profile_option_hold_before_observation() {
    use sha2::{Digest, Sha256};
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let dylib = root.join("libowned.dylib");
    let libsrc = root.join("owned.c");
    fs::write(&libsrc, "int owned(void){return 0;}").unwrap();
    assert!(Command::new("/usr/bin/clang")
        .arg("-dynamiclib")
        .arg(&libsrc)
        .arg("-o")
        .arg(&dylib)
        .status()
        .unwrap()
        .success());
    let appsrc = root.join("app.c");
    let foreign = root.join("foreign-dependency");
    fs::write(
        &appsrc,
        "extern int owned(void); int main(void){return owned();}",
    )
    .unwrap();
    assert!(Command::new("/usr/bin/clang")
        .arg(&appsrc)
        .arg(&dylib)
        .arg("-o")
        .arg(&foreign)
        .status()
        .unwrap()
        .success());
    let script = root.join("unsupported-interpreter");
    fs::write(&script, "#!/bin/sh\nexit 0\n").unwrap();
    let valid = compile_peer(&root);
    for (binary, profile_option) in [
        (foreign.as_path(), None),
        (script.as_path(), None),
        (Path::new(&valid), Some("--sandbox-profile=caller.profile")),
        (Path::new(&valid), Some("--sandbox-profile")),
    ] {
        let mut manager = AcpRuntimeManager::new_with_adapters(vec![Arc::new(
            AntigravityAdapter::new_with_binary(binary.to_str().unwrap()),
        )]);
        let hash = format!("{:x}", Sha256::digest(fs::read(binary).unwrap()));
        assert_eq!(
            manager
                .install_broker_only_source_provider("antigravity", &hash)
                .is_ok(),
            profile_option.is_some()
        );
        let runtime = SourceRuntime::create("install-negative").unwrap();
        let _socket = UnixListener::bind(runtime.socket_path()).unwrap();
        fs::write(runtime.config_path(), "{}").unwrap();
        let attachment = SourceBrokerAttachment::new(&runtime, Path::new(&valid)).unwrap();
        let (tx, mut rx) = tokio::sync::mpsc::channel(1);
        let mut req = request("antigravity", &root);
        if let Some(option) = profile_option {
            req.model = Some(option.into());
        }
        assert!(manager
            .execute_source_confined(
                req,
                runtime.clone(),
                attachment,
                Arc::new(CaptureProof {
                    tx,
                    fail_observation: false,
                    fail_prompt: false
                })
            )
            .await
            .is_err());
        assert!(rx.try_recv().is_err());
        assert!(!runtime.state_dir().join("observations").exists());
    }
}

#[tokio::test]
async fn transient_cleanup_failure_keeps_obligation_until_recovery() {
    use std::os::unix::fs::PermissionsExt;
    let runtime = SourceRuntime::create("cleanup-recovery").unwrap();
    let root = runtime.root().to_owned();
    let state = runtime.state_dir().to_owned();
    fs::set_permissions(&state, fs::Permissions::from_mode(0o710)).unwrap();
    drop(runtime);
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            let tracked = acp::source_confinement::pending_source_drains();
            if tracked.iter().any(|entry| {
                entry.runtime_root == root
                    && entry.failed_attempts > 0
                    && entry.last_failure.as_deref() == Some("source_private_layout_changed")
                    && entry.removal_requested
            }) {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    assert!(root.exists(), "unverified layout must be retained");
    fs::set_permissions(&state, fs::Permissions::from_mode(0o700)).unwrap();
    for _ in 0..60 {
        if !root.exists() {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    panic!("restored layout was abandoned after a transient cleanup failure");
}

#[test]
fn prelaunch_cleanup_manifest_identifies_exact_owned_layout_and_controller() {
    use std::os::unix::fs::MetadataExt;
    let runtime = SourceRuntime::create("cleanup-manifest").unwrap();
    let manifest = runtime.cleanup_manifest();
    assert_eq!(manifest.controller.pid, std::process::id());
    assert_eq!(manifest.controller.uid, unsafe { libc::geteuid() });
    assert!(manifest.controller.start_seconds > 0);
    assert_eq!(manifest.runtime_root, runtime.root());
    let expected = [
        runtime.root(),
        runtime.state_dir(),
        runtime.control_dir(),
        runtime.seal_dir(),
    ];
    assert_eq!(manifest.directories.len(), expected.len());
    for path in expected {
        let m = fs::symlink_metadata(path).unwrap();
        assert!(manifest
            .directories
            .iter()
            .any(|dir| dir.path == path && dir.device == m.dev() && dir.inode == m.ino()));
    }
    assert_eq!(
        serde_json::to_value(manifest).unwrap()["scope_id"],
        "cleanup-manifest"
    );
}

struct FinishedHandoff {
    completed: tokio::sync::Notify,
    closed: std::sync::Mutex<std::sync::mpsc::Receiver<()>>,
}

#[async_trait::async_trait]
impl acp::prompt_observation::PromptObserver for FinishedHandoff {
    fn sending(&self) {}
    async fn sent(&self, _: acp::prompt_observation::SendEvidence) {}
    async fn received_usage(&self, _: &acp::UsageSnapshot) -> Result<()> {
        Ok(())
    }
    fn finished(&self) {
        // Keep the dispatch in this very poll. Yielding its future would test
        // the select's cancellation branch instead of the publication handoff.
        self.completed.notify_one();
        self.closed
            .lock()
            .unwrap()
            .recv_timeout(std::time::Duration::from_secs(8))
            .unwrap();
    }
}

enum CloseMode {
    Close,
    RequestClose,
    Shutdown,
}

async fn close_before_kept_publication(mode: CloseMode) {
    use std::time::Duration;
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let bridge = compile_peer(&root);
    let source = Path::new("tests/fixtures/source_confinement/peer.py")
        .canonicalize()
        .unwrap();
    let mut manager = AcpRuntimeManager::new_with_adapters(vec![Arc::new(
        AntigravityAdapter::new_with_binary(source.to_str().unwrap()),
    )]);
    pin(&mut manager, "antigravity", &source);
    let manager = Arc::new(manager);
    let runtime = SourceRuntime::create("publication-handoff").unwrap();
    let label = runtime.cleanup_manifest().lifetime_label;
    let _socket = UnixListener::bind(runtime.socket_path()).unwrap();
    fs::write(
        runtime.config_path(),
        r#"{"detach":true,"local_mode":true}"#,
    )
    .unwrap();
    let attachment = SourceBrokerAttachment::new(&runtime, Path::new(&bridge)).unwrap();
    let mut req = request("antigravity", &root);
    req.keep_session_alive = true;
    let generation = req.session_generation_id.clone().unwrap();
    let (release, closed) = std::sync::mpsc::channel();
    let barrier = Arc::new(FinishedHandoff {
        completed: tokio::sync::Notify::new(),
        closed: std::sync::Mutex::new(closed),
    });
    let dispatch = tokio::spawn({
        let manager = manager.clone();
        let observer = Arc::new(Observer { root: root.clone() });
        let runtime = runtime.clone();
        let req = req.clone();
        let barrier = barrier.clone();
        async move {
            acp::prompt_observation::with_observer(
                barrier,
                manager.execute_source_confined(req, runtime, attachment, observer),
            )
            .await
        }
    });
    tokio::time::timeout(Duration::from_secs(12), barrier.completed.notified())
        .await
        .unwrap();
    assert!(runtime.state_dir().join("prompted").exists());
    assert!(runtime.state_dir().join("detached").exists());
    assert!(!manager.has_live_session(&generation, None).await);
    match mode {
        CloseMode::Close => manager.close_session(&generation).await.unwrap(),
        CloseMode::RequestClose => manager.request_close_session(&generation).await.unwrap(),
        CloseMode::Shutdown => assert_eq!(manager.close_all_sessions().await, 1),
    }
    release.send(()).unwrap();
    let outcome = dispatch.await.unwrap();
    let kept = manager.has_live_session(&generation, None).await;
    if kept {
        manager.close_session(&generation).await.unwrap();
    }
    assert!(
        !kept,
        "close returned before a cancelled source handle was published"
    );
    assert_eq!(outcome.unwrap_err().to_string(), "source_session_closed");
    tokio::time::timeout(Duration::from_secs(8), async {
        while !acp::p114_lifetime::tree_is_empty(label, unsafe { libc::geteuid() }) {
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
    })
    .await
    .unwrap();

    let next = SourceRuntime::create("publication-retry").unwrap();
    let _socket = UnixListener::bind(next.socket_path()).unwrap();
    fs::write(next.config_path(), r#"{"local_mode":true}"#).unwrap();
    let attachment = SourceBrokerAttachment::new(&next, Path::new(&bridge)).unwrap();
    let mut retry = request("antigravity", &root);
    retry.session_generation_id = Some(generation.clone());
    retry.keep_session_alive = true;
    manager
        .execute_source_confined(retry, next, attachment, Arc::new(Observer { root }))
        .await
        .unwrap();
    assert!(manager.has_live_session(&generation, None).await);
    manager.close_session(&generation).await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn kept_publication_after_close_is_rejected() {
    close_before_kept_publication(CloseMode::Close).await;
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn kept_publication_after_request_close_is_rejected() {
    close_before_kept_publication(CloseMode::RequestClose).await;
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn kept_publication_after_shutdown_is_rejected() {
    close_before_kept_publication(CloseMode::Shutdown).await;
}

#[path = "fixtures/source_confinement/restart.rs"]
mod restart;
