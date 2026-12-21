-- Runtime lifetime is independent of broker authority. Retain the immutable
-- scope row; this queue records only the outstanding cleanup obligation.
CREATE TABLE execution_source_cleanup_queue (
    scope_id TEXT PRIMARY KEY NOT NULL REFERENCES execution_source_scopes(scope_id),
    state TEXT NOT NULL DEFAULT 'pending' CHECK(state IN ('pending','complete')),
    attempts INTEGER NOT NULL DEFAULT 0 CHECK(attempts >= 0),
    next_attempt_at INTEGER NOT NULL DEFAULT 0,
    completed_at INTEGER,
    CHECK((state='complete') = (completed_at IS NOT NULL))
);
CREATE INDEX execution_source_cleanup_due ON execution_source_cleanup_queue(next_attempt_at, scope_id)
    WHERE state='pending';

INSERT INTO execution_source_cleanup_queue(scope_id)
SELECT scope_id FROM execution_source_scopes WHERE state='revoked';

CREATE TRIGGER execution_source_enqueue_cleanup AFTER UPDATE OF state ON execution_source_scopes
WHEN OLD.state!='revoked' AND NEW.state='revoked'
BEGIN
    INSERT INTO execution_source_cleanup_queue(scope_id) VALUES(NEW.scope_id);
END;
