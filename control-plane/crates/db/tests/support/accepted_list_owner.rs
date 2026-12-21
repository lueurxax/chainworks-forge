use super::*;
use db::evidence_spool::sha256_hex;
use db::review_storage::accepted_list::{list, ListRequest};
use domain::review_context::SourceReference;

fn request() -> ListRequest {
    ListRequest {
        scope: Some("review".into()),
        generation: Some(1),
        status: Some("verified".into()),
        limit: 1,
        ..Default::default()
    }
}

async fn accepted() -> Result<Fixture> {
    let f = Fixture::new(true, 1).await?;
    let body = serde_json::to_string(&serde_json::json!({
        "run_id": f.run, "source_review_pass_id":"review","item_id":"a,b",
        "item_revision":1,"previous_item_revision":null,"criteria":[]
    }))?;
    let source = SourceReference {
        run_id: f.run,
        name: "proposal_review_cursor_0".into(),
        producing_generation: 1,
        source_sha256: sha256_hex(b"finding privatebody 0"),
    };
    let mut tx = begin_repository_transaction(&f.pool, "review_storage.route").await?;
    sqlx::query("INSERT INTO review_item_revisions(run_id,source_review_pass_id,item_id,item_revision,payload_json)
                 VALUES($1,'review','a,b',1,$2)")
        .bind(f.run.to_string()).bind(&body).execute(&mut **tx).await?;
    for (pass, status) in [("A", "verified"), ("B", "open"), ("C", "verified")] {
        sqlx::query("INSERT INTO review_storage_accepted_items(run_id,source_review_pass_id,review_pass_id,
                     proposal_generation,item_id,item_revision,status,sources_json,revision_sha256,legacy_item_json)
                     VALUES($1,'review',$2,1,'a,b',1,$3,$4,$5,'')")
            .bind(f.run.to_string()).bind(pass).bind(status)
            .bind(serde_json::to_string(std::slice::from_ref(&source))?)
            .bind(sha256_hex(body.as_bytes())).execute(&mut **tx).await?;
    }
    tx.commit().await?;
    Ok(f)
}

#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn memberships_page_without_any_available_local_connection() -> Result<()> {
    let f = accepted().await?;
    let reader = f.reader("owner-reader");
    let mut held = Vec::new();
    for _ in 0..f.pool.options().get_max_connections() {
        held.push(f.pool.acquire().await?);
    }
    tokio::time::timeout(
        Duration::from_millis(1500),
        db::repos::artifact_contracts::expire_overrides_for_stage(&f.pool, f.run, "done"),
    )
    .await
    .context("AdvanceRun expiry probe waited on the local pool")??;
    let exact = tokio::time::timeout(
        Duration::from_millis(1500),
        search::read_accepted_bytes(&f.pool, f.run, "proposal_review_cursor_0", 1),
    )
    .await
    .context("reading an accepted body waited on the local pool")??;
    assert_eq!(exact, b"finding privatebody 0");
    let mut req = request();
    let first = tokio::time::timeout(Duration::from_millis(1500), list(&f.pool, &reader, &req))
        .await
        .context("accepted list waited on the local pool")??;
    assert_eq!(first.items.len(), 1);
    assert_eq!(first.items[0].review_pass_id, "A");
    assert_eq!(first.items[0].item.item_id, "a,b");
    assert_eq!(first.items[0].sources[0].name, "proposal_review_cursor_0");
    req.after = Some(first.next_after.context("missing cursor")?);
    let next = tokio::time::timeout(Duration::from_millis(1500), list(&f.pool, &reader, &req))
        .await
        .context("continuation waited on the local pool")??;
    drop(held);
    assert_eq!(next.items.len(), 1);
    assert_eq!(next.items[0].review_pass_id, "C");
    assert_eq!(next.items[0].sources, first.items[0].sources);
    assert!(next.next_after.is_none());
    f.finish().await
}

#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn owner_loss_does_not_expose_a_local_copy_and_revocation_survives_restart() -> Result<()> {
    let mut f = accepted().await?;
    let reader = f.reader("owner-reader");
    let req = request();
    let first = list(&f.pool, &reader, &req).await?;
    assert_eq!(first.items.len(), 1);
    f.owner.close().await;
    assert!(list(&f.pool, &reader, &req).await.is_err());
    f.reopen().await?;
    assert_eq!(list(&f.pool, &reader, &req).await?.items.len(), 1);
    let rule = PolicyRule {
        recipient: reader.clone(),
        source_name: "proposal_review_cursor_0".into(),
        allowed: false,
    };
    access::configure(&f.pool, f.run, 0, &[rule]).await?;
    f.reopen().await?;
    for after in [None, first.next_after] {
        let page = list(
            &f.pool,
            &reader,
            &ListRequest {
                after,
                ..req.clone()
            },
        )
        .await?;
        assert!(page.items.is_empty() && page.next_after.is_none());
    }
    f.finish().await
}

