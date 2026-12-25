use std::collections::BTreeMap;

use anyhow::Result;
use db::repos::workflow_outputs::{
    self,
    drafts::{AmendDraft, DraftOperation},
    CommitOutputs, OutputError,
};
use domain::ids::{AgentExecutionId, RunId, StageExecutionId};
use serde::Deserialize;
use serde_json::{json, Value};
use sqlx::PgPool;

use crate::protocol::{JsonRpcResponse, McpTool};

pub const RESOURCE: &str = "chainworks://runs/{run_id}/workflow-outputs/{generation}/{name}";

const IDEMPOTENCY_KEY_MAX_BYTES: usize = 1024;
const AMENDMENT_MAX_OPERATIONS: usize = 128;
const PROPOSAL_OUTPUT_NAMES: [&str; 3] = [
    "proposal_current",
    "proposal_revision_summary",
    "proposal_feedback_coverage",
];

fn closed_object(properties: Value) -> Value {
    let required: Vec<_> = properties
        .as_object()
        .expect("schema properties")
        .keys()
        .collect();
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": required,
        "properties": properties,
    })
}

fn generation_schema() -> Value {
    json!({"type": "integer", "minimum": 0, "maximum": i64::MAX})
}

fn idempotency_key_schema() -> Value {
    json!({"type": "string", "minLength": 1, "maxLength": IDEMPOTENCY_KEY_MAX_BYTES,
        "x-maxUtf8Bytes": IDEMPOTENCY_KEY_MAX_BYTES})
}

fn hash_schema() -> Value {
    json!({"type": "string", "pattern": "^[0-9a-fA-F]{64}$", "minLength": 64, "maxLength": 64})
}

fn proposal_hash_map_schema() -> Value {
    closed_object(Value::Object(
        PROPOSAL_OUTPUT_NAMES
            .into_iter()
            .map(|name| (name.into(), hash_schema()))
            .collect(),
    ))
}

fn draft_basis_schema() -> Value {
    closed_object(json!({
        "run_id": {"type": "string", "format": "uuid"},
        "source_stage_execution_id": {"type": "string", "minLength": 1},
        "source_agent_execution_id": {"type": "string", "minLength": 1},
        "task_name": {"const": "refine_proposal"},
        "review_pass_id": {"type": "string", "pattern": r"\S"},
        "input_generation": generation_schema(),
        "input_hashes": {"type": "object", "additionalProperties": hash_schema()},
    }))
}

pub fn submit_spec() -> McpTool {
    let mut spec = McpTool {
        name: "workflow_outputs.submit".into(),
        description: "Stage UTF-8 values for a claimed execution. For binary proofs PUT bytes with Content-Length to /mcp/runs/{run}/workflow-proofs/{stage}/{execution}/{base}/{name}/{sha256} and use the returned output descriptor as that value. The engine accepts the complete bundle at settlement. Identical retries preserve the staged receipt. Set include_accepted_generation to read the accepted version of this exact submission, or null until settlement. This requires workflow output read access.".into(),
        input_schema: closed_object(json!({
            "run_id": {"type": "string", "format": "uuid"},
            "stage_execution_id": {"type": "string", "format": "uuid"},
            "agent_execution_id": {"type": "string", "format": "uuid"},
            "expected_generation": generation_schema(),
            "idempotency_key": idempotency_key_schema(),
            "outputs": {"type": "object", "additionalProperties": {"type": "string"}},
        })),
        output_schema: Some(closed_object(json!({
            "schema_version": {"const": 1},
            "status": {"const": "staged"},
            "run_id": {"type": "string", "format": "uuid"},
            "stage_execution_id": {"type": "string", "format": "uuid"},
            "agent_execution_id": {"type": "string", "format": "uuid"},
            "expected_generation": generation_schema(),
            "idempotency_key": idempotency_key_schema(),
        }))),
    };
    // These are optional enrichments. Keep the original required keys for
    // old submitters, including write-only operators.
    spec.input_schema["properties"]["include_accepted_generation"] = json!({"type": "boolean"});
    let schema = spec.output_schema.as_mut().expect("submit output schema");
    schema["properties"]["accepted_generation"] = json!({"type": ["integer", "null"], "minimum": 1});
    spec
}

