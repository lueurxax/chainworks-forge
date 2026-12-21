//! PostgreSQL execution component. The expected identity and component
//! digest must come from the trusted recovery plan, never the input bytes.
use super::{cold_tables, execution, Binding, Snapshot};
mod artifacts;
mod starts;
pub(crate) mod operator;
pub(crate) mod retries;
use crate::session_store::{authority, completion::Receipt};
use anyhow::{ensure, Context, Result};
use serde::Deserialize;
use serde_json::json;
use sqlx::PgConnection;
use std::collections::{HashMap, HashSet};

#[derive(Clone, PartialEq, Eq)]
pub struct Owner {
    id: String,
    digest: String,
}

impl Owner {
    /// Fresh identities are provisioned outside process restart. Only the
    /// immutable namespace ID is needed again after losing the host.
    pub fn fresh(id: uuid::Uuid) -> Result<Self> {
        ensure!(!id.is_nil(), "invalid_execution_owner");
        Ok(Self {
            id: id.to_string(),
            digest: crate::evidence_spool::sha256_hex(
                format!("forge-postgresql-execution-v1:{id}").as_bytes(),
            ),
        })
    }

    pub(crate) fn new(id: &str, digest: &str) -> Result<Self> {
        let expected = Self::fresh(id.parse()?)?;
        ensure!(expected.id == id && expected.digest == digest, "invalid_execution_owner");
        Ok(expected)
    }

    pub(crate) fn id(&self) -> &str {
        &self.id
    }

    pub(crate) fn digest(&self) -> &str {
        &self.digest
    }

    /// Bind each restored run to the same seed and policy that search uses.
    /// An absent policy row is never a grant. Version zero needs its explicit
    /// guard and configured policies need both matching images.
    pub(crate) async fn check_access(
        &self,
        conn: &mut PgConnection,
        snapshot: &Snapshot,
    ) -> Result<()> {
        use crate::repos::review_source_access::{validate_policy_rules, PolicyRule};
        let guards = &snapshot.tables["publication_guards"];
        let mut runs = HashSet::new();
        for g in guards {
            let relation = g["relation"].as_str().context("missing_guard_relation")?;
            ensure!(
                relation != "review_source_quarantine",
                "source_access_denied"
            );
            if matches!(
                relation,
                "control_runs"
                    | "runs"
                    | "review_source_access_policies"
                    | "control_review_source_access_policies"
                    | "review_storage_routes"
            ) {
                runs.insert(g["identity"].as_str().context("missing_guard_identity")?);
            }
        }
        for table in [
            "session_lineages",
            "session_lineages_legacy",
            "provider_sessions",
            "run_progress",
            "work_items",
            "workflow_output_generations",
            "publication_candidates",
        ] {
            for row in &snapshot.tables[table] {
                if let Some(run) = row["run_id"].as_str() {
                    runs.insert(run);
                }
            }
        }
        let (seq, _) = &snapshot.binding.frontier;
        for run in runs {
            let (_, version, rules): (String, i64, Option<String>) = sqlx::query_as(include_str!(
                "../../repos/review_source_access/search_postgres.sql"
            ))
            .bind(&self.id)
            .bind(&self.digest)
            .bind(seq)
            .bind(run)
            .fetch_optional(&mut *conn)
            .await?
            .context("missing_execution_policy")?;
            let id = run.parse()?;
            if let Some(text) = rules {
                let rules: Vec<PolicyRule> = serde_json::from_str(&text)?;
                validate_policy_rules(id, &rules)?;
            } else {
                ensure!(version == 0, "missing_execution_policy");
            }
        }
        Ok(())
    }

    async fn binding(&self, conn: &mut PgConnection) -> Result<Binding> {
        let (applied_seq, seq, token): (i64, i64, String) = sqlx::query_as(
            "SELECT s.applied_seq, f.applied_seq, f.token
             FROM public.session_stores s JOIN public.execution_frontiers f USING(store_id)
             WHERE s.store_id=$1 AND s.import_sha256=$2 AND current_setting('synchronous_commit')='on'"
        ).bind(&self.id).bind(&self.digest).fetch_optional(conn).await?
            .context("execution_owner_unavailable")?;
        Ok(Binding {
            store_id: self.id.clone(),
            import_sha256: self.digest.clone(),
            applied_seq,
            frontier: (seq, token),
        })
    }
}

