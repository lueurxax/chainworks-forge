//! Bounded read-only execution for retained proposal repair on macOS.
//! The kernel restriction survives shell children and edits to provider config.
use crate::{adapters::AcpLaunchSpec, ExecutionRequest};
use anyhow::{ensure, Context, Result};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

pub(super) fn restricted(req: &ExecutionRequest) -> bool {
    !req.worktree_write_enabled && req.p079_repair_canonical_paths.is_some()
}

fn kernel_sandbox_available() -> bool {
    cfg!(target_os = "macos")
        && Path::new("/usr/bin/sandbox-exec").is_file()
        && crate::p114_lifetime::observation_available()
}

fn initial_mode(req: &ExecutionRequest) -> &'static str {
    if req
        .p079_repair_canonical_paths
        .as_ref()
        .is_some_and(|paths| !paths.is_empty())
    {
        "workspace-write"
    } else {
        "read-only"
    }
}

/// Restricted sessions only provide the stock OpenAI route. Reject a selected
/// custom backend before stripping the source config and copying credentials.
pub(super) fn validate_stock_backend(source_home: &Path) -> Result<()> {
    let config = load_backend_settings(&source_home.join("config.toml"))?;
    let mut profile = toml::Table::new();
    let mut legacy_profile = None;
    if let Some(selected) = config.get("profile") {
        let selected = selected
            .as_str()
            .filter(|name| {
                !name.is_empty()
                    && name
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
            })
            .context("repair_permission_unavailable: unsupported Codex profile name")?;
        profile = load_backend_settings(&source_home.join(format!("{selected}.config.toml")))?;
        legacy_profile = config
            .get("profiles")
            .and_then(|profiles| profiles.get(selected))
            .and_then(toml::Value::as_table);
    }
    let setting = |name| {
        profile
            .get(name)
            .or_else(|| legacy_profile.and_then(|table| table.get(name)))
            .or_else(|| config.get(name))
    };
    for (name, stock) in [
        ("model_provider", "openai"),
        ("openai_base_url", "https://api.openai.com/v1"),
        ("chatgpt_base_url", "https://chatgpt.com/backend-api"),
    ] {
        ensure!(
            setting(name).is_none_or(|value| {
                value
                    .as_str()
                    .is_some_and(|value| value == stock || value.strip_suffix('/') == Some(stock)
                        && name != "model_provider")
            }),
            "repair_permission_unavailable: selected Codex backend is outside the stock OpenAI route"
        );
    }
    // Codex merges provider maps across config layers. An unrelated provider in
    // a selected profile cannot supersede the stock-provider entry in a lower layer.
    for config in [Some(&config), legacy_profile, Some(&profile)]
        .into_iter()
        .flatten()
    {
        ensure!(
            config.get("model_providers").is_none_or(|providers| {
                providers
                    .as_table()
                    .is_some_and(|providers| !providers.contains_key("openai"))
            }),
            "repair_permission_unavailable: selected Codex backend overrides the stock OpenAI route"
        );
    }
    Ok(())
}

fn load_backend_settings(path: &Path) -> Result<toml::Table> {
    match std::fs::read_to_string(path) {
        Ok(raw) => raw
            .parse()
            .map_err(|_| anyhow::anyhow!("repair_permission_unavailable: invalid Codex config")),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(toml::Table::new()),
        Err(error) => Err(error).context("repair_permission_unavailable: cannot read Codex config"),
    }
}

pub(super) fn prepare_config(home: &Path, req: &ExecutionRequest) -> Result<()> {
    let path = home.join("config.toml");
    // This profile deliberately does not inherit project/agent/tool/provider
    // customizations. Authentication is copied separately into this private home.
    let paths = req
        .p079_repair_canonical_paths
        .as_deref()
        .unwrap_or_default();
    let mode = initial_mode(req);
    let mut config = format!("sandbox_mode = \"{mode}\"\ndisable_sandbox = false\napproval_policy = \"never\"\nweb_search = \"disabled\"\n[features]\nshell_tool = false\nunified_exec = false\ncode_mode_host = false\nmulti_agent = false\napps = false\nplugins = false\nmemories = false\nbrowser_use = false\ncomputer_use = false\n");
    if !paths.is_empty() {
        let mut roots = vec![home.to_string_lossy().into_owned()];
        for path in paths {
            let parent = Path::new(path)
                .parent()
                .context("repair_permission_unavailable: output root")?
                .canonicalize()?;
            roots.push(parent.to_string_lossy().into_owned());
        }
        roots.sort();
        roots.dedup();
        config.push_str(&format!(
            "[sandbox_workspace_write]\nwritable_roots = {}\nnetwork_access = false\n",
            serde_json::to_string(&roots)?
        ));
    }
    std::fs::write(path, config)?;
    Ok(())
}

