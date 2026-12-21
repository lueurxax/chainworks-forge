use super::*;
use db::repos::review_source_access::{configure, PolicyRule, Recipient};
use engine::release::{
    coordinator::ReleaseResult, git::ReleaseManifest, receipt::DeliveryReceiptBuilder,
};

#[tokio::test]
async fn p113_legacy_artifact_seed_guards_physical_receipts_and_manifest() -> Result<()> {
    let origin = Fixture::new().await?;
    let f = Fixture::on(origin.pool.clone()).await?;
    let title = "Private legacy release Nimbus";
    sqlx::query("UPDATE runs SET idea_id=(SELECT idea_id FROM runs WHERE id=$1) WHERE id=$2")
        .bind(origin.run.to_string())
        .bind(f.run.to_string())
        .execute(&f.pool)
        .await?;
    let mut run = db::repos::runs::find_by_id(&f.pool, f.run).await?.unwrap();
    sqlx::query("UPDATE ideas SET title=$1 WHERE id=$2")
        .bind(title)
        .bind(run.idea_id.to_string())
        .execute(&f.pool)
        .await?;
    let worktree = f
        .root
        .path()
        .join(".chainworks/worktrees/cw-private-legacy-release-nimbus")
        .display()
        .to_string();
    let branch = "cw/private-legacy-release-nimbus";
    run.worktree_root = Some(worktree.clone());
    let config = domain::run::DeliveryConfiguration {
        repo_identifier: "fixture".into(),
        repo_root: run.workspace_root.clone(),
        base_branch: "main".into(),
        worktree_base_path: worktree,
        target_branch: branch.into(),
        release_target_id: None,
        release_mode: None,
    };
    let manifest = ReleaseManifest {
        commit_sha: "abc123".into(),
        branch: branch.into(),
        remote: "local".into(),
        commit_message: format!("Implement {title}"),
        files_changed: 1,
        insertions: 1,
        deletions: 0,
        timestamp: chrono::Utc::now(),
    };
    let release = ReleaseResult {
        git_manifest: Some(manifest.clone()),
        git_receipt: None,
        bundle_manifest: None,
        upload_receipt: None,
        succeeded: true,
        failure_stage: None,
        failure_reason: None,
    };
    let receipt = DeliveryReceiptBuilder::build_receipt(
        &run,
        &config,
        Some(&release),
        None,
        None,
        title,
        None,
    )
    .unwrap();
    let mut artifacts = vec![];
    for (name, value) in [
        ("delivery_receipt", serde_json::to_value(receipt)?),
        ("release_manifest", serde_json::to_value(manifest)?),
    ] {
        let path = f.root.path().join(format!("{name}.json"));
        let body = serde_json::to_string_pretty(&value)?;
        std::fs::write(&path, &body)?;
        let id = domain::ids::ArtifactId::new().to_string();
        sqlx::query("INSERT INTO artifacts(id,run_id,stage_id,agent_id,name,contract_id,format,file_path,size_bytes,provider,created_at) VALUES($1,$2,'release','commit_and_push_to_github',$3,$4,'json',$5,$6,'system','2026-12-09T00:00:00Z')")
            .bind(&id).bind(f.run.to_string()).bind(name).bind(name).bind(path.to_str()).bind(body.len() as i64).execute(&f.pool).await?;
        artifacts.push((id, name, path, body));
    }
    db::repos::projections::upsert_artifact_index_entry(&f.pool, f.run).await?;
    let schema = async_graphql::Schema::build(
        graphql_server::schema::QueryRoot,
        async_graphql::EmptyMutation,
        async_graphql::EmptySubscription,
    )
    .data(f.pool.clone())
    .finish();
    let allowed = Principal::new("allowed", PrincipalClass::Operator);
    let denied = Principal::new("denied", PrincipalClass::Operator);
    let mut scoped = Principal::new("scoped", PrincipalClass::Operator);
    scoped.run_scope = Some(vec![f.run.to_string()]);
    let (aid, name, path, _) = &artifacts[0];
    let retained = graphql_server::review_context::authorize_artifact(
        &f.pool,
        f.run,
        aid,
        name,
        path.to_str().unwrap(),
        None,
        &denied,
    )
    .await?;
    let independent = f.publish(0, "independent", "independent original").await?;
    for protected in [false, true] {
        if protected {
            super::upgrade_quarantine::freeze_v1_workflow(&origin).await?;
            configure(
                &f.pool,
                origin.run,
                0,
                &[PolicyRule {
                    recipient: Recipient::Principal {
                        run_id: origin.run,
                        principal_id: denied.id.clone(),
                    },
                    source_name: "input.idea".into(),
                    allowed: false,
                }],
            )
            .await?;
        }
        for reader in [&allowed, &denied, &scoped] {
            let visible = !protected || reader.id == allowed.id;
            let fields = "id name checksumSha256 payloadText";
            let bulk = format!("{{ artifacts(runId:\"{}\") {{ {fields} }} }}", f.run);
            let mut query = async_graphql::Request::new(bulk).data(reader.clone());
            let response = schema.execute(query).await;
            assert!(response.errors.is_empty(), "{:?}", response.errors);
            let list = response.data.into_json()?;
            for (id, name, _, body) in &artifacts {
                query = async_graphql::Request::new(format!(
                    "{{ artifact(id:\"{id}\") {{ {fields} }} }}"
                ))
                .data(reader.clone());
                let response = schema.execute(query).await;
                assert!(response.errors.is_empty(), "{:?}", response.errors);
                let data = response.data.into_json()?;
                let row = list["artifacts"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|r| r["id"] == *id);
                if visible {
                    assert_eq!(data["artifact"]["payloadText"], *body);
                    assert_eq!(row.unwrap()["payloadText"], *body);
                } else {
                    assert!(
                        data["artifact"].is_null(),
                        "legacy {name} released to {}",
                        reader.id
                    );
                    assert!(row.is_none());
                }
                let resource =
                    super::idea_seed::resource(&f, reader, &format!("artifact://{id}")).await;
                assert_eq!(resource.result.is_some(), visible, "{name} / {}", reader.id);
                if !visible {
                    let missing = super::idea_seed::resource(
                        &f,
                        reader,
                        &format!("artifact://{}", domain::ids::ArtifactId::new()),
                    )
                    .await;
                    assert_eq!(
                        resource.error.unwrap().message,
                        missing.error.unwrap().message
                    );
                }
            }
            let resource = super::idea_seed::resource(
                &f,
                reader,
                &format!(
                    "chainworks://runs/{}/workflow-outputs/{independent}/independent",
                    f.run
                ),
            )
            .await;
            assert!(
                resource.result.is_some(),
                "independent immutable output: {:?}",
                resource.error
            );
        }
    }
    assert!(
        graphql_server::review_context::admit_artifact(&f.pool, &retained)
            .await
            .is_err()
    );
    Ok(())
}

