-- Capture-time commitments are independent of the page-object lookup index.
CREATE TABLE review_context_snapshot_commitments (
    run_id TEXT NOT NULL,
    snapshot_sha256 TEXT NOT NULL,
    page INTEGER NOT NULL CHECK(page>=-1),
    binding_sha256 TEXT NOT NULL CHECK(length(binding_sha256)=64),
    PRIMARY KEY(run_id,snapshot_sha256,page),
    FOREIGN KEY(run_id,snapshot_sha256) REFERENCES review_context_snapshots(run_id,sha256) ON DELETE CASCADE
) WITHOUT ROWID;
CREATE TRIGGER review_context_snapshot_commitment_immutable
BEFORE UPDATE ON review_context_snapshot_commitments
BEGIN SELECT RAISE(ABORT,'immutable review snapshot commitment'); END;

-- Only pre-upgrade captures can take the one-time full verification path.
CREATE TABLE review_context_unsealed_snapshots (
    run_id TEXT NOT NULL,
    sha256 TEXT NOT NULL,
    PRIMARY KEY(run_id,sha256),
    FOREIGN KEY(run_id,sha256) REFERENCES review_context_snapshots(run_id,sha256) ON DELETE CASCADE
) WITHOUT ROWID;
INSERT INTO review_context_unsealed_snapshots SELECT run_id,sha256 FROM review_context_snapshots;

CREATE TABLE review_context_page_admissions (
    admission_id TEXT PRIMARY KEY,
    run_id TEXT NOT NULL,
    snapshot_sha256 TEXT NOT NULL,
    page INTEGER NOT NULL CHECK(page>=0),
    principal_id TEXT NOT NULL,
    policy_version INTEGER NOT NULL,
    admitted_at TEXT NOT NULL,
    FOREIGN KEY(run_id,snapshot_sha256) REFERENCES review_context_snapshots(run_id,sha256)
);

-- Avoid inspecting principal page reads, other executions, or unrelated runs.
CREATE INDEX review_source_release_by_producer
ON review_source_release_admissions(
    run_id,
    CASE WHEN json_valid(recipient_json) THEN json_extract(recipient_json,'$.agent_execution_id') END,
    CASE WHEN json_valid(recipient_json) THEN json_extract(recipient_json,'$.stage_execution_id') END
) WHERE CASE WHEN json_valid(recipient_json) THEN json_extract(recipient_json,'$.kind') END='agent';

-- An unclassifiable admission may belong to any producer in its run. Index
-- the exception separately so normal reads can reject it without a run scan.
ALTER TABLE review_source_release_admissions ADD COLUMN recipient_shape_valid INTEGER
GENERATED ALWAYS AS (
    CASE WHEN json_valid(recipient_json) THEN COALESCE(
        json_extract(recipient_json,'$.run_id') = run_id AND
        CASE json_extract(recipient_json,'$.kind')
            WHEN 'agent' THEN
                json_type(recipient_json,'$.agent_execution_id')='text' AND length(json_extract(recipient_json,'$.agent_execution_id'))>0 AND
                json_type(recipient_json,'$.stage_execution_id')='text' AND length(json_extract(recipient_json,'$.stage_execution_id'))>0 AND
                json_type(recipient_json,'$.role_id')='text' AND length(json_extract(recipient_json,'$.role_id'))>0
            WHEN 'principal' THEN
                json_type(recipient_json,'$.principal_id')='text' AND length(json_extract(recipient_json,'$.principal_id'))>0
            ELSE 0
        END, 0)
    ELSE 0 END
) VIRTUAL;
CREATE INDEX review_source_release_malformed ON review_source_release_admissions(run_id)
WHERE recipient_shape_valid=0;
