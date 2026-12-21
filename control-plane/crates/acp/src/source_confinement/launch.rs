use anyhow::{ensure, Context, Result};
use std::{
    collections::BTreeMap,
    fs::{self, DirBuilder},
    io::Read,
    os::unix::fs::DirBuilderExt,
    path::{Path, PathBuf},
    process::Stdio,
    sync::{atomic::Ordering, Arc},
    time::Duration,
};
use tokio::process::{Child, Command};

use super::closure;
use super::{
    digest, native, prompt_digest,
    runtime::{checked_file, SealedFile},
    SourceBrokerAttachment, SourceManifest, SourceProcessIdentity, SourceRuntime,
};
use crate::{AcpMcpServerPayload, ExecutionRequest, ResolvedMcpServerTransport};

#[derive(Clone, Debug, serde::Serialize)]
pub struct SourceProviderInstallation {
    pub executable_sha256: String,
    pub interpreter_closure_sha256: Option<String>,
}

fn uses_python(seal: &SealedFile) -> Result<bool> {
    let mut header = [0; 160];
    let count = checked_file(&seal.path, 512 * 1024 * 1024)?.read(&mut header)?;
    let header = &header[..count];
    if !header.starts_with(b"#!") {
        return Ok(false);
    }
    let shebang = header.split(|b| *b == b'\n').next().unwrap_or(&[]);
    ensure!(
        matches!(shebang, b"#!/usr/bin/python3" | b"#!/usr/bin/env python3"),
        "source_unsupported_script_interpreter"
    );
    Ok(true)
}
impl SourceProviderInstallation {
    pub(super) fn pin(path: &Path, expected: &str) -> Result<Self> {
        let source = SealedFile::open(path.into(), 512 * 1024 * 1024)?;
        ensure!(
            source.hash == expected,
            "source_provider_installation_digest_mismatch"
        );
        let interpreter_closure_sha256 = if uses_python(&source)? {
            Some(closure::python_closure()?)
        } else {
            closure::check_native(&source)?;
            None
        };
        Ok(Self {
            executable_sha256: source.hash,
            interpreter_closure_sha256,
        })
    }
}
pub struct PreparedSourceConfinedLaunch {
    pub(super) runtime: Arc<SourceRuntime>,
    pub(super) manifest: SourceManifest,
    files: Vec<SealedFile>,
    program: PathBuf,
    args: Vec<String>,
    env: BTreeMap<String, String>,
    profile: String,
    bridge: PathBuf,
}
pub(super) fn validate_request(req: &ExecutionRequest) -> Result<()> {
    ensure!(
        matches!(req.provider.as_str(), "codex" | "claude" | "gemini")
            && req.owner_kind == "stage_execution"
            && req.agent_execution_id.is_some()
            && req
                .stage_execution_id
                .as_deref()
                .is_some_and(|s| !s.is_empty())
            && req
                .owner_id
                .as_ref()
                .is_none_or(|id| Some(id) == req.stage_execution_id.as_ref())
            && req
                .session_generation_id
                .as_deref()
                .is_some_and(|s| !s.is_empty())
            && req
                .input_manifest
                .as_ref()
                .is_some_and(|m| m.source_only_for_run(req.run_id))
            && req.expected_outputs.is_empty()
            && req.expected_output_paths.is_empty()
            && req.provider_runtime_home.is_none()
            && req.provider_session_id.is_none()
            && !req.reuse_existing_session
            && req.p079_repair_canonical_paths.is_none()
            && req.worktree_strategy.is_none()
            && req.worktree_root.is_none()
            && !req.worktree_write_enabled
            && req.mcp_servers.is_empty()
            && !req.requires_xcode_host_execution
            && !req.xcode_shim_injection_signal
            && !req.toolchain_go_scope_enabled
            && req.toolchain_home.is_none()
            && req.mediation_record_id.is_none()
            && !req.legacy_broad_discovery_policy.allows_broad_discovery(),
        "source_request_outside_confined_contract"
    );
    crate::input_context::validate_request(req)?;
    for id in [&req.model, &req.effort].into_iter().flatten() {
        ensure!(
            !id.is_empty()
                && !id.starts_with('-')
                && id.len() <= 160
                && id
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'-' | b'_' | b'/')),
            "source_invalid_model_option"
        );
    }
    Ok(())
}

