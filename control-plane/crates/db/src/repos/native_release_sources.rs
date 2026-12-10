//! A settled manifest remains bound to its original invocation, even when a
//! later invocation publishes the same bytes as part of a successful pair.
use super::native_release_evidence::{verified_conn, Evidence, SCHEMA};
use super::{side_effects, workflow_outputs};
use anyhow::{ensure, Context, Result};
use domain::review_context::SourceReference;
use domain::side_effect::{EffectKind, SideEffect, SideEffectId};
use serde_json::Value;
use sqlx::SqliteConnection;
use std::collections::BTreeMap;

// These predicates match the partial target indexes; unrelated partner payloads
// never enter the writer transaction. The target key and intent both have to match.
const LEGACY_GIT: &str = "SELECT p.id FROM side_effects p
    JOIN stage_executions s ON s.id=p.stage_execution_id AND s.run_id=p.run_id
    JOIN stage_executions original ON original.id=?3 AND original.stage_id=s.stage_id AND original.run_id=s.run_id
    WHERE p.run_id=?1 AND p.effect_kind='git_push' AND p.target_key=?2
      AND NOT EXISTS(SELECT 1 FROM native_release_effect_basis b WHERE b.effect_id=p.id)";
const LEGACY_CONNECT: &str = "SELECT p.id FROM side_effects p
    JOIN stage_executions s ON s.id=p.stage_execution_id AND s.run_id=p.run_id
    JOIN stage_executions original ON original.id=?3 AND original.stage_id=s.stage_id AND original.run_id=s.run_id
    WHERE p.run_id=?1 AND p.effect_kind='connect_upload' AND substr(p.target_key,-64)=?2
      AND NOT EXISTS(SELECT 1 FROM native_release_effect_basis b WHERE b.effect_id=p.id)";

const BOUND_PARTNERS: &str =
    "SELECT effect_id FROM native_release_effect_basis WHERE first_effect_id=?";

mod pre116;
#[cfg(test)]
mod tests;

pub async fn first_step_sources(
    conn: &mut SqliteConnection,
    first: &SideEffect,
) -> Result<Vec<SourceReference>> {
    let (partner_kind, role) = match first.effect_kind {
        EffectKind::GitCommit => ("git_push", "commit_and_push_to_github"),
        EffectKind::BuildArchive => ("connect_upload", "build_archive_and_push_connect"),
        _ => anyhow::bail!("unexpected native manifest"),
    };
    let evidence = verified_conn(conn, first).await?;
    let request = expected_request(first, &evidence.output_name)?;
    let mut roots = dispatch_inputs(conn, first, &evidence, &request, role).await?;

    // Start from the durable native ledger. No output-index row participates
    // in the decision whether a partner published.
    let bound: Vec<String> = sqlx::query_scalar(BOUND_PARTNERS)
        .bind(first.id.as_ref())
        .fetch_all(&mut *conn)
        .await?;
    let content: Value = serde_json::from_str(&evidence.content)?;
    let (legacy_query, target) = match partner_kind {
        "git_push" => (
            LEGACY_GIT,
            format!(
                "refs/heads/{}",
                content["branch"]
                    .as_str()
                    .context("missing manifest branch")?
            ),
        ),
        _ => (
            LEGACY_CONNECT,
            content["checksum_sha256"]
                .as_str()
                .context("missing archive checksum")?
                .to_owned(),
        ),
    };
    let historical: Vec<String> = sqlx::query_scalar(legacy_query)
        .bind(first.run_id.to_string())
        .bind(target)
        .bind(first.stage_execution_id.to_string())
        .fetch_all(&mut *conn)
        .await?;
    for (id, bound) in bound
        .into_iter()
        .map(|id| (id, true))
        .chain(historical.into_iter().map(|id| (id, false)))
    {
        let partner = side_effects::find_by_id_conn(conn, &SideEffectId::from_str(&id))
            .await?
            .context("missing native release partner")?;
        let generation: Option<i64> = sqlx::query_scalar(
            "SELECT generation FROM workflow_output_generations WHERE run_id=? AND idempotency_key=?"
        ).bind(first.run_id.to_string()).bind(format!("release:{id}")).fetch_optional(&mut *conn).await?;
        let recorded: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM side_effect_settlements WHERE side_effect_id=? AND receipt_artifact_id IS NOT NULL)"
        ).bind(&id).fetch_one(&mut *conn).await?;
        if generation.is_none()
            && !recorded
            && !partner
                .observed_evidence_summary_json
                .as_deref()
                .and_then(|s| serde_json::from_str::<Value>(s).ok())
                .is_some_and(|s| s["schema_version"] == SCHEMA)
        {
            continue;
        }
        ensure!(
            partner.run_id == first.run_id && partner.effect_kind.to_string() == partner_kind,
            "invalid manifest partner binding"
        );
        if !bound && !historical_partner(&evidence, &request, &partner)? {
            continue;
        }
        let generation = generation.context("missing paired publication generation")?;
        verify_pair(conn, &evidence, &partner, generation).await?;
        roots.push(SourceReference {
            run_id: first.run_id,
            name: evidence.output_name.clone(),
            producing_generation: generation,
            source_sha256: evidence.sha256.clone(),
        });
    }
    Ok(roots)
}

