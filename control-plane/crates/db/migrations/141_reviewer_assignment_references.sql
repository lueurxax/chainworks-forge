-- The frozen cohort shares one body within its original run, pass and frontier.
CREATE TABLE review_assignment_bodies (
    run_id TEXT NOT NULL REFERENCES runs(id),
    review_pass_id TEXT NOT NULL REFERENCES stage_executions(id),
    frontier INTEGER NOT NULL CHECK(frontier >= 0),
    sha256 TEXT NOT NULL CHECK(length(sha256) = 64),
    body_json TEXT NOT NULL CHECK(json_valid(body_json)),
    PRIMARY KEY(run_id, review_pass_id, frontier, sha256),
    UNIQUE(run_id, review_pass_id, frontier)
) WITHOUT ROWID;
CREATE TABLE review_assignment_bindings (
    source_work_item_id TEXT PRIMARY KEY,
    run_id TEXT NOT NULL,
    review_pass_id TEXT NOT NULL,
    frontier INTEGER NOT NULL,
    role_id TEXT NOT NULL,
    sha256 TEXT NOT NULL,
    FOREIGN KEY(run_id,review_pass_id,frontier,sha256)
        REFERENCES review_assignment_bodies(run_id,review_pass_id,frontier,sha256)
) WITHOUT ROWID;
CREATE TRIGGER review_assignment_body_immutable BEFORE UPDATE ON review_assignment_bodies
BEGIN SELECT RAISE(ABORT,'immutable reviewer assignment'); END;
CREATE TRIGGER review_assignment_binding_immutable BEFORE UPDATE ON review_assignment_bindings
BEGIN SELECT RAISE(ABORT,'immutable reviewer binding'); END;
-- A worker may hold an old in-memory payload across a migration batch.
-- Accept its state transition only when the embedded value exactly matches
-- the committed canonical bytes. Replace the field in the same statement's
-- transaction. This also covers claim paths which update status and payload
-- together. A differing body or reference aborts the caller's statement.
CREATE TRIGGER review_assignment_preserve_reference BEFORE UPDATE OF payload_json ON work_items
WHEN json_valid(OLD.payload_json) AND json_type(OLD.payload_json,'$.reviewer_assignment_ref')='object'
 AND NOT CASE WHEN json_valid(NEW.payload_json) THEN
    (json_type(NEW.payload_json,'$.p113_reviewer_assignment') IS NULL
      AND json_extract(NEW.payload_json,'$.reviewer_assignment_ref') IS json_extract(OLD.payload_json,'$.reviewer_assignment_ref'))
    OR (json_type(NEW.payload_json,'$.reviewer_assignment_ref') IS NULL AND EXISTS (
      SELECT 1 FROM review_assignment_bindings a JOIN review_assignment_bodies b USING(run_id,review_pass_id,frontier,sha256)
      WHERE a.source_work_item_id=json_extract(OLD.payload_json,'$.reviewer_assignment_ref.source_work_item_id')
        AND a.run_id=NEW.run_id AND a.role_id=json_extract(NEW.payload_json,'$.agent_id')
        AND a.frontier=json_extract(NEW.payload_json,'$.p060_input_generation')
        AND a.sha256=json_extract(OLD.payload_json,'$.reviewer_assignment_ref.sha256')
        AND b.body_json=json_extract(NEW.payload_json,'$.p113_reviewer_assignment')
    )) ELSE 0 END
BEGIN SELECT RAISE(ABORT,'immutable reviewer assignment reference'); END;
CREATE TRIGGER review_assignment_merge_stale_payload AFTER UPDATE OF payload_json ON work_items
WHEN json_valid(OLD.payload_json) AND json_type(OLD.payload_json,'$.reviewer_assignment_ref')='object'
 AND json_type(NEW.payload_json,'$.p113_reviewer_assignment')='object'
BEGIN
    UPDATE work_items SET payload_json=json_set(json_remove(NEW.payload_json,'$.p113_reviewer_assignment'),
        '$.reviewer_assignment_ref',json_extract(OLD.payload_json,'$.reviewer_assignment_ref')) WHERE id=NEW.id;
END;
CREATE TABLE review_assignment_normalization_state (
    singleton INTEGER PRIMARY KEY CHECK(singleton=1), last_rowid INTEGER NOT NULL
);
INSERT INTO review_assignment_normalization_state VALUES(1,0);
CREATE TABLE review_assignment_normalization_issues (
    work_item_id TEXT PRIMARY KEY, payload_sha256 TEXT NOT NULL, reason TEXT NOT NULL
) WITHOUT ROWID;
