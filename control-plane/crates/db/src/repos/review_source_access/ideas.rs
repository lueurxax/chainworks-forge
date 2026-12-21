//! An ordinary Idea may seed several protected runs. Source policy applies to
//! its identity. Immutable output evidence separately binds any copied bytes.
use super::{
    owner::{self, Origin},
    AccessError, AuthorizationReceipt, PolicyRule, Recipient, SourceProvenance,
};
use crate::{repos::ideas as records, write_class::WriteLane, writer};
use anyhow::Result;
use domain::{
    idea::Idea,
    ids::{IdeaId, RunId},
};
use sqlx::{PgConnection, PgPool};
use std::collections::{HashMap, HashSet};

pub mod diagnostics;
pub(crate) mod postgres;

const PAGE_SIZE: i64 = 64;
const OP: &str = "review_source_access.admit_release";

/// The read snapshot contains the selected payloads. Writer transactions
/// cover bounded pages of permitted identities only, never raw Idea bodies.
pub async fn read(
    pool: &PgPool,
    id: Option<IdeaId>,
    include_archived: bool,
    principal_id: &str,
    permits_run: impl Fn(RunId) -> bool,
) -> Result<Vec<Idea>> {
    if let Some(store)=super::search_postgres::owner(pool).await? {
        return postgres::read(&store,id,include_archived,principal_id,&permits_run).await;
    }
    let mut read = pool.begin().await?;
    if !has_protected(&mut read, id, include_archived).await? {
        let rows = records::selected(&mut read, id, include_archived).await?;
        read.commit().await?;
        owner::verify(pool, &[]).await?;
        return Ok(rows);
    }
    let mut pages = Vec::new();
    let mut after = String::new();
    loop {
        let ids =
            records::candidate_ids(&mut read, id, include_archived, &after, PAGE_SIZE).await?;
        let Some(last) = ids.last() else {
            break;
        };
        after = last.to_string();
        let capture = Capture::permitted(&mut read, &ids, principal_id, &permits_run).await?;
        if !capture.visible.is_empty() {
            let rows = records::captured_rows(&mut read, &capture.visible).await?;
            pages.push((capture, rows));
        }
        if ids.len() < PAGE_SIZE as usize {
            break;
        }
    }
    read.commit().await?;
    let mut selected = Vec::new();
    for (mut capture, rows) in pages {
        // If a concurrent policy or association changed, refresh only this
        // page before emitting the already captured bytes.
        while !release(pool, &capture, None, None).await? {
            let mut reader = pool.begin().await?;
            capture = Capture::permitted(&mut reader, &capture.visible, principal_id, &permits_run)
                .await?;
            reader.commit().await?;
        }
        let visible: HashSet<_> = capture.visible.into_iter().collect();
        selected.extend(
            rows.into_iter()
                .filter(|(_, _, row)| visible.contains(&row.id)),
        );
    }
    // Preserve the public SQLite ordering by the original timestamp spelling.
    selected.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    Ok(selected.into_iter().map(|(_, _, row)| row).collect())
}

/// Called for one fetched page of effects. Repeated runs and shared Idea
/// origins generate one decision and one receipt per distinct protected origin.
pub async fn admit_run_seeds(
    pool: &PgPool,
    runs: &[RunId],
    principal_id: &str,
    permits_run: impl Fn(RunId) -> bool,
) -> Result<HashSet<RunId>> {
    if runs.is_empty() {
        return Ok(HashSet::new());
    }
    if let Some(store)=super::search_postgres::owner(pool).await? {
        return postgres::admit(&store,runs,principal_id,&permits_run).await;
    }
    let targets = serde_json::to_string(runs)?;
    loop {
        let mut reader = pool.begin().await?;
        let bindings = bound_ideas(&mut reader, &targets).await?;
        let ids: HashSet<_> = bindings.values().copied().collect();
        let capture = Capture::permitted(
            &mut reader,
            &ids.into_iter().collect::<Vec<_>>(),
            principal_id,
            &permits_run,
        )
        .await?;
        reader.commit().await?;
        if release(pool, &capture, Some((&targets, &bindings)), None).await? {
            let visible: HashSet<_> = capture.visible.into_iter().collect();
            return Ok(bindings
                .into_iter()
                .filter_map(|(run, idea)| visible.contains(&idea).then_some(run))
                .collect());
        }
    }
}

