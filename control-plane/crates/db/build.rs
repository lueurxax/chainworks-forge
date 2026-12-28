#[path = "build-support/records.rs"]
mod records;

#[path = "src/review_context_fingerprint.rs"]
mod fingerprint;
use sha2::{Digest, Sha256};

fn main() -> anyhow::Result<()> {
    let package_root = std::path::PathBuf::from(
        std::env::var_os("CARGO_MANIFEST_DIR").expect("Cargo package root"),
    );
    println!("cargo:rerun-if-changed=migrations");
    println!("cargo:rerun-if-changed=migration-sources");
    println!("cargo:rerun-if-changed=build-support");
    records::generate(
        &package_root,
        &std::env::var_os("OUT_DIR")
            .map(std::path::PathBuf::from)
            .unwrap(),
    );
    // Cargo may reuse a compiled build script across checkouts. Bind the
    // fingerprint to the manifest of this invocation.
    let manifest = std::env::var_os("CARGO_MANIFEST_DIR").expect("Cargo manifest directory");
    let root = std::path::Path::new(&manifest)
        .ancestors()
        .nth(3)
        .unwrap();
    for relative in [
        "control-plane/Cargo.toml",
        "control-plane/Cargo.lock",
        "control-plane/crates",
        "scripts",
        "examples",
        "docs/reference",
        "control-plane/contracts/rollout/review-context",
    ] {
        println!("cargo:rerun-if-changed={}", root.join(relative).display());
    }
    let source = fingerprint::source_fingerprint(root)?;
    let mut digest = Sha256::new();
    digest.update(source.as_bytes());
    let compiler = std::process::Command::new(std::env::var("RUSTC")?)
        .args(["--version", "--verbose"])
        .output()?;
    anyhow::ensure!(compiler.status.success(), "cannot identify build compiler");
    digest.update(&compiler.stdout);

    let profile = std::env::var("PROFILE")?;
    let gate_profile = if profile == "debug" { "dev" } else { &profile };
    println!("cargo:rustc-env=CHAINWORKS_REVIEW_CONTEXT_GATE_PROFILE={gate_profile}");
    let mut settings: Vec<_> = std::env::vars()
        .filter(|(key, _)| {
            key.starts_with("CARGO_FEATURE_")
                || matches!(
                    key.as_str(),
                    "TARGET"
                        | "PROFILE"
                        | "OPT_LEVEL"
                        | "DEBUG"
                        | "CARGO_ENCODED_RUSTFLAGS"
                        | "RUSTC"
                )
        })
        .collect();
    settings.sort();
    for (key, value) in settings {
        digest.update(key.as_bytes());
        digest.update([0]);
        digest.update(value.as_bytes());
        digest.update([0]);
    }
    println!("cargo:rustc-env=CHAINWORKS_REVIEW_CONTEXT_COMPILED_SOURCE={source}");
    println!(
        "cargo:rustc-env=CHAINWORKS_REVIEW_CONTEXT_BUILD_ID={:x}",
        digest.finalize()
    );
    Ok(())
}
