-- The caller holds the admission guard and the transaction's run lock.
-- Match both unique keys before writing anything, including immutable bodies.
WITH request AS (
    SELECT $1::text AS store_id, $2::text AS run_id, $3::text AS stage_execution_id,
           $4::text AS agent_execution_id, $5::bigint AS expected_generation,
           $6::text AS idempotency_key, $7::text AS request_hash, $8::text AS output_hashes_json,
           $9::text AS created_at, $10::bigint AS received_at_ms, $12::jsonb AS claim,
           $14::boolean AS scoped, $15::boolean AS durable
), bodies AS (
    SELECT sha256,size_bytes,inline_body FROM JSONB_TO_RECORDSET($11::jsonb)
        AS b(sha256 TEXT, size_bytes BIGINT, inline_body TEXT)
), prior AS (
    SELECT s.agent_execution_id, s.stage_execution_id, s.expected_generation,
           s.idempotency_key, s.request_hash, s.output_hashes_json,
           TO_JSONB(s)-'store_id' AS submission, TO_JSONB(o)-'store_id' AS origin
    FROM request r JOIN public.workflow_output_submissions s
      ON s.store_id=r.store_id AND s.run_id=r.run_id
     AND (s.agent_execution_id=r.agent_execution_id OR s.idempotency_key=r.idempotency_key)
    LEFT JOIN public.workflow_output_submission_origins o
      ON o.store_id=s.store_id AND o.run_id=s.run_id AND o.agent_execution_id=s.agent_execution_id
), owner AS (
    SELECT w.id FROM request r JOIN public.work_items w
      ON w.store_id=r.store_id AND w.run_id=r.run_id AND w.id=r.claim->>'item'
     AND w.kind='invoke_agent' AND w.status='running' AND w.stage_id=r.claim->>'stage'
     AND w.attempt_count=(r.claim->>'attempt')::bigint AND w.payload_json=r.claim->>'payload'
    FOR SHARE OF w
), touched AS (
    SELECT JSONB_ARRAY_ELEMENTS_TEXT(r.claim->'names') AS name FROM request r
), known AS (
    SELECT o.sha256, o.size_bytes, o.inline_body FROM request r
    JOIN public.workflow_output_objects o ON o.store_id=r.store_id
    JOIN bodies b ON b.sha256=o.sha256
), decision AS (
    SELECT CASE
        WHEN EXISTS (SELECT 1 FROM prior p WHERE
             p.agent_execution_id<>r.agent_execution_id OR p.stage_execution_id<>r.stage_execution_id
             OR p.idempotency_key<>r.idempotency_key OR p.request_hash<>r.request_hash
             OR p.expected_generation<>r.expected_generation OR p.output_hashes_json<>r.output_hashes_json)
            THEN 'conflict'
        WHEN NOT EXISTS (SELECT 1 FROM prior) AND NOT EXISTS (
            SELECT 1 FROM public.publication_guards g
            WHERE g.store_id=r.store_id AND g.relation='review_storage_routes' AND g.identity=r.run_id
              AND g.facts=$18::JSONB AND g.facts->>'run_id'=r.run_id AND g.facts->>'state'='active'
              AND (CARDINALITY($16::TEXT[])=0 OR g.facts->>'backend'='postgresql_v1'))
            THEN 'route'
        WHEN (r.scoped OR NOT EXISTS (SELECT 1 FROM prior)) AND (
            NOT EXISTS (SELECT 1 FROM owner) OR EXISTS (
                SELECT 1 FROM JSONB_TO_RECORDSET($13::jsonb) AS wanted(
                    run_id TEXT, name TEXT, producing_generation BIGINT, source_sha256 TEXT)
                WHERE wanted.run_id<>r.run_id OR NOT EXISTS (
                    SELECT 1 FROM public.workflow_output_versions v
                    JOIN public.workflow_output_generations g ON g.store_id=v.store_id
                        AND g.run_id=v.run_id AND g.generation=v.generation
                    WHERE v.store_id=r.store_id AND v.run_id=r.run_id AND v.name=wanted.name
                      AND v.generation=wanted.producing_generation AND v.sha256=wanted.source_sha256)))
            THEN 'scope'
        WHEN (r.scoped OR NOT EXISTS (SELECT 1 FROM prior))
             AND r.expected_generation>0 AND NOT EXISTS (
                SELECT 1 FROM public.workflow_output_generations g
                WHERE g.store_id=r.store_id AND g.run_id=r.run_id AND g.generation=r.expected_generation)
            THEN 'generation'
        -- A scoped redelivery must still see the frozen inputs, including
        -- names which had no version when the execution was admitted.
        WHEN r.scoped AND EXISTS (
            SELECT 1 FROM JSONB_ARRAY_ELEMENTS_TEXT((r.claim->>'task_json')::jsonb->'task_inputs') AS i(name)
            LEFT JOIN LATERAL (
                SELECT v.generation,v.sha256 FROM public.workflow_output_versions v
                WHERE v.store_id=r.store_id AND v.run_id=r.run_id AND v.name=i.name
                ORDER BY v.generation DESC LIMIT 1
            ) v ON TRUE
            LEFT JOIN LATERAL (
                SELECT a.generation FROM public.workflow_output_absences a
                WHERE a.store_id=r.store_id AND a.run_id=r.run_id AND a.name=i.name
                ORDER BY a.generation DESC LIMIT 1
            ) a ON TRUE
            WHERE GREATEST(v.generation,a.generation)>r.expected_generation
               OR (CASE WHEN v.generation>COALESCE(a.generation,0)
                    THEN JSONB_BUILD_OBJECT('run_id',r.run_id,'name',i.name,
                         'producing_generation',v.generation,'source_sha256',v.sha256)
                   END) IS DISTINCT FROM (r.claim->'inputs'->i.name))
            THEN 'generation'
        WHEN EXISTS (SELECT 1 FROM known o JOIN bodies b USING (sha256)
            WHERE o.size_bytes<>b.size_bytes OR (o.inline_body IS NOT NULL
                AND ENCODE(SHA256(DECODE(o.inline_body,'hex')),'hex')<>o.sha256))
            THEN 'corrupt'
        WHEN EXISTS (SELECT 1 FROM prior) THEN
            CASE WHEN (SELECT COUNT(*) FROM known)<>(SELECT COUNT(*) FROM bodies)
                 OR EXISTS (SELECT 1 FROM prior p WHERE
                    p.origin IS NULL
                    OR (r.scoped AND (
                        p.origin->>'stage_execution_id' IS DISTINCT FROM r.stage_execution_id
                        OR p.origin->>'source_work_item_id' IS DISTINCT FROM r.claim->>'item'
                        OR ((p.origin->>'task_payload_json')::jsonb-'submission_receipt_sha256'-'postgres_draft_names')
                           IS DISTINCT FROM ((r.claim->>'task_json')::jsonb-'submission_receipt_sha256'-'postgres_draft_names'))))
            THEN 'corrupt' ELSE 'replay' END
        WHEN EXISTS (SELECT 1 FROM touched n JOIN public.workflow_output_versions v USING (name)
                 WHERE v.store_id=r.store_id AND v.run_id=r.run_id AND v.generation>r.expected_generation)
             OR EXISTS (SELECT 1 FROM touched n JOIN public.workflow_output_absences a USING (name)
                 WHERE a.store_id=r.store_id AND a.run_id=r.run_id AND a.generation>r.expected_generation)
            THEN 'generation'
        WHEN EXISTS (SELECT 1 FROM JSONB_TO_RECORDSET(r.claim->'proofs')
             AS wanted(name TEXT,sha256 TEXT,byte_length BIGINT) WHERE NOT EXISTS (
                SELECT 1 FROM public.workflow_output_proofs p WHERE p.store_id=r.store_id
                AND p.run_id=r.run_id AND p.stage_execution_id=r.stage_execution_id
                AND p.agent_execution_id=r.agent_execution_id AND p.base_generation=r.expected_generation
                AND p.name=wanted.name AND p.sha256=wanted.sha256 AND p.byte_length=wanted.byte_length
                AND p.accepted_generation IS NULL))
            THEN 'scope'
        WHEN NOT r.durable OR EXISTS (
            SELECT 1 FROM known o JOIN bodies b USING (sha256)
             WHERE o.inline_body IS NULL AND b.inline_body IS NOT NULL)
            THEN 'spool'
        ELSE 'created'
    END AS verdict FROM request r
), added AS (
    INSERT INTO public.workflow_output_objects(store_id,sha256,size_bytes,inline_body)
    SELECT r.store_id,b.sha256,b.size_bytes,b.inline_body
    FROM request r CROSS JOIN bodies b CROSS JOIN decision d
    WHERE d.verdict='created' AND NOT EXISTS (SELECT 1 FROM known o WHERE o.sha256=b.sha256)
    ORDER BY b.sha256
    -- Only a concurrent insert in another run can reach this conflict.
    -- PostgreSQL compares the committed row after acquiring its row lock.
    ON CONFLICT (store_id,sha256) DO UPDATE SET size_bytes=EXCLUDED.size_bytes
        WHERE workflow_output_objects.size_bytes=EXCLUDED.size_bytes AND (
            workflow_output_objects.inline_body IS NULL
            OR (workflow_output_objects.inline_body IS NOT NULL AND
                ENCODE(SHA256(DECODE(workflow_output_objects.inline_body,'hex')),'hex')=EXCLUDED.sha256))
    RETURNING sha256,inline_body
), needs_spool AS (
    SELECT sha256 FROM known WHERE inline_body IS NULL
    UNION ALL SELECT sha256 FROM added WHERE inline_body IS NULL
), posted AS (
    INSERT INTO public.workflow_output_submissions(
        store_id,run_id,stage_execution_id,agent_execution_id,task_name,expected_generation,
        idempotency_key,request_hash,output_hashes_json,created_at,received_at_ms)
    SELECT r.store_id,r.run_id,r.stage_execution_id,r.agent_execution_id,r.claim->>'task_name',
           r.expected_generation,r.idempotency_key,r.request_hash,r.output_hashes_json,r.created_at,r.received_at_ms
    FROM request r CROSS JOIN decision d
    WHERE d.verdict='created' AND (SELECT COUNT(*) FROM added)+(SELECT COUNT(*) FROM known)=(SELECT COUNT(*) FROM bodies)
    RETURNING store_id,run_id,agent_execution_id,stage_execution_id
), drafts AS (
    INSERT INTO public.publication_drafts(
        store_id, run_id, agent_execution_id, name, sha256, size_bytes, body, candidate_id)
    SELECT p.store_id, p.run_id, p.agent_execution_id, d.name,
           r.output_hashes_json::JSONB->>d.name, OCTET_LENGTH(d.body), d.body, NULL
    FROM posted p CROSS JOIN request r
    CROSS JOIN UNNEST($16::TEXT[], $17::BYTEA[]) AS d(name, body)
    RETURNING name
), origin AS (
    INSERT INTO public.workflow_output_submission_origins(
        store_id,run_id,agent_execution_id,stage_execution_id,source_work_item_id,task_payload_json)
    SELECT p.store_id,p.run_id,p.agent_execution_id,p.stage_execution_id,r.claim->>'item',r.claim->>'task_json'
    FROM posted p CROSS JOIN request r RETURNING agent_execution_id
)
SELECT CASE WHEN verdict='created' AND ((SELECT COUNT(*) FROM origin)<>1
            OR (SELECT COUNT(*) FROM drafts)<>CARDINALITY($16::TEXT[])) THEN 'corrupt'
            WHEN verdict='created' AND EXISTS (
                SELECT 1 FROM needs_spool n JOIN bodies b USING (sha256) WHERE b.inline_body IS NOT NULL)
                THEN 'spool'
            ELSE verdict END,
       CASE WHEN verdict='replay' THEN (
           SELECT JSONB_BUILD_OBJECT('submission',p.submission,'origin',p.origin)::text FROM prior p)
       END,
       ARRAY(SELECT sha256 FROM needs_spool)
FROM decision
