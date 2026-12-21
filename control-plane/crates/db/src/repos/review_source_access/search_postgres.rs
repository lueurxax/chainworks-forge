//! Read a single confirmed execution snapshot. Never acquire a second pool
//! while checking the graph, including producer admissions and implicit seeds.
use super::*;
use crate::{
    review_storage::{self, StorageError},
    session_store::{self, authority::native, Store},
};
use anyhow::ensure;
use sqlx::PgConnection;
use tokio::sync::OwnedRwLockReadGuard;
use writer_metadata::Input;

#[cfg(test)]
tokio::task_local! {pub(crate) static DIRECT_INPUTS: ();}
mod page;
pub(crate) use page::PageSources;

pub(super) enum GraphReader<'a, 'r> {
    Local(&'a mut Reader<'r>),
    Postgres(PostgresGraph<'a>),
}

impl<'a, 'r> GraphReader<'a, 'r> {
    pub(super) async fn legacy_allowed(&mut self, run: RunId) -> Result<bool> {
        match self {
            Self::Postgres(pg) => pg.legacy_allowed(run).await,
            Self::Local(reader) => {
                legacy_artifact_access_allowed_conn(reader.connection(), run).await
            }
        }
    }
}

pub(super) struct PostgresGraph<'a> {
    pub(super) conn: &'a mut PgConnection,
    pub(super) store: &'a str,
    pub(super) idea: String,
    pub(super) configured: bool,
    pub(super) storage_integrity: bool,
    pub(super) generation_batch: Option<GenerationBatch>,
    pub(super) inputs: Option<writer_metadata::Metadata>,
}

#[derive(PartialEq, Eq)]
pub(crate) struct SearchGraph {
    pub(crate) idea: String,
    pub(crate) policy: serde_json::Value,
    pub(crate) receipt: AuthorizationReceipt,
    pub(crate) mirrors: Vec<SourceReference>,
}

/// A single snapshot spans graph expansion and the caller's final row locks.
/// The namespace lock excludes restore, not control changes. Only the admission
/// guard and exact confirmed frontier below authorize the final release.
pub(crate) struct PreparedRelease<'a, T> {
    pub(crate) tx: sqlx::Transaction<'static, sqlx::Postgres>,
    pub(crate) frontier: i64,
    pub(crate) value: T,
    store: &'a Store,
    _guard: OwnedRwLockReadGuard<()>,
    _source: Option<session_store::progress::TransitionPermit>,
}

impl<T> PreparedRelease<'_, T> {
    /// A native transition can change the run image without moving the
    /// control frontier. PostgreSQL then aborts the final locking statement
    /// with 40001. Release both locks and retain the original graph so one
    /// fresh preparation can prove the same grant within the caller's deadline.
    /// Never repeat COMMIT, an ambiguous transport failure or a policy denial.
    pub(crate) async fn locked<R>(
        self,
        statement: std::result::Result<R, sqlx::Error>,
        original: &mut Option<T>,
    ) -> Result<Option<(Self, R)>> {
        match statement {
            Ok(value) => Ok(Some((self, value))),
            Err(sqlx::Error::Database(failure))
                if original.is_none() && failure.code().as_deref() == Some("40001") =>
            {
                self.tx.rollback().await?;
                *original = Some(self.value);
                Ok(None)
            }
            Err(error) => Err(error.into()),
        }
    }

    pub(crate) async fn commit(self) -> Result<T> {
        native::require_confirmed(self.store).map_err(|_| StorageError::Unavailable)?;
        ensure!(
            self.store.execution_confirmed() == self.frontier,
            AccessError::StaleAuthorization
        );
        self.tx.commit().await?;
        Ok(self.value)
    }
}

/// Only read-only preparation can be repeated. No caller inserts an admission
/// or issues FOR SHARE before this returns. If the frontier moves or a writer
/// has priority, discard the snapshot before joining the FIFO exactly once.
/// The caller's original deadline includes both attempts and the final commit.
pub(crate) struct ReleaseAttempt<'a> {
    pub(crate) tx: sqlx::Transaction<'static, sqlx::Postgres>,
    pub(crate) frontier: i64,
    store: &'a Store,
    admission: Option<OwnedRwLockReadGuard<()>>,
    source: Option<session_store::progress::TransitionPermit>,
}

impl<'a> ReleaseAttempt<'a> {
    pub(crate) async fn begin(store: &'a Store, ordered: bool) -> Result<Self> {
        Self::begin_page(store, ordered, None).await
    }

    /// The one allowed recheck after a serialization abort must wait for
    /// already queued run changes before pinning another repeatable snapshot.
    /// No database connection or release lock is held while waiting.
    pub(crate) async fn begin_page(
        store: &'a Store,
        ordered: bool,
        conflicted_run: Option<RunId>,
    ) -> Result<Self> {
        let source = match conflicted_run {
            Some(run) => Some(session_store::progress::source_permit(store, run).await?),
            None => None,
        };
        let admission = if ordered || native::require_confirmed(store).is_err() {
            let guard = store.publication_read().await;
            native::require_confirmed(store).map_err(|_| StorageError::Unavailable)?;
            Some(guard)
        } else {
            None
        };
        let frontier = store.execution_confirmed();
        let mut tx = store
            .pg
            .begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ")
            .await?;
        store
            .lock_pg(&mut tx)
            .await
            .map_err(|_| StorageError::Unavailable)?;
        Ok(Self {
            tx,
            frontier,
            store,
            admission,
            source,
        })
    }

