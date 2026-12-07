  id                              TEXT    PRIMARY KEY,
  run_id                          TEXT    NOT NULL REFERENCES runs(id),
  stage_execution_id              TEXT    NOT NULL REFERENCES stage_executions(id),
  agent_execution_id              TEXT    NOT NULL REFERENCES agent_executions(id),
  command_journal_id              TEXT    REFERENCES command_journal(id),
  session_generation_id           TEXT,
  provider_session_id             TEXT,

  mode                            TEXT    NOT NULL
                                    CHECK (mode IN (
                                      'live_handle_continuation',
                                      'provider_session_resurrection',
                                      'output_only_recovery'
                                    )),
  trigger_kind                    TEXT    NOT NULL
                                    CHECK (trigger_kind IN ('operator_mcp', 'lead_auto')),

  status                          TEXT    NOT NULL DEFAULT 'accepted'
                                    CHECK (status IN (
                                      'accepted', 'queued', 'starting', 'running',
                                      'preflight_passed', 'prompt_sent', 'observing',
                                      'worktree_observed',
                                      'needs_continuation_reconciliation',
                                      'finalizing', 'cancelling',
                                      'succeeded', 'no_progress', 'failed', 'cancelled'
                                    )),

  failure_reason                  TEXT,
  reconciliation_status           TEXT,

  idempotency_scope               TEXT    NOT NULL,
  idempotency_key                 TEXT    NOT NULL,
  request_fingerprint_sha256      TEXT    NOT NULL
                                    CHECK (length(request_fingerprint_sha256) = 64
                                      AND request_fingerprint_sha256 NOT GLOB '*[^0-9a-f]*'),

  canonical_request_artifact_id   TEXT,
  attach_receipt_artifact_id      TEXT,
  evidence_bundle_artifact_id     TEXT,
  worktree_readback_artifact_id   TEXT,
  continuation_report_artifact_id TEXT,
  response_fingerprint_sha256     TEXT
                                    CHECK (response_fingerprint_sha256 IS NULL
                                      OR (length(response_fingerprint_sha256) = 64
                                        AND response_fingerprint_sha256 NOT GLOB '*[^0-9a-f]*')),
  response_artifact_id            TEXT,
  result_or_no_progress_artifact_id TEXT,

  conflict_count                  INTEGER NOT NULL DEFAULT 0,

  lead_decision_artifact_id       TEXT,
  lead_decision_artifact_sha256   TEXT
                                    CHECK (lead_decision_artifact_sha256 IS NULL
                                      OR (length(lead_decision_artifact_sha256) = 64
                                        AND lead_decision_artifact_sha256 NOT GLOB '*[^0-9a-f]*')),
  continuation_instruction_sha256 TEXT
                                    CHECK (continuation_instruction_sha256 IS NULL
                                      OR (length(continuation_instruction_sha256) = 64
                                        AND continuation_instruction_sha256 NOT GLOB '*[^0-9a-f]*')),

  budget_json                     TEXT,
  metadata_json                   TEXT,

  created_at                      TEXT    NOT NULL,
  updated_at                      TEXT    NOT NULL,