fn expected_request(effect: &SideEffect, name: &str) -> Result<Value> {
    let expected: Value = serde_json::from_str(
        effect
            .expected_evidence_json
            .as_deref()
            .context("missing native intent")?,
    )?;
    ensure!(
        expected["schema_version"] == SCHEMA && expected["output_name"] == name,
        "invalid native intent"
    );
    Ok(expected
        .get("request")
        .context("missing native request")?
        .clone())
}

fn historical_partner(first: &Evidence, request: &Value, partner: &SideEffect) -> Result<bool> {
    let content: Value = serde_json::from_str(&first.content)?;
    match first.effect_kind {
        EffectKind::GitCommit => {
            let push = expected_request(partner, "git_push_receipt")?;
            if let Some(id) = push["manifest_effect_id"].as_str() {
                return Ok(id == first.effect_id.as_ref());
            }
            ensure!(
                push.as_array().is_some_and(|r| r.len() == 3),
                "unbound historical Git push"
            );
            Ok(push[0] == request[0]
                && push[1] == content["branch"]
                && push[2] == content["commit_sha"])
        }
        EffectKind::BuildArchive => {
            let upload = expected_request(partner, "connect_upload_receipt")?;
            ensure!(
                upload.as_array().is_some_and(|r| r.len() == 4),
                "unbound historical Connect upload"
            );
            Ok(upload[0] == request[1] && upload[1] == content["checksum_sha256"])
        }
        _ => anyhow::bail!("unexpected historical manifest"),
    }
}

async fn historical_inputs(
    conn: &mut SqliteConnection,
    first: &Evidence,
    role: &str,
) -> Result<Vec<SourceReference>> {
    // Pre-basis records can use only the retained grant of their original
    // invocation. A superseding work item or current output head is insufficient.
    let grants: Vec<(i64,String)> = sqlx::query_as(
        "SELECT w.payload_json->>'$.workflow_output_generation',w.payload_json->>'$.task_inputs'
         FROM artifact_source_generation_claims c JOIN work_items w ON w.id=c.source_work_item_id AND w.run_id=c.run_id
         JOIN agent_executions a ON a.id=c.agent_execution_id AND a.stage_execution_id=c.stage_execution_id
         WHERE c.run_id=? AND c.owner_kind='stage_execution' AND c.owner_id=c.stage_execution_id
           AND c.stage_execution_id=? AND c.agent_execution_id=? AND a.agent_id=?
           AND w.kind='invoke_agent' AND w.payload_json->>'$.agent_id'=a.agent_id
           AND w.payload_json->>'$.workflow_output_execution'=a.id AND w.payload_json->>'$.stage_execution_id'=a.stage_execution_id
           AND json_type(w.payload_json,'$.workflow_output_generation')='integer' AND json_type(w.payload_json,'$.task_inputs')='array' LIMIT 2"
    ).bind(first.run_id.to_string()).bind(first.stage_execution_id.to_string()).bind(first.agent_execution_id.to_string())
        .bind(role).fetch_all(&mut *conn).await?;
    let [(at, names)] = grants.as_slice() else {
        anyhow::bail!("original native dispatch grant unavailable")
    };
    ensure!(*at >= 0, "invalid original dispatch generation");
    let mut roots = Vec::new();
    let mut versions = BTreeMap::new();
    for name in serde_json::from_str::<Vec<String>>(names)? {
        let record = workflow_outputs::read_at_conn(conn, first.run_id, &name, *at)
            .await?
            .context("missing original native dispatch input")?;
        versions.insert(name.clone(), record.generation);
        roots.push(SourceReference {
            run_id: first.run_id,
            name,
            producing_generation: record.generation,
            source_sha256: record.sha256,
        });
    }
    verify_unchanged_through(conn, first, &versions, *at).await?;
    Ok(roots)
}