    pub(crate) async fn admit<T>(
        self,
        result: Result<T>,
    ) -> Result<Option<PreparedRelease<'a, T>>> {
        let Self {
            tx,
            frontier,
            store,
            admission,
            source,
        } = self;
        let ordered = admission.is_some();
        let result = match result {
            Err(error)
                if error.is::<sqlx::Error>()
                    || matches!(
                        error.downcast_ref::<StorageError>(),
                        Some(StorageError::Unavailable)
                    ) =>
            {
                return Err(error)
            }
            other => other,
        };
        if let Some(guard) = admission.or_else(|| native::try_publication_read(store)) {
            if native::require_confirmed(store).is_ok() && store.execution_confirmed() == frontier {
                return Ok(Some(PreparedRelease {
                    tx,
                    frontier,
                    value: result?,
                    store,
                    _guard: guard,
                    _source: source,
                }));
            }
        }
        ensure!(!ordered, StorageError::Unavailable);
        tx.rollback().await?;
        Ok(None)
    }
}

pub(super) async fn owner(pool: &PgPool) -> Result<Option<std::sync::Arc<Store>>> {
    if let Some(store) = session_store::get(pool) {
        return Ok(Some(store));
    }
    ensure!(
        !session_store::bound(pool).await?,
        StorageError::Unavailable
    );
    Ok(None)
}

pub(crate) async fn authorize_bound(
    store: &Store,
    recipient: &Recipient,
    roots: &[SourceProvenance],
) -> Result<AuthorizationReceipt> {
    let _admission = store.publication_read().await;
    tokio::time::timeout(
        review_storage::REMOTE_DEADLINE,
        preflight(store, recipient, roots),
    )
    .await
    .map_err(|_| StorageError::Unavailable)?
    .map_err(|error| {
        if error.is::<sqlx::Error>() {
            StorageError::Unavailable.into()
        } else {
            error
        }
    })
}

/// Preflight only. Final release must still validate the exact graph and
/// original policy under publication_read, even for empty results.
pub(crate) async fn authorize_postgres(
    store: &Store,
    recipient: &Recipient,
    roots: &[SourceReference],
) -> Result<AuthorizationReceipt> {
    let inputs = roots.iter().cloned().map(Into::into).collect::<Vec<_>>();
    preflight(store, recipient, &inputs).await
}

async fn preflight(
    store: &Store,
    recipient: &Recipient,
    roots: &[SourceProvenance],
) -> Result<AuthorizationReceipt> {
    let (mut tx, frontier) = start_preflight(store).await?;
    let graph = source_graph(&mut tx, store, frontier, recipient, roots).await?;
    finish_preflight(store, tx, frontier).await?;
    Ok(graph.receipt)
}

async fn start_preflight(
    store: &Store,
) -> Result<(sqlx::Transaction<'static, sqlx::Postgres>, i64)> {
    native::require_confirmed(store).map_err(|_| StorageError::Unavailable)?;
    let frontier = store.execution_confirmed();
    let mut tx = store
        .pg
        .begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ, READ ONLY")
        .await?;
    store
        .lock_pg(&mut tx)
        .await
        .map_err(|_| StorageError::Unavailable)?;
    Ok((tx, frontier))
}

async fn finish_preflight(
    store: &Store,
    tx: sqlx::Transaction<'static, sqlx::Postgres>,
    frontier: i64,
) -> Result<()> {
    native::require_confirmed(store).map_err(|_| StorageError::Unavailable)?;
    ensure!(
        store.execution_confirmed() == frontier,
        AccessError::StaleAuthorization
    );
    tx.commit().await?;
    Ok(())
}

pub(crate) const PREFLIGHT_GROUPS: usize = 32;

/// Only immutable positive edges can be shared within this read snapshot.
/// Each group gets a fresh policy check, recipient binding and traversal.
/// The result authorizes no release. Delivery rechecks the full visible union.
pub(crate) async fn visible_groups(
    store: &Store,
    recipient: &Recipient,
    groups: &[&[SourceReference]],
    version: i64,
) -> Result<Vec<bool>> {
    ensure!(groups.len() <= PREFLIGHT_GROUPS, "search_overloaded");
    let (mut tx, frontier) = start_preflight(store).await?;
    let mut visible = Vec::with_capacity(groups.len());
    let mut page = PageSources::new(&mut tx, store, frontier, recipient);
    for roots in groups {
        ensure!(!roots.is_empty(), "missing_search_source");
        match page.check(roots).await {
            Ok(graph) => {
                ensure!(graph.receipt.policy_version == version, "search_snapshot_expired");
                visible.push(true);
            }
            Err(error) if matches!(
                error.downcast_ref::<AccessError>(),
                Some(AccessError::NotFound | AccessError::IntegrityMismatch)
            ) => visible.push(false),
            Err(error) => return Err(error),
        }
    }
    drop(page);
    finish_preflight(store, tx, frontier).await?;
    Ok(visible)
}

