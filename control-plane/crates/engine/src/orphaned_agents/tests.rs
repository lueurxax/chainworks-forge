use super::*;
use db::repos::provider_sessions as sessions;
use db::session_store::{prepare_prompt, ProcessIdentity};
use tokio::process::{Child, Command};

struct Daemon {
    pool: PgPool,
    run: String,
}

impl Daemon {
    async fn new() -> Self {
        let pool = crate::pg_fixture::registered_pool().await;
        let run = domain::ids::RunId::new().to_string();
        sqlx::query("INSERT INTO ideas(id,title,body,status,created_at) VALUES('idea','t','b','active','now')").execute(&pool).await.unwrap();
        sqlx::query("INSERT INTO runs(id,idea_id,status,workflow_id,workflow_title,workspace_root,artifact_root,started_at) VALUES($1,'idea','running','w','W','/work','/work','now')")
            .bind(&run).execute(&pool).await.unwrap();
        Self { pool, run }
    }

    /// The previous daemon sent a prompt to this process.
    async fn prompted(&self, session: &str, process: Option<ProcessIdentity>) {
        prepare_prompt(&self.pool, &self.run, None, session, None, "claude", process.as_ref()).await.unwrap();
    }

    async fn state(&self, session: &str) -> (String, String) {
        let row = sessions::find_by_id(&self.pool, session).await.unwrap().unwrap();
        (row.lifecycle_state, row.process_fate)
    }
}

fn agent(command: &str) -> (Child, ProcessIdentity) {
    let child = Command::new("/bin/sh").args(["-c", command]).process_group(0).kill_on_drop(true)
        .stdout(std::process::Stdio::piped()).spawn().unwrap();
    let id = i64::from(child.id().unwrap());
    (child, crate::shutdown_service::process_identity(id).unwrap())
}

fn running() -> (String, String) {
    ("live".into(), "running".into())
}

fn settled() -> (String, String) {
    ("orphan_settled".into(), "absent_verified".into())
}

#[tokio::test]
async fn orphaned_agent_is_settled_only_when_it_is_gone() {
    let daemon = Daemon::new().await;
    let (mut child, process) = agent("exec sleep 60");
    daemon.prompted("agent", Some(process)).await;
    daemon.prompted("unidentified", None).await;
    let mut orphans = OrphanedAgents::find(&daemon.pool).await.unwrap();
    assert_eq!(orphans.settle(&daemon.pool).await, 1);
    assert_eq!(daemon.state("agent").await, running());

    child.kill().await.unwrap();
    assert_eq!(orphans.settle(&daemon.pool).await, 0);
    assert_eq!(daemon.state("agent").await, settled());
    assert_eq!(daemon.state("unidentified").await, running(), "nothing proves that it is gone");
}

/// The number of a process that is gone can belong to an unrelated one.
#[tokio::test]
async fn orphaned_agent_whose_number_was_reused_is_settled() {
    let daemon = Daemon::new().await;
    let (_unrelated, process) = agent("exec sleep 60");
    daemon.prompted("agent", Some(ProcessIdentity { start: "1.000000".into(), ..process })).await;
    let mut orphans = OrphanedAgents::find(&daemon.pool).await.unwrap();
    assert_eq!(orphans.settle(&daemon.pool).await, 0);
    assert_eq!(daemon.state("agent").await, settled());
}

#[tokio::test]
async fn orphaned_agent_is_held_by_a_command_it_left_behind() {
    use tokio::io::AsyncReadExt;
    let daemon = Daemon::new().await;
    let (mut child, process) = agent("sleep 60 >/dev/null 2>&1 & echo $!");
    let (group, mut left) = (process.id as i32, String::new());
    daemon.prompted("agent", Some(process)).await;
    child.stdout.take().unwrap().read_to_string(&mut left).await.unwrap();
    child.wait().await.unwrap();
    let mut orphans = OrphanedAgents::find(&daemon.pool).await.unwrap();
    assert_eq!(orphans.settle(&daemon.pool).await, 1);
    assert_eq!(daemon.state("agent").await, running());

    assert_eq!(unsafe { libc::kill(left.trim().parse().unwrap(), libc::SIGKILL) }, 0);
    while unsafe { libc::killpg(group, 0) } == 0 {
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert_eq!(orphans.settle(&daemon.pool).await, 0);
    assert_eq!(daemon.state("agent").await, settled());
}
