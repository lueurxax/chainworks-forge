-- Human publications are indexed independently of machine outputs. A version
-- may reuse a digest, but every read starts at its run and publication.
CREATE TABLE human_file_publications (
    version_id TEXT PRIMARY KEY,
    run_id TEXT NOT NULL REFERENCES runs(id),
    publication_key TEXT NOT NULL,
    title TEXT NOT NULL,
    published_at TEXT NOT NULL,
    approval_id TEXT REFERENCES approvals(id),
    audience_principal TEXT,
    mime_type TEXT NOT NULL,
    sha256 TEXT NOT NULL CHECK(length(sha256)=64),
    byte_length INTEGER NOT NULL CHECK(byte_length>=0),
    sources_json TEXT NOT NULL,
    request_hash TEXT NOT NULL,
    UNIQUE(run_id,publication_key)
);
CREATE INDEX human_file_run_list ON human_file_publications(run_id,published_at DESC,version_id);
CREATE TABLE human_file_components (
    version_id TEXT NOT NULL REFERENCES human_file_publications(version_id),
    ordinal INTEGER NOT NULL CHECK(ordinal>=0),
    title TEXT NOT NULL,
    mime_type TEXT NOT NULL,
    sha256 TEXT NOT NULL CHECK(length(sha256)=64),
    byte_length INTEGER NOT NULL CHECK(byte_length>=0),
    workflow_generation INTEGER,
    workflow_name TEXT,
    CHECK((workflow_generation IS NULL)=(workflow_name IS NULL)),
    PRIMARY KEY(version_id,ordinal)
) WITHOUT ROWID;
CREATE TABLE human_file_chunks (
    object_sha256 TEXT NOT NULL,
    ordinal INTEGER NOT NULL,
    chunk_sha256 TEXT NOT NULL,
    body BLOB NOT NULL,
    PRIMARY KEY(object_sha256,ordinal)
) WITHOUT ROWID;

-- Direct seed and historical artifact authorization spans every run sharing
-- that idea. Only accepted workflow versions carry run-local publication authority.
CREATE TRIGGER human_file_require_versioned_source BEFORE INSERT ON human_file_publications
WHEN json_type(NEW.sources_json) IS NOT 'array' OR json_array_length(NEW.sources_json)=0
  OR EXISTS (
      SELECT 1 FROM json_each(NEW.sources_json) j
      WHERE j.value ->> '$.type' IS NOT 'workflow_output'
         OR j.value ->> '$.source.run_id' IS NOT NEW.run_id
         OR NOT EXISTS (SELECT 1 FROM workflow_output_versions v
            WHERE v.run_id=NEW.run_id AND v.name=j.value ->> '$.source.name'
              AND v.generation=j.value ->> '$.source.producing_generation'
              AND v.sha256=j.value ->> '$.source.source_sha256')
  )
BEGIN
    SELECT RAISE(ABORT,'invalid human publication source');
END;

-- Only an existing approval pin to the exact accepted proposal is eligible.
-- Historical runs without one keep the original decision and no fabricated file.
CREATE VIEW human_pinned_proposals AS
SELECT p.approval_id,p.run_id,p.generation,a.requested_at,v.sha256,o.size_bytes,
       json_array(json_object('type','workflow_output','source',json_object(
           'run_id',p.run_id,'name','proposal_current','producing_generation',p.generation,'source_sha256',v.sha256))) AS sources_json
FROM workflow_approval_versions p
JOIN approvals a ON a.id=p.approval_id AND a.run_id=p.run_id
JOIN workflow_output_versions v ON v.run_id=p.run_id AND v.generation=p.generation AND v.name='proposal_current'
JOIN workflow_output_objects o ON o.sha256=v.sha256
WHERE a.stage_id <> 'state_9_blocker_boundary_approval'
  AND NOT EXISTS (SELECT 1 FROM workflow_output_absences x WHERE x.run_id=p.run_id AND x.name='proposal_current' AND x.generation>p.generation AND x.generation<=COALESCE(p.observed_generation,p.generation));
INSERT INTO human_file_publications
SELECT approval_id,run_id,'approval:'||approval_id,'Proposal',requested_at,approval_id,NULL,'text/markdown',sha256,size_bytes,sources_json,sha256 FROM human_pinned_proposals;
INSERT INTO human_file_components
SELECT approval_id,0,'Proposal','text/markdown',sha256,size_bytes,generation,'proposal_current' FROM human_pinned_proposals;
CREATE TRIGGER human_file_after_approval_pin AFTER INSERT ON workflow_approval_versions BEGIN
    INSERT INTO human_file_publications
    SELECT approval_id,run_id,'approval:'||approval_id,'Proposal',requested_at,approval_id,NULL,'text/markdown',sha256,size_bytes,sources_json,sha256 FROM human_pinned_proposals WHERE approval_id=NEW.approval_id;
    INSERT INTO human_file_components
    SELECT approval_id,0,'Proposal','text/markdown',sha256,size_bytes,generation,'proposal_current' FROM human_pinned_proposals WHERE approval_id=NEW.approval_id;
