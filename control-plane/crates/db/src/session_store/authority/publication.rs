//! Read a single publication and its references from the bound PostgreSQL
//! namespace. Every lookup is scoped to the current execution owner.
use super::catalog::TABLES;
use crate::{
    repos::workflow_outputs::OutputVersion,
    review_storage::{bounded, StorageError},
    session_store::{self, Store},
};
use anyhow::{ensure, Result};
use domain::{ids::RunId, review_context::SourceReference};
use serde_json::Value;
use sqlx::{AssertSqlSafe, PgPool};
use std::sync::{atomic::Ordering, Arc};

async fn owner(pool: &PgPool) -> Result<Option<Arc<Store>>> {
    let Some(store) = session_store::get(pool) else {
        ensure!(
            !session_store::bound(pool).await?,
            StorageError::Unavailable
        );
        return Ok(None);
    };
    Ok(Some(store))
}

async fn confirm(pool: &PgPool) -> Result<()> {
    super::confirm(pool)
        .await
        .map_err(|_| StorageError::Unavailable.into())
}

/// Check a complete release graph against one native snapshot. Only exact
/// workflow versions belong here. The caller still rechecks recipient, policy
/// and the same graph under the serialized PostgreSQL release transaction.
pub(crate) async fn sources(pool: &PgPool, versions: &[&SourceReference]) -> Result<()> {
    if versions.is_empty() {
        return Ok(());
    }
    let Some(store) = owner(pool).await? else {
        return Ok(());
    };
    confirm(pool).await?;
    let verified: bool = bounded(
        sqlx::query_scalar(
            "SELECT NOT EXISTS (
               SELECT 1 FROM JSONB_TO_RECORDSET($4::jsonb) AS wanted(
                 run_id TEXT, name TEXT, producing_generation BIGINT, source_sha256 TEXT)
               WHERE NOT EXISTS (
                 SELECT 1 FROM public.workflow_output_versions v
                 JOIN public.workflow_output_generations g ON g.store_id=v.store_id
                   AND g.run_id=v.run_id AND g.generation=v.generation
                 WHERE v.store_id=s.store_id AND v.run_id=wanted.run_id AND v.name=wanted.name
                   AND v.generation=wanted.producing_generation AND v.sha256=wanted.source_sha256))
             FROM public.session_stores s JOIN public.execution_frontiers f ON f.store_id=s.store_id
             WHERE s.store_id=$1 AND s.import_sha256=$2 AND f.applied_seq>=$3",
        )
        .bind(&store.id)
        .bind(&store.digest)
        .bind(store.authority.confirmed.load(Ordering::Acquire))
        .bind(serde_json::to_string(versions)?)
        .fetch_one(&store.pg),
    )
    .await?;
    ensure!(verified, StorageError::Integrity);
    Ok(())
}

// Each selector is a point lookup or a bounded predecessor lookup. Only
// constants in this module can choose a predicate or relation. Values are
// bound separately, including when a name or idempotency key contains SQL.
type Facts = &'static [(&'static str, &'static str)];
const GENERATION: (&str, &str) = (
    "workflow_output_generations",
    "t.run_id=p.run AND t.generation=p.gen",
);
const ACCEPTANCE: (&str, &str) = (
    "review_storage_acceptances",
    "t.run_id=p.run AND t.generation=p.gen",
);
const CANDIDATE: (&str, &str) = (
    "review_storage_candidates",
    "t.run_id=p.run AND t.candidate_id=(
    SELECT candidate_id FROM review_storage_acceptances WHERE run_id=p.run AND generation=p.gen)",
);
const VERSION: (&str, &str) = (
    "workflow_output_versions",
    "t.run_id=p.run AND t.name=p.key AND t.generation<=p.at_gen ORDER BY t.generation DESC LIMIT 1",
);
const ABSENCE: (&str, &str) = ("workflow_output_absences", VERSION.1);
const LOCATION: (&str, &str) = (
    "review_storage_locations",
    "t.run_id=p.run AND t.generation=p.gen AND t.name=p.key",
);
const SUBMISSION: (&str, &str) = (
    "workflow_output_submissions",
    "t.run_id=p.run AND t.agent_execution_id=p.key",
);
const ORIGIN: (&str, &str) = ("workflow_output_submission_origins", SUBMISSION.1);
const RECOVERY: (&str, &str) = (
    "workflow_output_recovery_sources",
    "t.run_id=p.run AND t.agent_execution_id=p.extra",
);
const RECEIPT_GENERATION: (&str, &str) = (
    "workflow_output_generations",
    "t.run_id=p.run AND t.idempotency_key=p.key",
);
const RECEIPT: (&str, &str) = ("review_storage_acceptances","t.run_id=p.run AND t.generation=(
    SELECT generation FROM workflow_output_generations WHERE run_id=p.run AND idempotency_key=p.key)");
