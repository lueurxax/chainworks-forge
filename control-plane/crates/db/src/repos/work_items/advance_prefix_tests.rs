#![cfg(test)]

use super::*;
use crate::writer::owner::{AdvanceClaims, ClaimKey, WriteOwner};
use std::sync::{Arc, Mutex};

#[derive(Default)]
struct CommitPause {
    entered: tokio::sync::Notify,
    proceed: tokio::sync::Notify,
}

#[derive(Default)]
struct Controls {
    remove_fourth: bool,
    removed_fourth: std::sync::atomic::AtomicBool,
    owners: Mutex<Vec<WriteOwner>>,
    pause: Option<Arc<CommitPause>>,
}

tokio::task_local! {
    static CONTROLS: Arc<Controls>;
}

pub(crate) fn before_prepare(claims: &AdvanceClaims, keys: &[ClaimKey]) -> Result<()> {
    let Ok(controls) = CONTROLS.try_with(Arc::clone) else {
        return Ok(());
    };
    let all = claims.all();
    let exact = keys
        .iter()
        .map(|key| {
            all.iter()
                .find(|claim| claim.owner.key() == key)
                .cloned()
                .context("fixture could not observe an actual reserved owner")
        })
        .collect::<Result<Vec<_>>>()?;
    // Holding claim Arcs across return would retain the fourth root and fake
    // a leak. Owner clones retain state but carry no producer permit.
    *controls.owners.lock().unwrap() = exact.iter().map(|claim| claim.owner.clone()).collect();
    if controls.remove_fourth {
        anyhow::ensure!(
            keys.len() == 4,
            "fixture did not reach four real SQL claims"
        );
        anyhow::ensure!(
            claims.remove_if_same(&keys[3], &exact[3]),
            "fixture could not remove its exact fourth owner"
        );
        controls
            .removed_fourth
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }
    Ok(())
}

pub(crate) async fn before_commit() {
    if let Ok(controls) = CONTROLS.try_with(Arc::clone) {
        if let Some(pause) = &controls.pause {
            pause.entered.notify_one();
            pause.proceed.notified().await;
        }
    }
}

struct Fixture {
    _root: tempfile::TempDir,
    pool: PgPool,
    peer: PgPool,
    reader: PgPool,
    writer: Arc<crate::writer::DbWriter>,
    claims: AdvanceClaims,
    peer_claims: AdvanceClaims,
}

impl Fixture {
    async fn open() -> Result<Self> {
        let root = tempfile::tempdir()?;
        let database = root.path().join("prefix-guards.sqlite");
        let url = format!("{}", database.display());
        let pool = crate::pg_fixture::open(&url).await?;
        let peer = crate::session_store::peer(&pool,5).await?;
        let reader = crate::session_store::peer(&pool,1).await?;
        let writer = Arc::new(crate::writer::DbWriter::new(pool.clone()));
        if let Err(error) = crate::writer::register_shared_writer(&pool, writer.clone()).await {
            writer.shutdown().await;
            reader.close().await;
            peer.close().await;
            pool.close().await;
            return Err(error);
        }
        Ok(Self {
            _root: root,
            pool,
            peer,
            reader,
            writer,
            claims: AdvanceClaims::default(),
            peer_claims: AdvanceClaims::default(),
        })
    }

    async fn advance(
        &self,
        id: &str,
        column_run: RunId,
        payload_run: RunId,
        due: DateTime<Utc>,
    ) -> Result<()> {
        enqueue(
            &self.pool,
            &WorkItem {
                id: id.into(),
                kind: WorkItemKind::AdvanceRun,
                payload_json: serde_json::json!({"run_id": payload_run}).to_string(),
                status: WorkItemStatus::Pending,
                run_id: Some(column_run),
                stage_id: None,
                created_at: due,
                scheduled_at: due,
                attempt_count: 0,
                last_error: None,
            },
        )
        .await
    }

    async fn other(&self, id: &str, kind: WorkItemKind, due: DateTime<Utc>) -> Result<()> {
        enqueue(
            &self.pool,
            &WorkItem {
                id: id.into(),
                kind,
                payload_json: "{}".into(),
                status: WorkItemStatus::Pending,
                run_id: None,
                stage_id: None,
                created_at: due,
                scheduled_at: due,
                attempt_count: 0,
                last_error: None,
            },
        )
        .await
    }

