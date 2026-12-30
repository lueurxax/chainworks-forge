//! One Cargo target folder per checkout for provider processes.
//!
//! Cargo names workspace crates by their path inside the workspace and compares file times, so it accepts another
//! checkout's build of the same crate as fresh. The folder layout and the marker files are those of
//! `scripts/cargo-cache-env.sh`, so `scripts/clean-build-caches.sh` finds and prunes these folders too.

use std::path::{Path, PathBuf};

use anyhow::Result;
use sha2::{Digest, Sha256};

use crate::ExecutionRequest;

#[derive(Clone, Debug)]
pub(super) struct CargoTarget { checkout: PathBuf, dir: PathBuf }

impl CargoTarget {
    pub(super) fn for_request(req: &ExecutionRequest, shared_root: &Path) -> Result<Self> {
        let checkout = checkout_root(req)?;
        let digest = format!("{:x}", Sha256::digest(checkout.as_os_str().as_encoded_bytes()));
        let name: String = checkout.file_name().unwrap_or_default().as_encoded_bytes().iter().take(40)
            .map(|&byte| if byte.is_ascii_alphanumeric() || b"._-".contains(&byte) { byte as char } else { '-' }).collect();
        Ok(Self { dir: shared_root.join("worktrees").join(format!("{name}-{}", &digest[..12])), checkout })
    }

    pub(super) fn dir(&self) -> &Path { &self.dir }

    /// Tells the cleanup script which checkout owns the folder, when it was last used and which process still uses it.
    pub(super) fn record_use(&self, pid: u32) -> std::io::Result<()> {
        let users = self.dir.join(".users");
        std::fs::create_dir_all(&users)?;
        std::fs::write(self.dir.join(".checkout"), format!("{}\n", self.checkout.display()))?;
        std::fs::write(users.join(pid.to_string()), "")
    }
}

/// The checkout the agent builds. Legacy implementation readers start in the repository, but their prompt sends them
/// to the implementation worktree.
fn checkout_root(req: &ExecutionRequest) -> Result<PathBuf> {
    let root = match req.worktree_root.as_deref().filter(|root| !root.is_empty()) {
        Some(worktree) if req.worktree_strategy.is_none() && domain::execution_root::implicit_implementation_reader(&req.agent_id) => worktree,
        _ => req.execution_root()?,
    };
    let root = std::fs::canonicalize(root).unwrap_or_else(|_| root.into());
    Ok(root.ancestors().find(|dir| dir.join(".git").exists()).unwrap_or(&root).to_path_buf())
}

#[cfg(all(test, unix))]
mod tests {
    use crate::adapters::{AcpAdapter, AcpLaunchSpec, AcpSessionNewSpec, LaunchResourceGuard, CHAINWORKS_CARGO_WRAPPER_SCRIPT};
    use crate::{AcpRuntimeManager, ExecutionRequest};
    use anyhow::Result;
    use std::collections::HashMap;
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::sync::Arc;

    /// Starts a real child that records its environment in its working folder and exits.
    struct EnvironmentProbe;

    #[async_trait::async_trait]
    impl AcpAdapter for EnvironmentProbe {
        fn provider_name(&self) -> &str { "fixture" }
        fn prepare_launch_spec(&self, _: &ExecutionRequest, _: &mut LaunchResourceGuard) -> Result<AcpLaunchSpec> {
            Ok(AcpLaunchSpec::new("/bin/sh").with_arg("-c")
                .with_arg("{ /usr/bin/env; echo child_pid=$$; } > environment.tmp && mv environment.tmp environment"))
        }
        fn prepare_session_new_spec(&self, _: &ExecutionRequest) -> Result<AcpSessionNewSpec> { Ok(AcpSessionNewSpec::new("fixture", "default")) }
    }

    fn checkout(root: &Path, name: &str) -> PathBuf {
        let checkout = root.canonicalize().unwrap().join(name);
        std::fs::create_dir_all(checkout.join(".git")).unwrap();
        checkout
    }

    fn text(path: &Path) -> String { path.to_string_lossy().into_owned() }

    fn request(workspace: &Path) -> ExecutionRequest {
        ExecutionRequest { provider: "fixture".into(), workspace_root: text(workspace), ..crate::test_requests::execution_request() }
    }

    /// Takes the environment that the child left behind. The child is no ACP provider, so its session always fails.
    fn take_environment<T>(req: &ExecutionRequest, outcome: Result<T>) -> HashMap<String, String> {
        let evidence = Path::new(req.execution_root().unwrap()).join("environment");
        let error = outcome.err().map(|error| format!("{error:#}")).unwrap_or_default();
        let environment = std::fs::read_to_string(&evidence).unwrap_or_else(|_| panic!("the child did not start: {error}"));
        std::fs::remove_file(evidence).unwrap();
        environment.lines().filter_map(|line| line.split_once('=')).map(|(name, value)| (name.into(), value.into())).collect()
    }

