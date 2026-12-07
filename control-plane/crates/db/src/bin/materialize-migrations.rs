#[path = "../../build-support/materialize.rs"]
mod historical_migrations;

fn main() -> std::io::Result<()> {
    historical_migrations::materialize(std::path::Path::new(env!("CARGO_MANIFEST_DIR")))
}
