-- P081 Phase 1: Boundary-First API and Auth Contract Matrix
-- audit_log: durable append-evidence table for boundary policy decisions.
-- Additive migration; rollback by dropping both audit tables before phase 4.

CREATE TABLE IF NOT EXISTS audit_log (
-- @include fragments/068_p081_audit_log-03.sql
                                                  CHECK(source_ip_hash_or_local_process_id IS NULL OR length(source_ip_hash_or_local_process_id) <= 256),
  boundary_policy_mode                  TEXT    NOT NULL
                                                  CHECK(boundary_policy_mode IN (
                                                    'shadow',
                                                    'enforce',
                                                    'read_only_safe_mode',
                                                    'legacy_compat'
                                                  )),
  fixture_version                       TEXT    NOT NULL
                                                  CHECK(length(fixture_version) > 0 AND length(fixture_version) <= 128),
  payload_schema_version                INTEGER NOT NULL DEFAULT 1
                                                  CHECK(payload_schema_version >= 1),
  payload                               TEXT    NOT NULL
                                                  CHECK(length(payload) > 0 AND length(payload) <= 16384),
-- @include fragments/068_p081_audit_log-09.sql

CREATE UNIQUE INDEX IF NOT EXISTS uniq_audit_log_id
  ON audit_log(id);

CREATE UNIQUE INDEX IF NOT EXISTS uniq_audit_log_row_hash
  ON audit_log(row_hash);

CREATE INDEX IF NOT EXISTS audit_log_request_id_idx
  ON audit_log(request_id);

CREATE INDEX IF NOT EXISTS audit_log_time_idx
  ON audit_log(timestamp_ms);

CREATE INDEX IF NOT EXISTS audit_log_reason_idx
  ON audit_log(denial_reason_code, row_id);

CREATE INDEX IF NOT EXISTS audit_log_principal_idx
  ON audit_log(principal_id, caller_class);

CREATE INDEX IF NOT EXISTS audit_log_checkpoint_idx
  ON audit_log(checkpoint_id);
