-- Both released 137 lineages retain a pending question's immutable identity.
-- The newer one additionally retains its byte count. NATURAL JOIN intentionally
-- compares *every* original column: four on the historical schema, five on the
-- current one. Only the exact accepted system publication may supply its size.
CREATE TEMP VIEW accepted_historical_questions AS
    SELECT g.run_id,g.generation,s.id AS stage,v.sha256,o.size_bytes,
           o.inline_body IS NOT NULL AS is_inline
    FROM workflow_output_generations g
    JOIN stage_executions s ON s.id=g.stage_execution_id AND s.run_id=g.run_id
    JOIN workflow_output_versions v ON v.run_id=g.run_id AND v.generation=g.generation
    JOIN workflow_output_objects o ON o.sha256=v.sha256
    WHERE g.agent_execution_id IS NULL AND g.idempotency_key='p094:'||s.id||':link'
      AND s.stage_id='state_9_blocker_boundary_approval' AND v.name='blocker_boundary_approval_request'
      AND EXISTS (SELECT 1 FROM approvals a WHERE a.run_id=g.run_id AND a.stage_id=s.stage_id);

CREATE TEMP TABLE verified_historical_questions AS
SELECT accepted.run_id,accepted.generation,accepted.stage,accepted.sha256,accepted.size_bytes
FROM human_file_historical_questions NATURAL JOIN accepted_historical_questions AS accepted;

-- sqlx wraps this file and its ledger entry in a single SQLite transaction.
-- Refuse the whole migration before replacing the table if any row lost its
-- provenance or disagreed with the accepted size.
CREATE TEMP TABLE historical_question_check (
    original_count INTEGER,verified_count INTEGER,
    CONSTRAINT historical_question_metadata_mismatch CHECK (original_count=verified_count)
);
INSERT INTO historical_question_check
SELECT (SELECT count(*) FROM human_file_historical_questions),
       (SELECT count(*) FROM verified_historical_questions);

DROP TABLE human_file_historical_questions;
CREATE TABLE human_file_historical_questions (
    run_id TEXT NOT NULL, generation INTEGER NOT NULL, stage TEXT NOT NULL,
    sha256 TEXT NOT NULL, size_bytes INTEGER NOT NULL CHECK(size_bytes>=0),
    PRIMARY KEY(run_id,generation)
) WITHOUT ROWID;
INSERT INTO human_file_historical_questions(run_id,generation,stage,sha256,size_bytes)
SELECT run_id,generation,stage,sha256,size_bytes FROM verified_historical_questions;

-- The archived 137 decoded inline bodies immediately. Some never entered its
-- pending queue. Enroll the accepted versions it omitted for ordinary verified
-- recovery. Existing boundary publications were verified before entering the
-- writer, then rechecked under this transaction. Keep their published identities.
INSERT INTO human_file_historical_questions(run_id,generation,stage,sha256,size_bytes)
SELECT v.run_id,v.generation,v.stage,v.sha256,v.size_bytes FROM accepted_historical_questions v
WHERE v.is_inline AND EXISTS (SELECT 1 FROM _sqlx_migrations WHERE version=137
    AND hex(checksum)='7FE5B831BC7AD3A7406B005C5062BC64995D10EE7A34EA22B6959231E358B016F8670B23FC5C8D709AF990ADB8B6CDC1')
  AND NOT EXISTS (SELECT 1 FROM human_file_historical_questions q WHERE q.run_id=v.run_id AND q.generation=v.generation)
  AND NOT EXISTS (SELECT 1 FROM human_file_publications p JOIN human_file_components c USING(version_id)
      WHERE p.run_id=v.run_id AND p.publication_key GLOB 'approval:*:boundary'
        AND c.workflow_generation=v.generation AND c.workflow_name='blocker_boundary_approval_request');
DROP VIEW temp.accepted_historical_questions;
DROP TABLE temp.verified_historical_questions;
DROP TABLE temp.historical_question_check;
