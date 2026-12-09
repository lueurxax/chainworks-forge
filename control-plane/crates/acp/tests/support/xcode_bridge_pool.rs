use acp::{XcodeMcpBridgePoolConfig, XcodeRuntimeObservationSink};
use domain::ids::AgentExecutionId;
use domain::xcode_runtime::XcodeRuntimeObservationUpdate;
use std::time::Duration;
use tokio::sync::Mutex;

#[derive(Default)]
pub(super) struct CollectingSink {
    pub(super) updates: Mutex<Vec<XcodeRuntimeObservationUpdate>>,
}

#[async_trait::async_trait]
impl XcodeRuntimeObservationSink for CollectingSink {
    async fn append_xcode_runtime_observation(
        &self,
        _agent_execution_id: AgentExecutionId,
        update: XcodeRuntimeObservationUpdate,
    ) -> anyhow::Result<()> {
        self.updates.lock().await.push(update);
        Ok(())
    }
}

pub(super) fn config() -> XcodeMcpBridgePoolConfig {
    XcodeMcpBridgePoolConfig {
        pool_id: "fixture-pool".to_string(),
        base_url: "http://127.0.0.1:8123/xcode-mcp".to_string(),
        max_active_leases: 1,
        max_queued_leases: 0,
        queue_timeout: Duration::from_millis(0),
        spawn_init_timeout: Duration::from_secs(30),
        first_connect_timeout: Duration::from_secs(60),
        broker_disabled: false,
        tool_allowlists_by_hash: Default::default(),
    }
}
