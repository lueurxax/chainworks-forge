use anyhow::{anyhow, Result};
use chrono::Utc;
use engine::p114_rollout::{self, CheckerCostReceipt, Receipt};
use serde::Deserialize;
use serde_json::{json, Value};
use sqlx::SqlitePool;

use crate::protocol::McpTool;

pub const NAME: &str = "p114.rollout.manage.v1";

pub fn tool_spec() -> McpTool {
    let sha256 = json!({"type":"string","pattern":"^[a-f0-9]{64}$"});
    let receipt = json!({
        "type":"object","additionalProperties":false,"required":["body","sha256"],
        "properties":{"body":{"type":"string","maxLength":65536},"sha256":sha256}
    });
    let config = |action: &str, required: &[&str], properties: Value| {
        let mut fields = properties.as_object().cloned().unwrap_or_default();
        fields.insert("action".into(), json!({"const":action,"type":"string"}));
        let required = std::iter::once("action")
            .chain(required.iter().copied())
            .collect::<Vec<_>>();
        json!({"type":"object","properties":fields,"required":required,"additionalProperties":false})
    };
    McpTool {
        name: NAME.into(),
        description: "Globally authorized P114 rollout operator. Read admission and metrics, attest receipt bytes and SHA-256 digests, disable new admissions, or ingest measured checker engineering time.".into(),
        output_schema: None,
        input_schema: json!({"type":"object","oneOf":[
            config("get",&[],json!({})),
            config("install",&["expected_revision","gate","trial"],json!({
                "expected_revision":{"type":"integer","minimum":0},
                "gate":receipt,"trial":receipt
            })),
            config("disable",&["expected_revision"],json!({
                "expected_revision":{"type":"integer","minimum":0}
            })),
            config("ingest_checker_cost",&["receipt_id","source_sha256","category","duration_ms"],json!({
                "receipt_id":{"type":"string","format":"uuid"},"source_sha256":sha256,
                "category":{"type":"string","enum":["development","maintenance"]},
                "duration_ms":{"type":"integer","minimum":1,"maximum":31622400000_i64}
            })),
        ]}),
    }
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum Request {
    Get,
    Install {
        expected_revision: i64,
        gate: Receipt,
        trial: Receipt,
    },
    Disable {
        expected_revision: i64,
    },
    IngestCheckerCost {
        receipt_id: uuid::Uuid,
        source_sha256: String,
        category: String,
        duration_ms: i64,
    },
}

pub async fn execute(
    pool: &SqlitePool,
    params: Value,
    principal: &auth::Principal,
) -> Result<Value> {
    let request = serde_json::from_value(params).map_err(|_| anyhow!("p114_invalid_request"))?;
    let now = Utc::now();
    match request {
        Request::Get => p114_rollout::status(pool, principal).await,
        Request::Install {
            expected_revision,
            gate,
            trial,
        } => {
            let revision =
                p114_rollout::install(pool, principal, expected_revision, &gate, &trial, now)
                    .await?;
            Ok(json!({"revision":revision}))
        }
        Request::Disable { expected_revision } => {
            let revision = p114_rollout::disable(pool, principal, expected_revision, now).await?;
            Ok(json!({"revision":revision}))
        }
        Request::IngestCheckerCost {
            receipt_id,
            source_sha256,
            category,
            duration_ms,
        } => {
            let receipt = CheckerCostReceipt {
                receipt_id,
                source_sha256,
                category,
                duration_ms,
            };
            p114_rollout::ingest_checker_cost(pool, principal, receipt, now).await?;
            Ok(json!({"receipt_id":receipt_id}))
        }
    }
}

pub fn error_response(
    id: Option<Value>,
    error: &anyhow::Error,
) -> Option<crate::protocol::JsonRpcResponse> {
    let code = error.to_string();
    let code = match code.as_str() {
        "p114_global_operator_required"
        | "p114_admission_revision_conflict"
        | "p114_invalid_request"
        | "p114_invalid_checker_cost_receipt"
        | "p114_checker_cost_receipt_conflict"
        | "p114_receipt_digest_mismatch"
        | "p114_receipt_stale_or_wrong_build"
        | "p114_receipt_invalid"
        | "p114_stock_writer_restore_unproven"
        | "p114_current_coverage_or_write_authority_invalid"
        | "p114_draft_base_or_input_generation_stale"
        | "p114_accepted_bundle_mixed_or_publication_unproven"
        | "p114_provider_repair_mode_unsafe"
        | "p114_behavioral_gate_or_trial_evidence_missing"
        | "p114_sensitive_diagnostic_reflection" => code,
        _ => return None,
    };
    Some(crate::protocol::JsonRpcResponse::error_with_data(
        id,
        -32009,
        code.clone(),
        json!({"code":code}),
    ))
}