pub fn amend_spec() -> McpTool {
    McpTool {
        name: "workflow_outputs.amend_draft.v1".into(),
        description: "Apply an engine-authorized correction to an immutable private refinement draft. Replaying the same request returns its original revision receipt.".into(),
        input_schema: closed_object(json!({
            "schema_version": {"const": 1},
            "basis": draft_basis_schema(),
            "current_stage_execution_id": {"type": "string", "minLength": 1},
            "current_agent_execution_id": {"type": "string", "minLength": 1},
            "parent_revision_id": {"type": "string", "minLength": 1},
            "parent_hashes": proposal_hash_map_schema(),
            "grant_id": {"type": "string", "minLength": 1},
            "idempotency_key": idempotency_key_schema(),
            "operations": {"type": "array", "minItems": 1, "maxItems": AMENDMENT_MAX_OPERATIONS,
                "items": {"oneOf": [
                    closed_object(json!({
                        "kind": {"const": "json"},
                        "output_name": {"enum": PROPOSAL_OUTPUT_NAMES},
                        "op": {"enum": ["add", "replace", "test"]},
                        "path": {"type": "string", "pattern": "^(/([^~/]|~[01])*)+$"},
                        "value": {},
                    })),
                    closed_object(json!({
                        "kind": {"const": "json"},
                        "output_name": {"enum": PROPOSAL_OUTPUT_NAMES},
                        "op": {"const": "remove"},
                        "path": {"type": "string", "pattern": "^(/([^~/]|~[01])*)+$"},
                    })),
                    closed_object(json!({
                        "kind": {"const": "markdown"},
                        "output_name": {"enum": PROPOSAL_OUTPUT_NAMES},
                        "old_text": {"type": "string", "minLength": 1},
                        "new_text": {"type": "string"},
                    })),
                ]}
            },
        })),
        output_schema: Some(closed_object(json!({
            "schema_version": {"const": 1},
            "status": {"const": "staged"},
            "parent_revision_id": {"type": "string", "minLength": 1},
            "draft_revision_id": {"type": "string", "minLength": 1},
            "root_revision_id": {"type": "string", "minLength": 1},
            "parent_hashes": proposal_hash_map_schema(),
            "output_hashes": proposal_hash_map_schema(),
            "basis": draft_basis_schema(),
            "settling_stage_execution_id": {"type": "string", "minLength": 1},
            "settling_agent_execution_id": {"type": "string", "minLength": 1},
            "grant_id": {"type": "string", "minLength": 1},
            "idempotency_key": idempotency_key_schema(),
        }))),
    }
}

