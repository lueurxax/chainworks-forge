//! Recipient-bound source permissions and serialized P113 delivery admission.
//! An absent rule inherits the caller's run access; a configured denial never
//! inherits the assembling operator's privileges.
use anyhow::Result;
use domain::{ids::RunId, review_context::SourceReference};
use serde::{Deserialize, Serialize};
use sqlx::{PgConnection, PgPool};
use std::borrow::Cow;

use crate::{
    write_class::WriteLane,
    writer::{begin_registered_immediate_transaction, class_a_operation},
};

pub mod ideas;
mod mission;
mod local_generation;
pub(crate) mod principal_release;
pub(crate) mod policy_postgres;
pub(crate) mod search_postgres;
pub(crate) use search_postgres::{authorize_postgres, search_graph};
use search_postgres::GraphReader;
mod owner;
mod quarantine;
pub use quarantine::{store_quarantined, UNCONFINED_PROVIDER_SOURCE_CONFLICT};
pub(crate) use quarantine::require_source_production;
mod system_delivery;
mod workspace;
mod writer_metadata;
use writer_metadata::{ProducerSnapshot, Reader};
pub use workspace::require_protected_run_admission_tx;
pub use system_delivery::record_system_delivery_sources_tx;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Recipient {
    Principal {
        run_id: RunId,
        principal_id: String,
    },
    Agent {
        run_id: RunId,
        stage_execution_id: String,
        role_id: String,
        agent_execution_id: String,
    },
}

