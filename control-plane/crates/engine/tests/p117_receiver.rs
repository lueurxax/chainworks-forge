use chrono::Utc;
use domain::run::DeliveryConfiguration;
use engine::release::{connect::ConnectPublishService, git::GitPushReceipt};

#[tokio::test]
async fn failed_current_build_with_a_preexisting_product_never_uploads() {
    use engine::release::ReleaseManifest;
    let temp = tempfile::tempdir().unwrap();
    let work = temp.path().join("work");
    let outside = temp.path().join("other-products");
    std::fs::create_dir(&work).unwrap();
    std::fs::create_dir(&outside).unwrap();
    std::fs::write(outside.join("sentinel"), b"unchanged").unwrap();
    std::os::unix::fs::symlink(&outside, work.join(".build")).unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let target = format!("http://{}/upload", listener.local_addr().unwrap());
    let cfg = DeliveryConfiguration {
        repo_identifier: "test".into(),
        repo_root: work.display().to_string(),
        base_branch: "main".into(),
        worktree_base_path: work.display().to_string(),
        target_branch: "release/test".into(),
        release_target_id: Some(target),
        release_mode: Some("sandbox".into()),
    };
    // A real pushed-source fixture with no Xcode project must reach the builder.
    let git = |args: &[&str]| {
        let output = std::process::Command::new("git")
            .current_dir(&work)
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success());
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    };
    git(&["init"]);
    git(&[
        "-c",
        "user.name=Tester",
        "-c",
        "user.email=test@local",
        "commit",
        "--allow-empty",
        "-m",
        "No buildable project",
    ]);
    let now = Utc::now();
    let manifest = ReleaseManifest {
        commit_sha: git(&["rev-parse", "HEAD"]),
        branch: cfg.target_branch.clone(),
        remote: "origin".into(),
        commit_message: "test".into(),
        files_changed: 1,
        insertions: 1,
        deletions: 0,
        timestamp: now,
    };
    let push = GitPushReceipt {
        commit_sha: manifest.commit_sha.clone(),
        branch: manifest.branch.clone(),
        remote: "origin".into(),
        status: "success".into(),
        failure_reason: None,
        timestamp: now,
    };
    let error = ConnectPublishService
        .build_archive_verified(
            work.to_str().unwrap(),
            &push,
            &manifest,
            &cfg,
            work.parent().unwrap(),
            domain::ids::RunId::new(),
        )
        .await
        .unwrap_err();
    assert!(
        format!("{error:#}").contains("current release build failed"),
        "{error:#}"
    );
    assert_eq!(
        std::fs::read(outside.join("sentinel")).unwrap(),
        b"unchanged"
    );
    assert_eq!(std::fs::read_dir(&outside).unwrap().count(), 1);
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(50), listener.accept())
            .await
            .is_err()
    );
}