const RECEIPT_CANDIDATE: (&str, &str) = ("review_storage_candidates", RECEIPT_GENERATION.1);
const PROOF: (&str, &str) = (
    "workflow_output_proofs",
    "t.run_id=p.run AND t.name=p.key AND t.accepted_generation=p.gen",
);
const DECISION: (&str, &str) = (
    "review_storage_decisions",
    "t.run_id=p.run AND t.name=p.key AND t.generation=p.gen AND t.decision_id=p.extra",
);
const DIAGNOSTIC: (&str, &str) = ("workflow_diagnostics", "t.artifact_id=p.key");
const APPROVAL: (&str, &str) = (
    "workflow_output_approval_link_intents",
    "t.run_id=p.run AND t.stage_execution_id=p.key AND t.operation=p.extra",
);

/// The PostgreSQL CTEs constrain *every* lookup, including nested lookups, to
/// one store. NOT MATERIALIZED preserves index access for repeated relations.
fn statement(facts: Facts, objects: bool) -> Result<String> {
    let mut scope = vec![
        "p AS (SELECT CAST($1 AS TEXT) AS run, CAST($2 AS TEXT) AS key,
        CAST($3 AS TEXT) AS extra, CAST($4 AS BIGINT) AS gen, CAST($5 AS BIGINT) AS at_gen,
        CAST($6 AS TEXT) AS hashes)"
            .to_owned(),
    ];
    let mut fields = Vec::new();
    for &(relation, predicate) in facts {
        let table = TABLES
            .iter()
            .find(|table| table.local == relation)
            .ok_or(StorageError::Integrity)?;
        let projection = {
            scope.push(format!(
                "{relation} AS NOT MATERIALIZED (SELECT {} FROM public.{} WHERE store_id=$7)",
                table.columns, table.remote
            ));
            "TO_JSONB(t)".to_string()
        };
        let row = format!("(SELECT {projection} FROM {relation} t WHERE {predicate})");
        let value = row;
        fields.push(format!("'{relation}',{value}"));
    }
    if facts.contains(&RECEIPT_GENERATION) && objects {
        fields.push("'outputs',(SELECT JSONB_OBJECT_AGG(v.name,v.sha256) FROM public.workflow_output_versions v
             WHERE v.store_id=$7 AND v.run_id=p.run AND v.generation=p.gen)".to_owned());
    }
    if facts.contains(&VERSION) {
        fields.push("'inputs',(SELECT JSONB_OBJECT_AGG(t.name,TO_JSONB(t)-'store_id')
             FROM public.workflow_output_input_provenance t
             WHERE t.store_id=$7 AND t.run_id=p.run AND t.generation=p.gen)"
                .to_owned());
    }
    if objects {
        // A submission may name several objects or reuse one hash. Read the
        // entire digest set in this same statement without fetching spool bytes.
        fields.push("'objects',(SELECT JSONB_OBJECT_AGG(o.sha256, JSONB_BUILD_ARRAY(o.size_bytes,o.inline_body))
             FROM public.workflow_output_objects o WHERE o.store_id=$7
             AND o.sha256 IN (SELECT JSONB_ARRAY_ELEMENTS_TEXT(p.hashes::jsonb)))".to_owned());
    }
    let scope = scope.join(",");
    let fields = fields.join(",");
    Ok({
        format!(
            "WITH {scope} SELECT JSONB_BUILD_OBJECT({fields})::TEXT FROM p
            JOIN public.session_stores s ON s.store_id=$7 AND s.import_sha256=$8
            JOIN public.execution_frontiers f ON f.store_id=s.store_id AND f.applied_seq>=$9
            WHERE p.at_gen=0 OR EXISTS (SELECT 1 FROM public.workflow_output_generations g
                WHERE g.store_id=s.store_id AND g.run_id=p.run AND g.generation=p.at_gen)"
        )
        .replace('?', "$")
    })
}

struct Lookup<'a> {
    run: RunId,
    key: &'a str,
    extra: &'a str,
    generation: i64,
    frontier: i64,
    hashes: Vec<&'a str>,
}

impl<'a> Lookup<'a> {
    fn new(run: RunId, key: &'a str) -> Self {
        Self {
            run,
            key,
            extra: "",
            generation: 0,
            frontier: 0,
            hashes: vec![],
        }
    }

