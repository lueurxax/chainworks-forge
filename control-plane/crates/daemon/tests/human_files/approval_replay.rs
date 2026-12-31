//! A person whose client lost the answer repeats the same decision against a
//! daemon that started again. The first settlement must be the only one.
#[path = "../../../engine/tests/support/p116.rs"]
mod fixture;
use super::{configured_daemon, request, Daemon, TOKEN};
use anyhow::{ensure, Context, Result};
use fixture::{APPROVAL, LEGACY_APPROVAL, LEGACY_RUN, RUN};
use serde_json::{json, Value};
use std::io::Write;
use std::{fs, net::TcpStream, os::unix::fs::PermissionsExt, path::Path, process::Stdio};
use std::time::{Duration, Instant};

fn graphql(port: &str, query: &str) -> Result<Value> {
    let response = request(port, "/graphql", Some(json!({ "query": query })))?;
    ensure!(response["errors"].is_null(), "GraphQL rejected the request: {}", response["errors"]);
    Ok(response["data"].clone())
}

async fn start(root: &Path) -> Result<(Daemon, String)> {
    let port_file = root.join("chainworks-test-app-support/daemon.port");
    let _ = fs::remove_file(&port_file);
    let mut daemon = Daemon(
        configured_daemon(root, "dev")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(fs::File::create(root.join("daemon.log"))?)
            .spawn()?,
    );
    let deadline = Instant::now() + Duration::from_secs(90);
    loop {
        if let Ok(port) = fs::read_to_string(&port_file) {
            let port = port.trim();
            if graphql(port, "{operatorPrincipalId}").is_ok() {
                return Ok((daemon, port.to_owned()));
            }
        }
        let status = daemon.0.try_wait()?;
        ensure!(
            status.is_none() && Instant::now() < deadline,
            "the daemon is not ready (status {status:?}): {}",
            fs::read_to_string(root.join("daemon.log"))?
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// Send the complete command and never read its answer.
fn send_without_reading(port: &str, query: &str) -> Result<TcpStream> {
    let body = json!({ "query": query }).to_string();
    let mut client = TcpStream::connect(format!("127.0.0.1:{port}"))?;
    write!(
        client,
        "POST /graphql HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: application/json\r\n\
         Authorization: Bearer {TOKEN}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )?;
    Ok(client)
}

async fn settlements(pool: &sqlx::PgPool, run: &str, approval: &str) -> Result<Vec<(String, String)>> {
    Ok(sqlx::query_as(
        "SELECT j.id,a.decided_at FROM command_journal j JOIN approvals a ON a.run_id=j.run_id
         WHERE j.run_id=$1 AND j.command_type='ResolveApproval' AND a.id=$2 AND a.decision='granted'",
    )
    .bind(run)
    .bind(approval)
    .fetch_all(pool)
    .await?)
}

#[tokio::test]
async fn p116_lost_response_and_restart_preserve_both_settlements() -> Result<()> {
    let home = tempfile::tempdir_in("/tmp")?;
    let root = home.path().canonicalize()?;
    fs::set_permissions(&root, fs::Permissions::from_mode(0o700))?;
    let pool = fixture::stored_fixture(&root, true).await?;
    fixture::add_legacy_request(&pool).await?;
    let context = db::repos::human_presentations::approvals::refresh_approval(&pool, APPROVAL)
        .await?
        .context("the strict request must be ready")?;
    let (version, bundle) = (context.version_id.unwrap(), context.bundle_sha256.unwrap());
    let (pool, _) = crate::pg_fixture::daemon(&root, Some(&pool)).await?;
    let principals = root.join("principals.json");
    fs::write(
        &principals,
        json!({"schema_version":3,"principals":[{"id":"operator","token":TOKEN,"class":"operator",
            "surface_policies":{"graphql":{"allow_queries":true,"allowed_mutations":["approveApproval"]}}}]})
        .to_string(),
    )?;
    fs::set_permissions(&principals, fs::Permissions::from_mode(0o600))?;

    let approve = |approval: &str, witness: String| {
        let key = uuid::Uuid::new_v4();
        format!("mutation{{approveApproval(approvalId:\"{approval}\",requestId:\"{key}\"{witness}){{journalId approval{{id decision}}}}}}")
    };
    let witness =
        format!(",requestVersion:{},bundleSha256:\"{bundle}\"", context.request_version);
    let commands = [
        (RUN, APPROVAL, approve(APPROVAL, witness)),
        (LEGACY_RUN, LEGACY_APPROVAL, approve(LEGACY_APPROVAL, String::new())),
    ];
    let history = |run: &str| {
        format!("{{approvalHistory(runId:\"{run}\"){{id runId stageId decision comment decidedAt presentationContract requestVersion bundleSha256 humanFileVersionId presentationState}}}}")
    };
    let material = format!("{{humanFile(versionId:\"{version}\"){{manifestUtf8 bundleSha256}}}}");

    let (daemon, port) = start(&root).await?;
    let mut originals = Vec::new();
    for (run, approval, query) in &commands {
        let unread = send_without_reading(&port, query)?;
        let deadline = Instant::now() + Duration::from_secs(30);
        let settled = loop {
            if let Some(settled) = settlements(&pool, run, approval).await?.pop() {
                break settled;
            }
            ensure!(Instant::now() < deadline, "the unread decision was not saved");
            tokio::time::sleep(Duration::from_millis(25)).await;
        };
        drop(unread);
        originals.push((settled, graphql(&port, &history(run))?));
    }
    let saved = graphql(&port, &material)?;
    let raw = saved["humanFile"]["manifestUtf8"].as_str().context("the saved manifest is missing")?;
    assert_eq!(domain::human_presentations::sha256(raw.as_bytes()), bundle);
    drop(daemon);

    let (_daemon, port) = start(&root).await?;
    for ((run, approval, query), (settled, seen)) in commands.iter().zip(&originals) {
        let answer = graphql(&port, query)?;
        assert_eq!(answer["approveApproval"]["journalId"], settled.0);
        assert_eq!(answer["approveApproval"]["approval"], json!({"id":approval,"decision":"granted"}));
        assert_eq!(settlements(&pool, run, approval).await?, [settled.clone()]);
        assert_eq!(&graphql(&port, &history(run))?, seen);
    }
    assert_eq!(graphql(&port, &material)?, saved);
    Ok(())
}
