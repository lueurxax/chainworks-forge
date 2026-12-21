-- Installed only after a verified import under the daemon's singleton.
CREATE TABLE execution_storage_binding (
    singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
    store_id TEXT NOT NULL
);
CREATE TABLE work_completion_refs (
    work_item_id TEXT NOT NULL,
    attempt_count INTEGER NOT NULL,
    receipt_id TEXT NOT NULL UNIQUE,
    receipt_hash TEXT NOT NULL CHECK (LENGTH(receipt_hash) = 64),
    PRIMARY KEY (work_item_id, attempt_count)
);
CREATE TABLE work_completion_outbox (
    work_item_id TEXT PRIMARY KEY NOT NULL,
    attempt_count INTEGER NOT NULL,
    kind TEXT NOT NULL,
    run_id TEXT,
    stage_id TEXT,
    agent_execution_id TEXT,
    completed_at TEXT,
    receipt_id TEXT NOT NULL UNIQUE
);
CREATE INDEX work_items_completion_run ON work_items(run_id, status)
    WHERE status = 'completion_pending';

CREATE TRIGGER execution_binding_singleton BEFORE INSERT ON execution_storage_binding
WHEN EXISTS (SELECT 1 FROM execution_storage_binding)
BEGIN SELECT RAISE(ABORT, 'execution_store_immutable'); END;
CREATE TRIGGER execution_binding_immutable BEFORE UPDATE ON execution_storage_binding
BEGIN SELECT RAISE(ABORT, 'execution_store_immutable'); END;
CREATE TRIGGER execution_binding_required BEFORE DELETE ON execution_storage_binding
BEGIN SELECT RAISE(ABORT, 'execution_store_required'); END;
CREATE TRIGGER work_completion_ref_immutable BEFORE UPDATE ON work_completion_refs
BEGIN SELECT RAISE(ABORT, 'completion_receipt_immutable'); END;
CREATE TRIGGER work_completion_ref_required BEFORE DELETE ON work_completion_refs
BEGIN SELECT RAISE(ABORT, 'completion_receipt_required'); END;
CREATE TRIGGER work_completion_no_replacement BEFORE INSERT ON work_completion_refs
WHEN EXISTS (SELECT 1 FROM work_completion_refs
             WHERE (work_item_id = NEW.work_item_id AND attempt_count = NEW.attempt_count)
                OR receipt_id = NEW.receipt_id)
BEGIN SELECT RAISE(ABORT, 'completion_receipt_immutable'); END;
CREATE TRIGGER work_completion_no_overwrite BEFORE INSERT ON work_completion_outbox
WHEN EXISTS (SELECT 1 FROM work_completion_outbox
             WHERE work_item_id = NEW.work_item_id OR receipt_id = NEW.receipt_id)
BEGIN SELECT RAISE(ABORT, 'completion_intent_immutable'); END;

-- The transaction that checks the claim and accepts the artifact also
-- reserves the exact completion. No terminal success is visible on commit.
CREATE TRIGGER work_completion_reserve AFTER UPDATE OF status ON work_items
WHEN NEW.status = 'completed' AND OLD.status NOT IN ('completed', 'completion_pending')
BEGIN
    INSERT INTO work_completion_outbox
        (work_item_id, attempt_count, kind, run_id, stage_id, agent_execution_id, completed_at, receipt_id)
    VALUES (NEW.id, NEW.attempt_count, NEW.kind, NEW.run_id, NEW.stage_id,
        CASE WHEN JSON_VALID(NEW.payload_json) THEN
          JSON_EXTRACT(NEW.payload_json, '$.p058_claimed.agent_execution_id') END,
        NEW.completed_at, LOWER(HEX(RANDOMBLOB(16))));
    UPDATE work_items SET status = 'completion_pending', completed_at = NULL WHERE id = NEW.id;
END;
CREATE TRIGGER work_completion_no_seed BEFORE INSERT ON work_items
WHEN NEW.status IN ('completed', 'completion_pending')
BEGIN SELECT RAISE(ABORT, 'completion_requires_claim'); END;
CREATE TRIGGER work_completion_fence BEFORE UPDATE ON work_items
WHEN OLD.status = 'completion_pending' AND (
    NEW.status NOT IN ('completion_pending', 'completed') OR NEW.id IS NOT OLD.id OR
    NEW.kind IS NOT OLD.kind OR NEW.attempt_count IS NOT OLD.attempt_count OR
    NEW.run_id IS NOT OLD.run_id OR NEW.stage_id IS NOT OLD.stage_id OR
    NEW.completed_at IS NOT NULL OR
    (CASE WHEN JSON_VALID(NEW.payload_json) THEN
        JSON_EXTRACT(NEW.payload_json, '$.p058_claimed.agent_execution_id') END)
        IS NOT (CASE WHEN JSON_VALID(OLD.payload_json) THEN
        JSON_EXTRACT(OLD.payload_json, '$.p058_claimed.agent_execution_id') END) OR
    (NEW.status = 'completed' AND NOT EXISTS (
        SELECT 1 FROM work_completion_refs r JOIN work_completion_outbox o
          ON o.receipt_id = r.receipt_id AND o.work_item_id = r.work_item_id
         AND o.attempt_count = r.attempt_count
        WHERE r.work_item_id = OLD.id AND r.attempt_count = OLD.attempt_count))
)
BEGIN SELECT RAISE(ABORT, 'completion_not_confirmed'); END;
CREATE TRIGGER work_completion_keep_pending BEFORE DELETE ON work_items
WHEN OLD.status = 'completion_pending'
BEGIN SELECT RAISE(ABORT, 'completion_not_confirmed'); END;
CREATE TRIGGER work_completion_confirm AFTER INSERT ON work_completion_refs
WHEN EXISTS (SELECT 1 FROM work_completion_outbox WHERE receipt_id = NEW.receipt_id)
BEGIN
    UPDATE work_items SET status = 'completed'
      WHERE id = NEW.work_item_id AND attempt_count = NEW.attempt_count AND status = 'completion_pending';
    SELECT CASE WHEN CHANGES() <> 1 THEN RAISE(ABORT, 'completion_attempt_changed') END;
    DELETE FROM work_completion_outbox WHERE receipt_id = NEW.receipt_id;
END;
CREATE TRIGGER work_completion_immutable BEFORE UPDATE ON work_completion_outbox
BEGIN SELECT RAISE(ABORT, 'completion_intent_immutable'); END;
CREATE TRIGGER work_completion_keep_intent BEFORE DELETE ON work_completion_outbox
WHEN NOT EXISTS (SELECT 1 FROM work_completion_refs r
                 WHERE r.work_item_id = OLD.work_item_id AND r.attempt_count = OLD.attempt_count
                   AND r.receipt_id = OLD.receipt_id)
BEGIN SELECT RAISE(ABORT, 'completion_intent_unconfirmed'); END;
CREATE TRIGGER work_completion_success_requires_receipt BEFORE UPDATE OF status ON work_items
WHEN NEW.status = 'completion_pending'
 AND NOT EXISTS (SELECT 1 FROM work_completion_outbox WHERE work_item_id = NEW.id
                 AND attempt_count = NEW.attempt_count)
BEGIN SELECT RAISE(ABORT, 'completion_intent_missing'); END;
