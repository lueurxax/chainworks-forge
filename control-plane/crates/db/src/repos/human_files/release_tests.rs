//! Deterministic release races. The pause belongs only to the scoped reader
//! task; independent tests and the policy writer never share it.
use super::*;
use crate::repos::review_source_access::{PolicyRule, SourceProvenance};
use crate::repos::workflow_outputs::{self as outputs, CommitOutputs};
use domain::ids::{AgentExecutionId, IdeaId, StageExecutionId};
use std::collections::BTreeMap;
use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use tokio::sync::Notify;

struct Pause {
    point: &'static str,
    used: AtomicBool,
    reached: Notify,
    resume: Notify,
}

tokio::task_local! {
    static ACTIVE_PAUSE: Arc<Pause>;
}

pub(crate) async fn pause(point: &'static str) {
    let Ok(pause) = ACTIVE_PAUSE.try_with(Arc::clone) else {
        return;
    };
    if pause.point != point || pause.used.swap(true, Ordering::SeqCst) {
        return;
    }
    pause.reached.notify_one();
    pause.resume.notified().await;
}

pub(crate) async fn after_snapshot<T: Send + 'static>(
    point: &'static str,
    operation: impl Future<Output = Result<T>> + Send + 'static,
    replace_policy: impl Future<Output = Result<()>>,
) -> Result<T> {
    let pause = Arc::new(Pause {
        point,
        used: AtomicBool::new(false),
        reached: Notify::new(),
        resume: Notify::new(),
    });
    let task_pause = pause.clone();
    let task = tokio::spawn(ACTIVE_PAUSE.scope(task_pause, operation));
    // This is a deadlock bound for a missing hook, not a latency assertion.
    if let Err(error) =
        tokio::time::timeout(std::time::Duration::from_secs(15), pause.reached.notified()).await
    {
        task.abort();
        let _ = task.await;
        return Err(error).context("reader did not reach its release pause");
    }
    let changed = replace_policy.await;
    pause.resume.notify_one();
    let result = task.await.context("paused reader task failed")?;
    changed?;
    result
}

pub(crate) fn stale<T>(result: Result<T>) -> Result<()> {
    match result {
        Err(error)
            if matches!(
                error.downcast_ref::<AccessError>(),
                Some(AccessError::StaleAuthorization)
            ) =>
        {
            Ok(())
        }
        Err(error) => anyhow::bail!("expected stale_authorization, got {error:#}"),
        Ok(_) => anyhow::bail!("old authorization released data after policy replacement"),
    }
}

pub(crate) struct Fixture {
    _directory: tempfile::TempDir,
    pub(crate) pool: PgPool,
    pub(crate) run: RunId,
    pub(crate) stage: String,
    pub(crate) agent: String,
    pub(crate) recipient: Recipient,
}