END;

-- The system commits its linked P094 version under a gate-attempt-specific key.
-- Stage, producer, approval ID and request time must identify the same decision.
CREATE TEMP VIEW historical_boundary_versions AS
SELECT g.run_id,s.id stage,g.generation,g.base_generation,g.idempotency_key,
       v.sha256,o.size_bytes,o.inline_body,CASE WHEN json_valid(CAST(o.inline_body AS TEXT))
            THEN CAST(o.inline_body AS TEXT) END body
FROM stage_executions s
JOIN workflow_output_generations g ON g.run_id=s.run_id AND g.stage_execution_id=s.id
   AND g.agent_execution_id IS NULL AND g.idempotency_key='p094:'||s.id||':link'
JOIN workflow_output_versions v USING(run_id,generation)
JOIN workflow_output_objects o USING(sha256)
WHERE s.stage_id='state_9_blocker_boundary_approval' AND v.name='blocker_boundary_approval_request';

CREATE TEMP TABLE historical_boundary_presentations AS
SELECT a.id approval_id,a.run_id,a.requested_at,v.generation,v.sha256,v.size_bytes,
       json_array(json_object('type','workflow_output','source',json_object(
           'run_id',a.run_id,'name','blocker_boundary_approval_request',
           'producing_generation',v.generation,'source_sha256',v.sha256))) sources_json
FROM historical_boundary_versions v JOIN approvals a ON a.run_id=v.run_id
 AND a.stage_id='state_9_blocker_boundary_approval'
LEFT JOIN workflow_output_approval_link_intents i ON i.run_id=v.run_id AND i.stage_execution_id=v.stage
 AND i.operation='quality_gate_boundary_link_v1'
WHERE (i.approval_id IS NULL OR (i.approval_id=a.id AND i.requested_at=a.requested_at
       AND i.expected_generation=v.base_generation AND i.idempotency_key=v.idempotency_key))
 AND (
      v.body ->> '$.schema_version'='blocker_boundary_approval_request_v1'
      AND v.body ->> '$.approval_link_state'='linked' AND v.body ->> '$.approval_id'=a.id
      AND v.body ->> '$.run_id'=a.run_id AND v.body ->> '$.approval_stage_id'=a.stage_id
      AND v.body ->> '$.approval_stage_execution_id'=v.stage AND v.body ->> '$.stage_execution_id'=v.stage
      AND v.body ->> '$.approval_requested_at'=a.requested_at);

INSERT INTO human_file_publications
SELECT approval_id,run_id,'approval:'||approval_id||':boundary','Blocker boundary approval',requested_at,
       approval_id,NULL,'application/json',sha256,size_bytes,sources_json,sha256
FROM historical_boundary_presentations GROUP BY approval_id HAVING COUNT(*)=1;
INSERT INTO human_file_components
SELECT a.approval_id,0,p.title,p.mime_type,p.sha256,p.byte_length,a.generation,'blocker_boundary_approval_request'
FROM historical_boundary_presentations a JOIN human_file_publications p ON p.version_id=a.approval_id AND p.sha256=a.sha256;

-- External historical questions require a verified
-- daemon-owned object read. Capture only existing upgrade candidates here.
CREATE TABLE human_file_historical_questions (
    run_id TEXT NOT NULL, generation INTEGER NOT NULL, stage TEXT NOT NULL, sha256 TEXT NOT NULL,
    PRIMARY KEY(run_id,generation)
) WITHOUT ROWID;
INSERT INTO human_file_historical_questions
SELECT v.run_id,v.generation,v.stage,v.sha256 FROM historical_boundary_versions v
WHERE v.inline_body IS NULL AND EXISTS (SELECT 1 FROM approvals a WHERE a.run_id=v.run_id AND a.stage_id='state_9_blocker_boundary_approval');
DROP TABLE historical_boundary_presentations;
DROP VIEW historical_boundary_versions;

-- P031 historically also recognizes format=report when report_kind is absent.
CREATE INDEX artifact_index_reports_by_run ON artifact_index(run_id,created_at)
WHERE report_kind IS NOT NULL OR format='report';
