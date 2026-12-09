use sha2::{Digest, Sha384};
use std::{fs, path::Path, process::Command};

mod build_script {
    include!("../build.rs");

    pub(super) fn run() {
        main();
    }
}

mod cli {
    include!("../src/bin/materialize-migrations.rs");

    pub(super) fn run() {
        main().unwrap();
    }
}

fn copy_sources(source: &Path, destination: &Path) {
    fs::create_dir_all(destination).unwrap();
    for entry in fs::read_dir(source).unwrap() {
        let entry = entry.unwrap();
        let target = destination.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_sources(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), target).unwrap();
        }
    }
}

fn check_relocated_entrypoint(test_name: &str, run: fn(), records: bool) {
    if std::env::var_os("CHAINWORKS_TEST_MATERIALIZER_CHILD").is_some() {
        run();
        return;
    }

    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("migration-sources");
    let workspace = tempfile::tempdir().unwrap();
    for checkout in ["first", "second"] {
        let checkout = workspace.path().join(checkout);
        let root = checkout.join("db");
        copy_sources(&source, &root.join("migration-sources"));
        fs::create_dir(root.join("migrations")).unwrap();
        let output = checkout.join("generated");
        fs::create_dir(&output).unwrap();
        if records {
            let package = source.parent().unwrap();
            copy_sources(&package.join("../domain/src"), &checkout.join("domain/src"));
            copy_sources(&package.join("src"), &root.join("src"));
            let records = output.join("record-adapters");
            fs::create_dir(&records).unwrap();
            fs::write(records.join("obsolete.rs"), "stale owned output").unwrap();
        }
        let result = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", test_name])
            .env("CARGO_MANIFEST_DIR", &root)
            .env("OUT_DIR", &output)
            .env("CHAINWORKS_TEST_MATERIALIZER_CHILD", "1")
            .output()
            .unwrap();
        assert!(result.status.success(), "{result:?}");
        if records {
            assert!(!output.join("record-adapters/obsolete.rs").exists());
            assert_eq!(
                fs::read_dir(output.join("record-adapters"))
                    .unwrap()
                    .count(),
                32
            );
            for (file, insert) in [
                ("routing_receipts.rs", "insert_routing_receipt_query"),
                ("system_executions.rs", "insert_system_execution_query"),
                (
                    "dynamic_materialization.rs",
                    "insert_dynamic_materialization_record_query",
                ),
            ] {
                let adapter =
                    fs::read_to_string(output.join("record-adapters").join(file)).unwrap();
                assert!(adapter.contains(&format!("fn {insert}<'a>")), "{file}");
                assert!(
                    !adapter.contains("fn parse_row("),
                    "write-only adapter: {file}"
                );
            }
        }
        let manifest = fs::read_to_string(source.join("sha384.txt")).unwrap();
        for entry in manifest.lines() {
            let (expected, name) = entry.split_once("  ").unwrap();
            let path = root.join("migrations").join(name);
            let bytes = fs::read(&path).unwrap_or_else(|error| {
                panic!(
                    "missing migration in {}: {name}: {error}",
                    checkout.display()
                )
            });
            assert_eq!(format!("{:x}", Sha384::digest(bytes)), expected, "{name}");
        }
    }
}

#[test]
fn compiled_build_script_materializes_the_current_cargo_package() {
    check_relocated_entrypoint(
        "compiled_build_script_materializes_the_current_cargo_package",
        build_script::run,
        true,
    );
}

#[test]
fn compiled_cli_materializes_the_current_cargo_package() {
    check_relocated_entrypoint(
        "compiled_cli_materializes_the_current_cargo_package",
        cli::run,
        false,
    );
}

#[test]
fn compiled_build_script_rejects_current_root_record_shape_drift() {
    if std::env::var_os("CHAINWORKS_TEST_MATERIALIZER_CHILD").is_some() {
        build_script::run();
        return;
    }
    let workspace = tempfile::tempdir().unwrap();
    let root = workspace.path().join("db");
    let package = Path::new(env!("CARGO_MANIFEST_DIR"));
    copy_sources(
        &package.join("migration-sources"),
        &root.join("migration-sources"),
    );
    fs::create_dir(root.join("migrations")).unwrap();
    let output = workspace.path().join("generated");
    fs::create_dir(&output).unwrap();
    let domain = workspace.path().join("domain/src");
    copy_sources(&package.join("../domain/src"), &domain);
    copy_sources(&package.join("src"), &root.join("src"));
    let run = domain.join("run.rs");
    let source = fs::read_to_string(&run).unwrap();
    let changed = source.replace(
        "pub project_key: Option<String>",
        "pub project_key: Option<i64>",
    );
    assert_ne!(source, changed);
    fs::write(run, changed).unwrap();
    let result = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "compiled_build_script_rejects_current_root_record_shape_drift",
        ])
        .env("CARGO_MANIFEST_DIR", &root)
        .env("OUT_DIR", &output)
        .env("CHAINWORKS_TEST_MATERIALIZER_CHILD", "1")
        .output()
        .unwrap();
    assert!(!result.status.success());
    assert!(
        String::from_utf8_lossy(&result.stdout).contains("record shape changed")
            || String::from_utf8_lossy(&result.stderr).contains("record shape changed"),
        "{result:?}"
    );
}
