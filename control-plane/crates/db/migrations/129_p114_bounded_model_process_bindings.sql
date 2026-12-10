-- A bounded local model API never owns a subprocess or filesystem capability.
-- Keep separately observed admission and finish without inventing a PID.
ALTER TABLE workflow_proposal_provider_processes RENAME TO workflow_proposal_provider_processes_v128;
DROP INDEX workflow_proposal_process_work_item;

CREATE TABLE workflow_proposal_provider_processes (
    run_id TEXT NOT NULL REFERENCES runs(id),
    stage_execution_id TEXT NOT NULL REFERENCES stage_executions(id),
    agent_execution_id TEXT NOT NULL REFERENCES agent_executions(id),
    source_work_item_id TEXT NOT NULL REFERENCES work_items(id),
    dispatch_key TEXT NOT NULL,
    process_kind TEXT NOT NULL CHECK(process_kind IN ('subprocess','in_process_fixture','bounded_model_api')),
    process_id INTEGER,
    process_group_id INTEGER,
    process_uid INTEGER,
    process_start_identity TEXT,
    bound_at TEXT NOT NULL,
    terminated_at TEXT,
    sandbox_lifetime TEXT,
    PRIMARY KEY(run_id,agent_execution_id,dispatch_key),
    CHECK((process_kind='subprocess' AND process_id IS NOT NULL AND process_id>0
           AND process_group_id IS NOT NULL AND process_group_id=process_id
           AND process_uid IS NOT NULL AND process_uid>=0
           AND process_start_identity IS NOT NULL AND length(process_start_identity)>0)
          OR (process_kind IN ('in_process_fixture','bounded_model_api') AND process_id IS NULL
              AND process_group_id IS NULL AND process_uid IS NULL AND process_start_identity IS NULL)),
    CHECK(sandbox_lifetime IS NULL OR (process_kind='subprocess' AND sandbox_lifetime='seatbelt_label_v1'))
) WITHOUT ROWID;

INSERT INTO workflow_proposal_provider_processes
SELECT run_id,stage_execution_id,agent_execution_id,source_work_item_id,dispatch_key,process_kind,
       process_id,process_group_id,process_uid,process_start_identity,bound_at,terminated_at,sandbox_lifetime
FROM workflow_proposal_provider_processes_v128;
DROP TABLE workflow_proposal_provider_processes_v128;

CREATE INDEX workflow_proposal_process_work_item
    ON workflow_proposal_provider_processes(run_id,stage_execution_id,source_work_item_id);