pub async fn admit_run_seed(
    pool: &PgPool,
    run: RunId,
    principal_id: &str,
    permits_run: impl Fn(RunId) -> bool,
) -> Result<()> {
    if !admit_run_seeds(pool, &[run], principal_id, permits_run)
        .await?
        .contains(&run)
    {
        return Err(AccessError::NotFound.into());
    }
    Ok(())
}

/// A disposition can publish a native release output in this very transaction.
/// Admit the exact immutable record and every protected origin of its Idea
/// before either the settlement or its response becomes visible.
pub async fn admit_native_output_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    run: RunId,
    name: &str,
    sources: &[domain::review_context::SourceReference],
    principal_id: &str,
    permits_run: impl Fn(RunId) -> bool,
) -> Result<()> {
    if !permits_run(run) {
        return Err(AccessError::NotFound.into());
    }
    let bindings = bound_ideas(tx, &serde_json::to_string(&[run])?).await?;
    let idea = bindings.get(&run).ok_or(AccessError::NotFound)?;
    let capture = Capture::permitted(tx, &[*idea], principal_id, &permits_run).await?;
    if capture.visible.is_empty() {
        return Err(AccessError::NotFound.into());
    }
    let recipient = Recipient::Principal {
        run_id: run,
        principal_id: principal_id.into(),
    };
    if !sources.iter().any(|source| source.name == name) {
        // The first step has settled, but the pair has not published any
        // immutable output. Apply the name policy without fabricating a root.
        let (_, rules) = super::recipient_policy(tx, &recipient).await?;
        if rules
            .iter()
            .any(|rule| rule.source_name == name && rule.denies_recipient(&recipient))
        {
            return Err(AccessError::NotFound.into());
        }
    }
    if sources.is_empty() {
        return capture.record(tx).await;
    }
    let roots = sources.iter().cloned().map(Into::into).collect::<Vec<_>>();
    let receipt = super::authorize_sources_conn(tx, &recipient, &roots).await?;
    capture.record(tx).await?;
    super::record_admission(tx, &receipt, &roots).await
}

/// Bind the preview to the original Idea before opening a raw legacy file.
pub async fn legacy_artifact_idea(
    pool: &PgPool,
    run: RunId,
    principal_id: &str,
    permits_run: impl Fn(RunId) -> bool,
) -> Result<IdeaId> {
    let mut reader = pool.begin().await?;
    let bindings = bound_ideas(&mut reader, &serde_json::to_string(&[run])?).await?;
    let idea = *bindings.get(&run).ok_or(AccessError::NotFound)?;
    let capture = Capture::permitted(&mut reader, &[idea], principal_id, &permits_run).await?;
    reader.commit().await?;
    capture
        .visible
        .first()
        .copied()
        .ok_or_else(|| AccessError::NotFound.into())
}

/// Release mutable, unversioned artifact bytes under both the local artifact
/// policy and every current protected origin of the run's canonical Idea.
pub async fn admit_legacy_artifact(
    pool: &PgPool,
    artifact: &AuthorizationReceipt,
    expected_idea: IdeaId,
    permits_run: impl Fn(RunId) -> bool,
) -> Result<()> {
    if !matches!(artifact.sources.as_slice(), [SourceProvenance::LegacyArtifact { run_id, .. }] if *run_id == artifact.recipient.run_id())
    {
        return Err(AccessError::NotFound.into());
    }
    admit_bound_local(
        pool,
        artifact,
        expected_idea,
        WorkflowBinding::Unversioned,
        permits_run,
    )
    .await
}

#[derive(Clone, Copy)]
enum WorkflowBinding<'a> {
    Unversioned,
    Snapshot(Option<&'a str>),
}

/// Validate local provenance and every current protected seed origin in the
/// same release transaction. A rebind cannot substitute a different Idea.
async fn admit_bound_local(
    pool: &PgPool,
    receipt: &AuthorizationReceipt,
    expected_idea: IdeaId,
    workflow: WorkflowBinding<'_>,
    permits_run: impl Fn(RunId) -> bool,
) -> Result<()> {
    let Recipient::Principal {
        run_id,
        principal_id,
    } = &receipt.recipient
    else {
        return Err(AccessError::NotFound.into());
    };
    if let Some(store)=crate::session_store::operator_owner(pool).await? {
        return postgres::admit_binding(&store,receipt,principal_id,expected_idea,workflow,&permits_run).await;
    }
    let targets = serde_json::to_string(&[run_id])?;
    loop {
        let mut reader = pool.begin().await?;
        let bindings = bound_ideas(&mut reader, &targets).await?;
        if bindings.get(run_id) != Some(&expected_idea) {
            return Err(AccessError::NotFound.into());
        }
        let capture =
            Capture::permitted(&mut reader, &[expected_idea], principal_id, &permits_run).await?;
        reader.commit().await?;
        if capture.visible.is_empty() {
            return Err(AccessError::NotFound.into());
        }
        if release(
            pool,
            &capture,
            Some((&targets, &bindings)),
            Some((receipt, workflow)),
        )
        .await?
        {
            return Ok(());
        }
    }
}

