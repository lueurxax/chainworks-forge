-- Ask for both forms of the association. Missing or divergent members
-- must not turn a protected run into the absence of a run.
WITH ids AS (
    SELECT DISTINCT identity
    FROM public.publication_guards
    WHERE store_id=$1 AND relation IN ('runs','control_runs')
      AND facts->>'idea_id'=ANY($2::text[])
)
SELECT k.identity,
    r.facts->>'idea_id',
    s.facts->>'workflow_snapshot_json',
    EXISTS(SELECT 1 FROM public.publication_guards g WHERE g.store_id=$1
           AND g.relation IN ('control_review_item_revisions','control_review_scope_plans',
                              'control_review_context_snapshots')
           AND g.facts->>'run_id'=k.identity),
    (p.facts->>'version')::BIGINT, p.facts->>'rules_json',
    r.facts->>'id'=k.identity AND c.facts->>'id'=k.identity AND s.facts->>'id'=k.identity
      AND c.facts->>'idea_id'=r.facts->>'idea_id'
      AND s.facts->'workflow_snapshot_hash'=c.facts->'workflow_snapshot_hash'
      AND s.facts->'workflow_snapshot_hash'=r.facts->'workflow_snapshot_hash'
      AND s.facts ? 'workflow_snapshot_json'
      AND ((a.identity IS NULL AND p.facts=jsonb_build_object('run_id',k.identity,'version',0,'rules_json',NULL))
        OR (a.facts->>'run_id'=k.identity AND (a.facts->>'version')::BIGINT>0
          AND jsonb_typeof(a.facts->'rules_json')='string'
          AND p.facts=jsonb_build_object('run_id',k.identity,'version',a.facts->'version','rules_json',a.facts->'rules_json')))
FROM ids k
LEFT JOIN public.publication_guards r ON r.store_id=$1 AND r.identity=k.identity AND r.relation='runs'
LEFT JOIN public.publication_guards c ON c.store_id=$1 AND c.identity=k.identity AND c.relation='control_runs'
LEFT JOIN public.publication_guards s ON s.store_id=$1 AND s.identity=k.identity AND s.relation='control_run_snapshots'
LEFT JOIN public.publication_guards p ON p.store_id=$1 AND p.identity=k.identity AND p.relation='review_source_access_policies'
LEFT JOIN public.publication_guards a ON a.store_id=$1 AND a.identity=k.identity AND a.relation='control_review_source_access_policies'
ORDER BY r.facts->>'idea_id',k.identity
