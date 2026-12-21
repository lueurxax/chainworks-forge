-- Before a runtime exists, only a one-use cleanup identity exists. The key
-- authenticates native directory receipts and is never part of a scope receipt.
CREATE TABLE execution_source_creations (
    scope_id TEXT PRIMARY KEY NOT NULL CHECK(length(scope_id)=36),
    controller_epoch TEXT NOT NULL CHECK(length(controller_epoch)=36),
    controller_identity_json TEXT NOT NULL CHECK(json_valid(controller_identity_json) AND length(controller_identity_json)<=8192),
    lifetime_label TEXT NOT NULL CHECK(length(lifetime_label)=36),
    runtime_root TEXT NOT NULL CHECK(length(runtime_root)=49 AND substr(runtime_root,1,17)='/private/tmp/cws-'),
    custody_key BLOB NOT NULL CHECK(typeof(custody_key)='blob' AND length(custody_key)=32),
    attempts INTEGER NOT NULL DEFAULT 0 CHECK(attempts>=0),
    next_attempt_at INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX execution_source_creations_due ON execution_source_creations(next_attempt_at, scope_id);

-- The durable scope and its native receipt take over in this writer transaction.
CREATE TRIGGER execution_source_transfer_creation AFTER INSERT ON execution_source_scopes
WHEN EXISTS(SELECT 1 FROM execution_source_creations WHERE scope_id=NEW.scope_id)
BEGIN
    SELECT CASE WHEN NOT EXISTS(SELECT 1 FROM execution_source_creations c WHERE c.scope_id=NEW.scope_id
        AND c.controller_epoch=NEW.controller_epoch AND c.controller_identity_json=NEW.controller_identity_json
        AND c.lifetime_label=json_extract(NEW.runtime_layout_json,'$.lifetime_label')
        AND c.runtime_root=json_extract(NEW.runtime_layout_json,'$.runtime_root'))
        THEN RAISE(ABORT,'source_creation_identity_mismatch') END;
    DELETE FROM execution_source_creations WHERE scope_id=NEW.scope_id;
END;
