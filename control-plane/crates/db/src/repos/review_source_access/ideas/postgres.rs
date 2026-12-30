//! P113 Idea pages use the same release barrier as principal source reads.
//! The repeatable snapshot covers both the identities and their payloads.
//! An admission is never a producer input.
use super::{AccessError, Capture, Idea, IdeaId, RunId, PAGE_SIZE};
use crate::{
    repos::review_source_access::search_postgres::ReleaseAttempt,
    review_storage::{StorageError, REMOTE_DEADLINE},
    session_store::Store,
};
use anyhow::{ensure, Result};
use sqlx::PgConnection;
use std::collections::{HashMap, HashSet};

enum Selection<'a> {
    Payload(Option<IdeaId>, bool),
    Bindings(&'a [RunId]),
}

#[derive(Default)]
struct Evidence {
    rows: Vec<(String, i64, Idea)>,
    visible: HashSet<IdeaId>,
    runs: HashMap<RunId, IdeaId>,
    receipts: Vec<String>,
    checked: Vec<String>,
}

fn protected(snapshot: Option<&str>) -> bool {
    let Some(raw) = snapshot else {
        return false;
    };
    match serde_json::from_str::<serde_json::Value>(raw) {
        Ok(v) => {
            !v["review_context_contract_version"].is_null()
                || !v["workflow"]["review_context_contract_version"].is_null()
        }
        Err(_) => true,
    }
}

pub(super) async fn links(conn:&mut PgConnection,store:&Store,ids:&[IdeaId])->Result<Vec<(
        String,
        String,
        Option<String>,
        bool,
        i64,
        Option<String>,
        Option<bool>,
    )>> {
    let links: Vec<(
        String,
        String,
        Option<String>,
        bool,
        i64,
        Option<String>,
        Option<bool>,
    )> = sqlx::query_as(include_str!("origins.sql"))
        .bind(&store.id)
        .bind(ids.iter().map(ToString::to_string).collect::<Vec<_>>())
        .fetch_all(conn)
        .await?;
    Ok(links)
}

async fn inspect(
    conn: &mut PgConnection,
    store: &Store,
    ids: &[IdeaId],
    principal: &str,
    permits: &impl Fn(RunId) -> bool,
) -> Result<Capture> {
    let links=links(conn,store,ids).await?;
    let mut origins = Vec::new();
    for (run, idea, snapshot, evidence, version, rules, valid) in links {
        ensure!(valid == Some(true), AccessError::StaleAuthorization);
        if evidence || version > 0 || protected(snapshot.as_deref()) {
            origins.push((idea, run, version, rules));
        }
    }
    Capture::from_origins(ids, principal, permits, origins)
}

// Ordinary enrollment has no authority to adopt a protected origin. Check
// again in the PostgreSQL transaction, under the exclusive publication key.
pub(crate) async fn require_unprotected_seed(
    conn:&mut PgConnection, store:&Store, id:IdeaId, principal:&str,
)->Result<()> {
    let checked=inspect(conn,store,&[id],principal,&|_|false).await?;
    ensure!(checked.visible==[id] && checked.origins.is_empty(),AccessError::StaleAuthorization);
    Ok(())
}

