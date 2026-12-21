-- Version zero must be an explicit, exact default. A missing policy row,
-- substituted Idea or absent owner may never authorize an empty source set.
SELECT NOT EXISTS (
    SELECT 1 FROM JSONB_ARRAY_ELEMENTS($4::JSONB) AS expected(origin)
    WHERE NOT EXISTS (
        SELECT 1 FROM public.publication_guards r
        JOIN public.publication_guards i ON i.store_id=r.store_id
          AND i.relation='ideas' AND i.identity=r.facts->>'idea_id'
          AND i.facts->>'id'=i.identity
        JOIN public.publication_guards p ON p.store_id=r.store_id
          AND p.relation='review_source_access_policies' AND p.identity=r.identity
          AND p.facts=JSONB_BUILD_OBJECT('run_id',r.identity,'version',origin->2,'rules_json',origin->3)
        WHERE r.store_id=s.store_id AND r.relation='runs' AND r.identity=origin->>1
          AND r.facts->>'id'=r.identity AND i.identity=origin->>0
    )
) AND NOT EXISTS (
    SELECT 1 FROM public.publication_guards q
    WHERE q.store_id=s.store_id AND q.relation='review_source_quarantine'
)
FROM public.session_stores s JOIN public.execution_frontiers f USING(store_id)
WHERE s.store_id=$1 AND s.import_sha256=$2 AND f.applied_seq>=$3
