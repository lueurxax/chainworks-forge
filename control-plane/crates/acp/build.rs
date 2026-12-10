fn main() {
    println!("cargo:rerun-if-changed=src/p114_lifetime_snapshot.c");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        cc::Build::new()
            .file("src/p114_lifetime_snapshot.c")
            .compile("p114_lifetime_snapshot");
    }
}
