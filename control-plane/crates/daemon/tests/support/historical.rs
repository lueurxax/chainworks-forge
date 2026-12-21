//! Resolve the test-only executable using Cargo's build receipt. Avoid
//! guessing a hash or reusing an older daemon from the shared target.
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

fn executable() -> &'static Path {
    static PATH: OnceLock<PathBuf> = OnceLock::new();
    PATH.get_or_init(|| {
        let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
        let mut build = Command::new(manifest.join("../../../scripts/cargo-managed"));
        build.current_dir(manifest).args([
            "test",
            "--no-run",
            "--offline",
            "--locked",
            "--message-format=json-render-diagnostics",
            "-p",
            "daemon",
            "--test",
            "historical_control",
        ]);
        if !cfg!(debug_assertions) {
            build.arg("--release");
        }
        let output = build.output().expect("build historical test process");
        assert!(
            output.status.success(),
            "historical control build failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        output
            .stdout
            .split(|byte| *byte == b'\n')
            .filter_map(|line| serde_json::from_slice::<serde_json::Value>(line).ok())
            .find_map(|message| {
                if message["reason"] == "compiler-artifact"
                    && message["target"]["name"] == "historical_control"
                    && message["target"]["kind"] == serde_json::json!(["test"])
                {
                    return message["executable"].as_str().map(PathBuf::from);
                }
                None
            })
            .expect("missing historical process build receipt")
    })
}

pub fn command(home: &Path) -> Command {
    let examples = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../examples");
    let mut command = Command::new(executable());
    command
        .env_clear()
        .current_dir(home)
        .env("PATH", "/usr/bin:/bin")
        .env("MODE", "test")
        .env("TMPDIR", home)
        .env(
            "CHAINWORKS_REVIEW_STORAGE_TEST_CONFIG",
            home.join("isolated-postgres.json"),
        )
        .env("HOME", home)
        .env("AGENT_CATALOG_PATH", examples.join("agents/agents.yaml"))
        .env(
            "STEWARD_CONFIG_PATH",
            examples.join("steward/steward_config.yaml"),
        );
    command
}
