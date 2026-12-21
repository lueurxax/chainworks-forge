-- A completed approval has exactly one continuation. Pass its four full
-- records to the same verifier used before re-opening the execution store.
SELECT jsonb_build_array(to_jsonb(l),to_jsonb(j),to_jsonb(a),to_jsonb(b))::text
FROM public.publication_guards l
JOIN public.publication_guards j ON j.store_id=l.store_id AND j.relation='control_command_journal'
  AND j.identity=(l.facts->>'outcome_json')::jsonb->>'journal_id'
JOIN public.publication_guards a ON a.store_id=l.store_id AND a.relation='control_approvals'
  AND a.identity=(l.facts->>'outcome_json')::jsonb->>'approval_id'
JOIN public.publication_guards b ON b.store_id=l.store_id AND b.relation='approvals'
  AND b.identity=a.identity
JOIN public.publication_guards link ON link.store_id=l.store_id AND link.identity=a.identity
  AND link.relation='workflow_gate_approval_attempts'
WHERE l.store_id=$1 AND l.relation='control_command_idempotency'
  AND l.facts->>'command'='approvals.resolve' AND l.facts->>'lease_state'='committed'
  AND (l.facts->>'outcome_json')::jsonb->>'advance_work_item_id'=$3
  AND a.facts->>'run_id'=$2 AND a.facts->>'decision'='granted' AND a.facts->>'stage_id'=$4
  AND link.facts->>'approval_id'=a.identity AND link.facts->>'stage_execution_id'=$5
  AND NOT EXISTS (SELECT 1 FROM public.publication_guards q
    WHERE q.store_id=$1 AND q.facts->>'run_id'=$2
      AND (q.relation='control_approval_inbox'
        OR (q.relation='control_artifact_contract_overrides' AND q.facts->>'active'='1')
        OR (q.relation='control_retry_stage_execution_authorities' AND q.facts->>'authority_state'='active')))
FOR SHARE OF l,j,a,b,link
