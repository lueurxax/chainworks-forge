//! Explicit isolated PostgreSQL work regressions, independent of native latency.
use anyhow::{ensure, Context, Result};
use db::repos::{human_files, review_context, review_source_access as access, workflow_outputs};
use domain::{ids::*, review_context::*};
use serde_json::{json, Value};
use sqlx::PgPool;
use db::review_storage::recovery::cold;
use std::{
    collections::BTreeMap,
    path::Path,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, OnceLock,
    },
};
use tracing::{span, subscriber::Interest, Event, Metadata, Subscriber};

#[derive(Default)]
struct Work {
    recording: AtomicBool,
    queries: AtomicU64,
    history_counts: AtomicU64,
}
struct Shape(bool);
impl tracing::field::Visit for Shape {
    fn record_debug(&mut self, _: &tracing::field::Field, _: &dyn std::fmt::Debug) {}
    fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
        if field.name() == "db.statement" {
            self.0 = value.trim_start().starts_with(
                "SELECT 1+(SELECT COUNT(*) FROM workflow_output_versions WHERE run_id=$1)",
            );
        }
    }
}
struct Counter(Arc<Work>);
impl Subscriber for Counter {
    fn enabled(&self, m: &Metadata<'_>) -> bool {
        m.target() == "sqlx::query"
    }
    fn register_callsite(&self, m: &'static Metadata<'static>) -> Interest {
        if self.enabled(m) {
            Interest::always()
        } else {
            Interest::never()
        }
    }
    fn new_span(&self, _: &span::Attributes<'_>) -> span::Id {
        span::Id::from_u64(1)
    }
    fn record(&self, _: &span::Id, _: &span::Record<'_>) {}
    fn record_follows_from(&self, _: &span::Id, _: &span::Id) {}
    fn event(&self, event: &Event<'_>) {
        if event.metadata().target() == "sqlx::query" && self.0.recording.load(Ordering::SeqCst) {
            self.0.queries.fetch_add(1, Ordering::SeqCst);
            let mut shape = Shape(false);
            event.record(&mut shape);
            if shape.0 {
                self.0.history_counts.fetch_add(1, Ordering::SeqCst);
            }
        }
    }
    fn enter(&self, _: &span::Id) {}
    fn exit(&self, _: &span::Id) {}
    fn max_level_hint(&self) -> Option<tracing::metadata::LevelFilter> {
        Some(tracing::metadata::LevelFilter::TRACE)
    }
}
static OBSERVER: OnceLock<Arc<Work>> = OnceLock::new();
static ISOLATED: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn observer() -> Result<Arc<Work>> {
    if let Some(work) = OBSERVER.get() {
        return Ok(work.clone());
    }
    let work = Arc::new(Work::default());
    tracing::subscriber::set_global_default(Counter(work.clone()))
        .context("run these ignored work tests in their isolated integration target")?;
    let _ = OBSERVER.set(work.clone());
    Ok(work)
}

async fn pool(path: &Path) -> Result<(PgPool, Arc<db::writer::DbWriter>)> {
    let pool=crate::pg_fixture::configured(path.to_str().context("fixture path")?,1,
        |opts|opts.min_connections(1).max_lifetime(None).idle_timeout(None)).await?;
    ensure!(
        !access::store_quarantined(&pool).await?,
        "cost fixture must be a fresh nonquarantined store"
    );
    let writer = Arc::new(db::writer::DbWriter::new(pool.clone()));
    db::writer::register_shared_writer(&pool, writer.clone()).await?;
    Ok((pool, writer))
}

#[derive(Clone)]
struct Identity {
    run: RunId,
    stage: String,
    receipt: SourceReference,
}
impl Identity {
    fn recipient(&self) -> access::Recipient {
        access::Recipient::Principal {
            run_id: self.run,
            principal_id: "reader".into(),
        }
    }
}

async fn base(path: &Path,archive:&Path) -> Result<(Identity,cold::RecoveryPoint)> {
    let (pool, writer) = pool(path).await?;
    let run = RunId::new();
    let idea = IdeaId::new().to_string();
    let stage = StageExecutionId::new().to_string();
    let reviewer = AgentExecutionId::new().to_string();
    sqlx::query("INSERT INTO ideas(id,title,body,created_at) VALUES($1,'history cost','unchanged own source','now')").bind(&idea).execute(&pool).await?;
    sqlx::query("INSERT INTO runs(id,idea_id,status,workflow_id,workflow_title,workspace_root,artifact_root,started_at,current_state) VALUES($1,$2,'running','wf','wf','unused','unused','now','review')")
        .bind(run.to_string()).bind(idea).execute(&pool).await?;
    sqlx::query("INSERT INTO stage_executions(id,run_id,stage_id,label,status,started_at) VALUES($1,$2,'review','review','running','now')")
        .bind(&stage).bind(run.to_string()).execute(&pool).await?;
    sqlx::query("INSERT INTO agent_executions(id,stage_execution_id,owner_id,agent_id,provider,status,started_at) VALUES($1,$2,$3,'reviewer','fixture','completed','now')")
        .bind(&reviewer).bind(&stage).bind(&stage).execute(&pool).await?;
    let body = r#"{"evidence":"unchanged"}"#;
    let mut roots: BTreeMap<_, _> = (0..1025)
        .map(|i| (format!("source-{i:04}"), body.to_owned()))
        .collect();
    roots.insert("proposal_current".into(), "unchanged proposal".into());
    let request = workflow_outputs::CommitOutputs {
        run_id: run,
        stage_execution_id: &stage,
        agent_execution_id: None,
        expected_generation: 0,
        idempotency_key: "history-roots",
        inputs: &[],
        outputs: &roots,
    };
    let generation = workflow_outputs::commit(&pool, &request).await?;
    ensure!(generation == 1);
    let originals: Vec<_> = (0..1025)
        .map(|i| SourceReference {
            run_id: run,
            name: format!("source-{i:04}"),
            producing_generation: 1,
            source_sha256: db::evidence_spool::sha256_hex(body.as_bytes()),
        })
        .collect();
    let data = BTreeMap::from([("delivery_receipt".into(), body.into())]);
    let mut tx = pool.begin().await?;
    let receipt_generation = workflow_outputs::commit_tx(
        &mut tx,
        &workflow_outputs::CommitOutputs {
            expected_generation: generation,
            idempotency_key: "history-receipt",
            outputs: &data,
            ..request
        },
    )
    .await?;
    access::record_system_delivery_sources_tx(&mut tx, run, receipt_generation, &originals).await?;
    tx.commit().await?;
    let receipt =
        access::workflow_reference_at(&pool, run, "delivery_receipt", receipt_generation).await?;
    let source = [access::SourceProvenance::from(receipt.clone())];
    let parts = [human_files::PartInput {
        title: "Protected body",
        mime_type: "text/plain",
        bytes: b"identical own body",
    }];
    let mut tx = pool.begin().await?;
    human_files::publish_tx(
        &mut tx,
        &human_files::Publication {
            run_id: run,
            key: "history-human",
            title: "Identical own metadata",
            approval_id: None,
            audience_principal: Some("reader"),
            sources: &source,
            parts: &parts,
        },
    )
    .await?;
    let plan = ReviewerScopePlan {
        run_id: run,
        source_review_pass_id: "source-R1".into(),
        review_pass_id: "pass-1".into(),
        reviewed_proposal: SourceReference {
            run_id: run,
            name: "proposal_current".into(),
            producing_generation: 1,
            source_sha256: db::evidence_spool::sha256_hex(b"unchanged proposal"),
        },
        items: vec![ReviewItemRevision {
            run_id: run,
            source_review_pass_id: "source-R1".into(),
            item_id: "item".into(),
            item_revision: 1,
            previous_item_revision: None,
            obligation: None,
            criteria: vec![ReviewCriterion {
                criterion_id: "criterion".into(),
                required: true,
                sources: vec![EvidenceReference {
                    source: receipt.clone(),
                    selector: EvidenceSelector::JsonPointer {
                        pointer: "/evidence".into(),
                    },
                }],
                source_issue_ids: vec![SourceIssueReference {
                    source: receipt.clone(),
                    issue_id: "original".into(),
                }],
            }],
        }],
        assignments: vec![CriterionAssignment {
            item_id: "item".into(),
            item_revision: 1,
            criterion_id: "criterion".into(),
            owners: vec![DecisionIssuer::Reviewer {
                agent_execution_id: reviewer,
            }],
        }],
    };
    review_context::accept_scope_plan_tx(&mut tx, &plan).await?;
    tx.commit().await?;
    let identity = Identity {
        run,
        stage,
        receipt,
    };
    let proof = access::authorize(
        &pool,
        &identity.recipient(),
        std::slice::from_ref(&identity.receipt),
    )
    .await?;
    ensure!(
        proof.sources.len() == 1027,
        "fixture must walk1025 distinct roots, receipt and Idea seed"
    );
    db::session_store::flush(&pool).await?;
    db::session_store::flush_execution(&pool).await?;
    let point=cold::seal_owned(&pool,archive,None).await?;
    writer.shutdown().await;
    pool.close().await;
    Ok((identity,point))
}

struct Tier {
    cleanup:crate::pg_fixture::Cleanup,
    added: usize,
    versions: i64,
    pool: PgPool,
    writer: Arc<db::writer::DbWriter>,
}

async fn tier(
    source: &Path,
    point:&cold::RecoveryPoint,
    identity: &Identity,
    added: usize,
) -> Result<Tier> {
    let (pool,cleanup)=crate::pg_fixture::restore_for_read_cost(source.to_owned(),point.clone()).await?;
    let writer=db::writer::shared_writer_for(&pool).await.context("missing writer")?;
    // Every tier crosses the same generation boundary. The control is outside
    // the requested provenance; only the additional output population differs.
    const CONTROL_NAME: &str = "history-control";
    const CONTROL_BODY: &str = "identical unrelated control";
    let mut data = BTreeMap::from([(CONTROL_NAME.into(), CONTROL_BODY.into())]);
    data.extend((0..added).map(|i| {
        (
            format!("unrelated-{i:04}"),
            "unrelated immutable body".into(),
        )
    }));
    let generation = workflow_outputs::commit(
        &pool,
        &workflow_outputs::CommitOutputs {
            run_id: identity.run,
            stage_execution_id: &identity.stage,
            agent_execution_id: None,
            expected_generation: 2,
            idempotency_key: "unrelated-tier",
            inputs: &[],
            outputs: &data,
        },
    )
    .await?;
    let (head, generations): (i64, i64) = sqlx::query_as(
        "SELECT COALESCE(MAX(generation),0),COUNT(*) FROM workflow_output_generations WHERE run_id=$1",
    )
    .bind(identity.run.to_string())
    .fetch_one(&pool)
    .await?;
    ensure!(generation == 3 && (head, generations) == (3, 3));
    let control: (String, i64, Vec<u8>, String, Option<String>) = sqlx::query_as(
        "SELECT v.sha256,o.size_bytes,o.inline_body,g.stage_execution_id,g.agent_execution_id
         FROM workflow_output_versions v JOIN workflow_output_objects o USING(sha256)
         JOIN workflow_output_generations g USING(run_id,generation)
         WHERE v.run_id=$1 AND v.generation=3 AND v.name=$2",
    )
    .bind(identity.run.to_string())
    .bind(CONTROL_NAME)
    .fetch_one(&pool)
    .await?;
    ensure!(
        control
            == (
                db::evidence_spool::sha256_hex(CONTROL_BODY.as_bytes()),
                CONTROL_BODY.len() as i64,
                CONTROL_BODY.as_bytes().to_vec(),
                identity.stage.clone(),
                None,
            )
    );
    let versions: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM workflow_output_versions WHERE run_id=$1")
            .bind(identity.run.to_string())
            .fetch_one(&pool)
            .await?;
    let new_versions: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM workflow_output_versions WHERE run_id=$1 AND generation=3",
    )
    .bind(identity.run.to_string())
    .fetch_one(&pool)
    .await?;
    ensure!(new_versions == added as i64 + 1);
    eprintln!("source history control unrelated={added} head={head} generations={generations} versions={versions} control_sha={}", control.0);
    Ok(Tier {
        cleanup,
        added,
        versions,
        pool,
        writer,
    })
}

