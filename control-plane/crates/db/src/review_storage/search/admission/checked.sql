SELECT (a.facts->>'revision')::bigint AS revision,
                a.facts->'enabled'='1'::jsonb AS enabled,a.facts->>'reason' AS reason,
                a.facts->>'proof_json' AS proof_json,
                a.facts->'search_enabled'='1'::jsonb AS search_enabled,
                a.facts->>'search_reason' AS search_reason,a.facts->>'search_proof_json' AS search_proof_json
         FROM public.session_stores s JOIN public.execution_frontiers f USING(store_id)
         JOIN public.publication_guards a ON a.store_id=s.store_id AND a.identity='1'
            AND a.relation='control_review_storage_admission'
         LEFT JOIN public.publication_guards g ON g.store_id=s.store_id AND g.identity='1'
            AND g.relation='review_storage_admission'
         WHERE s.store_id=$1 AND s.import_sha256=$2 AND f.applied_seq=$3
           AND current_setting('synchronous_commit')='on'
           AND a.facts->'singleton'='1'::jsonb
           AND jsonb_typeof(a.facts->'revision')='number' AND (a.facts->>'revision')::bigint>=0
           AND a.facts->'enabled' IN ('0'::jsonb,'1'::jsonb)
           AND jsonb_typeof(a.facts->'reason')='string' AND jsonb_typeof(a.facts->'search_reason')='string'
           AND jsonb_typeof(a.facts->'proof_json') IN ('string','null')
           AND jsonb_typeof(a.facts->'search_proof_json') IN ('string','null')
           AND ((a.facts->'search_enabled'='0'::jsonb AND g.identity IS NULL)
             OR (a.facts->'search_enabled'='1'::jsonb AND g.facts=jsonb_build_object(
               'singleton',1,'revision',a.facts->'revision','search_enabled',1)))
           AND NOT EXISTS(SELECT 1 FROM public.publication_guards q
               WHERE q.store_id=$1 AND q.relation='review_source_quarantine')
