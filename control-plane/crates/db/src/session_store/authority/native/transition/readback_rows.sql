-- One statement snapshot of the run and its stages. The canonical run
-- rows are fenced before the first projection write. Only a stage edit can acknowledge progress.
, guards AS NOT MATERIALIZED (
    SELECT identity, relation, facts FROM public.publication_guards WHERE store_id=$1
), run AS MATERIALIZED (
    SELECT facts AS r FROM guards WHERE relation='control_runs' AND identity=$2
      AND facts->>'status'=$3 AND facts->>'current_state' IS NOT DISTINCT FROM $4
      AND facts->>'completed_at' IS NOT DISTINCT FROM $5
), stages AS MATERIALIZED (
    SELECT identity, facts AS s FROM guards WHERE relation='control_stage_executions'
      AND facts->>'run_id'=$2
), approvals AS MATERIALIZED (
    SELECT identity, facts AS a FROM guards WHERE relation='control_approvals'
      AND facts->>'run_id'=$2 AND facts->>'decision' IN ('requested','pending')
      AND $3 NOT IN ('completed','failed','cancelled')
), by_name AS MATERIALIZED (
    SELECT meta->>'name' AS name,count(*) AS copies,
        count(*) FILTER (WHERE meta->>'is_pinned'='0') AS unpinned
    FROM artifact_rows GROUP BY meta->>'name'
), noise AS (
    SELECT jsonb_build_object('run_id',$2::text,'artifact_count',sum(copies),
        'superseded_count',sum(copies-1),'duplicate_candidate_count',count(*) FILTER(WHERE copies>1),
        'archive_eligible_count',sum(unpinned),
        'updated_at_ms',floor(extract(epoch FROM $6::text::timestamptz)*1000)::bigint) AS data
    FROM by_name HAVING count(*)>0
), stale_noise AS (
    DELETE FROM public.publication_guards WHERE store_id=$1 AND relation='control_artifact_noise_summary'
        AND identity=$2 AND NOT EXISTS(SELECT 1 FROM noise)
), desired(relation,identity,facts) AS (
    SELECT 'record_artifact_index',id,jsonb_build_object(
        'artifact_id',id,'run_id',$2::text,'stage_id',meta->'stage_id','name',meta->'name',
        'format',meta->'format','file_path',meta->'file_path','is_pinned',meta->'is_pinned',
        'report_kind',meta->'report_kind','created_at',meta->'created_at') FROM artifact_rows
    UNION ALL
    SELECT 'control_artifact_noise_summary',$2,data FROM noise
    UNION ALL
    SELECT 'control_run_summaries',$2,jsonb_build_object(
        'run_id',$2::text,'idea_id',r->'idea_id','workflow_id',r->'workflow_id',
        'workflow_title',r->'workflow_title','status',r->'status',
        'workspace_root',r->'workspace_root','artifact_root',r->'artifact_root',
        'started_at',r->'started_at','completed_at',r->'completed_at',
        'cancellation_requested_at',r->'cancellation_requested_at',
        'cancellation_settled_at',r->'cancellation_settled_at',
        'chainworks_meta_root',r->'chainworks_meta_root',
        'total_stages',(SELECT count(*) FROM stages),
        'completed_stages',(SELECT count(*) FROM stages WHERE s->>'status'='completed'),
        'failed_stages',(SELECT count(*) FROM stages WHERE s->>'status'='failed'),
        'pending_approvals',(SELECT count(*) FROM approvals),
        'cancellation_settlement_summary',NULL,
        'implementation_self_assessment_summary_json',(SELECT facts->'implementation_self_assessment_summary_json'
             FROM guards WHERE relation='control_run_summaries' AND identity=$2),
        'implementation_completion_json',$7::text,'closeout_readiness_summary_json',NULL,'updated_at',$6::text)
    FROM run
    UNION ALL
    SELECT 'control_run_state_projections',$2,$8::jsonb FROM run
    UNION ALL
    SELECT 'control_stage_summaries',st.identity,jsonb_build_object(
        'stage_execution_id',st.identity,'run_id',$2::text,'stage_id',s->'stage_id','label',s->'label',
        'status',s->'status','attempt_number',s->'attempt_number',
        'has_artifacts',CASE WHEN EXISTS (SELECT 1 FROM artifact_rows
            WHERE meta->>'stage_id'=s->>'stage_id') THEN 1 ELSE 0 END,'has_validation_failure',0,
        'has_pending_approval',CASE WHEN EXISTS (SELECT 1 FROM approvals WHERE a->>'stage_id'=s->>'stage_id')
                                    THEN 1 ELSE 0 END,
        'terminal_reason',s->'terminal_reason','retry_authority_id',retry.identity,
        'is_retry_authoritative',CASE WHEN retry.identity IS NULL THEN 0 ELSE 1 END,
        'retry_authority_state',retry.facts->'authority_state','updated_at',$6::text)
    FROM stages st LEFT JOIN guards retry ON retry.relation='retry_stage_execution_authorities'
       AND retry.facts->>'target_stage_execution_id'=st.identity AND retry.facts->>'run_id'=$2
       AND retry.facts->>'authority_state'='active'
    UNION ALL
    SELECT 'control_approval_inbox',identity,jsonb_build_object(
        'approval_id',identity,'run_id',$2::text,'stage_id',a->'stage_id',
        'workflow_title',r->'workflow_title','requested_at',a->'requested_at',
        'expires_at',a->'expires_at','updated_at',$6::text)
    FROM approvals CROSS JOIN run
), stale_index AS (
    DELETE FROM public.publication_guards g WHERE g.store_id=$1 AND g.relation='record_artifact_index'
        AND g.facts->>'run_id'=$2 AND NOT EXISTS (SELECT 1 FROM artifact_rows WHERE id=g.identity)
), stale AS (
    DELETE FROM public.publication_guards g WHERE g.store_id=$1 AND g.relation='control_approval_inbox'
        AND g.facts->>'run_id'=$2 AND NOT EXISTS (SELECT 1 FROM approvals WHERE identity=g.identity)
), saved AS (
    INSERT INTO public.publication_guards AS prior(store_id,relation,identity,facts)
    SELECT $1,relation,identity,facts FROM desired
    ON CONFLICT(store_id,relation,identity) DO UPDATE SET facts=EXCLUDED.facts
        WHERE prior.facts->>'run_id'=$2
    RETURNING relation,identity
), applied AS (
    SELECT floor(extract(epoch FROM $6::text::timestamptz)*1000)::bigint AS at_ms
), marks AS (
    DELETE FROM public.publication_guards WHERE store_id=$1 AND relation='projection_invalidation_log'
        AND facts->>'run_id'=$2 AND (facts->>'projection_name',facts->>'source_name') IN
            (('run_summaries','runs'),('stage_summaries','stages'))
    RETURNING identity,facts
), consumed AS (
    -- Only the pending index is ephemeral. Retain the full record until
    -- the normal checkpoint and retention rules permit reaping.
    UPDATE public.publication_guards g SET facts=g.facts ||
        jsonb_build_object('is_consumed',1,'consumed_at_ms',applied.at_ms)
    FROM marks m CROSS JOIN applied
    WHERE g.store_id=$1 AND g.relation='record_projection_invalidation_log' AND g.identity=m.identity
      AND g.facts->>'is_consumed'='0' AND g.facts->>'primary_key'=$2
      AND g.facts->'id'=m.facts->'id'
      AND g.facts->'projection_name'=m.facts->'projection_name'
      AND g.facts->'source_name'=m.facts->'source_name'
    RETURNING (g.facts->>'id')::bigint AS frontier
), checkpointed AS (
    UPDATE public.publication_guards g SET facts=g.facts || jsonb_build_object(
        'watermark_ms',GREATEST((g.facts->>'watermark_ms')::bigint,applied.at_ms),
        'updated_at_ms',GREATEST((g.facts->>'updated_at_ms')::bigint,applied.at_ms),
        'first_healthy_at_ms',COALESCE((g.facts->>'first_healthy_at_ms')::bigint,applied.at_ms))
    FROM guards c CROSS JOIN applied
    WHERE g.store_id=$1 AND g.relation='detail_projection_cursors' AND g.identity=c.identity
      AND c.relation='control_projection_cursors' AND c.facts->>'is_poisoned'='0'
      AND c.facts->>'projection_name'='run_summaries' AND c.facts->>'source_name'='runs'
      AND $3 IN ('completed','failed','cancelled')
)