#[derive(Clone, Copy, Debug)]
enum Operation {
    Human,
    Accepted,
}

async fn read(pool: &PgPool, identity: &Identity, operation: Operation) -> Result<Value> {
    Ok(match operation {
        Operation::Human => Value::Array(human_files::list(pool,&identity.recipient()).await?.into_iter().map(|m|
            json!({"version_id":m.version_id,"title":m.title,"published_at":m.published_at,"approval_id":m.approval_id,
                "mime_type":m.mime_type,"sha256":m.sha256,"byte_length":m.byte_length})).collect()),
        Operation::Accepted => serde_json::to_value(db::review_storage::accepted_list::list(pool,&identity.recipient(),
            &db::review_storage::accepted_list::ListRequest {limit:100,..Default::default()}).await?)?,
    })
}

#[derive(Debug)]
struct Sample {
    queries: u64,
    reads: u64,
    history_counts: u64,
    versions: u64,
    guards: u64,
}

async fn measured(
    tier: &Tier,
    identity: &Identity,
    operation: Operation,
    work: &Arc<Work>,
    expected: &Value,
) -> Result<Sample> {
    ensure!(
        read(&tier.pool, identity, operation).await.context("warm protected list")? == *expected,
        "warm result differs"
    );
    let mut connection = tier.pool.acquire().await?;
    work.queries.store(0, Ordering::SeqCst);
    work.recording.store(true, Ordering::SeqCst);
    for _ in 0..3 {
        sqlx::query("SELECT 1").execute(&mut *connection).await?;
    }
    work.recording.store(false, Ordering::SeqCst);
    ensure!(
        work.queries.load(Ordering::SeqCst) == 3,
        "worker completion observer not live"
    );
    drop(connection);
    let owner = db::review_storage::backend_for(&tier.pool).await?.context("no reader")?;
    let before = crate::pg_fixture::reads_by_table(&[&tier.pool, &owner]).await?;
    work.queries.store(0,Ordering::SeqCst);
    work.history_counts.store(0, Ordering::SeqCst);
    work.recording.store(true, Ordering::SeqCst);
    let result = read(&tier.pool, identity, operation).await;
    work.recording.store(false,Ordering::SeqCst);
    let after = crate::pg_fixture::reads_by_table(&[&tier.pool, &owner]).await?;
    ensure!(before.keys().eq(after.keys()), "measured table set changed");
    let mut delta = 0;
    for (name, count) in &after {
        let visits = count.checked_sub(before[name]).context("table statistics reset")?;
        delta += visits;
        if visits != 0 {
            eprintln!("list work operation={operation:?} unrelated={} table={name} reads={visits}", tier.added);
        }
    }
    let sample = Sample {
        queries: work.queries.load(Ordering::SeqCst),
        reads:delta,
        history_counts: work.history_counts.load(Ordering::SeqCst),
        versions: after["workflow_output_versions"] - before["workflow_output_versions"],
        guards: after["publication_guards"] - before["publication_guards"],
    };
    sqlx::query("SELECT 1").execute(&tier.pool).await?;
    ensure!(work.queries.load(Ordering::SeqCst)==sample.queries, "observer leaked");
    ensure!(
        result.context("measured protected list")? == *expected,
        "unrelated history changed complete own result"
    );
    ensure!(sample.queries > 0 && sample.reads > 0, "disabled work counter");
    Ok(sample)
}

