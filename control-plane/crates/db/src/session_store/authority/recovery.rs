//! Cold verification is deliberately independent of the runtime read path.
//! Search cursors expire; they are not a source of accepted publications.
use super::catalog::TABLES;
use crate::session_store::{catalog::Data, clock};
use anyhow::{ensure, Context, Result};
use serde_json::Value;
use sqlx::{AssertSqlSafe, PgConnection};

mod scheduler;
pub(in crate::session_store) mod observations;

const EPOCHS: &str = "execution_source_epochs";
const CUSTODY: &str = "execution_source_custody";
const PRINCIPAL_ADMISSIONS: &str = "principal_release_admissions";
const STEWARD_STATE: &str = "steward_runtime_state";
const SCHEDULER_REPORTS: &str = "scheduler_reports";
const EVENT_ARCHIVES: &str = "review_storage_event_archives";

pub(in crate::session_store) fn names() -> impl Iterator<Item = &'static str> {
    [
        "execution_frontiers",
        "publication_settlements",
        "publication_guards",
        "publication_drafts",
        PRINCIPAL_ADMISSIONS,
        STEWARD_STATE,
        EVENT_ARCHIVES,
        SCHEDULER_REPORTS,
        clock::TABLE,
        CUSTODY,
        EPOCHS,
    ]
    .into_iter()
    .chain(TABLES.iter().map(|t| t.remote))
}

pub(in crate::session_store) async fn frontier(
    conn: &mut PgConnection,
) -> Result<Option<(i64, String)>> {
    Ok(sqlx::query_as(
        "SELECT applied_seq,token FROM public.execution_frontiers
         WHERE store_id=current_setting('chainworks.store_id') FOR UPDATE"
    ).fetch_optional(conn).await?)
}

pub(in crate::session_store) async fn read(
    pg: &mut PgConnection,
    id: &str,
) -> Result<(Data, Vec<String>)> {
    let data = read_schema(pg, id, "public").await?;
    scheduler::validate_live(pg, id, &data).await?;
    // A partial or inconsistent object is corruption. Only complete loss of
    // an already accepted candidate can be proved against the durable archive.
    // read_schema checked every private body and the full acceptance linkage.
    let unavailable: Vec<(String, bool)> = sqlx::query_as(
        "SELECT DISTINCT d.candidate_id,
                NOT EXISTS (SELECT 1 FROM public.review_storage_candidates c WHERE c.candidate_id=d.candidate_id)
            AND NOT EXISTS (SELECT 1 FROM public.review_storage_outputs b WHERE b.candidate_id=d.candidate_id)
            AND NOT EXISTS (SELECT 1 FROM public.review_storage_decisions m WHERE m.candidate_id=d.candidate_id)
         FROM public.publication_drafts d
         WHERE d.store_id=$1 AND d.candidate_id IS NOT NULL AND NOT EXISTS(
                SELECT 1 FROM public.review_storage_outputs b
                JOIN public.review_storage_candidates c USING(candidate_id)
                JOIN public.publication_candidates p
                  ON p.store_id=d.store_id AND p.run_id=d.run_id AND p.candidate_id=c.candidate_id
                  AND p.manifest_hash=c.manifest_hash AND p.manifest_json=c.manifest_json
                  AND p.request_hash=c.request_hash
                WHERE b.candidate_id=d.candidate_id AND c.run_id=d.run_id AND b.name=d.name
                  AND b.mime_type=p.manifest_json::JSONB->'outputs'->d.name->>'mime_type'
                  AND b.access_scope_id='workflow-output:'||d.run_id||'/'||d.name
                  AND b.sha256=d.sha256 AND b.size_bytes=d.size_bytes
                  AND OCTET_LENGTH(b.body)=d.size_bytes AND ENCODE(SHA256(b.body),'hex')=d.sha256)",
    )
    .bind(id)
    .fetch_all(pg)
    .await?;
    ensure!(
        unavailable.iter().all(|(_, absent)| *absent),
        "publication_draft_bytes_missing"
    );
    Ok((data, unavailable.into_iter().map(|(id, _)| id).collect()))
}