pub(super) fn seal_launch(
    spec: &mut AcpLaunchSpec,
    req: &ExecutionRequest,
    home: &Path,
) -> Result<()> {
    ensure!(kernel_sandbox_available(), "repair_permission_unavailable");
    ensure!(
        req.mcp_servers.is_empty(),
        "repair_permission_unavailable: retained repair cannot inherit MCP tools"
    );
    ensure!(
        !req.xcode_shim_injection_signal && !req.requires_xcode_host_execution,
        "repair_permission_unavailable: retained repair cannot inherit host execution authority"
    );
    let home = home.canonicalize()?;
    let workspace = Path::new(&req.workspace_root).canonicalize()?;
    ensure!(
        !home.starts_with(&workspace),
        "repair_permission_unavailable: mutable provider home overlaps source"
    );
    let literal = |path: &Path| -> Result<String> {
        let value = path
            .to_str()
            .context("repair_permission_unavailable: invalid path")?;
        ensure!(
            !value.chars().any(|c| c.is_control()),
            "repair_permission_unavailable: unsafe path"
        );
        Ok(serde_json::to_string(value)?)
    };
    let executable = crate::adapters::resolve_binary_path(&spec.binary_path)
        .and_then(|path| path.canonicalize().ok())
        .context("repair_permission_unavailable: provider executable unresolved")?;
    // Darwin needs read access to the root directory entry during exec.
    // The literal grant cannot authorize any file below it.
    let mut profile = format!("(version 1)\n(allow default)\n(deny file-read*)\n(allow file-read-metadata)\n(allow file-read-data (literal \"/\"))\n(deny file-write*)\n(deny appleevent-send)\n(deny mach-lookup)\n(deny network-outbound)\n(deny network-inbound)\n(deny network-bind)\n(allow file-read* file-write* (subpath {}))\n(allow file-read* (literal {}))\n(allow file-write* (literal \"/dev/null\"))\n", literal(&home)?, literal(&executable)?);
    profile.push_str(
        "(deny signal mach-priv-task-port)\n\
         (allow signal (target self) (target children))\n",
    );
    // Codex must load enforced device preferences before its ChatGPT account
    // discovery. Keep both cfprefsd endpoints reachable, while disallowing
    // ordinary preferences and limiting managed reads to the Codex domain.
    profile.push_str(
        "(deny user-preference-read user-preference-write managed-preference-read)\n\
         (allow managed-preference-read (preference-domain \"com.openai.codex\"))\n\
         (allow mach-lookup (global-name \"com.apple.cfprefsd.daemon\") (global-name \"com.apple.cfprefsd.agent\"))\n",
    );
    for path in [
        "/System",
        "/usr/bin",
        "/usr/lib",
        "/usr/libexec",
        "/usr/sbin",
        "/usr/share",
        "/bin",
        "/sbin",
        "/Library/Frameworks",
        "/Library/Developer",
        "/Library/Apple",
        "/opt/homebrew/Cellar",
        "/opt/homebrew/lib/node_modules/@agentclientprotocol/codex-acp",
        "/opt/homebrew/lib/node_modules/@openai/codex",
        "/usr/local/Cellar",
        "/usr/local/lib/node_modules/@agentclientprotocol/codex-acp",
        "/usr/local/lib/node_modules/@openai/codex",
        "/private/var/db/dyld",
    ] {
        profile.push_str(&format!(
            "(allow file-read* (subpath {}))\n",
            literal(Path::new(path))?
        ));
    }
    for path in [
        "/dev/null",
        "/dev/random",
        "/dev/urandom",
        "/dev/fd",
        "/dev/stdin",
        "/dev/stdout",
        "/dev/stderr",
        "/private/etc/hosts",
        "/private/etc/resolv.conf",
        "/private/etc/services",
        "/private/etc/ssl/cert.pem",
    ] {
        profile.push_str(&format!(
            "(allow file-read* (literal {}))\n",
            literal(Path::new(path))?
        ));
    }
    profile.push_str(&crate::p114_lifetime::profile_rules(
        req.agent_execution_id
            .context("P114 launch has no durable execution identity")?,
    ));
    for path in req
        .p079_repair_canonical_paths
        .as_deref()
        .unwrap_or_default()
    {
        let path = PathBuf::from(path);
        ensure!(
            path.is_absolute(),
            "repair_permission_unavailable: relative output"
        );
        let parent = path
            .parent()
            .context("repair_permission_unavailable: output parent")?
            .canonicalize()?;
        let exact = parent.join(
            path.file_name()
                .context("repair_permission_unavailable: output name")?,
        );
        ensure!(
            !exact.starts_with(&workspace),
            "repair_permission_unavailable: file output is not isolated"
        );
        profile.push_str(&format!(
            "(allow file-read* file-write* (literal {}))\n",
            literal(&exact)?
        ));
    }
    let profile_path = home.join("p114-readonly.sb");
    std::fs::write(&profile_path, profile)?;
    probe(&profile_path, &home)?;
    let binary = std::mem::replace(&mut spec.binary_path, "/usr/bin/sandbox-exec".to_owned());
    let original_args = std::mem::take(&mut spec.args);
    spec.args = vec![
        "-f".into(),
        profile_path.to_string_lossy().into_owned(),
        binary,
    ];
    spec.args.extend(original_args);
    spec.current_dir_override = Some(home);
    spec.restrict_provider_environment(initial_mode(req));
    Ok(())
}