#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn owner_rejects_replaced_revision_even_with_intact_local_bytes() -> Result<()> {
    let f = accepted().await?;
    let reader = f.reader("owner-reader");
    assert_eq!(list(&f.pool, &reader, &request()).await?.items.len(), 1);
    let changed = sqlx::query("UPDATE public.publication_guards
               SET facts=jsonb_set(facts,'{payload_json}',to_jsonb('{}'::text))
               WHERE store_id=$1 AND relation='control_review_item_revisions' AND facts->>'run_id'=$2")
        .bind(&f.store).bind(f.run.to_string()).execute(&f.owner).await?;
    assert_eq!(changed.rows_affected(), 1);
    let err = list(&f.pool, &reader, &request()).await.unwrap_err();
    assert!(matches!(
        err.downcast_ref::<storage::StorageError>(),
        Some(storage::StorageError::Integrity)
    ));
    f.finish().await
}

#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn membership_and_principal_preparation_yield_and_recheck_after_control_commit() -> Result<()>
{
    let f = accepted().await?;
    let reader = f.reader("owner-reader");
    let page = list(&f.pool, &reader, &request()).await?;
    let roots = &page.items[0].sources;
    let original = access::authorize(&f.pool, &reader, roots).await?;
    for revoke in [false, true] {
        let mut lock = f.index.begin().await?;
        // Stall both reads at their immutable graph inputs. A namespace
        // restore lock would also intentionally block the command writer.
        sqlx::query("LOCK TABLE public.workflow_output_versions IN ACCESS EXCLUSIVE MODE")
            .execute(&mut *lock)
            .await?;
        let pool = f.pool.clone();
        let who = reader.clone();
        let listing = tokio::spawn(async move { list(&pool, &who, &request()).await });
        let pool = f.pool.clone();
        let who = reader.clone();
        let sources = roots.clone();
        let cached = original.clone();
        let admission = tokio::spawn(async move {
            access::admit_release(&pool, &who, &sources, Some(&cached)).await
        });
        wait_for_readers(&mut lock, 2).await?;
        let mut write = tokio::time::timeout(
            Duration::from_secs(1),
            begin_repository_transaction(&f.pool, "review_storage.route"),
        )
        .await
        .context("slow graph preparation blocked the control writer")??;
        if revoke {
            let rules = serde_json::to_string(&[PolicyRule {
                recipient: reader.clone(),
                source_name: roots[0].name.clone(),
                allowed: false,
            }])?;
            sqlx::query(
                "INSERT INTO review_source_access_policies(run_id,version,rules_json,updated_at)
                         VALUES($1,1,$2,'now')",
            )
            .bind(f.run.to_string())
            .bind(rules)
            .execute(&mut **write)
            .await?;
        } else {
            let idea = IdeaId::new().to_string();
            sqlx::query(
                "INSERT INTO ideas(id,title,body,created_at) VALUES($1,'other','test','now')",
            )
            .bind(&idea)
            .execute(&mut **write)
            .await?;
            sqlx::query("INSERT INTO runs(id,idea_id,workflow_id,workflow_title,workspace_root,artifact_root,started_at)
                         VALUES($1,$2,'other','other','unused','unused','now')")
                .bind(RunId::new().to_string()).bind(idea).execute(&mut **write).await?;
        }
        lock.rollback().await?;
        write.commit().await?;
        let current = listing.await??;
        let receipt = admission.await?;
        if revoke {
            assert!(current.items.is_empty() && current.next_after.is_none());
            assert!(matches!(
                receipt.unwrap_err().downcast_ref::<access::AccessError>(),
                Some(access::AccessError::NotFound)
            ));
        } else {
            assert_eq!(current.items[0].sources, *roots);
            assert_eq!(current.next_after, page.next_after);
            assert_eq!(receipt?, original);
        }
        let admitted: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM public.principal_release_admissions WHERE store_id=$1 AND run_id=$2",
        ).bind(&f.store).bind(f.run.to_string()).fetch_one(&f.owner).await?;
        assert_eq!(
            admitted, 1,
            "an abandoned snapshot must never insert a receipt"
        );
    }
    f.finish().await
}

