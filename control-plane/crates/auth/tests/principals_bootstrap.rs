//! Proposal 029 §7.2 / §8 principal-table bootstrap tests.

use auth::PrincipalTable;

#[cfg(unix)]
fn write_with_mode(path: &std::path::Path, mode: u32, bytes: &[u8]) {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(mode)
        .open(path)
        .unwrap()
        .write_all(bytes)
        .unwrap();
}

#[test]
#[cfg(unix)]
fn test_principals_file_created_with_owner_only_permissions() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("principals.json");
    assert!(!path.exists());
    PrincipalTable::load_or_bootstrap(&path).unwrap();
    assert_eq!(
        std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600
    );
}

#[test]
fn test_principals_bootstrap_token_logged_once_on_first_start() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("principals.json");
    PrincipalTable::load_or_bootstrap(&path).unwrap();
    let first = std::fs::read_to_string(&path).unwrap();
    PrincipalTable::load_or_bootstrap(&path).unwrap();
    assert_eq!(first, std::fs::read_to_string(&path).unwrap());
    assert!(first.contains("\"token\"") && first.contains("\"operator\""));
}

#[test]
#[cfg(unix)]
fn test_high_002_principals_file_with_loose_permissions_is_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("principals.json");
    write_with_mode(
        &path,
        0o644,
        br#"{"principals":[{"token":"t","id":"op","class":"operator"}]}"#,
    );
    let msg = PrincipalTable::load_or_bootstrap(&path)
        .unwrap_err()
        .to_string();
    assert!(msg.contains("0600") || msg.contains("mode"), "{msg:?}");
}

#[test]
#[cfg(unix)]
fn test_high_002_symlinked_principals_file_is_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let (real, link) = (
        dir.path().join("real_principals.json"),
        dir.path().join("principals.json"),
    );
    write_with_mode(
        &real,
        0o600,
        br#"{"principals":[{"token":"t","id":"op","class":"operator"}]}"#,
    );
    std::os::unix::fs::symlink(&real, &link).unwrap();
    assert!(PrincipalTable::load_or_bootstrap(&link)
        .unwrap_err()
        .to_string()
        .contains("symlink"));
}

#[test]
fn test_principals_daemon_refuses_empty_principals_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("principals.json");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        write_with_mode(&path, 0o600, br#"{"principals":[]}"#);
    }
    #[cfg(not(unix))]
    std::fs::write(&path, r#"{"principals":[]}"#).unwrap();
    let msg = PrincipalTable::load_or_bootstrap(&path)
        .unwrap_err()
        .to_string();
    assert!(
        msg.contains("zero entries") || msg.contains("empty"),
        "{msg:?}"
    );
}