async fn bound_ideas(conn: &mut PgConnection, targets: &str) -> Result<HashMap<RunId, IdeaId>> {
    sqlx::query_as::<_, (String, String)>(
        "SELECT r.id,i.id FROM runs r JOIN ideas i ON i.id=r.idea_id
            WHERE r.id IN (SELECT value FROM forge.entries($1))",
    )
    .bind(targets)
    .fetch_all(conn)
    .await?
    .into_iter()
    .map(|(run, idea)| Ok((run.parse()?, idea.parse()?)))
    .collect()
}

async fn has_protected(
    conn: &mut PgConnection,
    id: Option<IdeaId>,
    include_archived: bool,
) -> Result<bool> {
    let mut sql = sqlx::QueryBuilder::<sqlx::Postgres>::new(
        "SELECT EXISTS(SELECT 1 FROM runs r JOIN ideas i ON i.id=r.idea_id WHERE ",
    );
    if let Some(id) = id {
        sql.push("r.idea_id=")
            .push_bind(id.to_string())
            .push(" AND ");
    } else if !include_archived {
        sql.push("i.status<>'archived' AND ");
    }
    sql.push("EXISTS(SELECT 1 FROM review_protected_runs p WHERE p.id=r.id))");
    Ok(sql.build_query_scalar().fetch_one(conn).await?)
}

type Stamp = (String, String, i64);

const ORIGINS: &str =
    "SELECT r.idea_id,r.id,coalesce(p.version,0),CASE WHEN $2 THEN p.rules_json END
    FROM runs r LEFT JOIN review_source_access_policies p ON p.run_id=r.id
    WHERE r.idea_id IN (SELECT value FROM forge.entries($1))
      AND EXISTS(SELECT 1 FROM review_protected_runs pr WHERE pr.id=r.id)
    ORDER BY r.idea_id,r.id";

struct Capture {
    visible: Vec<IdeaId>,
    stamps: Vec<Stamp>,
    origins: Vec<Origin>,
    receipts: String,
}

