use super::*;
use crate::session_store::{prepare_prompt, ProcessIdentity};

const SESSION: &str = "agent-session";

struct Source {
    pool: PgPool,
    run: String,
}

impl Source {
    async fn new() -> Result<Self> {
        let pool = crate::pg_fixture::registered("").await?;
        let run = domain::ids::RunId::new().to_string();
        sqlx::query("INSERT INTO ideas(id,title,body,status,created_at) VALUES('idea','t','b','active','now')").execute(&pool).await?;
        sqlx::query("INSERT INTO runs(id,idea_id,status,workflow_id,workflow_title,workspace_root,artifact_root,started_at) VALUES($1,'idea','running','w','W','/work','/work','now')")
            .bind(&run).execute(&pool).await?;
        Ok(Self { pool, run })
    }

    /// The agent process `id` receives a prompt.
    async fn prompt(&self, id: i64) -> Result<()> {
        let process = ProcessIdentity { id, start: format!("start-{id}") };
        prepare_prompt(&self.pool, &self.run, None, SESSION, None, "claude", Some(&process)).await
    }

    async fn end(&self, id: i64, end: ProcessEnd) -> Result<bool> {
        record_process_end(&self.pool, SESSION, &self.run, id, end).await
    }

    async fn state(&self) -> Result<(String, String, Option<i64>, bool)> {
        let row = find_by_id(&self.pool, SESSION).await?.context("session row")?;
        Ok((row.lifecycle_state, row.process_fate, row.process_id, row.process_fate_updated_at.is_some()))
    }
}

fn state(lifecycle: &str, fate: &str, process: i64, decided: bool) -> (String, String, Option<i64>, bool) {
    (lifecycle.into(), fate.into(), Some(process), decided)
}

#[tokio::test]
async fn process_end_is_recorded_once_for_its_own_session() -> Result<()> {
    for (end, lifecycle) in [
        (ProcessEnd::SelfExit, "self_exit_observed"),
        (ProcessEnd::Closed, "terminated_graceful"),
        (ProcessEnd::Killed, "terminated_by_kill"),
        (ProcessEnd::Orphan, "orphan_settled"),
    ] {
        let source = Source::new().await?;
        source.prompt(10).await?;
        assert_eq!(source.state().await?, state("live", "running", 10, false));
        let foreign = domain::ids::RunId::new().to_string();
        assert!(!record_process_end(&source.pool, SESSION, &foreign, 10, end).await?, "another run");
        assert!(source.end(10, end).await?, "{end:?}");
        assert_eq!(source.state().await?, state(lifecycle, "absent_verified", 10, true));
        assert!(!source.end(10, ProcessEnd::SelfExit).await?, "the first record stands");
        assert_eq!(source.state().await?, state(lifecycle, "absent_verified", 10, true));
    }
    Ok(())
}

/// A provider session can be opened again by a new process.
#[tokio::test]
async fn process_end_of_a_predecessor_does_not_end_a_reopened_session() -> Result<()> {
    let source = Source::new().await?;
    source.prompt(10).await?;
    assert!(source.end(10, ProcessEnd::Closed).await?);
    source.prompt(11).await?;
    assert_eq!(source.state().await?, state("live", "running", 11, false));
    assert!(!source.end(10, ProcessEnd::Killed).await?);
    assert_eq!(source.state().await?, state("live", "running", 11, false));
    assert!(source.end(11, ProcessEnd::Closed).await?);
    Ok(())
}

#[tokio::test]
async fn process_end_does_not_decide_an_unproven_identity() -> Result<()> {
    let source = Source::new().await?;
    source.prompt(10).await?;
    assert!(update_process_fate(&source.pool, SESSION, "identity_ambiguous").await?);
    assert!(!source.end(10, ProcessEnd::Killed).await?);
    assert_eq!(source.state().await?, state("live", "identity_ambiguous", 10, true));
    assert!(source.prompt(11).await.is_err(), "a held session takes no prompt");
    Ok(())
}

#[tokio::test]
async fn running_processes_are_listed_with_their_identity() -> Result<()> {
    let source = Source::new().await?;
    let listed = async || -> Result<Vec<_>> {
        let rows = find_running_processes(&source.pool).await?;
        Ok(rows.into_iter().map(|row| (row.provider_session_id, row.run_id, row.process)).collect())
    };
    insert(&source.pool, "never-started", &source.run, None, "claude").await?;
    source.prompt(10).await?;
    let process = ProcessIdentity { id: 10, start: "start-10".into() };
    assert_eq!(listed().await?, [(SESSION.to_owned(), source.run.clone(), process)]);
    source.end(10, ProcessEnd::Closed).await?;
    assert!(listed().await?.is_empty());
    Ok(())
}