    async fn item(&self, id: &str) -> Result<WorkItem> {
        find_by_id(&self.reader, id)
            .await?
            .context("fixture queue row disappeared")
    }

    async fn barrier(&self) -> Result<()> {
        let mut tx = crate::writer::begin_registered_immediate_transaction(
            &self.pool,
            crate::writer::class_a_operation(
                "fixture.advance_prefix_guard_barrier",
                crate::write_class::WriteLane::CriticalBarrier,
                "fixture.advance_prefix_guard_barrier",
            ),
            "fixture.advance_prefix_guard_barrier",
        )
        .await?;
        let actual: i64 = sqlx::query_scalar("SELECT 1::bigint").fetch_one(&mut **tx).await?;
        tx.commit().await?;
        anyhow::ensure!(
            actual == 1,
            "actual queued PostgreSQL writer did not physically drain"
        );
        Ok(())
    }

    async fn settle(
        &self,
        claims: &AdvanceClaims,
        prepared: Vec<PreparedAdvanceClaim>,
    ) -> Result<()> {
        for prepared in prepared {
            let (item, claim, root) = prepared.into_parts();
            let changed = claim
                .owner
                .scope(finish_advance_attempt(
                    &self.pool,
                    &item.id,
                    item.attempt_count,
                    AdvanceAttemptFinish::Completed,
                ))
                .await;
            drop(root);
            let drained = claim.owner.drained();
            let removed = claims.remove_if_same(claim.owner.key(), &claim);
            anyhow::ensure!(changed?, "exact prepared attempt did not settle");
            anyhow::ensure!(
                drained && removed,
                "prepared owner did not release its exact root"
            );
        }
        Ok(())
    }

    async fn close(&self) -> Result<()> {
        let barrier = self.barrier().await;
        let mut undrained = 0;
        for claims in [&self.claims, &self.peer_claims] {
            for claim in claims.all() {
                claim.owner.cancel();
                if claim.owner.drained() {
                    claims.remove_if_same(claim.owner.key(), &claim);
                } else {
                    undrained += 1;
                }
            }
        }
        self.writer.shutdown().await;
        self.reader.close().await;
        self.peer.close().await;
        self.pool.close().await;
        barrier?;
        anyhow::ensure!(
            undrained == 0,
            "fixture retained a physical root after its tokens dropped"
        );
        Ok(())
    }
}

fn advance_items(result: NoninvokeClaimPrefix) -> Result<Vec<PreparedAdvanceClaim>> {
    match result {
        NoninvokeClaimPrefix::Advance(items) if !items.is_empty() => Ok(items),
        _ => anyhow::bail!("expected a real nonempty Advance prefix"),
    }
}

fn ids(items: &[PreparedAdvanceClaim]) -> Vec<String> {
    items.iter().map(|item| item.item().id.clone()).collect()
}

fn new_ids(count: usize) -> Vec<String> {
    (0..count)
        .map(|_| uuid::Uuid::new_v4().to_string())
        .collect()
}