#[tokio::test]
async fn p113_legacy_artifact_verified_generic_preview_uses_generation() -> Result<()> {
    let origin = Fixture::new().await?;
    let f = Fixture::on(origin.pool.clone()).await?;
    sqlx::query("UPDATE runs SET idea_id=(SELECT idea_id FROM runs WHERE id=$1) WHERE id=$2")
        .bind(origin.run.to_string())
        .bind(f.run.to_string())
        .execute(&f.pool)
        .await?;
    let independent = "verified-only-".repeat(165000);
    let digest = db::evidence_spool::sha256_hex(independent.as_bytes());
    f.publish(0, "independent", &independent).await?;
    let raw = f.root.path().join("accepted.txt");
    let projection = f.root.path().join("projection.txt");
    std::fs::write(&raw, &independent)?;
    std::fs::write(&projection, &independent)?;
    let id = domain::ids::ArtifactId::new().to_string();
    let gen = uuid::Uuid::new_v4().to_string();
    sqlx::query("INSERT INTO artifacts(id,run_id,stage_id,agent_id,name,contract_id,format,file_path,checksum_sha256,provider,created_at) VALUES($1,$2,'review','reviewer','independent','independent_v1','json',$3,$4,'fixture','2026-12-09T00:00:00Z')")
        .bind(&id).bind(f.run.to_string()).bind(projection.to_str()).bind(&digest).execute(&f.pool).await?;
    sqlx::query("INSERT INTO artifact_contract_generations(generation_id,run_id,artifact_id,contract_id,canonical_path,raw_path,raw_status,canonical_status,source_stage_execution_id,source_generation_verified,valid,created_at) VALUES($1,$2,$3,'independent_v1',$4,$5,'valid','valid',$6,1,1,'2026-12-09T00:00:00Z')")
        .bind(&gen).bind(f.run.to_string()).bind(&id).bind(projection.to_str()).bind(raw.to_str()).bind(&f.stage).execute(&f.pool).await?;
    db::repos::projections::upsert_artifact_index_entry(&f.pool, f.run).await?;
    let schema = async_graphql::Schema::build(
        graphql_server::schema::QueryRoot,
        async_graphql::EmptyMutation,
        async_graphql::EmptySubscription,
    )
    .data(f.pool.clone())
    .finish();
    let reader = Principal::new("reader", PrincipalClass::Operator);
    let query = format!(
        "{{artifact(id:\"{id}\"){{id payloadText}} artifacts(runId:\"{}\"){{id payloadText}}}}",
        f.run
    );
    let private_copy = "private projection without producer authority";
    for state in 0..5 {
        if state == 1 {
            std::fs::write(&projection, private_copy)?;
        } else if state == 2 {
            super::upgrade_quarantine::freeze_v1_workflow(&origin).await?;
            configure(
                &f.pool,
                origin.run,
                0,
                &[PolicyRule {
                    recipient: Recipient::Principal {
                        run_id: origin.run,
                        principal_id: reader.id.clone(),
                    },
                    source_name: "idea".into(),
                    allowed: false,
                }],
            )
            .await?;
        } else if state == 3 {
            // The same exact generation also serves a policy-configured target run.
            configure(&f.pool, f.run, 0, &[]).await?;
        } else if state == 4 {
            // A same-size replacement must fail the full SHA-256 check.
            let mut corrupted = independent.as_bytes().to_vec();
            *corrupted.last_mut().unwrap() ^= 1;
            std::fs::write(&raw, corrupted)?;
        }
        let response = schema
            .execute(async_graphql::Request::new(&query).data(reader.clone()))
            .await;
        assert!(response.errors.is_empty(), "{:?}", response.errors);
        let data = response.data.into_json()?;
        let row = data["artifacts"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["id"] == id);
        assert!(
            row.is_some(),
            "bound generation missing on list, state {state}"
        );
        for preview in [&data["artifact"], row.unwrap()] {
            if state < 4 {
                let text = preview["payloadText"]
                    .as_str()
                    .expect("verified generation preview");
                assert!(
                    text.starts_with("verified-only-") && independent.starts_with(text),
                    "preview returned different bytes in state {state}"
                );
                assert!(text.len() < independent.len() && text.len() > 10000);
            } else {
                assert!(
                    preview["payloadText"].is_null(),
                    "integrity failure released preview"
                );
            }
        }
    }
    Ok(())
}