impl Fixture {
    pub(crate) async fn new() -> Result<Self> {
        let directory = tempfile::tempdir()?;
        let url = format!(
            "{}/release.db",
            directory.path().display()
        );
        let pool = crate::pg_fixture::open(&url).await?;
        crate::writer::register_shared_writer(
            &pool,
            Arc::new(crate::writer::DbWriter::new(pool.clone())),
        )
        .await?;
        let run = RunId::new();
        let idea = IdeaId::new().to_string();
        let stage = StageExecutionId::new().to_string();
        let agent = AgentExecutionId::new().to_string();
        sqlx::query(
            "INSERT INTO ideas(id,title,body,created_at) VALUES ($1,'release test','source','now')",
        )
        .bind(&idea)
        .execute(&pool)
        .await?;
        sqlx::query("INSERT INTO runs(id,idea_id,status,workflow_id,workflow_title,workspace_root,artifact_root,started_at,current_state) VALUES ($1,$2,'running','wf','wf','unused','unused','now','review')")
            .bind(run.to_string()).bind(idea).execute(&pool).await?;
        sqlx::query("INSERT INTO stage_executions(id,run_id,stage_id,label,status,started_at) VALUES ($1,$2,'review','review','running','now')")
            .bind(&stage).bind(run.to_string()).execute(&pool).await?;
        sqlx::query("INSERT INTO agent_executions(id,stage_execution_id,owner_id,agent_id,provider,status,started_at) VALUES ($1,$2,$3,'producer','test','running','now')")
            .bind(&agent).bind(&stage).bind(&stage).execute(&pool).await?;
        let payload = serde_json::json!({
            "task_name":"review", "agent_id":"producer", "stage_execution_id":stage,
            "task_inputs":[], "task_outputs":["a","b"],
            "workflow_output_generation":0, "workflow_output_execution":agent,
            "workflow_data_plane":"forge_api_v1", "p058_claimed":{"agent_execution_id":agent}
        });
        sqlx::query("INSERT INTO work_items(id,kind,payload_json,status,run_id,stage_id,created_at,scheduled_at) VALUES ($1,'invoke_agent',$2,'running',$3,'review','now','now')")
            .bind(&agent).bind(payload.to_string()).bind(run.to_string()).execute(&pool).await?;
        sqlx::query("INSERT INTO artifact_source_generation_claims(run_id,owner_id,stage_execution_id,agent_execution_id,source_work_item_id,created_at,updated_at) VALUES ($1,$2,$2,$3,$3,'now','now')")
            .bind(run.to_string()).bind(&stage).bind(&agent).execute(&pool).await?;
        let recipient = Recipient::Principal {
            run_id: run,
            principal_id: "operator".into(),
        };
        Ok(Self {
            _directory: directory,
            pool,
            run,
            stage,
            agent,
            recipient,
        })
    }

    pub(crate) fn request<'a>(&'a self, data: &'a BTreeMap<String, String>) -> CommitOutputs<'a> {
        CommitOutputs {
            run_id: self.run,
            stage_execution_id: &self.stage,
            agent_execution_id: Some(&self.agent),
            expected_generation: 0,
            idempotency_key: "release-source",
            inputs: &[],
            outputs: data,
        }
    }

    async fn accept_text(&self) -> Result<()> {
        let data = BTreeMap::from([("a".into(), "accepted immutable source".into())]);
        ensure!(outputs::commit(&self.pool, &self.request(&data)).await? == 1);
        Ok(())
    }

    async fn source(&self) -> Result<SourceProvenance> {
        Ok(
            review_source_access::workflow_reference_at(&self.pool, self.run, "a", 1)
                .await?
                .into(),
        )
    }

    async fn publish(&self, key: &str, bytes: &[u8], mime: &str) -> Result<String> {
        let source = [self.source().await?];
        let parts = [PartInput {
            title: "Protected body",
            mime_type: mime,
            bytes,
        }];
        let mut tx = self.pool.begin().await?;
        let version = publish_tx(
            &mut tx,
            &Publication {
                run_id: self.run,
                key,
                title: "Protected metadata",
                approval_id: None,
                audience_principal: Some("operator"),
                sources: &source,
                parts: &parts,
            },
        )
        .await?;
        tx.commit().await?;
        Ok(version)
    }

    pub(crate) async fn policy(&self, expected: i64, allowed: bool) -> Result<()> {
        let next = review_source_access::configure(
            &self.pool,
            self.run,
            expected,
            &[PolicyRule {
                recipient: self.recipient.clone(),
                source_name: "a".into(),
                allowed,
            }],
        )
        .await?;
        ensure!(next == expected + 1);
        Ok(())
    }

