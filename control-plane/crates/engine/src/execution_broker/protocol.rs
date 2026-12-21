use anyhow::{bail, ensure, Context, Result};
use domain::{ids::RunId, review_context::SourceReference};
use serde::Deserialize;
use serde_json::{json, value::RawValue, Value};
use std::{borrow::Cow, collections::BTreeMap};

pub(super) const SUBMIT: &str = "workflow_outputs.submit";
pub(super) const READ: &str = "workflow_inputs.read_exact";

const METADATA_LIMIT: usize = 8 * 1024;
const MAX_OUTPUTS: usize = 1024;

// Count structural tokens without allocating a collection or decoding string bodies.
// Limits also apply when an unsupported tool sends arguments ahead of its method.
pub(super) fn check_structure(bytes: &[u8], budget: usize) -> Result<()> {
    let (mut depth, mut tokens, mut string, mut escaped) = (0usize, 0usize, false, false);
    for &ch in bytes {
        if string {
            if escaped {
                escaped = false;
            } else if ch == b'\\' {
                escaped = true;
            } else if ch == b'"' {
                string = false;
            }
        } else {
            match ch {
                b'"' => {
                    string = true;
                }
                b'[' | b'{' => {
                    depth += 1;
                    tokens += 1;
                    ensure!(depth <= 16, "source_rpc_shape_limit");
                }
                b']' | b'}' => {
                    depth = depth.checked_sub(1).context("source_rpc_shape_invalid")?;
                    tokens += 1;
                }
                b',' | b':' => tokens += 1,
                _ => continue,
            }
            ensure!(tokens <= budget, "source_rpc_shape_limit");
        }
    }
    Ok(())
}

// A JSON escape consumes at most six raw bytes per decoded UTF-8 byte.
fn bounded_text(raw: &RawValue, limit: usize) -> Result<Cow<'_, str>> {
    #[derive(Deserialize)]
    struct Text<'a>(#[serde(borrow)] Cow<'a, str>);
    ensure!(raw.get().len() <= 6 * limit + 2, "source_rpc_text_limit");
    let Text(value) = serde_json::from_str(raw.get())?;
    ensure!(value.len() <= limit, "source_rpc_text_limit");
    Ok(value)
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Envelope<'a> {
    #[serde(borrow)]
    jsonrpc: &'a RawValue,
    id: Option<&'a RawValue>,
    method: &'a RawValue,
    params: Option<&'a RawValue>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawCall<'a> {
    #[serde(borrow)]
    name: &'a RawValue,
    arguments: &'a RawValue,
}
pub(super) struct Call<'a> {
    pub name: Cow<'a, str>,
    pub arguments: &'a RawValue,
}
pub(super) struct Request<'a> {
    pub id: Option<Value>,
    pub method: Cow<'a, str>,
    pub call: Option<Call<'a>>,
    version: &'static str,
}

impl<'a> Request<'a> {
    pub fn parse(bytes: &'a [u8]) -> Result<Self> {
        check_structure(bytes, 4 * MAX_OUTPUTS + 128)?;
        let env: Envelope = serde_json::from_slice(bytes)?;
        ensure!(bounded_text(env.jsonrpc, 3)? == "2.0", "source_invalid_rpc");
        let method = bounded_text(env.method, 64)?;
        let id = env
            .id
            .map(|raw| -> Result<Value> {
                let text = raw.get();
                if text.starts_with('"') {
                    return Ok(Value::String(bounded_text(raw, 1024)?.into_owned()));
                }
                ensure!(text.len() <= 20, "source_invalid_rpc");
                let number: serde_json::Number = serde_json::from_str(text)?;
                ensure!(number.is_i64() || number.is_u64(), "source_invalid_rpc");
                Ok(Value::Number(number))
            })
            .transpose()?;
        ensure!(
            id.is_some() || method == "notifications/initialized",
            "source_invalid_notification"
        );
        let mut call = None;
        let mut version = "2025-06-18";
        if method == "tools/call" {
            let raw: RawCall =
                serde_json::from_str(env.params.context("source_invalid_call")?.get())?;
            let parsed = Call {
                name: bounded_text(raw.name, 64)?,
                arguments: raw.arguments,
            };
            if !matches!(parsed.name.as_ref(), SUBMIT | "workflow_outputs_submit") {
                ensure!(bytes.len() <= METADATA_LIMIT, "source_rpc_shape_limit");
            }
            call = Some(parsed);
        } else {
            ensure!(bytes.len() <= METADATA_LIMIT, "source_rpc_shape_limit");
            if method == "initialize" {
                #[derive(Deserialize)]
                struct Initialize<'a> {
                    #[serde(borrow, rename = "protocolVersion")]
                    version: Option<&'a RawValue>,
                }
                if let Some(params) = env.params {
                    version = match serde_json::from_str::<Initialize>(params.get())?
                        .version
                        .map(|raw| bounded_text(raw, 64))
                        .transpose()?
                        .as_deref()
                    {
                        Some("2025-03-26") => "2025-03-26",
                        Some("2024-11-05") => "2024-11-05",
                        _ => version,
                    };
                }
            }
        }
        Ok(Self {
            id,
            method,
            call,
            version,
        })
    }
    pub fn tag(&self) -> u8 {
        match self.call.as_ref().map(|call| call.name.as_ref()) {
            Some(SUBMIT | "workflow_outputs_submit") => b'S',
            Some(READ | "workflow_inputs_read_exact") => b'R',
            _ => b'M',
        }
    }
}
pub(super) fn classify(bytes: &[u8]) -> Result<(u8, bool)> {
    let request = Request::parse(bytes).map_err(|_| anyhow::anyhow!("source_invalid_rpc"))?;
    Ok((request.tag(), request.id.is_some()))
}

