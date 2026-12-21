-- Bounded lifecycle selection and indexed shared-object protection. The request
-- commitment remains in candidates when its external materialization is GC'd.
ALTER TABLE review_storage_candidates ADD COLUMN gc_retry_after_ms INTEGER NOT NULL DEFAULT 0;
ALTER TABLE review_storage_cleanup ADD COLUMN retry_after_ms INTEGER NOT NULL DEFAULT 0;
CREATE INDEX review_storage_gc_expired ON review_storage_candidates(gc_retry_after_ms,lease_until_ms,candidate_id)
 WHERE state IN ('reserved','prepared','discarded');
CREATE INDEX review_storage_gc_deleting ON review_storage_cleanup(retry_after_ms,marked_at_ms,candidate_id)
 WHERE state='deleting';
CREATE TABLE review_storage_candidate_objects (
 candidate_id TEXT NOT NULL REFERENCES review_storage_candidates(candidate_id) ON DELETE CASCADE,
 access_scope_id TEXT NOT NULL, sha256 TEXT NOT NULL,
 PRIMARY KEY(candidate_id,access_scope_id,sha256)
) WITHOUT ROWID;
CREATE INDEX review_storage_candidate_objects_scope ON review_storage_candidate_objects(access_scope_id,sha256,candidate_id);
INSERT OR IGNORE INTO review_storage_candidate_objects
 SELECT c.candidate_id,json_extract(o.value,'$.access_scope_id'),json_extract(o.value,'$.sha256')
 FROM review_storage_candidates c,json_each(c.manifest_json,'$.outputs') o;
INSERT OR IGNORE INTO review_storage_candidate_objects
 SELECT c.candidate_id,json_extract(d.value,'$.body.access_scope_id'),json_extract(d.value,'$.body.sha256')
 FROM review_storage_candidates c,json_each(c.manifest_json,'$.decisions') d;
CREATE TRIGGER review_storage_candidate_objects_insert AFTER INSERT ON review_storage_candidates BEGIN
 INSERT OR IGNORE INTO review_storage_candidate_objects
 SELECT NEW.candidate_id,json_extract(value,'$.access_scope_id'),json_extract(value,'$.sha256')
 FROM json_each(NEW.manifest_json,'$.outputs');
 INSERT OR IGNORE INTO review_storage_candidate_objects
 SELECT NEW.candidate_id,json_extract(value,'$.body.access_scope_id'),json_extract(value,'$.body.sha256')
 FROM json_each(NEW.manifest_json,'$.decisions');
END;
-- Eligibility timestamps make idle/future/deleted prefixes cheap to skip.
UPDATE review_storage_candidates SET gc_retry_after_ms=lease_until_ms WHERE state IN ('reserved','prepared');
UPDATE review_storage_candidates SET gc_retry_after_ms=9223372036854775807
 WHERE EXISTS(SELECT 1 FROM review_storage_cleanup x WHERE x.candidate_id=review_storage_candidates.candidate_id);
CREATE TRIGGER review_storage_candidate_gc_insert AFTER INSERT ON review_storage_candidates WHEN NEW.state IN ('reserved','prepared') BEGIN
 UPDATE review_storage_candidates SET gc_retry_after_ms=NEW.lease_until_ms WHERE candidate_id=NEW.candidate_id;
END;
CREATE TRIGGER review_storage_candidate_gc_lease AFTER UPDATE OF lease_until_ms ON review_storage_candidates WHEN NEW.state IN ('reserved','prepared') BEGIN
 UPDATE review_storage_candidates SET gc_retry_after_ms=NEW.lease_until_ms WHERE candidate_id=NEW.candidate_id;
END;
CREATE TABLE review_storage_archive_queue (
 event_id INTEGER PRIMARY KEY REFERENCES review_storage_acceptances(event_id),
 next_attempt_ms INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX review_storage_archive_queue_due ON review_storage_archive_queue(next_attempt_ms,event_id);
INSERT INTO review_storage_archive_queue(event_id)
 SELECT a.event_id FROM review_storage_acceptances a WHERE NOT EXISTS(SELECT 1 FROM review_storage_archives v WHERE v.event_id=a.event_id)
 AND (EXISTS(SELECT 1 FROM review_storage_locations l JOIN review_storage_routes r ON r.run_id=l.run_id WHERE l.candidate_id=a.candidate_id AND r.backend='postgresql_v1') OR EXISTS(SELECT 1 FROM review_storage_decisions d JOIN review_storage_routes r ON r.run_id=d.run_id WHERE d.candidate_id=a.candidate_id AND r.backend='postgresql_v1'));
CREATE TRIGGER review_storage_archive_enqueue_location AFTER INSERT ON review_storage_locations BEGIN
 INSERT OR IGNORE INTO review_storage_archive_queue(event_id)
 SELECT a.event_id FROM review_storage_acceptances a WHERE a.candidate_id=NEW.candidate_id AND NOT EXISTS(SELECT 1 FROM review_storage_archives v WHERE v.event_id=a.event_id);
END;
CREATE TRIGGER review_storage_archive_enqueue_decision AFTER INSERT ON review_storage_decisions BEGIN
 INSERT OR IGNORE INTO review_storage_archive_queue(event_id)
 SELECT a.event_id FROM review_storage_acceptances a JOIN review_storage_routes r ON r.run_id=a.run_id WHERE a.candidate_id=NEW.candidate_id AND r.backend='postgresql_v1' AND NOT EXISTS(SELECT 1 FROM review_storage_archives v WHERE v.event_id=a.event_id);
END;
CREATE TRIGGER review_storage_archive_complete AFTER INSERT ON review_storage_archives BEGIN
 DELETE FROM review_storage_archive_queue WHERE event_id=NEW.event_id;
END;
CREATE TABLE review_storage_restore_basis (
 restore_id TEXT NOT NULL REFERENCES review_storage_backup_windows(backup_id),
 run_id TEXT NOT NULL REFERENCES runs(id), held_epoch INTEGER NOT NULL,
 generation INTEGER NOT NULL, policy_version INTEGER NOT NULL,
 PRIMARY KEY(restore_id,run_id)
) WITHOUT ROWID;
