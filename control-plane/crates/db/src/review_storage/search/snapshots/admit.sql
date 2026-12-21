-- Lock the route, recipient's policy, and rollout revision in the same
-- snapshot as all source generations. Unconfigured policies have explicit
-- version-zero facts. Neither an empty graph nor a missing policy is a grant.
SELECT $8::bigint IS NULL OR EXISTS (
    SELECT 1 FROM public.publication_guards a
    JOIN public.publication_guards d ON d.store_id=a.store_id AND d.identity=a.identity
      AND d.relation='control_review_storage_admission' AND d.facts @> a.facts
    WHERE a.store_id=s.store_id AND a.relation='review_storage_admission' AND a.identity='1'
      AND a.facts=JSONB_BUILD_OBJECT('singleton',1,'revision',$8::bigint,'search_enabled',1)
    FOR SHARE OF a,d
) AS admitted
FROM public.session_stores s
JOIN public.execution_frontiers f USING (store_id)
JOIN public.publication_guards r ON r.store_id=s.store_id AND r.relation='runs'
  AND r.identity=$4 AND r.facts->>'id'=r.identity AND r.facts->>'idea_id'=$5
JOIN public.publication_guards i ON i.store_id=s.store_id AND i.relation='ideas'
  AND i.identity=$5 AND i.facts->>'id'=i.identity
JOIN public.publication_guards p ON p.store_id=s.store_id AND p.relation='review_source_access_policies'
  AND p.identity=r.identity AND p.facts=$6::jsonb
JOIN public.publication_guards t ON t.store_id=s.store_id AND t.relation='review_storage_routes'
  AND t.identity=r.identity AND t.facts=$7::jsonb
WHERE s.store_id=$1 AND s.import_sha256=$2 AND f.applied_seq=$3
  AND current_setting('synchronous_commit')='on'
  AND NOT EXISTS (SELECT 1 FROM public.publication_guards q
                  WHERE q.store_id=s.store_id AND q.relation='review_source_quarantine')
  AND NOT EXISTS (
    SELECT 1 FROM JSONB_TO_RECORDSET($9::jsonb) AS wanted(
      run_id TEXT, name TEXT, producing_generation BIGINT, source_sha256 TEXT)
    WHERE NOT EXISTS (
      SELECT 1 FROM public.workflow_output_versions v
      JOIN public.workflow_output_generations g USING (store_id,run_id,generation)
      WHERE v.store_id=s.store_id AND v.run_id=r.identity AND v.run_id=wanted.run_id
        AND v.name=wanted.name AND v.generation=wanted.producing_generation
        AND v.sha256=wanted.source_sha256))
FOR SHARE OF r,i,p,t
