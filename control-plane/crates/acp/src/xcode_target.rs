//! Historical IDE target DTOs retained for stored diagnostics and readback.
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct XcodeTargetSelectionInput {
    pub workspace_root: String,
    #[serde(default)]
    pub runtime_profile_id: Option<String>,
    #[serde(default)]
    pub xcode_pid_selector: Option<String>,
    #[serde(default)]
    pub permission_profile_id: Option<String>,
    pub broker_contract_hash: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostProbeContext {
    #[serde(default)]
    pub expected_gui_uid: Option<u32>,
    #[serde(default)]
    pub operator_home: Option<String>,
    #[serde(default)]
    pub darwin_tmpdir: Option<String>,
    #[serde(default)]
    pub developer_dir: Option<String>,
    #[serde(default)]
    pub candidate_xcodes: Vec<XcodeProcessCandidate>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct XcodeProcessCandidate {
    pub pid: i64,
    pub uid: u32,
    #[serde(default)]
    pub workspace_identity: Option<String>,
    #[serde(default)]
    pub app_path: Option<String>,
    #[serde(default)]
    pub developer_dir: Option<String>,
    #[serde(default)]
    pub operator_home: Option<String>,
    #[serde(default)]
    pub darwin_tmpdir: Option<String>,
    #[serde(default = "default_alive")]
    pub alive: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct XcodeTargetSnapshot {
    pub xcode_pid: i64,
    pub workspace_identity: String,
    pub developer_dir: String,
    pub operator_home: String,
    pub darwin_tmpdir: String,
    pub selection_confidence: XcodeTargetSelectionConfidence,
    #[serde(default)]
    pub runtime_profile_id: Option<String>,
    #[serde(default)]
    pub permission_profile_id: Option<String>,
    pub broker_contract_hash: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum XcodeTargetSelectionConfidence {
    ExplicitPid,
    WorkspaceMatch,
    SingleLiveFallback,
}

fn default_alive() -> bool {
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn historical_target_snapshot_preserves_complete_wire_shape() {
        let wire = serde_json::json!({
            "xcode_pid": 42,
            "workspace_identity": "/workspace",
            "developer_dir": "/Applications/Xcode.app/Contents/Developer",
            "operator_home": "/Users/gui",
            "darwin_tmpdir": "/var/folders/gui/T/",
            "selection_confidence": "explicit_pid",
            "runtime_profile_id": "runtime-profile",
            "permission_profile_id": "permission-profile",
            "broker_contract_hash": "contract-hash"
        });
        let snapshot: XcodeTargetSnapshot = serde_json::from_value(wire.clone()).unwrap();
        assert_eq!(serde_json::to_value(snapshot).unwrap(), wire);
        for confidence in ["explicit_pid", "workspace_match", "single_live_fallback"] {
            let parsed: XcodeTargetSelectionConfidence =
                serde_json::from_value(confidence.into()).unwrap();
            assert_eq!(serde_json::to_value(parsed).unwrap(), confidence);
        }
    }

    #[test]
    fn historical_host_probe_defaults_remain_readable() {
        let host: HostProbeContext = serde_json::from_value(serde_json::json!({})).unwrap();
        assert!(host.candidate_xcodes.is_empty());
        assert_eq!(host.expected_gui_uid, None);
        let candidate: XcodeProcessCandidate = serde_json::from_value(serde_json::json!({
            "pid": 42, "uid": 501
        }))
        .unwrap();
        assert!(candidate.alive);
        assert_eq!(candidate.workspace_identity, None);
        let input: XcodeTargetSelectionInput = serde_json::from_value(serde_json::json!({
            "workspace_root": "/workspace", "broker_contract_hash": "historical"
        }))
        .unwrap();
        assert_eq!(input.xcode_pid_selector, None);
        assert_eq!(input.runtime_profile_id, None);
        assert_eq!(input.permission_profile_id, None);
    }
}
