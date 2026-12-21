-- This transaction owns the run lock and the publication guard. Stage
-- only run-scoped rows here. finish() allocates both global ordinals and
-- confirms the lease in the same transaction, after taking the store lock.
-- No dependent row can be produced if the private receipt, source or lease
-- no longer belongs to this attempt.
WITH request AS (
    SELECT $1::TEXT AS store_id,$2::TEXT AS run_id,$3::TEXT AS stage,$4::TEXT AS agent,
        $5::BIGINT AS base,$6::TEXT AS key,$7::TEXT AS digest,$8::TEXT AS candidate,
        $9::BIGINT AS epoch,$10::TEXT AS manifest_hash,$11::TEXT AS created,
        $12::BIGINT AS staged_ms,$13::JSONB AS body
), versions AS (
    SELECT name,sha256,size_bytes,next_stage_hint,next_action_hint,proof
    FROM JSONB_TO_RECORDSET($13::JSONB->'versions') AS v(
       name TEXT,sha256 TEXT,size_bytes BIGINT,next_stage_hint TEXT,next_action_hint TEXT,proof JSONB)
), latest AS (
    SELECT COALESCE(MAX(generation),0) AS head FROM public.workflow_output_generations
    WHERE store_id=$1 AND run_id=$2
), eligible AS (
    SELECT r.*, l.head+1 AS generation
    FROM request r CROSS JOIN latest l
    JOIN public.work_items w ON w.store_id=r.store_id AND w.id=r.body->>'claim'
        AND w.run_id=r.run_id AND w.status='running' AND w.kind='invoke_agent'
        AND w.attempt_count=(r.body->>'attempt')::BIGINT AND w.payload_json=r.body->>'payload'
    JOIN public.workflow_output_submissions s ON s.store_id=r.store_id AND s.run_id=r.run_id
        AND s.stage_execution_id=r.stage AND s.agent_execution_id=r.agent
        AND s.expected_generation=r.base AND s.idempotency_key=r.key
        AND s.output_hashes_json=r.body->>'hashes'
    JOIN public.workflow_output_submission_origins o ON o.store_id=r.store_id AND o.run_id=r.run_id
        AND o.stage_execution_id=r.stage AND o.agent_execution_id=r.agent AND o.source_work_item_id=w.id
    WHERE l.head>=r.base AND NOT EXISTS (
        SELECT 1 FROM JSONB_ARRAY_ELEMENTS_TEXT(r.body->'touched') n(name)
        WHERE EXISTS(SELECT 1 FROM public.workflow_output_versions v
                  WHERE v.store_id=r.store_id AND v.run_id=r.run_id AND v.name=n.name AND v.generation>r.base)
           OR EXISTS(SELECT 1 FROM public.workflow_output_absences a
                  WHERE a.store_id=r.store_id AND a.run_id=r.run_id AND a.name=n.name AND a.generation>r.base))
    AND NOT EXISTS(SELECT 1 FROM versions v WHERE NOT EXISTS(
        SELECT 1 FROM public.workflow_output_objects b
         WHERE b.store_id=r.store_id AND b.sha256=v.sha256 AND b.size_bytes=v.size_bytes))
    AND NOT EXISTS(SELECT 1 FROM JSONB_TO_RECORDSET(r.body->'provenance')
        p(name TEXT,kind TEXT,source_generation BIGINT,source_sha256 TEXT)
        LEFT JOIN LATERAL (
          SELECT v.generation,v.sha256 FROM public.workflow_output_versions v
          WHERE v.store_id=r.store_id AND v.run_id=r.run_id AND v.name=p.name AND v.generation<=r.base
          AND NOT EXISTS(SELECT 1 FROM public.workflow_output_absences a
            WHERE a.store_id=r.store_id AND a.run_id=r.run_id AND a.name=v.name
            AND a.generation>v.generation AND a.generation<=r.base)
          ORDER BY v.generation DESC LIMIT 1
        ) src ON TRUE
        WHERE src.generation IS DISTINCT FROM p.source_generation
           OR (p.kind='workflow_output' AND src.sha256 IS DISTINCT FROM p.source_sha256))
), leased AS (
    UPDATE public.publication_candidates c SET state='accepted' FROM eligible r
    WHERE c.store_id=r.store_id AND c.candidate_id=r.candidate AND c.run_id=r.run_id
        AND c.request_hash=r.digest AND c.manifest_hash=r.manifest_hash
        AND c.manifest_json=r.body->>'manifest' AND c.route_epoch=r.epoch
        AND c.idempotency_key=r.key AND c.expected_generation=r.base
        AND c.state='prepared' AND c.lease_until_ms>r.staged_ms RETURNING c.candidate_id,c.lease_until_ms
), generation AS (
    INSERT INTO public.workflow_output_generations(store_id,run_id,generation,stage_execution_id,
        agent_execution_id,base_generation,inputs_json,idempotency_key,request_hash,created_at)
    SELECT r.store_id,r.run_id,r.generation,r.stage,r.agent,r.base,r.body->>'inputs',r.key,r.digest,r.created
    FROM eligible r JOIN leased c ON r.candidate=c.candidate_id
    RETURNING store_id,run_id,generation
), outputs AS (
    INSERT INTO public.workflow_output_versions(store_id,run_id,generation,name,sha256,next_stage_hint,next_action_hint)
    SELECT g.store_id,g.run_id,g.generation,v.name,v.sha256,v.next_stage_hint,v.next_action_hint
    FROM generation g CROSS JOIN versions v RETURNING name
), absent AS (
    INSERT INTO public.workflow_output_absences(store_id,run_id,generation,name)
    SELECT g.store_id,g.run_id,g.generation,JSONB_ARRAY_ELEMENTS_TEXT($13::JSONB->'absences') FROM generation g
), sources AS (
    INSERT INTO public.workflow_output_input_provenance(store_id,run_id,generation,name,kind,
        source_generation,source_sha256,basis_json)
    SELECT g.store_id,g.run_id,g.generation,p.name,p.kind,p.source_generation,p.source_sha256,p.basis_json
    FROM generation g CROSS JOIN JSONB_TO_RECORDSET($13::JSONB->'provenance')
        p(name TEXT,kind TEXT,source_generation BIGINT,source_sha256 TEXT,basis_json TEXT)
), proofs AS (
    UPDATE public.workflow_output_proofs p SET accepted_generation=g.generation
    FROM generation g CROSS JOIN versions v WHERE p.store_id=g.store_id AND p.run_id=g.run_id
      AND p.stage_execution_id=$3 AND p.agent_execution_id=$4 AND p.base_generation=$5
      AND p.name=v.name AND p.sha256=v.proof->>'sha256'
      AND p.byte_length=(v.proof->>'byte_length')::BIGINT AND p.accepted_generation IS NULL
    RETURNING p.name
), staged AS (
    SELECT g.store_id,g.run_id,g.generation,r.candidate AS candidate_id
    FROM generation g CROSS JOIN request r WHERE (SELECT COUNT(*) FROM outputs)>0
), locations AS (
    INSERT INTO public.publication_locations(store_id,run_id,name,generation,candidate_id,access_scope_id,sha256,size_bytes,mime_type)
    SELECT a.store_id,a.run_id,l.name,a.generation,a.candidate_id,l.access_scope_id,l.sha256,l.size_bytes,l.mime_type
    FROM staged a CROSS JOIN JSONB_TO_RECORDSET($13::JSONB->'locations')
        l(name TEXT,access_scope_id TEXT,sha256 TEXT,size_bytes BIGINT,mime_type TEXT)
    RETURNING store_id, run_id, name, candidate_id, access_scope_id, sha256, size_bytes
), linked_drafts AS (
    -- Drop the private bytes only when this execution's accepted scoped copy
    -- has been checked and the durable reference can be committed with it.
    UPDATE public.publication_drafts d SET body=NULL,candidate_id=l.candidate_id
    FROM locations l JOIN public.review_storage_outputs o ON o.candidate_id=l.candidate_id
         AND o.name=l.name AND o.access_scope_id=l.access_scope_id
         AND o.sha256=l.sha256 AND o.size_bytes=l.size_bytes
    WHERE d.store_id=l.store_id AND d.run_id=l.run_id AND d.agent_execution_id=$4
      AND d.name=l.name AND d.sha256=l.sha256 AND d.size_bytes=l.size_bytes
      AND d.body=o.body AND d.candidate_id IS NULL
    RETURNING d.name
), decisions AS (
    INSERT INTO public.publication_decisions(store_id,run_id,generation,name,decision_id,fragment_id,candidate_id,
        selector,source_sha256,access_scope_id,sha256,size_bytes,mime_type)
    SELECT a.store_id,a.run_id,a.generation,d.name,d.decision_id,d.fragment_id,a.candidate_id,
        d.selector,d.source_sha256,d.access_scope_id,d.sha256,d.size_bytes,d.mime_type
    FROM staged a CROSS JOIN JSONB_TO_RECORDSET($13::JSONB->'decisions')
        d(name TEXT,decision_id TEXT,fragment_id TEXT,selector TEXT,source_sha256 TEXT,
          access_scope_id TEXT,sha256 TEXT,size_bytes BIGINT,mime_type TEXT)
), artifacts AS (
    -- The accepted version and its authorization identity share one commit.
    INSERT INTO public.publication_guards(store_id,relation,identity,facts)
    SELECT a.store_id,'control_artifacts',a.id,
           JSONB_BUILD_OBJECT('id',a.id,'run_id',a.run_id,'name',a.name,'checksum_sha256',a.sha256)
    FROM (
        SELECT g.store_id,g.run_id,v.name,v.sha256,GEN_RANDOM_UUID()::TEXT AS id
        FROM staged g CROSS JOIN versions v
        WHERE ($13::JSONB->'terminal'->'schemas') ? v.name
    ) a
    RETURNING identity,facts
), metadata AS (
    -- Publish the index facts alongside the compact P113 identity. A reader
    -- must see both with the same checksum before exposing any metadata.
    INSERT INTO public.publication_guards(store_id,relation,identity,facts)
    SELECT g.store_id,'control_artifact_metadata',a.identity,
        a.facts || JSONB_BUILD_OBJECT(
            'stage_id',s.facts->>'stage_id','agent_id',COALESCE(e.facts->>'agent_id','system'),
            'contract_id',r.body->'terminal'->'schemas'->v.name->>0,
            'format',r.body->'terminal'->'schemas'->v.name->>1,
            'file_path','chainworks://runs/'||g.run_id||'/workflow-outputs/'||g.generation||'/'||v.name,
            'size_bytes',v.size_bytes,'provider',COALESCE(e.facts->>'provider','control_plane'),
            'model',e.facts->'model','created_at',r.created,'is_pinned',0,
            'report_kind',NULL,'report_version',NULL,'agent_execution_id',r.agent)
    FROM generation g JOIN request r USING(store_id,run_id)
    JOIN public.publication_guards s ON s.store_id=g.store_id AND s.relation='control_stage_executions'
       AND s.identity=r.stage AND s.facts->>'run_id'=g.run_id AND s.facts->>'id'=r.stage
    JOIN public.publication_guards e ON e.store_id=g.store_id AND e.relation='control_agent_executions'
       AND e.identity=r.agent AND e.facts->>'stage_execution_id'=r.stage AND e.facts->>'id'=r.agent
    CROSS JOIN artifacts a JOIN versions v ON v.name=a.facts->>'name'
    RETURNING identity
), terminal AS (
    INSERT INTO public.publication_settlements(store_id,run_id,agent_execution_id,generation,terminal)
    SELECT store_id,run_id,$4,generation,($13::JSONB->'terminal') ||
        JSONB_BUILD_OBJECT('publication', JSONB_BUILD_OBJECT(
            'request_hash',$7::TEXT,'manifest_hash',$10::TEXT,'candidate_id',$8::TEXT,
            'provenance',$13::JSONB->'provenance','versions',$13::JSONB->'versions',
            'absences',$13::JSONB->'absences',
            'artifact_ids',COALESCE((SELECT JSONB_OBJECT_AGG(facts->>'name',identity) FROM artifacts),'{}'::JSONB),
            'published_names',(SELECT JSONB_AGG(name ORDER BY name) FROM versions)))
    FROM staged RETURNING generation
), finished AS (
    UPDATE public.publication_guards g
    SET facts=g.facts || JSONB_BUILD_OBJECT('lifecycle_status','completed',
                                            'completed_at',$13::JSONB->>'agent_completed_at')
    FROM terminal
    WHERE g.store_id=$1 AND g.relation='control_agent_executions' AND g.identity=$4
      AND g.facts->>'id'=$4 AND g.facts->>'lifecycle_status'='running'
      AND g.facts->>'completed_at' IS NULL AND g.facts->>'status' IS NULL
    RETURNING g.identity
), prompt AS (
    -- The complete receipt belongs to the immutable terminal. Its lookup
    -- guard contains prompt evidence only. Preserve an earlier template and
    -- redacted path exactly as upsert_tx does for the original turn.
    INSERT INTO public.publication_guards AS prior(store_id,relation,identity,facts)
    SELECT $1,'control_agent_execution_runtime_receipts',$13::JSONB->>'prompt_identity',
        JSONB_BUILD_OBJECT('agent_execution_id',$4::text,'prompt_kind','original','turn_index',0,
            'runtime_receipt_id',$13::JSONB->>'prompt_id','prompt_template_id',NULL,
            'prompt_template_version',NULL,'prompt_sha256',NULL,'redacted_prompt_artifact_path',NULL,
            'expected_output_contract_snapshot_sha256',NULL,'expected_output_contract_snapshot_path',NULL,
            'repair_or_settlement_reason',NULL)
    FROM terminal WHERE $13::JSONB->'terminal'->'receipt'->>'agent_execution_id'=$4
    ON CONFLICT(store_id,relation,identity) DO UPDATE SET
        facts=prior.facts || JSONB_BUILD_OBJECT('runtime_receipt_id',EXCLUDED.facts->'runtime_receipt_id')
        WHERE prior.facts->>'agent_execution_id'=$4 AND prior.facts->>'prompt_kind'='original'
          AND prior.facts->'turn_index'='0'::jsonb
    RETURNING identity
), runtime AS (
    -- Same merge as agent_execution_runtime_facts::upsert_tx. The terminal
    -- record can omit earlier session, preflight and quota observations.
    INSERT INTO public.publication_guards AS prior(store_id,relation,identity,facts)
    SELECT $1,'control_agent_execution_runtime_facts',$4,($13::JSONB->'runtime') ||
        JSONB_BUILD_OBJECT('would_select_tier_id',NULL,'would_select_trigger_raw',NULL,
                           'would_select_decision_json',NULL)
    FROM terminal WHERE $13::JSONB->'runtime'->>'agent_execution_id'=$4
    ON CONFLICT (store_id,relation,identity) DO UPDATE SET facts =
        EXCLUDED.facts || JSONB_BUILD_OBJECT(
            'created_at',prior.facts->'created_at',
            'would_select_tier_id',prior.facts->'would_select_tier_id',
            'would_select_trigger_raw',prior.facts->'would_select_trigger_raw',
            'would_select_decision_json',prior.facts->'would_select_decision_json',
            'session_reuse_reason',COALESCE(NULLIF(EXCLUDED.facts->'session_reuse_reason','null'),prior.facts->'session_reuse_reason'),
            'quota_ledger_id',COALESCE(NULLIF(EXCLUDED.facts->'quota_ledger_id','null'),prior.facts->'quota_ledger_id'),
            'runtime_preflight_phase',COALESCE(NULLIF(EXCLUDED.facts->'runtime_preflight_phase','null'),prior.facts->'runtime_preflight_phase'),
            'runtime_preflight_attempt_count',COALESCE(NULLIF(EXCLUDED.facts->'runtime_preflight_attempt_count','null'),prior.facts->'runtime_preflight_attempt_count'),
            'runtime_preflight_remediation',COALESCE(NULLIF(EXCLUDED.facts->'runtime_preflight_remediation','null'),prior.facts->'runtime_preflight_remediation'),
            'runtime_preflight_provider_launched',COALESCE(NULLIF(EXCLUDED.facts->'runtime_preflight_provider_launched','null'),prior.facts->'runtime_preflight_provider_launched'),
            'runtime_preflight_json',COALESCE(NULLIF(EXCLUDED.facts->'runtime_preflight_json','null'),prior.facts->'runtime_preflight_json'))
    WHERE prior.facts->>'agent_execution_id'=$4
    RETURNING identity
), closed_claim AS (
    UPDATE public.publication_guards d
    SET facts=d.facts || jsonb_build_object('claim_state','closed',
        'closed_at',$13::jsonb->>'agent_completed_at','updated_at',$13::jsonb->>'agent_completed_at')
    FROM terminal, public.publication_guards c
    WHERE c.store_id=$1 AND c.relation='control_artifact_source_generation_claims'
      AND c.facts->>'agent_execution_id'=$4 AND c.facts->>'source_work_item_id'=$13::jsonb->>'claim'
      AND c.facts->>'superseded'='0' AND c.facts->>'pending_retry' IS NULL
      AND d.store_id=c.store_id AND d.relation='detail_artifact_source_generation_claims'
      AND d.identity=c.identity AND d.facts->>'claim_state'='active' AND d.facts->>'closed_at' IS NULL
    RETURNING d.identity
), retired AS (
    DELETE FROM public.publication_guards g USING terminal
    WHERE g.store_id=$1 AND ((g.relation='agent_executions' AND g.identity=$4)
      OR (g.relation='artifact_source_generation_claims' AND g.facts->>'agent_execution_id'=$4
          AND g.facts->>'source_work_item_id'=($13::JSONB->>'claim')))
    RETURNING g.identity
)
SELECT (SELECT generation FROM terminal), (SELECT lease_until_ms FROM leased),
    (SELECT COUNT(*) FROM retired)=2
    AND (SELECT COUNT(*) FROM closed_claim)=1
    AND (SELECT COUNT(*) FROM finished)=1
    AND (SELECT COUNT(*) FROM runtime)=1
    AND (SELECT COUNT(*) FROM prompt)=CASE WHEN $13::JSONB->'terminal'->>'receipt' IS NULL THEN 0 ELSE 1 END
    AND (SELECT COUNT(*) FROM metadata)=(SELECT COUNT(*) FROM artifacts)
    AND (SELECT COUNT(*) FROM linked_drafts)=(SELECT COUNT(*) FROM locations) AND
    (SELECT COUNT(*) FROM proofs)=(SELECT COUNT(*) FROM versions WHERE proof IS NOT NULL)
