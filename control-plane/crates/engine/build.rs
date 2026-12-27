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
        "control-plane/contracts/rollout/p114-rollout-contract.json",
        "control-plane/contracts/rollout/review-storage/rollout-contract.json",
        "control-plane/contracts/rollout/review-storage/failure-cases.fixture.json",
        "control-plane/contracts/rollout/review-storage/operator-readback.fixture.json",
        "control-plane/contracts/rollout/negative/p114-unproven-recovery.json",
        "control-plane/contracts/rollout/operator-readback/p114-full-surface.fixture.json",
    ] {
        println!("cargo:rerun-if-changed={}", root.join(directory).display());
    }
    println!(
        "cargo:rustc-env=CHAINWORKS_REVIEW_STORAGE_COMPILED_SOURCE={}",
        fingerprint::source_fingerprint(root)?
    );
    Ok(())
}
