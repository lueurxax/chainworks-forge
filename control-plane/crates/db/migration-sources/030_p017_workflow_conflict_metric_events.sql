CREATE TABLE IF NOT EXISTS workflow_conflict_metric_events (
  event_id TEXT PRIMARY KEY,
  run_id TEXT NOT NULL REFERENCES runs(id),
-- @include fragments/031_p017_metric_inventory_and_attempt_attribution-11.sql
      'invalid_next_stage_hint_non_blocking_total'
    )
  ),
  labels_json TEXT NOT NULL,
  value REAL NOT NULL,
  unit TEXT NOT NULL CHECK (unit IN ('count', 'seconds', 'ratio')),
  occurred_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_workflow_conflict_metric_events_run_id
  ON workflow_conflict_metric_events(run_id);
CREATE INDEX IF NOT EXISTS idx_workflow_conflict_metric_events_conflict_id
  ON workflow_conflict_metric_events(conflict_id);
CREATE INDEX IF NOT EXISTS idx_workflow_conflict_metric_events_name
  ON workflow_conflict_metric_events(metric_name);
