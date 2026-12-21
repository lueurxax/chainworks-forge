-- Pin identical submissions on the same connection as the accepted generation.
WITH expected AS MATERIALIZED (
    SELECT a.store_id, a.run_id, a.generation, a.candidate_id, a.request_hash,
           a.manifest_hash, a.route_epoch, g.agent_execution_id,
           g.base_generation, g.idempotency_key, v.name, v.sha256,
           a.receipt_json, a.accepted_at_ms
    FROM public.publication_acceptances a
    JOIN public.workflow_output_generations g USING (store_id, run_id, generation)
    JOIN public.workflow_output_submissions s
      ON s.store_id=g.store_id AND s.run_id=g.run_id AND s.stage_execution_id=g.stage_execution_id
      AND s.agent_execution_id=g.agent_execution_id AND s.expected_generation=g.base_generation
      AND s.idempotency_key=g.idempotency_key
    JOIN public.workflow_output_submission_origins o
      ON o.store_id=s.store_id AND o.run_id=s.run_id AND o.stage_execution_id=s.stage_execution_id
      AND o.agent_execution_id=s.agent_execution_id
    JOIN public.workflow_output_versions v
      ON v.store_id=g.store_id AND v.run_id=g.run_id AND v.generation=g.generation
      AND v.sha256=s.output_hashes_json::JSONB->>v.name
    WHERE a.store_id=current_setting('chainworks.store_id') AND a.event_id=$1 AND a.request_hash=g.request_hash
      AND o.task_payload_json::JSONB->'postgres_draft_names' ? v.name
), linked AS (
    UPDATE public.publication_drafts d
       SET body=NULL, candidate_id=e.candidate_id, coupled_generation=e.generation
    FROM expected e
    JOIN public.publication_locations l
      ON l.store_id=e.store_id AND l.run_id=e.run_id AND l.generation=e.generation
      AND l.name=e.name AND l.sha256=e.sha256 AND l.candidate_id=e.candidate_id
      AND l.access_scope_id='workflow-output:' || e.run_id || '/' || e.name
    JOIN public.publication_candidates c
      ON c.store_id=e.store_id AND c.run_id=e.run_id AND c.candidate_id=e.candidate_id
      AND c.request_hash=e.request_hash AND c.manifest_hash=e.manifest_hash AND c.state='accepted'
      AND c.idempotency_key=e.idempotency_key AND c.expected_generation=e.base_generation
      AND c.route_epoch=e.route_epoch AND c.manifest_hash=ENCODE(SHA256(CONVERT_TO(c.manifest_json,'UTF8')),'hex')
      AND c.manifest_json::JSONB->>'run_id'=e.run_id
      AND c.manifest_json::JSONB->'remote_outputs' ? e.name
      AND c.manifest_json::JSONB->'outputs'->e.name=JSONB_BUILD_OBJECT('access_scope_id',l.access_scope_id,
          'sha256',l.sha256,'size_bytes',l.size_bytes,'mime_type',l.mime_type)
    JOIN public.review_storage_candidates m
      ON m.candidate_id=c.candidate_id AND m.run_id=c.run_id AND m.request_hash=c.request_hash
      AND m.manifest_hash=c.manifest_hash AND m.manifest_json=c.manifest_json
    JOIN public.review_storage_outputs b
      ON b.candidate_id=m.candidate_id AND b.name=e.name AND b.access_scope_id=l.access_scope_id
      AND b.sha256=l.sha256 AND b.size_bytes=l.size_bytes AND b.mime_type=l.mime_type
    WHERE d.store_id=e.store_id AND d.run_id=e.run_id AND d.agent_execution_id=e.agent_execution_id
      AND d.name=e.name AND d.sha256=e.sha256 AND d.size_bytes=l.size_bytes
      AND d.body=b.body AND d.candidate_id IS NULL AND d.coupled_generation IS NULL
      AND e.receipt_json::JSONB=JSONB_BUILD_OBJECT('schema_version',1,'run_id',e.run_id,
          'generation',e.generation,'candidate_id',e.candidate_id,'manifest_hash',e.manifest_hash,
          'accepted_at_ms',e.accepted_at_ms)
      AND NOT EXISTS (SELECT 1 FROM public.publication_settlements z
          WHERE z.store_id=e.store_id AND z.run_id=e.run_id AND z.agent_execution_id=e.agent_execution_id)
    RETURNING d.name
)
SELECT (SELECT count(*) FROM expected) = (SELECT count(*) FROM linked)
