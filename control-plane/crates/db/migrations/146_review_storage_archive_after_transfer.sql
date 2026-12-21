-- Both whole review outputs and decision fragments require a verified event
-- archive on a PG route. The unique acceptance lookup preserves the original
-- event; a route change never creates an acceptance.
CREATE VIEW review_storage_unarchived_pg_events AS
SELECT p.run_id,a.event_id
  FROM (SELECT run_id,generation,candidate_id FROM review_storage_locations
        UNION ALL
        SELECT run_id,generation,candidate_id FROM review_storage_decisions) AS p
  JOIN review_storage_acceptances a
    ON a.candidate_id=p.candidate_id AND a.run_id=p.run_id AND a.generation=p.generation
  JOIN review_storage_routes r ON r.run_id=p.run_id AND r.backend='postgresql_v1'
 WHERE NOT EXISTS (SELECT 1 FROM review_storage_archives v WHERE v.event_id=a.event_id);

-- Existing queue entries retain their original retry time. Only the worker's
-- verified external capture may write an archive receipt or verification time.
INSERT OR IGNORE INTO review_storage_archive_queue(event_id)
SELECT event_id FROM review_storage_unarchived_pg_events;

CREATE TRIGGER review_storage_enqueue_pg_transfer AFTER UPDATE OF backend ON review_storage_routes
WHEN NEW.backend='postgresql_v1' AND OLD.backend<>NEW.backend BEGIN
    INSERT OR IGNORE INTO review_storage_archive_queue(event_id)
    SELECT event_id FROM review_storage_unarchived_pg_events WHERE run_id=NEW.run_id;
END;