// A supplied binding must have a concrete value. Only a genuinely omitted field
// is filled by the broker from the server-owned execution.
fn supplied<'de, T: Deserialize<'de>, D: serde::Deserializer<'de>>(
    input: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(input).map(Some)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Submission {
    #[serde(default, deserialize_with = "supplied")]
    pub run_id: Option<RunId>,
    #[serde(default, deserialize_with = "supplied")]
    pub stage_execution_id: Option<String>,
    #[serde(default, deserialize_with = "supplied")]
    pub agent_execution_id: Option<String>,
    #[serde(default, deserialize_with = "supplied")]
    pub expected_generation: Option<i64>,
    pub idempotency_key: String,
    #[serde(deserialize_with = "outputs")]
    pub outputs: BTreeMap<String, String>,
}

fn outputs<'de, D: serde::Deserializer<'de>>(
    input: D,
) -> Result<BTreeMap<String, String>, D::Error> {
    struct Outputs;
    impl<'de> serde::de::Visitor<'de> for Outputs {
        type Value = BTreeMap<String, String>;
        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("declared output strings")
        }
        fn visit_map<A: serde::de::MapAccess<'de>>(
            self,
            mut map: A,
        ) -> Result<Self::Value, A::Error> {
            use serde::de::Error;
            let mut values = BTreeMap::new();
            while let Some(key) = map.next_key::<String>()? {
                if values.len() >= MAX_OUTPUTS
                    || key.is_empty()
                    || key.len() > 1024
                    || values.contains_key(&key)
                {
                    return Err(A::Error::custom("source_outputs_invalid"));
                }
                values.insert(key, map.next_value::<String>()?);
            }
            Ok(values)
        }
    }
    input.deserialize_map(Outputs)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ExactSource {
    run_id: RunId,
    name: String,
    producing_generation: i64,
    source_sha256: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ExactRead {
    source: ExactSource,
}
impl ExactRead {
    pub fn into_ref(self) -> Result<SourceReference> {
        let s = self.source;
        let r = SourceReference {
            run_id: s.run_id,
            name: s.name,
            producing_generation: s.producing_generation,
            source_sha256: s.source_sha256,
        };
        r.validate()?;
        Ok(r)
    }
}

pub(super) fn metadata(req: &Request) -> Result<Option<Value>> {
    match req.method.as_ref() {
        "initialize" => Ok(Some(json!({"protocolVersion":req.version,
            "capabilities":{"tools":{}},"serverInfo":{"name":"forge-execution","version":"1"}}))),
        "notifications/initialized" => {
            ensure!(req.id.is_none(), "source_invalid_notification");
            Ok(None)
        }
        "ping" => Ok(Some(json!({}))),
        "tools/list" => Ok(Some(json!({"tools":[
          {"name":SUBMIT,"description":"Stage declared output bodies for this execution.","inputSchema":{"type":"object","additionalProperties":false,
          "required":["idempotency_key","outputs"],"properties":{"idempotency_key":{"type":"string","minLength":1,"maxLength":1024},
          "outputs":{"type":"object","additionalProperties":{"type":"string"}},"run_id":{"type":"string"},
          "stage_execution_id":{"type":"string"},"agent_execution_id":{"type":"string"},"expected_generation":{"type":"integer","minimum":0}}}},
          {"name":READ,"description":"Read a declared immutable workflow input.","inputSchema":{"type":"object","additionalProperties":false,"required":["source"],
          "properties":{"source":{"type":"object","additionalProperties":false,"required":["run_id","name","producing_generation","source_sha256"],
          "properties":{"run_id":{"type":"string"},"name":{"type":"string"},"producing_generation":{"type":"integer","minimum":1},"source_sha256":{"type":"string","pattern":"^[0-9a-f]{64}$"}}}}}}
        ]}))),
        _ => bail!("source_method_unavailable"),
    }
}

pub(super) fn tool_result(data: Value) -> Value {
    // Preserve the public staged-receipt representation for both MCP client generations.
    json!({"content":[{"type":"text","text":data.to_string()}],"structuredContent":data,"isError":false})
}
