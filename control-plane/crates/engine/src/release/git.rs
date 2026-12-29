use std::path::Path;
use std::process::Stdio;
use std::time::Duration;
use tokio::process::Command;

use anyhow::{bail, Context, Result};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum GitReleaseError {
    #[error("worktree not found at: {path}")]
    WorktreeNotFound { path: String },
    #[error("push target '{0}' is not allowed")]
    UnsafeBranch(String),
    #[error("current branch '{actual}' does not match expected '{expected}'")]
    NotOnExpectedBranch { expected: String, actual: String },
    #[error("nothing to commit")]
    NothingToCommit,
    #[error("release commit {0} of this run and stage is already on the branch, so it was not made again")]
    AlreadyCommitted(String),
    #[error("commit failed: {0}")]
    CommitFailed(String),
    #[error("push failed: {0}")]
    PushFailed(String),
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ReleaseManifest {
    pub commit_sha: String,
    pub branch: String,
    pub remote: String,
    pub commit_message: String,
    pub files_changed: usize,
    pub insertions: usize,
    pub deletions: usize,
    pub timestamp: DateTime<Utc>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct GitPushReceipt {
    pub commit_sha: String,
    pub remote: String,
    pub branch: String,
    pub status: String,
    pub failure_reason: Option<String>,
    pub timestamp: DateTime<Utc>,
}

/// Resolved push URL for this invocation. Only its digest is persisted or
/// returned to callers, since URLs may contain credentials.
pub(crate) struct PushReceiver(String);

impl PushReceiver {
    pub(crate) async fn resolve(root: &str) -> Result<Self> {
        let value = GitReleaseService
            .run_git(
                &["remote", "get-url", "--push", "--all", "origin"],
                Path::new(root),
            )
            .await
            .map_err(|_| anyhow::anyhow!("Git push receiver is unavailable"))?;
        let mut lines = value.lines();
        let receiver = lines
            .next()
            .filter(|url| !url.is_empty())
            .context("Git push receiver is empty")?;
        anyhow::ensure!(
            lines.next().is_none(),
            "multiple Git push receivers cannot be verified as one target"
        );
        // Resolve local paths against the actual worktree now, including symlinks.
        let receiver = if let Some(path) = receiver
            .strip_prefix("file://localhost/")
            .or_else(|| receiver.strip_prefix("file:///"))
        {
            let path = percent_encoding::percent_decode_str(path)
                .decode_utf8()
                .context("non-UTF8 Git receiver")?;
            std::fs::canonicalize(Path::new("/").join(path.as_ref()))
                .context("unavailable local Git receiver")?
                .to_str()
                .context("non-UTF8 Git receiver")?
                .to_owned()
        } else if receiver.starts_with('/') || !receiver.contains(':') {
            std::fs::canonicalize(Path::new(root).join(receiver))
                .context("unavailable local Git receiver")?
                .to_str()
                .context("non-UTF8 Git receiver")?
                .to_owned()
        } else {
            receiver.to_owned()
        };
        Ok(Self(receiver))
    }

    pub(crate) fn fingerprint(&self) -> String {
        db::evidence_spool::sha256_hex(self.0.as_bytes())
    }

    /// Probe the receiving repository, independently of local HEAD or a remote
    /// tracking ref. An absent ref is a mismatch; transport failure is unknown.
    pub(crate) async fn advertised(&self, root: &str, target: &str) -> Result<Option<String>> {
        let mut cmd = Command::new("git");
        cmd.current_dir(root)
            .env("GIT_TERMINAL_PROMPT", "0")
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .args(["ls-remote", "--refs", "--exit-code", "--", &self.0, target]);
        let output = super::process::run(&mut cmd, Duration::from_secs(10))
            .await
            .context("cannot read Git receiver")?;
        if output.status.code() == Some(2) {
            return Ok(None);
        }
        anyhow::ensure!(output.status.success(), "Git receiver read failed");
        let text = std::str::from_utf8(&output.stdout)?;
        let (oid, reference) = text
            .trim_end()
            .split_once('\t')
            .context("invalid Git receiver advertisement")?;
        anyhow::ensure!(
            reference == target && valid_oid(oid),
            "invalid Git receiver advertisement"
        );
        Ok(Some(oid.to_owned()))
    }
}

pub(crate) fn valid_oid(oid: &str) -> bool {
    matches!(oid.len(), 40 | 64)
        && oid.bytes().all(|c| c.is_ascii_hexdigit())
        && !oid.bytes().all(|c| c == b'0')
}

pub struct GitReleaseService;

impl GitReleaseService {
    /// Commit the release of one run and stage, unless the branch already holds
    /// that commit. A failed search leaves the answer unknown, so it refuses too.
    pub(crate) async fn commit_once(
        &self,
        worktree_root: &str,
        target_branch: &str,
        commit_message: &str,
        run_id: domain::ids::RunId,
        stage_id: &str,
    ) -> Result<ReleaseManifest> {
        let worktree = self
            .validate_worktree_and_branch(worktree_root, target_branch)
            .await?;
        // The run ID is unique, so the whole branch is searched. A bound such as
        // the run's base revision could be missing, or newer than the commit.
        let of_run = self
            .run_git(
                &[
                    "rev-list",
                    "--fixed-strings",
                    &format!("--grep=[{run_id}]"),
                    "--format=%x00%H%n%B",
                    "HEAD",
                ],
                worktree,
            )
            .await
            .context("cannot check the branch for an earlier release commit")?;
        // The title may have changed since, and a hook may have wrapped the
        // message or added lines to it.
        let stage = format!(":: {stage_id} ");
        for commit in of_run.split('\0').skip(1) {
            let (sha, message) = commit
                .split_once('\n')
                .context("cannot read an earlier release commit")?;
            let words: Vec<_> = message.split_whitespace().collect();
            if format!("{} ", words.join(" ")).contains(&stage) {
                bail!(GitReleaseError::AlreadyCommitted(sha.to_owned()));
            }
        }
        self.commit_changes(worktree_root, target_branch, commit_message)
            .await
    }

    pub async fn commit_changes(
        &self,
        worktree_root: &str,
        target_branch: &str,
        commit_message: &str,
    ) -> Result<ReleaseManifest> {
        let worktree = self
            .validate_worktree_and_branch(worktree_root, target_branch)
            .await?;

        let status = self.run_git(&["status", "--porcelain"], worktree).await?;
        if status.trim().is_empty() {
            bail!(GitReleaseError::NothingToCommit);
        }

        let _ = self
            .run_git(
                &[
                    "-c",
                    "user.name=Chainworks Forge",
                    "-c",
                    "user.email=chainworks-forge@local",
                    "add",
                    "-A",
                ],
                worktree,
            )
            .await?;

        let commit_output = self
            .run_git(
                &[
                    "-c",
                    "user.name=Chainworks Forge",
                    "-c",
                    "user.email=chainworks-forge@local",
                    "commit",
                    "-m",
                    commit_message,
                ],
                worktree,
            )
            .await
            .map_err(|e| anyhow::anyhow!(GitReleaseError::CommitFailed(e.to_string())))?;
        if commit_output.contains("nothing to commit") {
            bail!(GitReleaseError::NothingToCommit);
        }

        let commit_sha = self
            .run_git(&["rev-parse", "HEAD"], worktree)
            .await?
            .trim()
            .to_string();
        let diff_stat = self
            .run_git(&["diff", "--stat", "HEAD~1..HEAD"], worktree)
            .await?;
        let (files_changed, insertions, deletions) = parse_diff_stat(&diff_stat);

        let now = Utc::now();
        let manifest = ReleaseManifest {
            commit_sha: commit_sha.clone(),
            branch: target_branch.to_string(),
            remote: "origin".to_string(),
            commit_message: commit_message.to_string(),
            files_changed,
            insertions,
            deletions,
            timestamp: now,
        };
        Ok(manifest)
    }

    pub async fn push_commit(
        &self,
        worktree_root: &str,
        target_branch: &str,
    ) -> Result<GitPushReceipt> {
        let worktree = self
            .validate_worktree_and_branch(worktree_root, target_branch)
            .await?;
        let commit_sha = self
            .run_git(&["rev-parse", "HEAD"], worktree)
            .await?
            .trim()
            .to_string();

        self.run_git(&["push", "origin", target_branch], worktree)
            .await
            .map_err(|e| anyhow::anyhow!(GitReleaseError::PushFailed(e.to_string())))?;

        let now = Utc::now();
        let receipt = GitPushReceipt {
            commit_sha,
            remote: "origin".to_string(),
            branch: target_branch.to_string(),
            status: "success".to_string(),
            failure_reason: None,
            timestamp: now,
        };
        Ok(receipt)
    }

    /// Push the exact commit from the accepted manifest. A lost push response
    /// is recoverable only when origin independently confirms the exact ref.
    pub(crate) async fn push_recorded_commit(
        &self,
        worktree_root: &str,
        branch: &str,
        commit_sha: &str,
        expected_receiver: &str,
    ) -> Result<GitPushReceipt> {
        let worktree = self
            .validate_worktree_and_branch(worktree_root, branch)
            .await?;
        anyhow::ensure!(
            valid_oid(commit_sha),
            "release manifest has an invalid commit ID"
        );
        let receiver = PushReceiver::resolve(worktree_root).await?;
        anyhow::ensure!(
            receiver.fingerprint() == expected_receiver,
            "Git push receiver changed before dispatch"
        );
        let target = format!("refs/heads/{branch}");
        let refspec = format!("{commit_sha}:{target}");
        // Use the same concrete push receiver for both operations, including
        // repositories with a separate pushurl or changes to the origin alias.
        let pushed = self
            .run_git(&["push", "--", &receiver.0, &refspec], worktree)
            .await;
        if receiver
            .advertised(worktree_root, &target)
            .await?
            .as_deref()
            != Some(commit_sha)
        {
            anyhow::ensure!(
                pushed.is_ok(),
                "Git push failed and the receiver does not confirm the requested commit"
            );
            bail!("git receiver did not confirm the requested commit and branch");
        }
        Ok(GitPushReceipt {
            commit_sha: commit_sha.to_owned(),
            remote: "origin".into(),
            branch: branch.to_owned(),
            status: "success".into(),
            failure_reason: None,
            timestamp: Utc::now(),
        })
    }

    pub async fn commit_and_push(
        &self,
        worktree_root: &str,
        target_branch: &str,
        commit_message: &str,
    ) -> Result<(ReleaseManifest, GitPushReceipt)> {
        let manifest = self
            .commit_changes(worktree_root, target_branch, commit_message)
            .await?;
        let receipt = self.push_commit(worktree_root, target_branch).await?;
        Ok((manifest, receipt))
    }

    async fn validate_worktree_and_branch<'a>(
        &self,
        worktree_root: &'a str,
        target_branch: &str,
    ) -> Result<&'a Path> {
        let worktree = Path::new(worktree_root);
        if !worktree.exists() {
            bail!(GitReleaseError::WorktreeNotFound {
                path: worktree_root.to_string(),
            });
        }

        if matches!(target_branch, "main" | "master") {
            bail!(GitReleaseError::UnsafeBranch(target_branch.to_string()));
        }

        let current_branch = self
            .run_git(&["rev-parse", "--abbrev-ref", "HEAD"], worktree)
            .await?
            .trim()
            .to_string();
        if current_branch != target_branch {
            bail!(GitReleaseError::NotOnExpectedBranch {
                expected: target_branch.to_string(),
                actual: current_branch,
            });
        }

        Ok(worktree)
    }

    async fn run_git(&self, args: &[&str], directory: &Path) -> Result<String> {
        let output = super::process::run(
            Command::new("git")
                .current_dir(directory)
                .env("GIT_TERMINAL_PROMPT", "0")
                .args(args)
                .stdout(Stdio::piped())
                .stderr(Stdio::piped()),
            Duration::from_secs(120),
        )
        .await?;

        if output.status.success() {
            Ok(String::from_utf8_lossy(&output.stdout).to_string())
        } else {
            let stderr = String::from_utf8_lossy(&output.stderr).to_string();
            Err(anyhow::anyhow!(
                "git {:?} failed: {}",
                args,
                if stderr.trim().is_empty() {
                    String::from_utf8_lossy(&output.stdout).to_string()
                } else {
                    stderr
                }
            ))
        }
    }
}

