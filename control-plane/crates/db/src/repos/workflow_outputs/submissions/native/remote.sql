SELECT CASE WHEN s.run_id IS NOT NULL OR o.run_id IS NOT NULL THEN JSONB_BUILD_OBJECT(
           'submission', TO_JSONB(s)-'store_id', 'origin', TO_JSONB(o)-'store_id')::TEXT END,
       COALESCE((SELECT JSONB_OBJECT_AGG(b.sha256, JSONB_BUILD_ARRAY(b.size_bytes,b.inline_body))::TEXT
         FROM public.workflow_output_objects b WHERE b.store_id=owner.store_id
           AND b.sha256 IN (SELECT value FROM JSONB_EACH_TEXT(s.output_hashes_json::JSONB))), '{}'),
       COALESCE(drafts.names, ARRAY[]::TEXT[]), COALESCE(drafts.bodies, ARRAY[]::BYTEA[]),
       COALESCE(drafts.valid, TRUE)
FROM public.session_stores owner JOIN public.execution_frontiers f USING (store_id)
LEFT JOIN public.workflow_output_submissions s
  ON s.store_id=owner.store_id AND s.run_id=$3 AND s.agent_execution_id=$4
LEFT JOIN public.workflow_output_submission_origins o
  ON o.store_id=owner.store_id AND o.run_id=$3 AND o.agent_execution_id=$4
CROSS JOIN LATERAL (
    SELECT ARRAY_AGG(d.name ORDER BY d.name COLLATE "C") AS names,
           ARRAY_AGG(COALESCE(d.body, b.body, ''::BYTEA) ORDER BY d.name COLLATE "C") AS bodies,
           BOOL_AND((d.sha256 = s.output_hashes_json::JSONB->>d.name
             AND OCTET_LENGTH(COALESCE(d.body,b.body)) = d.size_bytes
             AND ((d.candidate_id IS NULL AND d.body IS NOT NULL)
              OR (d.candidate_id IS NOT NULL AND d.body IS NULL AND b.body IS NOT NULL))) IS TRUE) AS valid
    FROM public.publication_drafts d
    LEFT JOIN public.publication_settlements z
      ON z.store_id=d.store_id AND z.run_id=d.run_id AND z.agent_execution_id=d.agent_execution_id
    LEFT JOIN public.workflow_output_generations g
      ON g.store_id=d.store_id AND g.run_id=d.run_id
      AND g.generation=COALESCE(d.coupled_generation,z.generation)
      AND g.agent_execution_id=d.agent_execution_id AND g.stage_execution_id=s.stage_execution_id
      AND g.base_generation=s.expected_generation AND g.idempotency_key=s.idempotency_key
      -- A missing or malformed native settlement is never a coupled result.
      AND ((d.coupled_generation IS NOT NULL AND z.store_id IS NULL)
        OR (d.coupled_generation IS NULL AND z.generation=g.generation
          AND z.terminal->'claim'->>'run_id'=d.run_id
          AND z.terminal->'claim'->>'stage_execution_id'=s.stage_execution_id
          AND z.terminal->'claim'->>'agent_execution_id'=d.agent_execution_id
          AND z.terminal->'claim'->>'source_work_item_id'=o.source_work_item_id
          AND z.terminal->'publication'->>'candidate_id'=d.candidate_id
          AND z.terminal->'publication'->>'request_hash'=g.request_hash))
    LEFT JOIN public.workflow_output_versions v
      ON v.store_id=g.store_id AND v.run_id=g.run_id AND v.generation=g.generation
      AND v.name=d.name AND v.sha256=d.sha256
    LEFT JOIN public.publication_acceptances a
      ON a.store_id=v.store_id AND a.run_id=v.run_id AND a.generation=v.generation
      AND a.candidate_id=d.candidate_id AND a.request_hash=g.request_hash
      AND (d.coupled_generation IS NOT NULL OR a.manifest_hash=z.terminal->'publication'->>'manifest_hash')
      AND a.receipt_json::JSONB=JSONB_BUILD_OBJECT('schema_version',1,'run_id',g.run_id,
         'generation',g.generation,'candidate_id',d.candidate_id,'manifest_hash',a.manifest_hash,
         'accepted_at_ms',a.accepted_at_ms)
    LEFT JOIN public.publication_locations l
      ON l.store_id=a.store_id AND l.run_id=a.run_id AND l.name=d.name AND l.generation=a.generation
      AND l.candidate_id=a.candidate_id AND l.sha256=d.sha256 AND l.size_bytes=d.size_bytes
      AND l.access_scope_id='workflow-output:' || d.run_id || '/' || d.name
    LEFT JOIN public.publication_candidates c
      ON c.store_id=l.store_id AND c.run_id=l.run_id AND c.candidate_id=l.candidate_id AND c.state='accepted'
      AND c.request_hash=a.request_hash AND c.manifest_hash=a.manifest_hash AND c.route_epoch=a.route_epoch
      AND c.idempotency_key=g.idempotency_key AND c.expected_generation=g.base_generation
      AND c.manifest_hash=ENCODE(SHA256(CONVERT_TO(c.manifest_json,'UTF8')),'hex')
      AND c.manifest_json::JSONB->>'run_id'=d.run_id
      AND c.manifest_json::JSONB->'remote_outputs' ? d.name
      AND c.manifest_json::JSONB->'outputs'->d.name=JSONB_BUILD_OBJECT('access_scope_id',l.access_scope_id,
          'sha256',l.sha256,'size_bytes',l.size_bytes,'mime_type',l.mime_type)
    LEFT JOIN public.review_storage_candidates m
      ON m.candidate_id=c.candidate_id AND m.run_id=c.run_id AND m.request_hash=c.request_hash
      AND m.manifest_hash=c.manifest_hash AND m.manifest_json=c.manifest_json
    LEFT JOIN public.review_storage_outputs b
      ON b.candidate_id=m.candidate_id AND b.name=d.name AND b.access_scope_id=l.access_scope_id
      AND b.sha256=l.sha256 AND b.size_bytes=l.size_bytes AND b.mime_type=l.mime_type
    WHERE d.store_id=owner.store_id AND d.run_id=$3 AND d.agent_execution_id=$4
) drafts
WHERE owner.store_id=$1 AND owner.import_sha256=$2 AND f.applied_seq >= $5
