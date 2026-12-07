#[path = "build-support/materialize.rs"]
mod historical_migrations;

fn main() {
    let root = std::path::PathBuf::from(
        std::env::var_os("CARGO_MANIFEST_DIR").expect("Cargo package root"),
    );
    println!("cargo:rerun-if-changed=migrations");
    println!("cargo:rerun-if-changed=migration-sources");
    println!("cargo:rerun-if-changed=build-support");
    historical_migrations::materialize(&root).expect("materialize historical SQL migrations");
}
