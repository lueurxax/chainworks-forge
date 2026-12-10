//! Recipient-bound source permissions and serialized P113 delivery admission.
//! An absent rule inherits the caller's run access; a configured denial never
//! inherits the assembling operator's privileges.
use anyhow::Result;
use domain::{ids::RunId, review_context::SourceReference};
use serde::{Deserialize, Serialize};
use sqlx::{SqliteConnection, SqlitePool};

use crate::{
    write_class::WriteLane,
    writer::{begin_registered_immediate_transaction, class_a_operation},
};

pub mod ideas;
mod mission;
mod quarantine;
pub use quarantine::{store_quarantined, UNCONFINED_PROVIDER_SOURCE_CONFLICT};
pub(crate) use quarantine::{install_history_read_guards, require_source_production};
mod system_delivery;
mod workspace;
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

async fn validate_recipient(conn: &mut SqliteConnection, recipient: &Recipient) -> Result<()> {
    let exists: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM runs WHERE id=?)")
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
            let bound: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM agent_executions a JOIN stage_executions s ON s.id=a.stage_execution_id WHERE a.id=? AND s.id=? AND s.run_id=? AND a.agent_id=?)")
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

async fn policy(conn: &mut SqliteConnection, run_id: RunId) -> Result<(i64, Vec<PolicyRule>)> {
    let row: Option<(i64, String)> = sqlx::query_as(
        "SELECT version,rules_json FROM review_source_access_policies WHERE run_id=?",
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
    conn: &mut SqliteConnection,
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
            "SELECT EXISTS(SELECT 1 FROM agent_executions old JOIN stage_executions os ON os.id=old.stage_execution_id JOIN agent_executions new ON new.id=?1 JOIN stage_executions ns ON ns.id=new.stage_execution_id
             WHERE old.id=?2 AND os.id=?3 AND ns.id=?4 AND os.run_id=?5 AND ns.run_id=?5 AND old.agent_id=?6 AND new.agent_id=?6
             AND os.stage_id=ns.stage_id AND os.iteration=ns.iteration AND
             ((os.id=ns.id AND old.status IN ('failed','cancelled','interrupted','abandoned','superseded')) OR
              (ns.attempt_number>os.attempt_number AND EXISTS(SELECT 1 FROM retry_stage_execution_authorities a WHERE a.run_id=?5 AND a.target_stage_execution_id=ns.id))))")
            .bind(agent_execution_id).bind(old_agent).bind(old_stage).bind(stage_execution_id).bind(run_id.to_string()).bind(role_id)
            .fetch_one(&mut *conn).await?;
        if continuation {
            rule.recipient = recipient.clone();
        }
    }
    Ok((version, rules))
}

/// Replace the complete operator-configured policy using compare-and-set.
/// A denied source remains denied across every producer generation.
pub async fn configure(
    pool: &SqlitePool,
    run_id: RunId,
    expected_version: i64,
    rules: &[PolicyRule],
) -> Result<i64> {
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
    let exists: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM runs WHERE id=?)")
        .bind(run_id.to_string())
        .fetch_one(&mut **tx)
        .await?;
    if !exists {
        return Err(AccessError::NotFound.into());
    }
    let (version, current_rules) = policy(&mut tx, run_id).await?;
    if expected_version.checked_add(1) == Some(version) && current_rules == rules {
        tx.commit().await?;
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
    sqlx::query("INSERT INTO review_source_access_policies(run_id,version,rules_json,updated_at) VALUES(?,?,?,?) ON CONFLICT(run_id) DO UPDATE SET version=excluded.version,rules_json=excluded.rules_json,updated_at=excluded.updated_at")
        .bind(run_id.to_string()).bind(next).bind(serde_json::to_string(rules)?)
        .bind(chrono::Utc::now().to_rfc3339()).execute(&mut **tx).await?;
    tx.commit().await?;
    Ok(next)
}