impl Recipient {
    pub fn run_id(&self) -> RunId {
        match self {
            Self::Principal { run_id, .. } | Self::Agent { run_id, .. } => *run_id,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PolicyRule {
    pub recipient: Recipient,
    pub source_name: String,
    pub allowed: bool,
}

impl PolicyRule {
    fn denies_recipient(&self, recipient: &Recipient) -> bool {
        !self.allowed && self.recipient == *recipient
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SourceProvenance {
    /// The initial Idea remains the same policy subject across edits. Exact
    /// output and receipt hashes still identify the immutable published bytes.
    IdeaSeed {
        run_id: RunId,
        idea_id: domain::ids::IdeaId,
    },
    WorkflowOutput {
        source: SourceReference,
    },
    FileGeneration {
        run_id: RunId,
        name: String,
        generation_id: String,
        source_sha256: String,
    },
    /// Only generic legacy metadata/payload routes may request this. Its
    /// eligibility is checked again inside the serialized release boundary.
    LegacyArtifact {
        run_id: RunId,
        artifact_id: String,
        name: String,
        source_sha256: Option<String>,
    },
}

impl SourceProvenance {
    fn run_id(&self) -> RunId {
        match self {
            Self::WorkflowOutput { source } => source.run_id,
            Self::IdeaSeed { run_id, .. } | Self::FileGeneration { run_id, .. } | Self::LegacyArtifact { run_id, .. } => *run_id,
        }
    }
    fn name(&self) -> &str {
        match self {
            Self::WorkflowOutput { source } => &source.name,
            Self::IdeaSeed { .. } => "input.idea",
            Self::FileGeneration { name, .. } | Self::LegacyArtifact { name, .. } => name,
        }
    }
}

impl From<SourceReference> for SourceProvenance {
    fn from(source: SourceReference) -> Self {
        Self::WorkflowOutput { source }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthorizationReceipt {
    pub recipient: Recipient,
    pub policy_version: i64,
    pub sources: Vec<SourceProvenance>,
}

#[derive(Debug, thiserror::Error)]
pub enum AccessError {
    #[error("not_found")]
    NotFound,
    #[error("unconfined_provider_source_conflict")]
    UnconfinedProviderConflict,
    #[error("policy_conflict")]
    PolicyConflict,
    #[error("invalid_policy")]
    InvalidPolicy,
    #[error("stale_authorization")]
    StaleAuthorization,
    #[error("integrity_mismatch")]
    IntegrityMismatch,
}

/// Names the infrastructure failure that ended an access check before it could
/// decide. `None` is a denial, or an error nobody recognized: both stay closed
/// and are reported as a denial. The class is fixed and names no source.
pub fn unfinished_check(error: &anyhow::Error) -> Option<&'static str> {
    use crate::{review_storage, writer};
    if error.is::<AccessError>() {
        return None;
    }
    if let Some(storage) = error.downcast_ref::<review_storage::StorageError>() {
        return storage.retryable().then(|| storage.code());
    }
    if let Some(driver) = error.downcast_ref::<sqlx::Error>() {
        return review_storage::unanswered(driver).then(|| review_storage::failure_class(driver));
    }
    if error.is::<writer::QueuedTransactionDeadline>()
        || error.is::<tokio::time::error::Elapsed>()
    {
        return Some("deadline");
    }
    error
        .is::<writer::QueuedTransactionAborted>()
        .then_some("writer_aborted")
}

async fn validate_recipient(conn: &mut PgConnection, recipient: &Recipient) -> Result<()> {
    let exists: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM runs WHERE id=$1)")
        .bind(recipient.run_id().to_string())
        .fetch_one(&mut *conn)
        .await?;
    if !exists {
        return Err(AccessError::NotFound.into());
    }
    match recipient {
        Recipient::Principal { principal_id, .. } if principal_id.is_empty() => {
            return Err(AccessError::NotFound.into())
        }
        Recipient::Agent {
            run_id,
            stage_execution_id,
            role_id,
            agent_execution_id,
        } => {
            let bound: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM agent_executions a JOIN stage_executions s ON s.id=a.stage_execution_id WHERE a.id=$1 AND s.id=$2 AND s.run_id=$3 AND a.agent_id=$4)")
                .bind(agent_execution_id).bind(stage_execution_id).bind(run_id.to_string()).bind(role_id)
                .fetch_one(&mut *conn).await?;
            if !bound || role_id.is_empty() {
                return Err(AccessError::NotFound.into());
            }
        }
        _ => {}
    }
    Ok(())
}

async fn policy(conn: &mut PgConnection, run_id: RunId) -> Result<(i64, Vec<PolicyRule>)> {
    let row: Option<(i64, String)> = sqlx::query_as(
        "SELECT version,rules_json FROM review_source_access_policies WHERE run_id=$1",
    )
    .bind(run_id.to_string())
    .fetch_optional(conn)
    .await?;
    match row {
        Some((version, rules)) => Ok((version, serde_json::from_str(&rules)?)),
        None => Ok((0, vec![])),
    }
}

/// Carry revocations only along the same durable execution intent. A retry
/// cannot gain rights through new IDs; independently scheduled stages/iterations
/// retain their own recipient policy. An explicit grant can authorize a retry.
async fn recipient_policy(
    conn: &mut PgConnection,
    recipient: &Recipient,
) -> Result<(i64, Vec<PolicyRule>)> {
    let (version, mut rules) = policy(conn, recipient.run_id()).await?;
    let grants = rules.clone();
    let Recipient::Agent {
        run_id,
        stage_execution_id,
        role_id,
        agent_execution_id,
    } = recipient
    else {
        return Ok((version, rules));
    };
    for rule in &mut rules {
        if rule.allowed
            || rule.recipient == *recipient
            || grants.iter().any(|grant| {
                grant.allowed
                    && grant.recipient == *recipient
                    && grant.source_name == rule.source_name
            })
        {
            continue;
        }
        let Recipient::Agent {
            run_id: old_run,
            stage_execution_id: old_stage,
            role_id: old_role,
            agent_execution_id: old_agent,
        } = &rule.recipient
        else {
            continue;
        };
        if old_run != run_id || old_role != role_id {
            continue;
        }
        let continuation: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM agent_executions old JOIN stage_executions os ON os.id=old.stage_execution_id JOIN agent_executions new ON new.id=$1 JOIN stage_executions ns ON ns.id=new.stage_execution_id
             WHERE old.id=$2 AND os.id=$3 AND ns.id=$4 AND os.run_id=$5 AND ns.run_id=$5 AND old.agent_id=$6 AND new.agent_id=$6
             AND os.stage_id=ns.stage_id AND os.iteration=ns.iteration AND
             ((os.id=ns.id AND old.status IN ('failed','cancelled','interrupted','abandoned','superseded')) OR
              (ns.attempt_number>os.attempt_number AND EXISTS(SELECT 1 FROM retry_stage_execution_authorities a WHERE a.run_id=$5 AND a.target_stage_execution_id=ns.id))))")
            .bind(agent_execution_id).bind(old_agent).bind(old_stage).bind(stage_execution_id).bind(run_id.to_string()).bind(role_id)
            .fetch_one(&mut *conn).await?;
        if continuation {
            rule.recipient = recipient.clone();
        }
    }
    Ok((version, rules))
}

pub(crate) fn validate_policy_rules(run_id: RunId, rules: &[PolicyRule]) -> Result<()> {
    let mut keys = std::collections::BTreeSet::new();
    for rule in rules {
        if rule.recipient.run_id() != run_id
            || rule.source_name.is_empty()
            || !keys.insert((
                serde_json::to_string(&rule.recipient)?,
                rule.source_name.clone(),
            ))
        {
            return Err(AccessError::InvalidPolicy.into());
        }
    }
    Ok(())
}

/// Replace the complete operator-configured policy using compare-and-set.
/// A denied source remains denied across every producer generation.
pub async fn configure(
    pool: &PgPool,
    run_id: RunId,
    expected_version: i64,
    rules: &[PolicyRule],
) -> Result<i64> {
    validate_policy_rules(run_id, rules)?;
    if let Some(store) = crate::session_store::get(pool) {
        return crate::session_store::authority::native::policy::configure(
            pool, &store, run_id, expected_version, rules,
        ).await;
    }
    anyhow::ensure!(!crate::session_store::bound(pool).await?, "policy_owner_unavailable");
    let mut tx = begin_registered_immediate_transaction(
        pool,
        class_a_operation(
            "review_source_access.configure",
            WriteLane::OperatorCommand,
            run_id.to_string(),
        ),
        "review_source_access.configure",
    )
    .await?;
    let exists: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM runs WHERE id=$1)")
        .bind(run_id.to_string())
        .fetch_one(&mut **tx)
        .await?;
    if !exists {
        return Err(AccessError::NotFound.into());
    }
    let (version, current_rules) = policy(&mut tx, run_id).await?;
    if expected_version.checked_add(1) == Some(version) && current_rules == rules {
        let origin = owner::capture(&mut tx, run_id).await?;
        tx.rollback().await?;
        owner::verify(pool, &[origin]).await?;
        return Ok(version);
    }
    if version != expected_version {
        return Err(AccessError::PolicyConflict.into());
    }
    require_protected_run_admission_tx(&mut tx, run_id).await?;
    if workspace::policy_conflicts_with_exposure(&mut tx, run_id, rules).await? {
        return Err(AccessError::UnconfinedProviderConflict.into());
    }
    let next = version.checked_add(1).ok_or(AccessError::InvalidPolicy)?;
    sqlx::query("WITH proposed AS MATERIALIZED (
    SELECT ($1)::text AS run_id, ($2)::bigint AS version, ($3)::text AS rules_json, ($4)::text AS updated_at
), changed AS (
    UPDATE review_source_access_policies SET version=excluded.version, rules_json=excluded.rules_json, updated_at=excluded.updated_at
    FROM proposed excluded WHERE (review_source_access_policies.run_id=excluded.run_id) RETURNING 1
), added AS (
    INSERT INTO review_source_access_policies (run_id,version,rules_json,updated_at)
    SELECT excluded.run_id,excluded.version,excluded.rules_json,excluded.updated_at FROM proposed excluded
    WHERE NOT EXISTS (SELECT 1 FROM review_source_access_policies WHERE (review_source_access_policies.run_id=excluded.run_id)) RETURNING 1
)
SELECT * FROM changed UNION ALL SELECT * FROM added")
        .bind(run_id.to_string()).bind(next).bind(serde_json::to_string(rules)?)
        .bind(chrono::Utc::now().to_rfc3339()).execute(&mut **tx).await?;
    tx.commit().await?;
    Ok(next)
}

/// Fresh final-release validation scoped to one registered writer call.
pub(crate) async fn authorize_sources_queued(
    tx: &mut crate::writer::QueuedTransaction,
    recipient: &Recipient,
    sources: &[SourceProvenance],
) -> Result<AuthorizationReceipt> {
    authorize_sources_read(&mut Reader::queued(tx), recipient, sources).await
}

pub async fn authorize_sources_conn(
    conn: &mut PgConnection,
    recipient: &Recipient,
    sources: &[SourceProvenance],
) -> Result<AuthorizationReceipt> {
    authorize_sources_read(&mut Reader::direct(conn), recipient, sources).await
}

async fn authorize_sources_read(
    reader: &mut Reader<'_>,
    recipient: &Recipient,
    sources: &[SourceProvenance],
) -> Result<AuthorizationReceipt> {
    authorize_with_mirrors(reader, recipient, sources, &mut Vec::new()).await
}

async fn authorize_with_mirrors(
    reader: &mut Reader<'_>,
    recipient: &Recipient,
    sources: &[SourceProvenance],
    mirrors: &mut Vec<SourceReference>,
) -> Result<AuthorizationReceipt> {
    validate_recipient(reader.connection(), recipient).await?;
    let (version, rules) = recipient_policy(reader.connection(), recipient).await?;
    walk_graph(&mut GraphReader::Local(reader), recipient, sources, mirrors, version, &rules).await
}

// Both execution readers must enforce the same graph, in the same order. In
// particular never return a hash mismatch before checking denied descendants.
async fn walk_graph(
    reader: &mut GraphReader<'_, '_>,
    recipient: &Recipient,
    sources: &[SourceProvenance],
    mirrors: &mut Vec<SourceReference>,
    version: i64,
    rules: &[PolicyRule],
) -> Result<AuthorizationReceipt> {
    walk_graph_inner(reader, recipient, sources, mirrors, version, rules, None).await
}

// The keys include the run, generation, name and complete hash. Only
// PageSources owns this map, scoped to one recipient and PostgreSQL
// repeatable-read transaction. Never cache a policy decision or a receipt.
#[derive(Default)]
struct PageEdges {
    rows:
        std::collections::HashMap<SourceProvenance, (Vec<SourceProvenance>, Vec<SourceReference>)>,
    bytes: usize,
    #[cfg(test)]
    hits: usize,
}

impl PageEdges {
    fn lookup(
        &mut self,
        source: &SourceProvenance,
        mirrors: &mut Vec<SourceReference>,
    ) -> Option<Vec<SourceProvenance>> {
        let (edges, extra) = self.rows.get(source)?;
        #[cfg(test)]
        {
            self.hits += 1;
        }
        mirrors.extend_from_slice(extra);
        Some(edges.clone())
    }

    fn remember(
        &mut self,
        source: &SourceProvenance,
        deps: &[SourceProvenance],
        mirrors: &[SourceReference],
    ) {
        use crate::review_storage::accepted_list::{MAX_CACHED_SOURCES, MAX_CACHED_SOURCE_BYTES};
        if self.rows.len() >= MAX_CACHED_SOURCES || deps.len() > MAX_CACHED_SOURCES {
            return;
        }
        let mut bytes = std::mem::size_of::<SourceProvenance>()
            .saturating_mul(1 + deps.len())
            .saturating_add(std::mem::size_of_val(mirrors));
        for node in std::iter::once(source).chain(deps) {
            let strings = match node {
                SourceProvenance::IdeaSeed { .. } => 0,
                SourceProvenance::WorkflowOutput { source } => {
                    source.name.len() + source.source_sha256.len()
                }
                SourceProvenance::FileGeneration {
                    name,
                    generation_id,
                    source_sha256,
                    ..
                } => name.len() + generation_id.len() + source_sha256.len(),
                SourceProvenance::LegacyArtifact {
                    artifact_id,
                    name,
                    source_sha256,
                    ..
                } => artifact_id.len() + name.len() + source_sha256.as_ref().map_or(0, String::len),
            };
            bytes = bytes.saturating_add(strings);
        }
        for item in mirrors {
            bytes = bytes.saturating_add(item.name.len() + item.source_sha256.len());
        }
        if self.bytes.saturating_add(bytes) > MAX_CACHED_SOURCE_BYTES {
            return;
        }
        self.bytes += bytes;
        self.rows
            .insert(source.clone(), (deps.to_vec(), mirrors.to_vec()));
    }
}

async fn walk_graph_inner(
    reader: &mut GraphReader<'_, '_>,
    recipient: &Recipient,
    sources: &[SourceProvenance],
    mirrors: &mut Vec<SourceReference>,
    version: i64,
    rules: &[PolicyRule],
    mut page: Option<&mut PageEdges>,
) -> Result<AuthorizationReceipt> {
    let mut expanded = sources.to_vec();
    let mut seen: std::collections::HashSet<_> = sources.iter().cloned().collect();
    let mut integrity_matches = true;
    let mut index = 0;
    let mut mission = None;
    let mut local_batch = None;
    let agent = matches!(recipient, Recipient::Agent { .. });
    let mut bound = 1024
        + usize::from(
            agent
                && sources
                    .iter()
                    .any(|source| matches!(source, SourceProvenance::IdeaSeed { .. })),
        );
    if !agent && sources.len() > 1024 {
        // Principal receipts may contain a larger genuine graph. Repeated
        // roots cannot inflate that allowance, including hash/name aliases of
        // the same durable row. Keep the original worklist for error ordering.
        #[derive(PartialEq, Eq, Hash)]
        enum Identity<'a> {
            Idea(RunId, &'a domain::ids::IdeaId),
            Workflow(RunId, &'a str, i64),
            File(RunId, &'a str),
            Legacy(RunId, &'a str),
        }
        let identities: std::collections::HashSet<_> = sources
            .iter()
            .map(|source| match source {
                SourceProvenance::IdeaSeed { run_id, idea_id } => Identity::Idea(*run_id, idea_id),
                SourceProvenance::WorkflowOutput { source } => {
                    Identity::Workflow(source.run_id, &source.name, source.producing_generation)
                }
                SourceProvenance::FileGeneration {
                    run_id,
                    generation_id,
                    ..
                } => Identity::File(*run_id, generation_id),
                SourceProvenance::LegacyArtifact {
                    run_id,
                    artifact_id,
                    ..
                } => Identity::Legacy(*run_id, artifact_id),
            })
            .collect();
        if identities.len() != sources.len() {
            return Err(AccessError::NotFound.into());
        }
    }
    while index < expanded.len() {
        // Every principal node below must prove its exact durable identity;
        // immutable dependencies and `seen` bound work to the reachable graph.
        if agent && expanded.len() > bound {
            return Err(AccessError::NotFound.into());
        }
        let source = expanded[index].clone();
        if source.run_id() != recipient.run_id()
            || source.name().is_empty()
            || rules.iter().any(|r| {
                r.denies_recipient(recipient)
                    && (r.source_name == source.name()
                        || (matches!(source, SourceProvenance::IdeaSeed { .. })
                            && r.source_name == "idea"))
            })
        {
            return Err(AccessError::NotFound.into());
        }
        // Only immutable engine-owned generation metadata is provenance.
        // Content supplied by a wrapper never declares its own authority.
        // Repeat the full traversal and all recipient checks in the original
        // order. In a single page snapshot only the immutable edges can be
        // reused. In particular a changed hash must still visit descendants.
        let (dependencies, matches) = if let Some(deps) = page
            .as_deref_mut()
            .and_then(|cache| cache.lookup(&source, mirrors))
        {
            (deps, true)
        } else {
            let start = mirrors.len();
            let result =
                source_dependencies(reader, &source, &expanded[index + 1..], rules, recipient,
                                    &mut mission, mirrors, &mut local_batch)
                    .await?;
            if result.1 && matches!(reader,GraphReader::Postgres(pg) if pg.storage_integrity) {
                if let Some(cache) = page.as_deref_mut() {
                    cache.remember(&source, &result.0, &mirrors[start..]);
                }
            }
            result
        };
        integrity_matches &= matches;
        for dependency in dependencies {
            if seen.insert(dependency.clone()) {
                // The one bound seed is an implicit identity outside the agent's
                // budget of 1,024 explicitly accepted source records.
                if agent && matches!(dependency, SourceProvenance::IdeaSeed { .. }) {
                    bound = 1025;
                }
                expanded.push(dependency);
            }
        }
        index += 1;
    }
    // Error details are available only after the whole original-source graph
    // is authorized. A forged wrapper hash cannot probe a denied descendant.
    if matches!(reader, GraphReader::Postgres(pg) if !pg.storage_integrity) {
        return Err(crate::review_storage::StorageError::Integrity.into());
    }
    if !integrity_matches {
        return Err(AccessError::IntegrityMismatch.into());
    }
    Ok(AuthorizationReceipt {
        recipient: recipient.clone(),
        policy_version: version,
        sources: expanded,
    })
}

async fn source_dependencies(
    reader: &mut GraphReader<'_, '_>,
    provenance: &SourceProvenance,
    pending: &[SourceProvenance],
    rules: &[PolicyRule],
    recipient: &Recipient,
    mission: &mut Option<mission::Contract>,
    resolved_mirrors: &mut Vec<SourceReference>,
    local_batch: &mut Option<local_generation::Batch>,
) -> Result<(Vec<SourceProvenance>, bool)> {
    let mut integrity_matches = true;
    let source = match provenance {
        SourceProvenance::IdeaSeed {run_id, idea_id} => {
            let bound: bool = match reader {
                GraphReader::Postgres(pg) => pg.idea == idea_id.to_string(),
                GraphReader::Local(reader) => sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM runs r JOIN ideas i ON i.id=r.idea_id WHERE r.id=$1 AND i.id=$2)")
                    .bind(run_id.to_string()).bind(idea_id.to_string()).fetch_one(reader.connection()).await?,
            };
            if !bound { return Err(AccessError::NotFound.into()); }
            return Ok((vec![], true));
        }
        SourceProvenance::LegacyArtifact {
            run_id,
            artifact_id,
            name,
            source_sha256,
        } => {
            if !reader.legacy_allowed(*run_id).await? {
                return Err(AccessError::NotFound.into());
            }
            let actual: Option<(String, Option<String>)> = match reader {
                GraphReader::Postgres(pg) => pg.artifact(*run_id,artifact_id).await?,
                GraphReader::Local(reader) => sqlx::query_as(
                    "SELECT name,checksum_sha256 FROM artifacts WHERE id=$1 AND run_id=$2",
                ).bind(artifact_id).bind(run_id.to_string()).fetch_optional(reader.connection()).await?,
            };
            if actual.as_ref() != Some(&(name.clone(), source_sha256.clone())) {
                return Err(AccessError::NotFound.into());
            }
            return Ok((vec![], true));
        }
        SourceProvenance::WorkflowOutput { source } => source.clone(),
        SourceProvenance::FileGeneration {
            run_id,
            name,
            generation_id,
            source_sha256,
        } => {
            // Bind via the verified original producer, never a caller-provided
            // wrapper's embedded source declarations.
            let mirrors = match reader {
                GraphReader::Postgres(pg) => pg.file_mirrors(*run_id,generation_id,name).await?,
                GraphReader::Local(reader) => {
                    let exists: bool = sqlx::query_scalar(
                        "SELECT EXISTS(SELECT 1 FROM artifact_contract_generations c
                         JOIN artifacts a ON a.id=c.artifact_id AND a.run_id=c.run_id
                         WHERE c.generation_id=$1 AND c.run_id=$2 AND a.name=$3)")
                        .bind(generation_id).bind(run_id.to_string()).bind(name)
                        .fetch_one(reader.connection()).await?;
                    if !exists { return Err(AccessError::NotFound.into()); }
                    file_mirrors(reader.connection(), *run_id, generation_id, name).await?
                }
            };
            let Some((producing_generation, sha256)) = (if mirrors.len() == 1 {
                mirrors.into_iter().next()
            } else {
                None
            }) else {
                if matches!(
                    name.as_str(),
                    "review_corpus_bundle_v2" | "proposal_review_summary" | "score_lift_backlog"
                ) || !reader.legacy_allowed(*run_id).await?
                {
                    return Err(AccessError::NotFound.into());
                }
                return Ok((vec![], true));
            };
            integrity_matches &= sha256 == *source_sha256;
            let mirror = SourceReference {
                run_id: *run_id,
                name: name.clone(),
                producing_generation,
                source_sha256: sha256,
            };
            resolved_mirrors.push(mirror.clone());
            mirror
        }
    };
    source.validate().map_err(|_| AccessError::NotFound)?;
    let row = match reader {
        GraphReader::Postgres(pg) => pg.generation(&source, pending, rules, recipient).await?,
        GraphReader::Local(reader) => local_generation::generation(
            reader.connection(), local_batch, &source, pending, rules, recipient,
        ).await?,
    };
    let (inputs, base, sha256, stage, producer, stage_label, role, publication_key) = row.ok_or(AccessError::NotFound)?;
    integrity_matches &= sha256 == source.source_sha256;
    let inputs: Vec<String> = serde_json::from_str(&inputs).map_err(|_| AccessError::NotFound)?;
    if inputs.len() > 1024 {
        return Err(AccessError::NotFound.into());
    }
    let mut sources = Vec::new();
    let mut has_seed = false;
    let mut inputs = inputs.into_iter();
    let mut batch_pending = true;
    while let Some(name) = inputs.next() {
        if rules
            .iter()
            .any(|rule| rule.denies_recipient(recipient) && rule.source_name == name)
        {
            return Err(AccessError::NotFound.into());
        }
        if batch_pending {
            match reader {
                GraphReader::Local(reader)=>reader.prefetch_inputs(source.run_id,
                        source.producing_generation,&name,inputs.as_slice()).await,
                GraphReader::Postgres(pg)=>if let Some(cache)=&mut pg.inputs {
                    cache.prefetch(pg.conn,Some(pg.store),source.run_id,source.producing_generation,
                        &name,inputs.as_slice()).await;
                }
            }
            batch_pending = false;
        }
        let recorded = match reader {
            GraphReader::Postgres(pg) => pg.input(source.run_id, source.producing_generation, &name).await?,
            GraphReader::Local(reader) => reader.input(source.run_id, source.producing_generation, &name).await?,
        };
        // Original P094 evaluators declared the previous status on the first
        // pass, even when none existed. Prove that precise system observation
        // against its frozen frontier before treating the dependency as absent.
        if producer.is_none() && stage_label == "state_9_quality_gate_boundary_evaluated"
            && publication_key == format!("p094:{stage}:evaluate")
            && matches!(source.name.as_str(), "blocker_boundary_status" | "blocker_boundary_approval_request")
            && name == "blocker_boundary_status"
            && recorded.as_ref().is_none_or(|(kind,generation,hash,basis)| {
                kind == "missing_required" && generation.is_none() && hash.is_none()
                    && serde_json::from_str::<serde_json::Value>(basis).ok()
                        .is_some_and(|b| b["input_generation"] == base)
            })
        {
            let previous: bool = match reader {
                GraphReader::Postgres(pg) => pg.has_previous(source.run_id, &name, base).await?,
                GraphReader::Local(reader) => sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM workflow_output_versions WHERE run_id=$1 AND name=$2 AND generation<=$3)")
                .bind(source.run_id.to_string()).bind(&name).bind(base).fetch_one(reader.connection()).await?,
            };
            if !previous { continue; }
        }
        if let Some((kind, version, hash, basis)) = recorded {
            let basis: serde_json::Value =
                serde_json::from_str(&basis).map_err(|_| AccessError::NotFound)?;
            match kind.as_str() {
                "inline_idea"
                    if matches!(name.as_str(), "input.idea" | "idea")
                        && version.is_none()
                        && hash.as_ref().is_some_and(|hash| {
                            hash.len() == 64 && hash.bytes().all(|byte| byte.is_ascii_hexdigit())
                        })
                        && basis["kind"] == "declared_initial_idea"
                        && basis["idea_id"].as_str().is_some_and(|id| !id.is_empty())
                        && basis["task_name"]
                            .as_str()
                            .is_some_and(|task| !task.is_empty()) =>
                {
                    let idea_id = basis["idea_id"].as_str().and_then(|id| id.parse().ok()).ok_or(AccessError::NotFound)?;
                    let seed = SourceProvenance::IdeaSeed {run_id: source.run_id, idea_id};
                    if !sources.contains(&seed) { sources.push(seed); }
                    has_seed = true;
                    continue
                }
                "absent_first_review"
                    if matches!(
                        name.as_str(),
                        "proposal_feedback_coverage" | "reviewer_scope_plan" | "score_lift_backlog"
                    ) && version.is_none()
                        && hash.is_none()
                        && basis["kind"] == "first_review_observation"
                        && basis["iteration"] == 1
                        && basis["task_name"]
                            .as_str()
                            .is_some_and(|task| task.starts_with("dynamic_review_")) =>
                {
                    continue
                }
                "workflow_output" => {
                    let generation = version
                        .filter(|generation| {
                            *generation > 0
                                && *generation <= base
                                && *generation < source.producing_generation
                        })
                        .ok_or(AccessError::NotFound)?;
                    sources.push(
                        SourceReference {
                            run_id: source.run_id,
                            name,
                            producing_generation: generation,
                            source_sha256: hash.ok_or(AccessError::NotFound)?,
                        }
                        .into(),
                    );
                    continue;
                }
                _ => return Err(AccessError::NotFound.into()),
            }
        }
        // Historical generations have no kind receipt. Only a real immutable
        // output can establish their dependency; absence is never inferred.
        let row: Option<(i64,String)> = match reader {
            GraphReader::Postgres(pg) => pg.previous(source.run_id,&name,base).await?,
            GraphReader::Local(reader) => sqlx::query_as("SELECT v.generation,v.sha256 FROM workflow_output_versions v WHERE v.run_id=$1 AND v.name=$2 AND v.generation<=$3 AND NOT EXISTS(SELECT 1 FROM workflow_output_absences a WHERE a.run_id=v.run_id AND a.name=v.name AND a.generation>v.generation AND a.generation<=$3) ORDER BY v.generation DESC LIMIT 1")
            .bind(source.run_id.to_string()).bind(&name).bind(base).fetch_optional(reader.connection()).await?,
        };
        let (generation, hash) = row.ok_or(AccessError::NotFound)?;
        if generation >= source.producing_generation {
            return Err(AccessError::NotFound.into());
        }
        sources.push(
            SourceReference {
                run_id: source.run_id,
                name,
                producing_generation: generation,
                source_sha256: hash,
            }
            .into(),
        );
    }
    let native_publication = matches!((source.name.as_str(),role.as_deref(),producer.as_deref()),
        ("delivery_receipt",None,None)
        | ("release_manifest" | "git_push_receipt",Some("commit_and_push_to_github"),Some(_))
        | ("release_bundle_manifest" | "connect_upload_receipt" | "delivery_receipt",Some("build_archive_and_push_connect"),Some(_)));
    if native_publication && publication_key.starts_with("release:") {
        let originals = match reader {
            GraphReader::Postgres(pg) => super::native_release_sources::published_inputs_postgres(
                pg.conn, pg.store, &source, &publication_key).await,
            GraphReader::Local(reader) => super::native_release_sources::published_inputs(
                reader.connection(), &source, &publication_key).await,
        }.map_err(|error| match unfinished_check(&error) {
            Some(_) => anyhow::Error::new(crate::review_storage::StorageError::Unavailable),
            None => AccessError::NotFound.into(),
        })?;
        for original in originals {
            if original.producing_generation >= source.producing_generation {
                return Err(AccessError::NotFound.into());
            }
            let original = original.into();
            if !sources.contains(&original) { sources.push(original); }
        }
    }
    // Immutable native releases can contain a title, a title-derived branch, or
    // a worktree path even when none of the task's declared inputs is the Idea.
    let native_seed = matches!((source.name.as_str(),role.as_deref(),producer.as_deref()),
        ("delivery_receipt",None,None)
        | ("release_manifest" | "git_push_receipt",Some("commit_and_push_to_github"),Some(_))
        | ("release_bundle_manifest",Some("build_archive_and_push_connect"),Some(_)));
    if let Some(execution)=producer.as_deref().filter(|_| !native_seed) {
        let role=role.as_deref().ok_or(AccessError::NotFound)?;
        if mission.is_none() {
            *mission = Some(match reader {
                GraphReader::Postgres(pg) => pg.mission(source.run_id).await?,
                GraphReader::Local(reader) => mission::Contract::load(reader.connection(),source.run_id).await?,
            });
        }
        let contract=mission.as_mut().expect("mission metadata is initialized for this graph");
        if let Some(seed)=contract.provider_seed_graph(reader,source.run_id,&stage,&stage_label,role,execution).await? {
            if !sources.contains(seed) { sources.push(seed.clone()); }
            has_seed=true;
        }
    }
    if native_seed && !has_seed {
        let id: String = match reader {
            GraphReader::Postgres(pg) => pg.idea.clone(),
            GraphReader::Local(reader) => sqlx::query_scalar("SELECT idea_id FROM runs WHERE id=$1")
                .bind(source.run_id.to_string()).fetch_one(reader.connection()).await?,
        };
        sources.push(SourceProvenance::IdeaSeed {run_id:source.run_id,idea_id:id.parse()?});
        has_seed = true;
    }
    if let Some(producer) = producer {
        // A frozen reviewer assignment can deliver retained criteria without
        // adding them to task_inputs. Successful engine release admissions are
        // authoritative edges for that exact producing execution as well.
        let releases = match reader {
            GraphReader::Postgres(pg) => pg.producer(&source, &stage, &producer,
                role.as_deref().ok_or(AccessError::NotFound)?).await?,
            GraphReader::Local(reader) => producing_execution_sources_read(
                reader, source.run_id, &stage, &producer, source.producing_generation, false).await?,
        };
        for released in releases {
            has_seed |= matches!(released, SourceProvenance::IdeaSeed{..});
            if !sources.contains(&released) {
                sources.push(released);
            }
            if sources.len() > 1024 + usize::from(has_seed) {
                return Err(AccessError::NotFound.into());
            }
        }
    } else if source.name == "delivery_receipt" {
        let edges = match reader {
            GraphReader::Postgres(pg) => system_delivery::postgres(pg, &source, base, &sha256).await?,
            GraphReader::Local(reader) => system_delivery::dependencies(reader.connection(), &source).await?,
        };
        for dependency in edges {
            if !sources.contains(&dependency) {
                sources.push(dependency);
            }
        }
    }
    Ok((sources, integrity_matches))
}

async fn producing_execution_sources(
    conn: &mut PgConnection,
    run: RunId,
    stage: &str,
    producer: &str,
    producing_generation: i64,
    require_admission: bool,
) -> Result<Vec<SourceProvenance>> {
    producing_execution_sources_read(&mut Reader::direct(conn), run, stage, producer, producing_generation, require_admission).await
}

async fn producing_execution_sources_read(
    reader: &mut Reader<'_>,
    run: RunId,
    stage: &str,
    producer: &str,
    producing_generation: i64,
    require_admission: bool,
) -> Result<Vec<SourceProvenance>> {
    // Freeze the append-only audit frontier before loading bodies. Aggregate
    // byte and row limits bound parsing even when an execution was resumed
    // repeatedly; principal/tool reads and other executions cannot add edges.
    let cached = reader.producer(run, stage, producer);
    let (count, bytes, frontier, malformed): (i64, i64, i64, bool) = if let Some(snapshot) = &cached {
        (snapshot.count, snapshot.bytes, snapshot.frontier, snapshot.malformed)
    } else {
        sqlx::query_as(include_str!("review_source_access/producing_execution_frontier.sql"))
            .bind(run.to_string()).bind(producer).bind(stage).fetch_one(reader.connection()).await?
    };
    if malformed || (count == 0 && require_admission) {
        return Err(AccessError::NotFound.into());
    }
    if count == 0 {
        return Ok(vec![]);
    }
    // The audited canonical seed has two UUIDs and a fixed discriminator.
    // Preserve the established 4 MiB budget for explicit source arrays.
    if count > 1024 || bytes > MAX_EXPLICIT_BYTES + count * 160 {
        return Err(AccessError::NotFound.into());
    }
    let fetched = if cached.is_none() {
        Some(sqlx::query_as::<_, (String, String)>(include_str!(
            "review_source_access/producing_execution_admissions.sql"))
            .bind(run.to_string()).bind(producer).bind(stage).bind(frontier)
            .fetch_all(reader.connection()).await?)
    } else { None };
    let rows = cached.as_ref().map(|snapshot| &snapshot.rows).or(fetched.as_ref())
        .expect("producer rows were fetched or retained");
    if rows.len() != count as usize {
        return Err(AccessError::NotFound.into());
    }
    let sources = admitted_sources(ProducerProof::Local(reader),run,stage,producer,producing_generation,rows,bytes).await?;
    if let Some(rows) = fetched {
        reader.remember_producer(run, stage, producer, ProducerSnapshot {
            count, bytes, frontier, malformed, rows,
        });
    }
    Ok(sources)
}

enum ProducerProof<'a, 'r> {
    Local(&'a mut Reader<'r>),
    // The generation query joins the execution to its own stage and run.
    Postgres(&'a str),
}

const MAX_EXPLICIT_BYTES: i64 = 4 * 1024 * 1024;

async fn admitted_sources(
    mut proof: ProducerProof<'_, '_>,
    run: RunId,
    stage: &str,
    producer: &str,
    producing_generation: i64,
    rows: &[(String,String)],
    mut explicit_bytes: i64,
) -> Result<Vec<SourceProvenance>> {
    let mut sources = Vec::new();
    for (recipient, body) in rows.iter() {
        let recipient: Recipient =
            serde_json::from_str(&recipient).map_err(|_| AccessError::NotFound)?;
        match &recipient {
            Recipient::Agent {
                run_id,
                stage_execution_id,
                agent_execution_id,
                ..
            } if *run_id == run
                && stage_execution_id == stage
                && agent_execution_id == producer => {}
            _ => return Err(AccessError::NotFound.into()),
        }
        // Identity binding is checked, but the original actor's permissions are
        // never reused: the outer graph authorizes every edge for today's reader.
        match &mut proof {
            ProducerProof::Local(reader) => reader.validate_producer(&recipient).await?,
            ProducerProof::Postgres(role) => {
                if !matches!(&recipient, Recipient::Agent { role_id, .. } if !role_id.is_empty() && role_id == *role) {
                    return Err(AccessError::NotFound.into());
                }
            }
        }
        let released: Vec<SourceProvenance> =
            serde_json::from_str(&body).map_err(|_| AccessError::NotFound)?;
        let released_count=released.len();
        let seed_count = released.iter().filter(|s|matches!(s, SourceProvenance::IdeaSeed{..})).count();
        if seed_count > 1 || released.len()-seed_count > 1024 { return Err(AccessError::NotFound.into()); }
        for source in released {
            if matches!(source,SourceProvenance::IdeaSeed{..}) {
                explicit_bytes-=i64::try_from(serde_json::to_vec(&source)?.len())?;
                // Exclude the separating comma where the seed joins explicit records.
                if seed_count==1 && released_count>1 { explicit_bytes-=1; }
            }
            match &source {
                SourceProvenance::WorkflowOutput { source }
                    if source.run_id == run
                        && source.producing_generation > 0
                        && source.producing_generation < producing_generation =>
                {
                    source.validate().map_err(|_| AccessError::NotFound)?
                }
                // The outer traversal verifies the exact run–Idea binding using today's recipient.
                SourceProvenance::IdeaSeed{run_id,..} if *run_id==run => {}
                _ => return Err(AccessError::NotFound.into()),
            }
            if !sources.contains(&source) {
                sources.push(source);
            }
            if sources.len() > 1024 && (sources.len() > 1025 || !sources.iter().any(|s|matches!(s,SourceProvenance::IdeaSeed {..}))) {
                return Err(AccessError::NotFound.into());
            }
        }
    }
    if explicit_bytes>MAX_EXPLICIT_BYTES {return Err(AccessError::NotFound.into());}
    Ok(sources)
}

async fn file_mirrors(
    conn: &mut PgConnection, run_id: RunId, generation_id: &str, name: &str,
) -> Result<Vec<(i64, String)>> {
    Ok(sqlx::query_as(
        "SELECT v.generation, v.sha256 FROM artifact_contract_generations c
         JOIN artifacts a ON a.id=c.artifact_id AND a.run_id=c.run_id
         JOIN workflow_output_generations g ON g.run_id=c.run_id
           AND g.agent_execution_id IS NOT DISTINCT FROM c.source_agent_execution_id AND g.stage_execution_id=c.source_stage_execution_id
         JOIN workflow_output_versions v ON v.run_id=g.run_id AND v.generation=g.generation AND v.name=a.name
         WHERE c.run_id=$1 AND c.generation_id=$2 AND a.name=$3 AND c.source_generation_verified=1
         ORDER BY v.generation DESC LIMIT 2",
    ).bind(run_id.to_string()).bind(generation_id).bind(name).fetch_all(conn).await?)
}

/// Prefer an independently provable file generation even in a legacy run.
/// An unversioned physical projection has no producer binding of its own.
pub async fn artifact_preview_source(
    pool: &PgPool, run_id: RunId, artifact_id: &str, name: &str, sha256: Option<&str>,
) -> Result<SourceProvenance> {
    let (legacy,generation) = if let Some(store)=search_postgres::owner(pool).await? {
        search_postgres::preview(&store,run_id,Some((artifact_id,name))).await?
    } else {
        let mut tx = pool.begin().await?;
        let legacy = legacy_artifact_access_allowed_conn(&mut tx, run_id).await?;
        let generation: Option<String> = sqlx::query_scalar(
            "SELECT generation_id FROM artifact_contract_generations WHERE run_id=$1 AND artifact_id=$2
             ORDER BY created_at DESC, generation_id DESC LIMIT 1",
        ).bind(run_id.to_string()).bind(artifact_id).fetch_optional(&mut *tx).await?;
        let generation=if let (Some(id), Some(_)) = (generation, sha256) {
            let bound = if legacy {
                match file_mirrors(&mut tx, run_id, &id, name).await?.len() {
                    0 => false,
                    1 => true,
                    _ => return Err(AccessError::NotFound.into()),
                }
            } else {
                true
            };
            bound.then_some(id)
        } else { None };
        (legacy,generation)
    };
    if let (Some(id),Some(digest))=(generation,sha256) {
        return Ok(SourceProvenance::FileGeneration {
            run_id, name: name.into(), generation_id: id, source_sha256: digest.into(),
        });
    }
    if !legacy {
        return Err(AccessError::NotFound.into());
    }
    Ok(SourceProvenance::LegacyArtifact {
        run_id, artifact_id: artifact_id.into(), name: name.into(), source_sha256: sha256.map(str::to_owned),
    })
}

/// Backward compatibility applies only to a run with no versioned review
/// contract and no source policy ever configured. Any later policy closes this
/// route, even when it denies a copied original rather than the wrapper name.
pub async fn legacy_artifact_access_allowed(pool: &PgPool, run_id: RunId) -> Result<bool> {
    if let Some(store)=search_postgres::owner(pool).await? {
        return Ok(search_postgres::preview(&store,run_id,None).await?.0);
    }
    legacy_artifact_access_allowed_conn(&mut *pool.acquire().await?, run_id).await
}

async fn legacy_artifact_access_allowed_conn(
    conn: &mut PgConnection,
    run_id: RunId,
) -> Result<bool> {
    let row:Option<(Option<String>,bool)>=sqlx::query_as("SELECT workflow_snapshot_json,EXISTS(SELECT 1 FROM review_source_access_policies p WHERE p.run_id=r.id) FROM runs r WHERE r.id=$1")
        .bind(run_id.to_string()).fetch_optional(conn).await?;
    let Some((snapshot, configured)) = row else {
        return Ok(false);
    };
    Ok(!configured && unversioned_workflow(snapshot.as_deref()))
}

fn unversioned_workflow(snapshot: Option<&str>) -> bool {
    let Some(snapshot) = snapshot else {
        return true;
    };
    let Ok(snapshot) = serde_json::from_str::<serde_json::Value>(snapshot) else {
        return false;
    };
    snapshot.get("review_context_contract_version").is_none_or(serde_json::Value::is_null)
        && snapshot.get("workflow")
            .and_then(|workflow| workflow.get("review_context_contract_version"))
            .is_none_or(serde_json::Value::is_null)
}

pub async fn authorize(
    pool: &PgPool,
    recipient: &Recipient,
    sources: &[SourceReference],
) -> Result<AuthorizationReceipt> {
    authorize_sources(
        pool,
        recipient,
        &sources.iter().cloned().map(Into::into).collect::<Vec<_>>(),
    )
    .await
}

pub async fn authorize_sources(
    pool: &PgPool,
    recipient: &Recipient,
    sources: &[SourceProvenance],
) -> Result<AuthorizationReceipt> {
    if let Some(store) = search_postgres::owner(pool).await? {
        return search_postgres::authorize_bound(&store, recipient, sources).await;
    }
    authorize_sources_conn(&mut *pool.acquire().await?, recipient, sources).await
}

/// Metadata-only lookup used before a content reader is authorized.
pub async fn workflow_reference_at(
    pool: &PgPool,
    run_id: RunId,
    name: &str,
    at: i64,
) -> Result<SourceReference> {
    if let Some(store) = search_postgres::owner(pool).await? {
        return search_postgres::workflow_reference(pool, &store, run_id, name, at).await;
    }
    let row: Option<(i64,String)> = sqlx::query_as("SELECT v.generation,v.sha256 FROM workflow_output_versions v WHERE v.run_id=$1 AND v.name=$2 AND v.generation<=$3 AND $3<=(SELECT COALESCE(MAX(generation),0) FROM workflow_output_generations WHERE run_id=$1) AND NOT EXISTS(SELECT 1 FROM workflow_output_absences a WHERE a.run_id=v.run_id AND a.name=v.name AND a.generation>v.generation AND a.generation<=$3) ORDER BY v.generation DESC LIMIT 1")
        .bind(run_id.to_string()).bind(name).bind(at).fetch_optional(pool).await?;
    let (generation, hash) = row.ok_or(AccessError::NotFound)?;
    Ok(SourceReference {
        run_id,
        name: name.into(),
        producing_generation: generation,
        source_sha256: hash,
    })
}

pub async fn workflow_reference_for_uri(
    pool: &PgPool,
    run_id: RunId,
    uri: &str,
) -> Result<SourceReference> {
    let prefix = format!("chainworks://runs/{run_id}/workflow-outputs/");
    let (generation, name) = uri
        .strip_prefix(&prefix)
        .and_then(|tail| tail.split_once('/'))
        .ok_or(AccessError::NotFound)?;
    let generation: i64 = generation.parse().map_err(|_| AccessError::NotFound)?;
    let reference = workflow_reference_at(pool, run_id, name, generation).await?;
    if reference.producing_generation != generation {
        return Err(AccessError::NotFound.into());
    }
    Ok(reference)
}

/// Admission commits under the same control reservation as policy replacement.
/// Cached bytes are usable only with the same recipient, version AND complete
/// source provenance. Every retry/resume calls this again.
pub async fn admit_release(
    pool: &PgPool,
    recipient: &Recipient,
    sources: &[SourceReference],
    cached: Option<&AuthorizationReceipt>,
) -> Result<AuthorizationReceipt> {
    admit_source_release(
        pool,
        recipient,
        &sources.iter().cloned().map(Into::into).collect::<Vec<_>>(),
        cached,
    )
    .await
}

pub async fn admit_source_release(
    pool: &PgPool,
    recipient: &Recipient,
    sources: &[SourceProvenance],
    cached: Option<&AuthorizationReceipt>,
) -> Result<AuthorizationReceipt> {
    if let Some(receipt) = principal_release::admit(pool, recipient, sources, cached).await? {
        return Ok(receipt);
    }
    admit_sources_with_workspace(
        pool,
        recipient,
        ReleaseSources::Declared(sources),
        cached,
        ReleaseEnvironment::Reader,
    )
    .await
}

/// Providers use a shared OS identity and workspace. Until a transport proves
/// source-compatible filesystem confinement, even an unrelated input package
/// must not launch a recipient denied any source in that workspace policy.
/// Check under the same writer lock as policy replacement and final release.
pub async fn admit_provider_release(
    pool: &PgPool,
    recipient: &Recipient,
    sources: &[SourceReference],
) -> Result<AuthorizationReceipt> {
    admit_provider_request(pool, recipient, sources, None).await
}

/// The actual provider request can expose a title-derived worktree through
/// its cwd, prompt or output locations, independently of declared inputs.
pub async fn admit_provider_request(
    pool: &PgPool,
    recipient: &Recipient,
    sources: &[SourceReference],
    delivered_worktree: Option<&str>,
) -> Result<AuthorizationReceipt> {
    let sources = sources.iter().cloned().map(Into::into).collect::<Vec<_>>();
    admit_sources_with_workspace(
        pool,
        recipient,
        ReleaseSources::Declared(&sources),
        None,
        ReleaseEnvironment::Provider { worktree: delivered_worktree.is_some() },
    )
    .await
}

/// A live/resurrected session retains the original prompt. Reauthorize the
/// complete durable delivery history for the same recipient before each send.
pub async fn admit_provider_continuation(pool: &PgPool, recipient: &Recipient) -> Result<()> {
    admit_provider_continuation_with_worktree(pool, recipient, None).await
}

pub async fn admit_provider_continuation_with_worktree(
    pool: &PgPool,
    recipient: &Recipient,
    delivered_worktree: Option<&str>,
) -> Result<()> {
    admit_sources_with_workspace(pool, recipient, ReleaseSources::Continuation, None,
        ReleaseEnvironment::Provider { worktree: delivered_worktree.is_some() })
        .await
        .map(|_| ())
}

#[derive(Clone, Copy)]
enum ReleaseEnvironment {
    Reader,
    Provider { worktree: bool },
}

#[derive(Clone, Copy)]
enum ReleaseSources<'a> {
    Declared(&'a [SourceProvenance]),
    Continuation,
}

struct ReleaseGraph<'a> {
    receipt: AuthorizationReceipt,
    delivered: Cow<'a, [SourceProvenance]>,
    mirrors: Vec<SourceReference>,
}

async fn release_graph<'a>(
    conn: &mut PgConnection,
    recipient: &Recipient,
    inputs: ReleaseSources<'a>,
    environment: ReleaseEnvironment,
) -> Result<ReleaseGraph<'a>> {
    let delivered = match inputs {
        ReleaseSources::Declared(sources) => match environment {
            ReleaseEnvironment::Provider { worktree } =>
                provider_sources(conn, recipient, sources, worktree).await?,
            ReleaseEnvironment::Reader => Cow::Borrowed(sources),
        },
        ReleaseSources::Continuation => {
            let Recipient::Agent {
                run_id,
                stage_execution_id,
                agent_execution_id,
                ..
            } = recipient
            else {
                return Err(AccessError::NotFound.into());
            };
            let require_admission = workspace::run_protected(conn, *run_id).await? != Some(false);
            let previous = producing_execution_sources(
                conn,
                *run_id,
                stage_execution_id,
                agent_execution_id,
                i64::MAX,
                require_admission,
            )
            .await?;
            let ReleaseEnvironment::Provider { worktree } = environment else {
                return Err(AccessError::NotFound.into());
            };
            Cow::Owned(provider_sources(conn, recipient, &previous, worktree).await?.into_owned())
        }
    };
    let mut mirrors = Vec::new();
    let receipt = authorize_with_mirrors(
        &mut Reader::direct(conn), recipient, &delivered, &mut mirrors,
    ).await?;
    Ok(ReleaseGraph { receipt, delivered, mirrors })
}

/// A cached receipt already contains the full transitive graph. File identities
/// require resolving their immutable mirrors, which the wire receipt omits.
struct PublicationCheck<'a> {
    receipt: Cow<'a, AuthorizationReceipt>,
    mirrors: Vec<SourceReference>,
    origin: owner::Origin,
    verified: Result<()>,
}

