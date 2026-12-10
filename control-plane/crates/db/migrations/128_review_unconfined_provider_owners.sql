-- Admission must protect future bytes too. Provider exits, prompt completion
-- and run status do not prove the absence of independent same-UID readers.
CREATE TABLE review_unconfined_provider_owners (
    owner TEXT PRIMARY KEY NOT NULL
) WITHOUT ROWID;

-- Old versions did not always write P113 admission receipts. Preserve every
-- plausible historical provider owner, even if a prompt or run is terminal.
-- The empty owner represents synthetic or unattributable provider execution.
INSERT OR IGNORE INTO review_unconfined_provider_owners(owner)
SELECT COALESCE(s.run_id,m.run_id,'')
FROM agent_executions a
LEFT JOIN stage_executions s ON s.id=COALESCE(a.stage_execution_id,a.origin_stage_execution_id)
LEFT JOIN lead_conflict_mediations m ON m.id=a.lead_mediation_record_id
UNION SELECT run_id FROM session_lineages
UNION SELECT run_id FROM agent_work_continuations
UNION SELECT COALESCE(run_id,'') FROM work_items
      WHERE kind IN ('invoke_agent','process_continuation','steward_analysis')
      AND (started_at IS NOT NULL OR status IN ('running','completed','failed'))
UNION SELECT '' FROM steward_analyses
UNION SELECT run_id FROM review_source_release_admissions
      WHERE CASE WHEN json_valid(recipient_json) THEN json_extract(recipient_json,'$.kind') END='agent';

-- Before this migration there was no complete recipient-specific record of
-- unconfined exposure. An empty recipient preserves that uncertainty on upgrade.
CREATE TABLE review_unconfined_provider_recipients (
    owner TEXT NOT NULL REFERENCES review_unconfined_provider_owners(owner),
    role_id TEXT NOT NULL,
    stage_execution_id TEXT NOT NULL,
    agent_execution_id TEXT NOT NULL,
    PRIMARY KEY (owner,role_id,stage_execution_id,agent_execution_id)
) WITHOUT ROWID;
INSERT INTO review_unconfined_provider_recipients SELECT owner,'','','' FROM review_unconfined_provider_owners;

CREATE VIEW review_protected_runs AS
SELECT r.id FROM runs r
WHERE EXISTS(SELECT 1 FROM review_source_access_policies p WHERE p.run_id=r.id)
   OR EXISTS(SELECT 1 FROM review_item_revisions i WHERE i.run_id=r.id)
   OR EXISTS(SELECT 1 FROM review_scope_plans s WHERE s.run_id=r.id)
   OR EXISTS(SELECT 1 FROM review_context_snapshots cs WHERE cs.run_id=r.id)
   OR CASE WHEN r.workflow_snapshot_json IS NULL THEN 0
           WHEN NOT json_valid(r.workflow_snapshot_json) THEN 1
           ELSE json_extract(r.workflow_snapshot_json,'$.review_context_contract_version') IS NOT NULL
             OR json_extract(r.workflow_snapshot_json,'$.workflow.review_context_contract_version') IS NOT NULL END;

CREATE TRIGGER review_source_guard_new_run AFTER INSERT ON runs
WHEN EXISTS(SELECT 1 FROM review_protected_runs WHERE id=NEW.id)
 AND EXISTS(SELECT 1 FROM review_unconfined_provider_owners WHERE owner<>NEW.id)
BEGIN SELECT RAISE(ABORT,'unconfined_provider_source_conflict'); END;

CREATE TRIGGER review_source_guard_run_snapshot AFTER UPDATE OF workflow_snapshot_json ON runs
WHEN EXISTS(SELECT 1 FROM review_protected_runs WHERE id=NEW.id)
 AND EXISTS(SELECT 1 FROM review_unconfined_provider_owners WHERE owner<>NEW.id)
BEGIN SELECT RAISE(ABORT,'unconfined_provider_source_conflict'); END;

-- First policy and older producers that introduce P113 records directly also
-- activate protection. Their writes must participate in the reciprocal check.
CREATE TRIGGER review_source_guard_policy BEFORE INSERT ON review_source_access_policies
WHEN EXISTS(SELECT 1 FROM review_unconfined_provider_owners WHERE owner<>NEW.run_id)
BEGIN SELECT RAISE(ABORT,'unconfined_provider_source_conflict'); END;

CREATE TRIGGER review_source_guard_item BEFORE INSERT ON review_item_revisions
WHEN EXISTS(SELECT 1 FROM review_unconfined_provider_owners WHERE owner<>NEW.run_id)
BEGIN SELECT RAISE(ABORT,'unconfined_provider_source_conflict'); END;

CREATE TRIGGER review_source_guard_scope BEFORE INSERT ON review_scope_plans
WHEN EXISTS(SELECT 1 FROM review_unconfined_provider_owners WHERE owner<>NEW.run_id)
BEGIN SELECT RAISE(ABORT,'unconfined_provider_source_conflict'); END;

-- Quarantine is computed once from the previous binary's historical exposure.
-- Keep its frozen records readable. The serving pool and all producers consult
-- the marker before accepting work or materializing source bytes.
CREATE TABLE review_source_quarantine (
    run_id TEXT PRIMARY KEY NOT NULL REFERENCES runs(id),
    reason TEXT NOT NULL CHECK (reason='unconfined_provider_source_conflict')
) WITHOUT ROWID;
INSERT INTO review_source_quarantine
SELECT p.id,'unconfined_provider_source_conflict' FROM review_protected_runs p
WHERE EXISTS (SELECT 1 FROM review_unconfined_provider_owners u WHERE u.owner<>p.id)
UNION
SELECT p.run_id,'unconfined_provider_source_conflict' FROM review_source_access_policies p
JOIN review_unconfined_provider_owners u ON u.owner=p.run_id
WHERE CASE WHEN NOT json_valid(p.rules_json) THEN 1
           WHEN json_type(p.rules_json)<>'array' THEN 1
           ELSE EXISTS (
               SELECT 1 FROM json_each(p.rules_json) r
               WHERE json_extract(r.value,'$.recipient.kind')='agent'
                 AND json_extract(r.value,'$.allowed')=0
           ) END;

-- Historical read APIs can freeze a paged view derived from retained sources.
-- Only normally serving stores use a first capture as a new enrollment.
CREATE TRIGGER review_source_guard_snapshot BEFORE INSERT ON review_context_snapshots
WHEN NOT EXISTS(SELECT 1 FROM review_source_quarantine)
 AND EXISTS(SELECT 1 FROM review_unconfined_provider_owners WHERE owner<>NEW.run_id)
BEGIN SELECT RAISE(ABORT,'unconfined_provider_source_conflict'); END;

CREATE TRIGGER review_source_guard_generation BEFORE INSERT ON workflow_output_generations
WHEN EXISTS(SELECT 1 FROM review_source_quarantine)
BEGIN SELECT RAISE(ABORT,'unconfined_provider_source_conflict'); END;
