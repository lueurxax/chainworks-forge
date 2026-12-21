-- Validate exact transitive dependencies and the entire frozen observation,
-- including inputs deliberately absent when the provider was admitted.
SELECT ($3::BIGINT=0 OR EXISTS (
    SELECT 1 FROM public.workflow_output_generations g
    WHERE g.store_id=$1 AND g.run_id=$2 AND g.generation=$3
)) AND NOT EXISTS (
    SELECT 1 FROM JSONB_TO_RECORDSET($4::JSONB) AS wanted(
        run_id TEXT, name TEXT, producing_generation BIGINT, source_sha256 TEXT)
    WHERE wanted.run_id<>$2 OR NOT EXISTS (
        SELECT 1 FROM public.workflow_output_versions v
        WHERE v.store_id=$1 AND v.run_id=$2 AND v.name=wanted.name
          AND v.generation=wanted.producing_generation AND v.sha256=wanted.source_sha256
    )
) AND NOT EXISTS (
    SELECT 1 FROM UNNEST($5::TEXT[]) AS i(name)
    LEFT JOIN LATERAL (
        SELECT generation,sha256 FROM public.workflow_output_versions
        WHERE store_id=$1 AND run_id=$2 AND name=i.name
        ORDER BY generation DESC LIMIT 1
    ) v ON TRUE
    LEFT JOIN LATERAL (
        SELECT generation FROM public.workflow_output_absences
        WHERE store_id=$1 AND run_id=$2 AND name=i.name
        ORDER BY generation DESC LIMIT 1
    ) a ON TRUE
    WHERE GREATEST(v.generation,a.generation)>$3
       OR (CASE WHEN v.generation>COALESCE(a.generation,0)
               THEN JSONB_BUILD_OBJECT('run_id',$2::TEXT,'name',i.name,
                   'producing_generation',v.generation,'source_sha256',v.sha256)
           END) IS DISTINCT FROM ($6::JSONB->i.name)
)
