use super::*;
use std::os::unix::fs::symlink;

#[test]
fn managed_never_fills_a_missing_or_foreign_store() -> anyhow::Result<()> {
    let home = tempfile::tempdir()?;
    let store = home.path().join("store");
    assert!(check_path(&store, false).is_ok());
    assert!(check_path(&store, true).is_err());
    fs::create_dir(&store)?;
    fs::write(store.join("work"), "foreign")?;
    assert!(check_path(&store, false).is_err());
    assert_eq!(fs::read(store.join("work"))?, b"foreign");
    let other = home.path().join("foreign");
    symlink(&store, &other)?;
    assert!(check_path(&other, false).is_err());
    assert!(check_path(&other, true).is_err());
    Ok(())
}

#[test]
fn managed_backup_is_independent_and_rejects_external_objects() -> anyhow::Result<()> {
    let home = tempfile::tempdir()?;
    let root = home.path().join("objects");
    let copy = home.path().join("verified");
    fs::create_dir(&root)?;
    fs::write(root.join("object"), b"generation")?;
    let expected = tree_digest(&root)?;
    snapshot(&root, &copy)?;
    assert_eq!(tree_digest(&copy)?, expected);
    fs::write(root.join("object"), b"new generation")?;
    assert_ne!(tree_digest(&root)?, expected);
    assert_eq!(tree_digest(&copy)?, expected);
    symlink(home.path(), root.join("external"))?;
    assert!(snapshot(&root, &home.path().join("unsafe")).is_err());
    assert!(tree_digest(&root).is_err());
    Ok(())
}

#[test]
fn managed_installation_lock_and_space_reserve_are_mandatory() -> anyhow::Result<()> {
    let home = tempfile::tempdir()?;
    let guard = lock(home.path())?;
    assert!(lock(home.path()).is_err());
    drop(guard);
    assert!(lock(home.path()).is_ok());
    assert!(reserve(home.path(), u64::MAX).is_err());
    Ok(())
}

#[test]
fn managed_backup_is_bound_to_both_server_and_objects() -> anyhow::Result<()> {
    let tmp = tempfile::tempdir()?;
    let owner = Uuid::new_v4();
    let id = Uuid::new_v4();
    let support = tmp.path().canonicalize()?;
    let copy = support.join(format!("snapshot-{id}"));
    mkdir(&copy)?;
    let server = copy.join("data");
    mkdir(&server)?;
    mkdir(&copy.join("execution"))?;
    mkdir(&copy.join("execution").join(owner.to_string()))?;
    let namespace = execution_root(&copy, owner);
    let bodies = namespace.join("objects");
    let archive = namespace.join("execution-archive");
    mkdir(&archive)?;
    fs::write(archive.join("head"), b"trusted")?;
    mkdir(&bodies)?;
    fs::write(server.join("entry"), b"stored")?;
    fs::write(bodies.join("object"), b"body")?;
    let backup = Snapshot {
        id,
        epoch: 1,
        server: tree_digest(&server)?,
        execution: tree_digest(&namespace)?,
    };
    backup.verify(&support, owner)?;
    assert!(backup.verify(&support, Uuid::new_v4()).is_err());
    fs::write(server.join("entry"), b"broken")?;
    assert!(backup.verify(&support, owner).is_err());
    fs::write(server.join("entry"), b"stored")?;
    fs::write(bodies.join("object"), b"lost")?;
    assert!(backup.verify(&support, owner).is_err());
    fs::write(bodies.join("object"), b"body")?;
    backup.verify(&support, owner)?;
    fs::write(archive.join("head"), b"changed")?;
    assert!(backup.verify(&support, owner).is_err());
    Ok(())
}
