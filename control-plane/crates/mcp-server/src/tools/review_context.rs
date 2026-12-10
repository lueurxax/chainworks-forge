//! P113 exact evidence reads. JSON selectors return original token spans.
mod file_fragment;

use anyhow::Result;
use base64::{engine::general_purpose::STANDARD, Engine};
use db::repos::{
    review_source_access::{self, AccessError, PolicyRule, Recipient, SourceProvenance},
    workflow_outputs,
};
use domain::{
    ids::RunId,
    review_context::{EvidenceSelector, SourceReference},
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sqlx::SqlitePool;

use crate::protocol::{JsonRpcResponse, McpTool};

use domain::review_evidence::{select_fragment, EvidenceReadError};

#[derive(Debug)]
pub enum EvidenceError {
    NotFound,
    IntegrityMismatch,
    InvalidSelector,
    FragmentTooLarge,
    InvalidRequest,
}
impl std::fmt::Display for EvidenceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.code())
    }
}
impl std::error::Error for EvidenceError {}
impl EvidenceError {
    fn code(&self) -> &'static str {
        match self {
            Self::NotFound => "not_found",
            Self::IntegrityMismatch => "integrity_mismatch",
            Self::InvalidSelector => "invalid_selector",
            Self::FragmentTooLarge => "fragment_too_large",
            Self::InvalidRequest => "invalid_request",
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
enum ExactSource {
    WorkflowOutput {
        name: String,
        producing_generation: i64,
        source_sha256: String,
    },
    FileGeneration {
        name: String,
        generation_id: String,
        source_sha256: String,
    },
}

impl ExactSource {
    fn provenance(&self, run_id: RunId) -> SourceProvenance {
        match self {
            Self::WorkflowOutput {
                name,
                producing_generation,
                source_sha256,
            } => SourceReference {
                run_id,
                name: name.clone(),
                producing_generation: *producing_generation,
                source_sha256: source_sha256.clone(),
            }
            .into(),
            Self::FileGeneration {
                name,
                generation_id,
                source_sha256,
            } => SourceProvenance::FileGeneration {
                run_id,
                name: name.clone(),
                generation_id: generation_id.clone(),
                source_sha256: source_sha256.clone(),
            },
        }
    }
    fn hash(&self) -> &str {
        match self {
            Self::WorkflowOutput { source_sha256, .. }
            | Self::FileGeneration { source_sha256, .. } => source_sha256,
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReadArgs {
    run_id: RunId,
    source: ExactSource,
    selector: EvidenceSelector,
    snapshot_generation: Option<i64>,
}

pub fn tool_specs() -> Vec<McpTool> {
    vec![
        McpTool {name:"review_context.admission.attest.v1".into(),description:"Global Operator only: execute the fixed canonical review-context gate server-side (bounded to 30 minutes), validate both actual runtime transport receipts, and atomically attest and enable against expected_revision. No caller path, command or success flag is accepted.".into(),input_schema:json!({"type":"object","additionalProperties":false,"required":["expected_revision"],"properties":{"expected_revision":{"type":"integer","minimum":0}}}),output_schema:None},
        McpTool {name:"review_context.admission.get.v1".into(),description:"Global Operator only: read durable new-run admission state and the accepted release-proof reference. Existing frozen runs are unchanged.".into(),input_schema:json!({"type":"object","additionalProperties":false,"properties":{}}),output_schema:None},
        McpTool {name:"review_context.admission.enable.v1".into(),description:"Global Operator only: enable new P113 run enrollment with an exact engine-owned release proof and expected admission revision. The canonical store verifies gate and shadow parity evidence.".into(),input_schema:json!({"type":"object","additionalProperties":false,"required":["expected_revision","proof"],"properties":{"expected_revision":{"type":"integer","minimum":0},"proof":{"type":"object","additionalProperties":false,"required":["run_id","name","producing_generation","source_sha256"],"properties":{"run_id":{"type":"string","format":"uuid"},"name":{"type":"string"},"producing_generation":{"type":"integer","minimum":1},"source_sha256":{"type":"string","pattern":"^[0-9a-f]{64}$"}}}}}),output_schema:None},
        McpTool {name:"review_context.admission.disable.v1".into(),description:"Global Operator only: durably stop new P113 enrollment with a bounded operator reason. Retry with the same reason is idempotent and existing frozen runs retain their contract.".into(),input_schema:json!({"type":"object","additionalProperties":false,"required":["reason"],"properties":{"reason":{"type":"string","minLength":1,"maxLength":1024}}}),output_schema:None},
        McpTool { name: "review_context.get.v1".into(), description: "Read accepted review state. Large snapshots return paged_json_v1 with a SHA-256, page_count and counters. Supply that snapshot_sha256 and a zero-based page to retrieve up to 64 KiB of original JSON bytes in data_base64. Concatenate decoded pages in order. Each page rechecks all original source permissions.".into(), input_schema: json!({"type":"object","additionalProperties":false,"required":["run_id"],"properties":{"run_id":{"type":"string","format":"uuid"},"snapshot_sha256":{"type":"string","pattern":"^[0-9a-f]{64}$"},"page":{"type":"integer","minimum":0}},"dependentRequired":{"snapshot_sha256":["page"],"page":["snapshot_sha256"]}}), output_schema: None },
        McpTool { name: "review_evidence.read.v1".into(), description: "Read at most 64 KiB of exact authorized evidence bytes. Workflow producing generation is distinct from optional snapshot visibility. JSON Pointer returns the original value token including quotes and escapes; duplicate JSON keys are rejected.".into(), input_schema: json!({
            "type":"object","additionalProperties":false,"required":["run_id","source","selector"],
            "properties":{
                "run_id":{"type":"string","format":"uuid"},
                "source":{"oneOf":[
                    {"type":"object","additionalProperties":false,"required":["type","name","producing_generation","source_sha256"],"properties":{"type":{"const":"workflow_output"},"name":{"type":"string"},"producing_generation":{"type":"integer","minimum":1},"source_sha256":{"type":"string","pattern":"^[0-9a-f]{64}$"}}},
                    {"type":"object","additionalProperties":false,"required":["type","name","generation_id","source_sha256"],"properties":{"type":{"const":"file_generation"},"name":{"type":"string"},"generation_id":{"type":"string"},"source_sha256":{"type":"string","pattern":"^[0-9a-f]{64}$"}}}
                ]},
                "snapshot_generation":{"type":"integer","minimum":1},
                "selector":{"oneOf":[
                    {"type":"object","additionalProperties":false,"required":["type","start","end"],"properties":{"type":{"const":"bytes"},"start":{"type":"integer","minimum":0},"end":{"type":"integer","minimum":0}}},
                    {"type":"object","additionalProperties":false,"required":["type","pointer"],"properties":{"type":{"const":"json_pointer"},"pointer":{"type":"string"}}}
                ]}
            }
        }), output_schema: None },
        McpTool { name: "review_source_access.configure.v1".into(), description: "Operator-only compare-and-set replacement of a run's source access policy. Rules bind authenticated principals or exact agent run/stage/role/execution recipients. Denials follow the same durable stage/iteration intent across retry and resume; an explicit new-recipient grant overrides inherited denial. Independent stages retain independent rights. Unspecified sources inherit run access.".into(), input_schema: json!({"type":"object","additionalProperties":false,"required":["run_id","expected_version","rules"],"properties":{"run_id":{"type":"string","format":"uuid"},"expected_version":{"type":"integer","minimum":0},"rules":{"type":"array","items":{"type":"object","required":["recipient","source_name","allowed"],"properties":{"recipient":{"type":"object"},"source_name":{"type":"string","minLength":1},"allowed":{"type":"boolean"}}}}}}), output_schema: None },
    ]
}

pub async fn execute(
    tool: &str,
    pool: &SqlitePool,
    params: Value,
    principal: &auth::Principal,
) -> Result<Value> {
    if tool.starts_with("review_context.admission.") {
        return admission(tool, pool, params, principal).await;
    }
    if tool == "review_context.get.v1" {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Args {
            run_id: RunId,
            snapshot_sha256: Option<String>,
            page: Option<i64>,
        }
        let args: Args =
            serde_json::from_value(params).map_err(|_| EvidenceError::InvalidRequest)?;
        if !auth::is_tool_allowed(principal, tool) {
            return Err(EvidenceError::NotFound.into());
        }
        return match (args.snapshot_sha256,args.page) {
            (None,None) => authorized_readback(pool,args.run_id,principal).await,
            (Some(digest),Some(page)) if page>=0 => graphql_server::review_context::authorized_snapshot_page(pool,args.run_id,&digest,page,principal).await,
            _ => Err(EvidenceError::InvalidRequest.into()),
        };
    }
    if tool == "review_source_access.configure.v1" {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Args {
            run_id: RunId,
            expected_version: i64,
            rules: Vec<PolicyRule>,
        }
        let args: Args =
            serde_json::from_value(params).map_err(|_| EvidenceError::InvalidRequest)?;
        auth::review_context::require_policy_operator(principal, args.run_id)
            .map_err(|_| EvidenceError::NotFound)?;
        let version =
            review_source_access::configure(pool, args.run_id, args.expected_version, &args.rules)
                .await?;
        return Ok(json!({"run_id":args.run_id,"policy_version":version}));
    }
    if tool != "review_evidence.read.v1" {
        return Err(EvidenceError::InvalidRequest.into());
    }
    if let Some(selector) = params.get("selector") {
        serde_json::from_value::<EvidenceSelector>(selector.clone())
            .map_err(|_| EvidenceError::InvalidSelector)?;
    }
    let args: ReadArgs =
        serde_json::from_value(params).map_err(|_| EvidenceError::InvalidRequest)?;
    if !auth::is_tool_allowed(principal, tool) {
        return Err(EvidenceError::NotFound.into());
    }
    auth::review_context::require_run(principal, args.run_id)
        .map_err(|_| EvidenceError::NotFound)?;
    let recipient = Recipient::Principal {
        run_id: args.run_id,
        principal_id: principal.id.clone(),
    };
    let sources = vec![args.source.provenance(args.run_id)];
    let authorization = review_source_access::authorize_sources(pool, &recipient, &sources).await?;
    let fragment = match &args.source {
        ExactSource::WorkflowOutput {
            name,
            producing_generation,
            ..
        } => {
            if *producing_generation < 1 {
                return Err(EvidenceError::NotFound.into());
            }
            let at = args.snapshot_generation.unwrap_or(*producing_generation);
            let output = workflow_outputs::read_at(pool, args.run_id, name, at)
                .await
                .map_err(
                    |error| match error.downcast_ref::<workflow_outputs::OutputError>() {
                        Some(workflow_outputs::OutputError::Corrupt) => {
                            EvidenceError::IntegrityMismatch.into()
                        }
                        Some(_) => EvidenceError::NotFound.into(),
                        None => error,
                    },
                )?
                .ok_or(EvidenceError::NotFound)?;
            if output.generation != *producing_generation {
                return Err(EvidenceError::NotFound.into());
            }
            let bytes = output.content.as_bytes();
            if db::evidence_spool::sha256_hex(bytes) != args.source.hash() {
                return Err(EvidenceError::IntegrityMismatch.into());
            }
            select_fragment(bytes, &args.selector)?.to_vec()
        }
        ExactSource::FileGeneration {
            name,
            generation_id,
            ..
        } => {
            if args.snapshot_generation.is_some() {
                return Err(EvidenceError::InvalidRequest.into());
            }
            // Name is checked against server metadata, never trusted as the
            // authorization label for another file's generation identity.
            let metadata: Option<(String, Option<String>, Option<i64>)> = sqlx::query_as(
                "SELECT a.name, a.checksum_sha256, COALESCE(a.size_bytes, (
                   SELECT o.size_bytes FROM workflow_output_versions v
                   JOIN workflow_output_objects o ON o.sha256=v.sha256
                   WHERE v.run_id=g.run_id AND v.name=a.name AND v.sha256=a.checksum_sha256 LIMIT 1))
                 FROM artifact_contract_generations g JOIN artifacts a ON a.id=g.artifact_id AND a.run_id=g.run_id
                 WHERE g.run_id=? AND g.generation_id=?")
                .bind(args.run_id.to_string()).bind(generation_id).fetch_optional(pool).await?;
            let (actual_name, pinned_sha256, accepted_size) = metadata.ok_or(EvidenceError::NotFound)?;
            if actual_name != *name || pinned_sha256.is_none() {
                return Err(EvidenceError::NotFound.into());
            }
            if pinned_sha256.as_deref() != Some(args.source.hash()) {
                return Err(EvidenceError::IntegrityMismatch.into());
            }
            let file = db::repos::artifact_contracts::open_verified_generation_file(pool, args.run_id, generation_id)
                .await.map_err(|_| EvidenceError::NotFound)?.ok_or(EvidenceError::NotFound)?;
            let digest = args.source.hash().to_owned();
            tokio::task::spawn_blocking(move || file_fragment::read(file, accepted_size, &digest, &args.selector)).await??
        }
    };
    // The serialization check is repeated at release after bytes and selectors
    // have been checked, including all cached provenance and principal identity.
    review_source_access::admit_source_release(pool, &recipient, &sources, Some(&authorization))
        .await?;
    Ok(
        json!({"schema_version":1,"run_id":args.run_id,"source":args.source,"snapshot_generation":args.snapshot_generation,"fragment_sha256":db::evidence_spool::sha256_hex(&fragment),"fragment_base64":STANDARD.encode(fragment)}),
    )
}

async fn admission(
    tool: &str,
    pool: &SqlitePool,
    params: Value,
    principal: &auth::Principal,
) -> Result<Value> {
    use db::repos::review_context_admission as enrollment;
    if principal.class != auth::PrincipalClass::Operator
        || principal.run_scope.is_some()
        || !principal
            .tool_capabilities
            .contains(&auth::CapabilityToolId::ReviewContextAdmissionConfigure)
        || auth::derive_caller_class_for_mcp(principal) != auth::CallerClass::AgentOperator
    {
        return Err(EvidenceError::NotFound.into());
    }
    let state = match tool {
        "review_context.admission.attest.v1" => {
            #[derive(Deserialize)]
            #[serde(deny_unknown_fields)]
            struct Args {
                expected_revision: i64,
            }
            let args: Args =
                serde_json::from_value(params).map_err(|_| EvidenceError::InvalidRequest)?;
            engine::review_context_activation::attest_and_enable(pool, args.expected_revision)
                .await?
        }
        "review_context.admission.get.v1" => {
            #[derive(Deserialize)]
            #[serde(deny_unknown_fields)]
            struct Empty {}
            serde_json::from_value::<Empty>(params).map_err(|_| EvidenceError::InvalidRequest)?;
            enrollment::readback(pool).await?
        }
        "review_context.admission.enable.v1" => {
            #[derive(Deserialize)]
            #[serde(deny_unknown_fields)]
            struct Args {
                expected_revision: i64,
                proof: SourceReference,
            }
            let args: Args =
                serde_json::from_value(params).map_err(|_| EvidenceError::InvalidRequest)?;
            let recipient = Recipient::Principal {
                run_id: args.proof.run_id,
                principal_id: principal.id.clone(),
            };
            review_source_access::admit_release(
                pool,
                &recipient,
                std::slice::from_ref(&args.proof),
                None,
            )
            .await?;
            enrollment::enable_admission(pool, args.expected_revision, &args.proof).await?
        }
        "review_context.admission.disable.v1" => {
            #[derive(Deserialize)]
            #[serde(deny_unknown_fields)]
            struct Args {
                reason: String,
            }
            let args: Args =
                serde_json::from_value(params).map_err(|_| EvidenceError::InvalidRequest)?;
            if args.reason.trim().is_empty() || args.reason.len() > 1024 {
                return Err(EvidenceError::InvalidRequest.into());
            }
            enrollment::disable_admission(pool, &args.reason).await?
        }
        _ => return Err(EvidenceError::InvalidRequest.into()),
    };
    if let Some(proof) = state.proof_reference.as_ref() {
        let recipient = Recipient::Principal {
            run_id: proof.run_id,
            principal_id: principal.id.clone(),
        };
        review_source_access::admit_release(pool, &recipient, std::slice::from_ref(proof), None)
            .await?;
    }
    let mut value = serde_json::to_value(&state)?;
    if tool == "review_context.admission.get.v1" {
        if let Some(reference) = state.gate_attestation.as_ref() {
            value["gate_attestation_receipt"] =
                serde_json::to_value(enrollment::read_gate_attestation(pool, reference).await?)?;
        }
    }
    Ok(value)
}

pub async fn authorized_readback(
    pool: &SqlitePool,
    run_id: RunId,
    principal: &auth::Principal,
) -> Result<Value> {
    graphql_server::review_context::authorized_readback(pool, run_id, principal).await
}

pub fn error_response(id: Option<Value>, error: &anyhow::Error) -> Option<JsonRpcResponse> {
    let code = if let Some(error) = error.downcast_ref::<EvidenceError>() {
        error.code()
    } else if let Some(error) = error.downcast_ref::<EvidenceReadError>() {
        error.code()
    } else if let Some(error) = error.downcast_ref::<AccessError>() {
        match error {
            AccessError::NotFound | AccessError::StaleAuthorization => "not_found",
            AccessError::PolicyConflict => "policy_conflict",
            AccessError::UnconfinedProviderConflict => "unconfined_provider_source_conflict",
            AccessError::InvalidPolicy => "invalid_request",
            AccessError::IntegrityMismatch => "integrity_mismatch",
        }
    } else if let Some(error) =
        error.downcast_ref::<engine::review_context_activation::ActivationError>()
    {
        let code = error.to_string();
        return Some(JsonRpcResponse::error_with_data(
            id,
            -32009,
            &code,
            json!({"code":code,"request_id":crate::request_context::current_request_id()}),
        ));
    } else if let Some(error) =
        error.downcast_ref::<db::repos::review_context_admission::AdmissionError>()
    {
        let code = error.to_string();
        return Some(JsonRpcResponse::error_with_data(
            id,
            -32009,
            &code,
            json!({"code":code,"request_id":crate::request_context::current_request_id()}),
        ));
    } else {
        return None;
    };
    let status = match code {
        "not_found" => -32002,
        "policy_conflict" => -32009,
        _ => -32602,
    };
    Some(JsonRpcResponse::error_with_data(
        id,
        status,
        code,
        json!({"code":code,"request_id":crate::request_context::current_request_id()}),
    ))
}
