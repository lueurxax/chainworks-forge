use std::{collections::BTreeMap, path::PathBuf, sync::Arc};

use anyhow::Result;
use db::repos::workflow_outputs::{self as outputs, CommitOutputs};
use domain::ids::{IdeaId, RunId, StageExecutionId};
use engine::workflow_bundle::{export_accepted_bundle, pin_file_bundle};
use sqlx::PgPool;

const NAMES: [&str; 3] = [
    "proposal_current",
    "proposal_revision_summary",
    "proposal_feedback_coverage",
];

struct Fixture {
    _directory: tempfile::TempDir,
    pool: PgPool,
    run: RunId,
    stage: String,
    root: PathBuf,
    database_url: String,
}

impl Fixture {
    async fn new() -> Result<Self> {
        Self::new_with_storage(false).await
    }

    async fn new_with_storage(persistent: bool) -> Result<Self> {
        let directory = tempfile::tempdir()?;
        let root = directory.path().canonicalize()?.join("export");
        std::fs::create_dir(&root)?;
        let database_url = if persistent {
            format!(
                "{}",
                root.parent().unwrap().join("control-plane.db").display()
            )
        } else {
            "".to_owned()
        };
        let pool = crate::pg_fixture::open(&database_url).await?;
        db::writer::register_shared_writer(
            &pool,
            Arc::new(db::writer::DbWriter::new(pool.clone())),
        )
        .await?;
        let run = RunId::new();
        let idea = IdeaId::new().to_string();
        let stage = StageExecutionId::new().to_string();
        sqlx::query("INSERT INTO ideas(id,title,body,created_at) VALUES ($1,'test','test','now')")
            .bind(&idea)
            .execute(&pool)
            .await?;
        sqlx::query("INSERT INTO runs(id,idea_id,status,workflow_id,workflow_title,workspace_root,artifact_root,started_at,current_state) VALUES ($1,$2,'running','wf','wf','unused','unused','now','refine')")
            .bind(run.to_string()).bind(idea).execute(&pool).await?;
        sqlx::query("INSERT INTO stage_executions(id,run_id,stage_id,label,status,started_at) VALUES ($1,$2,'refine','refine','running','now')")
            .bind(&stage).bind(run.to_string()).execute(&pool).await?;
        Ok(Self {
            _directory: directory,
            pool,
            run,
            stage,
            root,
            database_url,
        })
    }

    fn request<'a>(
        &'a self,
        key: &'a str,
        expected: i64,
        data: &'a BTreeMap<String, String>,
    ) -> CommitOutputs<'a> {
        CommitOutputs {
            run_id: self.run,
            stage_execution_id: &self.stage,
            agent_execution_id: None,
            expected_generation: expected,
            idempotency_key: key,
            inputs: &[],
            outputs: data,
        }
    }

    async fn commit(&self, label: &str, expected: i64) -> Result<i64> {
        outputs::commit(&self.pool, &self.request(label, expected, &bundle(label))).await
    }

    fn bundle_root(&self) -> PathBuf {
        self.root
            .join(format!("evidence/runs/{}/workflow-bundles", self.run))
    }
}

fn bundle(label: &str) -> BTreeMap<String, String> {
    NAMES
        .into_iter()
        .map(|name| (name.to_owned(), format!("{label}:{name}")))
        .collect()
}

#[tokio::test]
async fn reader_pins_all_three_old_outputs_across_acceptance_and_pointer_switch() -> Result<()> {
    let f = Fixture::new().await?;
    assert_eq!(f.commit("old", 0).await?, 1);
    let old = export_accepted_bundle(&f.pool, f.run, 1, &f.root).await?;
    assert_eq!(old.run_id, f.run);
    assert_eq!(old.generation, 1);
    assert_eq!(old.stage_execution_id, f.stage);
    assert_eq!(old.read(NAMES[0])?, "old:proposal_current");

    assert_eq!(f.commit("new", 1).await?, 2);
    assert!(
        pin_file_bundle(&f.pool, f.run, &f.root).await.is_err(),
        "postcommit/preexport must hold new readers"
    );
    assert_eq!(old.read(NAMES[1])?, "old:proposal_revision_summary");
    let new = export_accepted_bundle(&f.pool, f.run, 2, &f.root).await?;
    assert_eq!(new.generation, 2);
    assert_eq!(old.read(NAMES[2])?, "old:proposal_feedback_coverage");
    let pinned = pin_file_bundle(&f.pool, f.run, &f.root).await?;
    for name in NAMES {
        assert_eq!(pinned.read(name)?, format!("new:{name}"));
    }
    assert!(pinned.read("../proposal_current").is_err());
    assert!(pinned.read("score_lift_backlog").is_err());
    assert!(
        export_accepted_bundle(&f.pool, f.run, 1, &f.root)
            .await
            .is_err(),
        "old export cannot regress the pointer"
    );
    Ok(())
}

