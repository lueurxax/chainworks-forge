-- Match the live claim, exact attempt, stage and latest gate decision. A
-- broker must also present its non-reconstructible handle to the Rust guard.
WITH guards AS NOT MATERIALIZED (
    SELECT relation,identity,facts FROM public.publication_guards WHERE store_id=$1
)
SELECT w.payload_json,w.id AS work_item_id,w.attempt_count,c.facts->>'created_at' AS claimed_at,
       c.facts->>'current_session_generation_id' AS current_session_generation_id,
       s.facts->>'stage_id' AS stage_id,a.facts->>'agent_id' AS agent_id,a.facts->>'provider' AS provider,
       r.facts->>'idea_id' AS idea_id,r.facts->>'workflow_snapshot_hash' AS workflow_sha256,
       r.facts->>'catalog_snapshot_hash' AS catalog_sha256,
       r.facts->>'context_version' AS context_version,(s.facts->>'iteration')::BIGINT AS iteration,
       b.facts->>'execution_facts_json' AS execution_facts_json,
       (SELECT p.facts::text FROM guards p
        JOIN guards i ON i.relation='ideas' AND i.identity=r.facts->>'idea_id' AND i.facts->>'id'=i.identity
        WHERE p.relation='review_source_access_policies' AND p.identity=r.identity
          AND p.facts->>'run_id'=r.identity) AS source_policy,
       COALESCE(ap.decision='granted',FALSE) AS approval_granted
FROM guards r JOIN guards s ON s.relation='stage_executions' AND s.identity=$3
    AND s.facts->>'run_id'=r.identity AND s.facts->>'status'='running'
    AND s.facts->>'stage_id'=r.facts->>'current_state'
JOIN guards a ON a.relation='agent_executions' AND a.identity=$4 AND a.facts->>'stage_execution_id'=s.identity
    AND a.facts->>'status'='running' AND a.facts->>'owner_kind'='stage_execution' AND a.facts->>'owner_id'=s.identity
JOIN guards c ON c.relation='artifact_source_generation_claims' AND c.facts->>'agent_execution_id'=a.identity
    AND c.facts->>'owner_kind'='stage_execution' AND c.facts->>'owner_id'=s.identity
    AND c.facts->>'stage_execution_id'=s.identity AND c.facts->>'run_id'=r.identity
    AND c.facts->>'claim_state'='active' AND c.facts->>'closed_at' IS NULL
    AND c.facts->>'superseding_work_item_id' IS NULL AND c.facts->>'superseded_at' IS NULL
    AND c.facts->>'superseded_by_agent_execution_id' IS NULL
JOIN public.work_items w ON w.store_id=$1 AND w.run_id=r.identity AND w.stage_id=s.facts->>'stage_id'
    AND w.id=c.facts->>'source_work_item_id' AND w.kind='invoke_agent' AND w.status='running'
    AND w.payload_json::JSONB->>'workflow_data_plane'='forge_api_v1'
    AND w.payload_json::JSONB->>'workflow_output_execution'=a.identity
    AND w.payload_json::JSONB->'p058_claimed'->>'agent_execution_id'=a.identity
    AND w.payload_json::JSONB->>'agent_id'=a.facts->>'agent_id'
    AND w.payload_json::JSONB->>'stage_execution_id'=s.identity
LEFT JOIN guards b ON b.relation='execution_source_scopes' AND b.identity=$5
    AND b.facts->>'work_item_id'=w.id AND b.facts->>'agent_execution_id'=a.identity
    AND b.facts->>'stage_execution_id'=s.identity AND b.facts->>'run_id'=r.identity
    AND b.facts->>'state'='observed'
LEFT JOIN LATERAL (
    SELECT p.facts->>'decision' AS decision,p.facts->>'decided_at' AS decided_at,
           (p.facts->>'rowid')::BIGINT AS ord
    FROM guards g JOIN guards p ON p.relation='approvals' AND p.identity=g.identity
        AND p.facts->>'run_id'=r.identity AND p.facts->>'stage_id'=w.stage_id
    WHERE g.relation='workflow_gate_approval_attempts' AND g.facts->>'stage_execution_id'=s.identity
    ORDER BY ord DESC LIMIT 1
) ap ON TRUE
WHERE r.relation='runs' AND r.identity=$2 AND r.facts->>'cancellation_requested_at' IS NULL
    AND NOT EXISTS(SELECT 1 FROM guards z WHERE z.relation='review_source_quarantine')
    AND NOT EXISTS(SELECT 1 FROM guards z WHERE z.relation='host_interruption_affected_executions'
                   AND z.facts->>'agent_execution_id'=$4)
    AND ($5 IS NULL OR EXISTS (SELECT 1 FROM guards h WHERE h.relation='execution_source_controller'
        AND h.identity='1' AND h.facts->>'epoch'=b.facts->>'controller_epoch'))
    AND (r.facts->>'status'='running' OR
        (r.facts->>'status'='waiting_approval' AND s.facts->>'stage_type'='manual_gate'
         AND s.facts->>'completed_at' IS NULL AND a.facts->>'completed_at' IS NULL
         AND ap.decision='granted' AND ap.decided_at IS NOT NULL
         AND NOT EXISTS (SELECT 1 FROM guards n WHERE n.relation IN ('stage_executions','approvals')
           AND n.facts->>'run_id'=r.identity AND n.facts->>'stage_id'=w.stage_id
           AND (n.facts->>'rowid')::BIGINT>CASE WHEN n.relation='approvals' THEN ap.ord
                                              ELSE (s.facts->>'rowid')::BIGINT END)))
