fn main() -> frozen_fixtures::Result<()> {
    let mut args = std::env::args_os().skip(1);
    if args.next().as_deref() != Some(std::ffi::OsStr::new("--root")) {
        return Err("usage: materialize-frozen-fixtures --root REPOSITORY".into());
    }
    let root = args.next().ok_or("missing repository root")?;
    if args.next().is_some() {
        return Err("unexpected materializer argument".into());
    }
    frozen_fixtures::materialize(std::path::Path::new(&root))
}