fn private_dir(path: &Path) -> Result<String> {
    DirBuilder::new().mode(0o700).create(path)?;
    Ok(path.to_str().context("source_path_encoding")?.into())
}

fn literal(path: &Path) -> Result<String> {
    let s = path.to_str().context("source_path_encoding")?;
    ensure!(
        s.bytes().all(|c| c.is_ascii_graphic() || c == b' ') && !s.contains(['"', '\\']),
        "source_invalid_profile_path"
    );
    Ok(format!("\"{s}\""))
}

fn profile(
    runtime: &SourceRuntime,
    program: &Path,
    bridge: &Path,
    script: &Path,
    python: bool,
) -> Result<String> {
    let mut profile = format!(
        "(version 1)\n(deny default (with no-log))\n{}\n",
        crate::p114_lifetime::profile_rules(runtime.label)
    );
    profile.push_str("(allow file-read-data (literal \"/\"))\n(allow sysctl-read (sysctl-name-prefix \"hw.\") (sysctl-name \"kern.osrelease\") (sysctl-name \"kern.ostype\") (sysctl-name \"kern.osversion\"))\n(allow process-fork)\n(allow signal (target self) (target children))\n");
    let mut ancestors = std::collections::BTreeSet::new();
    let socket = runtime.socket_path();
    let config = runtime.config_path();
    for file in [
        program,
        bridge,
        script,
        &socket,
        &config,
        runtime.state_dir(),
        Path::new("/usr/lib"),
        Path::new("/System/Library/Frameworks"),
    ] {
        ancestors.extend(file.ancestors());
    }
    for path in ancestors {
        profile.push_str(&format!(
            "(allow file-read-metadata (literal {}))\n",
            literal(path)?
        ));
    }
    // Code on the signed system volume and the OS dyld shared cache.
    for path in [
        "/usr/lib",
        "/System/Library/Frameworks",
        "/System/Library/PrivateFrameworks",
        "/System/Library/dyld",
        "/System/Volumes/Preboot/Cryptexes/OS/System/Library/dyld",
    ] {
        profile.push_str(&format!(
            "(allow file-read* file-map-executable (subpath {}))\n",
            literal(Path::new(path))?
        ));
    }
    for path in [program, bridge] {
        profile.push_str(&format!(
            "(allow file-read* file-map-executable process-exec (literal {}))\n",
            literal(path)?
        ));
    }
    for path in [script, &runtime.config_path()] {
        profile.push_str(&format!(
            "(allow file-read-data (literal {}))\n",
            literal(path)?
        ));
    }
    if python {
        profile.push_str(&format!(
            "(allow file-read* file-map-executable (literal {}) (subpath {}))\n",
            literal(&closure::python_library())?,
            literal(&closure::stdlib())?
        ));
    }
    // The host pins the state directory's identity and mode for restart. The
    // provider owns its contents, while metadata on the directory stays sealed.
    let state = literal(runtime.state_dir())?;
    profile.push_str(&format!(
        "(allow file-read* (subpath {state}))\n\
         (allow file-write* (require-all (subpath {state}) (require-not (literal {state}))))\n\
         (allow network-outbound (remote unix-socket (path-literal {})))\n",
        literal(&runtime.socket_path())?
    ));
    profile.push_str("(allow file-read-data file-write-data (literal \"/dev/null\"))\n(allow file-read-data (literal \"/dev/urandom\") (literal \"/dev/random\"))\n");
    Ok(profile)
}

