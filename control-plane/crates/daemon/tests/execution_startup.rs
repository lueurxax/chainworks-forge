//! Process-level execution admission. Even the file singleton lock is too early
//! when PostgreSQL cannot authenticate or complete its schema checks.
use std::fs;
use std::io::{Read, Seek, Write};
use std::net::TcpListener;
use std::os::unix::fs::OpenOptionsExt;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

struct Startup {
    home: tempfile::TempDir,
    storage: std::path::PathBuf,
    command: Command,
}

impl Startup {
    fn new(mode: &str) -> Self {
        let home = tempfile::tempdir().unwrap();
        let root = home.path();
        let db = root.join("storage").join("main.db");
        fs::create_dir(db.parent().unwrap()).unwrap();
        let mut command = Command::new(env!("CARGO_BIN_EXE_control-plane"));
        command
            .env_clear()
            .current_dir(root)
            .env("HOME", root)
            .env("TMPDIR", root)
            .env("MODE", mode)
            .env("GRAPHQL_ADDR", "127.0.0.1:0")
            .env(
                "DATABASE_URL",
                format!("sqlite://{}?mode=rwc", db.display()),
            )
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(fs::File::create(root.join("stderr")).unwrap());
        let storage = match mode {
            "dev" | "mcp" | "packaged-app" | "packaged-helper" => {
                root.join("Library/Application Support/Chainworks Forge")
            }
            _ => root.join("storage"),
        };
        Self {
            home,
            storage,
            command,
        }
    }

    fn fixture(&mut self, port: u16) {
        let path = self.home.path().join("fixture.json");
        let fixture = serde_json::json!({
            "contract_version": "review_storage_v1", "fixture": true,
            "fixture_owner": uuid::Uuid::new_v4(), "host": "127.0.0.1", "port": port,
            "database": "review_storage", "username": "postgres"
        });
        fs::write(&path, fixture.to_string()).unwrap();
        self.command
            .env("CHAINWORKS_REVIEW_STORAGE_TEST_CONFIG", path);
    }

    fn observe_sqlite(&mut self) -> Option<fs::File> {
        if self.command.get_args().len() != 0
            || !self
                .command
                .get_envs()
                .any(|(key, value)| key == "MODE" && value == Some(std::ffi::OsStr::new("test")))
        {
            return None;
        }
        let path = self.home.path().join("trace");
        let mut channel = fs::OpenOptions::new()
            .read(true)
            .append(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
            .unwrap();
        fs::remove_file(path).unwrap();
        channel.write_all(b"forge-sqlite-v1\n").unwrap();
        channel.write_all(uuid::Uuid::new_v4().as_bytes()).unwrap();
        self.command.stdin(channel.try_clone().unwrap());
        Some(channel)
    }

    fn assert_refused(mut self, reason: &str) {
        let trace = self.observe_sqlite();
        let mut child = self.command.spawn().unwrap();
        let deadline = Instant::now() + Duration::from_secs(12);
        let status = loop {
            if let Some(status) = child.try_wait().unwrap() {
                break status;
            }
            if Instant::now() >= deadline {
                child.kill().unwrap();
                child.wait().unwrap();
                panic!("daemon failed to stop after {reason}");
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        let stderr = fs::read_to_string(self.home.path().join("stderr")).unwrap();
        assert_eq!(status.code(), Some(1), "{stderr}");
        assert!(stderr.contains(reason), "expected {reason}, got {stderr}");
        if let Some(mut trace) = trace {
            // A packaged process must not accept the legacy observer
            // channel or append data to it. Execution observation is external.
            let mut records = Vec::new();
            trace.rewind().unwrap();
            trace.read_to_end(&mut records).unwrap();
            assert_eq!(records.len(), 32, "candidate wrote to legacy input");
        }
        for entry in fs::read_dir(&self.storage).unwrap() {
            let path = entry.unwrap().path();
            let name = path.file_name().unwrap().to_string_lossy();
            assert!(
                !name.starts_with("main.db") && !name.starts_with("control-plane.db"),
                "daemon touched {path:?} before {reason}"
            );
        }
        assert_eq!(
            fs::read_dir(self.home.path().join("storage"))
                .unwrap()
                .count(),
            0,
            "daemon used the DATABASE_URL override before {reason}"
        );
    }
}

#[test]
fn missing_configuration_refuses_every_daemon_mode_before_sqlite() {
    for mode in ["test", "dev", "mcp", "packaged-app", "packaged-helper"] {
        Startup::new(mode).assert_refused("session_store_configuration_required");
    }
    let mut seed = Startup::new("test");
    seed.command.arg("--p080-rollout-control-seed");
    seed.assert_refused("session_store_configuration_required");
}

#[test]
fn invalid_postgres_port_fails_before_sqlite() {
    let mut startup = Startup::new("test");
    startup.fixture(0);
    startup.assert_refused("session_store_configuration_invalid");
}

#[test]
fn dev_and_stdio_require_the_same_signed_identity_and_trusted_paths_as_packaged() {
    let endpoint = TcpListener::bind("127.0.0.1:0").unwrap();
    for mode in ["dev", "mcp", "packaged-app", "packaged-helper"] {
        let mut unsigned = Startup::new(mode);
        let path = unsigned.home.path().join("profile.json");
        let profile = serde_json::json!({
            "contract_version": "review_storage_v1", "fixture": false,
            "host": "127.0.0.1", "port": endpoint.local_addr().unwrap().port(),
            "database": "review_storage", "username": "review_storage_runtime"
        });
        fs::write(&path, profile.to_string()).unwrap();
        unsigned
            .command
            .env("CHAINWORKS_REVIEW_STORAGE_CONFIG", path);
        unsigned.assert_refused("review_storage_native_identity_unverified");

        let mut redirected = Startup::new(mode);
        redirected.command.env(
            "CHAINWORKS_AUTH_PRINCIPALS_PATH",
            redirected.home.path().join("redirected.json"),
        );
        redirected.assert_refused("CHAINWORKS_AUTH_PRINCIPALS_PATH must be within");
    }
    endpoint.set_nonblocking(true).unwrap();
    assert_eq!(
        endpoint.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
}

#[test]
fn conflicting_configuration_sources_fail_before_sqlite() {
    let mut startup = Startup::new("test");
    startup.fixture(5432);
    startup
        .command
        .env("CHAINWORKS_REVIEW_STORAGE_CONFIG", "native.json");
    startup.assert_refused("session_store_configuration_invalid");
}

#[test]
fn stalled_postgres_handshake_fails_before_sqlite() {
    let stalled = TcpListener::bind("127.0.0.1:0").unwrap();
    let mut startup = Startup::new("test");
    startup.fixture(stalled.local_addr().unwrap().port());
    startup.assert_refused("session_store_unavailable");
    stalled.set_nonblocking(true).unwrap();
    stalled
        .accept()
        .expect("expected a real PostgreSQL connection");
}