impl<'a> PublicationCheck<'a> {
    async fn prepare(
        pool: &PgPool,
        recipient: &Recipient,
        inputs: ReleaseSources<'_>,
        cached: Option<&'a AuthorizationReceipt>,
        environment: ReleaseEnvironment,
    ) -> Result<Option<Self>> {
        if crate::session_store::get(pool).is_none() {
            if crate::session_store::bound(pool).await? {
                return Err(crate::review_storage::StorageError::Unavailable.into());
            }
            return Ok(None);
        }
        let mut tx = pool.begin().await?;
        let (receipt, mirrors) = if let Some(receipt) = cached.filter(|cached|
            !cached.sources.iter().any(|s| matches!(s, SourceProvenance::FileGeneration { .. })))
        {
            (Cow::Borrowed(receipt), Vec::new())
        } else {
            let graph = release_graph(&mut tx, recipient, inputs, environment).await?;
            (Cow::Owned(graph.receipt), graph.mirrors)
        };
        let origin = owner::capture(&mut tx, recipient.run_id()).await?;
        tx.commit().await?;
        let versions: Vec<_> = receipt.sources.iter().filter_map(|s| match s {
            SourceProvenance::WorkflowOutput { source } => Some(source),
            _ => None,
        }).chain(mirrors.iter()).collect();
        let verified = async {
            owner::verify(pool, std::slice::from_ref(&origin)).await?;
            crate::session_store::authority::publication::sources(pool, &versions).await
        }.await;
        Ok(Some(Self { receipt, mirrors, origin, verified }))
    }