// A prefetched sibling never bypasses its own hash or a later policy decision.
// Exercise the same transactional reader as human_files::list, outside timing.
async fn check_sibling_authorization(tier: &Tier, identity: &Identity) -> Result<()> {
    let recipient = identity.recipient();
    let mut siblings: Vec<_> = (0..130).map(|i| SourceReference {
        run_id: identity.run,
        name: format!("source-{i:04}"),
        producing_generation: 1,
        source_sha256: db::evidence_spool::sha256_hex(br#"{"evidence":"unchanged"}"#),
    }).collect();
    let as_inputs = |items: &[SourceReference]| {
        items.iter().cloned().map(access::SourceProvenance::from).collect::<Vec<_>>()
    };
    let mut tx = tier.pool.begin().await?;
    let exact = as_inputs(&siblings);
    let allowed = access::authorize_sources_conn(&mut tx, &recipient, &exact).await?;
    ensure!(allowed.sources == exact, "batched source order changed");
    siblings[127].source_sha256 = "0".repeat(64);
    let forged = as_inputs(&siblings);
    let mismatch = access::authorize_sources_conn(&mut tx, &recipient, &forged).await.unwrap_err();
    ensure!(matches!(mismatch.downcast_ref(), Some(access::AccessError::IntegrityMismatch)));
    tx.rollback().await?;

    access::configure(&tier.pool, identity.run, 0, &[access::PolicyRule {
        recipient: recipient.clone(),
        source_name: siblings[129].name.clone(),
        allowed: false,
    }]).await?;
    let mut tx = tier.pool.begin().await?;
    for inputs in [&exact, &forged] {
        let denial = access::authorize_sources_conn(&mut tx, &recipient, inputs).await.unwrap_err();
        ensure!(matches!(denial.downcast_ref(), Some(access::AccessError::NotFound)));
    }
    tx.rollback().await?;
    ensure!(human_files::list(&tier.pool, &recipient).await?.is_empty(),
            "a newly denied source remained visible through its receipt");
    Ok(())
}

async fn check(operation: Operation) -> Result<()> {
    let _isolation = ISOLATED.lock().await;
    let work = observer()?;
    let directory = tempfile::tempdir()?;
    let source=directory.path().join("base-archive");
    let (identity,point)=base(&directory.path().join("owner"),&source).await?;
    let mut tiers = Vec::new();
    for added in [0, 100, 1000] {
        tiers.push(
            tier(
                &source,
                &point,
                &identity,
                added,
            )
            .await?,
        );
    }
    // Measure the request in isolation. PostgreSQL table counters include
    // periodic work issued on every pool, including the two idle replicas.
    for tier in &tiers {
        db::review_storage::validation_prefetch::shutdown(&tier.pool).await?;
        ensure!(tier.versions == tiers[0].versions + tier.added as i64);
    }
    // Open the physical slots before sampling so the measured read cannot be
    // charged for lazy session binding. Keep every authenticated checkout.
    for tier in &tiers {
        db::session_store::flush_execution(&tier.pool).await?;
        let owner = db::review_storage::backend_for(&tier.pool).await?.context("no reader")?;
        // Match planner statistics across independently restored stores. With
        // stale estimates, a scan of all versions can look like a point lookup.
        // Leave the planner, background maintenance and table counters enabled.
        sqlx::query("ANALYZE").execute(&owner).await?;
        for pool in [&tier.pool, &owner] {
            let mut slots = Vec::new();
            for _ in 0..pool.options().get_max_connections() {
                slots.push(pool.acquire().await?);
            }
            drop(slots);
        }
    }
    // Cross the periodic progress poll once with no list request. No work
    // may arrive from any of the three owners during this negative control.
    let mut before = Vec::new();
    for tier in &tiers {
        before.push(crate::pg_fixture::work(&tier.pool).await?);
    }
    work.queries.store(0, Ordering::SeqCst);
    work.recording.store(true, Ordering::SeqCst);
    tokio::time::sleep(std::time::Duration::from_secs(11)).await;
    work.recording.store(false, Ordering::SeqCst);
    let queries = work.queries.load(Ordering::SeqCst);
    for (tier, baseline) in tiers.iter().zip(before) {
        let delta = crate::pg_fixture::work(&tier.pool).await? - baseline;
        eprintln!("source history idle control unrelated={} queries={queries} reads={delta}", tier.added);
        ensure!(delta == 0 && queries == 0, "source measurement not isolated");
    }
    let expected = read(&tiers[0].pool, &identity, operation)
        .await
        .context("initial protected list")?;
    match operation {
        Operation::Human => ensure!(expected.as_array().is_some_and(|x| x.len() == 1)),
        Operation::Accepted => ensure!(
            expected["items"].as_array().is_some_and(|x| x.len() == 1)
                && expected["next_after"].is_null()
        ),
    };
    let authority = access::authorize(
        &tiers[0].pool,
        &identity.recipient(),
        std::slice::from_ref(&identity.receipt),
    )
    .await.context("initial source authorization")?;
    ensure!(authority.sources.len() == 1027);
    let mut results = Vec::new();
    for order in [[0, 1, 2], [2, 1, 0]] {
        let mut samples = BTreeMap::new();
        for index in order {
            let tier = &tiers[index];
            ensure!(
                access::authorize(
                    &tier.pool,
                    &identity.recipient(),
                    std::slice::from_ref(&identity.receipt)
                )
                .await.context("tier source authorization")?
                    == authority,
                "exact source receipt changed"
            );
            let sample = measured(tier, &identity, operation, &work, &expected)
                .await
                .with_context(|| format!("{operation:?} order={order:?} unrelated={}", tier.added))?;
            eprintln!("source history work operation={operation:?} order={order:?} unrelated={} queries={} reads={} history_counts={} expanded_sources={}",tier.added,sample.queries,sample.reads,sample.history_counts,authority.sources.len());
            samples.insert(tier.added, sample);
        }
        results.push(samples);
    }
    let policy = if matches!(operation, Operation::Human) {
        check_sibling_authorization(&tiers[2], &identity).await
    } else {
        Ok(())
    };
    // Drain every isolated owner before evaluating the measurements.
    for tier in tiers {
        tier.writer.shutdown().await;
        tier.pool.close().await;
        tier.cleanup.await??;
    }
    policy?;
    for samples in results {
        let baseline = &samples[&0];
        for sample in samples.values() {
            ensure!(sample.history_counts == 0, "unbounded history counter: {sample:?}");
            ensure!(sample.queries < 1025, "a separate lookup per source: {sample:?}");
        }
        for added in [100, 1000] {
            ensure!(samples[&added].guards <= baseline.guards,
                "unrelated guard work for {operation:?}: {samples:?}");
            ensure!(samples[&added].versions <= baseline.versions,
                "unrelated versions scanned for {operation:?}: {samples:?}");
            ensure!(samples[&added].reads<=baseline.reads,
            "unrelated accepted history increased whole {operation:?} PostgreSQL scan and tuple work: baseline={baseline:?} added={added} actual={:?}",samples[&added]);
        }
    }
    Ok(())
}

#[tokio::test]
#[ignore = "explicit isolated whole-list scan and tuple work; no native latency assertion"]
async fn human_list_large_provenance_has_bounded_unrelated_history_work() -> Result<()> {
    check(Operation::Human).await
}

#[tokio::test]
#[ignore = "explicit isolated whole-list scan and tuple work including queued final release"]
async fn accepted_list_large_provenance_has_bounded_unrelated_history_work() -> Result<()> {
    check(Operation::Accepted).await
}

#[cfg(test)]
mod pg_fixture {
    include!(concat!(env!("CARGO_MANIFEST_DIR"), "/../db/src/test_postgres.rs"));
}