fn hex(s: &str) -> bool {
    s.bytes()
        .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

pub(crate) async fn capture_locked(conn: &mut PgConnection, owner: &Owner) -> Result<Snapshot> {
    let (snapshot, missing) = inventory(conn, owner).await?;
    ensure!(missing.is_empty(), "publication_draft_bytes_missing");
    Ok(snapshot)
}

async fn inventory(conn: &mut PgConnection, owner: &Owner) -> Result<(Snapshot, Vec<String>)> {
    let binding = owner.binding(conn).await?;
    let (tables, missing) = cold_tables(conn, &binding).await?;
    let snapshot = Snapshot { contract: super::CONTRACT.into(), tables, binding };
    validate(&snapshot, owner)?;
    Ok((snapshot, missing))
}

/// Verify the live authority before startup or a fenced operator repair.
/// The archive can prove a repair source, never supply runtime reads, grants
/// or a replacement for missing command or session state.
pub(in crate::session_store) async fn check_live(
    conn: &mut PgConnection,
    owner: &Owner,
    objects: Option<&std::path::Path>,
) -> Result<Snapshot> {
    let (snapshot, missing) = inventory(conn, owner).await?;
    owner.check_access(conn, &snapshot).await?;
    if !missing.is_empty() {
        let objects = objects.context("publication_draft_bytes_missing")?;
        crate::review_storage::recovery::cold::continuous::prove_repair_source(
            conn, owner, objects, &snapshot, &missing,
        ).await.context("publication_draft_bytes_missing")?;
    }
    Ok(snapshot)
}

pub(crate) fn validate(snapshot: &Snapshot, owner: &Owner) -> Result<()> {
    let b = &snapshot.binding;
    let (seq, token) = &b.frontier;
    ensure!(
        b.store_id == owner.id
            && b.import_sha256 == owner.digest
            && *seq >= 0
            && token.len() == 32
            && hex(token),
        "execution_owner_mismatch"
    );
    // A native installation has no imported session prefix. Its only
    // mutable cursor is execution_frontiers, also covered by the seal.
    ensure!(b.applied_seq == 0, "session_backup_frontier_mismatch");
    snapshot.check_inventory()?;
    crate::session_store::relational::verify_initial(&snapshot.tables["publication_guards"])?;
    crate::session_store::clock::validate(&owner.id, &snapshot.tables)?;
    crate::review_storage::search::admission::verify_snapshot(&snapshot.tables["publication_guards"])?;
    let tables = &snapshot.tables;
    ensure!(
        tables["execution_frontiers"].as_slice() == [json!({"applied_seq":seq, "token":token})],
        "execution_projection_frontier"
    );
    // A compact release guard and the command record represent the same
    // run. Both are needed even when there are no accepted publications.
    let mut runs = HashMap::new();
    let mut controls = HashMap::new();
    for row in &tables["publication_guards"] {
        let id = row["identity"].as_str().context("missing_guard_identity")?;
        let facts = &row["facts"];
        match row["relation"].as_str() {
            Some("runs") => ensure!(runs.insert(id, facts).is_none(), "duplicate_run_guard"),
            Some("control_runs") => ensure!(
                controls.insert(id, facts).is_none(),
                "duplicate_control_run"
            ),
            Some("review_storage_routes") => ensure!(
                facts["run_id"] == id
                    && facts["backend"] == crate::review_storage::POSTGRES_BACKEND,
                "cold_control_guard_mismatch"
            ),
            _ => (),
        }
    }
    ensure!(runs.len() == controls.len(), "cold_control_guard_mismatch");
    for (run, compact) in runs {
        let full = controls.get(run).context("cold_control_guard_mismatch")?;
        ensure!(
            compact["id"] == run
                && compact["idea_id"].is_string()
                && compact["status"].is_string()
                && [
                    "id",
                    "idea_id",
                    "status",
                    "current_state",
                    "cancellation_requested_at",
                    "workflow_snapshot_hash",
                    "catalog_snapshot_hash"
                ]
                .iter()
                .all(|key| compact.get(*key) == full.get(*key)),
            "cold_control_guard_mismatch"
        );
    }
    let receipts: Vec<_> = tables["work_item_completions"]
        .iter()
        .map(Receipt::deserialize)
        .collect::<Result<_, _>>()?;
    use crate::repos::audit_log::{self,AuditIntegrityState};
    ensure!(matches!(audit_log::postgres::verify(&tables["publication_guards"],true)?,
         AuditIntegrityState::NoCheckpoints|AuditIntegrityState::Verified),"cold_audit_inconsistent");
    let items = &tables["work_items"];
    authority::advance::receipts::verify(items, &receipts)?;
    verify_invocations(items, &tables["publication_guards"])?;
    starts::verify(items,&tables["publication_guards"])?;
    authority::native::transition::continuation::verify_cursors(&owner.id, &tables["publication_guards"], items)?;
    operator::approvals(items, &tables["publication_guards"])?;
    retries::verify(items, &tables["publication_guards"])?;
    let mut queue = HashMap::new();
    let mut pending = HashSet::new();
    for row in items {
        let id = row["id"].as_str().context("missing_work_id")?;
        let attempt = row["attempt_count"]
            .as_i64()
            .context("missing_work_attempt")?;
        ensure!(
            !id.is_empty() && attempt >= 0 && queue.insert(id, row).is_none(),
            "invalid_work"
        );
        match row["status"].as_str() {
            Some("completed") => {
                ensure!(
                    row["completed_at"].is_null(),
                    "duplicate_completion_timestamp"
                );
                pending.insert((id, attempt));
            }
            Some("pending" | "running" | "failed" | "cancelled") => (),
            _ => anyhow::bail!("invalid_completion_state"),
        }
    }
    let mut completed = HashMap::new();
    let mut ids = HashSet::new();
    for receipt in &receipts {
        receipt.validate_command()?;
        let key = receipt.work_item_id.as_str();
        let item = queue.get(key).context("orphaned_completion_receipt")?;
        let attempt = item["attempt_count"]
            .as_i64()
            .context("missing_work_attempt")?;
        ensure!(
            receipt.attempt_count >= 0
                && receipt.attempt_count <= attempt
                && !receipt.receipt_id.is_empty()
                && ids.insert(&receipt.receipt_id),
            "invalid_completion_receipt"
        );
        if attempt == receipt.attempt_count {
            ensure!(
                pending.remove(&(key, attempt))
                    && item["kind"] == receipt.kind
                    && item["run_id"] == json!(receipt.run_id)
                    && item["stage_id"] == json!(receipt.stage_id),
                "completion_receipt_mismatch"
            );
            completed.insert(key, receipt);
        }
    }
    ensure!(pending.is_empty(), "missing_completion_receipt");
    let index = |name: &str| -> HashMap<_, _> {
        tables[name]
            .iter()
            .map(|r| ((r["run_id"].as_str(), r["generation"].as_i64()), r))
            .collect()
    };
    let generations = index("workflow_output_generations");
    let accepted = index("publication_acceptances");
    ensure!(
        generations.len() == tables["workflow_output_generations"].len()
            && accepted.len() == tables["publication_acceptances"].len(),
        "duplicate_generation"
    );
    let candidates: HashMap<_, _> = tables["publication_candidates"]
        .iter()
        .filter(|row| row["state"] == "accepted")
        .map(|r| (r["candidate_id"].as_str(), r))
        .collect();
    for (key, a) in &accepted {
        let c = candidates
            .get(&a["candidate_id"].as_str())
            .context("missing_accepted_candidate")?;
        let g = generations
            .get(key)
            .context("missing_publication_generation")?;
        ensure!(
            c["run_id"] == a["run_id"]
                && c["request_hash"] == a["request_hash"]
                && c["route_epoch"] == a["route_epoch"]
                && c["manifest_hash"] == a["manifest_hash"]
                && g["request_hash"] == a["request_hash"]
                && g["idempotency_key"] == c["idempotency_key"]
                && g["base_generation"] == c["expected_generation"],
            "publication_generation_mismatch"
        );
    }
    let mut artifacts = artifacts::Inventory::load(
        &tables["publication_guards"], &tables["workflow_output_versions"],
    )?;
    for (row, origin, receipt) in execution::settlements(tables)? {
        let run = row["run_id"].as_str().context("missing_publication_run")?;
        let agent = row["agent_execution_id"]
            .as_str()
            .context("missing_publication_agent")?;
        let work = origin["source_work_item_id"]
            .as_str()
            .context("missing_publication_work")?;
        let key = (Some(run), row["generation"].as_i64());
        let g = generations
            .get(&key)
            .context("missing_publication_generation")?;
        let a = accepted
            .get(&key)
            .context("missing_publication_acceptance")?;
        artifacts.check(run, agent, g, &row["terminal"])?;
        let p = &row["terminal"]["publication"];
        let finished = completed
            .get(work)
            .context("missing_publication_completion")?;
        let next = queue
            .get(format!("advance-after-invoke:{work}").as_str())
            .context("missing_publication_continuation")?;
        ensure!(
            finished.kind == "invoke_agent"
                && finished.run_id.as_deref() == Some(run)
                && finished.agent_execution_id.as_deref() == Some(agent)
                && g["agent_execution_id"] == agent
                && g["stage_execution_id"] == origin["stage_execution_id"]
                && g["idempotency_key"] == receipt["idempotency_key"]
                && g["base_generation"] == receipt["expected_generation"]
                && g["request_hash"] == p["request_hash"]
                && a["request_hash"] == g["request_hash"]
                && a["candidate_id"] == p["candidate_id"]
                && a["manifest_hash"] == p["manifest_hash"]
                && authority::advance::native_row(next)
                && next["run_id"] == run
                && next["payload_json"] == authority::finish::advance(run, work),
            "publication_settlement_mismatch"
        );
    }
    Ok(())
}

// Recovery must not turn a provisional or superseded P058 preclaim into a
// dispatch permit. Check the images in the backup itself before installing
// any of them or creating a new recovery witness.
fn verify_invocations(items: &[serde_json::Value], guards: &[serde_json::Value]) -> Result<()> {
    use serde_json::Value;
    let mut by_key = HashMap::new();
    for row in guards {
        let relation = row["relation"].as_str().context("missing_guard_relation")?;
        let identity = row["identity"].as_str().context("missing_guard_identity")?;
        ensure!(
            by_key.insert((relation, identity), &row["facts"]).is_none(),
            "duplicate_guard_identity"
        );
    }
    for w in items {
        if w["kind"] != "invoke_agent" || !(w["status"] == "running" || w["status"] == "pending") {
            continue;
        }
        let payload: Value =
            serde_json::from_str(w["payload_json"].as_str().context("missing_work_payload")?)?;
        let Some(p) = payload.get("p058_claimed") else {
            ensure!(w["status"] == "pending", "missing_invocation_preclaim");
            continue;
        };
        let agent = p["agent_execution_id"]
            .as_str()
            .context("missing_invocation_execution")?;
        let key = &p["artifact_claim_key"];
        let stage = key["stage_execution_id"]
            .as_str()
            .context("missing_invocation_stage")?;
        let source_key = json!([agent, w["id"]]).to_string();
        let control_key =
            json!([w["run_id"], "stage_execution", stage, agent, w["id"]]).to_string();
        let source = by_key
            .get(&("artifact_source_generation_claims", source_key.as_str()))
            .context("missing_invocation_source")?;
        let control = by_key
            .get(&(
                "control_artifact_source_generation_claims",
                control_key.as_str(),
            ))
            .context("missing_invocation_control")?;
        let a = by_key
            .get(&("agent_executions", agent))
            .context("missing_invocation_agent")?;
        let policy = by_key
            .get(&("control_agent_executions", agent))
            .context("missing_invocation_policy")?;
        ensure!(
            w["attempt_count"].as_i64().is_some_and(|n| n > 0)
                && key["run_id"] == w["run_id"]
                && payload["run_id"] == w["run_id"]
                && key["owner_kind"] == "stage_execution"
                && key["owner_id"] == stage
                && key["agent_execution_id"] == agent
                && key["source_work_item_id"] == w["id"]
                && payload["stage_execution_id"] == stage
                && payload["stage_id"] == w["stage_id"]
                && a["id"] == agent
                && a["owner_kind"] == "stage_execution"
                && a["owner_id"] == stage
                && a["stage_execution_id"] == stage
                && a["status"] == "running"
                && a["completed_at"].is_null()
                && policy["id"] == agent
                && policy["stage_execution_id"] == stage
                && policy["status"].is_null()
                && policy["lifecycle_status"] == "running"
                && policy["completed_at"].is_null()
                && source["claim_state"] == "active"
                && source["closed_at"].is_null()
                && source["superseded_at"].is_null()
                && source["superseding_work_item_id"].is_null()
                && source["superseded_by_agent_execution_id"].is_null()
                && control["superseded"] == 0
                && [
                    "run_id",
                    "stage_execution_id",
                    "owner_kind",
                    "owner_id",
                    "agent_execution_id",
                    "source_work_item_id"
                ]
                .iter()
                .all(|field| source[*field] == key[*field] && control[*field] == key[*field]),
            "cold_invoke_owner_mismatch"
        );
        let generation = &p["session_generation_id"];
        ensure!(
            (generation.is_null() || generation.as_str().is_some_and(|s| !s.is_empty()))
                && p["session_policy_decision"]["generation"]["id"] == *generation
                && source.get("current_session_generation_id") == Some(generation)
                && control.get("current_session_generation_id") == Some(generation)
                && policy.get("session_generation_id") == Some(generation),
            "cold_invoke_generation_mismatch"
        );
    }
    Ok(())
}
