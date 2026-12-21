//! P115's confined, deterministic ACP load peer. Test input only, never linked
//! into the daemon. The Python relay owns bootstrap and verifies every ACK,
//! stage receipt, payload hash, attempt identity and repeat independently.
use anyhow::{bail, ensure, Context, Result};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdout, Command, Stdio};
use std::time::{Duration, Instant};
use std::{env, fs, thread};

fn hash(bytes: impl AsRef<[u8]>) -> String {
    format!("{:x}", Sha256::digest(bytes.as_ref()))
}

fn now() -> Result<f64> {
    let mut stamp = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    #[cfg(target_os = "macos")]
    let clock = libc::CLOCK_UPTIME_RAW;
    #[cfg(not(target_os = "macos"))]
    let clock = libc::CLOCK_MONOTONIC;
    ensure!(
        unsafe { libc::clock_gettime(clock, &mut stamp) } == 0,
        "missing uptime"
    );
    Ok(stamp.tv_sec as f64 + (stamp.tv_nsec as f64) / 1e9)
}

fn send(mut out: impl Write, mut packet: Value) -> Result<()> {
    packet["jsonrpc"] = json!("2.0");
    serde_json::to_writer(&mut out, &packet)?;
    out.write_all(b"\n")?;
    out.flush()?;
    Ok(())
}

fn wait(session: &str, seconds: u64, mut done: impl FnMut() -> Result<bool>) -> Result<()> {
    let end = Instant::now() + Duration::from_secs(seconds);
    let mut beat = Instant::now();
    while !done()? {
        ensure!(
            Instant::now() < end && unsafe { libc::getppid() } != 1,
            "interlock expired"
        );
        if beat.elapsed() >= Duration::from_millis(500) {
            send(
                io::stdout(),
                json!({"method":"session/update","params":{
                "sessionId":session,"update":{"sessionUpdate":"agent_message_chunk",
                "content":{"type":"text","text":"fixture heartbeat\n"}}}}),
            )?;
            beat = Instant::now();
        }
        thread::sleep(Duration::from_millis(40));
    }
    Ok(())
}

struct Bridge {
    process: Child,
    replies: BufReader<ChildStdout>,
    ordinal: u32,
}

impl Drop for Bridge {
    fn drop(&mut self) {
        drop(self.process.stdin.take());
        let end = Instant::now() + Duration::from_secs(2);
        while Instant::now() < end {
            if let Ok(Some(_)) = self.process.try_wait() {
                return;
            }
            thread::sleep(Duration::from_millis(5));
        }
        let _ = self.process.kill();
        let _ = self.process.wait();
    }
}

impl Bridge {
    fn open(config: &Path) -> Result<Self> {
        let root = config
            .parent()
            .and_then(Path::parent)
            .context("config root")?;
        let mut process = Command::new(root.join("seal/bridge"))
            .args(["source-broker-stdio", "--config"])
            .arg(config)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        let replies = BufReader::new(process.stdout.take().context("missing bridge pipe")?);
        let mut client = Self {
            process,
            replies,
            ordinal: 0,
        };
        client.rpc(
            "initialize",
            json!({"protocolVersion":"2025-03-26","capabilities":{},
            "clientInfo":{"name":"native-fixture","version":"1"}}),
        )?;
        send(
            client.process.stdin.as_mut().context("missing input")?,
            json!({"method":"notifications/initialized"}),
        )?;
        Ok(client)
    }

    fn rpc(&mut self, method: &str, params: Value) -> Result<Value> {
        self.ordinal += 1;
        send(
            self.process.stdin.as_mut().context("missing input")?,
            json!({"id":self.ordinal,"method":method,"params":params}),
        )?;
        let mut bytes = vec![];
        const MAX: u64 = 2 * 1024 * 1024;
        let size = (&mut self.replies)
            .take(MAX + 1)
            .read_until(b'\n', &mut bytes)?;
        ensure!(
            size as u64 <= MAX && bytes.ends_with(b"\n"),
            "invalid reply size"
        );
        let reply: Value = serde_json::from_slice(&bytes)?;
        ensure!(
            reply["id"] == self.ordinal
                && reply["jsonrpc"] == "2.0"
                && reply.get("error").is_none()
                && reply.get("result").is_some(),
            "invalid RPC reply"
        );
        Ok(reply["result"].clone())
    }

