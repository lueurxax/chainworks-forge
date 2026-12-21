-- A concurrent change to any guarded row invalidates this repeatable read.
-- The receipt is durable before the caller can release bytes, even on a hit.
WITH admitted AS (
    SELECT s.store_id, r.identity, (p.facts->>'version')::BIGINT AS policy_version
    FROM public.session_stores s
    JOIN public.execution_frontiers f USING (store_id)
    JOIN public.publication_guards r ON r.store_id=s.store_id AND r.relation='runs'
      AND r.identity=$4 AND r.facts->>'id'=r.identity AND r.facts->>'idea_id'=$5
    JOIN public.publication_guards i ON i.store_id=s.store_id AND i.relation='ideas'
      AND i.identity=$5 AND i.facts->>'id'=i.identity
    JOIN public.publication_guards p ON p.store_id=s.store_id AND p.relation='review_source_access_policies'
      AND p.identity=r.identity AND p.facts=$6::jsonb
    WHERE s.store_id=$1 AND s.import_sha256=$2 AND f.applied_seq=$3
      AND CURRENT_SETTING('synchronous_commit')='on'
      AND NOT EXISTS (SELECT 1 FROM public.publication_guards q
                      WHERE q.store_id=s.store_id AND q.relation='review_source_quarantine')
      AND NOT EXISTS (
        SELECT 1 FROM JSONB_TO_RECORDSET($7::jsonb) AS wanted(
          run_id TEXT, name TEXT, producing_generation BIGINT, source_sha256 TEXT)
        WHERE NOT EXISTS (
          SELECT 1 FROM public.workflow_output_versions v
          JOIN public.workflow_output_generations g USING (store_id,run_id,generation)
          WHERE v.store_id=s.store_id AND v.run_id=r.identity AND v.run_id=wanted.run_id
            AND v.name=wanted.name AND v.generation=wanted.producing_generation
            AND v.sha256=wanted.source_sha256))
    FOR SHARE OF f,r,i,p
)
INSERT INTO public.principal_release_admissions
    (store_id,admission_id,run_id,principal_id,policy_version,sources_json,admitted_at)
SELECT store_id,$8,identity,$9,policy_version,$10,$11 FROM admitted
