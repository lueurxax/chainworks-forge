use chrono::Utc;
use domain::run::DeliveryConfiguration;
use engine::release::{
    connect::{ConnectPublishService, ReleaseBundleManifest},
    git::GitPushReceipt,
};
use sha2::{Digest, Sha256};
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

#[tokio::test]
async fn p117_connect_sends_real_bytes_and_requires_receiver_acknowledgement() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let bytes = b"independently observed build artifact\0\xff";
    let digest = format!("{:x}", Sha256::digest(bytes));
    let temp = tempfile::tempdir().unwrap();
    let archive = temp.path().join("artifact.bin");
    std::fs::write(&archive, bytes).unwrap();
    let observed = Arc::new(AtomicUsize::new(0));
    let count = observed.clone();
    let expected_hash = digest.clone();
    let receiver = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut request = Vec::new();
        let header_end = loop {
            let mut one = [0];
            stream.read_exact(&mut one).await.unwrap();
            request.push(one[0]);
            assert!(request.len() < 16384);
            if request.ends_with(b"\r\n\r\n") {
                break request.len();
            }
        };
        let header = String::from_utf8(request[..header_end].to_vec()).unwrap();
        assert!(header.starts_with("POST /upload HTTP/1.1\r\n"));
        let field = |key: &str| {
            header
                .lines()
                .find_map(|line| {
                    line.split_once(':')
                        .filter(|(k, _)| k.eq_ignore_ascii_case(key))
                        .map(|(_, v)| v.trim().to_owned())
                })
                .unwrap()
        };
        assert_eq!(field("idempotency-key"), "frozen-key");
        let length: usize = field("content-length").parse().unwrap();
        let key = field("idempotency-key");
        let mut body = vec![0; length];
        stream.read_exact(&mut body).await.unwrap();
        assert_eq!(body, bytes);
        assert_eq!(format!("{:x}", Sha256::digest(&body)), expected_hash);
        count.fetch_add(1, Ordering::SeqCst);
        let response=serde_json::json!({"status":"accepted","upload_id":"receiver-upload-1","sha256":expected_hash,"byte_length":body.len(),"idempotency_key":key}).to_string();
        stream.write_all(format!("HTTP/1.0 201 Created\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",response.len(),response).as_bytes()).await.unwrap();
    });
    let config = DeliveryConfiguration {
        repo_identifier: "fixture".into(),
        repo_root: temp.path().display().to_string(),
        base_branch: "main".into(),
        worktree_base_path: temp.path().display().to_string(),
        target_branch: "release/fixture".into(),
        release_target_id: Some(format!("http://{address}/upload")),
        release_mode: Some("sandbox".into()),
    };
    let push = GitPushReceipt {
        commit_sha: "abc123".into(),
        branch: config.target_branch.clone(),
        remote: "origin".into(),
        status: "success".into(),
        failure_reason: None,
        timestamp: Utc::now(),
    };
    let bundle = ReleaseBundleManifest {
        bundle_identifier: "fixture".into(),
        bundle_version: "1".into(),
        build_number: "1".into(),
        archive_path: Some(archive.display().to_string()),
        checksum_sha256: digest,
        size_bytes: bytes.len() as i64,
        timestamp: Utc::now(),
    };
    let legacy = ConnectPublishService
        .upload_archive(&push, &bundle, &config)
        .await
        .unwrap();
    assert_eq!(legacy.status, "success");
    assert_eq!(
        observed.load(Ordering::SeqCst),
        0,
        "file snapshot must preserve its local behavior"
    );
    let result = ConnectPublishService
        .upload_archive_verified(&push, &bundle, &config, "frozen-key")
        .await;
    if observed.load(Ordering::SeqCst) == 0 {
        receiver.abort();
    }
    assert_eq!(
        observed.load(Ordering::SeqCst),
        1,
        "a local success receipt cannot replace external delivery"
    );
    let receipt = result.unwrap();
    assert_eq!(receipt.artifact_id, "receiver-upload-1");
    assert_eq!(receipt.status, "success");
    receiver.await.unwrap();
}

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
