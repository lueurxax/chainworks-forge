//! Controlled supplier proof of the real ACP launch, configuration and
//! versioned input/output boundary. No live model or workflow route is claimed.
#![cfg(unix)]

use std::{env, fs, os::unix::fs::PermissionsExt, path::PathBuf, process::Command, time::Duration};

use acp::{
    adapters::{
        antigravity::AntigravityAdapter, claude::ClaudeAgentAdapter, codex::CodexAdapter,
        AcpAdapter,
    },
    input_context::{bind_request_manifest, InputManifest, WorkflowInput},
    DiscoveredArtifactSourceKind, ExecutionRequest,
};
use anyhow::{ensure, Context, Result};
use domain::{
    agent::AgentStatus,
    ids::{AgentExecutionId, RunId, StageExecutionId},
    provider::ProviderFamily,
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

// Echo observations over ACP. The supplier cannot consult the catalog or
// an expected answer and never needs an intermediate record or result file.
const SUPPLIER: &str = r#"#!/usr/bin/python3 -I
import json, sys

def send(obj):
    print(json.dumps(dict(jsonrpc="2.0", **obj)), flush=True)

session = "p117-controlled"
configs = []
for line in sys.stdin:
    msg = json.loads(line)
    method, params = msg["method"], msg.get("params", {})
    if method == "initialize":
        result = {"protocolVersion": 1}
    elif method == "session/new":
        # Antigravity applies its model after session creation via ACP.
        if sys.argv[1:] == ["acp"]:
            assert "model" not in params and "mode" not in params
            model = None
        else:
            model = params["model"]
        result = {"sessionId":session}
    elif method == "session/set_mode":
        result = {}
    elif method == "session/set_config_option":
        configs.append([params["configId"], params["value"]])
        if params["configId"] == "model" and model is None:
            model = params["value"]
        result = {}
    elif method == "session/prompt":
        instruction, block = params["prompt"]
        record = json.loads(block["text"])["forge_workflow_input"]
        if record['content'].startswith('refuse/'):
            send({"id":msg["id"],"error":{"code":-32603,"message":record["content"]}})
            continue
        observed = {"model":model, "configs":configs, "record":record, "argv":sys.argv[1:]}
        body = json.dumps({"CHAINWORKS_OUTPUT":{"profile_probe":observed}})
        send({"method":"session/update","params":{"sessionId":session,"update":{
            "sessionUpdate":"agent_message_chunk","content":{"type":"text","text":body}}}})
        result = {"sessionId":session, "stopReason":"end_turn"}
    elif method == "session/close":
        break
    else:
        raise ValueError(method)
    send({"id":msg["id"],"result":result})
"#;

#[tokio::test]
async fn p117_all_shipped_profiles_exchange_versioned_records_through_real_adapters() -> Result<()>
{
    const CASE: &str = "p117_all_shipped_profiles_exchange_versioned_records_through_real_adapters";
    const CHILD: &str = "P117_CONTROLLED_ACP_ROOT";
    let Some(root) = env::var_os(CHILD).map(PathBuf::from) else {
        // Isolate HOME and all provider settings in a fresh test process before
        // any adapter runs. In particular Codex must have no user home to copy.
        let tmp = tempfile::tempdir()?;
        let root = tmp.path().canonicalize()?;
        let script = root.join("supplier.py");
        fs::write(&script, SUPPLIER)?;
        fs::set_permissions(&script, fs::Permissions::from_mode(0o700))?;
        let output = Command::new(env::current_exe()?)
            .args(["--exact", CASE, "--nocapture"])
            .env_clear()
            .env(CHILD, &root)
            .env("HOME", &root)
            .env("TMPDIR", &root)
            .env("PATH", "/usr/bin:/bin")
            .env("CODEX_HOME", root.join("empty-codex"))
            .env("CHAINWORKS_TOOLCHAIN_HOME", root.join("toolchains"))
            .env("CHAINWORKS_SESSION_STORE_ROOT", root.join("store"))
            .env("CHAINWORKS_CLAUDE_SESSION_STORE_ROOT", root.join("claude"))
            .env("CHAINWORKS_CLAUDE_ACP_BINARY", &script)
            .env("CHAINWORKS_CODEX_ACP_BINARY", &script)
            .env("CHAINWORKS_ANTIGRAVITY_ACP_BINARY", &script)
            .output()?;
        let log = String::from_utf8_lossy(&output.stdout);
        ensure!(
            output.status.success() && log.contains("P117 adapter matrix completed"),
            "{log}\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
        for line in log.lines().filter(|line| line.starts_with("P117 ")) {
            println!("{line}");
        }
        return Ok(());
    };

    let supplier = root.join("supplier.py");
    ensure!(fs::read_to_string(&supplier)? == SUPPLIER);
    ensure!(env::var_os("CODEX_HOME").map(PathBuf::from) == Some(root.join("empty-codex")));
    let examples = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../examples");
    let plan = workflow::compiler::compile_for_new_run_v1(
        examples
            .join("workflows/full-mvp-live.yaml")
            .to_str()
            .unwrap(),
        examples.join("agents/agents.yaml").to_str().unwrap(),
    )?
    .into_plan();
    ensure!(plan.versioned_outputs);
    let catalog: Value = serde_json::from_str(&plan.catalog_snapshot_json)?;
    let profiles = catalog["backend_profiles"]
        .as_object()
        .context("missing profiles")?;
    ensure!(!profiles.is_empty());
    for (index, (id, settings)) in profiles.iter().enumerate() {
        let family =
            ProviderFamily::resolve(settings["provider"].as_str().context("missing provider")?)?;
        let adapter: Box<dyn AcpAdapter> = match family {
            ProviderFamily::Claude => Box::new(ClaudeAgentAdapter::new()),
            ProviderFamily::Codex => Box::new(CodexAdapter::new()),
            ProviderFamily::Antigravity => Box::new(AntigravityAdapter::new()),
            _ => anyhow::bail!("no controlled adapter trial for {id}"),
        };
        ensure!(
            adapter.source_executable() == supplier.to_str(),
            "uncontrolled executable for {id}"
        );
        ensure!(adapter.provider_name() == family.as_str());
        let workspace = tempfile::tempdir_in(&root)?;
        let run = RunId::new();
        let mut request: ExecutionRequest = serde_json::from_value(json!({
            "run_id":run, "agent_execution_id":AgentExecutionId::new(),
            "stage_execution_id":StageExecutionId::new(), "stage_id":"profile_probe",
            "agent_id":"matrix_agent", "workspace_root":workspace.path(),
            "provider":family, "model":settings["model"], "effort":settings["effort"],
            "prompt":"Return one profile_probe result through CHAINWORKS_OUTPUT."
        }))?;
        let content = format!("profile/{id}/real_adapter");
        let input = WorkflowInput {
            name: "idea_brief".into(),
            generation: index as i64 + 1,
            sha256: format!("{:x}", Sha256::digest(&content)),
            content,
        };
        // A refusal must survive the real handshake. A fresh call on the same
        // run must recover without carrying a terminal result from the refused one.
        let mut rejected = request.clone();
        let refused = AgentExecutionId::new();
        rejected.agent_execution_id = Some(refused);
        let challenge = format!("refuse/{id}/{run}");
        let failure = WorkflowInput {
            content: challenge.clone(),
            sha256: format!("{:x}", Sha256::digest(&challenge)),
            ..input.clone()
        };
        rejected.input_manifest = Some(InputManifest::from_workflow_records(run, vec![failure]));
        bind_request_manifest(&mut rejected)?;
        let rejection = tokio::time::timeout(Duration::from_secs(15), adapter.execute(rejected))
            .await
            .with_context(|| format!("adapter refusal timeout for {id}"))??;
        ensure!(
            rejection.status == AgentStatus::Failed
                && rejection.discovered_artifacts.is_empty()
                && rejection.artifact_paths.is_empty()
                && rejection
                    .transcript_text
                    .as_deref()
                    .is_some_and(|t| t.contains(&challenge)),
            "missing supplier refusal or unexpected publication for {id}"
        );
        let failure_receipt = rejection
            .runtime_receipt
            .context("missing failure receipt")?;
        ensure!(failure_receipt.provider == family.as_str());
        let approved = request.agent_execution_id.context("missing execution id")?;
        ensure!(approved != refused);
        request.input_manifest = Some(InputManifest::from_workflow_records(
            run,
            vec![input.clone()],
        ));
        bind_request_manifest(&mut request)?;
        let result = tokio::time::timeout(Duration::from_secs(15), adapter.execute(request))
            .await
            .with_context(|| format!("adapter timeout for {id}"))?
            .with_context(|| format!("adapter execution for {id}"))?;
        ensure!(
            result.status == AgentStatus::Completed && result.discovered_artifacts.len() == 1,
            "{id} missing result"
        );
        let artifact = &result.discovered_artifacts[0];
        ensure!(
            artifact.name == "profile_probe"
                && artifact.source_path.is_none()
                && artifact.source_kind == DiscoveredArtifactSourceKind::ChainworksOutput
        );
        let observed: Value = serde_json::from_slice(&artifact.content)?;
        assert_eq!(observed["record"], json!(input), "{id}");
        assert_eq!(observed["model"], settings["model"], "{id}");
        let configs = match family {
            ProviderFamily::Codex => json!([["reasoning_effort", settings["effort"]]]),
            ProviderFamily::Claude => json!([["model", settings["model"]]]),
            ProviderFamily::Antigravity => {
                let mut options = vec![json!(["model", settings["model"]])];
                if let Some(effort) = settings["effort"].as_str() {
                    options.push(json!(["thought_level", effort]));
                }
                Value::Array(options)
            }
            _ => json!([]),
        };
        assert_eq!(observed["configs"], configs, "{id}");
        let args = if family == ProviderFamily::Antigravity {
            json!(["acp"])
        } else {
            json!([])
        };
        assert_eq!(observed["argv"], args, "{id}");
        let receipt = result
            .runtime_receipt
            .context("missing adapter runtime receipt")?;
        ensure!(
            receipt.provider == family.as_str()
                && receipt.handshake.terminal_response_at_ms.is_some()
        );
        println!(
            "P117 adapter {}",
            json!({"trial":input.content,"adapter":family,"observed":observed,
                "run_id":run, "refused":refused, "recovered":approved,
                "refusal_sha256":format!("{:x}", Sha256::digest(&challenge)),
                "catalog_snapshot_sha256":plan.catalog_snapshot_hash})
        );
    }
    println!(
        "P117 adapter matrix completed profiles={} catalog={}",
        profiles.len(),
        plan.catalog_snapshot_hash
    );
    Ok(())
}
