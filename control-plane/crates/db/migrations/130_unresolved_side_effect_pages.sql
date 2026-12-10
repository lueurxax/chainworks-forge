-- Match the public unresolved-effect page predicate. The durable ID breaks
-- timestamp ties for both global pages and pages restricted to a single run.
CREATE INDEX idx_side_effects_unresolved_page ON side_effects(created_at, id)
WHERE status IN ('prepared','executing','externally_observed','needs_reconciliation','conflict','unrecoverable');

CREATE INDEX idx_side_effects_unresolved_run_page ON side_effects(run_id, created_at, id)
WHERE status IN ('prepared','executing','externally_observed','needs_reconciliation','conflict','unrecoverable');
