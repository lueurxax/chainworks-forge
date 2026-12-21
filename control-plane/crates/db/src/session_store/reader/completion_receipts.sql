-- Links are the canonical selection, while the history includes unlinked
-- receipts. A dangling or cross-run link must fail decoding, never vanish.
WITH requested AS (
    SELECT identity AS receipt_id, NULL::text AS agent_id, NULL::text AS stage_id,
           NULL::text AS linked_at FROM public.publication_guards
    WHERE store_id=$1 AND NOT $3 AND relation='control_code_writer_completion_receipts'
      AND facts->>'run_id'=$2
    UNION ALL
    SELECT facts->>'receipt_id', identity, facts->>'stage_execution_id', facts->>'updated_at'
    FROM public.publication_guards
    WHERE store_id=$1 AND $3 AND relation='control_code_writer_completion_receipt_links'
      AND facts->>'run_id'=$2
)
SELECT jsonb_build_object(
    'receipt', r.facts || jsonb_build_object(
        'strict_final_payload_enabled', (r.facts->>'strict_final_payload_enabled')::bigint<>0,
        'staged_repair_settlement_enabled', (r.facts->>'staged_repair_settlement_enabled')::bigint<>0,
        'completion_turn_attempted', (r.facts->>'completion_turn_attempted')::bigint<>0,
        'missing_outputs', (r.facts->>'missing_outputs')::jsonb,
        'stale_outputs', (r.facts->>'stale_outputs')::jsonb),
    'text_captures', COALESCE((
        SELECT jsonb_agg(facts || jsonb_build_object(
            'completion_text_truncated',(facts->>'completion_text_truncated')::bigint<>0,
            'extraction_input_truncated',(facts->>'extraction_input_truncated')::bigint<>0)
            ORDER BY (facts->>'turn_index')::bigint, (facts->>'prompt_kind') COLLATE "C")
        FROM public.publication_guards WHERE store_id=$1
          AND relation='control_code_writer_completion_text_captures'
          AND facts->>'receipt_id'=r.identity), '[]'::jsonb),
    'output_decisions', COALESCE((
        SELECT jsonb_agg(facts ORDER BY (facts->>'output_name') COLLATE "C")
        FROM public.publication_guards WHERE store_id=$1
          AND relation='control_code_writer_completion_output_decisions'
          AND facts->>'receipt_id'=r.identity), '[]'::jsonb),
    'settlement_rows', COALESCE((
        SELECT jsonb_agg(facts ORDER BY (facts->>'output_name') COLLATE "C")
        FROM public.publication_guards WHERE store_id=$1
          AND relation='control_code_writer_output_settlement_rows'
          AND facts->>'receipt_id'=r.identity), '[]'::jsonb),
    'prompt_evidence', (
        SELECT facts FROM public.publication_guards WHERE store_id=$1
          AND relation='control_agent_execution_runtime_receipts'
          AND facts->>'agent_execution_id'=r.facts->>'agent_execution_id'
          AND facts->>'prompt_kind'='code_writer_completion_repair'
        ORDER BY (facts->>'turn_index')::bigint LIMIT 1)
)::text
FROM requested q LEFT JOIN public.publication_guards r
    ON r.store_id=$1 AND r.relation='control_code_writer_completion_receipts'
   AND r.identity=q.receipt_id AND r.facts->>'id'=q.receipt_id AND r.facts->>'run_id'=$2
   AND (NOT $3 OR (r.facts->>'agent_execution_id'=q.agent_id AND r.facts->>'stage_execution_id'=q.stage_id))
ORDER BY q.linked_at COLLATE "C" DESC,
    (CASE WHEN $3 THEN r.facts->>'created_at' END) COLLATE "C" DESC,
    (r.facts->>'created_at') COLLATE "C", q.receipt_id COLLATE "C"