#[tokio::test]
async fn prepared_private_bytes_and_a_forged_pointer_are_not_acceptance() -> Result<()> {
    let f = Fixture::new_with_storage(true).await?;
    let values = NAMES
        .into_iter()
        .map(|name| (name.to_owned(), "private".repeat(1024)))
        .collect();
    let request = f.request("private", 0, &values);
    let _prepared = outputs::prepare(&f.pool, &request).await?;
    assert!(export_accepted_bundle(&f.pool, f.run, 1, &f.root)
        .await
        .is_err());
    assert!(pin_file_bundle(&f.pool, f.run, &f.root).await.is_err());
    assert_eq!(outputs::current_generation(&f.pool, f.run).await?, 0);

    assert_eq!(f.commit("accepted", 0).await?, 1);
    export_accepted_bundle(&f.pool, f.run, 1, &f.root).await?;
    let path = f.bundle_root().join("current.json");
    let mut pointer: serde_json::Value = serde_json::from_slice(&std::fs::read(&path)?)?;
    pointer["generation"] = 2.into();
    std::fs::write(path, serde_json::to_vec(&pointer)?)?;
    assert!(pin_file_bundle(&f.pool, f.run, &f.root).await.is_err());
    Ok(())
}

#[tokio::test]
async fn outputs_from_mixed_accepted_generations_cannot_be_exported_as_one_bundle() -> Result<()> {
    let f = Fixture::new().await?;
    f.commit("old", 0).await?;
    export_accepted_bundle(&f.pool, f.run, 1, &f.root).await?;
    let partial = BTreeMap::from([(NAMES[0].to_owned(), "partial".to_owned())]);
    outputs::commit(&f.pool, &f.request("partial", 1, &partial)).await?;
    assert!(export_accepted_bundle(&f.pool, f.run, 2, &f.root)
        .await
        .is_err());
    assert!(pin_file_bundle(&f.pool, f.run, &f.root).await.is_err());
    Ok(())
}

#[tokio::test]
async fn interrupted_export_resumes_without_a_second_sqlite_acceptance() -> Result<()> {
    let f = Fixture::new_with_storage(true).await?;
    f.commit("accepted", 0).await?;
    let relative = format!("evidence/runs/{}/workflow-bundles/1/{}", f.run, NAMES[0]);
    db::evidence_spool::write_spool_file(
        &f.root,
        &f.run.to_string(),
        &relative,
        b"accepted:proposal_current",
    )
    .await?;
    assert!(pin_file_bundle(&f.pool, f.run, &f.root).await.is_err());
    let first = export_accepted_bundle(&f.pool, f.run, 1, &f.root).await?;
    drop(first);
    std::fs::remove_file(f.bundle_root().join("current.json"))?;
    let reopened = crate::pg_fixture::open(&f.database_url).await?;
    let resumed = export_accepted_bundle(&reopened, f.run, 1, &f.root).await?;
    assert_eq!(resumed.generation, 1);
    for name in NAMES {
        assert_eq!(resumed.read(name)?, format!("accepted:{name}"));
    }
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM workflow_output_generations WHERE run_id=$1"
        )
        .bind(f.run.to_string())
        .fetch_one(&f.pool)
        .await?,
        1
    );
    Ok(())
}

