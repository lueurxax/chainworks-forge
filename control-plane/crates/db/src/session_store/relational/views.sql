CREATE OR REPLACE VIEW forge.workflow_git_push_holds WITH (security_invoker=true) AS
SELECT run_id, agent_execution_id FROM side_effects WHERE effect_kind='git_push' AND idempotency_key LIKE 'forge-release-v1:%' AND external_write_attempted=1 AND status NOT IN ('settled','reconciled');

CREATE OR REPLACE VIEW forge.review_protected_runs WITH (security_invoker=true) AS
SELECT r.id FROM runs r WHERE EXISTS(SELECT 1 FROM review_source_access_policies p WHERE p.run_id=r.id) OR EXISTS(SELECT 1 FROM review_item_revisions i WHERE i.run_id=r.id) OR EXISTS(SELECT 1 FROM review_scope_plans s WHERE s.run_id=r.id) OR EXISTS(SELECT 1 FROM review_context_snapshots cs WHERE cs.run_id=r.id) OR CASE WHEN r.workflow_snapshot_json IS NULL THEN false WHEN NOT forge.valid_json(r.workflow_snapshot_json) THEN true ELSE (r.workflow_snapshot_json::json#>>'{review_context_contract_version}') IS NOT NULL OR (r.workflow_snapshot_json::json#>>'{workflow,review_context_contract_version}') IS NOT NULL END;

CREATE OR REPLACE VIEW forge.human_pinned_proposals WITH (security_invoker=true) AS
SELECT p.approval_id,p.run_id,p.generation,a.requested_at,v.sha256,o.size_bytes, json_build_array(json_build_object('type','workflow_output','source',json_build_object( 'run_id',p.run_id,'name','proposal_current','producing_generation',p.generation,'source_sha256',v.sha256)))::text AS sources_json FROM workflow_approval_versions p JOIN approvals a ON a.id=p.approval_id AND a.run_id=p.run_id JOIN workflow_output_versions v ON v.run_id=p.run_id AND v.generation=p.generation AND v.name='proposal_current' JOIN workflow_output_objects o ON o.sha256=v.sha256 WHERE a.stage_id <> 'state_9_blocker_boundary_approval' AND NOT EXISTS (SELECT 1 FROM approval_presentation_requests q WHERE q.approval_id=p.approval_id) AND NOT EXISTS (SELECT 1 FROM workflow_output_absences x WHERE x.run_id=p.run_id AND x.name='proposal_current' AND x.generation>p.generation AND x.generation<=COALESCE(p.observed_generation,p.generation));

CREATE OR REPLACE VIEW forge.workflow_native_release_holds WITH (security_invoker=true) AS
SELECT run_id, agent_execution_id FROM workflow_git_push_holds UNION ALL SELECT run_id, agent_execution_id FROM side_effects WHERE effect_kind='connect_upload' AND idempotency_key LIKE 'forge-release-v1:%' AND external_write_attempted=1 AND status NOT IN ('settled','reconciled');

-- Carry-forward source ownership, scoped to the current store.
CREATE OR REPLACE VIEW forge.p039_agent_run_owners WITH (security_invoker=true) AS
SELECT a.id AS agent_execution_id,s.run_id FROM agent_executions a JOIN stage_executions s
  ON s.id=a.stage_execution_id OR s.id=a.origin_stage_execution_id
    OR (a.owner_kind='stage_execution' AND s.id=a.owner_id)
UNION SELECT a.id,m.run_id FROM agent_executions a JOIN lead_conflict_mediations m
  ON m.id=a.lead_mediation_record_id OR (a.owner_kind='lead_conflict_mediation' AND m.id=a.owner_id)
UNION SELECT a.id,l.run_id FROM agent_executions a JOIN session_lineages l ON l.id=a.session_lineage_id
UNION SELECT a.id,l.run_id FROM agent_executions a JOIN session_generations g ON g.id=a.session_generation_id
  JOIN session_lineages l ON l.id=g.lineage_id;

CREATE OR REPLACE VIEW forge.p039_run_resources WITH (security_invoker=true) AS
SELECT id AS run_id,COALESCE(NULLIF(worktree_root,''),workspace_root) AS resource_key FROM runs
UNION SELECT run_id,worktree_resource_key FROM work_items
UNION SELECT CASE WHEN forge.valid_json(payload_json) THEN forge.field(payload_json,'$.run_id') END,worktree_resource_key FROM work_items
UNION SELECT run_id,worktree_resource_key FROM background_leases
UNION SELECT run_id,worktree_resource_key FROM worktree_mutation_barriers;

CREATE OR REPLACE VIEW forge.p039_run_resource_peers WITH (security_invoker=true) AS
SELECT id AS source_run_id,id AS run_id FROM runs
UNION SELECT q.run_id,r.id FROM p039_run_resources q JOIN runs r
  ON COALESCE(NULLIF(r.worktree_root,''),r.workspace_root)=q.resource_key
WHERE q.resource_key IS NOT NULL AND q.resource_key<>'';
