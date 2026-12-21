-- Match the same durable attempt boundaries as recipient_policy. Every
-- matching old denial is inherited unless this recipient has an explicit
-- grant of that name. A terminal success can still precede a targeted retry.
WITH requested AS (
    SELECT r.agent_execution_id, r.stage_execution_id
    FROM JSONB_TO_RECORDSET($6::JSONB) AS r(agent_execution_id TEXT, stage_execution_id TEXT)
)
SELECT old.agent_execution_id,
       (os.facts->>'stage_id'=ns.facts->>'stage_id'
        AND (os.facts->>'iteration')::BIGINT=(ns.facts->>'iteration')::BIGINT
        AND ((os.identity=ns.identity AND COALESCE(a.facts->>'status' = ANY(ARRAY[
                    'failed','cancelled','interrupted','abandoned','superseded']), FALSE))
            OR ((ns.facts->>'attempt_number')::BIGINT>(os.facts->>'attempt_number')::BIGINT
                AND EXISTS (SELECT 1 FROM public.publication_guards r
                      WHERE r.store_id=$1 AND r.relation='control_retry_stage_execution_authorities'
                        AND r.facts->>'run_id'=$2 AND r.facts->>'target_stage_execution_id'=ns.identity))))
FROM requested old
JOIN public.publication_guards a
  ON a.store_id=$1 AND a.relation='control_agent_executions' AND a.identity=old.agent_execution_id
 AND a.facts->>'id'=a.identity AND a.facts->>'stage_execution_id'=old.stage_execution_id
 AND a.facts->>'agent_id'=$3
JOIN public.publication_guards os
  ON os.store_id=$1 AND os.relation='stage_executions' AND os.identity=old.stage_execution_id
 AND os.facts->>'id'=os.identity AND os.facts->>'run_id'=$2
JOIN public.publication_guards ns
  ON ns.store_id=$1 AND ns.relation='stage_executions' AND ns.identity=$4
 AND ns.facts->>'id'=ns.identity AND ns.facts->>'run_id'=$2
JOIN public.publication_guards n
  ON n.store_id=$1 AND n.relation='agent_executions' AND n.identity=$5
 AND n.facts->>'id'=n.identity AND n.facts->>'stage_execution_id'=ns.identity
 AND n.facts->>'agent_id'=$3
