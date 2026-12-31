//! P116 material is a sealed human file publication. Every byte a person
//! decides on is stored in PostgreSQL with the manifest that names it.
#[path = "p116/preparation.rs"]
mod preparation;

use anyhow::Result;
use db::repos::{human_files, human_presentations as human, review_source_access::Recipient};
use domain::ids::RunId;
use serde_json::Value;
use sqlx::PgPool;
use std::collections::BTreeMap;

const RUN: &str = "00000000-0000-4000-8000-000000000001";
const STAGE: &str = "00000000-0000-4000-8000-000000000003";
const INPUTS: [&str; 1] = ["proposal_current"];

pub async fn store() -> Result<PgPool> {
    db::test_postgres::registered("").await
}

/// Damage a saved row the way storage loss would, below the command rules.
pub async fn damage(pool: &PgPool, sql: &'static str, sha256: &str) -> Result<()> {
    let changed = sqlx::query(sql).bind(sha256).execute(pool).await?.rows_affected();
    anyhow::ensure!(changed > 0, "the fixture did not reach the saved bytes");
    Ok(())
}

pub const LOSE_BODY: &str = "DELETE FROM public.publication_guards
    WHERE store_id=current_setting('chainworks.store_id') AND relation='record_human_file_chunks'
      AND facts->>'object_sha256'=$1";

fn run_id() -> RunId {
    RUN.parse().unwrap()
}

fn vector() -> (Vec<u8>, BTreeMap<String, Vec<u8>>) {
    let vectors: Value = serde_json::from_str(include_str!(
        "../../../../examples/fixtures/p116/manifest-vectors.json"
    ))
    .unwrap();
    let v = &vectors["vectors"][0];
    let bodies = v["components"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| {
            (
                p["id"].as_str().unwrap().into(),
                p["utf8"].as_str().unwrap().as_bytes().to_vec(),
            )
        })
        .collect();
    (v["manifest_utf8"].as_str().unwrap().as_bytes().to_vec(), bodies)
}

/// The shared vector names accepted outputs. Store them so that publication
/// finds the exact source versions the manifest claims.
async fn seed(pool: &PgPool) -> Result<(Vec<u8>, BTreeMap<String, Vec<u8>>)> {
    sqlx::query("INSERT INTO ideas(id,title,body,created_at) VALUES ('idea','idea','body','now')")
        .execute(pool)
        .await?;
    sqlx::query("INSERT INTO runs(id,idea_id,status,workflow_id,workflow_title,workspace_root,artifact_root,started_at,current_state) VALUES ($1,'idea','waiting_approval','wf','wf','unused','unused','now','state_6_implementation_approval')")
        .bind(RUN).execute(pool).await?;
    for (id, stage, status) in [
        (STAGE, "state_6_implementation_approval", "waiting_approval"),
        ("00000000-0000-4000-8000-000000000004", "review", "running"),
    ] {
        sqlx::query("INSERT INTO stage_executions(id,run_id,stage_id,label,status,started_at) VALUES ($1,$2,$3,'Fixture',$4,'now')")
            .bind(id).bind(RUN).bind(stage).bind(status).execute(pool).await?;
    }
    sqlx::query("INSERT INTO approvals(id,run_id,stage_id,decision,requested_at) VALUES ('00000000-0000-4000-8000-000000000002',$1,'state_6_implementation_approval','requested','now')")
        .bind(RUN).execute(pool).await?;
    let outputs = INPUTS.iter().map(|n| (n.to_string(), format!("Accepted {n}\n"))).collect();
    let generation = db::repos::workflow_outputs::commit(
        pool,
        &db::repos::workflow_outputs::CommitOutputs {
            run_id: run_id(),
            stage_execution_id: "00000000-0000-4000-8000-000000000004",
            agent_execution_id: None,
            expected_generation: 0,
            idempotency_key: "basis",
            inputs: &[],
            outputs: &outputs,
        },
    )
    .await?;
    let (manifest, bodies) = vector();
    let mut manifest: Value = serde_json::from_slice(&manifest)?;
    manifest["inputs"] = INPUTS
        .iter()
        .map(|name| {
            serde_json::json!({
                "name":name,"generation":generation,
                "sha256":domain::human_presentations::sha256(outputs[*name].as_bytes()),
                "source_stage_execution_id":"00000000-0000-4000-8000-000000000004","iteration":0,
            })
        })
        .collect();
    manifest["proposal_sha256"] = manifest["inputs"][0]["sha256"].clone();
    // The publication store keeps media types without spaces.
    for part in manifest["parts"].as_array_mut().unwrap() {
        part["mime_type"] = "text/plain;charset=utf-8".into();
    }
    Ok((serde_json::to_vec(&manifest)?, bodies))
}

