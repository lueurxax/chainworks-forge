-- Common CTE for index reads and progress materialization. Check both
-- directions so moving either half to another run cannot hide a mismatch.
WITH artifact_rows AS MATERIALIZED (
    SELECT COALESCE(a.identity,m.identity) AS id,m.facts AS meta,
        (a.identity IS NOT NULL AND m.identity IS NOT NULL
          AND m.facts->>'id'=a.identity AND m.facts->>'run_id'=$2
          AND m.facts->>'stage_id' IS NOT NULL AND m.facts->>'name' IS NOT NULL
          AND m.facts->'is_pinned' IN ('0'::jsonb,'1'::jsonb)
          AND a.facts=jsonb_build_object('id',a.identity,'run_id',$2::text,
                'name',m.facts->'name','checksum_sha256',m.facts->'checksum_sha256')) IS TRUE AS valid
    FROM (SELECT identity,facts FROM public.publication_guards WHERE store_id=$1
           AND relation='control_artifacts' AND facts->>'run_id'=$2) a
    FULL JOIN (SELECT identity,facts FROM public.publication_guards WHERE store_id=$1
           AND relation='control_artifact_metadata' AND facts->>'run_id'=$2) m USING(identity)
), artifacts_valid AS (
    SELECT NOT EXISTS(SELECT 1 FROM artifact_rows WHERE NOT valid) AS ok
)