/// A pre-upgrade dispatch fingerprint authenticates bytes but not their generation.
/// If the original grant read an unchanged value, the retained intervening
/// publication commitments must establish that an equal-byte rewrite was not lost.
async fn verify_unchanged_through(
    conn: &mut SqliteConnection,
    first: &Evidence,
    versions: &BTreeMap<String, i64>,
    at: i64,
) -> Result<()> {
    let mut last = versions.values().copied().min().unwrap_or(at);
    while last < at {
        // Fetch bounded pages to retain the modern single scan and permit
        // legacy reconstruction on the same connection and read snapshot.
        let page: Vec<(i64, Option<String>, Option<String>, Option<String>, String, bool)> = sqlx::query_as(
            "SELECT g.generation,
             CASE WHEN a.candidate_id=c.candidate_id AND a.manifest_hash=c.manifest_hash
               AND a.request_hash=g.request_hash AND c.request_hash=g.request_hash
               AND c.state='accepted' THEN c.manifest_json END, a.manifest_hash, a.candidate_id, g.request_hash,
             a.event_id IS NULL AND c.candidate_id IS NULL AND EXISTS (
                 SELECT 1 FROM _sqlx_migrations m WHERE m.version=116 AND m.success
                 AND julianday(g.created_at)<julianday(m.installed_on,'+1 second'))
             FROM workflow_output_generations g
             LEFT JOIN review_storage_acceptances a ON a.run_id=g.run_id AND a.generation=g.generation
             LEFT JOIN review_storage_candidates c ON c.run_id=g.run_id AND c.idempotency_key=g.idempotency_key
             WHERE g.run_id=? AND g.generation>? AND g.generation<=? ORDER BY g.generation LIMIT 32")
            .bind(first.run_id.to_string()).bind(last).bind(at).fetch_all(&mut *conn).await?;
        ensure!(!page.is_empty(), "missing intervening publication");
        for (generation, raw, hash, candidate_id, request_hash, legacy) in page {
            ensure!(
                generation == last + 1,
                "incomplete historical publication commitment"
            );
            if let (Some(raw), Some(hash), Some(id)) = (raw, hash, candidate_id) {
                ensure!(
                    crate::evidence_spool::sha256_hex(raw.as_bytes()) == hash,
                    "invalid publication manifest"
                );
                let manifest: crate::review_storage::candidates::Manifest =
                    serde_json::from_str(&raw)?;
                ensure!(
                    manifest.run_id == first.run_id.to_string()
                        && !manifest
                            .outputs
                            .keys()
                            .chain(&manifest.absences)
                            .any(|name| versions.get(name).is_some_and(|from| *from < generation)),
                    "missing original native input index"
                );
                if crate::review_storage::legacy::candidate_id(
                    first.run_id,
                    generation,
                    &request_hash,
                    &hash,
                )? == id
                {
                    pre116::verify_unchanged(conn, first.run_id, generation, versions).await?;
                }
            } else {
                ensure!(legacy, "missing or inconsistent review storage commitment");
                pre116::verify_unchanged(conn, first.run_id, generation, versions).await?;
            }
            last = generation;
        }
    }
    Ok(())
}

async fn verify_pair(
    conn: &mut SqliteConnection,
    evidence: &Evidence,
    partner: &SideEffect,
    generation: i64,
) -> Result<Evidence> {
    let second = verified_conn(conn, partner).await?;
    ensure!(
        second.accepted_generation == Some(generation),
        "paired publication disagrees with native receipt"
    );
    let manifest =
        workflow_outputs::read_at_conn(conn, evidence.run_id, &evidence.output_name, generation)
            .await?
            .context("missing paired native manifest")?;
    ensure!(
        manifest.generation == generation
            && manifest.sha256 == evidence.sha256
            && manifest.content == evidence.content
            && manifest.stage_execution_id == second.stage_execution_id.to_string()
            && manifest.agent_execution_id == Some(second.agent_execution_id.to_string()),
        "invalid paired native manifest"
    );
    Ok(second)
}

async fn dispatch_inputs(
    conn: &mut SqliteConnection,
    first: &SideEffect,
    evidence: &Evidence,
    request: &Value,
    role: &str,
) -> Result<Vec<SourceReference>> {
    let frozen: Option<String> = sqlx::query_scalar(
        "SELECT original_inputs_json FROM native_release_effect_basis WHERE effect_id=?",
    )
    .bind(first.id.as_ref())
    .fetch_optional(&mut *conn)
    .await?;
    let roots: Vec<SourceReference> = match frozen {
        Some(json) => serde_json::from_str(&json)?,
        None => historical_inputs(conn, evidence, role).await?,
    };
    let hashes: BTreeMap<_, _> = roots.iter().map(|r| (&r.name, &r.source_sha256)).collect();
    ensure!(
        hashes.len() == roots.len()
            && roots
                .iter()
                .all(|r| r.run_id == first.run_id && r.validate().is_ok()),
        "invalid original native release inputs"
    );
    ensure!(
        crate::evidence_spool::sha256_hex(&serde_json::to_vec(&(&request, &hashes))?)
            == evidence.fingerprint,
        "original native release inputs disagree with dispatch"
    );
    if first.effect_kind == EffectKind::BuildArchive {
        ensure!(
            roots.iter().any(|r| r.name == "git_push_receipt")
                && roots.iter().any(|r| r.name == "release_manifest"),
            "incomplete original archive inputs"
        );
    }

    Ok(roots)
}

/// A release generation carries the producing invocation's task inputs and,
/// when the first step was reused, the original inputs of that settled effect.
/// Other generation keys are ordinary workflow publications.
pub(super) async fn published_inputs(
    conn: &mut SqliteConnection,
    source: &SourceReference,
    key: &str,
) -> Result<Vec<SourceReference>> {
    let Some(id) = key.strip_prefix("release:") else {
        return Ok(vec![]);
    };
    if let Some(partner_id) = id.strip_suffix(":system-delivery") {
        // This system receipt is committed immediately after its native pair.
        // Derive the paired output identity from that generation's durable key,
        // including retained pre-upgrade receipts with only review-snapshot edges.
        let parent: Option<(i64,String)> = sqlx::query_as(
            "SELECT g.generation,v.sha256 FROM workflow_output_generations d
             JOIN workflow_output_generations g ON g.run_id=d.run_id AND g.generation=d.base_generation AND g.stage_execution_id=d.stage_execution_id
             JOIN workflow_output_versions v ON v.run_id=g.run_id AND v.generation=g.generation AND v.name='release_bundle_manifest'
             WHERE d.run_id=? AND d.generation=? AND d.agent_execution_id IS NULL AND g.idempotency_key=?")
            .bind(source.run_id.to_string()).bind(source.producing_generation).bind(format!("release:{partner_id}")).fetch_optional(&mut *conn).await?;
        let (generation, hash) = parent.context("missing native delivery parent")?;
        return Ok(vec![SourceReference {
            run_id: source.run_id,
            name: "release_bundle_manifest".into(),
            producing_generation: generation,
            source_sha256: hash,
        }]);
    }
    let partner = side_effects::find_by_id_conn(conn, &SideEffectId::from_str(id))
        .await?
        .context("missing publication partner")?;
    ensure!(
        partner.run_id == source.run_id,
        "publication partner belongs to another run"
    );
    let (kind, role) = match partner.effect_kind {
        EffectKind::GitPush => ("git_commit", "commit_and_push_to_github"),
        EffectKind::ConnectUpload => ("build_archive", "build_archive_and_push_connect"),
        _ => anyhow::bail!("unexpected native release partner"),
    };
    let frozen: Option<Option<String>> = sqlx::query_scalar(
        "SELECT first_effect_id FROM native_release_effect_basis WHERE effect_id=?",
    )
    .bind(id)
    .fetch_optional(&mut *conn)
    .await?;
    let ids: Vec<String> = match frozen {
        Some(id) => vec![id.context("missing original manifest binding")?],
        None => {
            let (output, first_prefix) = if partner.effect_kind == EffectKind::GitPush {
                ("git_push_receipt", "git_commit")
            } else {
                ("connect_upload_receipt", "archive")
            };
            let request = expected_request(&partner, output)?;
            if let Some(id) = request["manifest_effect_id"].as_str() {
                vec![id.into()]
            } else {
                let key = if partner.effect_kind == EffectKind::GitPush {
                    &request[1]
                } else {
                    &request[0]
                };
                let target = format!(
                    "{first_prefix}://{}/{}",
                    source.run_id,
                    key.as_str().context("missing manifest target")?
                );
                sqlx::query_scalar("SELECT f.id FROM side_effects f JOIN stage_executions s ON s.id=f.stage_execution_id AND s.run_id=f.run_id
                    JOIN stage_executions p ON p.stage_id=s.stage_id AND p.run_id=s.run_id AND p.id=?
                    WHERE f.run_id=? AND f.effect_kind=? AND f.target_key=?")
                    .bind(partner.stage_execution_id.to_string()).bind(source.run_id.to_string()).bind(kind).bind(target).fetch_all(&mut *conn).await?
            }
        }
    };
    let mut original = None;
    for id in ids {
        let first = side_effects::find_by_id_conn(conn, &SideEffectId::from_str(&id))
            .await?
            .context("missing original manifest")?;
        ensure!(
            first.run_id == source.run_id && first.effect_kind.to_string() == kind,
            "invalid manifest identity"
        );
        let evidence = verified_conn(conn, &first).await?;
        let request = expected_request(&first, &evidence.output_name)?;
        if !historical_partner(&evidence, &request, &partner)? {
            continue;
        }
        ensure!(original.is_none(), "ambiguous original manifest");
        let second = verify_pair(conn, &evidence, &partner, source.producing_generation).await?;
        let mut inputs = dispatch_inputs(conn, &first, &evidence, &request, role).await?;
        let partner_request = expected_request(&partner, &second.output_name)?;
        for root in dispatch_inputs(conn, &partner, &second, &partner_request, role).await? {
            if !inputs.contains(&root) {
                inputs.push(root);
            }
        }
        original = Some(inputs);
    }
    original.context("unbound original manifest")
}
