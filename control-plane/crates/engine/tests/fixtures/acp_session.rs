use acp::adapters::claude::ClaudeAgentAdapter;
use acp::AcpRuntimeManager;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::Arc;

const PROTOCOL: &str = include_str!("../../../acp/tests/fixtures/protocol.py");

pub(super) fn write_script(path: &Path, scenario: &str) {
    std::fs::write(path, [PROTOCOL, "\n", scenario].concat()).unwrap();
    let mut mode = std::fs::metadata(path).unwrap().permissions();
    mode.set_mode(0o755);
    std::fs::set_permissions(path, mode).unwrap();
}

pub(super) fn runtime(path: &Path, scenario: &str) -> Arc<AcpRuntimeManager> {
    write_script(path, scenario);
    let adapter = ClaudeAgentAdapter::new_with_binary(path.to_str().unwrap());
    Arc::new(AcpRuntimeManager::new_with_adapters(vec![Arc::new(
        adapter,
    )]))
}

pub(super) fn output_contract(meta_root: &Path, name: &str, field: &str) -> serde_json::Value {
    serde_json::json!([{
        "output_name": name,
        "target_path": meta_root.join(format!("{name}.json")),
        "schema": {
            "contract_id": format!("{name}_v1"),
            "format": "json",
            "machine_format": "json",
            "validation_mode": "strict_structured",
            "normalized_artifact_name": name,
            "required_fields": [field]
        }
    }])
}
