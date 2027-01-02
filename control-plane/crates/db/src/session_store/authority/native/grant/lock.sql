-- Lock order matches the publisher. A source pinned during checkpoint
-- publication cannot be replaced until its exact revision is acknowledged.
-- The compact readback cannot represent these inputs (readback::prepare).
SELECT EXISTS(SELECT 1 FROM public.publication_guards e
 WHERE e.store_id=$1 AND e.facts->>'run_id'=$2 AND e.relation IN (
    'control_artifact_contract_generations','control_active_artifact_contracts',
    'control_artifact_contract_overrides','control_artifact_contract_advisories',
    'control_closeout_gate_generations','control_code_writer_completion_receipt_links',
    'control_validation_failure_records'))
 FROM public.publication_guards r
 JOIN public.publication_guards c ON c.store_id=r.store_id AND c.relation='runs' AND c.identity=r.identity
 JOIN public.publication_guards b ON b.store_id=r.store_id AND b.relation='control_run_snapshots' AND b.identity=r.identity
 WHERE r.store_id=$1 AND r.relation='control_runs' AND r.identity=$2
  AND r.facts->>'id'=$2 AND c.facts->>'id'=$2 AND b.facts->>'id'=$2
  AND r.facts->>'status'=$9 AND c.facts->>'status'=$9
  AND r.facts->>'current_state'=$3 AND c.facts->>'current_state'=$3
  AND r.facts->>'idea_id'=c.facts->>'idea_id'
  AND r.facts->>'completed_at' IS NULL AND r.facts->>'cancellation_requested_at' IS NULL
  AND r.facts->>'cancellation_settled_at' IS NULL AND c.facts->>'cancellation_requested_at' IS NULL
  AND b.facts->>'versioned_api'='1'
  AND b.facts->>'workflow_snapshot_json'=$4 AND b.facts->>'catalog_snapshot_json'=$5
  AND r.facts->>'agent_catalog_yaml_path' IS NOT DISTINCT FROM $6
  AND b.facts->>'workflow_snapshot_hash'=$7 AND c.facts->>'workflow_snapshot_hash'=$7
  AND r.facts->>'workflow_snapshot_hash'=$7
  AND b.facts->>'catalog_snapshot_hash'=$8 AND c.facts->>'catalog_snapshot_hash'=$8
  AND r.facts->>'catalog_snapshot_hash'=$8
 FOR UPDATE OF r,c,b