#[tokio::test]
async fn advance_prefix_cap8_counts_durable_and_live_roots_across_pool_aliases() -> Result<()> {
    let fixture = Fixture::open().await?;
    let observed: Result<()> = async {
        let expected_capacity = 8;
        let prefix_size = 4;
        let work_ids = new_ids(expected_capacity + 1);
        let due = Utc::now() - chrono::Duration::seconds(3);
        for id in &work_ids {
            let run = RunId::new();
            fixture.advance(id, run, run, due).await?;
        }
        let mut primary =
            advance_items(claim_noninvoke_prefix(&fixture.pool, &fixture.claims, || false).await?)?;
        let peer = advance_items(
            claim_noninvoke_prefix(&fixture.peer, &fixture.peer_claims, || false).await?,
        )?;
        anyhow::ensure!(
            ids(&primary) == work_ids[..prefix_size]
                && ids(&peer) == work_ids[prefix_size..expected_capacity],
            "batch FIFO identities changed"
        );
        anyhow::ensure!(
            primary[0].claim().owner.key().store == peer[0].claim().owner.key().store,
            "pool aliases did not share the actual physical store"
        );
        anyhow::ensure!(
            matches!(
                claim_noninvoke_prefix(&fixture.pool, &fixture.claims, || false).await?,
                NoninvokeClaimPrefix::Empty
            ),
            "ninth Advance exceeded cap8"
        );
        let ninth = fixture.item(&work_ids[expected_capacity]).await?;
        anyhow::ensure!(
            ninth.status == WorkItemStatus::Pending && ninth.attempt_count == 0,
            "skipped ninth item spent an attempt"
        );

        // A terminal durable row must not free a slot while its real root is
        // still held. This isolates ownership from the durable Running count.
        let (first, owner, root) = primary.remove(0).into_parts();
        let completed = owner
            .owner
            .scope(finish_advance_attempt(
                &fixture.pool,
                &first.id,
                first.attempt_count,
                AdvanceAttemptFinish::Completed,
            ))
            .await?;
        anyhow::ensure!(
            completed && !owner.owner.drained(),
            "physical-root guard precondition was not established"
        );
        anyhow::ensure!(
            matches!(
                claim_noninvoke_prefix(&fixture.peer, &fixture.peer_claims, || false).await?,
                NoninvokeClaimPrefix::Empty
            ),
            "completed row bypassed its still-live physical root"
        );
        let other_id = uuid::Uuid::new_v4().to_string();
        fixture
            .other(&other_id, WorkItemKind::StewardAnalysis, due)
            .await?;
        match claim_noninvoke_prefix(&fixture.peer, &fixture.peer_claims, || false).await? {
            NoninvokeClaimPrefix::Other(item) => {
                anyhow::ensure!(
                    item.id == other_id
                        && item.kind == WorkItemKind::StewardAnalysis
                        && item.attempt_count == 1,
                    "full Advance capacity blocked or replaced unrelated coordinator"
                );
                complete(&fixture.pool, &item.id).await?;
            }
            _ => anyhow::bail!("full Advance capacity lost unrelated coordinator"),
        }
        drop(root);
        anyhow::ensure!(
            owner.owner.drained() && fixture.claims.remove_if_same(owner.owner.key(), &owner),
            "first actual root did not release"
        );
        let last =
            advance_items(claim_noninvoke_prefix(&fixture.pool, &fixture.claims, || false).await?)?;
        anyhow::ensure!(
            ids(&last) == vec![work_ids[expected_capacity].clone()],
            "released slot admitted wrong identity or more than one row"
        );
        fixture.settle(&fixture.claims, primary).await?;
        fixture.settle(&fixture.peer_claims, peer).await?;
        fixture.settle(&fixture.claims, last).await?;
        Ok(())
    }
    .await;
    let cleanup = fixture.close().await;
    observed?;
    cleanup
}

#[tokio::test]
async fn advance_prefix_run_fences_use_both_column_and_payload_identities() -> Result<()> {
    for second_column_targets_first_payload in [false, true] {
        let fixture = Fixture::open().await?;
        let observed: Result<()> = async {
            let work_ids = new_ids(3);
            let first_run = RunId::new();
            let second_run = RunId::new();
            let unrelated = RunId::new();
            let due = Utc::now() - chrono::Duration::seconds(3);
            if second_column_targets_first_payload {
                fixture
                    .advance(&work_ids[0], first_run, second_run, due)
                    .await?;
                fixture
                    .advance(&work_ids[1], second_run, unrelated, due)
                    .await?;
            } else {
                fixture
                    .advance(&work_ids[0], first_run, first_run, due)
                    .await?;
                fixture
                    .advance(&work_ids[1], second_run, first_run, due)
                    .await?;
            }
            let other = RunId::new();
            fixture.advance(&work_ids[2], other, other, due).await?;
            let prepared = advance_items(
                claim_noninvoke_prefix(&fixture.pool, &fixture.claims, || false).await?,
            )?;
            anyhow::ensure!(
                ids(&prepared) == vec![work_ids[0].clone(), work_ids[2].clone()],
                "in-batch run union admitted an overlapping column/payload target"
            );
            let skipped = fixture.item(&work_ids[1]).await?;
            anyhow::ensure!(
                skipped.status == WorkItemStatus::Pending && skipped.attempt_count == 0,
                "ineligible same-run row spent an attempt"
            );
            fixture.settle(&fixture.claims, prepared).await?;
            let released = advance_items(
                claim_noninvoke_prefix(&fixture.peer, &fixture.peer_claims, || false).await?,
            )?;
            anyhow::ensure!(
                ids(&released) == vec![work_ids[1].clone()],
                "same-run row did not become eligible after exact root completion"
            );
            fixture.settle(&fixture.peer_claims, released).await?;
            Ok(())
        }
        .await;
        let cleanup = fixture.close().await;
        observed.with_context(|| {
            format!("column/payload fence case {second_column_targets_first_payload}")
        })?;
        cleanup?;
    }
    Ok(())
}