pub async fn authorize_sources_conn(
    conn: &mut SqliteConnection,
    recipient: &Recipient,
    sources: &[SourceProvenance],
) -> Result<AuthorizationReceipt> {
    validate_recipient(conn, recipient).await?;
    let (version, rules) = recipient_policy(conn, recipient).await?;
    let mut expanded = sources.to_vec();
    let mut seen: std::collections::HashSet<_> = sources.iter().cloned().collect();
    let mut integrity_matches = true;
    let mut index = 0;
    let mut mission = None;
    let agent = matches!(recipient, Recipient::Agent { .. });
    let mut bound = 1024 + usize::from(agent && sources.iter().any(|source| matches!(source, SourceProvenance::IdeaSeed { .. })));
    while index < expanded.len() {
        if expanded.len() > bound {
            // A principal reading a whole run (or its retained receipt) can
            // legitimately traverse more than one agent package. Bound the
            // walk by real durable identities, including file/legacy roots.
            if bound == 1024 && matches!(recipient, Recipient::Principal { .. }) {
                let identities: i64 = sqlx::query_scalar("SELECT 1+(SELECT COUNT(*) FROM workflow_output_versions WHERE run_id=?1)+(SELECT COUNT(*) FROM artifacts WHERE run_id=?1)+(SELECT COUNT(*) FROM artifact_contract_generations WHERE run_id=?1)")
                    .bind(recipient.run_id().to_string()).fetch_one(&mut *conn).await?;
                bound = usize::try_from(identities)?.max(1024);
            }
            if expanded.len() > bound {
                return Err(AccessError::NotFound.into());
            }
        }
        let source = expanded[index].clone();
        if source.run_id() != recipient.run_id()
            || source.name().is_empty()
            || rules
                .iter()
                .any(|r| r.denies_recipient(recipient) && (r.source_name == source.name()
                    || (matches!(source, SourceProvenance::IdeaSeed { .. }) && r.source_name == "idea")))
        {
            return Err(AccessError::NotFound.into());
        }
        // Only immutable engine-owned generation metadata is provenance.
        // Content supplied by a wrapper never declares its own authority.
        let (dependencies, matches) = source_dependencies(conn, &source, &rules, recipient, &mut mission).await?;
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
    conn: &mut SqliteConnection,
    provenance: &SourceProvenance,
    rules: &[PolicyRule],
    recipient: &Recipient,
    mission: &mut Option<mission::Contract>,
) -> Result<(Vec<SourceProvenance>, bool)> {
    let mut integrity_matches = true;
    let source = match provenance {
        SourceProvenance::IdeaSeed {run_id, idea_id} => {
            let bound: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM runs r JOIN ideas i ON i.id=r.idea_id WHERE r.id=? AND i.id=?)")
                .bind(run_id.to_string()).bind(idea_id.to_string()).fetch_one(&mut *conn).await?;
            if !bound { return Err(AccessError::NotFound.into()); }
            return Ok((vec![], true));
        }
        SourceProvenance::LegacyArtifact {
            run_id,
            artifact_id,
            name,
            source_sha256,
        } => {
            if !legacy_artifact_access_allowed_conn(conn, *run_id).await? {
                return Err(AccessError::NotFound.into());
            }
            let actual: Option<(String, Option<String>)> = sqlx::query_as(
                "SELECT name,checksum_sha256 FROM artifacts WHERE id=? AND run_id=?",
            )
            .bind(artifact_id)
            .bind(run_id.to_string())
            .fetch_optional(&mut *conn)
            .await?;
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
            // P113 file settlement mirrors accepted bytes in an immutable
            // workflow generation. Bind via the verified original producer,
            // never a caller-provided wrapper's embedded source declarations.
            let mirrors = file_mirrors(conn, *run_id, generation_id, name).await?;
            let Some((producing_generation, sha256)) = (if mirrors.len() == 1 {
                mirrors.into_iter().next()
            } else {
                None
            }) else {
                if matches!(
                    name.as_str(),
                    "review_corpus_bundle_v2" | "proposal_review_summary" | "score_lift_backlog"
                ) || !legacy_artifact_access_allowed_conn(conn, *run_id).await?
                {
                    return Err(AccessError::NotFound.into());
                }
                return Ok((vec![], true));
            };
            integrity_matches &= sha256 == *source_sha256;
            SourceReference {
                run_id: *run_id,
                name: name.clone(),
                producing_generation,
                source_sha256: sha256,
            }
        }
    };
    source.validate().map_err(|_| AccessError::NotFound)?;
    let row: Option<(String,i64,String,String,Option<String>,String,Option<String>,String)> = sqlx::query_as("SELECT g.inputs_json,g.base_generation,v.sha256,g.stage_execution_id,g.agent_execution_id,s.stage_id,a.agent_id,g.idempotency_key FROM workflow_output_versions v JOIN workflow_output_generations g ON g.run_id=v.run_id AND g.generation=v.generation JOIN stage_executions s ON s.id=g.stage_execution_id AND s.run_id=g.run_id LEFT JOIN agent_executions a ON a.id=g.agent_execution_id AND a.stage_execution_id=s.id WHERE v.run_id=? AND v.name=? AND v.generation=?")
        .bind(source.run_id.to_string()).bind(&source.name).bind(source.producing_generation).fetch_optional(&mut *conn).await?;
    let (inputs, base, sha256, stage, producer, stage_label, role, publication_key) = row.ok_or(AccessError::NotFound)?;
    integrity_matches &= sha256 == source.source_sha256;
    let inputs: Vec<String> = serde_json::from_str(&inputs).map_err(|_| AccessError::NotFound)?;
    if inputs.len() > 1024 {
        return Err(AccessError::NotFound.into());
    }
    let mut sources = Vec::new();
    let mut has_seed = false;
    for name in inputs {
        if rules
            .iter()
            .any(|rule| rule.denies_recipient(recipient) && rule.source_name == name)
        {
            return Err(AccessError::NotFound.into());
        }
        let recorded:Option<(String,Option<i64>,Option<String>,String)>=sqlx::query_as("SELECT kind,source_generation,source_sha256,basis_json FROM workflow_output_input_provenance WHERE run_id=? AND generation=? AND name=?")
            .bind(source.run_id.to_string()).bind(source.producing_generation).bind(&name).fetch_optional(&mut *conn).await?;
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
        let row: Option<(i64,String)> = sqlx::query_as("SELECT v.generation,v.sha256 FROM workflow_output_versions v WHERE v.run_id=?1 AND v.name=?2 AND v.generation<=?3 AND NOT EXISTS(SELECT 1 FROM workflow_output_absences a WHERE a.run_id=v.run_id AND a.name=v.name AND a.generation>v.generation AND a.generation<=?3) ORDER BY v.generation DESC LIMIT 1")
            .bind(source.run_id.to_string()).bind(&name).bind(base).fetch_optional(&mut *conn).await?;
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
        for original in super::native_release_sources::published_inputs(conn, &source, &publication_key)
            .await.map_err(|_| AccessError::NotFound)? {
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
            *mission=Some(mission::Contract::load(conn,source.run_id).await?);
        }
        let contract=mission.as_mut().expect("mission metadata is initialized for this graph");
        if let Some(seed)=contract.provider_seed(conn,source.run_id,&stage,&stage_label,role,execution).await? {
            if !sources.contains(seed) { sources.push(seed.clone()); }
            has_seed=true;
        }
    }
    if native_seed && !has_seed {
        let id: String = sqlx::query_scalar("SELECT idea_id FROM runs WHERE id=?")
            .bind(source.run_id.to_string()).fetch_one(&mut *conn).await?;
        sources.push(SourceProvenance::IdeaSeed {run_id:source.run_id,idea_id:id.parse()?});
        has_seed = true;
    }
    if let Some(producer) = producer {
        // A frozen reviewer assignment can deliver retained criteria without
        // adding them to task_inputs. Successful engine release admissions are
        // authoritative edges for that exact producing execution as well.
        for released in producing_execution_sources(
            conn,
            source.run_id,
            &stage,
            &producer,
            source.producing_generation,
            false,
        )
        .await?
        {
            has_seed |= matches!(released, SourceProvenance::IdeaSeed{..});
            if !sources.contains(&released) {
                sources.push(released);
            }
            if sources.len() > 1024 + usize::from(has_seed) {
                return Err(AccessError::NotFound.into());
            }
        }
    } else if source.name == "delivery_receipt" {
        for dependency in system_delivery::dependencies(conn, &source).await? {
            if !sources.contains(&dependency) {
                sources.push(dependency);
            }
        }
    }
    Ok((sources, integrity_matches))
}

