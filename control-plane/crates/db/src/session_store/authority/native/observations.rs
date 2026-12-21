//! Preserve the exact request, denial and runtime observations as separate
//! updates. Neither observation grants provider or source access.
use super::Tx;
use anyhow::{ensure, Result};
use domain::ids::AgentExecutionId;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sqlx::PgConnection;

#[derive(Serialize, Deserialize)]
#[serde(untagged, deny_unknown_fields)]
pub(crate) enum Observation {
    Provenance {
        backend_profile_id: Option<String>,
        requested_mcp_extensions_json: Option<String>,
        predicted_mcp_extensions_json: Option<String>,
        predicted_mcp_runtime_ids_json: Option<String>,
        denied_mcp_extensions_json: Option<String>,
        mcp_blocking_issues_json: Option<String>,
    },
    Actual {
        actual_mcp_extensions_json: Option<String>,
        actual_mcp_runtime_ids_json: Option<String>,
        actual_mcp_observation_json: Option<String>,
        mcp_session_startup_latency_ms: Option<i64>,
    },
}

impl Observation {
    pub(crate) async fn record(self, mut tx: Tx, id: AgentExecutionId) -> Result<()> {
        let document = serde_json::to_string(&self)?;
        let updated=sqlx::query(
            "UPDATE public.publication_guards SET facts=facts || $3::jsonb
             WHERE store_id=$1 AND relation='control_agent_executions' AND identity=$2 AND facts->>'id'=$2")
            .bind(&tx.id).bind(id.to_string()).bind(document)
            .execute(&mut *tx.pg).await?;
        ensure!(
            updated.rows_affected() == 1,
            "mcp_observation_owner_missing"
        );
        tx.commit(None).await
    }
}