    async fn read(self, pool: &PgPool, facts: Facts) -> Result<Option<Value>> {
        let Some(store) = owner(pool).await? else {
            return Ok(None);
        };
        let objects = !self.hashes.is_empty();
        let hashes = serde_json::to_string(&self.hashes)?;
        let remote = statement(facts, objects)?;
        let run = self.run.to_string();
        confirm(pool).await?;
        let native: String = bounded(
            sqlx::query_scalar(AssertSqlSafe(remote.as_str()))
                .bind(&run)
                .bind(self.key)
                .bind(self.extra)
                .bind(self.generation)
                .bind(self.frontier)
                .bind(&hashes)
                .bind(&store.id)
                .bind(&store.digest)
                .bind(store.authority.confirmed.load(Ordering::Acquire))
                .fetch_one(&store.pg),
        )
        .await?;
        let value: Value = serde_json::from_str(&native)?;
        // Compare the actual bytes read in this snapshot. Checking only
        // the two stored digests cannot detect a replaced manifest.
        if let Some(candidate) = value.get(CANDIDATE.0).filter(|c| !c.is_null()) {
            let raw = candidate["manifest_json"].as_str().ok_or(StorageError::Integrity)?;
            ensure!(
                candidate["manifest_hash"] == crate::evidence_spool::sha256_hex(raw.as_bytes()),
                StorageError::Integrity
            );
        }
        for hash in self.hashes {
            ensure!(value["objects"][hash].is_array(), StorageError::Missing);
        }
        Ok(Some(value))
    }
}

/// A coupled read released the projection connection before reaching
/// this point. A writer may have started its COMMIT in between. Join
/// that writer before checking confirmation and hold admission through
/// the exact owner lookup. A lost reply still blocks release. Waiting
/// and the query share the same deadline, with no second read attempt.
async fn read_confirmed<T>(
    pool: &PgPool,
    lookup: impl std::future::Future<Output = Result<T>>,
) -> Result<T> {
    tokio::time::timeout(crate::review_storage::REMOTE_DEADLINE, async {
        let guard = session_store::publication_read(pool).await;
        let result = lookup.await?;
        if guard.is_some() {
            confirm(pool).await?;
        }
        Ok(result)
    })
    .await
    .map_err(|_| StorageError::Unavailable)?
}

/// A later concurrent commit may advance the native head before this query.
/// Never return a local generation ahead of the acknowledged prefix.
pub(crate) async fn head(pool: &PgPool, run: RunId, observed: i64) -> Result<i64> {
    let Some(store) = owner(pool).await? else {
        return Ok(observed);
    };
    let generation: i64 = read_confirmed(pool, async {
        confirm(pool).await?;
        bounded(
            sqlx::query_scalar(
                "SELECT COALESCE((SELECT MAX(generation) FROM public.workflow_output_generations
             WHERE store_id=s.store_id AND run_id=$3),0) FROM public.session_stores s
             JOIN public.execution_frontiers f ON f.store_id=s.store_id
             WHERE s.store_id=$1 AND s.import_sha256=$2 AND f.applied_seq>=$4",
            )
            .bind(&store.id)
            .bind(&store.digest)
            .bind(run.to_string())
            .bind(store.authority.confirmed.load(Ordering::Acquire))
            .fetch_one(&store.pg),
        )
        .await
    }).await?;
    ensure!(generation >= observed, StorageError::Unavailable);
    if generation > observed {
        let current: i64 = sqlx::query_scalar(
            "SELECT COALESCE(MAX(generation),0)
            FROM workflow_output_generations WHERE run_id=$1",
        )
        .bind(run.to_string())
        .fetch_one(pool)
        .await?;
        ensure!(generation <= current, StorageError::Integrity);
    }
    Ok(generation)
}

