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

fn check_relocated_entrypoint(test_name: &str, run: fn()) {
    if std::env::var_os("CHAINWORKS_TEST_MATERIALIZER_CHILD").is_some() {
        run();
        return;
    }

    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("migration-sources");
    let workspace = tempfile::tempdir().unwrap();
    for checkout in ["first", "second"] {
        let root = workspace.path().join(checkout);
        copy_sources(&source, &root.join("migration-sources"));
        fs::create_dir(root.join("migrations")).unwrap();
        let result = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", test_name])
            .env("CARGO_MANIFEST_DIR", &root)
            .env("CHAINWORKS_TEST_MATERIALIZER_CHILD", "1")
            .output()
            .unwrap();
        assert!(result.status.success(), "{result:?}");
        let manifest = fs::read_to_string(source.join("sha384.txt")).unwrap();
        for entry in manifest.lines() {
            let (expected, name) = entry.split_once("  ").unwrap();
            let path = root.join("migrations").join(name);
            let bytes = fs::read(&path)
                .unwrap_or_else(|error| panic!("missing migration in {checkout}: {name}: {error}"));
            assert_eq!(format!("{:x}", Sha384::digest(bytes)), expected, "{name}");
        }
    }
}

#[test]
fn compiled_build_script_materializes_the_current_cargo_package() {
    check_relocated_entrypoint(
        "compiled_build_script_materializes_the_current_cargo_package",
        build_script::run,
    );
}

#[test]
fn compiled_cli_materializes_the_current_cargo_package() {
    check_relocated_entrypoint(
        "compiled_cli_materializes_the_current_cargo_package",
        cli::run,
    );
}