    fn submit(&mut self, args: &Value) -> Result<Value> {
        let result = self.rpc(
            "tools/call",
            json!({"name":"workflow_outputs.submit","arguments":args}),
        )?;
        ensure!(
            result["isError"] != true && result["structuredContent"].is_object(),
            "submission failed"
        );
        Ok(result["structuredContent"].clone())
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Spec {
    #[serde(default)]
    hold: bool,
    #[serde(default)]
    repeat: bool,
    #[serde(default)]
    submit: bool,
    release_offset: Option<f64>,
    #[serde(default)]
    outputs: BTreeMap<String, String>,
}

#[derive(Deserialize)]
struct Peer {
    scope_id: String,
    label: String,
    provider: String,
    binding: Value,
    spec: Spec,
    payloads: BTreeMap<String, String>,
    #[serde(skip)]
    sequence: u32,
}

impl Peer {
    fn event(&mut self, kind: &str, fields: Value) -> Result<()> {
        self.sequence += 1;
        let b = &self.binding;
        let mut event = json!({"type":kind, "mode":"api", "pid":std::process::id(),
            "mono":now()?, "sequence":self.sequence, "scope_id":self.scope_id,
            "label":self.label, "provider":self.provider, "stage":b["stage_id"],
            "task":b["task_name"], "run_id":b["run_id"], "stage_execution_id":b["stage_execution_id"],
            "agent_execution_id":b["agent_execution_id"]});
        event
            .as_object_mut()
            .unwrap()
            .extend(fields.as_object().unwrap().clone());
        let bytes = serde_json::to_vec(&event)?;
        let name = format!("event-{}", self.sequence);
        let tmp = format!("{name}.partial");
        fs::write(&tmp, &bytes)?;
        fs::rename(tmp, format!("{name}.json"))?;
        let ack = format!("ack-{}", self.sequence);
        let end = Instant::now() + Duration::from_secs(15);
        loop {
            match fs::read_to_string(&ack) {
                Ok(data) => {
                    ensure!(data == hash(&bytes), "ACK mismatch");
                    return Ok(());
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound && Instant::now() < end => {
                    thread::sleep(Duration::from_millis(5))
                }
                Err(e) => return Err(e.into()),
            }
        }
    }

    fn verify_prompt(&self, prompt: &str) -> Result<()> {
        let mut lines = prompt
            .lines()
            .filter_map(|s| s.strip_prefix("Forge record binding: "));
        let binding: Value = serde_json::from_str(lines.next().context("binding absent")?)?;
        ensure!(lines.next().is_none(), "duplicate binding");
        for (field, value) in self.binding.as_object().context("bad binding")? {
            ensure!(binding.get(field) == Some(value), "prompt binding mismatch");
        }
        ensure!(
            self.binding["outputs"] == json!(self.spec.outputs.keys().collect::<Vec<_>>()),
            "unexpected output names"
        );
        ensure!(
            self.spec.hold
                && self.spec.outputs.is_empty()
                && !self.spec.submit
                && self.spec.release_offset.is_none()
                && !self.spec.repeat
                || !self.spec.hold
                    && self.spec.outputs.len() == 1
                    && self.spec.submit
                    && self.spec.release_offset.is_some(),
            "unsupported workload"
        );
        Ok(())
    }

    fn perform(&mut self, session: &str, prompt: &str, config: &Path) -> Result<()> {
        self.verify_prompt(prompt)?;
        self.event(
            "begin",
            json!({"file_outputs_declared":[], "versioned_inputs":[],
            "file_input_readback":{},"base":self.binding["expected_generation"],
            "declared_names":self.binding["outputs"], "prompt_sha256":hash(prompt)}),
        )?;
        if let Some(offset) = self.spec.release_offset {
            wait(session, 160, || Ok(Path::new("window-start").try_exists()?))?;
            let release = fs::read_to_string("window-start")?.trim().parse::<f64>()? + offset;
            wait(session, 160, || Ok(now()? >= release))?;
            let mut outputs = BTreeMap::new();
            for (name, digest) in &self.spec.outputs {
                let body = self.payloads.get(digest).context("missing payload")?;
                ensure!(hash(body) == *digest, "body mismatch");
                outputs.insert(name, body);
            }
            let b = &self.binding;
            let agent = b["agent_execution_id"].as_str().context("no agent")?;
            let args = json!({"run_id":b["run_id"], "stage_execution_id":b["stage_execution_id"],
                "agent_execution_id":agent,"expected_generation":b["expected_generation"],
                "idempotency_key":format!("fixture-{agent}"),"outputs":outputs});
            let mut bridge = Bridge::open(config)?;
            let receipt = bridge.submit(&args)?;
            let equal = if self.spec.repeat {
                Some(bridge.submit(&args)? == receipt)
            } else {
                None
            };
            self.event(
                "submit",
                json!({"expected_generation":b["expected_generation"],
                "stage_receipt":receipt,"duplicate_equal":equal,"hashes":self.spec.outputs}),
            )?;
        } else {
            wait(session, 1900, || Ok(Path::new("release-tail").is_file()))?;
        }
        self.event(
            "finish",
            json!({"hashes":self.spec.outputs,"written_files":[],"written_file_readback":{}}),
        )
    }
}

fn prompt(req: &Value, session: &str, config: &Path) -> Result<Value> {
    let parts = req["params"]["prompt"]
        .as_array()
        .context("missing prompt")?;
    let mut text = Vec::new();
    for part in parts {
        let value = part["text"].as_str().context("unexpected non-text part")?;
        if let Ok(doc) = serde_json::from_str::<Value>(value) {
            ensure!(
                doc.get("forge_workflow_input").is_none(),
                "unexpected versioned inputs"
            );
        }
        text.push(value);
    }
    let body = text.join("\n");
    for line in body.lines().filter(|line| line.starts_with("- \x60")) {
        if let Some((_, target)) = line.split_once(" -> \x60") {
            ensure!(
                target.starts_with("chainworks:"),
                "file output in API fixture"
            );
        }
    }
    let boot = Path::new("fixture-bootstrap.json");
    wait(session, 12, || Ok(boot.try_exists()?))?;
    let mut peer: Peer = serde_json::from_slice(&fs::read(boot)?)?;
    if let Err(error) = peer.perform(session, &body, config) {
        let _ = peer.event("fixture_error", json!({"error":"private fixture error"}));
        return Err(error);
    }
    Ok(json!({"stopReason":"end_turn","sessionId":session}))
}

fn main() -> Result<()> {
    if matches!(
        env::args().nth(1).as_deref(),
        Some("version" | "--version" | "-V")
    ) {
        println!("0.0.2-archive-fixture");
        return Ok(());
    }
    let config =
        PathBuf::from(env::var_os("CHAINWORKS_SOURCE_CONFIG").context("private scope required")?);
    let mut session = uuid::Uuid::new_v4().to_string();
    for line in io::stdin().lock().lines() {
        let req: Value = serde_json::from_str(&line?)?;
        let Some(id) = req.get("id") else {
            continue;
        };
        let method = req["method"].as_str().context("method")?;
        let result = match method {
            "initialize" => json!({"protocolVersion":1,"agentCapabilities":{"loadSession":true,
                "mcpCapabilities":{"http":true,"sse":true}},
                "agentInfo":{"name":"p117-private-archive-replay","version":"2"}}),
            "session/new" | "session/load" | "session/resume" => {
                if let Some(requested) = req["params"]["sessionId"].as_str() {
                    session = requested.to_owned();
                }
                json!({"sessionId":session})
            }
            "session/prompt" => prompt(&req, &session, &config)?,
            "session/close"
            | "session/set_mode"
            | "session/set_config_option"
            | "session/cancel" => json!({}),
            _ => bail!("unsupported ACP method"),
        };
        send(io::stdout(), json!({"id":id,"result":result}))?;
        if method == "session/close" {
            break;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exact_binding_and_body_shape_required() -> Result<()> {
        let binding = json!({"run_id":"run","outputs":["report"],"expected_generation":2});
        let mut peer: Peer = serde_json::from_value(json!({"binding":binding,"provider":"codex",
            "label":"test","scope_id":"s","payloads":{},
            "spec":{"outputs":{"report":"sha"},"submit":true,"release_offset":1.0}}))?;
        let line = format!("Forge record binding: {binding}");
        peer.verify_prompt(&line)?;
        for other in [
            line.replace("run\"", "other\""),
            line.replace("report", "artifact"),
            line.replace(":2", ":1"),
            format!("{line}\n{line}"),
        ] {
            assert!(peer.verify_prompt(&other).is_err());
        }
        peer.spec.hold = true;
        assert!(peer.verify_prompt(&line).is_err());
        Ok(())
    }
}