#[tokio::test]
async fn advance_prefix_restored_store_identity_does_not_replace_alias_owner() -> Result<()> {
    let original = Fixture::open().await?;
    let restored = match Fixture::open().await {
        Ok(restored) => restored,
        Err(error) => {
            original.close().await?;
            return Err(error);
        }
    };
    let observed: Result<()> = async {
        let id = uuid::Uuid::new_v4().to_string();
        let run = RunId::new();
        let due = Utc::now() - chrono::Duration::seconds(3);
        original.advance(&id, run, run, due).await?;
        restored.advance(&id, run, run, due).await?;
        let first = advance_items(
            claim_noninvoke_prefix(&original.pool, &original.claims, || false).await?,
        )?;
        let copy = advance_items(
            claim_noninvoke_prefix(&restored.pool, &restored.claims, || false).await?,
        )?;
        anyhow::ensure!(
            ids(&first) == vec![id.clone()] && ids(&copy) == vec![id.clone()],
            "independent copied identity was blocked"
        );
        anyhow::ensure!(
            first[0].claim().owner.key().store != copy[0].claim().owner.key().store,
            "restored store replaced the original namespace"
        );
        let stale_before = Utc::now() + chrono::Duration::minutes(10);
        let still_owned = requeue_stale_running_advance_items(
            &original.peer,
            stale_before,
            due,
            "fixture-prefix-same-store-recovery",
        )
        .await?;
        anyhow::ensure!(
            still_owned == 0,
            "alias recovery evaded original physical owner"
        );
        restored.settle(&restored.claims, copy).await?;
        let after_copy = requeue_stale_running_advance_items(
            &original.peer,
            stale_before,
            due,
            "fixture-prefix-copy-release",
        )
        .await?;
        anyhow::ensure!(
            after_copy == 0 && !first[0].claim().owner.drained(),
            "releasing restored owner removed original live fence"
        );
        original.settle(&original.claims, first).await?;
        Ok(())
    }
    .await;
    let restored_cleanup = restored.close().await;
    let original_cleanup = original.close().await;
    observed?;
    restored_cleanup?;
    original_cleanup
}

#[tokio::test]
async fn advance_prefix_first_other_retains_original_single_item_path() -> Result<()> {
    for kind in [WorkItemKind::StewardAnalysis, WorkItemKind::StartupRepair] {
        let fixture = Fixture::open().await?;
        let observed: Result<()> = async {
            let work_ids = new_ids(2);
            let due = Utc::now() - chrono::Duration::seconds(3);
            fixture.other(&work_ids[0], kind.clone(), due).await?;
            let run = RunId::new();
            fixture.advance(&work_ids[1], run, run, due).await?;
            match claim_noninvoke_prefix(&fixture.pool, &fixture.claims, || false).await? {
                NoninvokeClaimPrefix::Other(item) => {
                    anyhow::ensure!(
                        item.id == work_ids[0]
                            && item.kind == kind
                            && item.status == WorkItemStatus::Running
                            && item.attempt_count == 1
                            && item.payload_json == "{}",
                        "first coordinator lost its exact single-item identity"
                    );
                    complete(&fixture.pool, &item.id).await?;
                }
                _ => anyhow::bail!("first eligible nonAdvance was skipped or batched"),
            }
            let waiting = fixture.item(&work_ids[1]).await?;
            anyhow::ensure!(
                waiting.status == WorkItemStatus::Pending
                    && waiting.attempt_count == 0
                    && fixture.claims.all().is_empty(),
                "first coordinator path touched a later Advance"
            );
            let next = advance_items(
                claim_noninvoke_prefix(&fixture.pool, &fixture.claims, || false).await?,
            )?;
            anyhow::ensure!(
                ids(&next) == vec![work_ids[1].clone()],
                "next ordinary Advance identity changed"
            );
            fixture.settle(&fixture.claims, next).await?;
            Ok(())
        }
        .await;
        let cleanup = fixture.close().await;
        observed?;
        cleanup?;
    }
    Ok(())
}

