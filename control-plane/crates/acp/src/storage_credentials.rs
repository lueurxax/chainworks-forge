//! The daemon owns storage credentials. Providers receive a closed environment,
//! including probes, so adding a daemon variable cannot silently expand access.

use std::collections::BTreeMap;
use std::ffi::OsString;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProviderEnvironmentError {
    StorageCredentialForbidden,
    VariableNotAllowed,
}

impl std::fmt::Display for ProviderEnvironmentError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::StorageCredentialForbidden => "provider_storage_environment_forbidden",
            Self::VariableNotAllowed => "provider_environment_variable_not_allowed",
        })
    }
}
impl std::error::Error for ProviderEnvironmentError {}

fn storage_variable(name: &str) -> bool {
    let name = name.to_ascii_uppercase();
    name.starts_with("PG")
        || name.contains("REVIEW_STORAGE")
        || matches!(
            name.as_str(),
            "DATABASE_URL" | "DATABASE_PASSWORD" | "SQLX_DATABASE_URL"
        )
}

fn allowed(name: &str) -> bool {
    matches!(
        name,
        // OS identity, locale, terminals, and network trust/proxy configuration.
        "HOME" | "USER" | "LOGNAME" | "SHELL" | "PATH" | "TMPDIR" | "TMP" | "TEMP"
        | "LANG" | "LC_ALL" | "LC_CTYPE" | "LC_MESSAGES" | "TZ" | "TERM" | "COLORTERM"
        | "NO_COLOR" | "FORCE_COLOR" | "HTTP_PROXY" | "HTTPS_PROXY" | "ALL_PROXY" | "NO_PROXY"
        | "http_proxy" | "https_proxy" | "all_proxy" | "no_proxy" | "SSL_CERT_FILE"
        | "SSL_CERT_DIR" | "NODE_EXTRA_CA_CERTS" | "REQUESTS_CA_BUNDLE" | "CURL_CA_BUNDLE"
        | "SSH_AUTH_SOCK" | "SSH_AGENT_PID" | "GIT_SSH" | "GIT_SSH_COMMAND" | "GIT_ASKPASS"
        // Provider operation/authentication. Storage configuration has no namespace here.
        | "CODEX_HOME" | "CLAUDE_CONFIG_DIR" | "GEMINI_CLI_HOME" | "AUGMENT_HOME" | "JUNIE_HOME"
        | "OPENAI_API_KEY" | "OPENAI_BASE_URL" | "OPENAI_ORG_ID" | "OPENAI_PROJECT_ID"
        | "ANTHROPIC_API_KEY" | "ANTHROPIC_AUTH_TOKEN" | "ANTHROPIC_BASE_URL"
        | "CLAUDE_CODE_OAUTH_TOKEN" | "GEMINI_API_KEY" | "GOOGLE_API_KEY"
        | "GOOGLE_APPLICATION_CREDENTIALS" | "GOOGLE_CLOUD_PROJECT" | "GOOGLE_CLOUD_LOCATION"
        | "GOOGLE_GENAI_USE_VERTEXAI" | "GEMINI_MODEL" | "AUGMENT_API_TOKEN" | "AUGMENT_API_URL"
        | "AUGGIE_API_TOKEN" | "JUNIE_API_KEY" | "JUNIE_API_TOKEN" | "JETBRAINS_AI_TOKEN"
        | "AWS_ACCESS_KEY_ID" | "AWS_SECRET_ACCESS_KEY" | "AWS_SESSION_TOKEN" | "AWS_REGION"
        | "AWS_DEFAULT_REGION" | "AWS_PROFILE" | "AWS_CONFIG_FILE" | "AWS_SHARED_CREDENTIALS_FILE"
        | "CLAUDE_CODE_USE_BEDROCK" | "CLAUDE_CODE_USE_VERTEX" | "AZURE_OPENAI_API_KEY"
        | "AZURE_OPENAI_ENDPOINT" | "AZURE_OPENAI_API_VERSION" | "OLLAMA_HOST"
        // Existing isolated/shared toolchain settings.
        | "XDG_CACHE_HOME" | "XDG_CONFIG_HOME" | "XDG_DATA_HOME" | "XDG_STATE_HOME"
        | "CARGO_HOME" | "CARGO_TARGET_DIR" | "RUSTUP_HOME" | "RUSTUP_TOOLCHAIN"
        | "RUSTC_WRAPPER" | "RUSTC_WORKSPACE_WRAPPER" | "RUSTFLAGS" | "RUSTDOCFLAGS"
        | "RUST_LOG" | "RUST_BACKTRACE" | "SCCACHE_DIR" | "SCCACHE_CACHE_SIZE"
        | "GOCACHE" | "GOMODCACHE" | "GOPATH" | "GOROOT" | "GOENV" | "GOPROXY"
        | "GONOSUMDB" | "GONOPROXY" | "GOPRIVATE" | "GOSUMDB" | "GOTOOLCHAIN"
        | "JAVA_HOME" | "JDK_HOME" | "GRADLE_USER_HOME" | "ANDROID_HOME" | "ANDROID_SDK_ROOT"
        | "DEVELOPER_DIR" | "SDKROOT" | "NPM_CONFIG_CACHE" | "npm_config_cache"
        | "UV_CACHE_DIR" | "PIP_CACHE_DIR" | "PYTHONPYCACHEPREFIX"
        | "CHAINWORKS_META_ROOT" | "CHAINWORKS_TOOLCHAIN_HOME" | "TOOLCHAIN_HOME"
        | "CHAINWORKS_SHARED_CARGO_TARGET_DIR" | "CHAINWORKS_GATE_CARGO_TARGET_ROOT" | "CHAINWORKS_REAL_CARGO"
        | "CHAINWORKS_XCODE_SHIM_TOKEN_ID" | "CHAINWORKS_XCODE_SHIM_TOKEN"
        | "CHAINWORKS_XCODE_SHIM_SOCKET" | "CHAINWORKS_XCODE_SHIM_DIR"
        | "CHAINWORKS_XCODE_SHIM_WORKSPACE_ROOT" | "CHAINWORKS_XCODE_SHIM_AGENT_EXECUTION_ID"
    )
}

