//! Binary side of workflow_outputs.submit and resources/read. The JSON-RPC
//! size limit remains unchanged. Neither path accepts a caller's storage path.
use super::{write_mcp_deny_audit, McpServer};
use axum::{
    body::{Body, Bytes},
    extract::{Path, State},
    http::{header, HeaderMap, StatusCode},
    response::Response,
    Json,
};
use db::repos::{
    review_source_access::Recipient,
    workflow_outputs::{proofs, OutputError},
};
use domain::ids::{AgentExecutionId, RunId, StageExecutionId};
use futures_util::stream;
use std::{sync::Arc, time::Duration};
use tokio::sync::Semaphore;

static WRITERS: Semaphore = Semaphore::const_new(4);
static READERS: Semaphore = Semaphore::const_new(8);

struct Caller {
    principal: auth::Principal,
    live: auth::LivePrincipalSource,
    fingerprint: String,
}

impl Caller {
    fn current(&self) -> bool {
        self.live
            .resolve_principal_by_id_and_token_fingerprint(&self.principal.id, &self.fingerprint)
            .ok()
            .as_ref()
            == Some(&self.principal)
    }
}

async fn caller(
    server: &McpServer,
    headers: &HeaderMap,
    run: RunId,
    writing: bool,
) -> Result<Caller, StatusCode> {
    let token = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| auth::extract_bearer_token(s).ok())
        .ok_or(StatusCode::UNAUTHORIZED)?;
    let live = server.live_principal_source();
    let principal = live
        .resolve_bearer(token)
        .map_err(|_| StatusCode::UNAUTHORIZED)?;
    let action = if writing {
        "workflow_outputs.submit"
    } else {
        "resources.read"
    };
    let policy = server
        .boundary_policy
        .as_deref()
        .ok_or(StatusCode::FORBIDDEN)?;
    let class = auth::derive_caller_class_for_mcp(&principal);
    if let auth::boundary::PolicyDecision::Deny {
        reason_code,
        row_id,
        ..
    } = policy.evaluate(class.as_str(), "mcp_tools_call", Some(action))
    {
        write_mcp_deny_audit(
            &server.pool,
            Some(policy),
            &principal,
            "mcp_tools_call",
            action,
            &reason_code,
            row_id.as_deref(),
        )
        .await
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
        return Err(StatusCode::FORBIDDEN);
    }
    let capable = if writing {
        auth::is_tool_allowed(&principal, action)
    } else {
        auth::is_resource_allowed(
            &principal,
            auth::ResourceTemplateId::ChainworksWorkflowOutput,
        )
    };
    if !capable
        || principal.class != auth::PrincipalClass::Operator
        || auth::review_context::require_run(&principal, run).is_err()
    {
        return Err(StatusCode::NOT_FOUND);
    }
    Ok(Caller {
        principal,
        live,
        fingerprint: auth::token_fingerprint(token),
    })
}

#[derive(serde::Deserialize)]
pub(crate) struct Target {
    run: RunId,
    stage: StageExecutionId,
    execution: AgentExecutionId,
    base: i64,
    name: String,
    digest: String,
}

pub(crate) async fn upload(
    State(server): State<Arc<McpServer>>,
    headers: HeaderMap,
    Path(path): Path<Target>,
    body: Body,
) -> Result<Json<serde_json::Value>, StatusCode> {
    let caller = caller(&server, &headers, path.run, true).await?;
    let size: u64 = headers
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.parse().ok())
        .ok_or(StatusCode::LENGTH_REQUIRED)?;
    if size > proofs::MAX_BYTES {
        return Err(StatusCode::PAYLOAD_TOO_LARGE);
    }
    let _permit = WRITERS
        .try_acquire()
        .map_err(|_| StatusCode::TOO_MANY_REQUESTS)?;
    let upload = proofs::Upload {
        run_id: path.run,
        stage: &path.stage.to_string(),
        execution: &path.execution.to_string(),
        base: path.base,
        name: &path.name,
        proof: proofs::Proof {
            sha256: path.digest,
            byte_length: size,
        },
    };
    let output = tokio::time::timeout(
        Duration::from_secs(300),
        proofs::upload(&server.pool, &upload, body.into_data_stream(), || {
            caller.current()
        }),
    )
    .await
    .map_err(|_| StatusCode::REQUEST_TIMEOUT)?
    .map_err(|e| match e.downcast_ref::<OutputError>() {
        Some(OutputError::GenerationConflict | OutputError::IdempotencyConflict) => {
            StatusCode::CONFLICT
        }
        Some(OutputError::InvalidRequest) => StatusCode::BAD_REQUEST,
        Some(OutputError::Corrupt) => StatusCode::INTERNAL_SERVER_ERROR,
        _ => StatusCode::NOT_FOUND,
    })?;
    Ok(Json(
        serde_json::json!({"schema_version":1,"status":"private","output":output,
        "run_id":path.run,"stage_execution_id":path.stage,"agent_execution_id":path.execution,
        "expected_generation":path.base,"name":path.name,"proof":upload.proof}),
    ))
}

pub(crate) async fn download(
    State(server): State<Arc<McpServer>>,
    headers: HeaderMap,
    Path((run, generation, name, digest)): Path<(RunId, i64, String, String)>,
) -> Result<Response, StatusCode> {
    let caller = caller(&server, &headers, run, false).await?;
    let permit = READERS
        .try_acquire()
        .map_err(|_| StatusCode::TOO_MANY_REQUESTS)?;
    let recipient = Recipient::Principal {
        run_id: run,
        principal_id: caller.principal.id.clone(),
    };
    let reader = proofs::open(&server.pool, recipient, generation, &name, &digest)
        .await
        .map_err(|_| StatusCode::NOT_FOUND)?;
    if !caller.current() {
        return Err(StatusCode::NOT_FOUND);
    }
    let length = reader.length();
    let body = stream::try_unfold(
        (reader, caller, permit),
        |(mut reader, caller, permit)| async move {
            let denied = || std::io::Error::other("workflow proof unavailable");
            let bytes = reader.next_chunk().await.map_err(|_| denied())?;
            if !caller.current() {
                return Err(denied());
            }
            Ok(bytes.map(|b| (Bytes::from(b), (reader, caller, permit))))
        },
    );
    Response::builder()
        .header(header::CONTENT_TYPE, "application/octet-stream")
        .header(header::CONTENT_LENGTH, length)
        .header(header::CACHE_CONTROL, "private, no-store")
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
        .header(header::CONTENT_DISPOSITION, "attachment")
        .body(Body::from_stream(body))
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)
}

pub(crate) async fn present(
    State(server): State<Arc<McpServer>>,
    headers: HeaderMap,
    Path((run, generation, name, digest)): Path<(RunId, i64, String, String)>,
) -> Result<Json<serde_json::Value>, StatusCode> {
    let read = caller(&server, &headers, run, false).await?;
    let write = caller(&server, &headers, run, true).await?;
    if read.principal != write.principal {
        return Err(StatusCode::NOT_FOUND);
    }
    let _permit = READERS
        .try_acquire()
        .map_err(|_| StatusCode::TOO_MANY_REQUESTS)?;
    let recipient = Recipient::Principal {
        run_id: run,
        principal_id: read.principal.id.clone(),
    };
    let id = db::repos::human_files::present_proof(
        &server.pool,
        &recipient,
        generation,
        &name,
        &digest,
        || read.current(),
    )
    .await
    .map_err(|_| StatusCode::NOT_FOUND)?;
    Ok(Json(
        serde_json::json!({"schema_version":1,"version_id":id}),
    ))
}

#[cfg(test)]
mod tests;