/// Search release keeps this transaction open through admission, so the
/// final FOR SHARE locks cannot quietly accept a newer policy image.
pub(crate) async fn search_graph(
    conn: &mut PgConnection,
    store: &Store,
    frontier: i64,
    recipient: &Recipient,
    roots: &[SourceReference],
) -> Result<SearchGraph> {
    let inputs = roots.iter().cloned().map(Into::into).collect::<Vec<_>>();
    source_graph(conn, store, frontier, recipient, &inputs).await
}

pub(crate) async fn source_graph(
    conn: &mut PgConnection,
    store: &Store,
    frontier: i64,
    recipient: &Recipient,
    roots: &[SourceProvenance],
) -> Result<SearchGraph> {
    source_graph_inner(conn, store, frontier, recipient, roots, None).await
}

async fn source_graph_inner(
    conn: &mut PgConnection,
    store: &Store,
    frontier: i64,
    recipient: &Recipient,
    roots: &[SourceProvenance],
    page: Option<&mut PageEdges>,
) -> Result<SearchGraph> {
    let run = recipient.run_id().to_string();
    let (idea, version, rules) = bound_policy(conn, store, frontier, &run).await?;
    let mut pg = PostgresGraph {
        conn,
        store: &store.id,
        idea: idea.clone(),
        configured: rules.is_some(),
        storage_integrity: true,
        generation_batch: None,
        inputs: Some(writer_metadata::Metadata::default()),
    };
    #[cfg(test)]
    if DIRECT_INPUTS.try_with(|_| ()).is_ok() { pg.inputs=None; }
    let policy = serde_json::json!({"run_id":run, "version":version, "rules_json":rules});
    let mut effective: Vec<PolicyRule> = serde_json::from_str(rules.as_deref().unwrap_or("[]"))?;
    pg.bind(recipient, &mut effective).await?;
    let mut mirrors = Vec::new();
    let receipt = walk_graph_inner(
        &mut GraphReader::Postgres(pg),
        recipient,
        roots,
        &mut mirrors,
        version,
        &effective,
        page,
    )
    .await?;
    Ok(SearchGraph {
        idea,
        policy,
        receipt,
        mirrors,
    })
}

pub(crate) async fn bound_policy(
    conn: &mut PgConnection,
    store: &Store,
    frontier: i64,
    run: &str,
) -> Result<(String, i64, Option<String>)> {
    let (idea, version, rules): (String, i64, Option<String>) =
        sqlx::query_as(include_str!("search_postgres.sql"))
            .bind(&store.id)
            .bind(&store.digest)
            .bind(frontier)
            .bind(run)
            .fetch_optional(&mut *conn)
            .await?
            .ok_or(AccessError::StaleAuthorization)?;
    Ok((idea, version, rules))
}

pub(super) type Generation = (
    String,
    i64,
    String,
    String,
    Option<String>,
    String,
    Option<String>,
    String,
);

// Only immutable generation facts in this graph's transaction. No authorization,
// policy decisions, caller hashes or content are shared between sources.
type VersionHashes = std::collections::HashMap<String, (String, bool)>;
type BatchRow = (i64, String, i64, String, Option<String>, String, Option<String>, String,
                 sqlx::types::Json<VersionHashes>);
pub(super) struct GenerationBatch {
    run: RunId,
    rows: Vec<BatchRow>,
}

impl GenerationBatch {
    fn lookup(&self, source: &SourceReference) -> Option<(Generation, bool)> {
        if self.run != source.run_id {
            return None;
        }
        let (_, inputs, base, stage, producer, label, role, key, versions) = self.rows.iter()
            .find(|row| row.0 == source.producing_generation)?;
        let (hash, intact) = versions.get(&source.name)?;
        Some(((inputs.clone(), *base, hash.clone(), stage.clone(), producer.clone(),
               label.clone(), role.clone(), key.clone()), *intact))
    }
}