// Historical principal reads are audit records, never grants or agent inputs.
// The original policy, run or idea may have been retired since the release.
// Validate the record's own scope even when there is no local row to compare.
fn validate_principal_history(store: &str, data: &Data) -> Result<()> {
    use crate::repos::review_source_access::SourceProvenance;
    use serde::Deserialize;

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Admission<'a> {
        store_id: &'a str,
        admission_id: &'a str,
        run_id: &'a str,
        principal_id: &'a str,
        policy_version: i64,
        sources_json: &'a str,
        admitted_at: &'a str,
    }

    let rows = data
        .get(PRINCIPAL_ADMISSIONS)
        .context("principal_history_missing")?;
    for row in rows {
        let admission = Admission::deserialize(row).context("principal_history_shape")?;
        let run = admission.run_id.parse::<domain::ids::RunId>()?;
        ensure!(
            admission.store_id == store
                && uuid::Uuid::parse_str(admission.admission_id)?.to_string()
                    == admission.admission_id
                && run.to_string() == admission.run_id
                && admission.policy_version >= 0
                && chrono::DateTime::parse_from_rfc3339(admission.admitted_at).is_ok(),
            "principal_history_identity"
        );
        let sources: Vec<SourceProvenance> =
            serde_json::from_str(admission.sources_json).context("principal_history_sources")?;
        super::validate_principal_release(run, admission.principal_id, &sources)?;
        ensure!(
            serde_json::to_string(&sources)? == admission.sources_json,
            "principal_history_provenance"
        );
    }
    Ok(())
}

// Durable pointers and deferred retries must refer to the same immutable
// acceptance on capture, rehearsal and activation. Paths are metadata here.
// The archive reader verifies the owned root, bytes and sidecars before use.
fn validate_archives(store: &str, data: &Data) -> Result<()> {
    let events: std::collections::HashMap<_, _> = data
        .get("publication_acceptances")
        .context("missing_archive_acceptances")?
        .iter()
        .map(|r| (r["event_id"].as_i64(), r))
        .collect();
    for row in data.get(EVENT_ARCHIVES).context("missing_archive_inventory")? {
        let event = row["event_id"].as_i64().context("missing_archive_event")?;
        let source = events.get(&Some(event)).context("unknown_archive_event")?;
        ensure!(
            event > 0
                && row["store_id"] == store
                && row["run_id"] == source["run_id"]
                && row["generation"] == source["generation"]
                && row["candidate_id"] == source["candidate_id"]
                && row["acceptance_hash"] == source["manifest_hash"]
                && row["request_hash"] == source["request_hash"],
            "archive_acceptance_mismatch"
        );
        if let Some(path) = row["archive_path"].as_str() {
            let hash = row["manifest_hash"].as_str().context("missing_archive_digest")?;
            let path = std::path::Path::new(path);
            ensure!(
                path.is_absolute()
                    && !path.components().any(|c| c == std::path::Component::ParentDir)
                    && path.file_name().and_then(std::ffi::OsStr::to_str)
                        == Some(format!("accepted-{event}-{hash}.json").as_str()),
                "archive_path_mismatch"
            );
        }
    }
    Ok(())
}

fn validate_epochs(id: &str, data: &Data) -> Result<()> {
    let epochs = data.get(EPOCHS).context("missing_source_epochs")?;
    let controller = data["publication_guards"].iter().find(|row|
        row["relation"]=="execution_source_controller" && row["identity"]=="1");
    match (epochs.as_slice(), controller) {
        ([], None) => Ok(()),
        ([entry], Some(guard)) => {
            ensure!(entry["store_id"] == id && entry["epoch"] == guard["facts"]["epoch"]
                && entry["rotation"].as_i64().is_some_and(|r| r>0)
                && entry["identity_json"].as_str().is_some_and(|s|
                    serde_json::from_str::<crate::repos::execution_source_scopes::ProcessIdentity>(s)
                        .is_ok_and(|process| process.validate().is_ok())),
                "source_epoch_mismatch");
            uuid::Uuid::parse_str(entry["epoch"].as_str().context("missing_source_epoch")?)?;
            Ok(())
        }
        _ => anyhow::bail!("source_epoch_mismatch"),
    }
}