    fn admit(self, graph: &ReleaseGraph<'_>) -> Result<()> {
        // Never reveal a native lookup result before rechecking the recipient
        // and every source under the same reservation as the release.
        if self.receipt.as_ref() != &graph.receipt || self.mirrors != graph.mirrors
            || self.origin.2 != graph.receipt.policy_version {
            return Err(AccessError::StaleAuthorization.into());
        }
        self.verified
    }
}

async fn begin_admit_release_tx(pool: &PgPool) -> Result<crate::writer::QueuedTransaction> {
    begin_registered_immediate_transaction(
        pool,
        class_a_operation(
            "review_source_access.admit_release",
            WriteLane::CriticalBarrier,
            uuid::Uuid::new_v4().to_string(),
        ),
        "review_source_access.admit_release",
    )
    .await
}

async fn admit_sources_with_workspace(
    pool: &PgPool,
    recipient: &Recipient,
    inputs: ReleaseSources<'_>,
    cached: Option<&AuthorizationReceipt>,
    environment: ReleaseEnvironment,
) -> Result<AuthorizationReceipt> {
    let check = PublicationCheck::prepare(pool, recipient, inputs, cached, environment).await?;
    let mut tx = begin_admit_release_tx(pool).await?;
    let graph = release_graph(&mut tx, recipient, inputs, environment).await?;
    if matches!(environment, ReleaseEnvironment::Provider { .. }) {
        workspace::reserve_unconfined_provider(&mut tx, Some(recipient.run_id()), Some(recipient)).await?;
        let (_, rules) = policy(&mut tx, recipient.run_id()).await?;
        if workspace::policy_conflicts_with_exposure(&mut tx, recipient.run_id(), &rules).await? {
            return Err(AccessError::NotFound.into());
        }
    }
    if cached.is_some_and(|cached| cached != &graph.receipt) {
        return Err(AccessError::StaleAuthorization.into());
    }
    if let Some(check) = check {
        check.admit(&graph)?;
    }
    record_admission(&mut tx, &graph.receipt, &graph.delivered).await?;
    tx.commit().await?;
    Ok(graph.receipt)
}

