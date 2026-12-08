#[path = "src/lib.rs"]
#[allow(dead_code)]
mod fixtures;

fn main() {
    let package = std::path::PathBuf::from(
        std::env::var_os("CARGO_MANIFEST_DIR").expect("Cargo package root"),
    );
    let root = package
        .ancestors()
        .nth(3)
        .expect("workspace repository root");
    for path in fixtures::watched_paths(root) {
        println!("cargo:rerun-if-changed={}", path.display());
    }
    fixtures::materialize(root).expect("materialize complete historical fixtures");
}
