-- P081 SEC-007: Fix audit_log.payload CHECK to use byte length.
--
-- SQLite length(TEXT) counts characters; Rust enforces a byte limit.
-- For the all-ASCII payloads shipped so far the two agree, but a future
-- multibyte payload could pass the SQL CHECK while the Rust guard rejects it,
-- or vice versa, so both layers must agree on bytes.
--
-- SQLite does not support ALTER TABLE ... MODIFY CHECK. We rebuild the table
-- with the corrected constraint using the standard rename-and-recreate idiom.
-- All existing data is preserved; indexes are recreated.

-- 1. Rename old table.
ALTER TABLE audit_log RENAME TO audit_log_v1_backup;

-- 2. Create corrected table with BLOB-length payload CHECK.
CREATE TABLE audit_log (
-- @include fragments/068_p081_audit_log-03.sql
                                                  CHECK(source_ip_hash_or_local_process_id IS NULL OR
                                                        length(source_ip_hash_or_local_process_id) <= 256),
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
  -- SEC-007: Use BLOB cast so length counts bytes, matching the Rust guard.
  payload                               TEXT    NOT NULL
                                                  CHECK(length(CAST(payload AS BLOB)) > 0 AND
                                                        length(CAST(payload AS BLOB)) <= 16384),
-- @include fragments/068_p081_audit_log-09.sql

-- 3. Copy all existing rows.
INSERT INTO audit_log SELECT * FROM audit_log_v1_backup;

-- 4. Recreate indexes.
CREATE UNIQUE INDEX IF NOT EXISTS audit_log_row_hash_idx ON audit_log(row_hash);
CREATE INDEX IF NOT EXISTS audit_log_request_id_idx ON audit_log(request_id);
CREATE INDEX IF NOT EXISTS audit_log_time_idx ON audit_log(timestamp_ms);
CREATE INDEX IF NOT EXISTS audit_log_reason_idx ON audit_log(denial_reason_code, row_id);
CREATE INDEX IF NOT EXISTS audit_log_principal_idx ON audit_log(principal_id, caller_class);
CREATE INDEX IF NOT EXISTS audit_log_checkpoint_idx ON audit_log(checkpoint_id);

-- 5. Drop backup table.
DROP TABLE audit_log_v1_backup;
