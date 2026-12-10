SELECT COUNT(*),COALESCE(SUM(length(CAST(recipient_json AS BLOB))+length(CAST(sources_json AS BLOB))),0),COALESCE(MAX(rowid),0),
           EXISTS(SELECT 1 FROM review_source_release_admissions WHERE run_id=?1 AND recipient_shape_valid=0)
         FROM review_source_release_admissions WHERE run_id=?1 AND
         CASE WHEN json_valid(recipient_json) THEN json_extract(recipient_json,'$.kind') END='agent'
           AND CASE WHEN json_valid(recipient_json) THEN json_extract(recipient_json,'$.agent_execution_id') END=?2
           AND CASE WHEN json_valid(recipient_json) THEN json_extract(recipient_json,'$.stage_execution_id') END=?3