#[tokio::test]
async fn advance_prefix_stops_before_other_typed_materialization_after_prefix() -> Result<()> {
    let fixture = Fixture::open().await?;
    let observed: Result<()> = async {
        let work_ids = new_ids(3);
        let due = Utc::now() - chrono::Duration::seconds(3);
        let first_run = RunId::new();
        fixture
            .advance(&work_ids[0], first_run, first_run, due)
            .await?;
        // Native AdvanceRun and ordinary work use disjoint ordinal ranges.
        // Set distinct due times so the malformed row is exactly second.
        fixture
            .other(&work_ids[1], WorkItemKind::StewardAnalysis, due + chrono::Duration::milliseconds(1))
            .await?;
        // Eligible metadata is intact, but converting this coordinator's run
        // identity would fail. A nonempty prefix must stop before conversion.
        sqlx::query("UPDATE work_items SET run_id='not-a-run-uuid' WHERE id=$1")
            .bind(&work_ids[1])
            .execute(&fixture.pool)
            .await?;
        let last_run = RunId::new();
        fixture
            .advance(&work_ids[2], last_run, last_run, due + chrono::Duration::milliseconds(2))
            .await?;
        let first =
            advance_items(claim_noninvoke_prefix(&fixture.pool, &fixture.claims, || false).await?)?;
        anyhow::ensure!(
            ids(&first) == vec![work_ids[0].clone()],
            "prefix skipped or materialized the first eligible coordinator"
        );
        let raw: (String, i64, String, String) = sqlx::query_as(
            "SELECT status,attempt_count,payload_json,run_id FROM work_items WHERE id=$1",
        )
        .bind(&work_ids[1])
        .fetch_one(&fixture.reader)
        .await?;
        anyhow::ensure!(
            raw == ("pending".into(), 0, "{}".into(), "not-a-run-uuid".into()),
            "coordinator was mutated merely to detect the batch boundary"
        );
        let last = fixture.item(&work_ids[2]).await?;
        anyhow::ensure!(
            last.status == WorkItemStatus::Pending && last.attempt_count == 0,
            "later Advance jumped over coordinator boundary"
        );
        fixture.settle(&fixture.claims, first).await?;
        let ordinary = claim_noninvoke_prefix(&fixture.pool, &fixture.claims, || false).await;
        anyhow::ensure!(
            ordinary
                .err()
                .is_some_and(|error| error.to_string().contains("parse work item run_id")),
            "first coordinator no longer uses original typed materialization/error path"
        );
        fixture.barrier().await?;
        Ok(())
    }
    .await;
    let cleanup = fixture.close().await;
    observed?;
    cleanup
}