#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn principal_release_retries_run_conflict_with_exact_receipt_and_rejects_replaced_policy(
) -> Result<()> {
    for changed_policy in [false, true] {
        let f = accepted().await?;
        let reader = f.reader("owner-reader");
        let page = list(&f.pool, &reader, &request()).await?;
        let roots = &page.items[0].sources;
        let rule = PolicyRule {
            recipient: reader.clone(),
            source_name: roots[0].name.clone(),
            allowed: true,
        };
        let version = access::configure(&f.pool, f.run, 0, &[rule]).await?;
        let original = access::authorize(&f.pool, &reader, roots).await?;
        assert_eq!(original.policy_version, version);

        // Native transitions update both run images without moving the control frontier.
        let mut transition = f.owner.begin().await?;
        let changed = sqlx::query(
            "UPDATE public.publication_guards
             SET facts=jsonb_set(facts,'{current_state}',to_jsonb('next'::text))
             WHERE store_id=$1 AND identity=$2 AND relation IN ('runs','control_runs')",
        )
        .bind(&f.store)
        .bind(f.run.to_string())
        .execute(&mut *transition)
        .await?;
        assert_eq!(changed.rows_affected(), 2);
        let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(&mut *transition)
            .await?;
        let mut admission = Box::pin(access::admit_release(
            &f.pool,
            &reader,
            roots,
            Some(&original),
        ));
        tokio::select! {
            result = &mut admission => {
                result?;
                anyhow::bail!("principal release completed before the run lock was released");
            }
            observed = async {
                while !sqlx::query_scalar::<_, bool>(
                    "SELECT EXISTS(SELECT 1 FROM pg_stat_activity
                     WHERE $1=ANY(pg_blocking_pids(pid)) AND query LIKE '%WITH admitted AS%')",
                )
                .bind(pid)
                .fetch_one(&f.index)
                .await?
                {
                    tokio::task::yield_now().await;
                }
                Ok::<_, anyhow::Error>(())
            } => observed?,
        }
        if changed_policy {
            let changed = sqlx::query(
                "UPDATE public.publication_guards
                 SET facts=jsonb_set(facts,'{version}',to_jsonb($3::bigint))
                 WHERE store_id=$1 AND identity=$2
                   AND relation IN ('review_source_access_policies','control_review_source_access_policies')",
            )
            .bind(&f.store)
            .bind(f.run.to_string())
            .bind(version + 1)
            .execute(&mut *transition)
            .await?;
            assert_eq!(changed.rows_affected(), 2);
        }
        transition.commit().await?;
        let result = admission.await;
        let receipts: Vec<(String, i64, String)> = sqlx::query_as(
            "SELECT principal_id,policy_version,sources_json FROM public.principal_release_admissions
             WHERE store_id=$1 AND run_id=$2",
        )
        .bind(&f.store)
        .bind(f.run.to_string())
        .fetch_all(&f.owner)
        .await?;
        if changed_policy {
            assert!(matches!(
                result.unwrap_err().downcast_ref::<access::AccessError>(),
                Some(access::AccessError::StaleAuthorization)
            ));
            assert!(receipts.is_empty());
            let fresh = access::authorize(&f.pool, &reader, roots).await?;
            assert_eq!(fresh.policy_version, version + 1);
            assert_eq!(fresh.sources, original.sources);
        } else {
            assert_eq!(result?, original);
            assert_eq!(
                receipts,
                vec![(
                    "owner-reader".into(),
                    version,
                    serde_json::to_string(&original.sources)?
                )]
            );
        }
        f.finish().await?;
    }
    Ok(())
}