    async fn launched_environment(req: &ExecutionRequest, through_manager: bool) -> HashMap<String, String> {
        if through_manager {
            let manager = AcpRuntimeManager::new_with_adapters(vec![Arc::new(EnvironmentProbe)]);
            take_environment(req, manager.start_session(req.clone()).await)
        } else { take_environment(req, EnvironmentProbe.open_session(req).await) }
    }

    /// `CARGO_TARGET_DIR` and the gate root, relative to the shared root: tests that run in parallel change the root itself.
    fn cargo_folders(environment: &HashMap<String, String>) -> [String; 2] {
        let root = Path::new(&environment["CHAINWORKS_SHARED_CARGO_TARGET_DIR"]);
        ["CARGO_TARGET_DIR", "CHAINWORKS_GATE_CARGO_TARGET_ROOT"].map(|name| Path::new(&environment[name]))
            .map(|dir| text(dir.strip_prefix(root).unwrap_or(dir)))
    }

    /// The same two folders as `scripts/cargo-cache-env.sh` of that checkout resolves them from the given environment.
    fn script_folders(checkout: &Path, environment: &HashMap<String, String>) -> [String; 2] {
        let script = checkout.join("scripts/cargo-cache-env.sh");
        std::fs::create_dir_all(script.parent().unwrap()).unwrap();
        std::fs::copy(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../scripts/cargo-cache-env.sh"), &script).unwrap();
        let output = Command::new("/bin/bash").args(["-c", "source \"$1\" && printf '%s\\n' \"$CARGO_TARGET_DIR\" \"$CHAINWORKS_GATE_CARGO_TARGET_ROOT\""])
            .arg("bash").arg(&script).env_clear().env("PATH", "/usr/bin:/bin").env("HOME", checkout).env("LC_ALL", "en_US.UTF-8")
            .envs(environment.iter().filter(|(name, _)| name.contains("CARGO_TARGET"))).output().unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        let mut folders = environment.clone();
        for (name, value) in ["CARGO_TARGET_DIR", "CHAINWORKS_GATE_CARGO_TARGET_ROOT"].iter().zip(String::from_utf8(output.stdout).unwrap().lines()) {
            folders.insert(name.to_string(), value.into());
        }
        cargo_folders(&folders)
    }

    #[tokio::test]
    async fn launches_in_different_checkouts_get_different_cargo_folders() {
        let tmp = tempfile::tempdir().unwrap();
        let (one, two) = (checkout(tmp.path(), "one"), checkout(tmp.path(), "two"));
        for through_manager in [false, true] {
            let first = cargo_folders(&launched_environment(&request(&one), through_manager).await);
            let second = cargo_folders(&launched_environment(&request(&two), through_manager).await);
            assert_ne!(first[0], second[0], "CARGO_TARGET_DIR is shared, through_manager={through_manager}");
            assert_ne!(first[1], second[1], "CHAINWORKS_GATE_CARGO_TARGET_ROOT is shared, through_manager={through_manager}");
            assert_eq!(first, cargo_folders(&launched_environment(&request(&one), through_manager).await), "a checkout must keep its folder");
        }
    }

    #[tokio::test]
    async fn capability_probe_and_launch_get_the_same_cargo_folders() {
        let tmp = tempfile::tempdir().unwrap();
        let req = request(&checkout(tmp.path(), "probed"));
        let mut spec = EnvironmentProbe.prepare_launch_spec(&req, &mut LaunchResourceGuard::default()).unwrap();
        spec.current_dir_override = Some(req.workspace_root.clone().into());
        spec.apply_chainworks_rust_cache_env(&req).unwrap();
        let recorded = spec.record_capability_fingerprint(None, None);
        let probed = take_environment(&req, EnvironmentProbe.probe_capabilities_from_launch_spec(&spec).await);
        assert_eq!(spec.capability_fingerprint(None, None), recorded);
        let session = AcpSessionNewSpec::new("fixture", "default");
        let launched = take_environment(&req, EnvironmentProbe.open_session_with_specs(&req, spec, session).await);
        assert_eq!(cargo_folders(&probed), cargo_folders(&launched));
        assert!(cargo_folders(&launched)[0].starts_with("worktrees/probed-"));
    }

    #[tokio::test]
    async fn build_scripts_keep_the_folder_chosen_at_launch() {
        let tmp = tempfile::tempdir().unwrap();
        for name in ["plain", "Копия 2 (draft)", "a-name-that-is-longer-than-the-forty-characters-the-script-keeps"] {
            let checkout = checkout(tmp.path(), name);
            std::fs::create_dir_all(checkout.join("control-plane")).unwrap();
            let environment = launched_environment(&request(&checkout.join("control-plane")), false).await;
            assert_eq!(cargo_folders(&environment), script_folders(&checkout, &environment), "{name}");
        }
    }

    /// These roles start in the repository, but their prompt sends them to the implementation worktree.
    #[tokio::test]
    async fn implementation_readers_use_the_folder_of_the_worktree_they_build() {
        let tmp = tempfile::tempdir().unwrap();
        let (repository, worktree) = (checkout(tmp.path(), "repository"), checkout(tmp.path(), "worktree"));
        let writer = ExecutionRequest { worktree_root: Some(text(&worktree)), worktree_write_enabled: true, ..request(&repository) };
        let auditor = ExecutionRequest { agent_id: "proposal_implementation_auditor".into(), worktree_write_enabled: false, ..writer.clone() };
        assert_eq!(auditor.execution_root().unwrap(), text(&repository));
        let folders = cargo_folders(&launched_environment(&writer, false).await);
        assert_eq!(cargo_folders(&launched_environment(&auditor, false).await), folders);
        assert_ne!(cargo_folders(&launched_environment(&request(&repository), false).await), folders);
    }

    #[tokio::test]
    async fn launch_records_the_checkout_and_the_provider_process_for_cleanup() {
        let tmp = tempfile::tempdir().unwrap();
        let checkout = checkout(tmp.path(), "recorded");
        let environment = launched_environment(&request(&checkout), false).await;
        let folder = Path::new(&environment["CARGO_TARGET_DIR"]);
        assert_eq!(std::fs::read_to_string(folder.join(".checkout")).unwrap(), format!("{}\n", checkout.display()));
        assert!(folder.join(".users").join(&environment["child_pid"]).is_file());
    }

    #[test]
    fn cargo_wrapper_uses_the_folder_of_the_checkout_that_is_built() {
        let tmp = tempfile::tempdir().unwrap();
        let (one, two) = (checkout(tmp.path(), "one"), checkout(tmp.path(), "two"));
        std::fs::create_dir_all(two.join("control-plane")).unwrap();
        let (wrapper, real_cargo, shared) = (tmp.path().join("wrapper"), tmp.path().join("real-cargo"), tmp.path().join("shared"));
        for (path, script) in [(&wrapper, CHAINWORKS_CARGO_WRAPPER_SCRIPT), (&real_cargo, "#!/bin/sh\necho \"$CARGO_TARGET_DIR\" $$\n")] {
            std::fs::write(path, script).unwrap();
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let folder = |checkout: &Path| {
            let shared = HashMap::from([("CHAINWORKS_SHARED_CARGO_TARGET_DIR".to_string(), text(&shared))]);
            text(&tmp.path().join("shared").join(&script_folders(checkout, &shared)[0]))
        };
        let (one_folder, two_folder) = (folder(&one), folder(&two));
        assert_ne!(one_folder, two_folder);
        // The agent was started for checkout one.
        let run = |cwd: &Path, target: &str, args: &[&str]| {
            let output = Command::new(&wrapper).args(args).current_dir(cwd).env_clear().env("PATH", "/usr/bin:/bin").env("HOME", tmp.path())
                .env("CHAINWORKS_REAL_CARGO", &real_cargo).env("CHAINWORKS_SHARED_CARGO_TARGET_DIR", &shared)
                .env("CHAINWORKS_GATE_CARGO_TARGET_ROOT", format!("{one_folder}/gates")).env("CARGO_TARGET_DIR", target).output().unwrap();
            assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
            let (used, pid) = String::from_utf8(output.stdout).unwrap().trim_end().rsplit_once(' ').map(|(used, pid)| (used.to_string(), pid.to_string())).unwrap();
            (used, pid)
        };
        let manifest = text(&two.join("control-plane/Cargo.toml"));
        let inline_manifest = format!("--manifest-path={manifest}");
        let elsewhere = text(&tmp.path().join("elsewhere"));
        for (cwd, target, args, expected) in [
            (&one, one_folder.clone(), &["test"][..], one_folder.clone()),
            (&two.join("control-plane"), one_folder.clone(), &["test"], two_folder.clone()),
            (&one, one_folder.clone(), &["test", "--manifest-path", &manifest], two_folder.clone()),
            (&one, one_folder.clone(), &["test", &inline_manifest], two_folder.clone()),
            (&one, one_folder.clone(), &["run", "--", "--manifest-path", &manifest], one_folder.clone()),
            (&two, "target/named".into(), &["test"], format!("{two_folder}/gates/named")),
            (&two, format!("{one_folder}/gates/named"), &["test"], format!("{two_folder}/gates/named")),
            (&two, elsewhere.clone(), &["test"], elsewhere),
            (&tmp.path().to_path_buf(), one_folder.clone(), &["test"], one_folder.clone()),
        ] {
            assert_eq!(run(cwd, &target, args).0, expected, "cwd={} target={target} args={args:?}", cwd.display());
        }
        let (_, pid) = run(&two, &one_folder, &["test"]);
        assert_eq!(std::fs::read_to_string(Path::new(&two_folder).join(".checkout")).unwrap(), format!("{}\n", two.display()));
        assert!(Path::new(&two_folder).join(".users").join(pid).is_file());
    }
}