pub(crate) async fn version(
    pool: &PgPool,
    run: RunId,
    name: &str,
    at: i64,
    record: Option<&OutputVersion>,
    location: Option<&crate::review_storage::candidates::AcceptedLocation>,
) -> Result<()> {
    let mut lookup = Lookup::new(run, name);
    lookup.frontier = at;
    if let Some(record) = record {
        lookup.generation = record.generation;
        lookup.hashes.push(&record.sha256);
    }
    let Some(native) = read_confirmed(
        pool,
        lookup.read(pool, &[VERSION, ABSENCE, GENERATION, ACCEPTANCE, CANDIDATE, LOCATION]),
    ).await? else {
        return Ok(());
    };
    let version = &native[VERSION.0];
    let absent = native[ABSENCE.0]["generation"].as_i64().unwrap_or_default();
    let visible = version["generation"].as_i64().filter(|n| *n > absent);
    ensure!(
        visible == record.map(|r| r.generation),
        StorageError::Integrity
    );
    if let Some(record) = record {
        let generation = &native[GENERATION.0];
        ensure!(
            version["sha256"] == record.sha256
                && generation["base_generation"] == record.base_generation
                && generation["stage_execution_id"] == record.stage_execution_id
                && generation["agent_execution_id"]
                    == serde_json::to_value(&record.agent_execution_id)?
                && serde_json::from_str::<Vec<String>>(
                    generation["inputs_json"]
                        .as_str()
                        .ok_or(StorageError::Integrity)?
                )? == record.inputs,
            StorageError::Integrity
        );
        let candidate = &native[CANDIDATE.0];
        let acceptance = &native[ACCEPTANCE.0];
        ensure!(
            candidate["state"] == "accepted"
                && candidate["candidate_id"] == acceptance["candidate_id"]
                && candidate["manifest_hash"] == acceptance["manifest_hash"]
                && candidate["request_hash"] == acceptance["request_hash"]
                && candidate["idempotency_key"] == generation["idempotency_key"]
                && acceptance["request_hash"] == generation["request_hash"],
            StorageError::Integrity
        );
        if let Some(location) = location {
            let placed = &native[LOCATION.0];
            ensure!(
                placed["candidate_id"] == location.candidate_id
                    && native[ACCEPTANCE.0]["candidate_id"] == location.candidate_id
                    && native[ACCEPTANCE.0]["manifest_hash"] == location.manifest_hash
                    && placed["access_scope_id"] == location.reference.access_scope_id
                    && placed["sha256"] == location.reference.sha256
                    && placed["size_bytes"] == location.reference.size_bytes
                    && placed["mime_type"] == location.reference.mime_type,
                StorageError::Integrity
            );
        }
    }
    Ok(())
}

/// A retained generation is a replay only if PostgreSQL confirms the original
/// request identity. The optional receipt is absent for legacy generations.
pub(crate) async fn replay(
    pool: &PgPool,
    run: RunId,
    key: &str,
    generation: i64,
    hash: &str,
    hashes: &std::collections::BTreeMap<&str, String>,
) -> Result<()> {
    let mut lookup = Lookup::new(run, key);
    lookup.generation = generation;
    lookup.hashes = hashes.values().map(String::as_str).collect();
    let Some(native) = lookup
        .read(pool, &[RECEIPT_GENERATION, RECEIPT, RECEIPT_CANDIDATE])
        .await?
    else {
        return Ok(());
    };
    let row = &native[RECEIPT_GENERATION.0];
    ensure!(
        row["generation"] == generation && row["request_hash"] == hash,
        StorageError::Integrity
    );
    if !hashes.is_empty() {
        ensure!(
            native["outputs"] == serde_json::to_value(hashes)?,
            StorageError::Integrity
        );
    }
    ensure!(
        native[RECEIPT_CANDIDATE.0]["state"] == "accepted"
            && native[RECEIPT.0]["candidate_id"] == native[RECEIPT_CANDIDATE.0]["candidate_id"]
            && native[RECEIPT.0]["manifest_hash"] == native[RECEIPT_CANDIDATE.0]["manifest_hash"]
            && native[RECEIPT_CANDIDATE.0]["request_hash"] == hash
            && native[RECEIPT.0]["request_hash"] == hash,
        StorageError::Integrity
    );
    Ok(())
}

pub(crate) async fn receipt(
    pool: &PgPool,
    run: RunId,
    key: &str,
    local: Option<String>,
) -> Result<Option<String>> {
    let Some(native) = Lookup::new(run, key)
        .read(pool, &[RECEIPT_GENERATION, RECEIPT, RECEIPT_CANDIDATE])
        .await?
    else {
        return Ok(local);
    };
    let receipt = &native[RECEIPT.0];
    let actual = receipt["receipt_json"].as_str();
    ensure!(actual == local.as_deref(), StorageError::Integrity);
    if actual.is_some() {
        let candidate = &native[RECEIPT_CANDIDATE.0];
        ensure!(
            candidate["state"] == "accepted"
                && candidate["candidate_id"] == receipt["candidate_id"]
                && candidate["manifest_hash"] == receipt["manifest_hash"]
                && native[RECEIPT_GENERATION.0]["request_hash"] == receipt["request_hash"],
            StorageError::Integrity
        );
    }
    Ok(actual.map(str::to_owned))
}

