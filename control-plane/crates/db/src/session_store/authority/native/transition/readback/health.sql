WITH g AS NOT MATERIALIZED (
    SELECT identity,relation,facts FROM public.publication_guards WHERE store_id=$1
), active AS (
    SELECT COALESCE(s.facts->>'provider_family',s.facts->>'provider','unknown') AS family,
           s.identity IS NOT NULL AS covered
    FROM g a LEFT JOIN g s ON s.identity=a.identity AND s.relation='control_scheduler_agents'
    WHERE a.relation='agent_executions' AND a.facts->>'status'='running'
), families AS (
    SELECT family,count(*) AS sessions FROM active GROUP BY family
)
SELECT COALESCE((SELECT jsonb_agg(jsonb_build_object('runtimeFamily',family,'activeSessions',sessions)
             ORDER BY family COLLATE "C") FROM families),'[]'::jsonb)::text,
    (SELECT count(*) FROM active),
    (SELECT count(*) FROM g WHERE relation='control_hot_read_circuit_states' AND facts->>'circuit_status'='open'),
    (SELECT count(*) FROM g WHERE relation='control_side_effects' AND facts->>'status' IN
        ('prepared','executing','externally_observed','needs_reconciliation','conflict','unrecoverable')),
    (SELECT count(*) FROM g WHERE relation='control_agent_work_continuations' AND facts->>'status' NOT IN
        ('succeeded','no_progress','failed','cancelled')),
    NOT EXISTS (SELECT 1 FROM active WHERE NOT covered)