impl PostgresGraph<'_> {
    async fn bind(&mut self, recipient: &Recipient, rules: &mut [PolicyRule]) -> Result<()> {
        let Recipient::Agent {
            run_id,
            stage_execution_id,
            role_id,
            agent_execution_id,
        } = recipient
        else {
            ensure!(
                !matches!(recipient,Recipient::Principal{principal_id,..} if principal_id.is_empty()),
                AccessError::NotFound
            );
            return Ok(());
        };
        ensure!(!role_id.is_empty(), AccessError::NotFound);
        let stage:Option<(String,i64,i64,bool)> = sqlx::query_as(
            "SELECT s.facts->>'stage_id',(s.facts->>'iteration')::BIGINT,
                (s.facts->>'attempt_number')::BIGINT,EXISTS(
                SELECT 1 FROM public.publication_guards r WHERE r.store_id=s.store_id
                AND r.relation='control_retry_stage_execution_authorities'
                AND r.facts->>'run_id'=$2 AND r.facts->>'target_stage_execution_id'=s.identity)
             FROM public.publication_guards s JOIN public.publication_guards a
             ON a.store_id=s.store_id AND a.relation='control_agent_executions'
               AND a.identity=$5 AND a.facts->>'id'=a.identity AND a.facts->>'stage_execution_id'=s.identity
               AND a.facts->>'agent_id'=$4
             WHERE s.store_id=$1 AND s.relation='stage_executions' AND s.identity=$3
               AND s.facts->>'id'=s.identity AND s.facts->>'run_id'=$2")
            .bind(self.store).bind(run_id.to_string()).bind(stage_execution_id).bind(role_id)
            .bind(agent_execution_id).fetch_optional(&mut *self.conn).await?;
        let (label, iteration, attempt, retry) = stage.ok_or(AccessError::NotFound)?;
        let grants = rules
            .iter()
            .filter(|r| r.allowed && r.recipient == *recipient)
            .map(|r| r.source_name.clone())
            .collect::<std::collections::HashSet<_>>();
        for rule in rules {
            let Recipient::Agent {
                run_id: old_run,
                stage_execution_id: old_stage,
                role_id: old_role,
                agent_execution_id: old_agent,
            } = &rule.recipient
            else {
                continue;
            };
            if rule.allowed
                || rule.recipient == *recipient
                || grants.contains(&rule.source_name)
                || old_run != run_id
                || old_role != role_id
            {
                continue;
            }
            let inherited:bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM public.publication_guards s
                 JOIN public.publication_guards a ON a.store_id=s.store_id AND a.relation='control_agent_executions'
                    AND a.identity=$5 AND a.facts->>'id'=a.identity AND a.facts->>'stage_execution_id'=s.identity
                    AND a.facts->>'agent_id'=$4
                 WHERE s.store_id=$1 AND s.relation='stage_executions' AND s.identity=$3
                    AND s.facts->>'id'=s.identity AND s.facts->>'run_id'=$2
                    AND s.facts->>'stage_id'=$6 AND (s.facts->>'iteration')::BIGINT=$7
                    AND ((s.identity=$8 AND a.facts->>'status' IN ('failed','cancelled','interrupted','abandoned','superseded'))
                      OR ($9 AND (s.facts->>'attempt_number')::BIGINT<$10)))")
                .bind(self.store).bind(run_id.to_string()).bind(old_stage).bind(role_id).bind(old_agent)
                .bind(&label).bind(iteration).bind(stage_execution_id).bind(retry).bind(attempt)
                .fetch_one(&mut *self.conn).await?;
            if inherited {
                rule.recipient = recipient.clone();
            }
        }
        Ok(())
    }

    pub(super) async fn generation(
        &mut self,
        source: &SourceReference,
        pending: &[SourceProvenance],
        rules: &[PolicyRule],
        recipient: &Recipient,
    ) -> Result<Option<Generation>> {
        if let Some((row, intact)) = self.generation_batch.as_ref().and_then(|b| b.lookup(source)) {
            self.storage_integrity &= intact;
            return Ok(Some(row));
        }
        // The worklist interleaves generations. Fetch immutable metadata for
        // a bounded prefix of exact pairs in this transaction only. Never
        // prefetch bodies, or cross a denied, invalid or foreign source.
        let mut names = vec![source.name.as_str()];
        let mut generations = vec![source.producing_generation];
        let mut distinct = std::collections::BTreeSet::from([source.producing_generation]);
        let mut bytes = source.name.len();
        for item in pending.iter().take(127) {
            let SourceProvenance::WorkflowOutput { source: next } = item else { break };
            bytes = bytes.saturating_add(next.name.len());
            if bytes > 32 * 1024 || next.run_id != source.run_id || next.validate().is_err()
                || next.name.contains('\0')
                || rules.iter().any(|r| r.source_name == next.name && r.denies_recipient(recipient))
            {
                break;
            }
            distinct.insert(next.producing_generation);
            if distinct.len() > 16 {
                break;
            }
            names.push(&next.name);
            generations.push(next.producing_generation);
        }
        // A missing declared edge must not become an authorized empty read
        // set. Bind the generation to its independently accepted manifest,
        // and to the settlement's exact provenance for native producers.
        let rows: Vec<BatchRow> = sqlx::query_as(
            "WITH wanted AS MATERIALIZED (
               SELECT DISTINCT generation, name FROM UNNEST($3::text[], $4::bigint[]) AS w(name,generation)
             ), versions AS MATERIALIZED (
               -- Keep each lookup parameterized on all four primary-key columns.
               -- A flattened join scans the entire run for every 128-key page.
               SELECT w.generation,w.name,v.sha256
               FROM wanted w CROSS JOIN LATERAL (
                 SELECT sha256 FROM public.workflow_output_versions v
                 WHERE v.store_id=$1 AND v.run_id=$2
                   AND v.name=w.name AND v.generation=w.generation
                 OFFSET 0
               ) v
             ), basis AS MATERIALIZED (
             SELECT g.generation,g.inputs_json,g.base_generation,g.stage_execution_id,
                    g.agent_execution_id,s.facts->>'stage_id' AS label,a.facts->>'agent_id' AS role,
                    g.idempotency_key,c.manifest_json::JSONB->'outputs' AS outputs
             -- Anchor the joins on the exact generations before hashing or
             -- decoding any manifest. Keep each unique-key lookup parameterized
             -- even if the table grows between ANALYZE and a prepared read.
             FROM (SELECT DISTINCT generation FROM versions) v
             CROSS JOIN LATERAL (
                 SELECT * FROM public.workflow_output_generations
                 WHERE store_id=$1 AND run_id=$2 AND generation=v.generation OFFSET 0
             ) g
             CROSS JOIN LATERAL (
                 SELECT identity,facts FROM public.publication_guards
                 WHERE store_id=g.store_id AND relation='stage_executions'
                   AND identity=g.stage_execution_id OFFSET 0
             ) s
             LEFT JOIN LATERAL (
                 SELECT identity,facts FROM public.publication_guards
                 WHERE store_id=g.store_id AND relation='control_agent_executions'
                   AND identity=g.agent_execution_id OFFSET 0
             ) a ON a.facts->>'id'=a.identity AND a.facts->>'stage_execution_id'=s.identity
             CROSS JOIN LATERAL (
                 SELECT candidate_id,manifest_hash,request_hash FROM public.publication_acceptances
                 WHERE store_id=g.store_id AND run_id=g.run_id AND generation=g.generation OFFSET 0
             ) d
             CROSS JOIN LATERAL (
                 SELECT run_id,state,request_hash,idempotency_key,expected_generation,manifest_hash,manifest_json
                 FROM public.publication_candidates
                 WHERE store_id=g.store_id AND candidate_id=d.candidate_id OFFSET 0
             ) c
             LEFT JOIN LATERAL (
                 SELECT generation,agent_execution_id,terminal FROM public.publication_settlements
                 WHERE store_id=g.store_id AND run_id=g.run_id AND generation=g.generation OFFSET 0
             ) z ON TRUE
             WHERE s.facts->>'id'=s.identity AND s.facts->>'run_id'=g.run_id
               AND d.request_hash=g.request_hash
               AND c.run_id=g.run_id AND c.state='accepted' AND c.request_hash=g.request_hash
               AND c.idempotency_key=g.idempotency_key AND c.expected_generation=g.base_generation
               AND c.manifest_hash=d.manifest_hash AND c.manifest_hash=ENCODE(SHA256(CONVERT_TO(c.manifest_json,'UTF8')),'hex')
               AND c.manifest_json::JSONB->'inputs'=g.inputs_json::JSONB
               AND (g.generation=$5 OR
                    (octet_length(g.inputs_json)::bigint+octet_length(g.idempotency_key)
                     +octet_length(g.stage_execution_id)+coalesce(octet_length(g.agent_execution_id),0)
                     +octet_length(s.facts->>'stage_id')+coalesce(octet_length(a.facts->>'agent_id'),0)
                     <=16384 AND octet_length(c.manifest_json)<=262144))
               AND (z.generation IS NULL OR (
                 z.agent_execution_id=g.agent_execution_id
                 AND z.terminal->'claim'->>'stage_execution_id'=g.stage_execution_id
                 AND z.terminal->'publication'->>'manifest_hash'=c.manifest_hash
                 AND z.terminal->'publication'->>'request_hash'=g.request_hash
                 AND z.terminal->'publication'->'provenance'=COALESCE((
                     SELECT JSONB_AGG(TO_JSONB(p)-'store_id'-'run_id'-'generation' ORDER BY p.name COLLATE \"C\")
                     FROM public.workflow_output_input_provenance p WHERE p.store_id=g.store_id
                       AND p.run_id=g.run_id AND p.generation=g.generation),'[]'::JSONB))))
             SELECT b.generation,b.inputs_json,b.base_generation,b.stage_execution_id,b.agent_execution_id,
                    b.label,b.role,b.idempotency_key,
                    COALESCE((SELECT JSONB_OBJECT_AGG(v.name, JSONB_BUILD_ARRAY(v.sha256,
                        (b.outputs->v.name->>'sha256'=v.sha256) IS TRUE))
                      FROM versions v WHERE v.generation=b.generation),'{}'::JSONB)
             FROM basis b")
            .bind(self.store).bind(source.run_id.to_string()).bind(names).bind(generations)
            .bind(source.producing_generation).fetch_all(&mut *self.conn).await?;
        // Oversized speculative rows miss the batch and get their own
        // uncapped lookup on reaching the head. Only consume integrity at
        // that point, in the same order as the policy and hash checks.
        self.generation_batch = Some(GenerationBatch { run: source.run_id, rows });
        let Some((row, intact)) = self.generation_batch.as_ref().and_then(|b| b.lookup(source)) else {
            return Ok(None);
        };
        self.storage_integrity &= intact;
        Ok(Some(row))
    }

    pub(super) async fn input(
        &mut self,
        run: RunId,
        generation: i64,
        name: &str,
    ) -> Result<Option<Input>> {
        if let Some(input)=self.inputs.as_ref().and_then(|m|m.get_input(run,generation,name)) {
            return Ok(Some(input));
        }
        let raw:Option<Input>=sqlx::query_as(
            "SELECT kind,source_generation,source_sha256,basis_json FROM public.workflow_output_input_provenance
             WHERE store_id=$1 AND run_id=$2 AND generation=$3 AND name=$4")
            .bind(self.store).bind(run.to_string()).bind(generation).bind(name)
            .fetch_optional(&mut *self.conn).await?;
        if let (Some(input),Some(metadata))=(&raw,&mut self.inputs) {
            metadata.keep_input(run,generation,name,input);
        }
        Ok(raw)
    }

    pub(super) async fn has_previous(&mut self, run: RunId, name: &str, base: i64) -> Result<bool> {
        Ok(sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM public.workflow_output_versions
             WHERE store_id=$1 AND run_id=$2 AND name=$3 AND generation<=$4)",
        )
        .bind(self.store)
        .bind(run.to_string())
        .bind(name)
        .bind(base)
        .fetch_one(&mut *self.conn)
        .await?)
    }

    pub(super) async fn previous(
        &mut self,
        run: RunId,
        name: &str,
        base: i64,
    ) -> Result<Option<(i64, String)>> {
        Ok(sqlx::query_as(
            "SELECT v.generation,v.sha256 FROM public.workflow_output_versions v
             WHERE v.store_id=$1 AND v.run_id=$2 AND v.name=$3 AND v.generation<=$4
             AND NOT EXISTS(SELECT 1 FROM public.workflow_output_absences a
                WHERE a.store_id=v.store_id AND a.run_id=v.run_id AND a.name=v.name
                  AND a.generation>v.generation AND a.generation<=$4)
             ORDER BY v.generation DESC LIMIT 1",
        )
        .bind(self.store)
        .bind(run.to_string())
        .bind(name)
        .bind(base)
        .fetch_optional(&mut *self.conn)
        .await?)
    }

    pub(super) async fn producer(
        &mut self,
        source: &SourceReference,
        stage: &str,
        producer: &str,
        role: &str,
    ) -> Result<Vec<SourceProvenance>> {
        // Match the exact execution after using its expression index. A malformed
        // recipient anywhere in this run makes the producer frontier ambiguous.
        let (count,bytes,rows):(i64,i64,Option<String>) = sqlx::query_as(
            "WITH reached AS (
             SELECT (a.facts->>'admission_order')::BIGINT AS ordinal,CASE WHEN a.facts->>'admission_id'=a.identity
                     THEN a.facts->>'recipient_json' END AS recipient,a.facts->>'sources_json' AS sources
             FROM public.publication_guards a
             WHERE a.store_id=$1 AND a.relation='control_review_source_release_admissions' AND a.facts->>'run_id'=$2
             AND MD5(CASE WHEN a.facts->>'recipient_shape_valid'='1'
                      THEN (a.facts->>'recipient_json')::JSONB->>'agent_execution_id' END)=MD5($3)
             AND (a.facts->>'recipient_json')::JSONB->>'kind'='agent'
             AND (a.facts->>'recipient_json')::JSONB->>'agent_execution_id'=$3
             AND (a.facts->>'recipient_json')::JSONB->>'stage_execution_id'=$4
             LIMIT 1025
            ), summary AS (
             SELECT COUNT(*) AS n,COALESCE(SUM(OCTET_LENGTH(recipient)+OCTET_LENGTH(sources)),0) AS bytes
             FROM reached
            )
            SELECT n,bytes,(SELECT JSON_AGG(JSON_BUILD_ARRAY(recipient,sources) ORDER BY ordinal)::TEXT FROM reached)
            FROM summary WHERE n<=1024 AND bytes<=$5+n*160
             AND NOT EXISTS(SELECT 1 FROM public.publication_guards a WHERE a.store_id=$1
                AND a.relation='control_review_source_release_admissions' AND a.facts->>'run_id'=$2
                AND (a.facts->>'recipient_shape_valid') IS DISTINCT FROM '1')")
            .bind(self.store).bind(source.run_id.to_string()).bind(producer).bind(stage)
            .bind(MAX_EXPLICIT_BYTES).fetch_optional(&mut *self.conn).await?.ok_or(AccessError::NotFound)?;
        let rows: Vec<(String, String)> = serde_json::from_str(rows.as_deref().unwrap_or("[]"))?;
        ensure!(rows.len() == count as usize, AccessError::NotFound);
        admitted_sources(
            ProducerProof::Postgres(role),
            source.run_id,
            stage,
            producer,
            source.producing_generation,
            &rows,
            bytes,
        )
        .await
    }

    pub(super) async fn mission(&mut self, run: RunId) -> Result<mission::Contract> {
        let (workflow,catalog,workflow_hash,catalog_hash,protected) = sqlx::query_as(
            "SELECT s.facts->>'workflow_snapshot_json',s.facts->>'catalog_snapshot_json',
                    s.facts->>'workflow_snapshot_hash',s.facts->>'catalog_snapshot_hash',
                    $3 OR EXISTS (SELECT 1 FROM public.publication_guards p
                     WHERE p.store_id=s.store_id AND p.relation IN
                       ('control_review_item_revisions','control_review_scope_plans','control_review_context_snapshots')
                       AND p.facts->>'run_id'=s.identity)
             FROM public.publication_guards s JOIN public.publication_guards r
             ON r.store_id=s.store_id AND r.relation='runs' AND r.identity=s.identity
               AND r.facts->'workflow_snapshot_hash'=s.facts->'workflow_snapshot_hash'
               AND r.facts->'catalog_snapshot_hash'=s.facts->'catalog_snapshot_hash'
             WHERE s.store_id=$1 AND s.relation='control_run_snapshots' AND s.identity=$2
               AND s.facts->>'id'=s.identity")
            .bind(self.store).bind(run.to_string()).bind(self.configured)
            .fetch_optional(&mut *self.conn).await?.ok_or(AccessError::NotFound)?;
        mission::Contract::from_snapshot(
            run,
            self.idea.clone(),
            workflow,
            catalog,
            workflow_hash,
            catalog_hash,
            protected,
        )
    }
}

