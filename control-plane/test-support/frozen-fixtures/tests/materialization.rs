use sha2::{Digest, Sha256};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

const LEGACY: &str =
    "control-plane/crates/workflow/tests/fixtures/agent_context/security_prepush_catalog_v2.json";
const MCP: &str = "control-plane/crates/domain/tests/fixtures/xcode_contract/mcp-2025-06-18.json";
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
    let raw = fs::read(root.join(SOURCES).join("operator-readback.sha256.json")).unwrap();
    assert_eq!(
        format!("{:x}", Sha256::digest(&raw)),
        "49e91223ad59fcedc4b526ff39145cd43994c5842eb21c8cb67808ece838d456"
    );
    let pins: std::collections::BTreeMap<String, String> = serde_json::from_slice(&raw).unwrap();
    assert_eq!(pins.len(), 47);
    for (path, expected) in pins {
        assert_eq!(
            format!("{:x}", Sha256::digest(fs::read(root.join(&path)).unwrap())),
            expected,
            "{path}"
        );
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
    let pins: std::collections::BTreeMap<String, String> = serde_json::from_slice(
        &fs::read(root.join(SOURCES).join("operator-readback.sha256.json")).unwrap(),
    )
    .unwrap();
    let paths = pins.keys().collect::<Vec<_>>();
    fs::remove_file(root.join(paths[0])).unwrap();
    fs::write(root.join(paths[1]), "corrupt operator output").unwrap();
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
        fs::read(root.join("control-plane/crates/domain/tests/fixtures/xcode_contract/mcp-2024-11-05.json"))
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

fn operator_fault(root: &Path, kind: &str) -> &'static str {
    let mut path = root.join(SOURCES).join("operator-readback-templates.json");
    let mut source: serde_yaml::Value = serde_yaml::from_slice(&fs::read(&path).unwrap()).unwrap();
    let last = source["fixtures"]
        .as_mapping()
        .unwrap()
        .keys()
        .last()
        .unwrap()
        .as_str()
        .unwrap()
        .to_owned();
    let expected = match kind {
        "schema" => {
            source["schema_version"] = "unsupported".into();
            "unsupported frozen fixture schema"
        }
        "unknown" | "cycle" | "collision" | "data" => {
            let (node, definition, error) = match kind {
                "unknown" => (r#"{"$use":"missing"}"#, "{}", "unknown fixture template"),
                "cycle" => (
                    r#"{"$use":"fault"}"#,
                    r#"{"$include:fault":{}}"#,
                    "fixture template cycle",
                ),
                "collision" => (
                    r#"{"$include:fault":{},"duplicate":2}"#,
                    r#"{"duplicate":1}"#,
                    "duplicate expanded fixture field",
                ),
                _ => ("{}", "{}", "frozen fixture checksum mismatch"),
            };
            source["templates"]["fault"] = serde_yaml::from_str(definition).unwrap();
            source["fixtures"][last.as_str()] = serde_yaml::from_str(node).unwrap();
            error
        }
        "layout" | "pin" | "inventory" => {
            path = root.join(SOURCES).join(if kind == "layout" {
                "operator-readback-layout.json"
            } else {
                "operator-readback.sha256.json"
            });
            source = serde_yaml::from_slice(&fs::read(&path).unwrap()).unwrap();
            if kind == "inventory" {
                source.as_mapping_mut().unwrap().shift_remove(last.as_str());
                "frozen fixture inventory mismatch"
            } else {
                if kind == "layout" {
                    let newline = source[last.as_str()]["newline"].as_bool().unwrap_or(true);
                    source[last.as_str()]["newline"] = (!newline).into();
                } else {
                    source[last.as_str()] = "0".repeat(64).into();
                }
                "frozen fixture checksum mismatch"
            }
        }
        _ => unreachable!(),
    };
    fs::write(path, serde_json::to_vec_pretty(&source).unwrap()).unwrap();
    expected
}

#[test]
fn late_operator_faults_preserve_every_existing_and_missing_output() {
    for kind in [
        "schema",
        "unknown",
        "cycle",
        "collision",
        "data",
        "layout",
        "pin",
        "inventory",
    ] {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path();
        prepare(root);
        let source: serde_yaml::Value = serde_yaml::from_slice(
            &fs::read(root.join(SOURCES).join("operator-readback-templates.json")).unwrap(),
        )
        .unwrap();
        let mut paths = vec![root.join(LEGACY), root.join(MCP)];
        paths.extend(
            source["fixtures"]
                .as_mapping()
                .unwrap()
                .keys()
                .map(|name| root.join(name.as_str().unwrap())),
        );
        assert_eq!(paths.len(), 49);
        for (index, path) in paths.iter().enumerate().filter(|(index, _)| index % 2 == 0) {
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, format!("sentinel {index}")).unwrap();
        }
        let before = paths
            .iter()
            .map(|path| fs::read(path).ok())
            .collect::<Vec<_>>();
        let expected = operator_fault(root, kind);
        let error = frozen_fixtures::materialize(root).unwrap_err().to_string();
        assert!(error.contains(expected), "{kind}: {error}");
        for (path, bytes) in paths.iter().zip(&before) {
            assert_eq!(fs::read(path).ok(), *bytes, "{kind}: {}", path.display());
        }
        assert!(!root.join(MCP).parent().unwrap().exists(), "{kind}");
    }
}