pub(crate) async fn candidate(
    pool: &PgPool,
    candidate: &crate::review_storage::PreparedCandidate,
) -> Result<()> {
    super::native::visible(pool).await?;
    const RESERVED: (&str, &str) = (
        "review_storage_candidates",
        "t.run_id=p.run AND t.candidate_id=p.key",
    );
    let run = candidate.manifest.run_id.parse()?;
    let Some(native) = Lookup::new(run, &candidate.candidate_id)
        .read(pool, &[RESERVED])
        .await?
    else {
        return Ok(());
    };
    let row = &native[RESERVED.0];
    ensure!(
        row["route_epoch"] == candidate.route_epoch
            && row["request_hash"] == candidate.request_hash
            && row["manifest_hash"] == candidate.manifest_hash
            && row["manifest_json"] == serde_json::to_string(&candidate.manifest)?
            && matches!(
                row["state"].as_str(),
                Some("reserved" | "prepared" | "accepted")
            ),
        StorageError::Integrity
    );
    Ok(())
}

pub(crate) struct Submission<'a> {
    pub stage: &'a str,
    pub generation: i64,
    pub key: &'a str,
    pub request_hash: &'a str,
    pub output_hashes: &'a str,
}

/// Verify the immutable submission, the original task binding, the optional
/// resumed execution and all referenced objects in a single native snapshot.
pub(crate) async fn submission(
    pool: &PgPool,
    run: RunId,
    agent: &str,
    expected: Option<Submission<'_>>,
    recovered: Option<&str>,
) -> Result<()> {
    let mut lookup = Lookup::new(run, agent);
    let hashes: std::collections::BTreeMap<String, String> = match &expected {
        Some(record) => serde_json::from_str(record.output_hashes)?,
        None => Default::default(),
    };
    lookup.hashes = hashes.values().map(String::as_str).collect();
    lookup.extra = recovered.unwrap_or(agent);
    let lookup = lookup.read(pool, &[SUBMISSION, ORIGIN, RECOVERY]);
    let Some(native) = read_confirmed(pool, lookup).await? else {
        return Ok(());
    };
    let row = &native[SUBMISSION.0];
    if let Some(record) = expected {
        ensure!(
            row["stage_execution_id"] == record.stage
                && row["expected_generation"] == record.generation
                && row["idempotency_key"] == record.key
                && row["request_hash"] == record.request_hash
                && row["output_hashes_json"] == record.output_hashes,
            StorageError::Integrity
        );
        if recovered.is_some() {
            ensure!(
                native[RECOVERY.0]["source_agent_execution_id"] == agent,
                StorageError::Integrity
            );
        }
    } else {
        ensure!(row.is_null(), StorageError::Integrity);
    }
    Ok(())
}

pub(crate) async fn approval(
    pool: &PgPool,
    run: RunId,
    stage: &str,
    operation: &str,
    id: &str,
) -> Result<()> {
    let mut lookup = Lookup::new(run, stage);
    lookup.extra = operation;
    if let Some(native) = lookup.read(pool, &[APPROVAL]).await? {
        ensure!(
            native[APPROVAL.0]["approval_id"] == id,
            StorageError::Integrity
        );
    }
    Ok(())
}

pub(crate) async fn diagnostic(
    pool: &PgPool,
    run: RunId,
    artifact: &str,
    digest: &str,
) -> Result<()> {
    let mut lookup = Lookup::new(run, artifact);
    lookup.hashes.push(digest);
    if let Some(native) = lookup.read(pool, &[DIAGNOSTIC]).await? {
        ensure!(
            native[DIAGNOSTIC.0]["sha256"] == digest,
            StorageError::Integrity
        );
    }
    Ok(())
}

pub(crate) async fn decision(
    pool: &PgPool,
    run: RunId,
    name: &str,
    generation: i64,
    decision: &str,
    candidate: &str,
) -> Result<()> {
    let mut lookup = Lookup::new(run, name);
    lookup.extra = decision;
    lookup.generation = generation;
    if let Some(native) = lookup
        .read(pool, &[GENERATION, ACCEPTANCE, CANDIDATE, DECISION])
        .await?
    {
        ensure!(
            native[DECISION.0]["candidate_id"] == candidate
                && native[CANDIDATE.0]["candidate_id"] == candidate
                && native[CANDIDATE.0]["state"] == "accepted",
            StorageError::Integrity
        );
    }
    Ok(())
}

pub(crate) async fn proof(
    pool: &PgPool,
    run: RunId,
    name: &str,
    generation: i64,
    hash: &str,
    size: i64,
) -> Result<()> {
    let mut lookup = Lookup::new(run, name);
    lookup.generation = generation;
    lookup.frontier = generation;
    if let Some(native) = lookup.read(pool, &[VERSION, GENERATION, PROOF]).await? {
        ensure!(
            native[PROOF.0]["sha256"] == hash
                && native[PROOF.0]["byte_length"] == size
                && native[VERSION.0]["generation"] == generation
                && native[GENERATION.0]["stage_execution_id"]
                    == native[PROOF.0]["stage_execution_id"]
                && native[GENERATION.0]["agent_execution_id"]
                    == native[PROOF.0]["agent_execution_id"],
            StorageError::Integrity
        );
    }
    Ok(())
}