#[tokio::test]
async fn advance_prefix_refreshes_clock_for_each_selection_and_due_repair() -> Result<()> {
    let fixture = Fixture::open().await?;
    let observed: Result<()> = async {
        let work_ids = new_ids(3);
        let first_now = Utc::now();
        let next_now = first_now + chrono::Duration::seconds(1);
        let already_due = first_now - chrono::Duration::seconds(3);
        for id in &work_ids[..2] {
            let run = RunId::new();
            fixture.advance(id, run, run, already_due).await?;
        }
        fixture
            .other(
                &work_ids[2],
                WorkItemKind::StartupRepair,
                first_now + chrono::Duration::milliseconds(500),
            )
            .await?;
        let mut samples = 0;
        let first = advance_items(
            claim_noninvoke_prefix_with_clock(
                &fixture.pool,
                &fixture.claims,
                || false,
                || {
                    let now = if samples == 0 { first_now } else { next_now };
                    samples += 1;
                    now
                },
            )
            .await?,
        )?;
        anyhow::ensure!(
            ids(&first) == vec![work_ids[0].clone()] && samples >= 2,
            "frozen clock admitted another Advance after repair became due"
        );
        let started: String = sqlx::query_scalar("SELECT started_at FROM work_items WHERE id=$1")
            .bind(&work_ids[0])
            .fetch_one(&fixture.reader)
            .await?;
        anyhow::ensure!(
            started == first_now.to_rfc3339(),
            "first item's exact sampled start time changed"
        );
        for id in &work_ids[1..] {
            let pending = fixture.item(id).await?;
            anyhow::ensure!(
                pending.status == WorkItemStatus::Pending && pending.attempt_count == 0,
                "due repair boundary spent another attempt"
            );
        }
        fixture.settle(&fixture.claims, first).await?;
        match claim_noninvoke_prefix_with_clock(
            &fixture.pool,
            &fixture.claims,
            || false,
            || next_now,
        )
        .await?
        {
            NoninvokeClaimPrefix::Other(item) => {
                anyhow::ensure!(
                    item.id == work_ids[2]
                        && item.kind == WorkItemKind::StartupRepair
                        && item.attempt_count == 1,
                    "due repair lost its global fence"
                );
                complete(&fixture.pool, &item.id).await?;
            }
            _ => anyhow::bail!("due repair was bypassed after first root drained"),
        }
        let next = advance_items(
            claim_noninvoke_prefix_with_clock(
                &fixture.pool,
                &fixture.claims,
                || false,
                || next_now,
            )
            .await?,
        )?;
        anyhow::ensure!(
            ids(&next) == vec![work_ids[1].clone()],
            "repair completion changed remaining FIFO identity"
        );
        let later_started: String =
            sqlx::query_scalar("SELECT started_at FROM work_items WHERE id=$1")
                .bind(&work_ids[1])
                .fetch_one(&fixture.reader)
                .await?;
        anyhow::ensure!(
            later_started == next_now.to_rfc3339(),
            "later claim reused first clock sample"
        );
        fixture.settle(&fixture.claims, next).await?;
        Ok(())
    }
    .await;
    let cleanup = fixture.close().await;
    observed?;
    cleanup
}

#[tokio::test]
async fn advance_prefix_missing_fourth_owner_rejects_before_commit_without_roots() -> Result<()> {
    let fixture = Fixture::open().await?;
    let observed: Result<()> = async {
        let work_ids = new_ids(4);
        let due = Utc::now() - chrono::Duration::seconds(3);
        for id in &work_ids {
            let run = RunId::new();
            fixture.advance(id, run, run, due).await?;
        }
        let controls = Arc::new(Controls {
            remove_fourth: true,
            ..Controls::default()
        });
        let actual = CONTROLS
            .scope(
                controls.clone(),
                claim_noninvoke_prefix(&fixture.pool, &fixture.claims, || false),
            )
            .await;
        fixture.barrier().await?;
        anyhow::ensure!(
            controls
                .removed_fourth
                .load(std::sync::atomic::Ordering::SeqCst),
            "fixture never removed the actual fourth reservation"
        );
        anyhow::ensure!(
            actual
                .err()
                .is_some_and(|error| error.to_string()
                    == "Advance prefix captured owner missing before commit"),
            "missing-owner rejection did not come from complete real precommit resolution"
        );
        let owners = controls.owners.lock().unwrap().clone();
        anyhow::ensure!(
            owners.len() == 4
                && owners.iter().all(WriteOwner::drained)
                && fixture.claims.all().is_empty(),
            "failed full-vector resolution leaked a root or claim entry"
        );
        for id in &work_ids {
            let pending = fixture.item(id).await?;
            anyhow::ensure!(
                pending.status == WorkItemStatus::Pending
                    && pending.attempt_count == 0
                    && pending.last_error.is_none(),
                "missing fourth owner left partial durable claim"
            );
        }
        let recovered =
            advance_items(claim_noninvoke_prefix(&fixture.pool, &fixture.claims, || false).await?)?;
        anyhow::ensure!(
            ids(&recovered) == work_ids,
            "ordinary retry changed original queue identities"
        );
        fixture.settle(&fixture.claims, recovered).await?;
        Ok(())
    }
    .await;
    let cleanup = fixture.close().await;
    observed?;
    cleanup
}

