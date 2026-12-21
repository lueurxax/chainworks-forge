WITH selected AS (
    SELECT s.store_id, r.identity AS run_id, j->>2 AS principal
    FROM public.session_stores s
    JOIN public.execution_frontiers f USING(store_id)
    CROSS JOIN jsonb_array_elements($4::text::jsonb) AS a(j)
    JOIN public.publication_guards r ON r.store_id=s.store_id AND r.relation='runs'
      AND r.identity=j->>0 AND r.facts->>'id'=r.identity AND r.facts->>'idea_id'=j->>1
    JOIN public.publication_guards i ON i.store_id=s.store_id AND i.relation='ideas'
      AND i.identity=j->>1 AND i.facts->>'id'=i.identity
    JOIN public.publication_guards p ON p.store_id=s.store_id AND p.relation='review_source_access_policies'
      AND p.identity=r.identity AND p.facts=jsonb_build_object('run_id',r.identity,'version',0,'rules_json',NULL)
    JOIN public.publication_guards w ON w.store_id=s.store_id AND w.relation='control_run_snapshots'
      AND w.identity=r.identity AND w.facts->'workflow_snapshot_json'=j->3
    WHERE s.store_id=$1 AND s.import_sha256=$2 AND f.applied_seq=$3
      AND current_setting('synchronous_commit')='on'
      AND NOT EXISTS (SELECT 1 FROM public.publication_guards q
                      WHERE q.store_id=s.store_id AND q.relation='review_source_quarantine')
    ORDER BY r.identity FOR SHARE OF f,r,i,p,w
)
INSERT INTO public.principal_release_admissions
    (store_id,admission_id,run_id,principal_id,policy_version,sources_json,admitted_at)
SELECT store_id,gen_random_uuid()::text,run_id,principal,0,'[]',$5 FROM selected
RETURNING run_id
