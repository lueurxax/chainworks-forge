use super::*;
use acp::source_confinement::reconcile_source_cleanup;
use std::time::Duration;

// Spawned by the parent test in its own temporary directory. Aborting this
// controller exercises process death without running SourceRuntime's Drop.
#[tokio::test]
#[ignore = "subprocess fixture killed by its parent restart test"]
async fn owned_controller() {
    let path = std::env::var_os("CHAINWORKS_TEST_OWNED_RESTART_DIR")
        .expect("owned restart scratch is required");
    let root = Path::new(&path).canonicalize().unwrap();
    let source = Path::new("tests/fixtures/source_confinement/peer.py")
        .canonicalize()
        .unwrap();
    let mut manager = AcpRuntimeManager::new_with_adapters(vec![Arc::new(
        AntigravityAdapter::new_with_binary(source.to_str().unwrap()),
    )]);
    pin(&mut manager, "antigravity", &source);
    let runtime = SourceRuntime::create("owned-controller-restart").unwrap();
    if std::env::var_os("CHAINWORKS_TEST_RESTART_EMPTY_LAYOUT").is_some() {
        fs::write(
            root.join("pending.json"),
            serde_json::to_vec(&runtime.cleanup_manifest()).unwrap(),
        )
        .unwrap();
        fs::rename(root.join("pending.json"), root.join("ready.json")).unwrap();
        tokio::time::sleep(Duration::from_secs(30)).await;
        return;
    }
    let _socket = UnixListener::bind(runtime.socket_path()).unwrap();
    fs::write(
        runtime.config_path(),
        r#"{"detach":true,"local_mode":true}"#,
    )
    .unwrap();
    let bridge = compile_peer(&root);
    let attachment = SourceBrokerAttachment::new(&runtime, Path::new(&bridge)).unwrap();
    let mut req = request("antigravity", &root);
    req.keep_session_alive = true;
    manager
        .execute_source_confined(
            req,
            runtime.clone(),
            attachment,
            Arc::new(Observer { root: root.clone() }),
        )
        .await
        .unwrap();
    fs::write(
        root.join("pending.json"),
        serde_json::to_vec(&runtime.cleanup_manifest()).unwrap(),
    )
    .unwrap();
    fs::rename(root.join("pending.json"), root.join("ready.json")).unwrap();
    tokio::time::sleep(Duration::from_secs(30)).await;
}

