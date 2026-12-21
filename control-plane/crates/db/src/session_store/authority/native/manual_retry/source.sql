-- The P091 full retry is eligible here only for a failed manual gate
-- with no provider work, quota, side effect, active retry or override.
-- Both the complete stage and P113 image must name this exact attempt.
SELECT s.facts::text,g.facts::text
FROM public.publication_guards s
JOIN public.publication_guards g ON g.store_id=s.store_id AND g.relation='stage_executions'
 AND g.identity=s.identity
WHERE s.store_id=$1 AND s.relation='control_stage_executions' AND s.identity=$4
  AND s.facts->>'id'=s.identity AND s.facts->>'run_id'=$2 AND s.facts->>'stage_id'=$3
  AND s.facts->>'stage_type'='manual_gate' AND s.facts->>'status'='failed'
  AND s.facts->>'completed_at' IS NOT NULL AND COALESCE(s.facts->>'settlement_kind','failed')='failed'
  AND s.facts->>'attempt_number'='1'
  AND $3 NOT IN ('commit_and_push_to_github','build_archive_and_push_connect','state_9_blocker_boundary_approval')
  AND COALESCE(s.facts->>'owner_agent','') NOT IN ('commit_and_push_to_github','build_archive_and_push_connect')
  AND NOT EXISTS(SELECT 1 FROM public.publication_guards o WHERE o.store_id=$1 AND (
    o.relation='review_source_quarantine'
    OR (o.relation IN ('control_side_effects','control_agent_executions','control_agent_retry_budget_ledger',
                          'control_scheduler_agents','agent_executions','control_artifact_source_generation_claims')
        AND o.facts->>'stage_execution_id'=$4)
    OR (o.facts->>'run_id'=$2 AND (
      (o.relation IN ('stage_executions','control_stage_executions') AND o.identity<>$4
        AND (o.facts->>'stage_id'=$3 OR o.facts->>'status' IN ('running','waiting_approval','pending')))
      OR o.relation IN ('control_agent_retry_budget_ledger','control_workflow_conflicts','control_side_effects',
          'control_legacy_discovery_overrides','control_artifact_source_generation_claims',
          'control_retry_stage_execution_authorities','retry_stage_execution_authorities')
      OR (o.relation IN ('approvals','control_approvals') AND o.facts->>'decision' IN ('pending','requested'))
    ))))
  AND NOT EXISTS(SELECT 1 FROM public.work_items w WHERE w.store_id=$1 AND w.run_id=$2
      AND w.status IN ('pending','running'))
FOR UPDATE OF s,g
