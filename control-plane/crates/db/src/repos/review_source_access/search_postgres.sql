-- Bind the run, its seed, and the exact policy image even for an empty
-- result. A policy is absent only with the explicit version-zero guard.
SELECT i.identity, (p.facts->>'version')::BIGINT, p.facts->>'rules_json'
FROM public.session_stores s
JOIN public.execution_frontiers f USING (store_id)
JOIN public.publication_guards r ON r.store_id=s.store_id AND r.relation='runs'
 AND r.identity=$4 AND r.facts->>'id'=r.identity
JOIN public.publication_guards i ON i.store_id=s.store_id AND i.relation='ideas'
 AND i.identity=r.facts->>'idea_id' AND i.facts->>'id'=i.identity
JOIN public.publication_guards p ON p.store_id=s.store_id AND p.relation='review_source_access_policies'
 AND p.identity=r.identity AND p.facts->>'run_id'=r.identity
LEFT JOIN public.publication_guards c ON c.store_id=s.store_id AND c.relation='control_review_source_access_policies'
 AND c.identity=r.identity
WHERE s.store_id=$1 AND s.import_sha256=$2 AND f.applied_seq=$3
 AND CURRENT_SETTING('synchronous_commit')='on'
 AND NOT EXISTS (SELECT 1 FROM public.publication_guards q
                 WHERE q.store_id=s.store_id AND q.relation='review_source_quarantine')
 AND ((c.identity IS NULL AND p.facts=JSONB_BUILD_OBJECT('run_id',r.identity,'version',0,'rules_json',NULL))
      OR (c.facts->>'run_id'=r.identity AND (c.facts->>'version')::BIGINT>0
          AND JSONB_TYPEOF(c.facts->'rules_json')='string'
          AND p.facts=JSONB_BUILD_OBJECT('run_id',r.identity,'version',c.facts->'version','rules_json',c.facts->'rules_json')))
