// boundary-no-op: test harness deduplication only; boundary assertions and contract unchanged.
#![allow(dead_code)]

use std::path::PathBuf;

use acp::xcode_headless_host::{HostSnapshot, ServiceGeneration};

pub fn fixture_host_snapshot(
    operator_home: PathBuf,
    darwin_tmpdir: PathBuf,
    open_projects: Vec<PathBuf>,
) -> HostSnapshot {
    HostSnapshot {
        generation: ServiceGeneration {
            uid: acp::current_process_uid(),
            pid: 42,
            start_sec: 10,
            start_usec: 1,
            boot_id: "fixture-boot".into(),
            developer_dir: "/fixture/Developer".into(),
            executable: "/fixture/Xcode Service".into(),
            bundle_id: "com.apple.dt.mcp-server".into(),
            build: "fixture".into(),
            xcode_build: "27A266a".into(),
        },
        operator_home,
        account_name: "fixture".into(),
        darwin_tmpdir,
        open_projects,
    }
}
