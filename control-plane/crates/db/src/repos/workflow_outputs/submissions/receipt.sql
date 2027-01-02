SELECT g.generation, v.name, v.sha256
         FROM workflow_output_submissions s
         JOIN workflow_output_generations g ON g.run_id=s.run_id
           AND g.stage_execution_id=s.stage_execution_id AND g.base_generation=s.expected_generation
         LEFT JOIN workflow_output_versions v ON v.run_id=g.run_id AND v.generation=g.generation
         WHERE s.run_id=$1 AND s.stage_execution_id=$2 AND s.agent_execution_id=$3
           AND s.expected_generation=$4 AND s.idempotency_key=$5 AND s.request_hash=$6
           AND ((g.agent_execution_id=s.agent_execution_id AND g.idempotency_key=s.idempotency_key)
                OR (g.idempotency_key='restore:'||s.agent_execution_id||':'||g.agent_execution_id
                    AND EXISTS (
                      SELECT 1 FROM workflow_output_recovery_sources r
                      JOIN workflow_output_submission_origins o ON o.run_id=r.run_id
                        AND o.stage_execution_id=r.stage_execution_id
                        AND o.agent_execution_id=r.source_agent_execution_id
                        AND o.source_work_item_id=r.source_work_item_id
                      WHERE r.run_id=s.run_id AND r.stage_execution_id=s.stage_execution_id
                        AND r.expected_generation=s.expected_generation
                        AND r.source_agent_execution_id=s.agent_execution_id
                        AND r.agent_execution_id=g.agent_execution_id)))
         LIMIT $7
