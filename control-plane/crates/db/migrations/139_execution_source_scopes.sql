-- Private daemon receipts. Neither the active epoch nor an observed receipt grants
-- authority to a process presenting data read from this store.
CREATE TABLE execution_source_controller (
    singleton INTEGER PRIMARY KEY CHECK(singleton=1),
    epoch TEXT NOT NULL UNIQUE,
    identity_json TEXT NOT NULL CHECK(json_valid(identity_json))
);
CREATE TABLE execution_source_scopes (
    scope_id TEXT PRIMARY KEY NOT NULL,
    schema_version TEXT NOT NULL CHECK(schema_version='execution_source_scope_v1'),
    controller_epoch TEXT NOT NULL,
    controller_identity_json TEXT NOT NULL CHECK(json_valid(controller_identity_json)),
    run_id TEXT NOT NULL REFERENCES runs(id),
    stage_execution_id TEXT NOT NULL REFERENCES stage_executions(id),
    agent_execution_id TEXT NOT NULL REFERENCES agent_executions(id),
    work_item_id TEXT NOT NULL,
    generation INTEGER NOT NULL CHECK(generation>=0),
    execution_facts_json TEXT NOT NULL CHECK(json_valid(execution_facts_json)),
    runtime_layout_json TEXT NOT NULL CHECK(json_valid(runtime_layout_json)),
    state TEXT NOT NULL CHECK(state IN ('prepared','observed','revoked')),
    prepared_at TEXT NOT NULL,
    observed_at TEXT,
    observation_json TEXT CHECK(observation_json IS NULL OR json_valid(observation_json)),
    revoked_at TEXT,
    CHECK((observation_json IS NULL)=(observed_at IS NULL)),
    CHECK(state!='prepared' OR observed_at IS NULL),
    CHECK(state!='observed' OR observed_at IS NOT NULL),
    CHECK((state='revoked')=(revoked_at IS NOT NULL))
);
CREATE UNIQUE INDEX execution_source_one_live_scope ON execution_source_scopes(run_id,agent_execution_id)
    WHERE state!='revoked';
CREATE INDEX execution_source_scopes_epoch ON execution_source_scopes(controller_epoch,state);
CREATE TRIGGER execution_source_immutable_intent BEFORE UPDATE OF
    scope_id,schema_version,controller_epoch,controller_identity_json,run_id,stage_execution_id,
    agent_execution_id,work_item_id,generation,execution_facts_json,runtime_layout_json,prepared_at
    ON execution_source_scopes BEGIN SELECT RAISE(ABORT,'immutable execution scope'); END;
CREATE TRIGGER execution_source_lifecycle BEFORE UPDATE ON execution_source_scopes
    WHEN NOT ((OLD.state='prepared' AND NEW.state='observed') OR
              (OLD.state IN ('prepared','observed') AND NEW.state='revoked'
               AND NEW.observed_at IS OLD.observed_at AND NEW.observation_json IS OLD.observation_json))
    BEGIN SELECT RAISE(ABORT,'closed or invalid execution scope transition'); END;