fn parse_diff_stat(stat: &str) -> (usize, usize, usize) {
    let mut files_changed = 0;
    let mut insertions = 0;
    let mut deletions = 0;

    for line in stat.lines().filter(|line| !line.trim().is_empty()) {
        let summary = line.trim();
        let parts: Vec<&str> = summary.split(',').collect();
        if parts.len() == 1 {
            continue;
        }
        for part in parts {
            let part = part.trim();
            if part.contains("file") {
                files_changed = part
                    .split_whitespace()
                    .next()
                    .unwrap_or("0")
                    .parse()
                    .unwrap_or(0);
            } else if part.contains("insertion") {
                insertions = part
                    .split_whitespace()
                    .next()
                    .unwrap_or("0")
                    .parse()
                    .unwrap_or(0);
            } else if part.contains("deletion") {
                deletions = part
                    .split_whitespace()
                    .next()
                    .unwrap_or("0")
                    .parse()
                    .unwrap_or(0);
            }
        }
    }

    (files_changed, insertions, deletions)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn native_push_verifies_the_push_receiver_when_fetch_url_differs() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let git = GitReleaseService;
        for args in [
            vec!["init", "-q", "-b", "release/test"],
            vec![
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@local",
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                "test",
            ],
            vec!["init", "--bare", "-q", "fetch.git"],
            vec!["init", "--bare", "-q", "push.git"],
            vec!["remote", "add", "origin", "fetch.git"],
            vec!["remote", "set-url", "--push", "origin", "push.git"],
        ] {
            git.run_git(&args, root).await.unwrap();
        }
        let oid = git.run_git(&["rev-parse", "HEAD"], root).await.unwrap();
        let receiver = PushReceiver::resolve(root.to_str().unwrap()).await.unwrap();
        let receipt = git
            .push_recorded_commit(
                root.to_str().unwrap(),
                "release/test",
                oid.trim(),
                &receiver.fingerprint(),
            )
            .await;
        assert!(
            receipt.is_ok(),
            "an exact push to the separate pushurl must be confirmed: {receipt:?}"
        );
    }

    const STAGE: &str = "state_11_manual_release";

    /// A release branch whose last commits have the given messages, with a
    /// change that is not committed yet.
    async fn changed_after(messages: &[String]) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let git = GitReleaseService;
        let run = async |args: &[&str]| git.run_git(args, dir.path()).await.unwrap();
        run(&["init", "-q", "-b", "release/test"]).await;
        run(&["config", "user.name", "Test"]).await;
        run(&["config", "user.email", "test@local"]).await;
        run(&["commit", "-q", "--allow-empty", "-m", "base"]).await;
        for message in messages {
            run(&["commit", "-q", "--allow-empty", "-m", message]).await;
        }
        std::fs::write(dir.path().join("changed-afterwards"), "x").unwrap();
        dir
    }

    #[tokio::test]
    async fn a_release_commit_is_not_repeated_after_the_worktree_changed() {
        let run = domain::ids::RunId::new();
        for earlier in [
            format!("[{run}] Title :: {STAGE}"),
            format!("[{run}] The title before it was renamed :: {STAGE}"),
            format!("KEY-1 [{run}] A long title\nthat a hook wrapped ::\n{STAGE}\n\nSigned-off-by: Test"),
        ] {
            let dir = changed_after(&[earlier.clone(), "later work".into()]).await;
            let root = dir.path().to_str().unwrap();
            let git = GitReleaseService;
            let state = async || {
                let head = git.run_git(&["rev-parse", "HEAD"], dir.path()).await.unwrap();
                (head, git.run_git(&["status", "--porcelain"], dir.path()).await.unwrap())
            };
            let before = state().await;
            let sha = git.run_git(&["rev-parse", "HEAD~1"], dir.path()).await.unwrap();

            let message = format!("[{run}] Title :: {STAGE}");
            let refused = git.commit_once(root, "release/test", &message, run, STAGE).await.unwrap_err();
            assert!(refused.to_string().contains(sha.trim()), "{earlier}: {refused}");
            assert_eq!(state().await, before, "{earlier}: nothing may be written");
        }
    }

    #[tokio::test]
    async fn a_release_commit_is_made_when_only_other_runs_and_stages_committed() {
        let run = domain::ids::RunId::new();
        let dir = changed_after(&[
            format!("[{}] Title :: {STAGE}", domain::ids::RunId::new()),
            format!("[{run}] Title :: {STAGE}_2"),
            format!("[{run}] Title :: state_1"),
        ])
        .await;
        let message = format!("[{run}] Title :: {STAGE}");
        let made = GitReleaseService
            .commit_once(dir.path().to_str().unwrap(), "release/test", &message, run, STAGE)
            .await
            .unwrap();
        let head = GitReleaseService.run_git(&["log", "-1", "--format=%H %s"], dir.path()).await.unwrap();
        assert_eq!(head.trim(), format!("{} {message}", made.commit_sha));
    }

    #[tokio::test]
    async fn a_release_commit_is_not_made_when_the_branch_cannot_be_searched() {
        let run = domain::ids::RunId::new();
        let dir = changed_after(&["earlier".into()]).await;
        let git = GitReleaseService;
        // Git can still commit on top of a history whose older part is unreadable.
        let lost = git.run_git(&["rev-parse", "HEAD~1"], dir.path()).await.unwrap();
        let (folder, file) = lost.trim().split_at(2);
        std::fs::remove_file(dir.path().join(".git/objects").join(folder).join(file)).unwrap();
        let head = git.run_git(&["rev-parse", "HEAD"], dir.path()).await.unwrap();

        let message = format!("[{run}] Title :: {STAGE}");
        let refused = git
            .commit_once(dir.path().to_str().unwrap(), "release/test", &message, run, STAGE)
            .await
            .unwrap_err();
        assert!(refused.to_string().contains("cannot check the branch"), "{refused:#}");
        assert_eq!(git.run_git(&["rev-parse", "HEAD"], dir.path()).await.unwrap(), head);
    }
}
