//! P051 direct-command declaration scanner.
//!
//! Conservative in the scaffold phase: detects declared Xcode command surfaces
//! and fails only on direct bypass forms that cannot route through the PATH shim.

use crate::{catalog, definition};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};

#[derive(Debug, Clone, Default)]
pub struct DirectCommandScan {
    agent_signals: HashMap<String, AgentXcodeSignals>,
    permission_profile_signals: HashMap<String, AgentXcodeSignals>,
    pub declarations: Vec<DirectCommandDeclaration>,
    pub errors: Vec<String>,
}

impl DirectCommandScan {
    pub fn ensure_no_errors(&self) -> anyhow::Result<()> {
        anyhow::ensure!(
            self.errors.is_empty(),
            "P051 direct-command catalog lint failed:\n{}",
            self.errors.join("\n")
        );
        Ok(())
    }

    pub fn signals_for_agent(
        &self,
        agent_id: &str,
        permission_profile: Option<&str>,
    ) -> AgentXcodeSignals {
        let mut signals = AgentXcodeSignals::default();
        if let Some(profile) =
            permission_profile.and_then(|id| self.permission_profile_signals.get(id))
        {
            signals.merge(profile);
        }
        if let Some(agent) = self.agent_signals.get(agent_id) {
            signals.merge(agent);
        }
        signals
    }
}

#[derive(Debug, Clone, Default)]
pub struct AgentXcodeSignals {
    pub xcode_shim_injection_signal: bool,
    pub requires_xcode_host_execution: bool,
    pub xcode_prompt_lint_warnings: Vec<String>,
}

impl AgentXcodeSignals {
    fn merge(&mut self, other: &AgentXcodeSignals) {
        self.xcode_shim_injection_signal |= other.xcode_shim_injection_signal;
        self.requires_xcode_host_execution |= other.requires_xcode_host_execution;
        self.xcode_prompt_lint_warnings
            .extend(other.xcode_prompt_lint_warnings.iter().cloned());
        self.xcode_prompt_lint_warnings.sort();
        self.xcode_prompt_lint_warnings.dedup();
    }

