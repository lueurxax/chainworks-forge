-- Check the exact same edges in the scoped submission transaction, without
-- expanding unrelated runs or trusting the provider to name its dependencies.
WITH reached AS (
    SELECT UNNEST($3::BIGINT[]) AS generation
), generation AS (
    SELECT g.generation, g.stage_execution_id, g.agent_execution_id,
           g.base_generation, g.inputs_json, g.idempotency_key, g.request_hash
    FROM reached r JOIN public.workflow_output_generations g
      ON g.store_id=$1 AND g.run_id=$2 AND g.generation=r.generation
), producer AS (
    SELECT DISTINCT agent_execution_id, stage_execution_id FROM generation
    WHERE agent_execution_id IS NOT NULL
)
SELECT JSONB_BUILD_ARRAY('generation',g.generation,g.stage_execution_id,g.agent_execution_id,
                         g.base_generation,g.inputs_json,g.idempotency_key,g.request_hash,
                         s.facts->>'stage_id',a.facts->>'agent_id')::TEXT
FROM generation g
JOIN public.publication_guards s
  ON s.store_id=$1 AND s.relation='stage_executions' AND s.identity=g.stage_execution_id
 AND s.facts->>'id'=s.identity AND s.facts->>'run_id'=$2
LEFT JOIN public.publication_guards a
  ON a.store_id=$1 AND a.relation='control_agent_executions' AND a.identity=g.agent_execution_id
 AND a.facts->>'id'=a.identity AND a.facts->>'stage_execution_id'=s.identity
UNION ALL
SELECT JSONB_BUILD_ARRAY('provenance',p.generation,p.name,p.kind,p.source_generation,p.source_sha256,p.basis_json)::TEXT
FROM reached r JOIN public.workflow_output_input_provenance p
  ON p.store_id=$1 AND p.run_id=$2 AND p.generation=r.generation
UNION ALL
SELECT CASE WHEN a.facts->>'admission_id'=a.identity
            THEN JSONB_BUILD_ARRAY('release',a.identity,a.facts->>'recipient_json',
                 (a.facts->>'policy_version')::BIGINT,a.facts->>'sources_json')::TEXT
            ELSE 'null' END
FROM producer p JOIN public.publication_guards a
  ON a.store_id=$1 AND a.relation='control_review_source_release_admissions'
 AND a.facts->>'run_id'=$2
 -- The hash narrows the lookup. Only exact identifiers establish an edge.
 AND MD5(CASE WHEN a.facts->>'recipient_shape_valid'='1'
              THEN (a.facts->>'recipient_json')::JSONB->>'agent_execution_id' END)=MD5(p.agent_execution_id)
 AND (a.facts->>'recipient_json')::JSONB->>'kind'='agent'
 AND (a.facts->>'recipient_json')::JSONB->>'agent_execution_id'=p.agent_execution_id
 AND (a.facts->>'recipient_json')::JSONB->>'stage_execution_id'=p.stage_execution_id
UNION ALL
SELECT 'null' WHERE EXISTS (SELECT 1 FROM producer) AND EXISTS (
    SELECT 1 FROM public.publication_guards a
     WHERE a.store_id=$1 AND a.relation='control_review_source_release_admissions'
       AND a.facts->>'run_id'=$2 AND (a.facts->>'recipient_shape_valid') IS DISTINCT FROM '1'
)