pub(crate) async fn staged_proof(
    pool: &PgPool,
    upload: &crate::repos::workflow_outputs::proofs::Upload<'_>,
) -> Result<()> {
    const STAGED: (&str,&str)=("workflow_output_proofs",
        "t.run_id=p.run AND t.name=p.key AND t.base_generation=p.gen AND t.agent_execution_id=p.extra");
    let mut lookup = Lookup::new(upload.run_id, upload.name);
    lookup.extra = upload.execution;
    lookup.generation = upload.base;
    if let Some(native) = lookup.read(pool, &[STAGED]).await? {
        ensure!(
            native[STAGED.0]["sha256"] == upload.proof.sha256
                && native[STAGED.0]["stage_execution_id"] == upload.stage
                && native[STAGED.0]["byte_length"] == upload.proof.byte_length,
            StorageError::Integrity
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        evidence_spool::sha256_hex,
        repos::{review_source_access as access, workflow_outputs as outputs},
        review_storage, writer,
    };
    use anyhow::Context;
    use sqlx::PgPool;
    use std::collections::BTreeMap;

    const STAGE: &str = "00000000-0000-4000-8000-000000000001";
    const AGENT: &str = "00000000-0000-4000-8000-000000000002";
    const IDEA: &str = "00000000-0000-4000-8000-000000000003";
    const NAME: &str = "publication_check";
    const KEY: &str = "confirmed_output";
    const BODY: &str = "Привязка источника";
    const NOW: &str = "2026-01-01T00:00:00Z";

    async fn seed(pool: &PgPool, run: RunId) -> Result<()> {
        sqlx::query("INSERT INTO ideas(id,title,body,created_at) VALUES($1,'title','test',$2)")
            .bind(IDEA)
            .bind(NOW)
            .execute(pool)
            .await?;
        sqlx::query("INSERT INTO runs(id,idea_id,status,current_state,workflow_id,workflow_title,workspace_root,artifact_root,started_at)
           VALUES($1,$2,'running','prepare','test','test','/fixture','/fixture/output',$3)")
            .bind(run.to_string()).bind(IDEA).bind(NOW).execute(pool).await?;
        sqlx::query(
            "INSERT INTO stage_executions(id,run_id,stage_id,label,status,started_at)
            VALUES($1,$2,'prepare','test','running',$3)",
        )
        .bind(STAGE)
        .bind(run.to_string())
        .bind(NOW)
        .execute(pool)
        .await?;
        sqlx::query("INSERT INTO agent_executions(id,stage_execution_id,owner_id,agent_id,provider,status,started_at)
            VALUES($1,$2,$2,'author','codex','running',$3)")
            .bind(AGENT).bind(STAGE).bind(NOW).execute(pool).await?;
        let payload = serde_json::json!({
            "task_name":"prepare", "agent_id":"author", "stage_execution_id": STAGE,
            "task_inputs": [], "task_outputs": [NAME],
            "workflow_output_generation":0, "workflow_output_execution":AGENT,
            "workflow_data_plane":"forge_api_v1", "p058_claimed":{"agent_execution_id":AGENT}
        });
        sqlx::query(
            "INSERT INTO work_items(id,kind,payload_json,status,run_id,stage_id,created_at,scheduled_at)
             VALUES($1,'invoke_agent',$2,'running',$3,'prepare',$4,$4)",
        )
        .bind(AGENT)
        .bind(payload.to_string())
        .bind(run.to_string())
        .bind(NOW)
        .execute(pool)
        .await?;
        sqlx::query("INSERT INTO artifact_source_generation_claims(
            run_id,owner_id,stage_execution_id,agent_execution_id,source_work_item_id,created_at,updated_at)
            VALUES($1,$2,$2,$3,$3,$4,$4)")
            .bind(run.to_string()).bind(STAGE).bind(AGENT).bind(NOW).execute(pool).await?;
        Ok(())
    }

    async fn exercise(pool: &PgPool, pg: &PgPool, run: RunId, id: &str) -> Result<()> {
        let values = BTreeMap::from([(NAME.to_string(), BODY.to_string())]);
        outputs::submit(pool, &outputs::CommitOutputs {
            run_id: run,
            stage_execution_id: STAGE,
            agent_execution_id: Some(AGENT),
            expected_generation: 0,
            idempotency_key: "private",
            inputs: &[],
            outputs: &values,
        }).await?;
        crate::session_store::authority::native::visible(pool).await?;
        let request = outputs::CommitOutputs {
            run_id: run,
            stage_execution_id: STAGE,
            agent_execution_id: None,
            expected_generation: 0,
            idempotency_key: KEY,
            inputs: &[],
            outputs: &values,
        };
        ensure!(outputs::current_generation(pool, run).await? == 0);
        ensure!(outputs::commit(pool, &request).await? == 1);
        ensure!(outputs::commit(pool, &request).await? == 1);
        ensure!(outputs::current_generation(pool, run).await? == 1);
        let snapshot = crate::repos::runs::transport_snapshot(pool, run).await?;
        assert_eq!(snapshot.generation, Some(1));
        assert_eq!(snapshot.base_generation, Some(0));
        // Between the coupled read's projection and its owner lookup a
        // control writer can be waiting for PostgreSQL's reply. Do not
        // misreport that interval as loss of the server.
        let store = session_store::get(pool).context("missing owner")?;
        let record = outputs::read_at_metadata(pool, run, NAME, 1).await?
            .context("missing control publication")?;
        for committed in [true, false] {
            let writer = store.authority.write().await;
            store.authority.set_uncertain(true);
            let mut proof = std::pin::pin!(version(pool, run, NAME, 1, Some(&record), None));
            let mut frontier = std::pin::pin!(head(pool, run, 1));
            assert!(futures_util::poll!(&mut proof).is_pending(), "version missed the writer barrier");
            assert!(futures_util::poll!(&mut frontier).is_pending(), "head missed the writer barrier");
            let mut draft = std::pin::pin!(submission(pool, run, "no-draft", None, None));
            assert!(futures_util::poll!(&mut draft).is_pending(), "draft missed the writer barrier");
            if committed {
                store.authority.set_uncertain(false);
            }
            drop(writer);
            if committed {
                proof.await?;
                draft.await?;
                assert_eq!(frontier.await?, 1);
            } else {
                for error in [
                    proof.await.unwrap_err(),
                    draft.await.unwrap_err(),
                    frontier.await.unwrap_err(),
                ] {
                    assert!(matches!(error.downcast_ref::<StorageError>(), Some(StorageError::Unavailable)));
                }
                store.authority.set_uncertain(false);
            }
        }
        ensure!(outputs::read_at(pool, run, NAME, 0).await?.is_none());
        ensure!(
            outputs::read_at(pool, run, NAME, 1)
                .await?
                .context("missing version")?
                .content
                == BODY
        );
        ensure!(
            outputs::read_submission(pool, run, STAGE, AGENT)
                .await?
                .context("missing submission")?
                .outputs
                == values
        );
        let receipt = review_storage::candidates::accepted_receipt(pool, run, KEY)
            .await?
            .context("missing receipt")?;
        ensure!(receipt["generation"] == 1);

        // A healthy local copy and even a warm verified body cannot hide a changed remote row.
        sqlx::query("UPDATE public.workflow_output_objects SET inline_body=NULL WHERE store_id=$1")
            .bind(id)
            .execute(pg)
            .await?;
        ensure!(outputs::read_at(pool, run, NAME, 1).await.is_err());
        ensure!(outputs::read_submission(pool, run, STAGE, AGENT)
            .await
            .is_err());
        sqlx::query(
            "UPDATE public.workflow_output_objects SET inline_body=UPPER(ENCODE($2::bytea,'hex'))
            WHERE store_id=$1",
        )
        .bind(id)
        .bind(BODY.as_bytes())
        .execute(pg)
        .await?;
        ensure!(outputs::read_at(pool, run, NAME, 1).await?.is_some());

        // The wrapper itself stays intact. A drifted native dependency must
        // hold both a new release and a previously authorized cached release.
        let derived = BTreeMap::from([("derived".to_owned(), "summary".to_owned())]);
        let wrapper = outputs::CommitOutputs {
            expected_generation: 1,
            idempotency_key: "derived",
            inputs: &[NAME.to_owned()],
            outputs: &derived,
            ..request
        };
        ensure!(outputs::commit(pool, &wrapper).await? == 2);
        ensure!(outputs::read_at(pool, run, "derived", 2).await?.is_some());
        let recipient = access::Recipient::Principal {
            run_id: run,
            principal_id: "reader".to_owned(),
        };
        let refs = [access::workflow_reference_at(pool, run, "derived", 2).await?];
        let cached = access::admit_release(pool, &recipient, &refs, None).await?;
        ensure!(cached.sources.len() == 2);
        let change = "UPDATE public.workflow_output_versions SET sha256=$3
            WHERE store_id=$1 AND run_id=$2 AND generation=1";
        sqlx::query(change)
            .bind(id)
            .bind(run.to_string())
            .bind("0".repeat(64))
            .execute(pg)
            .await?;
        for previous in [None, Some(&cached)] {
            let err = access::admit_release(pool, &recipient, &refs, previous)
                .await
                .unwrap_err();
            ensure!(matches!(
                err.downcast_ref::<StorageError>(),
                Some(StorageError::Integrity)
            ));
        }
        // Observe the operator ledger independently across loss of the owner pool.
        let audit = crate::pg_fixture::server().await?;
        let count = "SELECT COUNT(*) FROM public.principal_release_admissions
                     WHERE store_id=$1 AND run_id=$2 AND principal_id='reader'";
        let admissions: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(count))
            .bind(id).bind(run.to_string()).fetch_one(&audit).await?;
        ensure!(admissions == 1);
        sqlx::query(change)
            .bind(id)
            .bind(run.to_string())
            .bind(sha256_hex(BODY.as_bytes()))
            .execute(pg)
            .await?;
        access::admit_release(pool, &recipient, &refs, Some(&cached)).await?;
        sqlx::query(
            "UPDATE public.publication_candidates SET manifest_json='{}' WHERE store_id=$1",
        )
        .bind(id)
        .execute(pg)
        .await?;
        ensure!(outputs::read_at_metadata(pool, run, NAME, 1).await.is_err());
        ensure!(outputs::commit(pool, &request).await.is_err());
        ensure!(review_storage::candidates::accepted_receipt(pool, run, KEY)
            .await
            .is_err());
        let seed = access::SourceProvenance::IdeaSeed {
            run_id: run,
            idea_id: IDEA.parse()?,
        };
        access::admit_source_release(pool, &recipient, &[seed], None).await?;
        session_store::get(pool).context("fixture owner")?.pg.close().await;
        pg.close().await;
        let err = access::admit_release(pool, &recipient, &refs, Some(&cached))
            .await
            .unwrap_err();
        ensure!(matches!(
            err.downcast_ref::<StorageError>(),
            Some(StorageError::Unavailable)
        ));
        let idea = access::SourceProvenance::IdeaSeed {
            run_id: run,
            idea_id: IDEA.parse()?,
        };
        // The execution owner also holds the Idea policy and release log.
        // Losing it cannot authorize a seed-only read from the previous view.
        let error = access::admit_source_release(pool, &recipient, &[idea], None)
            .await
            .unwrap_err();
        ensure!(matches!(
            error.downcast_ref::<StorageError>(),
            Some(StorageError::Unavailable)
        ));
        let remaining: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(count))
            .bind(id).bind(run.to_string()).fetch_one(&audit).await?;
        ensure!(remaining == admissions + 2);
        audit.close().await;
        let local: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM review_source_release_admissions WHERE run_id=$1",
        ).bind(run.to_string()).fetch_one(pool).await?;
        ensure!(local == 0);
        let err = outputs::current_generation(pool, run).await.unwrap_err();
        ensure!(matches!(
            err.downcast_ref::<StorageError>(),
            Some(StorageError::Unavailable)
        ));
        ensure!(outputs::read_submission(pool, run, STAGE, AGENT)
            .await
            .is_err());
        Ok(())
    }

    #[tokio::test]
    #[ignore = "requires explicit isolated PostgreSQL fixture"]
    async fn bound_publication_reads_replay_and_submissions_require_the_native_owner() -> Result<()>
    {
        let pg = crate::pg_fixture::server().await?;
        review_storage::verify_backend(&pg).await?;
        let root = tempfile::tempdir()?;
        let file = format!(
            "{}",
            root.path().join("projection.sqlite").display()
        );
        let pool = crate::pg_fixture::open(&file).await?;
        writer::register_shared_writer(&pool, Arc::new(writer::DbWriter::new(pool.clone())))
            .await?;
        let run = RunId::new();
        seed(&pool, run).await?;
        crate::pg_fixture::require_owner(&pool, pg.clone()).await?;
        let id = session_store::get(&pool).context("no store")?.id.clone();
        let result = exercise(&pool, &pg, run, &id).await;
        if let Some(writer) = writer::shared_writer_for(&pool).await {
            writer.shutdown().await;
        }
        pool.close().await;
        let cleanup = crate::pg_fixture::server().await?;
        let mut tx = cleanup.begin().await?;
        sqlx::query("DELETE FROM public.run_progress WHERE store_id=$1")
            .bind(&id)
            .execute(&mut *tx)
            .await?;
        sqlx::query("DELETE FROM public.session_stores WHERE store_id=$1")
            .bind(&id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        cleanup.close().await;
        result?;
        // The persisted binding cannot be reused after its PostgreSQL
        // owner has disappeared, even before a first read.
        ensure!(crate::pg_fixture::registered(&file).await.is_err());
        Ok(())
    }
}