impl PreparedSourceConfinedLaunch {
    pub(super) fn prepare(
        req: &ExecutionRequest,
        runtime: Arc<SourceRuntime>,
        attachment: SourceBrokerAttachment,
        source: &Path,
        pin: &SourceProviderInstallation,
    ) -> Result<Self> {
        runtime.verify_layout()?;
        ensure!(
            Arc::ptr_eq(&runtime, &attachment.runtime),
            "source_attachment_scope_mismatch"
        );
        ensure!(
            crate::p114_lifetime::observation_available(),
            "source_native_observation_unavailable"
        );
        ensure!(
            fs::read_dir(runtime.state_dir())?.next().is_none()
                && fs::read_dir(runtime.seal_dir())?.next().is_none(),
            "source_runtime_already_populated"
        );
        let binary = SealedFile::copy(
            source,
            runtime.seal_dir().join("provider"),
            512 * 1024 * 1024,
        )?;
        let bridge = attachment.bridge.seal_into(&runtime)?;
        let config = SealedFile::open(runtime.config_path(), 128 * 1024)?;
        ensure!(
            binary.hash == pin.executable_sha256,
            "source_provider_installation_drift"
        );
        let python = uses_python(&binary)?;
        let mut args = Vec::new();
        let mut closure_hash = String::new();
        let program = if python {
            closure_hash = closure::python_closure()?;
            ensure!(
                pin.interpreter_closure_sha256.as_deref() == Some(&closure_hash),
                "source_interpreter_closure_drift"
            );
            args.extend([
                "-I".into(),
                "-S".into(),
                "-B".into(),
                binary.path.to_string_lossy().into_owned(),
            ]);
            closure::python_binary()
        } else {
            closure::check_native(&binary)?;
            binary.path.clone()
        };
        if req.provider == "gemini" {
            args.push("--acp".into());
            if let Some(model) = &req.model {
                args.extend(["--model".into(), model.clone()]);
            }
        }
        let mut env = BTreeMap::<String, String>::new();
        env.insert(
            "HOME".into(),
            private_dir(&runtime.state_dir().join("home"))?,
        );
        env.insert(
            "TMPDIR".into(),
            private_dir(&runtime.state_dir().join("tmp"))?,
        );
        env.insert("LANG".into(), "C".into());
        env.insert(
            "PATH".into(),
            runtime.seal_dir().to_string_lossy().into_owned(),
        );
        let provider_home = match req.provider.as_str() {
            "codex" => "CODEX_HOME",
            "claude" => "CLAUDE_CONFIG_DIR",
            "gemini" => "GEMINI_CLI_HOME",
            _ => anyhow::bail!("unsupported provider"),
        };
        env.insert(
            provider_home.into(),
            private_dir(&runtime.state_dir().join("provider-home"))?,
        );
        env.insert(
            "CHAINWORKS_SOURCE_CONFIG".into(),
            runtime.config_path().to_string_lossy().into_owned(),
        );
        let profile = profile(&runtime, &program, &bridge.path, &binary.path, python)?;
        let manifest = SourceManifest {
            scope_id: runtime.scope_id().into(),
            provider: req.provider.clone(),
            agent_execution_id: req.agent_execution_id.unwrap(),
            lifetime_label: runtime.label,
            profile_sha256: digest(&profile),
            runtime_sha256: digest(serde_json::to_vec(&[
                &binary.hash,
                &bridge.hash,
                &config.hash,
                &closure_hash,
            ])?),
            session_configuration_sha256: String::new(),
            args_sha256: digest(serde_json::to_vec(&(&program, &args))?),
            environment_hmac_sha256: environment_digest(&runtime.key, &serde_json::to_vec(&env)?),
            request_sha256: digest(serde_json::to_vec(req)?),
            cwd: runtime.state_dir().into(),
            prompt_blocks_sha256: prompt_digest(req)?,
        };
        let bridge_path = bridge.path.clone();
        Ok(Self {
            runtime,
            manifest,
            files: vec![binary, bridge, config],
            program,
            args,
            env,
            profile,
            bridge: bridge_path,
        })
    }
    pub(super) fn wire_request(&self, req: &ExecutionRequest) -> Result<ExecutionRequest> {
        let mut req = req.clone();
        req.workspace_root = self
            .runtime
            .state_dir()
            .to_str()
            .context("source_path_encoding")?
            .into();
        req.chainworks_meta_root = None;
        req.mcp_servers = vec![AcpMcpServerPayload {
            id: "forge".into(),
            extension_id: "forge".into(),
            transport: ResolvedMcpServerTransport::Stdio {
                command: self.bridge.to_string_lossy().into_owned(),
                args: vec![
                    "source-broker-stdio".into(),
                    "--config".into(),
                    self.runtime.config_path().to_string_lossy().into_owned(),
                ],
                env: BTreeMap::new(),
            },
        }];
        Ok(req)
    }
    pub(super) async fn verify_unchanged(self: &Arc<Self>) -> Result<()> {
        let launch = self.clone();
        super::preparation::run(move || {
            if launch.program == closure::python_binary() {
                closure::verify_python_closure()?;
            }
            launch.verify_private_files()
        })
        .await
    }
    fn verify_private_files(&self) -> Result<()> {
        self.runtime.verify_layout()?;
        for file in &self.files {
            file.verify()?;
        }
        Ok(())
    }
    pub(super) fn spawn(&self) -> Result<Child> {
        ensure!(
            !self.runtime.revoked.load(Ordering::Acquire),
            "source_scope_revoked"
        );
        self.verify_private_files()?;
        let mut cmd = Command::new("/usr/bin/sandbox-exec");
        cmd.arg("-p")
            .arg(&self.profile)
            .arg(&self.program)
            .args(&self.args)
            .current_dir(self.runtime.state_dir())
            .env_clear()
            .envs(&self.env)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        crate::transport::isolate_process_group(&mut cmd);
        #[cfg(target_os = "macos")]
        unsafe {
            cmd.pre_exec(|| {
                unsafe extern "C" {
                    fn chainworks_source_cloexec() -> i32;
                }
                let error = chainworks_source_cloexec();
                if error == 0 {
                    Ok(())
                } else {
                    Err(std::io::Error::from_raw_os_error(error))
                }
            });
        }
        self.runtime.cleanup.launched.store(true, Ordering::Release);
        cmd.spawn().context("spawn sealed provider")
    }
    pub(super) async fn observe(self: &Arc<Self>, pid: u32) -> Result<SourceProcessIdentity> {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        loop {
            if let Ok(id) = native::identity(pid) {
                if id.executable == self.program
                    && id.uid == unsafe { libc::geteuid() }
                    && id.process_group_id == pid
                    && id.parent_pid == std::process::id()
                    && crate::p114_lifetime::contains_process(self.runtime.label, pid as i32)
                        == Some(true)
                    && native::identity(pid)? == id
                {
                    self.verify_unchanged().await?;
                    ensure!(
                        native::identity(pid)? == id
                            && crate::p114_lifetime::contains_process(
                                self.runtime.label,
                                pid as i32
                            ) == Some(true),
                        "source_root_identity_changed"
                    );
                    return Ok(id);
                }
            }
            ensure!(
                tokio::time::Instant::now() < deadline,
                "source_launch_observation_failed"
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }
}

#[cfg(target_os = "macos")]
pub(super) fn environment_digest(key: &[u8; 32], bytes: &[u8]) -> String {
    unsafe extern "C" {
        fn chainworks_source_environment_hmac(
            key: *const u8,
            bytes: *const u8,
            len: usize,
            out: *mut u8,
        );
    }
    let mut out = [0u8; 32];
    unsafe {
        chainworks_source_environment_hmac(
            key.as_ptr(),
            bytes.as_ptr(),
            bytes.len(),
            out.as_mut_ptr(),
        )
    };
    out.iter().map(|b| format!("{b:02x}")).collect()
}
#[cfg(not(target_os = "macos"))]
pub(super) fn environment_digest(_: &[u8; 32], _: &[u8]) -> String {
    unreachable!("source observation only available on macOS")
}
