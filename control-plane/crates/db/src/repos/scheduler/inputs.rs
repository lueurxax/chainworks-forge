//! One statement snapshot for pending work, active agents, quota, commands and host epoch.
use super::*;
use futures_util::TryStreamExt;
use sqlx::PgConnection;

#[derive(serde::Deserialize)]
struct Observations {
    agents: Vec<(bool, Option<String>, Option<String>)>,
    quota: Vec<(String, Option<String>)>,
    commands: Vec<(String, String, String)>,
    epoch: Option<String>,
}

pub(super) async fn load(
    pg: &mut PgConnection,
    store: &str,
    now: DateTime<Utc>,
) -> Result<(
    Vec<PendingInvokeAgentWork>,
    ActiveCounts,
    Option<String>,
    Option<String>,
)> {
    let now = now.to_rfc3339();
    let (pending, mut active, observations) = sample(pg, store, &now).await?;

    // Claimed work and active executions overlap. Preserve each capacity
    // dimension's high-water count independently, including unscoped work.
    let mut agents = ActiveCounts::default();
    for (matched, run, provider) in observations.agents {
        anyhow::ensure!(matched, "active scheduler agent metadata missing");
        count(&mut agents, run, provider.filter(|name| !name.is_empty()));
    }
    active.global = active.global.max(agents.global);
    merge_max(&mut active.by_run, agents.by_run);
    merge_max(&mut active.by_provider, agents.by_provider);
    for (provider, model) in observations.quota {
        if !provider.is_empty() {
            active
                .provider_quota_wait_scopes
                .insert(provider_quota_wait_scope_key(&provider, model.as_deref()));
        }
    }
    Ok((
        pending,
        active,
        command_latency_json(observations.commands)?,
        observations.epoch,
    ))
}

fn count(active: &mut ActiveCounts, run: Option<String>, provider: Option<String>) {
    active.global += 1;
    if let Some(run) = run {
        *active.by_run.entry(run).or_default() += 1;
    }
    if let Some(provider) = provider {
        *active.by_provider.entry(provider).or_default() += 1;
    }
}

fn merge_max(counts: &mut BTreeMap<String, i64>, other: BTreeMap<String, i64>) {
    for (key, count) in other {
        let entry = counts.entry(key).or_default();
        *entry = (*entry).max(count);
    }
}

async fn sample(
    pg: &mut PgConnection,
    store: &str,
    now: &str,
) -> Result<(Vec<PendingInvokeAgentWork>, ActiveCounts, Observations)> {
    // The operator transaction also locks progress and allocates its wake.
    // Read the pending queue and the execution metadata together even at
    // READ COMMITTED. The metadata row appears once, including on idle runs.
    let mut rows = sqlx::query_as::<_, (String, Option<String>, String, bool, bool)>(
        r#"WITH guards AS NOT MATERIALIZED (
               SELECT relation, identity, facts FROM public.publication_guards WHERE store_id = $1
           ), commands AS (
               SELECT facts->>'command_type' AS command_type, facts->>'created_at' AS created_at,
                      facts->>'completed_at' AS completed_at
               FROM guards
               WHERE relation = 'control_command_journal' AND facts->>'completed_at' IS NOT NULL
                 AND facts->>'command_type' IN ('ApproveStage', 'RetryStage', 'CancelRun')
               ORDER BY (facts->>'completed_at') COLLATE "C" DESC, identity COLLATE "C"
               LIMIT $3
           ), sample AS (
           SELECT json_build_object(
               'agents', COALESCE((
                   SELECT json_agg(json_build_array(
                       a.identity IS NOT NULL, s.facts->>'run_id', a.facts->>'provider_family'))
                   FROM guards live
                   LEFT JOIN guards a ON a.relation = 'control_scheduler_agents' AND a.identity = live.identity
                   LEFT JOIN guards s ON s.relation = 'stage_executions'
                                     AND s.identity = a.facts->>'stage_execution_id'
                   WHERE live.relation = 'agent_executions' AND live.facts->>'status' = 'running'
               ), '[]'::json),
               'quota', COALESCE((
                   SELECT json_agg(json_build_array(
                       COALESCE(a.facts->>'provider_family', a.facts->>'provider'), a.facts->>'model'))
                   FROM guards l
                   JOIN guards a ON a.relation = 'control_scheduler_agents'
                                AND a.identity = l.facts->>'agent_execution_id'
                   WHERE l.relation = 'control_agent_retry_budget_ledger'
                     AND l.facts->>'failure_kind' = 'provider_quota'
                     AND l.facts->>'normal_budget_consumed' = '0'
                     AND l.facts->>'state' = 'waiting_for_reset'
                     AND (l.facts->>'retry_after') COLLATE "C" > $2
               ), '[]'::json),
               'commands', COALESCE((
                   SELECT json_agg(json_build_array(command_type, created_at, completed_at)) FROM commands
               ), '[]'::json),
               'epoch', (
                   SELECT identity FROM guards WHERE relation = 'control_host_interruption_epochs'
                   ORDER BY (facts->>'started_at') COLLATE "C" DESC,
                            (facts->>'created_at') COLLATE "C" DESC, identity COLLATE "C"
                   LIMIT 1
               )
           )::text AS observation
           ), stream AS (
               SELECT observation AS payload, NULL::text AS run_id, ''::text AS scheduled_at,
                      FALSE AS running, TRUE AS metadata, 0::bigint AS queue_rowid
               FROM sample
               UNION ALL
               SELECT payload_json, run_id, scheduled_at, status='running', FALSE, queue_rowid
               FROM public.work_items
               WHERE store_id=$1 AND kind='invoke_agent'
                 AND (status='running' OR (status='pending' AND scheduled_at COLLATE "C" <= $2))
           )
           SELECT payload,run_id,scheduled_at,running,metadata FROM stream
           ORDER BY metadata DESC,scheduled_at COLLATE "C",queue_rowid"#,
    )
    .bind(store)
    .bind(now)
    .bind(COMMAND_LATENCY_OBSERVATION_LIMIT)
    .fetch(pg);
    let mut pending = Vec::new();
    let mut active = ActiveCounts::default();
    let mut sample = None;
    while let Some((payload, run, scheduled, running, metadata)) = rows
        .try_next()
        .await
        .context("read PostgreSQL scheduler work")?
    {
        if metadata {
            anyhow::ensure!(sample.is_none(), "duplicate scheduler metadata");
            sample = Some(serde_json::from_str(&payload).context("decode PostgreSQL scheduler observations")?);
            continue;
        }
        let item = parse_invoke_agent_work(&payload, run, &scheduled)?;
        if running {
            if item.requires_xcode_mcp {
                active.xcode_mcp += 1;
            }
            count(&mut active, item.run_id, item.provider_family);
        } else {
            pending.push(item);
        }
    }
    Ok((pending, active, sample.context("missing scheduler observations")?))
}
