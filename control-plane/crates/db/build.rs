#[path = "build-support/materialize.rs"]
mod historical_migrations;

fn main() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    println!("cargo:rerun-if-changed=migrations");
    println!("cargo:rerun-if-changed=migration-sources");
    println!("cargo:rerun-if-changed=build-support");
    historical_migrations::materialize(root).expect("materialize historical SQL migrations");
}
