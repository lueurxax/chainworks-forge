UPDATE public.run_progress SET applied_revision=$9
WHERE store_id=$1 AND run_id=$2 AND run_status=$3 AND current_state IS NOT DISTINCT FROM $4
  AND completed_at IS NOT DISTINCT FROM $5 AND revision=$9 AND applied_revision<revision
  AND (SELECT ok FROM artifacts_valid)
  AND (SELECT count(*) FROM consumed)=(SELECT count(*) FROM marks)
  AND (SELECT count(*) FROM saved)=2+(SELECT count(*) FROM artifact_rows)+(SELECT count(*) FROM noise)+(SELECT count(*) FROM approvals)+(SELECT count(*) FROM stages)
  AND EXISTS(SELECT 1 FROM saved WHERE relation='control_stage_summaries' AND identity=$10)
  AND ($3<>'waiting_approval' OR EXISTS(SELECT 1 FROM approvals WHERE a->>'stage_id'=$4))
RETURNING COALESCE((SELECT max(frontier) FROM consumed),0),(SELECT data::text FROM noise)
