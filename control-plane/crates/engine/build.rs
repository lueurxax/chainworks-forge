#[path = "src/review_storage_activation/fingerprint.rs"]
mod fingerprint;

fn main() -> anyhow::Result<()> {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(3)
        .unwrap();
    // Bind privileged native attestation to the harness and sources actually built.
    // A changed writable harness cannot attest an already-signed executable.
    for directory in [
        "control-plane",
        "scripts",
        "docs/evidence/2026-12-08-p117/native-cutover",
        "docs/evidence/2026-12-08-p117/db",
        "docs/evidence/2026-12-08-p117/native",
        "docs/evidence/2026-12-08-p117/replay",
        "docs/evidence/rollout-contract/p114-rollout-contract.json",
        "docs/evidence/rollout-contract/negative/p114-unproven-recovery.json",
        "docs/evidence/rollout-contract/operator-readback/p114-full-surface.fixture.json",
    ] {
        println!("cargo:rerun-if-changed={}", root.join(directory).display());
    }
    println!(
        "cargo:rustc-env=CHAINWORKS_REVIEW_STORAGE_COMPILED_SOURCE={}",
        fingerprint::source_fingerprint(root)?
    );
    Ok(())
}