#[tokio::test]
async fn advance_prefix_precommit_caller_abort_rolls_back_after_physical_drain() -> Result<()> {
    let fixture = Fixture::open().await?;
    let observed: Result<()> = async {
        let work_ids = new_ids(4);
        let due = Utc::now() - chrono::Duration::seconds(3);
        for id in &work_ids {
            let run = RunId::new();
            fixture.advance(id, run, run, due).await?;
        }
        let pause = Arc::new(CommitPause::default());
        let controls = Arc::new(Controls {
            pause: Some(pause.clone()),
            ..Controls::default()
        });
        let pool = fixture.pool.clone();
        let claims = fixture.claims.clone();
        let task_controls = controls.clone();
        let caller = tokio::spawn(CONTROLS.scope(task_controls, async move {
            claim_noninvoke_prefix(&pool, &claims, || false).await
        }));
        let entered =
            tokio::time::timeout(std::time::Duration::from_secs(10), pause.entered.notified())
                .await
                .is_ok();
        let owners = controls.owners.lock().unwrap().clone();
        let all_roots_held_before_abort =
            owners.len() == 4 && owners.iter().all(|owner| !owner.drained());
        caller.abort();
        let joined = caller.await;
        pause.proceed.notify_one();
        fixture.barrier().await?;
        anyhow::ensure!(
            entered
                && all_roots_held_before_abort
                && joined.err().is_some_and(|error| error.is_cancelled()),
            "real caller did not reach prepared-root boundary before actual cancellation"
        );
        anyhow::ensure!(
            owners.iter().all(WriteOwner::drained) && fixture.claims.all().is_empty(),
            "cancelled uncommitted roots survived physical writer drain"
        );
        for id in &work_ids {
            let pending = fixture.item(id).await?;
            anyhow::ensure!(
                pending.status == WorkItemStatus::Pending
                    && pending.attempt_count == 0
                    && pending.last_error.is_none(),
                "precommit caller abort left a durable partial prefix"
            );
        }
        let recovered =
            advance_items(claim_noninvoke_prefix(&fixture.pool, &fixture.claims, || false).await?)?;
        anyhow::ensure!(
            ids(&recovered) == work_ids,
            "ordinary retry after cancellation changed exact IDs"
        );
        fixture.settle(&fixture.claims, recovered).await?;
        Ok(())
    }
    .await;
    let cleanup = fixture.close().await;
    observed?;
    cleanup
}

#[tokio::test]
async fn advance_prefix_exact_arc_removal_and_old_reservation_drop_preserve_replacement(
) -> Result<()> {
    let claims = AdvanceClaims::default();
    let store = uuid::Uuid::new_v4().to_string();
    let id = uuid::Uuid::new_v4().to_string();
    let run = RunId::new().to_string();
    let old_reservation = claims
        .capture(async { crate::writer::owner::reserve_claim(&store, &id, 1, vec![run.clone()]) })
        .await
        .context("old exact-Arc fixture reservation missing")?;
    let old = claims.find(&id, 1).context("old fixture claim missing")?;
    let replacement_reservation = claims
        .capture(async { crate::writer::owner::reserve_claim(&store, &id, 1, vec![run]) })
        .await
        .context("replacement fixture reservation missing")?;
    let replacement = claims
        .find(&id, 1)
        .context("replacement fixture claim missing")?;
    let different_arcs = !Arc::ptr_eq(&old, &replacement);
    let wrong_removed = claims.remove_if_same(old.owner.key(), &old);
    drop(old_reservation);
    let survived_old_guard = claims
        .all()
        .iter()
        .any(|claim| Arc::ptr_eq(claim, &replacement));
    let exact_removed = claims.remove_if_same(replacement.owner.key(), &replacement);
    replacement_reservation.commit();
    drop(old.take_root());
    drop(replacement.take_root());
    anyhow::ensure!(
        old.owner.drained() && replacement.owner.drained(),
        "exact-Arc unit did not release both actual roots"
    );
    anyhow::ensure!(
        different_arcs
            && !wrong_removed
            && survived_old_guard
            && exact_removed
            && claims.all().is_empty(),
        "old pointer or uncommitted guard removed a replacement claim"
    );
    Ok(())
}
