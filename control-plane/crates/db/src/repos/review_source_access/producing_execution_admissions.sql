SELECT recipient_json,sources_json FROM review_source_release_admissions WHERE run_id=?1 AND rowid<=?4 AND
         CASE WHEN json_valid(recipient_json) THEN json_extract(recipient_json,'$.kind') END='agent'
           AND CASE WHEN json_valid(recipient_json) THEN json_extract(recipient_json,'$.agent_execution_id') END=?2
           AND CASE WHEN json_valid(recipient_json) THEN json_extract(recipient_json,'$.stage_execution_id') END=?3 ORDER BY rowid LIMIT 1025
