-- Run admission is reciprocal. A new protection boundary cannot follow an
-- unconfined exposure in a different run, even after the provider exits.
WITH readers AS MATERIALIZED (
    SELECT facts->>'owner' AS owner, facts->>'role_id' AS role_id,
           facts->>'stage_execution_id' AS stage, facts->>'agent_execution_id' AS agent
    FROM public.publication_guards WHERE store_id=$1
      AND relation='control_review_unconfined_provider_recipients'
), rules AS MATERIALIZED (
    SELECT value->'recipient'->>'role_id' AS role_id,
           value->'recipient'->>'stage_execution_id' AS stage,
           value->'recipient'->>'agent_execution_id' AS agent,
           value->>'source_name' AS source, (value->>'allowed')::boolean AS allowed
    FROM jsonb_array_elements($3::jsonb) WHERE value->'recipient'->>'kind'='agent'
)
SELECT EXISTS (
    SELECT 1 FROM public.publication_guards o
    WHERE o.store_id=$1 AND o.relation='control_review_unconfined_provider_owners'
    AND (o.identity<>$2 OR o.facts->>'owner' IS DISTINCT FROM o.identity
         OR NOT EXISTS (SELECT 1 FROM readers WHERE owner=o.identity))
) OR EXISTS (
    SELECT 1 FROM readers WHERE owner IS DISTINCT FROM $2
      OR role_id IS NULL OR stage IS NULL OR agent IS NULL
      OR (role_id='' AND EXISTS (SELECT 1 FROM rules WHERE NOT allowed))
) OR EXISTS (
    SELECT 1 FROM rules d JOIN readers r ON r.owner=$2 AND r.role_id=d.role_id
    LEFT JOIN public.publication_guards a ON a.store_id=$1 AND a.relation='stage_executions'
      AND a.identity=d.stage AND a.facts->>'run_id'=$2
    LEFT JOIN public.publication_guards b ON b.store_id=$1 AND b.relation='stage_executions'
      AND b.identity=r.stage AND b.facts->>'run_id'=$2
    WHERE NOT d.allowed AND (a.identity IS NULL OR b.identity IS NULL OR a.identity=b.identity
        OR (a.facts->'stage_id'=b.facts->'stage_id' AND a.facts->'iteration'=b.facts->'iteration'
            AND (b.facts->>'attempt_number')::bigint > (a.facts->>'attempt_number')::bigint))
      AND NOT EXISTS (SELECT 1 FROM rules g WHERE g.allowed AND g.source=d.source
          AND g.role_id=r.role_id AND g.stage=r.stage AND g.agent=r.agent)
)
