SELECT h.run_id, h.stage_id, h.work_item_id, h.stale_class,
       h.projection_generation, h.projection_updated_at,
       h.projection_integrity, h.readback_json,
       COALESCE(re.epoch, 0) AS recurrence_epoch,
       (SELECT ev.id FROM p080_reconciliation_events_v1 ev
        WHERE ev.run_id = h.run_id AND ev.stage_id = h.stage_id
          AND ev.work_item_id = h.work_item_id AND ev.stale_class = h.stale_class
        ORDER BY ev.created_at DESC LIMIT 1) AS last_repair_event_id
FROM   p080_readback_heartbeats_v1 h
LEFT JOIN p080_recurrence_epoch_v1 re
    ON re.run_id = h.run_id AND re.stage_id = h.stage_id
   AND re.work_item_id = h.work_item_id AND re.stale_class = h.stale_class
