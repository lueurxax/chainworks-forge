-- Resolve membership through both producer and scheduler identities. The
-- historical P017 run list also includes lead-owned mediation attempts.
WITH guards AS NOT MATERIALIZED (
    SELECT identity, relation, facts FROM public.publication_guards WHERE store_id=$1
), members AS (
    SELECT DISTINCT g.identity
    FROM guards g
    WHERE g.relation IN ('control_agent_executions','control_scheduler_agents','agent_executions')
      AND ($4::text IS NULL OR g.identity=$4)
      AND ($5::text IS NULL OR g.facts->>'stage_execution_id'=$5)
      AND ($6::text IS NULL OR EXISTS(
          SELECT 1 FROM guards st WHERE st.relation IN ('stage_executions','control_stage_executions')
            AND st.identity=g.facts->>'stage_execution_id' AND st.facts->>'run_id'=$6)
        OR (NOT $7 AND g.facts->>'owner_kind'='lead_conflict_mediation' AND EXISTS(
          SELECT 1 FROM guards m WHERE m.relation='control_lead_conflict_mediations'
            AND m.identity=g.facts->>'lead_mediation_record_id' AND m.facts->>'run_id'=$6)))
)
SELECT k.identity,
    CASE WHEN k.identity IS NULL THEN ARRAY(
        SELECT (to_jsonb(w) || jsonb_build_object('status',
            CASE WHEN w.status='completion_pending' THEN 'running' ELSE w.status END))::text
        FROM public.work_items w
        WHERE w.store_id=$1 AND w.run_id=$6 AND w.kind='invoke_agent'
          AND $5 IS NOT NULL AND w.payload_json::jsonb->>'stage_execution_id'=$5
        ORDER BY w.created_at COLLATE "C",w.queue_rowid
    ) END AS invocations,
    (a.facts || jsonb_build_object('status',a.facts->'lifecycle_status'))::text AS execution,
    f.facts::text AS runtime,
    (a.facts->>'id'=k.identity AND sc.facts->>'id'=k.identity
      AND a.facts->'stage_execution_id'=sc.facts->'stage_execution_id'
      AND a.facts->'provider'=sc.facts->'provider' AND a.facts->'model'=sc.facts->'model'
      AND (f.identity IS NULL OR f.facts->>'agent_execution_id'=k.identity)
      AND (a.facts->>'status' IS NOT DISTINCT FROM
        CASE WHEN a.facts->>'lifecycle_status' IN ('running','completed') THEN NULL
             ELSE a.facts->>'lifecycle_status' END)
      AND CASE WHEN a.facts->>'lifecycle_status'='running'
          THEN live.facts->>'id'=k.identity AND live.facts->>'status'='running'
            AND live.facts->'stage_execution_id'=a.facts->'stage_execution_id'
            AND live.facts->'agent_id'=a.facts->'agent_id'
            AND live.facts->'owner_id'=a.facts->'owner_id'
            AND live.facts->'owner_kind'=a.facts->'owner_kind'
            AND live.facts->'completed_at'=a.facts->'completed_at'
          ELSE live.identity IS NULL END
      AND ($6 IS NULL OR (
          (st.facts->>'id'=st.identity AND c.facts->>'id'=st.identity
            AND st.facts->>'run_id'=$6 AND c.facts->>'run_id'=$6)
          OR (NOT $7 AND a.facts->>'owner_kind'='lead_conflict_mediation'
            AND m.facts->>'id'=m.identity AND m.facts->>'run_id'=$6)))
    ) IS TRUE AS matches
FROM public.session_stores s JOIN public.execution_frontiers t USING(store_id)
CROSS JOIN (SELECT identity FROM members UNION ALL SELECT NULL::text) k
LEFT JOIN guards a ON a.relation='control_agent_executions' AND a.identity=k.identity
LEFT JOIN guards sc ON sc.relation='control_scheduler_agents' AND sc.identity=k.identity
LEFT JOIN guards live ON live.relation='agent_executions' AND live.identity=k.identity
LEFT JOIN guards f ON f.relation='control_agent_execution_runtime_facts' AND f.identity=k.identity
LEFT JOIN guards st ON st.relation='stage_executions' AND st.identity=a.facts->>'stage_execution_id'
LEFT JOIN guards c ON c.relation='control_stage_executions' AND c.identity=st.identity
LEFT JOIN guards m ON m.relation='control_lead_conflict_mediations' AND m.identity=a.facts->>'lead_mediation_record_id'
WHERE s.store_id=$1 AND s.import_sha256=$2 AND t.applied_seq >= $3
  AND current_setting('synchronous_commit')='on'
  AND ($5 IS NULL OR $6 IS NULL OR EXISTS(
       SELECT 1 FROM guards x JOIN guards y USING(identity)
       WHERE x.relation='stage_executions' AND x.identity=$5 AND x.facts->>'id'=$5
         AND x.facts->>'run_id'=$6 AND y.relation='control_stage_executions'
         AND y.facts @> (x.facts-'rowid')))
  AND NOT EXISTS (SELECT 1 FROM guards WHERE relation='review_source_quarantine')
ORDER BY (a.facts->>'started_at') COLLATE "C", k.identity
