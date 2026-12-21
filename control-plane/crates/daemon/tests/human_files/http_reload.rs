//! Principal reload against a newly admitted PostgreSQL namespace.
mod publication_fixture {
    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../db/tests/support/human_publication.rs"
    ));
}
use super::{configured_daemon, request, Daemon, NOW, TOKEN};
use anyhow::{ensure, Result};
use db::repos::human_files::{self, PartInput, Publication};
use domain::ids::{IdeaId, RunId};
use serde_json::json;
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

#[tokio::test]
async fn human_file_http_observes_principal_reload_on_the_normal_daemon() -> Result<()> {
    // The daemon creates a Unix socket under its home. Managed Cargo's
    // scratch directory can exceed the platform socket-address limit.
    let tmp = tempfile::tempdir_in("/tmp")?;
    fs::set_permissions(tmp.path(), fs::Permissions::from_mode(0o700))?;
    let url = format!("{}", tmp.path().join("files.db").display());
    let pool = crate::pg_fixture::open(&url).await?;
    let idea = IdeaId::new();
    let run = RunId::new();
    sqlx::query("INSERT INTO ideas(id,title,body,created_at) VALUES($1,'demo','draft',$2)")
        .bind(idea.to_string())
        .bind(NOW)
        .execute(&pool)
        .await?;
    sqlx::query("INSERT INTO runs(id,idea_id,status,workflow_id,workflow_title,workspace_root,artifact_root,started_at) VALUES($1,$2,'running','test','test','unused','unused',$3)").bind(run.to_string()).bind(idea.to_string()).bind(NOW).execute(&pool).await?;
    db::writer::register_shared_writer(
        &pool,
        std::sync::Arc::new(db::writer::DbWriter::new(pool.clone())),
    )
    .await?;
    let source = publication_fixture::accepted_source(&pool, run).await?;
    let mut tx = pool.begin().await?;
    let version = human_files::publish_tx(
        &mut tx,
        &Publication {
            run_id: run,
            key: "result",
            title: "Result",
            approval_id: None,
            audience_principal: None,
            sources: &[source],
            parts: &[PartInput {
                title: "Result",
                mime_type: "text/plain",
                bytes: b"selected",
            }],
        },
    )
    .await?;
    tx.commit().await?;
    sqlx::query("UPDATE runs SET status='completed' WHERE id=$1")
        .bind(run.to_string())
        .execute(&pool)
        .await?;
    let _observer = crate::pg_fixture::daemon(tmp.path(), Some(&pool)).await?;
    let principals = tmp.path().join("principals.json");
    let configure = |scope: RunId| -> Result<()> {
        let staged = principals.with_extension("next");
        fs::write(
            &staged,
            serde_json::to_vec(
                &json!({"schema_version":3,"principals":[{"id":"reader","token":TOKEN,"class":"operator","run_scope":[scope.to_string()],"surface_policies":{"graphql":{"allow_queries":true}}}]}),
            )?,
        )?;
        fs::set_permissions(&staged, fs::Permissions::from_mode(0o600))?;
        fs::rename(staged, &principals)?;
        Ok(())
    };
    configure(run)?;
    let mut child = Daemon(
        configured_daemon(tmp.path(), "dev")
            .env(
                "AGENT_CATALOG_PATH",
                std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("../../../examples/agents/agents.yaml"),
            )
            .env("CHAINWORKS_PRINCIPALS_RELOAD_SECS", "1")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(fs::File::create(tmp.path().join("daemon.log"))?)
            .spawn()?,
    );
    let port_file = tmp.path().join("chainworks-test-app-support/daemon.port");
    let query = json!({"query":format!("{{ humanFile(versionId:\"{version}\"){{versionId}} }}")});
    let deadline = Instant::now() + Duration::from_secs(60);
    let port = loop {
        if let Ok(p) = fs::read_to_string(&port_file) {
            if let Ok(value) = request(p.trim(), "/graphql", Some(query.clone())) {
                if value["data"]["humanFile"]["versionId"] == version {
                    break p.trim().to_owned();
                }
            }
        }
        let status = child.0.try_wait()?;
        ensure!(
            status.is_none() && Instant::now() < deadline,
            "daemon did not serve requested human file (status {status:?}): {}",
            fs::read_to_string(tmp.path().join("daemon.log"))?
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    let get = || -> Result<String> {
        let output = Command::new("/usr/bin/curl")
            .args([
                "--silent",
                "--show-error",
                "--noproxy",
                "*",
                "--max-time",
                "3",
                "--write-out",
                "/%{http_code}",
                "--header",
                &format!("Authorization: Bearer {TOKEN}"),
                &format!("http://127.0.0.1:{port}/human-files/{version}/components/0"),
            ])
            .output()?;
        ensure!(output.status.success(), "GET failed");
        Ok(String::from_utf8(output.stdout)?)
    };
    assert_eq!(get()?, "selected/200");
    configure(RunId::new())?;
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        let response = request(&port, "/graphql", Some(query.clone()))?;
        if response["data"]["humanFile"].is_null() && get()? == "/404" {
            break;
        }
        ensure!(
            Instant::now() < deadline,
            "normal daemon kept serving a version outside the reloaded run scope"
        );
        tokio::time::sleep(Duration::from_millis(150)).await;
    }
    Ok(())
}