async fn read_schema(pg: &mut PgConnection, id: &str, schema: &str) -> Result<Data> {
    let mut data = Data::new();
    for name in names() {
        // The PG-only data has no second copy. Retain its original store
        // explicitly so restoring it under a foreign binding fails closed.
        let row = if name == SCHEDULER_REPORTS {
            "CASE WHEN t.monitor_witness IS NULL THEN to_jsonb(t)-'monitor_witness' ELSE to_jsonb(t) END"
        } else if matches!(name, PRINCIPAL_ADMISSIONS | STEWARD_STATE | EVENT_ARCHIVES | CUSTODY | EPOCHS | clock::TABLE) {
            "to_jsonb(t)"
        } else {
            "(to_jsonb(t)-'store_id')"
        };
        let sql = format!("SELECT {row}::text FROM {schema}.{name} t WHERE store_id=$1");
        let records: Vec<String> = sqlx::query_scalar(AssertSqlSafe(sql))
            .bind(id)
            .fetch_all(&mut *pg)
            .await?;
        data.insert(name.into(), sorted(records)?);
    }
    clock::validate(id, &data)?;
    validate_epochs(id, &data)?;
    validate_principal_history(id, &data)?;
    validate_archives(id, &data)?;
    // Every native draft is either private or has a verified durable
    // reference to this exact execution's immutable accepted body.
    let check = format!(
        "WITH expected AS (
          SELECT o.run_id,o.agent_execution_id,n.name,
                 s.output_hashes_json::jsonb->>n.name AS sha256
          FROM {schema}.workflow_output_submission_origins o
          JOIN {schema}.workflow_output_submissions s
            USING(store_id,run_id,stage_execution_id,agent_execution_id)
          CROSS JOIN LATERAL JSONB_ARRAY_ELEMENTS_TEXT(
             o.task_payload_json::jsonb->'postgres_draft_names') n(name)
          WHERE o.store_id=$1
        ), actual AS (
          SELECT run_id,agent_execution_id,name,sha256
          FROM {schema}.publication_drafts WHERE store_id=$1
        )
        SELECT NOT EXISTS((TABLE expected EXCEPT ALL TABLE actual)
                UNION ALL (TABLE actual EXCEPT ALL TABLE expected))
          AND NOT EXISTS(
            SELECT 1 FROM {schema}.publication_drafts d
            WHERE d.store_id=$1 AND NOT EXISTS (
              SELECT 1 FROM {schema}.workflow_output_objects b
              WHERE b.store_id=d.store_id AND b.sha256=d.sha256 AND b.size_bytes=d.size_bytes
                AND ((d.body IS NOT NULL AND OCTET_LENGTH(d.body)=d.size_bytes
                      AND ENCODE(SHA256(d.body),'hex')=d.sha256)
                  OR EXISTS(
                    SELECT 1 FROM {schema}.publication_locations l
                    JOIN {schema}.workflow_output_generations g USING(store_id,run_id,generation)
                    JOIN {schema}.publication_acceptances a USING(store_id,run_id,generation)
                    JOIN {schema}.workflow_output_submissions s
                      ON s.store_id=g.store_id AND s.run_id=g.run_id AND s.agent_execution_id=g.agent_execution_id
                      AND s.stage_execution_id=g.stage_execution_id AND s.expected_generation=g.base_generation
                      AND s.idempotency_key=g.idempotency_key
                    JOIN {schema}.workflow_output_versions v
                      ON v.store_id=g.store_id AND v.run_id=g.run_id AND v.generation=g.generation
                      AND v.name=l.name AND v.sha256=l.sha256
                    JOIN {schema}.publication_candidates c
                      ON c.store_id=a.store_id AND c.run_id=a.run_id AND c.candidate_id=a.candidate_id
                      AND c.request_hash=a.request_hash AND c.manifest_hash=a.manifest_hash
                      AND c.route_epoch=a.route_epoch AND c.idempotency_key=g.idempotency_key
                      AND c.expected_generation=g.base_generation AND c.state='accepted'
                      AND c.manifest_hash=ENCODE(SHA256(CONVERT_TO(c.manifest_json,'UTF8')),'hex')
                      AND c.manifest_json::JSONB->>'run_id'=d.run_id
                      AND c.manifest_json::JSONB->'remote_outputs' ? d.name
                      AND c.manifest_json::JSONB->'outputs'->d.name=JSONB_BUILD_OBJECT('access_scope_id',l.access_scope_id,
                          'sha256',l.sha256,'size_bytes',l.size_bytes,'mime_type',l.mime_type)
                    LEFT JOIN {schema}.publication_settlements z
                      ON z.store_id=g.store_id AND z.run_id=g.run_id AND z.agent_execution_id=g.agent_execution_id
                    WHERE l.store_id=d.store_id AND l.run_id=d.run_id AND l.name=d.name
                      AND l.candidate_id=d.candidate_id AND l.sha256=d.sha256
                      AND l.access_scope_id='workflow-output:'||d.run_id||'/'||d.name
                      AND l.size_bytes=d.size_bytes AND g.agent_execution_id=d.agent_execution_id
                      AND a.candidate_id=d.candidate_id AND a.request_hash=g.request_hash
                      AND a.receipt_json::JSONB=JSONB_BUILD_OBJECT('schema_version',1,'run_id',g.run_id,
                          'generation',g.generation,'candidate_id',d.candidate_id,'manifest_hash',a.manifest_hash,
                          'accepted_at_ms',a.accepted_at_ms)
                      AND ((d.coupled_generation=g.generation AND z.store_id IS NULL)
                        OR (d.coupled_generation IS NULL AND z.generation=g.generation
                          AND z.terminal->'publication'->>'candidate_id'=d.candidate_id
                          AND z.terminal->'publication'->>'manifest_hash'=a.manifest_hash
                          AND z.terminal->'publication'->>'request_hash'=a.request_hash))))))");
    ensure!(
        sqlx::query_scalar::<_, bool>(AssertSqlSafe(check))
            .bind(id)
            .fetch_one(&mut *pg)
            .await?,
        "publication_draft_inventory_mismatch"
    );
    Ok(data)
}