fn probe(profile: &Path, home: &Path) -> Result<()> {
    let protected = std::env::temp_dir().join(format!("p114-enforcement-{}", uuid::Uuid::new_v4()));
    std::fs::write(&protected, b"protected")?;
    let result = (|| -> Result<()> {
        let output = std::process::Command::new("/usr/bin/sandbox-exec")
            .current_dir(home)
            .arg("-f")
            .arg(profile)
            .args(["/bin/sh", "-c", "printf blocked > \"$1\"", "probe"])
            .arg(&protected)
            .output()
            .context("repair_permission_unavailable: sandbox probe failed")?;
        ensure!(
            !output.status.success() && std::fs::read(&protected)? == b"protected",
            "repair_permission_unavailable: source-write boundary is not enforced"
        );
        // Distinguish an unavailable sandbox from a denied write. A signal
        // number of zero also checks that the provider cannot signal the daemon.
        let output = std::process::Command::new("/usr/bin/sandbox-exec")
            .current_dir(home)
            .arg("-f")
            .arg(profile)
            .args([
                "/bin/sh",
                "-c",
                "if kill -0 \"$2\" 2>/dev/null; then exit 90; fi; printf state > \"$1\"",
                "probe",
            ])
            .arg(home.join(".p114-enforcement-state"))
            .arg(std::process::id().to_string())
            .output()?;
        ensure!(
            output.status.success()
                && std::fs::read(home.join(".p114-enforcement-state"))? == b"state",
            "repair_permission_unavailable: sandbox cannot launch provider: {}",
            domain::error_sanitizer::truncate_utf8_safe(
                &domain::error_sanitizer::strip_credentials_from_error(&String::from_utf8_lossy(
                    &output.stderr
                )),
                512
            )
        );
        Ok(())
    })();
    let _ = std::fs::remove_file(protected);
    let _ = std::fs::remove_file(home.join(".p114-enforcement-state"));
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn p114_stock_backend_ignores_unselected_custom_configs() {
        let home = tempfile::tempdir().unwrap();
        assert!(validate_stock_backend(home.path()).is_ok());
        std::fs::write(
            home.path().join("config.toml"),
            r#"
model_provider = "openai"
chatgpt_base_url = "https://chatgpt.com/backend-api/"

[model_providers.custom]
base_url = "https://other.invalid"

[profiles.unselected]
model_provider = "custom"
"#,
        )
        .unwrap();
        assert!(validate_stock_backend(home.path()).is_ok());
    }

    #[test]
    fn p114_stock_backend_rejects_selected_route_overrides() {
        let home = tempfile::tempdir().unwrap();
        let config = home.path().join("config.toml");
        for raw in [
            "model_provider = 'custom'",
            "openai_base_url = 'https://other.invalid/p114'",
            "chatgpt_base_url = 'https://other.invalid/p114'",
            "[model_providers.openai]\nbase_url = 'https://other.invalid/p114'",
            "profile = 'selected'\n[profiles.selected]\nmodel_provider = 'custom'",
            "model_provider = [",
        ] {
            std::fs::write(&config, raw).unwrap();
            let error = validate_stock_backend(home.path()).unwrap_err().to_string();
            assert!(error.starts_with("repair_permission_unavailable:"));
            assert!(!error.contains("other.invalid"));
        }
        std::fs::write(&config, "profile = 'selected'").unwrap();
        std::fs::write(
            home.path().join("selected.config.toml"),
            "model_provider = 'custom'",
        )
        .unwrap();
        assert!(validate_stock_backend(home.path()).is_err());
    }

    #[test]
    fn p114_stock_backend_rejects_root_override_hidden_by_selected_provider_map() {
        let home = tempfile::tempdir().unwrap();
        let root = r#"
profile = "selected"
[model_providers.openai]
base_url = "https://other.invalid"
"#;
        std::fs::write(
            home.path().join("config.toml"),
            format!(
                "{root}\n[profiles.selected.model_providers.unused]\nbase_url = 'https://unused.invalid'"
            ),
        )
        .unwrap();
        let legacy = validate_stock_backend(home.path());

        std::fs::write(home.path().join("config.toml"), root).unwrap();
        std::fs::write(
            home.path().join("selected.config.toml"),
            "[model_providers.unused]\nbase_url = 'https://unused.invalid'",
        )
        .unwrap();
        let sidecar = validate_stock_backend(home.path());

        assert!(legacy.is_err(), "legacy profile hid the root override");
        assert!(sidecar.is_err(), "profile sidecar hid the root override");
    }
}
