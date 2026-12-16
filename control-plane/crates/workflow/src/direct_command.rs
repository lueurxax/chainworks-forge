//! P051 direct-command declaration scanner.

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
        if let Some(p) = permission_profile.and_then(|id| self.permission_profile_signals.get(id)) {
            signals.merge(p);
        }
        if let Some(a) = self.agent_signals.get(agent_id) {
            signals.merge(a);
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
    fn merge(&mut self, other: &Self) {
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
        for (sid, state) in states {
            if let (Some(sid), Some(owner)) = (
                sid.as_str(),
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
            doc.into(),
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
    for (path, raw) in strings {
        if (skip_typed_agent_fields && path.contains(".required_tools"))
            || !is_command_like_path(&path)
            || !mentions_xcode_tool_or_path(&raw)
        {
            continue;
        }
        record_command(
            scan,
            agent_id,
            None,
            source_document,
            path,
            declaration_kind,
            &raw,
        );
    }
}

fn scan_workflow_run_blocks(workflow: &definition::WorkflowFile, scan: &mut DirectCommandScan) {
    for (sid, state) in &workflow.states {
        for (block, run) in [
            ("run", state.run.as_ref()),
            ("run_after_approval", state.run_after_approval.as_ref()),
        ] {
            let Some(run) = run else { continue };
            for (coll, tasks) in [
                ("sequence", run.sequence.as_deref()),
                ("parallel", run.parallel.as_deref()),
                ("then", run.then.as_deref()),
            ] {
                for (i, t) in tasks.unwrap_or_default().iter().enumerate() {
                    record_command(
                        scan,
                        Some(&t.agent),
                        None,
                        "workflow",
                        format!("states.{sid}.{block}.{coll}[{i}].task"),
                        "workflow_task",
                        &t.task,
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
    let Some(map) = catalog
        .permission_profiles
        .as_ref()
        .and_then(|v| v.as_mapping())
    else {
        return;
    };
    for (pid, pval) in map {
        let Some(pid) = pid.as_str() else { continue };
        let Some(allow) = mapping_get(pval, "shell")
            .and_then(|s| mapping_get(s, "allow"))
            .and_then(|v| v.as_sequence())
        else {
            continue;
        };
        for (i, raw) in allow
            .iter()
            .enumerate()
            .filter_map(|(i, v)| v.as_str().map(|s| (i, s)))
        {
            record_command(
                scan,
                None,
                Some(pid),
                "catalog",
                format!("permission_profiles.{pid}.shell.allow[{i}]"),
                "shell_allowlist",
                raw,
            );
        }
    }
}

fn scan_agent_required_tools(catalog: &catalog::AgentCatalogFile, scan: &mut DirectCommandScan) {
    for agent in catalog.agents.as_deref().unwrap_or_default() {
        for (i, cmd) in agent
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
                format!("agents.{}.required_tools[{i}]", agent.id),
                "required_tool",
                cmd,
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
            let sig = scan.agent_signals.entry(agent.id.clone()).or_default();
            sig.xcode_prompt_lint_warnings.push(format!(
                "p051_prompt_mentions_xcode_command:{field}:{}",
                compact_value(raw)
            ));
            sig.xcode_prompt_lint_warnings.sort();
            sig.xcode_prompt_lint_warnings.dedup();
            scan.declarations.push(DirectCommandDeclaration {
                source_document: "catalog".into(),
                source_path: format!("agents.{}.{field}", agent.id),
                declaration_kind: "prompt_text".into(),
                tokenization_mode: "plain_text".into(),
                raw_value: raw.into(),
                argv_tokens: Vec::new(),
                matched_xcode_tool: matched_xcode_tool(raw),
                policy_decision: DirectCommandPolicyDecision::SoftWarning,
                contributes_to_xcode_shim_injection_signal: false,
                warning_or_error_code: Some("p051_prompt_mentions_xcode_command".into()),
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
    let c = classify_command(raw);
    let Some(matched) = c.matched_xcode_tool else {
        return;
    };
    if c.contributes_to_xcode_shim_injection_signal {
        if let Some(id) = agent_id {
            scan.agent_signals
                .entry(id.into())
                .or_default()
                .record_command_declaration();
        }
        if let Some(id) = permission_profile_id {
            scan.permission_profile_signals
                .entry(id.into())
                .or_default()
                .record_command_declaration();
        }
    }
    if let Some(code) = c.error_code.as_ref() {
        scan.errors.push(format!(
            "{source_document}:{source_path}: {code}: {}",
            compact_value(raw)
        ));
    }
    scan.declarations.push(DirectCommandDeclaration {
        source_document: source_document.into(),
        source_path,
        declaration_kind: declaration_kind.into(),
        tokenization_mode: "shell_words_scaffold".into(),
        raw_value: raw.into(),
        argv_tokens: c.argv_tokens,
        matched_xcode_tool: Some(matched),
        policy_decision: if c.error_code.is_some() {
            DirectCommandPolicyDecision::HardFail
        } else {
            DirectCommandPolicyDecision::Allow
        },
        contributes_to_xcode_shim_injection_signal: c.contributes_to_xcode_shim_injection_signal,
        warning_or_error_code: c.error_code,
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
        Some("chainworks-test-gate".into())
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
        cmd => cmd,
    };
    matches!(
        script,
        Some("./scripts/test-gate.sh" | "scripts/test-gate.sh")
    )
}

fn hard_fail_code(raw: &str, argv: &[String]) -> Option<String> {
    let code = if ["/usr/bin/xcrun", "/usr/bin/xcodebuild", "/usr/bin/simctl"]
        .into_iter()
        .any(|p| raw.contains(p))
    {
        "p051_absolute_xcode_tool_path"
    } else if raw.contains("/Applications/Xcode") && raw.contains("/Contents/Developer/") {
        "p051_absolute_xcode_developer_path"
    } else if raw.contains("DEVELOPER_DIR=")
        && (contains_word(raw, "xcodebuild") || contains_word(raw, "simctl"))
    {
        "p051_developer_dir_direct_xcode_command"
    } else if is_xcrun_find_guarded_tool(argv) {
        "p051_xcrun_find_guarded_tool"
    } else if has_unknown_xcrun_flag(argv) {
        "p051_xcrun_unknown_flag"
    } else if argv
        .iter()
        .any(|t| basename(t).as_deref() == Some("mcpbridge"))
    {
        "p051_direct_mcpbridge_command"
    } else {
        return None;
    };
    Some(code.into())
}

fn is_xcrun(argv: &[String]) -> bool {
    argv.first()
        .and_then(|t| basename(t))
        .is_some_and(|t| t == "xcrun")
}

fn has_unknown_xcrun_flag(argv: &[String]) -> bool {
    if !is_xcrun(argv) {
        return false;
    }
    let mut idx = 1;
    while idx < argv.len() {
        let tok = argv[idx].as_str();
        if matches!(tok, "--" | "--find" | "-f" | "--run" | "-r") || !tok.starts_with('-') {
            return false;
        }
        if matches!(tok, "--sdk" | "-sdk" | "--toolchain" | "-toolchain") {
            idx += 2;
        } else if tok.starts_with("--sdk=")
            || tok.starts_with("--toolchain=")
            || tok.starts_with("--show-sdk-")
            || matches!(
                tok,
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

fn is_xcrun_find_guarded_tool(argv: &[String]) -> bool {
    is_xcrun(argv)
        && argv.windows(2).any(|p| {
            matches!(p[0].as_str(), "--find" | "-f")
                && matches!(
                    basename(&p[1]).as_deref(),
                    Some("xcodebuild" | "simctl" | "mcpbridge")
                )
        })
}

fn matched_xcode_tool(raw: &str) -> Option<String> {
    ["mcpbridge", "xcodebuild", "simctl", "xcrun"]
        .into_iter()
        .find(|t| contains_word(raw, t))
        .map(str::to_string)
}

fn matched_xcode_tool_from_tokens(argv: &[String]) -> Option<String> {
    argv.iter().find_map(|tok| {
        let base = basename(tok)?;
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

fn is_command_like_path(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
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
    .into_iter()
    .any(|n| lower.contains(n))
}

fn collect_yaml_strings(
    value: &serde_yaml::Value,
    path: String,
    strings: &mut BTreeMap<String, String>,
) {
    match value {
        serde_yaml::Value::String(s) => {
            strings.insert(path, s.clone());
        }
        serde_yaml::Value::Sequence(items) => {
            for (i, item) in items.iter().enumerate() {
                collect_yaml_strings(item, format!("{path}[{i}]"), strings);
            }
        }
        serde_yaml::Value::Mapping(map) => {
            for (k, v) in map {
                let key = k
                    .as_str()
                    .map(str::to_string)
                    .unwrap_or_else(|| format!("{k:?}"));
                collect_yaml_strings(v, format!("{path}.{key}"), strings);
            }
        }
        serde_yaml::Value::Tagged(t) => collect_yaml_strings(&t.value, path, strings),
        serde_yaml::Value::Null | serde_yaml::Value::Bool(_) | serde_yaml::Value::Number(_) => {}
    }
}

fn mapping_get<'a>(value: &'a serde_yaml::Value, key: &str) -> Option<&'a serde_yaml::Value> {
    value
        .as_mapping()?
        .get(serde_yaml::Value::String(key.into()))
}

fn tokenize_shell_words(raw: &str) -> Vec<String> {
    let (mut tokens, mut cur, mut quote, mut escaped) = (Vec::new(), String::new(), None, false);
    for ch in raw.chars() {
        if escaped {
            cur.push(ch);
            escaped = false;
        } else if ch == '\\' {
            escaped = true;
        } else {
            match quote {
                Some(active) if ch == active => quote = None,
                Some(_) => cur.push(ch),
                None if ch == '\'' || ch == '"' => quote = Some(ch),
                None if ch.is_whitespace() => {
                    if !cur.is_empty() {
                        tokens.push(std::mem::take(&mut cur));
                    }
                }
                None => cur.push(ch),
            }
        }
    }
    if !cur.is_empty() {
        tokens.push(cur);
    }
    tokens
}

fn basename(token: &str) -> Option<String> {
    let tok = token.trim_matches(['"', '\'']);
    let tok = tok.split('=').next_back().unwrap_or(tok);
    let base = tok.rsplit('/').next().unwrap_or(tok);
    (!base.is_empty()).then(|| base.to_string())
}

fn contains_word(raw: &str, needle: &str) -> bool {
    let is_ident = |ch: char| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-');
    raw.match_indices(needle).any(|(i, _)| {
        !raw[..i].chars().next_back().is_some_and(is_ident)
            && !raw[i + needle.len()..].chars().next().is_some_and(is_ident)
    })
}

fn compact_value(raw: &str) -> String {
    let s = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if s.len() <= 160 {
        s
    } else {
        format!("{}...", &s[..160])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_err_code(cmds: &[&str], expected: &str) {
        for &cmd in cmds {
            assert_eq!(
                classify_command(cmd).error_code.as_deref(),
                Some(expected),
                "{cmd}"
            );
        }
    }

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
        assert_err_code(
            &["/usr/bin/xcrun simctl list", "/usr/bin/simctl list devices"],
            "p051_absolute_xcode_tool_path",
        );
        assert_err_code(&["xcrun mcpbridge"], "p051_direct_mcpbridge_command");
    }

    #[test]
    fn rejects_xcrun_find_for_guarded_tools() {
        assert_err_code(
            &[
                "xcrun --find xcodebuild",
                "xcrun -f simctl",
                "xcrun --find /usr/local/bin/mcpbridge",
            ],
            "p051_xcrun_find_guarded_tool",
        );
        assert!(
            classify_command("xcrun --show-sdk-path --sdk iphonesimulator")
                .error_code
                .is_none()
        );
    }

    #[test]
    fn rejects_unknown_xcrun_flags() {
        assert_err_code(
            &[
                "xcrun --diagnose simctl list devices",
                "xcrun --sdk iphonesimulator --unknown simctl list devices",
                "xcrun -unknown xcodebuild -version",
            ],
            "p051_xcrun_unknown_flag",
        );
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