    async fn admissions(&self) -> Result<Vec<(i64, String)>> {
        Ok(sqlx::query_as("SELECT policy_version,sources_json FROM public.principal_release_admissions
            WHERE store_id=current_setting('chainworks.store_id') AND run_id=$1 ORDER BY admitted_at,admission_id")
            .bind(self.run.to_string()).fetch_all(&self.pool).await?)
    }
}

#[tokio::test]
async fn list_release_covers_exact_union_empty_and_stale_snapshots() -> Result<()> {
    let f = Fixture::new().await?;
    f.accept_text().await?;
    f.publish("one", b"one", "text/plain").await?;
    f.publish("two", b"two", "text/plain").await?;
    let before = f.admissions().await?.len();
    assert_eq!(list(&f.pool, &f.recipient).await?.len(), 2);
    let admissions = f.admissions().await?;
    assert_eq!(
        admissions.len(),
        before + 1,
        "one final admission for the deduplicated list union"
    );
    assert_eq!(admissions[before].0, 0);
    let sources: Vec<SourceProvenance> = serde_json::from_str(&admissions[before].1)?;
    assert_eq!(sources, vec![f.source().await?]);
    let pool = f.pool.clone();
    let recipient = f.recipient.clone();
    let before = f.admissions().await?.len();
    let old = after_snapshot(
        "list",
        async move { list(&pool, &recipient).await },
        f.policy(0, true),
    )
    .await?;
    assert!(
        old.is_empty(),
        "the old policy snapshot must not release list metadata"
    );
    assert_eq!(
        f.admissions().await?.len(),
        before,
        "a stale list must not record a successful release"
    );
    assert_eq!(list(&f.pool, &f.recipient).await?.len(), 2);

    let empty = Fixture::new().await?;
    let pool = empty.pool.clone();
    let recipient = empty.recipient.clone();
    let before = empty.admissions().await?.len();
    let old = after_snapshot(
        "list",
        async move { list(&pool, &recipient).await },
        empty.policy(0, true),
    )
    .await?;
    assert!(old.is_empty());
    assert_eq!(
        empty.admissions().await?.len(),
        before,
        "empty stale snapshots cannot upgrade to the new policy"
    );
    assert!(list(&empty.pool, &empty.recipient).await?.is_empty());
    let admissions = empty.admissions().await?;
    assert_eq!(
        admissions.len(),
        before + 1,
        "a fresh empty list still makes one serialized base-policy admission"
    );
    assert_eq!(admissions[before], (1, "[]".into()));
    Ok(())
}

#[tokio::test]
async fn component_metadata_hides_stale_read_snapshot() -> Result<()> {
    let f = Fixture::new().await?;
    f.accept_text().await?;
    let version = f.publish("one", b"body", "text/plain").await?;
    let pool = f.pool.clone();
    let recipient = f.recipient.clone();
    let old_version = version.clone();
    let old = after_snapshot(
        "component",
        async move { component(&pool, &recipient, &old_version, "0").await },
        f.policy(0, true),
    )
    .await?;
    assert!(old.is_none(), "stale component metadata escaped");
    assert!(component(&f.pool, &f.recipient, &version, "0")
        .await?
        .is_some());
    Ok(())
}

#[tokio::test]
async fn open_metadata_and_inline_text_hide_stale_read_snapshot() -> Result<()> {
    for include_text in [false, true] {
        let f = Fixture::new().await?;
        f.accept_text().await?;
        let version = f
            .publish("one", b"inline protected body", "text/plain")
            .await?;
        let pool = f.pool.clone();
        let recipient = f.recipient.clone();
        let old_version = version.clone();
        let old = after_snapshot(
            "open",
            async move { open(&pool, &recipient, &old_version, include_text).await },
            f.policy(0, true),
        )
        .await?;
        assert!(
            old.is_none(),
            "stale open metadata escaped; include_text={include_text}"
        );
        let fresh = open(&f.pool, &f.recipient, &version, include_text)
            .await?
            .context("fresh open hidden")?;
        assert_eq!(
            fresh.content_text.as_deref(),
            include_text.then_some("inline protected body")
        );
    }
    Ok(())
}

#[tokio::test]
async fn verified_human_stream_hides_stale_metadata_before_first_chunk() -> Result<()> {
    let f = Fixture::new().await?;
    f.accept_text().await?;
    let bytes = vec![0xf3; CHUNK_BYTES * 2 + 1];
    let version = f.publish("one", &bytes, "application/octet-stream").await?;
    let pool = f.pool.clone();
    let recipient = f.recipient.clone();
    let old_version = version.clone();
    let old = after_snapshot(
        "stream",
        async move { stream(&pool, &recipient, &old_version, "0").await },
        f.policy(0, true),
    )
    .await?;
    assert!(
        old.is_none(),
        "stale length/hash metadata escaped before any body poll"
    );
    let mut fresh = stream(&f.pool, &f.recipient, &version, "0")
        .await?
        .context("fresh stream hidden")?;
    assert_eq!(fresh.next_chunk().await?.unwrap(), bytes[..CHUNK_BYTES]);
    Ok(())
}

#[tokio::test]
async fn human_stream_retains_original_receipt_for_first_and_later_chunks() -> Result<()> {
    let f = Fixture::new().await?;
    f.accept_text().await?;
    let bytes = vec![0xf3; CHUNK_BYTES * 2 + 1];
    let version = f.publish("one", &bytes, "application/octet-stream").await?;
    let mut first = stream(&f.pool, &f.recipient, &version, "0").await?.unwrap();
    let mut later = stream(&f.pool, &f.recipient, &version, "0").await?.unwrap();
    assert_eq!(later.next_chunk().await?.unwrap(), bytes[..CHUNK_BYTES]);
    f.policy(0, true).await?;
    let first_result = first.next_chunk().await;
    let later_result = later.next_chunk().await;
    stale(first_result)?;
    stale(later_result)?;
    let mut fresh = stream(&f.pool, &f.recipient, &version, "0").await?.unwrap();
    assert_eq!(fresh.next_chunk().await?.unwrap(), bytes[..CHUNK_BYTES]);
    Ok(())
}

#[tokio::test]
async fn revoked_metadata_stays_hidden_and_new_allowing_reads_succeed() -> Result<()> {
    let f = Fixture::new().await?;
    f.accept_text().await?;
    let version = f.publish("one", b"private", "text/plain").await?;
    let mut old = stream(&f.pool, &f.recipient, &version, "0").await?.unwrap();
    f.policy(0, false).await?;
    assert!(list(&f.pool, &f.recipient).await?.is_empty());
    assert!(component(&f.pool, &f.recipient, &version, "0")
        .await?
        .is_none());
    assert!(open(&f.pool, &f.recipient, &version, true).await?.is_none());
    assert!(stream(&f.pool, &f.recipient, &version, "0")
        .await?
        .is_none());
    let denied = old.next_chunk().await;
    assert!(matches!(
        denied.err().and_then(|e| e.downcast::<AccessError>().ok()),
        Some(AccessError::NotFound)
    ));
    f.policy(1, true).await?;
    assert_eq!(list(&f.pool, &f.recipient).await?.len(), 1);
    assert_eq!(
        open(&f.pool, &f.recipient, &version, true)
            .await?
            .unwrap()
            .content_text
            .as_deref(),
        Some("private")
    );
    Ok(())
}

#[tokio::test]
async fn empty_text_publication_preserves_empty_inline_content() -> Result<()> {
    let f = Fixture::new().await?;
    f.accept_text().await?;
    let version = f.publish("empty-text", b"", "text/plain").await?;
    let detail = open(&f.pool, &f.recipient, &version, true)
        .await?
        .context("valid empty text publication hidden")?;
    assert_eq!(detail.metadata.version_id, version);
    assert_eq!(detail.metadata.byte_length, 0);
    assert_eq!(detail.metadata.sha256, sha256_hex(b""));
    assert_eq!(detail.content_text.as_deref(), Some(""));
    assert_eq!(detail.components.len(), 1);
    assert_eq!(detail.components[0].byte_length, 0);
    let mut reader = stream(&f.pool, &f.recipient, &version, "0")
        .await?
        .context("valid empty text stream hidden")?;
    assert!(reader.next_chunk().await?.is_none());
    Ok(())
}