#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn release_uses_exact_receipt_without_local_storage_and_rechecks_policy() -> Result<()> {
    let mut f = accepted().await?;
    let reader = f.reader("owner-reader");
    let page = list(&f.pool, &reader, &request()).await?;
    let roots = &page.items[0].sources;
    let mut foreign = roots.clone();
    foreign[0].run_id = RunId::new();
    let denied = access::admit_release(&f.pool, &reader, &foreign, None)
        .await
        .unwrap_err();
    assert!(matches!(
        denied.downcast_ref::<access::AccessError>(),
        Some(access::AccessError::NotFound)
    ));
    let original = access::authorize(&f.pool, &reader, roots).await?;
    let mut held = Vec::new();
    for _ in 0..f.pool.options().get_max_connections() {
        held.push(f.pool.acquire().await?);
    }
    let admitted = tokio::time::timeout(
        Duration::from_millis(1500),
        access::admit_release(&f.pool, &reader, roots, Some(&original)),
    )
    .await
    .context("reader admission waited on the local pool")??;
    assert_eq!(admitted, original);
    drop(held);
    let mut rule = PolicyRule {
        recipient: reader.clone(),
        source_name: roots[0].name.clone(),
        allowed: true,
    };
    let version = access::configure(&f.pool, f.run, 0, std::slice::from_ref(&rule)).await?;
    let stale = access::admit_release(&f.pool, &reader, roots, Some(&original))
        .await
        .unwrap_err();
    assert!(matches!(
        stale.downcast_ref::<access::AccessError>(),
        Some(access::AccessError::StaleAuthorization)
    ));
    let granted = access::admit_release(&f.pool, &reader, roots, None).await?;
    assert_eq!(granted.policy_version, version);
    rule.allowed = false;
    access::configure(&f.pool, f.run, version, &[rule]).await?;
    f.reopen().await?;
    assert!(
        access::admit_release(&f.pool, &reader, roots, Some(&granted))
            .await
            .is_err()
    );
    let receipts: Vec<(String, i64, String)> = sqlx::query_as(
        "SELECT principal_id,policy_version,sources_json FROM public.principal_release_admissions
         WHERE store_id=$1 AND run_id=$2 ORDER BY policy_version",
    )
    .bind(&f.store)
    .bind(f.run.to_string())
    .fetch_all(&f.owner)
    .await?;
    let expected = serde_json::to_string(
        &roots
            .iter()
            .cloned()
            .map(access::SourceProvenance::from)
            .collect::<Vec<_>>(),
    )?;
    assert_eq!(
        receipts,
        vec![
            ("owner-reader".into(), 0, expected.clone()),
            ("owner-reader".into(), version, expected)
        ]
    );
    let local: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM review_source_release_admissions WHERE run_id=$1")
            .bind(f.run.to_string())
            .fetch_one(&f.pool)
            .await?;
    assert_eq!(local, 0);
    f.finish().await
}