mod confined;
pub(in crate::repos) use confined::graph::confirmed_graph;
pub use confined::{admit_confined_release, preauthorize_confined_sources, with_confined_source_handoff};
pub(in crate::repos) use confined::authorize_confined_sources_tx;

async fn provider_sources<'a>(conn: &mut PgConnection, recipient: &Recipient,
    sources: &'a [SourceProvenance], worktree:bool) -> Result<std::borrow::Cow<'a,[SourceProvenance]>> {
    let Recipient::Agent {stage_execution_id,role_id,agent_execution_id,..}=recipient else {return Err(AccessError::NotFound.into());};
    let stage:String=sqlx::query_scalar("SELECT stage_id FROM stage_executions WHERE id=$1 AND run_id=$2")
        .bind(stage_execution_id).bind(recipient.run_id().to_string()).fetch_optional(&mut *conn).await?.ok_or(AccessError::NotFound)?;
    let mut mission=mission::Contract::load(conn,recipient.run_id()).await?;
    let seed = if worktree {
        Some(&mission.seed)
    } else {
        mission.provider_seed(conn,recipient.run_id(),stage_execution_id,&stage,role_id,agent_execution_id).await?
    };
    let mut delivered=std::borrow::Cow::Borrowed(sources);
    if let Some(seed)=seed.filter(|s| !sources.contains(s)) { delivered.to_mut().push(seed.clone()); }
    Ok(delivered)
}