async fn prepare(
    conn: &mut PgConnection,
    store: &Store,
    scope: &Selection<'_>,
    principal: &str,
    permits: &impl Fn(RunId) -> bool,
) -> Result<Evidence> {
    let mut data = Evidence::default();
    let mut ids = Vec::new();
    match scope {
        Selection::Payload(id, archived) => {
            let raw:Vec<String>=sqlx::query_scalar(
                "SELECT identity FROM public.publication_guards
                 WHERE store_id=$1 AND relation='ideas' AND ($2 IS NULL OR identity=$2::text)
                   AND ($2 IS NOT NULL OR $3 OR facts->>'status' IS DISTINCT FROM 'archived') ORDER BY identity")
                 .bind(&store.id).bind(id.map(|i|i.to_string())).bind(*archived)
                 .fetch_all(&mut *conn).await?;
            for key in raw {
                ids.push(key.parse::<IdeaId>()?);
            }
        }
        Selection::Bindings(runs) => {
            let pairs: Vec<(String, String)> = sqlx::query_as(
                "SELECT r.identity,i.identity FROM public.publication_guards r
                JOIN public.publication_guards i ON i.store_id=r.store_id AND i.relation='ideas'
                     AND i.identity=r.facts->>'idea_id' AND i.facts->>'id'=i.identity
                WHERE r.store_id=$1 AND r.relation='runs' AND r.identity=ANY($2::text[])
                  AND r.identity=r.facts->>'id' ORDER BY r.identity",
            )
            .bind(&store.id)
            .bind(runs.iter().map(ToString::to_string).collect::<Vec<_>>())
            .fetch_all(&mut *conn)
            .await?;
            let mut seen = HashSet::new();
            for (run, idea) in pairs {
                let key = idea.parse::<IdeaId>()?;
                data.runs.insert(run.parse()?, key);
                if seen.insert(key) {
                    ids.push(key);
                }
            }
        }
    }
    for page in ids.chunks(PAGE_SIZE as usize) {
        let captured = inspect(conn, store, page, principal, permits).await?;
        if captured.visible.is_empty() {
            continue;
        }
        let keys: Vec<String> = captured.visible.iter().map(ToString::to_string).collect();
        if matches!(scope, Selection::Payload(..)) {
            let rows = crate::repos::ideas::owned(conn, store, &keys).await?;
            ensure!(rows.len() == keys.len(), AccessError::StaleAuthorization);
            data.rows.extend(rows);
        }
        data.checked.extend(keys);
        data.visible.extend(captured.visible);
        if !captured.origins.is_empty() {
            data.receipts.push(captured.receipts);
        }
    }
    Ok(data)
}

async fn release(
    store: &Store,
    scope: Selection<'_>,
    principal: &str,
    permits: &impl Fn(RunId) -> bool,
) -> Result<Evidence> {
    tokio::time::timeout(REMOTE_DEADLINE,async{
        let mut ordered=false;
        loop {
            let mut attempt=ReleaseAttempt::begin(store,ordered).await?;
            let image=prepare(&mut attempt.tx,store,&scope,principal,permits).await;
            let Some(mut page)=attempt.admit(image).await? else{ordered=true;continue};
            // Every association, explicit policy (including version zero),
            // review snapshot or scope mutation serializes at this frontier.
            // A concurrent replacement aborts the transaction before release.
            let permit:Option<i64>=sqlx::query_scalar(
                "SELECT f.applied_seq FROM public.execution_frontiers f
                 JOIN public.session_stores s USING(store_id)
                 WHERE s.store_id=$1 AND s.import_sha256=$2 AND f.applied_seq=$3
                   AND NOT EXISTS(SELECT 1 FROM public.publication_guards q
                        WHERE q.store_id=$1 AND q.relation='review_source_quarantine')
                 FOR SHARE OF f")
               .bind(&store.id).bind(&store.digest).bind(page.frontier)
               .fetch_optional(&mut *page.tx).await?;
            ensure!(permit.is_some(),AccessError::StaleAuthorization);
            if !page.value.checked.is_empty(){
                let locked:Vec<String>=sqlx::query_scalar(
                    "SELECT identity FROM public.publication_guards WHERE store_id=$1 AND relation='ideas'
                      AND identity=ANY($2::text[]) AND facts->>'id'=identity ORDER BY identity FOR SHARE")
                    .bind(&store.id).bind(&page.value.checked).fetch_all(&mut *page.tx).await?;
                ensure!(locked.len()==page.value.checked.len(),AccessError::StaleAuthorization);
            }
            for records in &page.value.receipts{
                record_origins(&mut page.tx,store,principal,records).await?;
            }
            return page.commit().await;
        }
    }).await.map_err(|_|StorageError::Unavailable)?
}

pub(crate) async fn read(
    store: &Store,
    id: Option<IdeaId>,
    archived: bool,
    principal: &str,
    permits: &impl Fn(RunId) -> bool,
) -> Result<Vec<Idea>> {
    let mut data = release(store, Selection::Payload(id, archived), principal, permits).await?;
    data.rows
        .sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    Ok(data.rows.into_iter().map(|(_, _, i)| i).collect())
}

pub(crate) async fn admit(
    store: &Store,
    runs: &[RunId],
    principal: &str,
    permits: &impl Fn(RunId) -> bool,
) -> Result<HashSet<RunId>> {
    let data = release(store, Selection::Bindings(runs), principal, permits).await?;
    Ok(data
        .runs
        .into_iter()
        .filter_map(|(run, idea)| data.visible.contains(&idea).then_some(run))
        .collect())
}


async fn record_origins(conn:&mut PgConnection,store:&Store,principal:&str,records:&str)->Result<()> {
    let inserted=sqlx::query(
                    "INSERT INTO public.principal_release_admissions
                         (store_id,admission_id,run_id,principal_id,policy_version,sources_json,admitted_at)
                     SELECT $1,j->>0,j->>1,$2,(j->>3)::bigint,(j->4)::text,$4
                     FROM jsonb_array_elements($3::text::jsonb) AS a(j)
                     JOIN public.publication_guards r ON r.store_id=$1 AND r.relation='runs' AND r.identity=j->>1
                     JOIN public.publication_guards p ON p.store_id=$1 AND p.relation='review_source_access_policies'
                       AND p.identity=r.identity AND p.facts->'version'=j->3
                     WHERE r.facts->>'idea_id'=j->4->0->>'idea_id'
                     ORDER BY r.identity FOR SHARE OF r,p")
                   .bind(&store.id).bind(principal).bind(records).bind(chrono::Utc::now().to_rfc3339())
                   .execute(conn).await?;
                ensure!(inserted.rows_affected()==serde_json::from_str::<Vec<serde_json::Value>>(records)?.len() as u64,
                    AccessError::StaleAuthorization);
    Ok(())
}

pub(super) async fn admit_binding(
    store:&Store, receipt:&super::AuthorizationReceipt, principal:&str,
    expected:IdeaId, workflow:super::WorkflowBinding<'_>, permits:&impl Fn(RunId)->bool,
)->Result<()> {
    tokio::time::timeout(REMOTE_DEADLINE, async {
        let run=receipt.recipient.run_id();
        let mut stage=super::super::principal_release::stage(
            store,principal,&receipt.recipient,&receipt.sources,Some(receipt)).await?;
        ensure!(stage.value.1==expected.to_string(),AccessError::StaleAuthorization);
        // stage() holds the execution frontier and exact run, policy and
        // seed rows. A new protected sibling cannot overtake these checks.
        let current:Option<String>=sqlx::query_scalar(
            "SELECT facts->>'workflow_snapshot_json' FROM public.publication_guards
             WHERE store_id=$1 AND relation='control_run_snapshots' AND identity=$2
               AND facts->>'id'=identity AND facts ? 'workflow_snapshot_json' FOR SHARE")
            .bind(&store.id).bind(run.to_string()).fetch_one(&mut *stage.tx).await?;
        let valid=match workflow {
            super::WorkflowBinding::Snapshot(wanted)=>current.as_deref()==wanted,
            super::WorkflowBinding::Unversioned=>super::super::unversioned_workflow(current.as_deref())
        };
        ensure!(valid,AccessError::StaleAuthorization);
        let capture=inspect(&mut stage.tx,store,&[expected],principal,permits).await?;
        ensure!(capture.visible==[expected],AccessError::NotFound);
        if !capture.origins.is_empty(){
            record_origins(&mut stage.tx,store,principal,&capture.receipts).await?;
        }
        let still_current: bool = sqlx::query_scalar(
            "SELECT EXISTS(
                SELECT 1 FROM public.publication_guards p
                JOIN public.execution_frontiers f ON f.store_id=p.store_id
                WHERE p.store_id=$1 AND p.relation='review_source_access_policies'
                  AND p.identity=$2 AND p.facts=$3::jsonb AND f.applied_seq=$4
                  AND NOT EXISTS(SELECT 1 FROM public.publication_guards q
                      WHERE q.store_id=$1 AND q.relation='review_source_quarantine')
            )")
            .bind(&store.id).bind(run.to_string()).bind(&stage.value.2).bind(stage.frontier)
            .fetch_one(&mut *stage.tx).await?;
        ensure!(still_current, AccessError::StaleAuthorization);
        stage.commit().await?;
        Ok(())
    }).await.map_err(|_|StorageError::Unavailable)?
}
