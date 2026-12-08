use sha2::{Digest, Sha256};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

const LEGACY: &str =
    "control-plane/crates/workflow/tests/fixtures/agent_context/security_prepush_catalog_v2.json";
const MCP: &str = "docs/evidence/xcode-headless-contract-2026-09-19/mcp-2025-06-18.json";
const SOURCES: &str = "control-plane/test-support/frozen-fixtures/sources";

mod build_script {
    include!("../build.rs");
    pub(super) fn run() {
        main();
    }
}

fn repository() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(3)
        .unwrap()
        .to_owned()
}

fn prepare(root: &Path) {
    fs::create_dir_all(root.join(SOURCES)).unwrap();
    for entry in fs::read_dir(repository().join(SOURCES)).unwrap() {
        let entry = entry.unwrap();
        fs::copy(entry.path(), root.join(SOURCES).join(entry.file_name())).unwrap();
    }
}

fn check_outputs(root: &Path) {
    for (path, expected) in [
        (
            LEGACY,
            "c8c4ef56492a1d996db2725e20dd6aa9a8ab1f67d45fc3e2fa0c7b49a2369417",
        ),
        (
            MCP,
            "e00d534d7dbbc705ecc2211da80759281d8f42f423c408f67529a535723ab020",
        ),
    ] {
        let bytes = fs::read(root.join(path)).unwrap();
        assert_eq!(format!("{:x}", Sha256::digest(bytes)), expected, "{path}");
    }
}

fn cli(root: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_materialize-frozen-fixtures"));
    command.arg("--root").arg(root);
    command
}

#[test]
fn actual_build_entrypoint_uses_each_live_manifest_root_and_source() {
    if std::env::var_os("CHAINWORKS_FROZEN_BUILD_CHILD").is_some() {
        build_script::run();
        return;
    }
    let temporary = tempfile::tempdir().unwrap();
    for name in ["first", "second", "tampered"] {
        let root = temporary.path().join(name);
        prepare(&root);
        if name == "tampered" {
            let path = root.join(SOURCES).join("mcp-2025-06-18.yaml");
            let source = fs::read_to_string(&path).unwrap();
            let changed = source.replace("metadata_only_no_tools_call", "unexpected_capture");
            assert_ne!(source, changed);
            fs::write(path, changed).unwrap();
        }
        let result = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "actual_build_entrypoint_uses_each_live_manifest_root_and_source",
            ])
            .env(
                "CARGO_MANIFEST_DIR",
                root.join("control-plane/test-support/frozen-fixtures"),
            )
            .env("CHAINWORKS_FROZEN_BUILD_CHILD", "1")
            .output()
            .unwrap();
        if name == "tampered" {
            assert!(!result.status.success());
            assert!(!root.join(LEGACY).exists());
            assert!(!root.join(MCP).exists());
        } else {
            assert!(result.status.success(), "{result:?}");
            check_outputs(&root);
        }
    }
}

#[test]
fn cli_is_concurrent_and_repairs_missing_or_corrupted_outputs() {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path().join("checkout with spaces");
    prepare(&root);
    let workers = (0..8)
        .map(|_| cli(&root).spawn().unwrap())
        .collect::<Vec<_>>();
    for mut worker in workers {
        assert!(worker.wait().unwrap().success());
    }
    check_outputs(&root);
    fs::remove_file(root.join(LEGACY)).unwrap();
    fs::write(root.join(MCP), "corrupt output").unwrap();
    assert!(cli(&root).status().unwrap().success());
    check_outputs(&root);
}

#[test]
fn writes_are_idempotent_and_preserve_existing_temporary_files() {
    let temporary = tempfile::tempdir().unwrap();
    prepare(temporary.path());
    let parent = temporary.path().join(LEGACY).parent().unwrap().to_owned();
    fs::create_dir_all(&parent).unwrap();
    let stale = parent.join(format!(".frozen-fixture-{}-0", std::process::id()));
    fs::write(&stale, "do not remove another writer's temporary").unwrap();
    frozen_fixtures::materialize(temporary.path()).unwrap();
    assert_eq!(
        fs::read_to_string(stale).unwrap(),
        "do not remove another writer's temporary"
    );
    let paths = [temporary.path().join(LEGACY), temporary.path().join(MCP)];
    let times = paths
        .each_ref()
        .map(|path| fs::metadata(path).unwrap().modified().unwrap());
    frozen_fixtures::materialize(temporary.path()).unwrap();
    for (path, modified) in paths.iter().zip(times) {
        assert_eq!(fs::metadata(path).unwrap().modified().unwrap(), modified);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(path).unwrap().permissions().mode() & 0o777,
                0o644
            );
        }
    }
    check_outputs(temporary.path());
}

