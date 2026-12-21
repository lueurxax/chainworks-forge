-- An idle manual gate already has its wake-up condition. Only a decision,
-- cancellation or expiry can move it forward. A stale historical attempt
-- must never mask recovery of a newer attempt at the same stage.
SELECT EXISTS (
    SELECT 1
      FROM public.publication_guards r
      CROSS JOIN LATERAL (
          SELECT s.identity, s.facts
            FROM public.publication_guards s
           WHERE s.store_id = r.store_id AND s.relation = 'stage_executions'
             AND s.facts->>'run_id' = r.identity AND s.facts->>'stage_id' = r.facts->>'current_state'
           ORDER BY (s.facts->>'rowid')::BIGINT DESC
           LIMIT 1
      ) current_stage
      JOIN public.publication_guards a ON a.store_id = r.store_id
       AND a.relation = 'control_approvals' AND a.facts->>'id' = a.identity
       AND a.facts->>'run_id' = r.identity AND a.facts->>'stage_id' = r.facts->>'current_state'
       AND a.facts->>'decision' IN ('requested', 'pending') AND a.facts->>'decided_at' IS NULL
       AND (a.facts->>'expires_at' IS NULL OR (a.facts->>'expires_at')::TIMESTAMPTZ > CURRENT_TIMESTAMP)
      LEFT JOIN public.publication_guards link ON link.store_id = r.store_id
       AND link.relation = 'workflow_gate_approval_attempts' AND link.identity = a.identity
     WHERE r.store_id = $1 AND r.relation = 'runs' AND r.identity = $2 AND r.facts->>'id' = r.identity
       AND r.facts->>'status' = 'waiting_approval' AND r.facts->>'cancellation_requested_at' IS NULL
       AND current_stage.facts->>'status' = 'waiting_approval'
       AND current_stage.facts->>'stage_type' = 'manual_gate'
       AND current_stage.facts->>'completed_at' IS NULL
       AND (link.identity IS NULL OR link.facts->>'stage_execution_id' = current_stage.identity)
)
