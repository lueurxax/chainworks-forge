SELECT c.facts::text,w.payload_json,w.attempt_count
FROM public.publication_guards c
JOIN public.work_items w ON w.store_id=c.store_id AND w.run_id=$2 AND w.id=$3
JOIN public.work_item_completions r ON r.store_id=w.store_id AND r.work_item_id=w.id
  AND r.attempt_count=w.attempt_count AND r.run_id=w.run_id AND r.kind=w.kind
JOIN public.run_progress p ON p.store_id=c.store_id AND p.run_id=w.run_id
WHERE c.store_id=$1 AND c.relation='control_workflow_transition_cursors' AND c.identity=$2
  AND w.status='completed' AND w.kind='advance_run' AND w.stage_id IS NULL AND r.stage_id IS NULL
  AND w.last_error IS NULL AND p.run_status='running' AND p.current_state=$4
  AND p.completed_at IS NULL
  AND NOT EXISTS (SELECT 1 FROM public.publication_guards q
    WHERE q.store_id=$1 AND q.facts->>'run_id'=$2
      AND ((q.relation IN ('control_stage_executions','stage_executions') AND q.facts->>'stage_id'=$4)
        OR q.relation='control_approval_inbox'
        OR (q.relation='control_artifact_contract_overrides' AND q.facts->>'active'='1')
        OR (q.relation='control_retry_stage_execution_authorities' AND q.facts->>'authority_state'='active')))
FOR SHARE OF c,w,r FOR UPDATE OF p