#[test]
fn invalid_sources_never_rewrite_either_output() {
    let temporary = tempfile::tempdir().unwrap();
    prepare(temporary.path());
    for path in [LEGACY, MCP] {
        let path = temporary.path().join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, "existing output").unwrap();
    }
    let path = temporary.path().join(SOURCES).join("mcp-2025-06-18.yaml");
    let source = fs::read_to_string(&path).unwrap();
    for corrupted in [
        "broken: [".to_owned(),
        source.replace("metadata_only_no_tools_call", "changed"),
    ] {
        fs::write(&path, corrupted).unwrap();
        assert!(frozen_fixtures::materialize(temporary.path()).is_err());
        for path in [LEGACY, MCP] {
            assert_eq!(
                fs::read_to_string(temporary.path().join(path)).unwrap(),
                "existing output"
            );
        }
    }
}

#[test]
fn recording_identical_capture_preserves_anchors_pins_and_timestamps() {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path();
    prepare(root);
    frozen_fixtures::materialize(root).unwrap();
    let paths = frozen_fixtures::watched_paths(root);
    let before = paths
        .iter()
        .map(|path| {
            (
                fs::read(path).unwrap(),
                fs::metadata(path).unwrap().modified().unwrap(),
            )
        })
        .collect::<Vec<_>>();
    frozen_fixtures::record_legacy(root, &fs::read(root.join(LEGACY)).unwrap()).unwrap();
    for (path, (bytes, modified)) in paths.iter().zip(before) {
        assert_eq!(fs::read(path).unwrap(), bytes);
        assert_eq!(fs::metadata(path).unwrap().modified().unwrap(), modified);
    }
}

#[test]
fn explicit_record_persists_a_new_capture_before_materializing_it() {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path();
    prepare(root);
    frozen_fixtures::materialize(root).unwrap();
    let original = fs::read_to_string(root.join(LEGACY)).unwrap();
    let captured = original.replace(
        "465fa72a880333347fbc0988f788f0f82d8b2523",
        "explicit-reviewable-historical-capture",
    );
    assert_ne!(original, captured);
    frozen_fixtures::record_legacy(root, captured.as_bytes()).unwrap();
    assert_eq!(fs::read(root.join(LEGACY)).unwrap(), captured.as_bytes());
    let manifest: serde_json::Value =
        serde_json::from_slice(&fs::read(root.join(SOURCES).join("sha256.json")).unwrap()).unwrap();
    assert_eq!(
        manifest["legacy-catalog-v2.yaml"],
        format!("{:x}", Sha256::digest(&captured))
    );
    fs::remove_file(root.join(LEGACY)).unwrap();
    frozen_fixtures::materialize(root).unwrap();
    assert_eq!(fs::read(root.join(LEGACY)).unwrap(), captured.as_bytes());
    assert_eq!(
        fs::read(root.join(MCP)).unwrap(),
        fs::read(repository().join(MCP)).unwrap()
    );
}

#[test]
fn invalid_authoring_input_never_changes_canonical_files_or_outputs() {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path();
    prepare(root);
    frozen_fixtures::materialize(root).unwrap();
    let paths = frozen_fixtures::watched_paths(root);
    let before = paths
        .iter()
        .map(|path| fs::read(path).unwrap())
        .collect::<Vec<_>>();
    let compact = serde_json::to_vec(
        &serde_json::from_slice::<serde_json::Value>(&fs::read(root.join(LEGACY)).unwrap())
            .unwrap(),
    )
    .unwrap();
    for invalid in [
        b"broken: [".as_slice(),
        b"{}".as_slice(),
        compact.as_slice(),
    ] {
        assert!(frozen_fixtures::record_legacy(root, invalid).is_err());
        for (path, bytes) in paths.iter().zip(&before) {
            assert_eq!(fs::read(path).unwrap(), *bytes);
        }
    }
}

#[test]
fn historical_python_entrypoint_bootstraps_2025_before_2024_without_nested_cargo() {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path();
    prepare(root);
    fs::create_dir(root.join("scripts")).unwrap();
    for name in [
        "materialize-xcode-historical-capture.py",
        "materialize-frozen-fixtures",
    ] {
        fs::copy(
            repository().join("scripts").join(name),
            root.join("scripts").join(name),
        )
        .unwrap();
    }
    let result = Command::new("python3")
        .arg(root.join("scripts/materialize-xcode-historical-capture.py"))
        .env(
            "CHAINWORKS_FROZEN_FIXTURES_BIN",
            env!("CARGO_BIN_EXE_materialize-frozen-fixtures"),
        )
        .env("CARGO", "must-never-be-executed")
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    check_outputs(root);
    let original_2024 =
        fs::read(root.join("docs/evidence/xcode-headless-contract-2026-09-19/mcp-2024-11-05.json"))
            .unwrap();
    assert_eq!(
        format!("{:x}", Sha256::digest(original_2024)),
        "8f6c31fbccae1cac96e10f6018724bf57534b4cbae7226fcc9c7e0d5302981a0"
    );
    fs::remove_file(root.join(MCP)).unwrap();
    let result = Command::new(root.join("scripts/materialize-frozen-fixtures"))
        .env_remove("CHAINWORKS_FROZEN_FIXTURES_BIN")
        .env("CARGO", "must-never-be-executed")
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(2));
    assert!(!root.join(MCP).exists());
}