#[tokio::test]
async fn material_survives_restart_and_publishes_exactly_once() -> Result<()> {
    let root = tempfile::tempdir()?;
    let name = root.path().join("material").display().to_string();
    let db = db::test_postgres::registered(&name).await?;
    let (manifest, bodies) = seed(&db).await?;
    // A writer that is lost before commit leaves no visible version behind.
    let mut tx = db::writer::begin_repository_transaction(&db, "human_presentations.publish").await?;
    human::PreparedPublication::new(&manifest, &bodies, "publication-key", "Approval")?
        .publish_tx(&mut tx)
        .await?;
    drop(tx);
    assert!(human::list_human_files(&db, run_id()).await?.is_empty());

    let saved = human::publish(&db, &manifest, &bodies, "publication-key", "Approval").await?;
    db.close().await;
    let db = db::test_postgres::registered(&name).await?;
    let replay = human::publish(&db, &manifest, &bodies, "publication-key", "Approval").await?;
    assert_eq!(replay.version_id, saved.version_id);
    let rows = human::list_human_files(&db, run_id()).await?;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].manifest_size, manifest.len() as i64);
    let material = human::read_human_file(&db, run_id(), &saved.version_id).await?;
    assert_eq!(material.manifest_bytes, manifest);
    assert_eq!(
        human::read_component(&db, run_id(), &saved.version_id, "presentation").await?,
        bodies["presentation"]
    );
    // The same version is an ordinary human file. No second reader is needed.
    let reader = Recipient::Principal { run_id: run_id(), principal_id: "operator".into() };
    let listed = human_files::list(&db, &reader).await?;
    assert_eq!(listed.iter().map(|f| &f.version_id).collect::<Vec<_>>(), [&saved.version_id]);
    let part = material.manifest.parts.iter().position(|p| p.id == "presentation").unwrap();
    let mut stream = human_files::stream(&db, &reader, &saved.version_id, &part.to_string())
        .await?
        .unwrap();
    let mut streamed = vec![];
    while let Some(chunk) = stream.next_chunk().await? {
        streamed.extend(chunk);
    }
    assert_eq!(streamed, bodies["presentation"]);
    Ok(())
}

#[tokio::test]
async fn sealed_material_cannot_be_changed_extended_or_removed() -> Result<()> {
    let db = store().await?;
    let (manifest, bodies) = seed(&db).await?;
    let saved = human::publish(&db, &manifest, &bodies, "key", "Approval").await?;
    for (statement, reason) in [
        ("UPDATE human_presentations SET bundle_sha256=repeat('0',64) WHERE version_id=$1", "P116_IMMUTABLE_PUBLICATION"),
        ("DELETE FROM human_presentations WHERE version_id=$1", "P116_IMMUTABLE_PUBLICATION"),
        ("UPDATE human_file_publications SET title='Other' WHERE version_id=$1", "P116_IMMUTABLE_PUBLICATION"),
        ("DELETE FROM human_file_publications WHERE version_id=$1", "P116_IMMUTABLE_PUBLICATION"),
        ("UPDATE human_file_components SET title='Other' WHERE version_id=$1", "P116_IMMUTABLE_COMPONENT"),
        ("DELETE FROM human_file_components WHERE version_id=$1", "P116_IMMUTABLE_COMPONENT"),
        ("INSERT INTO human_file_components(version_id,ordinal,title,mime_type,sha256,byte_length) VALUES($1,99,'Late','text/plain',repeat('0',64),0)", "P116_IMMUTABLE_COMPONENT"),
        ("UPDATE human_file_chunks SET body='\\x00' WHERE object_sha256=(SELECT sha256 FROM human_file_components WHERE version_id=$1 LIMIT 1)", "P116_MATERIAL_RETAINED"),
        ("DELETE FROM human_file_chunks WHERE object_sha256=(SELECT sha256 FROM human_file_components WHERE version_id=$1 LIMIT 1)", "P116_MATERIAL_RETAINED"),
    ] {
        let error = sqlx::query(statement).bind(&saved.version_id).execute(&db).await.expect_err(statement);
        assert!(error.to_string().contains(reason), "{statement}: {error}");
    }
    assert_eq!(
        human::read_human_file(&db, run_id(), &saved.version_id).await?.manifest_bytes,
        manifest
    );
    Ok(())
}