#[tokio::test]
async fn accepted_absence_holds_export_while_unrelated_generations_do_not() -> Result<()> {
    let f = Fixture::new().await?;
    f.commit("old", 0).await?;
    export_accepted_bundle(&f.pool, f.run, 1, &f.root).await?;
    let unrelated = BTreeMap::from([("score_lift_backlog".to_owned(), "new review".to_owned())]);
    outputs::commit(&f.pool, &f.request("review", 1, &unrelated)).await?;
    assert_eq!(
        pin_file_bundle(&f.pool, f.run, &f.root).await?.generation,
        1
    );
    sqlx::query("INSERT INTO workflow_output_absences(run_id,generation,name) VALUES ($1,2,$2)")
        .bind(f.run.to_string())
        .bind(NAMES[2])
        .execute(&f.pool)
        .await?;
    assert!(
        pin_file_bundle(&f.pool, f.run, &f.root).await.is_err(),
        "accepted removal invalidates an older export"
    );
    assert!(export_accepted_bundle(&f.pool, f.run, 1, &f.root)
        .await
        .is_err());
    Ok(())
}

#[tokio::test]
async fn tampered_output_and_manifest_producer_fail_closed() -> Result<()> {
    let f = Fixture::new().await?;
    f.commit("accepted", 0).await?;
    let pinned = export_accepted_bundle(&f.pool, f.run, 1, &f.root).await?;
    let path = f.bundle_root().join("1").join(NAMES[1]);
    std::fs::write(&path, "tampered")?;
    assert!(pinned.read(NAMES[1]).is_err());
    assert!(pin_file_bundle(&f.pool, f.run, &f.root).await.is_err());
    assert!(export_accepted_bundle(&f.pool, f.run, 1, &f.root)
        .await
        .is_err());
    std::fs::write(path, "accepted:proposal_revision_summary")?;
    let manifest = f.bundle_root().join("1/manifest.json");
    let mut value: serde_json::Value = serde_json::from_slice(&std::fs::read(&manifest)?)?;
    value["stage_execution_id"] = "foreign-producer".into();
    std::fs::write(manifest, serde_json::to_vec(&value)?)?;
    assert!(pin_file_bundle(&f.pool, f.run, &f.root).await.is_err());
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn symlinked_output_pointer_and_export_path_are_denied() -> Result<()> {
    use std::os::unix::fs::symlink;
    let f = Fixture::new().await?;
    f.commit("accepted", 0).await?;
    let pinned = export_accepted_bundle(&f.pool, f.run, 1, &f.root).await?;
    let outside = tempfile::tempdir()?;
    let outside_file = outside.path().join("output");
    std::fs::write(&outside_file, "accepted:proposal_current")?;
    let output = f.bundle_root().join("1").join(NAMES[0]);
    std::fs::remove_file(&output)?;
    symlink(&outside_file, &output)?;
    assert!(pinned.read(NAMES[0]).is_err());
    assert!(export_accepted_bundle(&f.pool, f.run, 1, &f.root)
        .await
        .is_err());
    std::fs::remove_file(output)?;
    let pointer = f.bundle_root().join("current.json");
    std::fs::remove_file(&pointer)?;
    symlink(&outside_file, &pointer)?;
    assert!(pin_file_bundle(&f.pool, f.run, &f.root).await.is_err());
    assert!(export_accepted_bundle(&f.pool, f.run, 1, &f.root)
        .await
        .is_err());
    let link_root = f.root.parent().unwrap().join("linked-export");
    symlink(&f.root, &link_root)?;
    assert!(export_accepted_bundle(&f.pool, f.run, 1, &link_root)
        .await
        .is_err());
    assert!(pin_file_bundle(&f.pool, f.run, &link_root).await.is_err());
    std::fs::rename(
        f.bundle_root(),
        f.bundle_root().with_file_name("old-bundles"),
    )?;
    symlink(outside.path(), f.bundle_root())?;
    assert!(export_accepted_bundle(&f.pool, f.run, 1, &f.root)
        .await
        .is_err());
    assert!(pin_file_bundle(&f.pool, f.run, &f.root).await.is_err());
    assert_eq!(pinned.read(NAMES[1])?, "accepted:proposal_revision_summary");
    assert_eq!(std::fs::read_dir(outside.path())?.count(), 1);
    Ok(())
}

#[cfg(test)]
mod pg_fixture {
    include!(concat!(env!("CARGO_MANIFEST_DIR"), "/../db/src/test_postgres.rs"));
}
