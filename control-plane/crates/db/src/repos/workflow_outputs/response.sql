-- Match the previously issued running attempt, including the rotated session.
-- A completed attempt can only reach the immutable replay branch below.
SELECT r.facts->>'idea_id'
FROM public.work_items w
JOIN public.publication_guards r ON r.store_id=w.store_id AND r.relation='runs'
    AND r.identity=w.run_id AND r.facts->>'id'=r.identity AND r.facts->>'context_version' IS NULL
    AND r.facts->>'cancellation_requested_at' IS NULL
    AND r.facts->'context_valid'='1'::jsonb AND r.facts ? 'context_version'
JOIN public.publication_guards s ON s.store_id=w.store_id AND s.relation='control_run_snapshots'
    AND s.identity=w.run_id AND s.facts->>'id'=w.run_id AND s.facts->'versioned_api'='1'::jsonb
    AND s.facts->>'workflow_snapshot_hash'=r.facts->>'workflow_snapshot_hash'
    AND s.facts->>'workflow_snapshot_hash'=encode(sha256(convert_to(s.facts->>'workflow_snapshot_json','UTF8')),'hex')
    AND s.facts->>'catalog_snapshot_hash'=r.facts->>'catalog_snapshot_hash'
    AND s.facts->>'catalog_snapshot_hash'=encode(sha256(convert_to(s.facts->>'catalog_snapshot_json','UTF8')),'hex')
    AND (s.facts->>'workflow_snapshot_json')::jsonb #>> '{workflow,review_context_contract_version}' IS NULL
JOIN public.publication_guards a ON a.store_id=w.store_id AND a.relation='control_agent_executions'
    AND a.identity=$6 AND a.facts->>'id'=a.identity AND a.facts->>'stage_execution_id'=$7
    AND a.facts->>'session_generation_id'=$8 AND a.facts->>'agent_id'=w.payload_json::jsonb->>'agent_id'
JOIN public.publication_guards c ON c.store_id=w.store_id AND c.relation='control_artifact_source_generation_claims' AND c.facts->'superseded'='0'::jsonb
    AND c.facts->>'run_id'=w.run_id AND c.facts->>'source_work_item_id'=w.id
    AND c.facts->>'agent_execution_id'=a.identity AND c.facts->>'stage_execution_id'=$7
    AND c.facts->>'current_session_generation_id'=$8
WHERE w.store_id=$1 AND w.run_id=$2 AND w.id=$3 AND w.kind='invoke_agent'
  AND w.attempt_count=$4 AND w.payload_json=$5 AND w.stage_id=$9
  AND ((w.status='running' AND EXISTS (SELECT 1 FROM public.publication_guards v
        WHERE v.store_id=w.store_id AND v.relation='artifact_source_generation_claims'
          AND v.facts->>'agent_execution_id'=a.identity AND v.facts->>'run_id'=w.run_id
          AND v.facts->>'source_work_item_id'=w.id AND v.facts->>'current_session_generation_id'=$8
          AND v.facts->>'claim_state'='active' AND v.facts->>'closed_at' IS NULL))
    OR (w.status='completed'
       AND EXISTS (SELECT 1 FROM public.publication_settlements z
        WHERE z.store_id=w.store_id AND z.run_id=w.run_id AND z.agent_execution_id=a.identity
          AND z.terminal->'claim'->>'source_work_item_id'=w.id)))
  AND NOT EXISTS (SELECT 1 FROM public.publication_guards g WHERE g.store_id=w.store_id AND (
    (g.relation IN ('execution_source_scopes','host_interruption_affected_executions')
        AND g.facts->>'agent_execution_id'=a.identity)
    OR (g.relation IN ('control_review_assignment_bindings','control_review_context_snapshots',
        'control_review_scope_plans','control_review_item_revisions')
        AND g.facts->>'run_id'=w.run_id)))
FOR SHARE OF w,a,c,r,s
