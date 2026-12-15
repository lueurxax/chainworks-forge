use serde::{Deserialize, Serialize};

crate::enum_text::impl_text_codec! {
    #[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum ToolchainSetupFailureReason {
        DiskFull => "mapping_setup_disk_full",
        PermissionDenied => "mapping_setup_permission_denied",
        Timeout => "mapping_setup_timeout",
        InvalidRoot => "mapping_setup_invalid_root",
        PathConflict => "mapping_setup_path_conflict",
        CleanupRegistrationFailed => "mapping_setup_cleanup_registration_failed",
        PathEscape => "mapping_setup_path_escape",
    }
    as_str(self);
    parse_error("Unknown ToolchainSetupFailureReason: ");
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolchainMappingSetupFailed {
    pub reason: ToolchainSetupFailureReason,
    pub family: String,
    pub detail: Option<String>,
}

impl ToolchainMappingSetupFailed {
    pub fn new(reason: ToolchainSetupFailureReason, family: impl Into<String>) -> Self {
        Self {
            reason,
            family: family.into(),
            detail: None,
        }
    }

    pub fn with_detail(mut self, detail: impl Into<String>) -> Self {
        self.detail = Some(detail.into());
        self
    }

    pub fn failure_kind_str() -> &'static str {
        "toolchain_mapping_setup_failed"
    }
}

impl std::fmt::Display for ToolchainMappingSetupFailed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "toolchain_mapping_setup_failed: family={}, reason={}",
            self.family, self.reason
        )?;
        if let Some(detail) = &self.detail {
            write!(f, ", detail={detail}")?;
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct XcodeRunScopeQueueTimeout {
    pub run_id: String,
    pub wait_ms: u64,
    pub deadline_ms: u64,
}

impl XcodeRunScopeQueueTimeout {
    pub fn failure_kind_str() -> &'static str {
        "xcode_run_scope_queue_timeout"
    }
}

impl std::fmt::Display for XcodeRunScopeQueueTimeout {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "xcode_run_scope_queue_timeout: run_id={}, waited_ms={}, deadline_ms={}",
            self.run_id, self.wait_ms, self.deadline_ms
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn p066_toolchain_setup_failure_reason_roundtrip() {
        use ToolchainSetupFailureReason as R;
        for r in [
            R::DiskFull,
            R::PermissionDenied,
            R::Timeout,
            R::InvalidRoot,
            R::PathConflict,
            R::CleanupRegistrationFailed,
            R::PathEscape,
        ] {
            assert_eq!(r.as_str().parse::<R>().unwrap(), r);
        }
    }

    #[test]
    fn p066_toolchain_mapping_setup_failed_display() {
        let s = ToolchainMappingSetupFailed::new(ToolchainSetupFailureReason::PathEscape, "xcode")
            .with_detail("../../../etc/passwd")
            .to_string();
        assert!(s.contains("toolchain_mapping_setup_failed") && s.contains("xcode"));
        assert!(s.contains("mapping_setup_path_escape"));
    }

    #[test]
    fn p066_xcode_queue_timeout_display_has_correct_kind() {
        let err = XcodeRunScopeQueueTimeout {
            run_id: "run-abc".into(),
            wait_ms: 300_001,
            deadline_ms: 300_000,
        };
        assert!(err.to_string().contains("xcode_run_scope_queue_timeout"));
        assert_eq!(
            XcodeRunScopeQueueTimeout::failure_kind_str(),
            "xcode_run_scope_queue_timeout"
        );
    }

    #[test]
    fn p066_setup_and_queue_timeout_failure_kinds_are_distinct() {
        assert_ne!(
            ToolchainMappingSetupFailed::failure_kind_str(),
            XcodeRunScopeQueueTimeout::failure_kind_str()
        );
    }
}