#[tokio::test]
async fn dead_controller_cleanup_checks_layout_and_drains_detached_child() {
    let temp = tempfile::tempdir().unwrap();
    let mut owner = Command::new(std::env::current_exe().unwrap())
        .args([
            "restart::owned_controller",
            "--exact",
            "--ignored",
            "--test-threads=1",
        ])
        .env("CHAINWORKS_TEST_OWNED_RESTART_DIR", temp.path())
        .spawn()
        .unwrap();
    let manifest = tokio::time::timeout(Duration::from_secs(12), async {
        loop {
            if let Ok(bytes) = fs::read(temp.path().join("ready.json")) {
                break bytes;
            }
            assert!(
                owner.try_wait().unwrap().is_none(),
                "owned controller exited before ready"
            );
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .unwrap();
    let value: serde_json::Value = serde_json::from_slice(&manifest).unwrap();
    let root = Path::new(value["runtime_root"].as_str().unwrap());
    let label: domain::ids::AgentExecutionId =
        serde_json::from_value(value["lifetime_label"].clone()).unwrap();
    let uid = unsafe { libc::geteuid() };
    let pid: i32 = fs::read_to_string(root.join("state/detached"))
        .unwrap()
        .parse()
        .unwrap();
    assert_eq!(acp::p114_lifetime::contains_process(label, pid), Some(true));
    assert!(reconcile_source_cleanup(&manifest).await.is_err());
    assert!(root.exists());
    owner.kill().unwrap();
    owner.wait().unwrap();
    let real = root.join("seal");
    let saved = temp.path().join("saved-seal");
    fs::rename(&real, &saved).unwrap();
    fs::create_dir(&real).unwrap();
    assert!(reconcile_source_cleanup(&manifest).await.is_err());
    assert_eq!(acp::p114_lifetime::contains_process(label, pid), Some(true));
    fs::remove_dir(&real).unwrap();
    std::os::unix::fs::symlink(&saved, &real).unwrap();
    assert!(reconcile_source_cleanup(&manifest).await.is_err());
    assert_eq!(acp::p114_lifetime::contains_process(label, pid), Some(true));
    fs::remove_file(&real).unwrap();
    fs::rename(&saved, &real).unwrap();
    for field in ["scope_id", "lifetime_label"] {
        let mut changed = value.clone();
        changed[field] = serde_json::json!(uuid::Uuid::new_v4().to_string());
        assert!(
            reconcile_source_cleanup(&serde_json::to_vec(&changed).unwrap())
                .await
                .is_err()
        );
        assert!(root.exists());
    }
    reconcile_source_cleanup(&manifest).await.unwrap();
    assert!(!root.exists());
    assert!(acp::p114_lifetime::tree_is_empty(label, uid));
    reconcile_source_cleanup(&manifest).await.unwrap();
}

#[tokio::test]
async fn invalid_cleanup_manifest_stays_held() {
    let runtime = SourceRuntime::create("restart-shape").unwrap();
    let value = serde_json::to_value(runtime.cleanup_manifest()).unwrap();
    for path in ["unknown", "/nested", "/oversize", "/alias", "/duplicate"] {
        let mut invalid = value.clone();
        match path {
            "/nested" => invalid["controller"]["unknown"] = true.into(),
            "/oversize" => invalid["scope_id"] = "x".repeat(20000).into(),
            "/alias" => invalid["runtime_root"] = "/private/tmp/../tmp/cws-a".into(),
            "/duplicate" => invalid["directories"][1] = value["directories"][0].clone(),
            _ => invalid["unknown"] = true.into(),
        }
        let err = reconcile_source_cleanup(&serde_json::to_vec(&invalid).unwrap())
            .await
            .unwrap_err();
        assert_eq!(err.to_string(), "source_cleanup_manifest_invalid", "{path}");
    }
    assert!(runtime.root().exists());
}

#[tokio::test]
async fn partially_removed_and_empty_roots_resume_only_for_the_recorded_owner() {
    for empty in [false, true] {
        let temp = tempfile::tempdir().unwrap();
        let mut owner = Command::new(std::env::current_exe().unwrap())
            .args([
                "restart::owned_controller",
                "--exact",
                "--ignored",
                "--test-threads=1",
            ])
            .env("CHAINWORKS_TEST_OWNED_RESTART_DIR", temp.path())
            .env("CHAINWORKS_TEST_RESTART_EMPTY_LAYOUT", "yes")
            .spawn()
            .unwrap();
        let bytes = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                if let Ok(bytes) = fs::read(temp.path().join("ready.json")) {
                    break bytes;
                }
                assert!(owner.try_wait().unwrap().is_none());
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap();
        owner.kill().unwrap();
        owner.wait().unwrap();
        let mut value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        let root = std::path::PathBuf::from(value["runtime_root"].as_str().unwrap());
        fs::remove_dir(root.join("state")).unwrap();
        if empty {
            fs::remove_dir(root.join("control")).unwrap();
            fs::remove_dir(root.join("seal")).unwrap();
            fs::remove_file(root.join(".source-cleanup-v1")).unwrap();
            value["scope_id"] = "another-owner".into();
            assert!(
                reconcile_source_cleanup(&serde_json::to_vec(&value).unwrap())
                    .await
                    .is_err()
            );
            assert!(root.exists());
        }
        reconcile_source_cleanup(&bytes).await.unwrap();
        assert!(!root.exists());
    }
}