/// Resolve metadata on the committed owner prefix only. An uncommitted queue
/// edit carries no authority to read content. The separate recipient check
/// requires a fully confirmed prefix before any text is loaded or delivered.
pub(super) async fn workflow_reference(
    pool: &PgPool,
    store: &Store,
    run: RunId,
    name: &str,
    at: i64,
) -> Result<SourceReference> {
    let _guard = session_store::publication_read(pool)
        .await
        .ok_or(StorageError::Unavailable)?;
    native::require_known(store).map_err(|_| StorageError::Unavailable)?;
    let frontier = store.execution_confirmed();
    let row:Option<(i64,String)> = review_storage::bounded(sqlx::query_as(
        "WITH target AS (
           SELECT MAX(v.generation) AS target_generation
             FROM public.workflow_output_versions v
            WHERE v.store_id=$1 AND v.run_id=$2 AND v.name=$3 AND v.generation<=$4
         )
         SELECT v.generation,v.sha256 FROM target t
         JOIN public.workflow_output_versions v ON v.store_id=$1 AND v.run_id=$2 AND v.name=$3
            AND v.generation=t.target_generation
         JOIN public.workflow_output_generations g USING(store_id,run_id,generation)
         JOIN public.session_stores s USING(store_id)
         JOIN public.execution_frontiers f USING(store_id)
         JOIN public.publication_acceptances d ON d.store_id=g.store_id AND d.run_id=g.run_id
            AND d.generation=g.generation AND d.request_hash=g.request_hash
         JOIN public.publication_candidates c ON c.store_id=d.store_id AND c.candidate_id=d.candidate_id
            AND c.run_id=g.run_id AND c.state='accepted' AND c.request_hash=g.request_hash
            AND c.manifest_hash=d.manifest_hash AND c.manifest_hash=ENCODE(SHA256(CONVERT_TO(c.manifest_json,'UTF8')),'hex')
            AND c.manifest_json::JSONB->'outputs'->v.name->>'sha256'=v.sha256
         WHERE s.import_sha256=$5 AND f.applied_seq=$6 AND CURRENT_SETTING('synchronous_commit')='on'
           AND EXISTS(SELECT 1 FROM public.workflow_output_generations head
                     WHERE head.store_id=$1 AND head.run_id=$2 AND head.generation=$4)
           AND NOT EXISTS(SELECT 1 FROM public.workflow_output_absences a
                     WHERE a.store_id=$1 AND a.run_id=$2 AND a.name=$3
                       AND a.generation>v.generation AND a.generation<=$4)
           AND NOT EXISTS(SELECT 1 FROM public.publication_guards q
                     WHERE q.store_id=$1 AND q.relation='review_source_quarantine')
           AND NOT EXISTS(SELECT 1 FROM public.publication_settlements z
                     WHERE z.store_id=$1 AND z.run_id=$2 AND z.generation>v.generation AND z.generation<=$4
                       AND (z.terminal->'publication'->'published_names' ? $3
                         OR z.terminal->'publication'->'absences' ? $3))")
        .bind(&store.id).bind(run.to_string()).bind(name).bind(at).bind(&store.digest).bind(frontier)
        .fetch_optional(&store.pg)).await?;
    native::require_known(store).map_err(|_| StorageError::Unavailable)?;
    ensure!(
        frontier == store.execution_confirmed(),
        AccessError::StaleAuthorization
    );
    let (producing_generation, source_sha256) = row.ok_or(AccessError::NotFound)?;
    Ok(SourceReference {
        run_id: run,
        name: name.into(),
        producing_generation,
        source_sha256,
    })
}