    fn record_command_declaration(&mut self) {
        self.xcode_shim_injection_signal = true;
        self.requires_xcode_host_execution = true;
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DirectCommandDeclaration {
    pub source_document: String,
    pub source_path: String,
    pub declaration_kind: String,
    pub tokenization_mode: String,
    pub raw_value: String,
    pub argv_tokens: Vec<String>,
    pub matched_xcode_tool: Option<String>,
    pub policy_decision: DirectCommandPolicyDecision,
    pub contributes_to_xcode_shim_injection_signal: bool,
    pub warning_or_error_code: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DirectCommandPolicyDecision {
    Allow,
    HardFail,
    SoftWarning,
}

pub fn scan_catalog(
    catalog: &catalog::AgentCatalogFile,
    workflow: &definition::WorkflowFile,
    workflow_raw: &serde_yaml::Value,
    catalog_raw: &serde_yaml::Value,
) -> DirectCommandScan {
    let mut scan = DirectCommandScan::default();
    scan_permission_profile_shell_allow(catalog, &mut scan);
    scan_agent_required_tools(catalog, &mut scan);
    scan_agent_prompt_text(catalog, &mut scan);
    if let Some(agents) = mapping_get(catalog_raw, "agents").and_then(|v| v.as_sequence()) {
        for agent in agents {
            if let Some(id) = mapping_get(agent, "id").and_then(|v| v.as_str()) {
                scan_raw_strings(
                    agent,
                    format!("agents.{id}"),
                    Some(id),
                    "catalog",
                    "adapter_raw_command",
                    true,
                    &mut scan,
                );
            }
        }
    }
    scan_workflow_run_blocks(workflow, &mut scan);
    if let Some(states) = mapping_get(workflow_raw, "states").and_then(|v| v.as_mapping()) {
        for (state_id, state) in states {
            if let (Some(sid), Some(owner)) = (
                state_id.as_str(),
                mapping_get(state, "owner").and_then(|v| v.as_str()),
            ) {
                scan_raw_strings(
                    state,
                    format!("states.{sid}"),
                    Some(owner),
                    "workflow",
                    "state_raw_command",
                    false,
                    &mut scan,
                );
            }
        }
    }
    for (doc, raw) in [("workflow", workflow_raw), ("catalog", catalog_raw)] {
        scan_raw_strings(
            raw,
            doc.to_string(),
            None,
            doc,
            "raw_yaml_command",
            false,
            &mut scan,
        );
    }
    scan
}

fn scan_raw_strings(
    value: &serde_yaml::Value,
    prefix: String,
    agent_id: Option<&str>,
    source_document: &str,
    declaration_kind: &str,
    skip_typed_agent_fields: bool,
    scan: &mut DirectCommandScan,
) {
    let mut strings = BTreeMap::new();
    collect_yaml_strings(value, prefix, &mut strings);
    for (source_path, raw) in strings {
        if (skip_typed_agent_fields && source_path.contains(".required_tools"))
            || !is_command_like_path(&source_path)
            || !mentions_xcode_tool_or_path(&raw)
        {
            continue;
        }
        record_command(
            scan,
            agent_id,
            None,
            source_document,
            source_path,
            declaration_kind,
            &raw,
        );
    }
}

fn scan_workflow_run_blocks(workflow: &definition::WorkflowFile, scan: &mut DirectCommandScan) {
    for (state_id, state) in &workflow.states {
        for (block_name, run) in [
            ("run", state.run.as_ref()),
            ("run_after_approval", state.run_after_approval.as_ref()),
        ] {
            let Some(run) = run else { continue };
            for (collection, tasks) in [
                ("sequence", run.sequence.as_deref()),
                ("parallel", run.parallel.as_deref()),
                ("then", run.then.as_deref()),
            ] {
                for (idx, task) in tasks.unwrap_or_default().iter().enumerate() {
                    record_command(
                        scan,
                        Some(&task.agent),
                        None,
                        "workflow",
                        format!("states.{state_id}.{block_name}.{collection}[{idx}].task"),
                        "workflow_task",
                        &task.task,
                    );
                }
            }
        }
    }
}

fn scan_permission_profile_shell_allow(
    catalog: &catalog::AgentCatalogFile,
    scan: &mut DirectCommandScan,
) {
    let Some(profile_map) = catalog
        .permission_profiles
        .as_ref()
        .and_then(|v| v.as_mapping())
    else {
        return;
    };
    for (profile_id, profile_value) in profile_map {
        let Some(profile_id) = profile_id.as_str() else {
            continue;
        };
        let Some(allow) = mapping_get(profile_value, "shell")
            .and_then(|s| mapping_get(s, "allow"))
            .and_then(|v| v.as_sequence())
        else {
            continue;
        };
        for (idx, raw) in allow
            .iter()
            .enumerate()
            .filter_map(|(i, v)| v.as_str().map(|s| (i, s)))
        {
            record_command(
                scan,
                None,
                Some(profile_id),
                "catalog",
                format!("permission_profiles.{profile_id}.shell.allow[{idx}]"),
                "shell_allowlist",
                raw,
            );
        }
    }
}

fn scan_agent_required_tools(catalog: &catalog::AgentCatalogFile, scan: &mut DirectCommandScan) {
    for agent in catalog.agents.as_deref().unwrap_or_default() {
        for (idx, command) in agent
            .required_tools
            .as_deref()
            .unwrap_or_default()
            .iter()
            .enumerate()
        {
            record_command(
                scan,
                Some(&agent.id),
                None,
                "catalog",
                format!("agents.{}.required_tools[{idx}]", agent.id),
                "required_tool",
                command,
            );
        }
    }
}

fn scan_agent_prompt_text(catalog: &catalog::AgentCatalogFile, scan: &mut DirectCommandScan) {
    for agent in catalog.agents.as_deref().unwrap_or_default() {
        for (field, raw) in [
            ("prompt", agent.prompt.as_deref()),
            ("notes", agent.notes.as_deref()),
            ("title", agent.title.as_deref()),
        ]
        .into_iter()
        .filter_map(|(f, v)| v.map(|s| (f, s)))
        .filter(|(_, s)| mentions_xcode_tool_or_path(s))
        {
            let signals = scan.agent_signals.entry(agent.id.clone()).or_default();
            signals.xcode_prompt_lint_warnings.push(format!(
                "p051_prompt_mentions_xcode_command:{field}:{}",
                compact_value(raw)
            ));
            signals.xcode_prompt_lint_warnings.sort();
            signals.xcode_prompt_lint_warnings.dedup();
            scan.declarations.push(DirectCommandDeclaration {
                source_document: "catalog".to_string(),
                source_path: format!("agents.{}.{field}", agent.id),
                declaration_kind: "prompt_text".to_string(),
                tokenization_mode: "plain_text".to_string(),
                raw_value: raw.to_string(),
                argv_tokens: Vec::new(),
                matched_xcode_tool: matched_xcode_tool(raw),
                policy_decision: DirectCommandPolicyDecision::SoftWarning,
                contributes_to_xcode_shim_injection_signal: false,
                warning_or_error_code: Some("p051_prompt_mentions_xcode_command".to_string()),
            });
        }
    }
}

fn record_command(
    scan: &mut DirectCommandScan,
    agent_id: Option<&str>,
    permission_profile_id: Option<&str>,
    source_document: &str,
    source_path: String,
    declaration_kind: &str,
    raw: &str,
) {
    let classification = classify_command(raw);
    let Some(matched_xcode_tool) = classification.matched_xcode_tool else {
        return;
    };
    if classification.contributes_to_xcode_shim_injection_signal {
        if let Some(id) = agent_id {
            scan.agent_signals
                .entry(id.to_string())
                .or_default()
                .record_command_declaration();
        }
        if let Some(id) = permission_profile_id {
            scan.permission_profile_signals
                .entry(id.to_string())
                .or_default()
                .record_command_declaration();
        }
    }
    if let Some(error_code) = classification.error_code.as_ref() {
        scan.errors.push(format!(
            "{source_document}:{source_path}: {error_code}: {}",
            compact_value(raw)
        ));
    }
    scan.declarations.push(DirectCommandDeclaration {
        source_document: source_document.to_string(),
        source_path,
        declaration_kind: declaration_kind.to_string(),
        tokenization_mode: "shell_words_scaffold".to_string(),
        raw_value: raw.to_string(),
        argv_tokens: classification.argv_tokens,
        matched_xcode_tool: Some(matched_xcode_tool),
        policy_decision: if classification.error_code.is_some() {
            DirectCommandPolicyDecision::HardFail
        } else {
            DirectCommandPolicyDecision::Allow
        },
        contributes_to_xcode_shim_injection_signal: classification
            .contributes_to_xcode_shim_injection_signal,
        warning_or_error_code: classification.error_code,
    });
}

#[derive(Debug, Clone)]
struct CommandClassification {
    argv_tokens: Vec<String>,
    matched_xcode_tool: Option<String>,
    contributes_to_xcode_shim_injection_signal: bool,
    error_code: Option<String>,
}

fn classify_command(raw: &str) -> CommandClassification {
    let argv_tokens = tokenize_shell_words(raw);
    let matched_xcode_tool = if is_canonical_gate_invocation(&argv_tokens) {
        Some("chainworks-test-gate".to_string())
    } else {
        matched_xcode_tool_from_tokens(&argv_tokens).or_else(|| matched_xcode_tool(raw))
    };
    let contributes_to_xcode_shim_injection_signal = matches!(
        matched_xcode_tool.as_deref(),
        Some("xcodebuild" | "simctl" | "xcrun" | "chainworks-test-gate")
    );
    let error_code = hard_fail_code(raw, &argv_tokens);
    CommandClassification {
        argv_tokens,
        matched_xcode_tool,
        contributes_to_xcode_shim_injection_signal,
        error_code,
    }
}

fn is_canonical_gate_invocation(argv: &[String]) -> bool {
    let script = match argv.first().map(String::as_str) {
        Some("bash" | "/bin/bash") => argv.get(1).map(String::as_str),
        command => command,
    };
    matches!(
        script,
        Some("./scripts/test-gate.sh" | "scripts/test-gate.sh")
    )
}

fn hard_fail_code(raw: &str, argv_tokens: &[String]) -> Option<String> {
    let code = if ["/usr/bin/xcrun", "/usr/bin/xcodebuild", "/usr/bin/simctl"]
        .iter()
        .any(|p| raw.contains(p))
    {
        "p051_absolute_xcode_tool_path"
    } else if raw.contains("/Applications/Xcode") && raw.contains("/Contents/Developer/") {
        "p051_absolute_xcode_developer_path"
    } else if raw.contains("DEVELOPER_DIR=")
        && (contains_word(raw, "xcodebuild") || contains_word(raw, "simctl"))
    {
        "p051_developer_dir_direct_xcode_command"
    } else if is_xcrun_find_guarded_tool(argv_tokens) {
        "p051_xcrun_find_guarded_tool"
    } else if has_unknown_xcrun_flag(argv_tokens) {
        "p051_xcrun_unknown_flag"
    } else if argv_tokens
        .iter()
        .any(|t| basename(t).as_deref() == Some("mcpbridge"))
    {
        "p051_direct_mcpbridge_command"
    } else {
        return None;
    };
    Some(code.to_string())
}

fn is_xcrun(argv_tokens: &[String]) -> bool {
    argv_tokens
        .first()
        .and_then(|t| basename(t))
        .is_some_and(|tool| tool == "xcrun")
}

fn has_unknown_xcrun_flag(argv_tokens: &[String]) -> bool {
    if !is_xcrun(argv_tokens) {
        return false;
    }
    let mut idx = 1;
    while idx < argv_tokens.len() {
        let token = argv_tokens[idx].as_str();
        if matches!(token, "--" | "--find" | "-f" | "--run" | "-r") || !token.starts_with('-') {
            return false;
        }
        if matches!(token, "--sdk" | "-sdk" | "--toolchain" | "-toolchain") {
            idx += 2;
        } else if token.starts_with("--sdk=")
            || token.starts_with("--toolchain=")
            || token.starts_with("--show-sdk-")
            || matches!(
                token,
                "-l" | "--log"
                    | "--verbose"
                    | "--no-cache"
                    | "--kill-cache"
                    | "--help"
                    | "-h"
                    | "--version"
            )
        {
            idx += 1;
        } else {
            return true;
        }
    }
    false
}

fn is_xcrun_find_guarded_tool(argv_tokens: &[String]) -> bool {
    is_xcrun(argv_tokens)
        && argv_tokens.windows(2).any(|pair| {
            matches!(pair[0].as_str(), "--find" | "-f")
                && matches!(
                    basename(&pair[1]).as_deref(),
                    Some("xcodebuild" | "simctl" | "mcpbridge")
                )
        })
}

fn matched_xcode_tool(raw: &str) -> Option<String> {
    ["mcpbridge", "xcodebuild", "simctl", "xcrun"]
        .into_iter()
        .find(|tool| contains_word(raw, tool))
        .map(str::to_string)
}

fn matched_xcode_tool_from_tokens(argv_tokens: &[String]) -> Option<String> {
    argv_tokens.iter().find_map(|token| {
        let base = basename(token)?;
        matches!(
            base.as_str(),
            "xcodebuild" | "simctl" | "mcpbridge" | "xcrun"
        )
        .then_some(base)
    })
}

fn mentions_xcode_tool_or_path(raw: &str) -> bool {
    matched_xcode_tool(raw).is_some()
        || is_canonical_gate_invocation(&tokenize_shell_words(raw))
        || raw.contains("/Applications/Xcode")
        || raw.contains("/Contents/Developer/")
        || raw.contains("DEVELOPER_DIR=")
}

fn is_command_like_path(source_path: &str) -> bool {
    let lower = source_path.to_ascii_lowercase();
    [
        ".command",
        ".commands",
        ".cmd",
        ".argv",
        ".args",
        ".shell.",
        ".required_tools",
        ".allowed_commands",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

fn collect_yaml_strings(
    value: &serde_yaml::Value,
    source_path: String,
    strings: &mut BTreeMap<String, String>,
) {
    match value {
        serde_yaml::Value::String(s) => {
            strings.insert(source_path, s.clone());
        }
        serde_yaml::Value::Sequence(items) => {
            for (idx, item) in items.iter().enumerate() {
                collect_yaml_strings(item, format!("{source_path}[{idx}]"), strings);
            }
        }
        serde_yaml::Value::Mapping(map) => {
            for (k, v) in map {
                let key = k
                    .as_str()
                    .map(str::to_string)
                    .unwrap_or_else(|| format!("{k:?}"));
                collect_yaml_strings(v, format!("{source_path}.{key}"), strings);
            }
        }
        serde_yaml::Value::Tagged(t) => collect_yaml_strings(&t.value, source_path, strings),
        serde_yaml::Value::Null | serde_yaml::Value::Bool(_) | serde_yaml::Value::Number(_) => {}
    }
}

fn mapping_get<'a>(value: &'a serde_yaml::Value, key: &str) -> Option<&'a serde_yaml::Value> {
    value
        .as_mapping()?
        .get(serde_yaml::Value::String(key.to_string()))
}

fn tokenize_shell_words(raw: &str) -> Vec<String> {
    let (mut tokens, mut current, mut quote, mut escaped) =
        (Vec::new(), String::new(), None, false);
    for ch in raw.chars() {
        if escaped {
            current.push(ch);
            escaped = false;
        } else if ch == '\\' {
            escaped = true;
        } else {
            match quote {
                Some(active) if ch == active => quote = None,
                Some(_) => current.push(ch),
                None if ch == '\'' || ch == '"' => quote = Some(ch),
                None if ch.is_whitespace() => {
                    if !current.is_empty() {
                        tokens.push(std::mem::take(&mut current));
                    }
                }
                None => current.push(ch),
            }
        }
    }
    if !current.is_empty() {
        tokens.push(current);
    }
    tokens
}

fn basename(token: &str) -> Option<String> {
    let token = token.trim_matches('"').trim_matches('\'');
    let token = token.split('=').next_back().unwrap_or(token);
    let base = token.rsplit('/').next().unwrap_or(token);
    (!base.is_empty()).then_some(base.to_string())
}

fn contains_word(raw: &str, needle: &str) -> bool {
    let is_ident = |ch: char| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-');
    raw.match_indices(needle).any(|(idx, _)| {
        !raw[..idx].chars().next_back().is_some_and(is_ident)
            && !raw[idx + needle.len()..]
                .chars()
                .next()
                .is_some_and(is_ident)
    })
}

fn compact_value(raw: &str) -> String {
    let compact = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if compact.len() <= 160 {
        compact
    } else {
        format!("{}...", &compact[..160])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonical_test_gate_declarations_signal_shim_injection_without_granting_authority() {
        for cmd in [
            "./scripts/test-gate.sh build",
            "scripts/test-gate.sh fast",
            "bash ./scripts/test-gate.sh guardrails",
            "/bin/bash scripts/test-gate.sh list",
        ] {
            let c = classify_command(cmd);
            assert_eq!(
                c.matched_xcode_tool.as_deref(),
                Some("chainworks-test-gate"),
                "{cmd}"
            );
            assert!(
                c.contributes_to_xcode_shim_injection_signal && c.error_code.is_none(),
                "{cmd}"
            );
        }
        for cmd in [
            "echo ./scripts/test-gate.sh build",
            "cat scripts/test-gate.sh",
            "other/test-gate.sh build",
            "scripts/test-gate.sh.bak build",
            "printf 'scripts/test-gate.sh build'",
        ] {
            assert!(
                !classify_command(cmd).contributes_to_xcode_shim_injection_signal,
                "{cmd}"
            );
        }
    }

    #[test]
    fn classifies_path_based_xcodebuild_as_shimmed_command() {
        let c = classify_command(
            r#"xcodebuild -project "Chainworks Forge.xcodeproj" -scheme "Chainworks Forge" build"#,
        );
        assert_eq!(c.matched_xcode_tool.as_deref(), Some("xcodebuild"));
        assert!(c.contributes_to_xcode_shim_injection_signal && c.error_code.is_none());
        assert!(c
            .argv_tokens
            .contains(&"Chainworks Forge.xcodeproj".to_string()));
    }

    #[test]
    fn rejects_absolute_xcrun_and_direct_mcpbridge() {
        for (cmd, expected) in [
            (
                "/usr/bin/xcrun simctl list",
                "p051_absolute_xcode_tool_path",
            ),
            (
                "/usr/bin/simctl list devices",
                "p051_absolute_xcode_tool_path",
            ),
            ("xcrun mcpbridge", "p051_direct_mcpbridge_command"),
        ] {
            assert_eq!(
                classify_command(cmd).error_code.as_deref(),
                Some(expected),
                "{cmd}"
            );
        }
    }

    #[test]
    fn rejects_xcrun_find_for_guarded_tools() {
        for cmd in [
            "xcrun --find xcodebuild",
            "xcrun -f simctl",
            "xcrun --find /usr/local/bin/mcpbridge",
        ] {
            assert_eq!(
                classify_command(cmd).error_code.as_deref(),
                Some("p051_xcrun_find_guarded_tool"),
                "{cmd}"
            );
        }
        assert!(
            classify_command("xcrun --show-sdk-path --sdk iphonesimulator")
                .error_code
                .is_none()
        );
    }

    #[test]
    fn rejects_unknown_xcrun_flags() {
        for cmd in [
            "xcrun --diagnose simctl list devices",
            "xcrun --sdk iphonesimulator --unknown simctl list devices",
            "xcrun -unknown xcodebuild -version",
        ] {
            assert_eq!(
                classify_command(cmd).error_code.as_deref(),
                Some("p051_xcrun_unknown_flag"),
                "{cmd}"
            );
        }
    }

    #[test]
    fn allows_known_xcrun_run_find_and_show_modes() {
        for cmd in [
            "xcrun --sdk iphonesimulator simctl list devices --json",
            "xcrun --toolchain default --run swift --version",
            "xcrun --show-sdk-version --sdk=iphoneos",
            "xcrun --show-sdk-platform-path --sdk iphoneos",
            "xcrun --verbose --log simctl list devices",
            "xcrun --no-cache --kill-cache xcodebuild -version",
            "xcrun -l swift --version",
            "xcrun --help",
            "xcrun -h",
            "xcrun --version",
        ] {
            let c = classify_command(cmd);
            assert!(c.error_code.is_none(), "{cmd}: {:?}", c.error_code);
        }
    }
}