impl Capture {
    async fn record(&self, conn: &mut PgConnection) -> Result<()> {
        sqlx::query("INSERT INTO review_source_release_admissions(admission_id,run_id,recipient_json,policy_version,sources_json,admitted_at)
        SELECT value->>0,value->>1,value->>2,(value->>3)::bigint,value->>4,$1 FROM json_array_elements($2::json)")
        .bind(chrono::Utc::now().to_rfc3339()).bind(&self.receipts).execute(conn).await?;
        Ok(())
    }

    async fn permitted(
        conn: &mut PgConnection,
        ids: &[IdeaId],
        principal: &str,
        permits: &impl Fn(RunId) -> bool,
    ) -> Result<Self> {
        let origins = sqlx::query_as::<_, Origin>(ORIGINS)
            .bind(serde_json::to_string(ids)?)
            .bind(true)
            .fetch_all(conn)
            .await?;
        Self::from_origins(ids,principal,permits,origins)
    }
    fn from_origins(
        ids: &[IdeaId],
        principal: &str,
        permits: &impl Fn(RunId) -> bool,
        origins: Vec<Origin>,
    ) -> Result<Self> {
        let mut denied = HashSet::new();
        let mut admissions = Vec::new();
        for (idea, run, version, rules) in origins {
            let idea_id: IdeaId = idea.parse()?;
            if denied.contains(&idea_id) {
                continue;
            }
            let run_id: RunId = run.parse()?;
            let recipient = Recipient::Principal {
                run_id,
                principal_id: principal.to_owned(),
            };
            let parsed: Vec<PolicyRule> = rules
                .as_deref()
                .map(serde_json::from_str)
                .transpose()?
                .unwrap_or_default();
            if principal.is_empty()
                || !permits(run_id)
                || parsed.iter().any(|rule| {
                    matches!(rule.source_name.as_str(), "idea" | "input.idea")
                        && rule.denies_recipient(&recipient)
                })
            {
                denied.insert(idea_id);
                continue;
            }
            let source = SourceProvenance::IdeaSeed { run_id, idea_id };
            admissions.push((
                idea_id,
                (idea, run, version, rules),
                serde_json::json!([uuid::Uuid::new_v4(), run_id, recipient, version, [source]]),
            ));
        }
        let mut stamps = Vec::new();
        let mut origins = Vec::new();
        let mut receipts = Vec::new();
        for (id, stamp, record) in admissions {
            if !denied.contains(&id) {
                stamps.push((stamp.0.clone(), stamp.1.clone(), stamp.2));
                origins.push(stamp);
                receipts.push(record);
            }
        }
        Ok(Self {
            visible: ids
                .iter()
                .copied()
                .filter(|id| !denied.contains(id))
                .collect(),
            stamps,
            origins,
            receipts: serde_json::to_string(&receipts)?,
        })
    }


}

/// Check the captured subject associations and policy versions before one
/// set-based insert. The writer copies metadata only; payload and policy
/// decoding take place in the read snapshot before this admission point.
async fn release(
    pool: &PgPool,
    capture: &Capture,
    targets: Option<(&str, &HashMap<RunId, IdeaId>)>,
    local: Option<(&AuthorizationReceipt, WorkflowBinding<'_>)>,
) -> Result<bool> {
    // Validate every protected origin in one PostgreSQL statement, including
    // origins reached indirectly through another run of the same Idea.
    let mut origins = std::borrow::Cow::Borrowed(capture.origins.as_slice());
    if let Some((_, bindings)) = targets {
        let protected: HashSet<_> = capture.origins.iter().map(|o| o.1.as_str()).collect();
        for (run, idea) in bindings {
            if capture.visible.contains(idea) && !protected.contains(run.to_string().as_str()) {
                origins
                    .to_mut()
                    .push((idea.to_string(), run.to_string(), 0, None));
            }
        }
    }
    owner::verify(pool, &origins).await?;
    if let Some((receipt, _)) = local {
        let versions: Vec<_> = receipt
            .sources
            .iter()
            .filter_map(|s| match s {
                SourceProvenance::WorkflowOutput { source } => Some(source),
                _ => None,
            })
            .collect();
        crate::session_store::authority::publication::sources(pool, &versions).await?;
    }
    // A wholly legacy page linearizes at its read snapshot. Denied candidates
    // are absent and cannot generate an admission.
    if capture.stamps.is_empty() && local.is_none() {
        return Ok(true);
    }
    let ids = serde_json::to_string(&capture.visible)?;
    let op = writer::class_a_operation(
        OP,
        WriteLane::CriticalBarrier,
        uuid::Uuid::new_v4().to_string(),
    );
    let mut tx = writer::begin_registered_immediate_transaction(pool, op, OP).await?;
    if let Some((targets, before)) = targets {
        if &bound_ideas(&mut tx, targets).await? != before {
            tx.rollback().await?;
            return Ok(false);
        }
    }
    let current = sqlx::query_as::<_, Origin>(ORIGINS)
        .bind(ids)
        .bind(false)
        .fetch_all(&mut **tx)
        .await?;
    if !current
        .into_iter()
        .map(|(idea, run, version, _)| (idea, run, version))
        .eq(capture.stamps.iter().cloned())
    {
        tx.rollback().await?;
        return Ok(false);
    }
    if let Some((cached, workflow)) = local {
        let snapshot: Option<String> =
            sqlx::query_scalar("SELECT workflow_snapshot_json FROM runs WHERE id=$1")
                .bind(cached.recipient.run_id().to_string())
                .fetch_one(&mut **tx)
                .await?;
        let matches = match workflow {
            WorkflowBinding::Unversioned => super::unversioned_workflow(snapshot.as_deref()),
            WorkflowBinding::Snapshot(expected) => snapshot.as_deref() == expected,
        };
        if !matches {
            return Err(AccessError::StaleAuthorization.into());
        }
        let current =
            super::authorize_sources_conn(&mut tx, &cached.recipient, &cached.sources).await?;
        if &current != cached {
            return Err(AccessError::StaleAuthorization.into());
        }
        super::record_admission(&mut tx, &current, &current.sources).await?;
    }
    capture.record(&mut tx).await?;
    tx.commit().await?;
    Ok(true)
}