fn valid_hash(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn valid_pointer(path: &str) -> bool {
    path.starts_with('/')
        && path
            .split('~')
            .skip(1)
            .all(|rest| rest.starts_with('0') || rest.starts_with('1'))
}

fn validate_amendment_shape(args: &AmendDraft) -> Result<()> {
    let ids = [
        &args.basis.source_stage_execution_id,
        &args.basis.source_agent_execution_id,
        &args.current_stage_execution_id,
        &args.current_agent_execution_id,
        &args.parent_revision_id,
        &args.grant_id,
        &args.idempotency_key,
    ];
    if args.schema_version != 1
        || ids.into_iter().any(|id| id.is_empty())
        || args.idempotency_key.len() > IDEMPOTENCY_KEY_MAX_BYTES
        || args.basis.task_name != "refine_proposal"
        || args.basis.review_pass_id.trim().is_empty()
        || args.basis.input_generation < 0
        || !args
            .basis
            .input_hashes
            .values()
            .all(|hash| valid_hash(hash))
        || args.parent_hashes.len() != PROPOSAL_OUTPUT_NAMES.len()
        || !PROPOSAL_OUTPUT_NAMES.iter().all(|name| {
            args.parent_hashes
                .get(*name)
                .is_some_and(|hash| valid_hash(hash))
        })
        || args.operations.is_empty()
        || args.operations.len() > AMENDMENT_MAX_OPERATIONS
    {
        return Err(OutputError::InvalidRequest.into());
    }
    for operation in &args.operations {
        let valid = match operation {
            DraftOperation::Json {
                output_name,
                op,
                path,
                value,
            } => {
                PROPOSAL_OUTPUT_NAMES.contains(&output_name.as_str())
                    && valid_pointer(path)
                    && match op.as_str() {
                        "add" | "replace" | "test" => value.is_some(),
                        "remove" => value.is_none(),
                        _ => false,
                    }
            }
            DraftOperation::Markdown {
                output_name,
                old_text,
                ..
            } => PROPOSAL_OUTPUT_NAMES.contains(&output_name.as_str()) && !old_text.is_empty(),
        };
        if !valid {
            return Err(OutputError::InvalidRequest.into());
        }
    }
    Ok(())
}

pub async fn amend(pool: &PgPool, params: Value, principal: &auth::Principal) -> Result<Value> {
    let args: AmendDraft =
        serde_json::from_value(params).map_err(|_| OutputError::InvalidRequest)?;
    require_run(principal, args.basis.run_id)?;
    if !principal
        .tool_capabilities
        .contains(&auth::CapabilityToolId::WorkflowOutputsSubmit)
    {
        return Err(OutputError::Scope.into());
    }
    validate_amendment_shape(&args)?;
    let receipt = workflow_outputs::drafts::amend(pool, &args)
        .await
        .map_err(|error| {
            if error
                .downcast_ref::<workflow_outputs::drafts::DraftError>()
                .is_some()
            {
                anyhow::Error::from(OutputError::Scope)
            } else {
                error
            }
        })?;
    Ok(serde_json::to_value(receipt)?)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SubmissionArgs {
    run_id: RunId,
    stage_execution_id: StageExecutionId,
    agent_execution_id: AgentExecutionId,
    expected_generation: i64,
    idempotency_key: String,
    outputs: BTreeMap<String, String>,
    #[serde(default)]
    include_accepted_generation: bool,
}

fn require_run(principal: &auth::Principal, run_id: RunId) -> Result<()> {
    if principal.class != auth::PrincipalClass::Operator
        || principal
            .run_scope
            .as_ref()
            .is_some_and(|scope| !scope.contains(&run_id.to_string()))
    {
        return Err(OutputError::Scope.into());
    }
    Ok(())
}

pub async fn submit(
    pool: &PgPool,
    params: Value,
    principal: &auth::Principal,
) -> Result<Value> {
    let args: SubmissionArgs =
        serde_json::from_value(params).map_err(|_| OutputError::InvalidRequest)?;
    require_run(principal, args.run_id)?;
    if !principal
        .tool_capabilities
        .contains(&auth::CapabilityToolId::WorkflowOutputsSubmit)
    {
        return Err(OutputError::Scope.into());
    }
    if args.include_accepted_generation
        && !auth::is_resource_allowed(
            principal,
            auth::ResourceTemplateId::ChainworksWorkflowOutput,
        )
    {
        return Err(OutputError::Scope.into());
    }
    let stage = args.stage_execution_id.to_string();
    let execution = args.agent_execution_id.to_string();
    let request = CommitOutputs {
        run_id: args.run_id,
        stage_execution_id: &stage,
        agent_execution_id: Some(&execution),
        expected_generation: args.expected_generation,
        idempotency_key: &args.idempotency_key,
        inputs: &[],
        outputs: &args.outputs,
    };
    workflow_outputs::submit(pool, &request).await?;
    let mut receipt = json!({
        "schema_version": 1, "status": "staged", "run_id": args.run_id,
        "stage_execution_id": args.stage_execution_id, "agent_execution_id": args.agent_execution_id,
        "expected_generation": args.expected_generation, "idempotency_key": args.idempotency_key
    });
    if args.include_accepted_generation {
        let version =
            workflow_outputs::accepted_submission_generation(pool, &request, &principal.id).await?;
        receipt["accepted_generation"] = json!(version);
    }
    Ok(receipt)
}

pub async fn read(
    pool: &PgPool,
    run: &str,
    suffix: &str,
    principal: &auth::Principal,
) -> Result<Value> {
    let run_id: RunId = run.parse().map_err(|_| OutputError::InvalidRequest)?;
    require_run(principal, run_id)?;
    if !auth::is_resource_allowed(
        principal,
        auth::ResourceTemplateId::ChainworksWorkflowOutput,
    ) {
        return Err(OutputError::Scope.into());
    }
    let (version, name) = suffix.split_once('/').ok_or(OutputError::InvalidRequest)?;
    if name.is_empty() || name.contains('/') {
        return Err(OutputError::InvalidRequest.into());
    }
    let name = percent_encoding::percent_decode_str(name)
        .decode_utf8()
        .map_err(|_| OutputError::InvalidRequest)?;
    let at = if version == "latest" {
        workflow_outputs::current_generation(pool, run_id).await?
    } else {
        version
            .parse::<i64>()
            .map_err(|_| OutputError::InvalidRequest)?
    };
    let source = db::repos::review_source_access::workflow_reference_at(pool, run_id, &name, at)
        .await
        .map_err(|_| OutputError::NotFound)?;
    if version != "latest" && source.producing_generation != at {
        return Err(OutputError::NotFound.into());
    }
    let recipient = db::repos::review_source_access::Recipient::Principal {
        run_id,
        principal_id: principal.id.clone(),
    };
    let authorization =
        db::repos::review_source_access::authorize(pool, &recipient, std::slice::from_ref(&source))
            .await
            .map_err(|_| OutputError::NotFound)?;
    let output = if PROPOSAL_OUTPUT_NAMES.contains(&name.as_ref()) {
        // The authorized reference identifies its producer, while `at` is
        // the operation's possibly later snapshot frontier. Native proposal
        // versions are served only from their accepted, published catalog.
        let uri = format!(
            "chainworks://runs/{run_id}/workflow-outputs/{}/{}",
            source.producing_generation, name,
        );
        engine::workflow_bundle::read_artifact_uri(pool, run_id, &uri)
            .await
            .map_err(|error| {
                if error.downcast_ref::<OutputError>().is_some()
                    || error.downcast_ref::<db::review_storage::StorageError>().is_some()
                {
                    error
                } else {
                    // Catalog paths and filesystem diagnostics stay private.
                    OutputError::NotFound.into()
                }
            })?
    } else {
        workflow_outputs::read_at(pool, run_id, &name, at)
            .await?
            .ok_or(OutputError::NotFound)?
    };
    db::repos::review_source_access::admit_release(
        pool,
        &recipient,
        &[source],
        Some(&authorization),
    )
    .await
    .map_err(|_| OutputError::NotFound)?;
    let proof = workflow_outputs::proofs::descriptor(&output.name, &output.content)?;
    let mut value = serde_json::to_value(&output)?;
    if let Some(proof) = proof {
        value["proof"] = json!({
            "schema_version": 1, "sha256": proof.sha256, "byte_length": proof.byte_length,
            "mime_type": "application/octet-stream",
            "stream_url": format!("/mcp/runs/{run_id}/workflow-outputs/{}/{}/proofs/{}", output.generation, output.name, proof.sha256)
        });
    }
    value["snapshot_generation"] = json!(at);
    Ok(value)
}

/// Return bounded, machine-readable protocol failures without revealing content,
/// SQL, object paths, or the existence of another run's resources.
pub fn error_response(
    id: Option<Value>,
    e: &anyhow::Error,
    reading: bool,
) -> Option<JsonRpcResponse> {
    if let Some(error) = e.downcast_ref::<db::review_storage::StorageError>() {
        let code = error.to_string();
        return Some(JsonRpcResponse::error_with_data(
            id,
            -32009,
            &code,
            json!({"code":code,"retryable":matches!(error,db::review_storage::StorageError::Unavailable),
                "request_id":crate::request_context::current_request_id()}),
        ));
    }
    let error = e.downcast_ref::<OutputError>()?;
    let (status, code) = match error {
        OutputError::Scope if reading => (-32002, "WORKFLOW_OUTPUT_NOT_FOUND"),
        OutputError::Scope => (-32004, "WORKFLOW_OUTPUT_SCOPE"),
        OutputError::NotFound => (-32002, "WORKFLOW_OUTPUT_NOT_FOUND"),
        OutputError::Undeclared => (-32602, "WORKFLOW_OUTPUT_UNDECLARED"),
        OutputError::InvalidRequest => (-32602, "WORKFLOW_OUTPUT_INVALID"),
        OutputError::GenerationConflict => (-32009, "WORKFLOW_OUTPUT_GENERATION_CONFLICT"),
        OutputError::IdempotencyConflict => (-32009, "WORKFLOW_OUTPUT_IDEMPOTENCY_CONFLICT"),
        OutputError::Corrupt => (-32603, "WORKFLOW_OUTPUT_INTEGRITY"),
    };
    Some(JsonRpcResponse::error_with_data(
        id,
        status,
        code,
        json!({
            "code": code, "request_id": crate::request_context::current_request_id(),
        }),
    ))
}

#[cfg(test)]
mod p114_tests {
    use super::*;

    fn amendment(run: RunId) -> Value {
        json!({
            "schema_version": 1,
            "basis": {"run_id": run, "source_stage_execution_id": "source-stage",
                "source_agent_execution_id": "source-agent", "task_name": "refine_proposal",
                "review_pass_id": "pass", "input_generation": 1, "input_hashes": {}},
            "current_stage_execution_id": "current-stage", "current_agent_execution_id": "current-agent",
            "parent_revision_id": "private-revision", "parent_hashes": {},
            "grant_id": "private-grant", "idempotency_key": "request", "operations": []
        })
    }

    #[test]
    fn amendment_discovery_exposes_closed_basis_operation_and_receipt_shapes() {
        let spec = amend_spec();
        let basis = &spec.input_schema["properties"]["basis"];
        assert_eq!(basis["additionalProperties"], false);
        assert_eq!(basis["properties"]["run_id"]["format"], "uuid");
        assert_eq!(basis["required"].as_array().unwrap().len(), 7);
        let operations = &spec.input_schema["properties"]["operations"];
        assert_eq!(operations["maxItems"], 128);
        let variants = operations["items"]["oneOf"].as_array().unwrap();
        assert!(variants
            .iter()
            .all(|variant| variant["additionalProperties"] == false));
        for kind in ["json", "markdown"] {
            assert!(variants
                .iter()
                .any(|variant| variant["properties"]["kind"]["const"] == kind));
        }
        let receipt = spec.output_schema.unwrap();
        assert_eq!(receipt["additionalProperties"], false);
        assert_eq!(receipt["properties"]["status"]["const"], "staged");
        assert_eq!(receipt["required"].as_array().unwrap().len(), 12);
    }

    #[test]
    fn amendment_wire_contract_distinguishes_null_value_from_banned_or_missing_fields() {
        let mut valid = amendment(RunId::new());
        for name in PROPOSAL_OUTPUT_NAMES {
            valid["parent_hashes"][name] = json!("a".repeat(64));
        }
        let add_null = json!({"kind":"json","op":"add","path":"/notes",
            "output_name":"proposal_feedback_coverage","value":null});
        let remove = json!({"kind":"json","op":"remove","path":"/notes",
            "output_name":"proposal_feedback_coverage"});
        let markdown = json!({"kind":"markdown","output_name":"proposal_current",
            "old_text":"old","new_text":""});
        let parses = |payload: Value| {
            serde_json::from_value::<AmendDraft>(payload)
                .is_ok_and(|args| validate_amendment_shape(&args).is_ok())
        };
        for operation in [&add_null, &remove, &markdown] {
            valid["operations"] = json!([operation]);
            assert!(parses(valid.clone()), "{operation}");
        }
        let mut missing_value = add_null.clone();
        missing_value.as_object_mut().unwrap().remove("value");
        let mut remove_value = remove.clone();
        remove_value["value"] = Value::Null;
        let mut from = add_null.clone();
        from["from"] = json!("/other");
        let mut kind = add_null.clone();
        kind["kind"] = json!("merge");
        let mut malformed_path = add_null.clone();
        malformed_path["path"] = json!("/invalid~2escape");
        for operation in [missing_value, remove_value, from, kind, malformed_path] {
            valid["operations"] = json!([operation]);
            assert!(!parses(valid.clone()), "{operation}");
        }
        valid["operations"] = json!(vec![add_null.clone(); 129]);
        assert!(!parses(valid.clone()));
        valid["operations"] = json!([add_null]);
        valid["basis"]["input_generation"] = json!(-1);
        assert!(!parses(valid.clone()));
        valid["basis"]["input_generation"] = json!(1);
        valid["basis"]["private_source_path"] = json!("unadvertised");
        assert!(!parses(valid));
    }

    #[test]
    fn amendment_receipt_schema_names_every_owned_readback_field() {
        use db::repos::workflow_outputs::drafts::AmendmentReceipt;

        let args: AmendDraft = serde_json::from_value(amendment(RunId::new())).unwrap();
        let hashes: BTreeMap<_, _> = PROPOSAL_OUTPUT_NAMES
            .into_iter()
            .map(|name| (name.into(), "a".repeat(64)))
            .collect();
        let receipt = serde_json::to_value(AmendmentReceipt {
            schema_version: 1,
            status: "staged".into(),
            parent_revision_id: args.parent_revision_id,
            draft_revision_id: "child".into(),
            root_revision_id: "root".into(),
            parent_hashes: hashes.clone(),
            output_hashes: hashes,
            basis: args.basis,
            settling_stage_execution_id: args.current_stage_execution_id,
            settling_agent_execution_id: args.current_agent_execution_id,
            grant_id: args.grant_id,
            idempotency_key: args.idempotency_key,
        })
        .unwrap();
        let schema = amend_spec().output_schema.unwrap();
        let advertised: Vec<_> = schema["required"]
            .as_array()
            .unwrap()
            .iter()
            .map(|field| field.as_str().unwrap())
            .collect();
        let owned: Vec<_> = receipt
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(advertised, owned);
    }

    #[tokio::test]
    async fn p114_amendment_rejects_wrong_run_before_private_lookup() {
        let pool = sqlx::postgres::PgPoolOptions::new()
            .connect_lazy_with(sqlx::postgres::PgConnectOptions::new().host("127.0.0.1").port(1));
        let run = RunId::new();
        let mut operator = auth::Principal::new("operator", auth::PrincipalClass::Operator);
        operator.run_scope = Some(vec![RunId::new().to_string()]);
        let error = amend(&pool, amendment(run), &operator).await.unwrap_err();
        assert!(matches!(
            error.downcast_ref::<OutputError>(),
            Some(OutputError::Scope)
        ));
    }

    #[tokio::test]
    async fn p114_amendment_rejects_missing_capability_before_private_lookup() {
        let pool = sqlx::postgres::PgPoolOptions::new()
            .connect_lazy_with(sqlx::postgres::PgConnectOptions::new().host("127.0.0.1").port(1));
        let mut operator = auth::Principal::new("operator", auth::PrincipalClass::Operator);
        operator.tool_capabilities.clear();
        let error = amend(&pool, amendment(RunId::new()), &operator)
            .await
            .unwrap_err();
        assert!(matches!(
            error.downcast_ref::<OutputError>(),
            Some(OutputError::Scope)
        ));
    }
}
