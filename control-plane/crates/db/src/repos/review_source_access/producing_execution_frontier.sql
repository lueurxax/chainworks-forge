SELECT count(*),
       coalesce(sum(octet_length(a.facts->>'recipient_json')::bigint
                   +octet_length(a.facts->>'sources_json')),0)::bigint,
       coalesce(max((a.facts->>'admission_order')::bigint),0),
       EXISTS(SELECT 1 FROM public.publication_guards a
              WHERE a.store_id=current_setting('chainworks.store_id')
                AND a.relation='control_review_source_release_admissions'
                AND a.facts->>'run_id'=$1
                AND (a.facts->>'recipient_shape_valid') IS DISTINCT FROM '1')
FROM public.publication_guards a
WHERE a.store_id=current_setting('chainworks.store_id')
  AND a.relation='control_review_source_release_admissions'
  AND a.facts->>'run_id'=$1
  AND md5(CASE WHEN a.facts->>'recipient_shape_valid'='1'
               THEN (a.facts->>'recipient_json')::jsonb->>'agent_execution_id' END)=md5($2)
  AND CASE WHEN a.facts->>'recipient_shape_valid'='1' THEN
      (a.facts->>'recipient_json')::jsonb->>'kind'='agent'
      AND (a.facts->>'recipient_json')::jsonb->>'agent_execution_id'=$2
      AND (a.facts->>'recipient_json')::jsonb->>'stage_execution_id'=$3
  ELSE false END