async fn producing_execution_sources(
    conn: &mut SqliteConnection,
    run: RunId,
    stage: &str,
    producer: &str,
    producing_generation: i64,
    require_admission: bool,
) -> Result<Vec<SourceProvenance>> {
    // Freeze the append-only audit frontier before loading bodies. Aggregate
    // byte and row limits bound parsing even when an execution was resumed
    // repeatedly; principal/tool reads and other executions cannot add edges.
    let (count, bytes, frontier, malformed): (i64, i64, i64, bool) = sqlx::query_as(include_str!(
        "review_source_access/producing_execution_frontier.sql"
    ))
    .bind(run.to_string())
    .bind(producer)
    .bind(stage)
    .fetch_one(&mut *conn)
    .await?;
    if malformed || (count == 0 && require_admission) {
        return Err(AccessError::NotFound.into());
    }
    if count == 0 {
        return Ok(vec![]);
    }
    // The audited canonical seed has two UUIDs and a fixed discriminator.
    // Preserve the established 4 MiB budget for explicit source arrays.
    const MAX_EXPLICIT_BYTES:i64 = 4 * 1024 * 1024;
    if count > 1024 || bytes > MAX_EXPLICIT_BYTES + count * 160 {
        return Err(AccessError::NotFound.into());
    }
    let mut explicit_bytes=bytes;
    let rows: Vec<(String, String)> = sqlx::query_as(include_str!(
        "review_source_access/producing_execution_admissions.sql"
    ))
    .bind(run.to_string())
    .bind(producer)
    .bind(stage)
    .bind(frontier)
    .fetch_all(&mut *conn)
    .await?;
    if rows.len() != count as usize {
        return Err(AccessError::NotFound.into());
    }
    let mut sources = Vec::new();
    for (recipient, body) in rows {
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
        validate_recipient(conn, &recipient).await?;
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
    conn: &mut SqliteConnection, run_id: RunId, generation_id: &str, name: &str,
) -> Result<Vec<(i64, String)>> {
    Ok(sqlx::query_as(
        "SELECT v.generation, v.sha256 FROM artifact_contract_generations c
         JOIN artifacts a ON a.id=c.artifact_id AND a.run_id=c.run_id
         JOIN workflow_output_generations g ON g.run_id=c.run_id
           AND g.agent_execution_id IS c.source_agent_execution_id AND g.stage_execution_id=c.source_stage_execution_id
         JOIN workflow_output_versions v ON v.run_id=g.run_id AND v.generation=g.generation AND v.name=a.name
         WHERE c.run_id=? AND c.generation_id=? AND a.name=? AND c.source_generation_verified=1
         ORDER BY v.generation DESC LIMIT 2",
    ).bind(run_id.to_string()).bind(generation_id).bind(name).fetch_all(conn).await?)
}

/// Prefer an independently provable file generation even in a legacy run.
/// An unversioned physical projection has no producer binding of its own.
pub async fn artifact_preview_source(
    pool: &SqlitePool, run_id: RunId, artifact_id: &str, name: &str, sha256: Option<&str>,
) -> Result<SourceProvenance> {
    let mut tx = pool.begin().await?;
    let legacy = legacy_artifact_access_allowed_conn(&mut tx, run_id).await?;
    let generation: Option<String> = sqlx::query_scalar(
        "SELECT generation_id FROM artifact_contract_generations WHERE run_id=? AND artifact_id=?
         ORDER BY created_at DESC, generation_id DESC LIMIT 1",
    ).bind(run_id.to_string()).bind(artifact_id).fetch_optional(&mut *tx).await?;
    if let (Some(id), Some(digest)) = (generation, sha256) {
        let bound = if legacy {
            match file_mirrors(&mut tx, run_id, &id, name).await?.len() {
                0 => false,
                1 => true,
                _ => return Err(AccessError::NotFound.into()),
            }
        } else {
            true
        };
        if bound {
            return Ok(SourceProvenance::FileGeneration {
                run_id, name: name.into(), generation_id: id, source_sha256: digest.into(),
            });
        }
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
pub async fn legacy_artifact_access_allowed(pool: &SqlitePool, run_id: RunId) -> Result<bool> {
    legacy_artifact_access_allowed_conn(&mut *pool.acquire().await?, run_id).await
}

async fn legacy_artifact_access_allowed_conn(
    conn: &mut SqliteConnection,
    run_id: RunId,
) -> Result<bool> {
    let row:Option<(Option<String>,bool)>=sqlx::query_as("SELECT workflow_snapshot_json,EXISTS(SELECT 1 FROM review_source_access_policies p WHERE p.run_id=r.id) FROM runs r WHERE r.id=?")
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
    pool: &SqlitePool,
    recipient: &Recipient,
    sources: &[SourceReference],
) -> Result<AuthorizationReceipt> {
    authorize_sources_conn(
        &mut *pool.acquire().await?,
        recipient,
        &sources.iter().cloned().map(Into::into).collect::<Vec<_>>(),
    )
    .await
}

pub async fn authorize_sources(
    pool: &SqlitePool,
    recipient: &Recipient,
    sources: &[SourceProvenance],
) -> Result<AuthorizationReceipt> {
    authorize_sources_conn(&mut *pool.acquire().await?, recipient, sources).await
}

/// Metadata-only lookup used before a content reader is authorized.
pub async fn workflow_reference_at(
    pool: &SqlitePool,
    run_id: RunId,
    name: &str,
    at: i64,
) -> Result<SourceReference> {
    let row: Option<(i64,String)> = sqlx::query_as("SELECT v.generation,v.sha256 FROM workflow_output_versions v WHERE v.run_id=?1 AND v.name=?2 AND v.generation<=?3 AND ?3<=(SELECT COALESCE(MAX(generation),0) FROM workflow_output_generations WHERE run_id=?1) AND NOT EXISTS(SELECT 1 FROM workflow_output_absences a WHERE a.run_id=v.run_id AND a.name=v.name AND a.generation>v.generation AND a.generation<=?3) ORDER BY v.generation DESC LIMIT 1")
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
    pool: &SqlitePool,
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

/// Admission commits under the same SQLite write lock as policy replacement.
/// Cached bytes are usable only with the same recipient, version AND complete
/// source provenance. Every retry/resume calls this again.
pub async fn admit_release(
    pool: &SqlitePool,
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
    pool: &SqlitePool,
    recipient: &Recipient,
    sources: &[SourceProvenance],
    cached: Option<&AuthorizationReceipt>,
) -> Result<AuthorizationReceipt> {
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
    pool: &SqlitePool,
    recipient: &Recipient,
    sources: &[SourceReference],
) -> Result<AuthorizationReceipt> {
    admit_provider_request(pool, recipient, sources, None).await
}

/// The actual provider request can expose a title-derived worktree through
/// its cwd, prompt or output locations, independently of declared inputs.
pub async fn admit_provider_request(
    pool: &SqlitePool,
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
pub async fn admit_provider_continuation(pool: &SqlitePool, recipient: &Recipient) -> Result<()> {
    admit_provider_continuation_with_worktree(pool, recipient, None).await
}

pub async fn admit_provider_continuation_with_worktree(
    pool: &SqlitePool,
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

enum ReleaseSources<'a> {
    Declared(&'a [SourceProvenance]),
    Continuation,
}

async fn admit_sources_with_workspace(
    pool: &SqlitePool,
    recipient: &Recipient,
    inputs: ReleaseSources<'_>,
    cached: Option<&AuthorizationReceipt>,
    environment: ReleaseEnvironment,
) -> Result<AuthorizationReceipt> {
    let mut tx = begin_registered_immediate_transaction(
        pool,
        class_a_operation(
            "review_source_access.admit_release",
            WriteLane::CriticalBarrier,
            uuid::Uuid::new_v4().to_string(),
        ),
        "review_source_access.admit_release",
    )
    .await?;
    let previous;
    let sources = match inputs {
        ReleaseSources::Declared(sources) => sources,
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
            let require_admission = workspace::run_protected(&mut tx, *run_id).await? != Some(false);
            previous = producing_execution_sources(
                &mut tx,
                *run_id,
                stage_execution_id,
                agent_execution_id,
                i64::MAX,
                require_admission,
            )
            .await?;
            &previous
        }
    };
    let mut delivered;
    let sources = if let ReleaseEnvironment::Provider { worktree } = environment {
        let Recipient::Agent {stage_execution_id,role_id,agent_execution_id,..}=recipient else {return Err(AccessError::NotFound.into());};
        let stage:String=sqlx::query_scalar("SELECT stage_id FROM stage_executions WHERE id=? AND run_id=?")
            .bind(stage_execution_id).bind(recipient.run_id().to_string()).fetch_optional(&mut **tx).await?.ok_or(AccessError::NotFound)?;
        let mut mission=mission::Contract::load(&mut tx,recipient.run_id()).await?;
        let seed = if worktree {
            Some(&mission.seed)
        } else {
            mission.provider_seed(&mut tx,recipient.run_id(),stage_execution_id,&stage,role_id,agent_execution_id).await?
        };
        if let Some(seed) = seed.filter(|seed| !sources.contains(seed)) {
            delivered=sources.to_vec();
            delivered.push(seed.clone());
            delivered.as_slice()
        } else { sources }
    } else { sources };
    let receipt = authorize_sources_conn(&mut tx, recipient, sources).await?;
    if matches!(environment, ReleaseEnvironment::Provider { .. }) {
        workspace::reserve_unconfined_provider(&mut tx, Some(recipient.run_id()), Some(recipient)).await?;
        let (_, rules) = policy(&mut tx, recipient.run_id()).await?;
        if workspace::policy_conflicts_with_exposure(&mut tx, recipient.run_id(), &rules).await? {
            return Err(AccessError::NotFound.into());
        }
    }
    if cached.is_some_and(|cached| cached != &receipt) {
        return Err(AccessError::StaleAuthorization.into());
    }
    record_admission(&mut tx, &receipt, sources).await?;
    tx.commit().await?;
    Ok(receipt)
}

async fn record_admission(conn: &mut SqliteConnection, receipt: &AuthorizationReceipt, sources: &[SourceProvenance]) -> Result<()> {
    sqlx::query("INSERT INTO review_source_release_admissions(admission_id,run_id,recipient_json,policy_version,sources_json,admitted_at) VALUES(?,?,?,?,?,?)")
        .bind(uuid::Uuid::new_v4().to_string()).bind(receipt.recipient.run_id().to_string())
        .bind(serde_json::to_string(&receipt.recipient)?).bind(receipt.policy_version)
        .bind(serde_json::to_string(sources)?).bind(chrono::Utc::now().to_rfc3339())
        .execute(conn).await?;
    Ok(())
}

/// An unscoped legacy dispatch is compatible only before source policy exists.
/// No read/then-launch race: this is the serialized admission point itself.
pub async fn admit_unscoped_legacy_workspace(pool: &SqlitePool, run: Option<RunId>) -> Result<()> {
    let mut tx = begin_registered_immediate_transaction(
        pool,
        class_a_operation(
            "review_source_access.admit_release",
            WriteLane::CriticalBarrier,
            uuid::Uuid::new_v4().to_string(),
        ),
        "review_source_access.admit_release",
    )
    .await?;
    if let Some(run) = run {
        if workspace::run_protected(&mut tx, run).await? != Some(false) {
            return Err(AccessError::NotFound.into());
        }
    }
    workspace::reserve_unconfined_provider(&mut tx, run, None).await?;
    tx.commit().await
}