async fn record_admission(conn: &mut PgConnection, receipt: &AuthorizationReceipt, sources: &[SourceProvenance]) -> Result<()> {
    sqlx::query("INSERT INTO review_source_release_admissions(admission_id,run_id,recipient_json,policy_version,sources_json,admitted_at) VALUES($1,$2,$3,$4,$5,$6)")
        .bind(uuid::Uuid::new_v4().to_string()).bind(receipt.recipient.run_id().to_string())
        .bind(serde_json::to_string(&receipt.recipient)?).bind(receipt.policy_version)
        .bind(serde_json::to_string(sources)?).bind(chrono::Utc::now().to_rfc3339())
        .execute(conn).await?;
    Ok(())
}

/// An unscoped legacy dispatch is compatible only before source policy exists.
/// No read/then-launch race: this is the serialized admission point itself.
pub async fn admit_unscoped_legacy_workspace(pool: &PgPool, run: Option<RunId>) -> Result<()> {
    let origins = match run {
        Some(run) if crate::session_store::get(pool).is_some() =>
            vec![owner::capture(&mut *pool.acquire().await?, run).await?],
        _ => vec![],
    };
    owner::verify(pool, &origins).await?;
    let mut tx = begin_admit_release_tx(pool).await?;
    if let Some(run) = run {
        if workspace::run_protected(&mut tx, run).await? != Some(false) {
            return Err(AccessError::NotFound.into());
        }
    }
    workspace::reserve_unconfined_provider(&mut tx, run, None).await?;
    tx.commit().await
}

#[cfg(test)]
#[path = "review_source_access/unfinished_check_tests.rs"]
mod unfinished_check_tests;

#[cfg(test)]
#[path = "review_source_access/writer_metadata_tests.rs"]
mod writer_metadata_tests;