#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn list_rechecks_an_identical_policy_after_serialization_but_refuses_a_moved_grant(
) -> Result<()> {
    let f = accepted().await?;
    let reader = f.reader("owner-reader");
    for change in [false, true] {
        let mut tx = f.index.begin().await?;
        let held=sqlx::query("UPDATE public.publication_guards SET facts=CASE WHEN $3
               THEN facts||jsonb_build_object('version',(facts->>'version')::bigint+1,'rules_json','[]'::text)
               ELSE facts END
             WHERE store_id=$1 AND relation='review_source_access_policies' AND identity=$2")
            .bind(&f.store).bind(f.run.to_string()).bind(change).execute(&mut *tx).await?;
        assert_eq!(held.rows_affected(), 1);
        let args = request();
        let pending = list(&f.pool, &reader, &args);
        tokio::pin!(pending);
        tokio::select! {
            _ = &mut pending=>anyhow::bail!("list escaped the final authorization lock"),
            waited=tokio::time::timeout(Duration::from_secs(1),async {
                loop{
                    let blocked:bool=sqlx::query_scalar(
                        "SELECT EXISTS(SELECT 1 FROM pg_locks WHERE NOT granted AND locktype='transactionid'
                             AND pg_backend_pid()=ANY(pg_blocking_pids(pid)))").fetch_one(&mut *tx).await?;
                    if blocked { break; }
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
                Ok::<_,anyhow::Error>(())
            })=>waited??,
        }
        tx.commit().await?;
        let result = pending.await;
        if change {
            assert!(
                result.is_err(),
                "a different authorization cannot continue the original release"
            );
        } else {
            assert_eq!(result?.items.len(), 1);
        }
    }
    f.finish().await
}

#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn inline_membership_preserves_decision_provenance_without_a_local_connection() -> Result<()>
{
    use serde_json::json;
    let f = Fixture::new(true, 1).await?;
    let item = json!({"run_id": f.run,"source_review_pass_id":"review","item_id":"i",
        "item_revision":1,"previous_item_revision":null,
        "criteria":[{"criterion_id":"c","required":true,"sources":[]}]});
    let source = SourceReference {
        run_id: f.run,
        name: "proposal_review_cursor_0".into(),
        producing_generation: 1,
        source_sha256: sha256_hex(b"finding privatebody 0"),
    };
    let issuer = json!({"type":"reviewer","agent_execution_id":"e"});
    let mut tx = begin_repository_transaction(&f.pool, "review_storage.route").await?;
    let run = f.run.to_string();
    sqlx::query("INSERT INTO review_item_revisions(run_id,source_review_pass_id,item_id,item_revision,payload_json)
                VALUES($1,'review','i',1,$2)")
        .bind(&run).bind(item.to_string()).execute(&mut **tx).await?;
    for pass in ["p", "accepted:p"] {
        let plan = json!({"run_id":f.run,"source_review_pass_id":"review","review_pass_id":pass,
            "reviewed_proposal":source,"items":[item],"assignments":[{"item_id":"i","item_revision":1,
            "criterion_id":"c","owners":[issuer]}]});
        sqlx::query("INSERT INTO review_scope_plans(run_id,source_review_pass_id,review_pass_id,proposal_generation,payload_json)
                    VALUES($1,'review',$2,1,$3)")
            .bind(&run).bind(pass).bind(plan.to_string()).execute(&mut **tx).await?;
        sqlx::query("INSERT INTO review_storage_accepted_items(run_id,source_review_pass_id,review_pass_id,
                     proposal_generation,item_id,item_revision,status,sources_json,revision_sha256,legacy_item_json)
                     VALUES($1,'review',$2,1,'i',1,'verified',$3,NULL,$4)")
            .bind(&run).bind(pass).bind(json!([source]).to_string()).bind(item.to_string()).execute(&mut **tx).await?;
    }
    let body = json!({"run_id":f.run,"schema_version":1,"source_review_pass_id":"review","review_pass_id":"p",
        "reviewed_proposal":source,"item_id":"i","item_revision":1,"issuer":issuer,"decision_id":"d",
        "expected_previous_decision_id":null,
        "criterion_results":[{"criterion_id":"c","status":"verified","basis":"ok","evidence":[]}]});
    sqlx::query(
        "INSERT INTO review_item_decisions(run_id,issuer_key,decision_id,source_review_pass_id,
                review_pass_id,item_id,item_revision,payload_json,publication_json,receipt_json)
                VALUES($1,'reviewer:e','d','review','p','i',1,$2,$3,$4)",
    )
    .bind(&run)
    .bind(body.to_string())
    .bind(json!(source).to_string())
    .bind(json!({"is_current_revision":true}).to_string())
    .execute(&mut **tx)
    .await?;
    sqlx::query("INSERT INTO review_decision_heads VALUES($1,'review','p','i',1,'reviewer:e','d')")
        .bind(&run)
        .execute(&mut **tx)
        .await?;
    sqlx::query(
        "INSERT INTO review_item_events(run_id,source_review_pass_id,review_pass_id,item_id,
                item_revision,issuer_key,decision_id,proposal_json,previous_status,status,reopened)
                VALUES($1,'review','p','i',1,'reviewer:e','d',$2,'unverified','verified',0)",
    )
    .bind(&run)
    .bind(json!(source).to_string())
    .execute(&mut **tx)
    .await?;
    tx.commit().await?;
    let reader = f.reader("owner-reader");
    let req = ListRequest {
        limit: 10,
        ..request()
    };
    assert_eq!(list(&f.pool, &reader, &req).await?.items.len(), 2);
    let mut held = Vec::new();
    for _ in 0..f.pool.options().get_max_connections() {
        held.push(f.pool.acquire().await?);
    }
    let page = tokio::time::timeout(Duration::from_millis(1500), list(&f.pool, &reader, &req))
        .await
        .context("inline membership waited on the local pool")??;
    assert_eq!(page.items.len(), 2);
    drop(held);
    for (mutation, remaining) in [
        ("UPDATE review_item_decisions SET receipt_json='{}'", 1),
        ("UPDATE review_item_decisions SET publication_json='{}'", 0),
    ] {
        let mut tx = begin_repository_transaction(&f.pool, "review_storage.route").await?;
        sqlx::query(mutation).execute(&mut **tx).await?;
        tx.commit().await?;
        let page = list(&f.pool, &reader, &req).await?;
        assert_eq!(page.items.len(), remaining);
        if remaining == 1 {
            assert_eq!(page.items[0].review_pass_id, "p");
        }
    }
    f.finish().await
}