#[test]
fn changed_legacy_capture_with_bad_operator_data_preserves_canonical_files() {
    for kind in ["unknown", "layout", "pin"] {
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
        let expected = operator_fault(root, kind);
        let paths = frozen_fixtures::watched_paths(root);
        assert_eq!(paths.len(), 55);
        let before = paths
            .iter()
            .map(|path| fs::read(path).unwrap())
            .collect::<Vec<_>>();
        let error = frozen_fixtures::record_legacy(root, captured.as_bytes())
            .unwrap_err()
            .to_string();
        assert!(error.contains(expected), "{kind}: {error}");
        for (path, bytes) in paths.iter().zip(&before) {
            assert_eq!(
                fs::read(path).unwrap(),
                *bytes,
                "{kind}: {}",
                path.display()
            );
        }
    }
}

fn capture_outputs(root: &Path) -> Vec<PathBuf> {
    let pins: std::collections::BTreeMap<String, String> = serde_json::from_slice(
        &fs::read(root.join(SOURCES).join("operator-readback.sha256.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(pins.len(), 47);
    let mut paths = vec![root.join(LEGACY), root.join(MCP)];
    paths.extend(pins.keys().map(|name| root.join(name)));
    assert_eq!(paths.len(), 49);
    paths
}

fn capture_fault(root: &Path, kind: &str) -> &'static str {
    let path = root.join(SOURCES).join("mcp-2025-06-18.yaml");
    if kind == "missing" {
        fs::remove_file(path).unwrap();
        return "";
    }
    if kind == "yaml" {
        fs::write(path, "broken: [").unwrap();
        return "";
    }
    let mut source: serde_yaml::Value = serde_yaml::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert_eq!(
        source["schema_version"],
        "legacy_captures_frozen_templates_v1"
    );
    let expected = match kind {
        "schema" => {
            source["schema_version"] = "legacy_captures_frozen_templates_v2".into();
            "unsupported historical fixture source schema"
        }
        "templates" => {
            source["templates"] = serde_yaml::Value::Null;
            "historical fixture templates required"
        }
        "capture" => {
            source.as_mapping_mut().unwrap().shift_remove("capture");
            "historical fixture capture required"
        }
        "unknown" | "cycle" | "collision" | "use-type" => {
            let (node, definition, error) = match kind {
                "unknown" => (r#"{"$use":"missing"}"#, "{}", "unknown fixture template"),
                "cycle" => (
                    r#"{"$use":"fault"}"#,
                    r#"{"$include:fault":{}}"#,
                    "fixture template cycle",
                ),
                "collision" => (
                    r#"{"$include:fault":{},"duplicate":2}"#,
                    r#"{"duplicate":1}"#,
                    "duplicate expanded fixture field",
                ),
                _ => (r#"{"$use":[]}"#, "{}", "fixture string required"),
            };
            source["templates"]["fault"] = serde_yaml::from_str(definition).unwrap();
            source["capture"] = serde_yaml::from_str(node).unwrap();
            error
        }
        "data" => {
            source["capture"]["scope"] = "unexpected_capture".into();
            "historical fixture checksum mismatch"
        }
        _ => unreachable!(),
    };
    fs::write(path, serde_yaml::to_string(&source).unwrap()).unwrap();
    expected
}

#[test]
fn late_capture_faults_preserve_all_outputs_and_both_authoring_paths() {
    for kind in [
        "missing",
        "yaml",
        "schema",
        "templates",
        "capture",
        "unknown",
        "cycle",
        "collision",
        "use-type",
        "data",
    ] {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path();
        prepare(root);
        frozen_fixtures::materialize(root).unwrap();
        let original = fs::read_to_string(root.join(LEGACY)).unwrap();
        let changed = original.replace(
            "465fa72a880333347fbc0988f788f0f82d8b2523",
            "explicit-reviewable-historical-capture",
        );
        assert_ne!(original, changed);
        for (index, path) in capture_outputs(root).iter().enumerate() {
            if index % 2 == 0 {
                fs::write(path, format!("sentinel {index}")).unwrap();
            } else {
                fs::remove_file(path).unwrap();
            }
        }
        let expected = capture_fault(root, kind);
        let paths = frozen_fixtures::watched_paths(root);
        assert_eq!(paths.len(), 55);
        let before = paths
            .iter()
            .map(|path| fs::read(path).ok())
            .collect::<Vec<_>>();
        for capture in [None, Some(original.as_bytes()), Some(changed.as_bytes())] {
            let result = match capture {
                None => frozen_fixtures::materialize(root),
                Some(bytes) => frozen_fixtures::record_legacy(root, bytes),
            };
            let error = result.unwrap_err().to_string();
            assert!(error.contains(expected), "{kind}: {error}");
            for (path, bytes) in paths.iter().zip(&before) {
                assert_eq!(fs::read(path).ok(), *bytes, "{kind}: {}", path.display());
            }
        }
    }
}

#[test]
fn ordinary_recapture_preserves_mcp_owner_and_all_cold_and_warm_outputs() {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path();
    prepare(root);
    frozen_fixtures::materialize(root).unwrap();
    check_outputs(root);
    let mcp_source = root.join(SOURCES).join("mcp-2025-06-18.yaml");
    let original_source = fs::read(&mcp_source).unwrap();
    let outputs = capture_outputs(root);
    let mut expected = outputs
        .iter()
        .map(|path| fs::read(path).unwrap())
        .collect::<Vec<_>>();
    let captured = String::from_utf8(expected[0].clone()).unwrap().replace(
        "465fa72a880333347fbc0988f788f0f82d8b2523",
        "explicit-reviewable-historical-capture",
    );
    assert_ne!(captured.as_bytes(), expected[0].as_slice());
    frozen_fixtures::record_legacy(root, captured.as_bytes()).unwrap();
    let source: serde_yaml::Value = serde_yaml::from_slice(
        &fs::read(root.join(SOURCES).join("legacy-catalog-v2.yaml")).unwrap(),
    )
    .unwrap();
    assert_eq!(
        source["schema_version"],
        "security_prepush_catalog_v2_fixture_v1"
    );
    assert!(source.get("capture").is_none());
    assert!(source.get("templates").is_none());
    assert_eq!(fs::read(&mcp_source).unwrap(), original_source);
    expected[0] = captured.into_bytes();
    for path in &outputs {
        fs::remove_file(path).unwrap();
    }
    frozen_fixtures::materialize(root).unwrap();
    let times = outputs
        .iter()
        .map(|path| fs::metadata(path).unwrap().modified().unwrap())
        .collect::<Vec<_>>();
    frozen_fixtures::materialize(root).unwrap();
    for ((path, bytes), modified) in outputs.iter().zip(expected).zip(times) {
        assert_eq!(fs::read(path).unwrap(), bytes, "{}", path.display());
        assert_eq!(fs::metadata(path).unwrap().modified().unwrap(), modified);
    }
    assert_eq!(fs::read(mcp_source).unwrap(), original_source);
}
