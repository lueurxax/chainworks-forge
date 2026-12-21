#[path = "src/review_storage_activation/fingerprint.rs"]
mod fingerprint;

fn main() -> anyhow::Result<()> {
    // Resolve the package being built even if a managed cache contains a
    // previously compiled build script from another checkout.
    let manifest = std::env::var_os("CARGO_MANIFEST_DIR").expect("Cargo manifest directory");
    let root = std::path::Path::new(&manifest)
        .ancestors()
        .nth(3)
        .unwrap();
    // Bind privileged native attestation to the harness and sources actually built.
    // A changed writable harness cannot attest an already-signed executable.
    for directory in [
        "control-plane",
        "scripts",
        "Chainworks Forge/Resources/LaunchDaemons/com.chainworks.forge.daemon.plist",
        "docs/evidence/review-storage/postgres-transition/postgresql-reference-v1.json",
        "docs/evidence/2026-12-08-p117/native-cutover/source_fixture.py",
        "docs/evidence/2026-12-08-p117/native-cutover/peer.py",
        "docs/evidence/rollout-contract/p114-rollout-contract.json",
        "docs/evidence/rollout-contract/review-storage/rollout-contract.json",
        "docs/evidence/rollout-contract/review-storage/failure-cases.fixture.json",
        "docs/evidence/rollout-contract/review-storage/operator-readback.fixture.json",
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
