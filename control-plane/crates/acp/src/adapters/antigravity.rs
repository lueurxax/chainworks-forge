use std::ffi::CString;
use std::io::ErrorKind;
use std::path::Path;

use anyhow::{bail, Context, Result};
use async_trait::async_trait;
use serde_json::Value;

use crate::{ExecutionRequest, ResolvedMcpServerTransport};

use super::{
    chainworks_meta_root_env_value, default_provider_path_dirs,
    ensure_chainworks_meta_root_launch_dir, provider_execution_root, AcpAdapter, AcpLaunchSpec,
    AcpSessionNewSpec, LaunchResourceGuard,
};

const BINARY_ENV_VAR: &str = "CHAINWORKS_ANTIGRAVITY_ACP_BINARY";
const STRIPPED_ENV: [&str; 3] = ["GEMINI_API_KEY", "GOOGLE_API_KEY", "AGY_ADC_AUTH"];

#[derive(Default)]
pub struct AntigravityInstallation {
    pub path: Option<String>,
    pub available: bool,
}

pub struct AntigravityAdapter {
    source_binary: Option<String>,
}

impl Default for AntigravityAdapter {
    fn default() -> Self {
        Self::new()
    }
}

impl AntigravityAdapter {
    pub fn new() -> Self {
        Self { source_binary: Self::installation().path }
    }

    /// The confined launcher copies and verifies this exact supplier before spawn.
    pub fn new_with_binary(binary: impl Into<String>) -> Self {
        Self { source_binary: Some(binary.into()) }
    }

    pub fn installation() -> AntigravityInstallation {
        let binary = std::env::var(BINARY_ENV_VAR).unwrap_or_else(|_| "agy".to_string());
        if binary.contains('/') {
            return Self::installation_at(Path::new(&binary));
        }

        default_provider_path_dirs(std::env::var_os("PATH"), dirs::home_dir())
            .into_iter()
            .map(|dir| Self::installation_at(&dir.join(&binary)))
            .find(|candidate| candidate.available)
            .unwrap_or_default()
    }

    fn installation_at(path: &Path) -> AntigravityInstallation {
        // Pin relative overrides and PATH entries in the daemon's cwd.
        let path = std::path::absolute(path)
            .ok()
            .filter(|path| path.is_file())
            .and_then(|path| path.into_os_string().into_string().ok());
        let available = path.as_deref().is_some_and(|path| {
            let Ok(path) = CString::new(path) else {
                return false;
            };
            // SAFETY: CString supplies a live, NUL-terminated executable path.
            unsafe { libc::access(path.as_ptr(), libc::X_OK) == 0 }
        });
        AntigravityInstallation { path, available }
    }
}

#[async_trait]
impl AcpAdapter for AntigravityAdapter {
    fn source_executable(&self) -> Option<&str> {
        self.source_binary.as_deref()
    }

    fn provider_name(&self) -> &str {
        "antigravity"
    }

    fn prepare_launch_spec(
        &self,
        req: &ExecutionRequest,
        _resources: &mut LaunchResourceGuard,
    ) -> Result<AcpLaunchSpec> {
        let installation = Self::installation();
        let executable = installation
            .path
            .filter(|_| installation.available)
            .with_context(|| {
                format!("Antigravity executable is unavailable. Set {BINARY_ENV_VAR} or put agy on the daemon PATH.")
            })?;
        validate_account_settings()?;

        let execution_root = provider_execution_root(req)?;
        let mut launch = AcpLaunchSpec::new(executable).with_arg("acp");
        if req.mcp_servers.iter().any(|server| {
            matches!(
                server.transport,
                ResolvedMcpServerTransport::Http { .. }
                    | ResolvedMcpServerTransport::XcodeBrokerIntent { .. }
            )
        }) {
            launch.args.push("--process-per-session".into());
        }
        if let Some(meta_root) = chainworks_meta_root_env_value(req)
            .filter(|root| !Path::new(root).starts_with(&execution_root))
        {
            // HTTP capability probing spawns this exact command before the
            // ordinary launch preflight. Validate metadata access first.
            ensure_chainworks_meta_root_launch_dir(req)?;
            launch.args.extend(["--add-dir".into(), meta_root]);
        }
        launch.current_dir_override = Some(execution_root);
        launch.removed_env.extend(STRIPPED_ENV);
        Ok(launch)
    }

    fn preflight_launch(
        &self,
        _req: &ExecutionRequest,
        _launch_spec: &mut AcpLaunchSpec,
    ) -> Result<()> {
        validate_account_settings()
    }

    fn prepare_session_new_spec(&self, req: &ExecutionRequest) -> Result<AcpSessionNewSpec> {
        let mut spec = AcpSessionNewSpec::new("", "");
        spec.required_config_options_are_exact = true;
        spec.include_model_and_mode_in_session_new = false;
        if let Some(model) = req.model.as_ref() {
            spec.required_config_options
                .push(("model".into(), model.clone()));
        }
        if let Some(effort) = req.effort.as_ref() {
            spec.required_config_options
                .push(("thought_level".into(), effort.clone()));
        }
        Ok(spec)
    }
}

fn validate_account_settings() -> Result<()> {
    let home = dirs::home_dir().context("resolve daemon home for Antigravity settings")?;
    let path = home.join(".gemini/antigravity-cli/settings.json");
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error).context("read Antigravity settings"),
    };
    let settings: Value = serde_json::from_slice(&bytes).context("parse Antigravity settings")?;
    let settings = settings
        .as_object()
        .context("Antigravity settings must be a JSON object")?;

    if settings
        .get("modelProvider")
        .and_then(Value::as_str)
        .is_some_and(|provider| provider.trim().eq_ignore_ascii_case("gemini"))
    {
        bail!("Antigravity modelProvider selects direct Gemini API billing. Use the signed-in Antigravity account.");
    }
    if !matches!(
        settings.get("useG1Credits"),
        None | Some(Value::Bool(false))
    ) {
        bail!("Antigravity useG1Credits must be disabled for account-only execution.");
    }
    Ok(())
}