/// Overrides must themselves be authorized: filtering inheritance alone leaves
/// profile/preflight injection as a second credential path. Errors never echo
/// names or values, both of which may contain attacker-controlled secret bytes.
pub fn provider_environment(
    overrides: &[(String, String)],
) -> Result<Vec<(OsString, OsString)>, ProviderEnvironmentError> {
    provider_environment_from(std::env::vars_os(), overrides)
}

/// A retained author has no ambient toolchain, SSH, cloud, other-provider or
/// control-plane identity. Only its explicit isolated launch environment and
/// the selected model's credentials cross this boundary.
pub fn provider_environment_for_request(
    req: &crate::ExecutionRequest,
    overrides: &[(String, String)],
) -> Result<Vec<(OsString, OsString)>, ProviderEnvironmentError> {
    if req.worktree_write_enabled || req.p079_repair_canonical_paths.is_none() {
        return provider_environment(overrides);
    }
    readonly_provider_environment(overrides)
}

pub fn readonly_provider_environment(
    overrides: &[(String, String)],
) -> Result<Vec<(OsString, OsString)>, ProviderEnvironmentError> {
    let permitted = |name: &str| matches!(name,
        "HOME" | "CODEX_HOME" | "PATH" | "TMPDIR" | "TMP" | "TEMP" |
        "LANG" | "LC_ALL" | "LC_CTYPE" | "TZ" | "RUST_LOG" | "RUST_BACKTRACE" |
        "OPENAI_API_KEY" | "OPENAI_ORG_ID" | "OPENAI_PROJECT_ID");
    let inherited = std::env::vars_os().filter(|(name, _)| matches!(name.to_str(),
        Some("OPENAI_API_KEY" | "OPENAI_ORG_ID" | "OPENAI_PROJECT_ID")));
    let overrides: Vec<_> = overrides.iter().filter(|(name, _)| permitted(name)).cloned().collect();
    provider_environment_from(inherited, &overrides)
}

fn provider_environment_from(
    inherited: impl IntoIterator<Item = (OsString, OsString)>,
    overrides: &[(String, String)],
) -> Result<Vec<(OsString, OsString)>, ProviderEnvironmentError> {
    let mut result = BTreeMap::new();
    for (name, value) in inherited {
        if name
            .to_str()
            .is_some_and(|name| !storage_variable(name) && allowed(name))
        {
            result.insert(name, value);
        }
    }
    for (name, value) in overrides {
        if storage_variable(name) {
            return Err(ProviderEnvironmentError::StorageCredentialForbidden);
        }
        if !allowed(name) {
            return Err(ProviderEnvironmentError::VariableNotAllowed);
        }
        result.insert(name.into(), value.into());
    }
    Ok(result.into_iter().collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn review_storage_environment_is_closed_and_preserves_provider_toolchains() {
        let source = [
            ("PGPASSWORD", "synthetic-canary"),
            ("CHAINWORKS_REVIEW_STORAGE_CONFIG", "synthetic-canary"),
            ("DATABASE_URL", "synthetic-canary"),
            ("UNRECOGNIZED_DAEMON_SECRET", "synthetic-canary"),
            ("HOME", "/tmp/provider-home"),
            ("ANTHROPIC_API_KEY", "provider-auth-fixture"),
            ("CARGO_HOME", "/tmp/cargo-home"),
            ("GOCACHE", "/tmp/go-cache"),
        ]
        .map(|(key, value)| (key.into(), value.into()));
        let env =
            provider_environment_from(source, &[("HOME".into(), "/tmp/isolated".into())]).unwrap();
        assert_eq!(
            env,
            vec![
                ("ANTHROPIC_API_KEY".into(), "provider-auth-fixture".into()),
                ("CARGO_HOME".into(), "/tmp/cargo-home".into()),
                ("GOCACHE".into(), "/tmp/go-cache".into()),
                ("HOME".into(), "/tmp/isolated".into()),
            ]
        );
    }

    #[test]
    fn review_storage_environment_rejects_all_storage_injection_aliases() {
        for name in [
            "PGPASSWORD",
            "pgservicefile",
            "DATABASE_URL",
            "CHAINWORKS_REVIEW_STORAGE_PASSWORD",
            "REVIEW_STORAGE_CONFIG",
        ] {
            let error = provider_environment_from([], &[(name.into(), "synthetic-canary".into())])
                .unwrap_err();
            assert_eq!(error, ProviderEnvironmentError::StorageCredentialForbidden);
            assert!(!format!("{error:?} {error}").contains("synthetic-canary"));
        }
    }
}
