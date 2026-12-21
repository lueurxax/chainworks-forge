//! Test-only launcher for an explicitly provisioned disposable owner.
#![cfg(test)]

use anyhow::{ensure, Context};
use std::path::Path;
mod pg_fixture {
    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../db/src/test_postgres.rs"
    ));
}

#[path = "../../src/main.rs"]
mod executable;

fn main() -> anyhow::Result<()> {
    let root = std::env::current_dir()?.canonicalize()?;
    // Cargo also invokes harnessless targets as part of the full workspace.
    // Only the owning integration test invokes this from a private workspace.
    if root == Path::new(env!("CARGO_MANIFEST_DIR")).canonicalize()? {
        return Ok(());
    }
    let temp = std::env::temp_dir().canonicalize()?;
    ensure!(
        root == temp && root.parent().is_some(),
        "private temporary directory required"
    );
    ensure!(Path::new(&std::env::var_os("HOME").context("missing HOME")?).canonicalize()? == root);
    ensure!(std::env::var("MODE")? == "test");
    let profile = std::env::var("CHAINWORKS_REVIEW_STORAGE_TEST_CONFIG")?;
    let principals = std::env::var("CHAINWORKS_AUTH_PRINCIPALS_PATH")?;
    for path in [Path::new(&profile), Path::new(&principals)] {
        ensure!(
            path.parent()
                .context("missing fixture parent")?
                .canonicalize()?
                == root
        );
        ensure!(!path.is_symlink() && path.is_file());
    }
    executable::main()
}
