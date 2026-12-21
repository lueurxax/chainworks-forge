-- Re-evaluate the exact invocation set after acquiring the run and stage
-- locks. A second attempt, changed body, pending sibling or missing receipt
-- invalidates the settlement computed by the orchestrator.
WITH expected AS (
    SELECT * FROM jsonb_to_recordset($5::jsonb) AS w(id text, attempt_count bigint, payload_json text)
), claimed AS (
    SELECT w.id, w.payload_json, w.attempt_count, w.status,
        w.payload_json::jsonb->'p058_claimed'->>'agent_execution_id' AS agent
    FROM public.work_items w
    WHERE w.store_id=$1 AND w.run_id=$2 AND w.kind='invoke_agent'
      AND w.payload_json::jsonb->>'stage_execution_id'=$3
    ORDER BY w.id FOR SHARE
), checked AS (
    SELECT w.id
    FROM claimed w JOIN expected e USING(id,attempt_count,payload_json)
    JOIN public.work_item_completions c ON c.store_id=$1 AND c.work_item_id=w.id
      AND c.kind='invoke_agent' AND c.attempt_count=w.attempt_count AND c.run_id=$2
      AND c.agent_execution_id=w.agent
    JOIN public.publication_settlements z ON z.store_id=$1 AND z.run_id=$2
      AND z.agent_execution_id=w.agent AND z.terminal->'claim'->>'source_work_item_id'=w.id
      AND z.terminal->'claim'->>'stage_execution_id'=$3
    JOIN public.publication_guards a ON a.store_id=$1 AND a.relation='control_agent_executions'
      AND a.identity=w.agent AND a.facts->>'stage_execution_id'=$3
      AND a.facts->>'lifecycle_status'='completed'
      AND (a.facts->>'completed_at')::timestamptz=(z.terminal->>'completed_at')::timestamptz
    JOIN public.publication_guards f ON f.store_id=$1 AND f.relation='control_agent_execution_runtime_facts'
      AND f.identity=w.agent AND f.facts->>'agent_execution_id'=w.agent
      AND f.facts->'valid_required_outputs'='1'::jsonb AND f.facts->>'failure_kind' IS NULL
      AND f.facts->>'output_settlement'=z.terminal->'facts'->>'output_settlement'
      AND f.facts->>'output_settlement' IN ('valid_outputs_from_completed_execution',
        'valid_outputs_from_failed_execution','valid_outputs_from_repair')
    WHERE w.status='completed'
    FOR SHARE OF c,z,a,f
)
SELECT (SELECT count(*) FROM checked)=(SELECT count(*) FROM claimed)
   AND (SELECT count(*) FROM checked)=(SELECT count(*) FROM expected)
   AND EXISTS (SELECT 1 FROM checked WHERE 'advance-after-invoke:' || id=$4)
