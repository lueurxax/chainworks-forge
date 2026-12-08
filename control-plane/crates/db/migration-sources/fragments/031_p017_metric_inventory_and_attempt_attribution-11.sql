  conflict_id TEXT,
  metric_name TEXT NOT NULL CHECK (
    metric_name IN (
      'workflow_conflict_time_to_resolution_seconds',
      'conflict_reason_to_action_outcome_total',
      'recovery_action_chosen_total',
      'phase_c_validation_outcome_total',
      'external_catalog_warning_total',
      'phase_b_dogfood_mediation_completion_rate',
      'phase_b_dogfood_operator_guidance_sufficient_total',
      'lead_mediation_attempt_total',
      'advisory_rejection_total',