#[tokio::test]
async fn wrong_run_missing_and_tampered_parts_cannot_be_opened() -> Result<()> {
    let db = store().await?;
    let (manifest, bodies) = seed(&db).await?;
    let saved = human::publish(&db, &manifest, &bodies, "key", "Approval").await?;
    assert!(human::read_human_file(&db, RunId::new(), &saved.version_id).await.is_err());
    let hash = domain::human_presentations::sha256(&bodies["presentation"]);
    for sql in [
        "UPDATE public.publication_guards SET facts=jsonb_set(facts,'{body}',to_jsonb('\\x00'::text))
         WHERE store_id=current_setting('chainworks.store_id') AND relation='record_human_file_chunks'
           AND facts->>'object_sha256'=$1",
        LOSE_BODY,
    ] {
        damage(&db, sql, &hash).await?;
        for error in [
            human::read_human_file(&db, run_id(), &saved.version_id).await.err().unwrap(),
            human::read_component(&db, run_id(), &saved.version_id, "presentation").await.unwrap_err(),
        ] {
            assert!(format!("{error:#}").contains("PRESENTATION_UNAVAILABLE"), "{error:#}");
        }
    }
    assert_eq!(
        human::list_human_files(&db, run_id()).await?.len(),
        1,
        "Unavailable history remains identifiable"
    );
    Ok(())
}

#[tokio::test]
async fn changed_key_reuse_conflicts_and_other_material_stays_separate() -> Result<()> {
    let db = store().await?;
    let (manifest, bodies) = seed(&db).await?;
    human::publish(&db, &manifest, &bodies, "key", "Approval").await?;
    assert!(human::publish(&db, &manifest, &bodies, "key", "Different title").await.is_err());
    let mut second: Value = serde_json::from_slice(&manifest)?;
    second["version_id"] = "second-human-material".into();
    second["approval_id"] = Value::Null;
    second["request_version"] = Value::Null;
    let second = serde_json::to_vec(&second)?;
    assert!(human::publish(&db, &second, &bodies, "key", "Approval").await.is_err());
    human::publish(&db, &second, &bodies, "final-result", "Final result").await?;
    let files = human::list_human_files(&db, run_id()).await?;
    assert_eq!(
        files.iter().map(|f| f.title.as_str()).collect::<Vec<_>>(),
        ["Final result", "Approval"]
    );
    Ok(())
}

#[tokio::test]
async fn only_a_lost_optional_part_leaves_the_presentation_available() -> Result<()> {
    let db = store().await?;
    let (manifest, mut bodies) = seed(&db).await?;
    let mut manifest: Value = serde_json::from_slice(&manifest)?;
    let extra = b"optional attachment".to_vec();
    let hash = domain::human_presentations::sha256(&extra);
    manifest["parts"].as_array_mut().unwrap().push(serde_json::json!({
        "id":"optional","name":"Optional attachment","mime_type":"text/plain",
        "length":extra.len(),"sha256":hash,"required":false
    }));
    let manifest = serde_json::to_vec(&manifest)?;
    assert!(
        human::publish(&db, &manifest, &bodies, "key", "Approval").await.is_err(),
        "a named part must have its bytes when it is published"
    );
    bodies.insert("optional".into(), extra);
    let saved = human::publish(&db, &manifest, &bodies, "key", "Approval").await?;
    damage(&db, LOSE_BODY, &hash).await?;
    let material = human::verify_material(&db, run_id(), &saved.version_id).await?;
    assert!(!material.bodies.contains_key("optional"));
    damage(&db, LOSE_BODY, &domain::human_presentations::sha256(&bodies["presentation"])).await?;
    assert!(human::verify_material(&db, run_id(), &saved.version_id).await.is_err());
    Ok(())
}