fn sorted(rows: Vec<String>) -> Result<Vec<Value>> {
    let mut values = rows
        .into_iter()
        .map(|s| serde_json::from_str::<Value>(&s))
        .collect::<Result<Vec<_>, _>>()?;
    values.sort_by_cached_key(|v| v.to_string());
    Ok(values)
}

async fn restore_deadline(conn: &mut PgConnection, id: &str) -> Result<i64> {
    sqlx::query_scalar("SELECT deadline_ms FROM review_storage_backup_windows
        WHERE backup_id=$1 AND state='backup_freezing' AND error_code='restore_in_progress'")
        .bind(id).fetch_optional(conn).await?.context("unexpected_restore_window")
}

/// A restarted daemon has committed and pruned its old command prefix. Build
/// the expected live pair from the sealed image, never from arbitrary live
/// guards. The caller compares *all* rows on both sides before releasing it.
pub(in crate::session_store) async fn expect_live_fence(
    conn: &mut PgConnection,
    data: &mut Data,
    backup_id: &str,
    restore_id: &str,
    high: &(i64, String),
) -> Result<bool> {
    use serde_json::json;
    let rows = data
        .get_mut("publication_guards")
        .context("missing_publication_guards")?;
    let mut verified = false;
    let mut rotation = None;
    let changes = 2_i64; // Verification and restore each advance the command frontier once.
    for row in rows.iter_mut() {
        let relation = row["relation"]
            .as_str()
            .context("missing_guard_relation")?
            .to_owned();
        let is_backup = row["identity"] == backup_id;
        let facts = &mut row["facts"];
        match relation.as_str() {
            "review_storage_backup_windows" if is_backup => {
                ensure!(
                    matches!(
                        facts["state"].as_str(),
                        Some("backup_freezing" | "capturing" | "verifying")
                    ),
                    "invalid_restore_window"
                );
                facts["state"] = json!("verified");
                verified = true;
            }
            "review_storage_routes"
                if facts["backend"] == "postgresql_v1" && facts["state"] == "active" =>
            {
                let epoch = facts["epoch"]
                    .as_i64()
                    .and_then(|v| v.checked_add(1))
                    .context("invalid_route_epoch")?;
                facts["epoch"] = json!(epoch);
                facts["state"] = json!("held");
            }
            "execution_source_controller" => {
                let (epoch, pid, identity, scoped): (String, i64, String, bool) = sqlx::query_as(
                    "SELECT e.epoch,(e.identity_json::jsonb->>'pid')::bigint,e.identity_json,
                         EXISTS (SELECT 1 FROM public.publication_guards s
                          WHERE s.store_id=e.store_id AND s.relation='execution_source_scopes')
                     FROM public.execution_source_epochs e
                     JOIN public.publication_guards c ON c.store_id=e.store_id
                        AND c.relation='execution_source_controller' AND c.identity='1'
                        AND c.facts->>'epoch'=e.epoch
                     WHERE e.store_id=current_setting('chainworks.store_id')",
                )
                .fetch_one(&mut *conn)
                .await?;
                if facts["epoch"] != epoch {
                    // ScopeController::start is the sole rotation. Never adopt
                    // a grant from another controller or write back an old one.
                    uuid::Uuid::parse_str(&epoch)?;
                    ensure!(
                        pid == i64::from(std::process::id()) && !scoped,
                        "unexpected_restore_controller"
                    );
                    // A native rotation must advance the sealed PostgreSQL
                    // ordinal exactly once, with the original epoch as parent.
                    rotation = Some((facts["epoch"].clone(), epoch.clone(), identity));
                    facts["epoch"] = json!(epoch);
                }
            }
            _ => {}
        }
    }
    ensure!(verified, "missing_verified_backup_guard");
    rows.push(
        json!({"relation":"review_storage_backup_windows","identity":restore_id,
                     "facts":{"state":"backup_freezing","deadline_ms":restore_deadline(conn,restore_id).await?}}),
    );
    rows.sort_by_cached_key(|v| v.to_string());
    let restarted = rotation.is_some();
    if let Some((prior,epoch,identity)) = rotation {
        let [entry] = data.get_mut(EPOCHS).context("missing_source_epochs")?.as_mut_slice() else {
            anyhow::bail!("missing_source_epoch");
        };
        ensure!(entry["epoch"] == prior,"source_epoch_mismatch");
        let next = entry["rotation"].as_i64().and_then(|v| v.checked_add(1)).context("invalid_source_rotation")?;
        entry["rotation"]=json!(next);
        entry["prior_epoch"]=prior;
        entry["epoch"]=json!(epoch);
        entry["identity_json"]=json!(identity);
    }
    let cursor = data
        .get_mut("execution_frontiers")
        .and_then(|values| values.first_mut())
        .context("missing_execution_frontier")?;
    let minimum = cursor["applied_seq"]
        .as_i64()
        .and_then(|v| v.checked_add(changes))
        .context("invalid_execution_frontier")?;
    // Transient reader pin acquisition and release can also advance the
    // cursor. Neither side may retain a changed pin or any extra guard.
    ensure!(
        high.0 >= minimum && cursor["token"] != high.1,
        "restore_frontier_diverged"
    );
    *cursor = json!({"applied_seq":high.0,"token":high.1});
    Ok(restarted)
}

/// Validate the sealed graph independently of the destination. Both the

/// original projection check and a detached restore require these links.
pub(in crate::session_store) fn settlements(data: &Data) -> Result<Vec<(&Value, &Value, &Value)>> {
    let mut verified = Vec::new();
    let mut receipts = std::collections::BTreeMap::new();
    let mut sealed = std::collections::BTreeMap::new();
    for row in data
        .get("workflow_output_submissions")
        .context("missing_submission_table")?
    {
        let key = (row["run_id"].as_str(), row["agent_execution_id"].as_str());
        ensure!(receipts.insert(key, row).is_none(), "duplicate_submission");
    }
    for origin in data
        .get("workflow_output_submission_origins")
        .context("missing_origin_table")?
    {
        let key = (
            origin["run_id"].as_str(),
            origin["agent_execution_id"].as_str(),
        );
        let row = receipts.remove(&key).context("missing_submission")?;
        let task: Value = serde_json::from_str(
            origin["task_payload_json"]
                .as_str()
                .context("missing_task")?,
        )?;
        // Imported fixture origins predate native seals. All native origins
        // cover the complete list of names, including the empty list.
        if task.get("submission_receipt_sha256").is_some()
            || task.get("postgres_draft_names").is_some()
        {
            crate::repos::workflow_outputs::verify_private_submission(row, origin)?;
            sealed.insert(key, (origin, row));
        }
    }
    use crate::repos::agent_execution_runtime_receipts::{default_runtime_receipt_id, original_identity};
    let mut prompts = std::collections::HashMap::new();
    let mut attempts = std::collections::HashMap::new();
    let mut outcomes = std::collections::HashMap::new();
    for row in data.get("publication_guards").context("missing_publication_guards")? {
        let index = match row["relation"].as_str() {
            Some("control_agent_execution_runtime_receipts") => &mut prompts,
            Some("control_agent_executions") => &mut attempts,
            Some("control_agent_execution_runtime_facts") => &mut outcomes,
            _ => continue,
        };
        let id = row["identity"].as_str().context("missing_agent_record_key")?;
        ensure!(index.insert(id, &row["facts"]).is_none(), "duplicate_agent_record_key");
    }
    for row in data
        .get("publication_settlements")
        .context("missing_publication_settlements")?
    {
        let key = (row["run_id"].as_str(), row["agent_execution_id"].as_str());
        let (origin, receipt) = sealed.remove(&key).context("unsealed_native_publication")?;
        let terminal = &row["terminal"];
        let claim = &terminal["claim"];
        ensure!(
            claim["run_id"] == row["run_id"]
                && claim["agent_execution_id"] == row["agent_execution_id"]
                && claim["stage_execution_id"] == origin["stage_execution_id"]
                && claim["source_work_item_id"] == origin["source_work_item_id"]
                && terminal["facts"]["agent_execution_id"] == row["agent_execution_id"]
                && terminal["facts"]["valid_required_outputs"] == true,
            "publication_settlement_identity"
        );
        let id = row["agent_execution_id"].as_str().context("missing_settled_agent")?;
        let agent = attempts.get(id).context("missing_completed_attempt")?;
        let runtime = outcomes.get(id).context("missing_completed_outcome")?;
        let completed:chrono::DateTime<chrono::Utc> =
            serde_json::from_value(terminal["completed_at"].clone())?;
        ensure!(
            agent["id"] == id && agent["stage_execution_id"] == claim["stage_execution_id"]
                && agent["lifecycle_status"] == "completed" && agent["status"].is_null()
                && agent["completed_at"] == completed.to_rfc3339()
                && runtime["agent_execution_id"] == id && runtime["valid_required_outputs"] == 1
                && runtime["output_settlement"] == terminal["facts"]["output_settlement"]
                && runtime["failure_kind"] == terminal["facts"]["failure_kind"],
            "publication_agent_mismatch"
        );
        if !terminal["receipt"].is_null() {
            let saved: domain::agent::AgentExecutionRuntimeReceiptRecord =
                serde_json::from_value(terminal["receipt"].clone())?;
            let agent = saved.agent_execution_id;
            let prompt = prompts.get(original_identity(agent).as_str()).context("missing_prompt_guard")?;
            ensure!(
                row["agent_execution_id"] == agent.to_string()
                    && prompt["agent_execution_id"] == row["agent_execution_id"]
                    && prompt["prompt_kind"] == "original" && prompt["turn_index"] == 0
                    && prompt["runtime_receipt_id"] == default_runtime_receipt_id(agent, "original", 0),
                "publication_prompt_identity"
            );
        }
        verified.push((row, origin, receipt));
    }
    Ok(verified)
}

pub(in crate::session_store) async fn restore(
    pg: &mut PgConnection,
    id: &str,
    data: &Data,
    temporary: bool,
) -> Result<()> {
    let schema = if temporary { "pg_temp" } else { "public" };
    clock::validate(id, data)?;
    validate_epochs(id, data)?;
    validate_principal_history(id, data)?;
    validate_archives(id, data)?;
    scheduler::validate_snapshot(id, data)?;
    ensure!(
        data.get(CUSTODY).is_some_and(|rows| rows.iter().all(|row| row["store_id"] == id)),
        "custody_restore_store_mismatch"
    );
    ensure!(
        data.get(STEWARD_STATE)
            .is_some_and(|rows| rows.iter().all(|row| row["store_id"] == id)),
        "steward_restore_store_mismatch"
    );
    for table in names() {
        let cols = TABLES.iter().find(|t| t.remote == table).map_or(
            if table == EPOCHS {
                "rotation,prior_epoch,epoch,identity_json"
            } else if table == CUSTODY {
                "scope_id,controller_epoch,controller_identity_json,lifetime_label,runtime_root,custody_key,attempts,next_attempt_at,prepared_at,runtime_layout_json,execution_facts_json,observation_json,observed_at,completed_at"
            } else if table == clock::TABLE {
                "revision,sample_id,boot_id,baseline_generation,sample_state,monotonic_ms,observed_at_wall_clock,wall_clock_iso8601,clock_skew_ms,created_at,prior_digest,digest"
            } else if table == SCHEDULER_REPORTS {
                "revision,receipt_id,snapshot,summaries,wait_ms,operation,service,monitor_witness"
            } else if table == EVENT_ARCHIVES {
                "event_id,run_id,generation,candidate_id,acceptance_hash,request_hash,next_attempt_ms,archive_path,manifest_hash,verified_at_ms"
            } else if table == STEWARD_STATE {
                "state_key,state_value,updated_at"
            } else if table == PRINCIPAL_ADMISSIONS {
                "admission_id,run_id,principal_id,policy_version,sources_json,admitted_at"
            } else if table == "publication_guards" {
                "relation,identity,facts"
            } else if table == "publication_drafts" {
                "run_id,agent_execution_id,name,sha256,size_bytes,body,candidate_id,coupled_generation"
            } else if table == "publication_settlements" {
                "run_id,agent_execution_id,generation,terminal"
            } else {
                "applied_seq,token"
            },
            |t| t.columns,
        );
        let sql = format!(
            "INSERT INTO {schema}.{table}(store_id,{cols})
             SELECT $1,{cols} FROM jsonb_populate_recordset(NULL::{schema}.{table},$2::jsonb)"
        );
        for chunk in data[table].chunks(128) {
            sqlx::query(AssertSqlSafe(sql.as_str()))
                .bind(id)
                .bind(serde_json::to_string(chunk)?)
                .execute(&mut *pg)
                .await?;
        }
    }
    if temporary {
        for (name, rows) in read_schema(pg, id, schema).await? {
            ensure!(
                data.get(&name) == Some(&rows),
                "execution_temporary_restore_mismatch"
            );
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