impl PostgresGraph<'_> {
    pub(super) async fn legacy_allowed(&mut self, run: RunId) -> Result<bool> {
        if self.configured {
            return Ok(false);
        }
        let snapshot:Option<String>=sqlx::query_scalar(
            "SELECT facts->>'workflow_snapshot_json' FROM public.publication_guards
             WHERE store_id=$1 AND relation='control_run_snapshots' AND identity=$2 AND facts->>'id'=identity")
            .bind(self.store).bind(run.to_string()).fetch_optional(&mut *self.conn).await?
            .ok_or(AccessError::NotFound)?;
        Ok(unversioned_workflow(snapshot.as_deref()))
    }

    pub(super) async fn artifact(
        &mut self,
        run: RunId,
        id: &str,
    ) -> Result<Option<(String, Option<String>)>> {
        Ok(sqlx::query_as(
            "SELECT facts->>'name',facts->>'checksum_sha256' FROM public.publication_guards
             WHERE store_id=$1 AND relation='control_artifacts' AND identity=$2
               AND facts->>'id'=identity AND facts->>'run_id'=$3",
        )
        .bind(self.store)
        .bind(id)
        .bind(run.to_string())
        .fetch_optional(&mut *self.conn)
        .await?)
    }

    pub(super) async fn file_mirrors(
        &mut self,
        run: RunId,
        id: &str,
        name: &str,
    ) -> Result<Vec<(i64, String)>> {
        // Distinguish an authentic legacy file without a mirror from an
        // absent generation. A source may be bound to at most one mirror.
        let rows: Vec<(Option<i64>,Option<String>)>=sqlx::query_as(
            "SELECT v.generation,v.sha256 FROM public.publication_guards c
             JOIN public.publication_guards a ON a.store_id=c.store_id AND a.relation='control_artifacts'
               AND a.identity=c.facts->>'artifact_id' AND a.facts->>'id'=a.identity
               AND a.facts->>'run_id'=$2 AND a.facts->>'name'=$4
             LEFT JOIN LATERAL (
                SELECT o.generation,o.sha256 FROM public.workflow_output_versions o
                JOIN public.workflow_output_generations g USING(store_id,run_id,generation)
                WHERE o.store_id=c.store_id AND o.run_id=$2 AND o.name=$4
                 AND c.facts->>'source_generation_verified'='1'
                 AND g.stage_execution_id=c.facts->>'source_stage_execution_id'
                 AND g.agent_execution_id IS NOT DISTINCT FROM (c.facts->>'source_agent_execution_id')
                ORDER BY o.generation DESC LIMIT 2
             ) v ON TRUE
             WHERE c.store_id=$1 AND c.relation='control_artifact_contract_generations'
               AND c.identity=$3 AND c.facts->>'generation_id'=c.identity AND c.facts->>'run_id'=$2")
            .bind(self.store).bind(run.to_string()).bind(id).bind(name)
            .fetch_all(&mut *self.conn).await?;
        ensure!(!rows.is_empty(), AccessError::NotFound);
        Ok(rows
            .into_iter()
            .filter_map(|(generation, hash)| generation.zip(hash))
            .collect())
    }
}

/// Metadata only. File selection and legacy eligibility observe the same
/// policy as the candidate mirror. Content still requires fresh admission.
pub(super) async fn preview(
    store: &Store,
    run: RunId,
    artifact: Option<(&str, &str)>,
) -> Result<(bool, Option<String>)> {
    let _admission = store.publication_read().await;
    tokio::time::timeout(review_storage::REMOTE_DEADLINE,async {
        native::require_confirmed(store).map_err(|_|StorageError::Unavailable)?;
        let frontier=store.execution_confirmed();
        let mut tx=store.pg.begin().await?;
        sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ, READ ONLY").execute(&mut *tx).await?;
        store.lock_pg(&mut tx).await.map_err(|_|StorageError::Unavailable)?;
        let (idea,_,rules)=bound_policy(&mut tx,store,frontier,&run.to_string()).await?;
        let mut pg=PostgresGraph {conn:&mut tx,store:&store.id,idea,configured:rules.is_some(),storage_integrity:true,generation_batch:None,inputs:None};
        let legacy=pg.legacy_allowed(run).await?;
        let mut generation=None;
        if let Some((id,name))=artifact {
            ensure!(pg.artifact(run,id).await?.is_some_and(|(n,_)|n==name),AccessError::NotFound);
            generation=sqlx::query_scalar::<_,String>(
                "SELECT identity FROM public.publication_guards WHERE store_id=$1
                  AND relation='control_artifact_contract_generations' AND facts->>'run_id'=$2
                  AND facts->>'artifact_id'=$3 AND facts->>'generation_id'=identity
                  ORDER BY (facts->>'created_at') COLLATE \"C\" DESC,identity COLLATE \"C\" DESC LIMIT 1")
                .bind(&store.id).bind(run.to_string()).bind(id).fetch_optional(&mut *pg.conn).await?;
            if let Some(ref generation_id)=generation {
                if legacy {
                    match pg.file_mirrors(run,generation_id,name).await?.len() {
                        0=>generation=None,
                        1=>{},
                        _=>return Err(AccessError::NotFound.into()),
                    }
                }
            }
        }
        native::require_confirmed(store).map_err(|_|StorageError::Unavailable)?;
        ensure!(frontier==store.execution_confirmed(),AccessError::StaleAuthorization);
        tx.commit().await?;
        Ok::<_,anyhow::Error>((legacy,generation))
    }).await.map_err(|_|StorageError::Unavailable)?.map_err(|error| {
        if error.is::<sqlx::Error>() { StorageError::Unavailable.into() } else { error }
    })
}
